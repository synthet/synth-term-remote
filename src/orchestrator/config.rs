//! `orchestrator.toml`: schema, validation and `policy_revision` (ORC-07.1).
//!
//! Every table rejects unknown fields, so a stray `api_key`, `token` or `secret` fails to load.
//! Provider keys stay in the environment. Load errors never quote the file's text: a rejected
//! secret must not reach `server.log`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// A parsed, validated config and the revision of the exact bytes it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedConfig {
    pub config: OrchestratorConfig,
    /// The first 8 bytes of the SHA-256 of the file bytes, big-endian. Stable across restarts and
    /// different whenever the content changes.
    pub policy_revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorConfig {
    #[serde(default)]
    pub orchestrator: OrchestratorSection,
    #[serde(default)]
    pub deciders: BTreeMap<String, DeciderConfig>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    pub notify: NotifySection,
    /// (adapter, recognizer, Claude Code) versions allowed to Delegate. ORC-15.1 enforces it.
    #[serde(default)]
    pub delegate_versions: Vec<VersionTuple>,
    /// Versions allowed the interim direct writer (ORC-17). Empty by default.
    #[serde(default)]
    pub direct_versions: Vec<VersionTuple>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorSection {
    #[serde(default = "default_max_concurrent_decisions")]
    pub max_concurrent_decisions: u32,
    /// Observe every live unenrolled session (observation only; ORC-18).
    #[serde(default)]
    pub observe_all: bool,
    /// The operator approval API (ORC-18).
    #[serde(default)]
    pub operator_enabled: bool,
    /// Exact origin allowed for operator cookie access; unset disables cookie access.
    #[serde(default)]
    pub operator_origin: Option<String>,
}

impl Default for OrchestratorSection {
    fn default() -> Self {
        Self {
            max_concurrent_decisions: default_max_concurrent_decisions(),
            observe_all: false,
            operator_enabled: false,
            operator_origin: None,
        }
    }
}

fn default_max_concurrent_decisions() -> u32 {
    2
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeciderConfig {
    Jev(JevDecider),
    ClaudeCli(ClaudeCliDecider),
    CodexCli(CodexCliDecider),
    AnthropicApi(AnthropicApiDecider),
    Chain(ChainDecider),
}

/// A trusted Jev MCP command run over stdio (ORC-09).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JevDecider {
    pub command: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeCliDecider {
    pub executable: PathBuf,
    #[serde(default)]
    pub model: Option<String>,
    pub timeout_secs: u64,
    #[serde(default)]
    pub max_budget_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexCliDecider {
    pub executable: PathBuf,
    #[serde(default)]
    pub model: Option<String>,
    pub timeout_secs: u64,
}

/// Anthropic Messages API; the key comes from the environment, never from this file.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicApiDecider {
    pub model: String,
    pub max_tokens: u32,
    pub timeout_secs: u64,
    #[serde(default)]
    pub effort: Option<Effort>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// One CLI or API reviewer, then one Jev judge.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainDecider {
    pub reviewer: String,
    pub judge: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifySection {
    #[serde(default)]
    pub ntfy: Option<NtfyConfig>,
}

/// ntfy delivery (ORC-18). The topic is a secret, so only the path of a private file holding it is
/// configured here.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NtfyConfig {
    pub url: String,
    pub topic_file: PathBuf,
    #[serde(default)]
    pub include_question: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub mode: Mode,
    /// Named `[deciders.<name>]` entry; referencing it is the profile's provider consent.
    #[serde(default)]
    pub decider: Option<String>,
    /// Delegate only.
    #[serde(default)]
    pub writer: Option<Writer>,
    /// Required, and only accepted, with `writer = "direct"`.
    #[serde(default)]
    pub unsafe_direct_write: bool,
    pub task: String,
    pub workspace_root: PathBuf,
    /// Paths relative to `workspace_root`.
    #[serde(default)]
    pub attachments: Vec<PathBuf>,
    #[serde(default)]
    pub send_excerpts: bool,
    /// Consent to put question text in notifications (with `include_question`).
    #[serde(default)]
    pub share_question: bool,
    /// Names owned by ORC-08.
    #[serde(default)]
    pub decision_classes: Vec<String>,
    pub budget: Budget,
    /// Exact host selector for a factory profile (ORC-17).
    #[serde(default)]
    pub auto_enroll: Option<AutoEnroll>,
    #[serde(default)]
    pub max_attempts: Option<u32>,
    #[serde(default)]
    pub max_runtime_secs: Option<u64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Observe,
    Recommend,
    Delegate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Writer {
    /// The ORC-14 host-gated writer.
    HostGate,
    /// The ORC-17 interim direct writer.
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub bytes: u64,
    pub seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoEnroll {
    pub host: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionTuple {
    pub adapter: String,
    pub recognizer: String,
    pub claude_code: String,
}

/// Why a config was refused. The messages never quote the file's text.
#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        error: std::io::Error,
    },
    NotUtf8,
    /// TOML syntax or schema error, at a 1-based line and column.
    Parse {
        line: usize,
        column: usize,
        message: String,
    },
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io { path, error } => write!(f, "cannot read {}: {error}", path.display()),
            ConfigError::NotUtf8 => f.write_str("config is not UTF-8"),
            ConfigError::Parse {
                line,
                column,
                message,
            } => {
                write!(f, "line {line}, column {column}: {message}")
            }
            ConfigError::Invalid(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Reads and validates `path`.
pub fn load(path: &Path) -> Result<LoadedConfig, ConfigError> {
    let bytes = std::fs::read(path).map_err(|error| ConfigError::Io {
        path: path.to_owned(),
        error,
    })?;
    parse(&bytes)
}

/// Parses and validates config bytes; the revision is taken from these exact bytes.
pub fn parse(bytes: &[u8]) -> Result<LoadedConfig, ConfigError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ConfigError::NotUtf8)?;
    let config: OrchestratorConfig = toml::from_str(text).map_err(|e| parse_error(text, &e))?;
    validate(&config)?;
    Ok(LoadedConfig {
        config,
        policy_revision: policy_revision(bytes),
    })
}

pub fn policy_revision(bytes: &[u8]) -> u64 {
    let digest = Sha256::digest(bytes);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// Keeps toml's message without its quoted source snippet or the rejected value.
fn parse_error(text: &str, error: &toml::de::Error) -> ConfigError {
    let (line, column) = match error.span() {
        Some(span) => {
            let before = &text[..span.start.min(text.len())];
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            (line, column)
        }
        None => (0, 0),
    };
    ConfigError::Parse {
        line,
        column,
        message: without_value(error.message()),
    }
}

/// serde's data errors quote the rejected value (`invalid type: string "...", expected u32`), and
/// that value may be a secret typed into the wrong field. Keeps only the error kind and what was
/// expected. TOML syntax messages and key errors name keys and tokens, not values, and pass through.
fn without_value(message: &str) -> String {
    for kind in [
        "invalid type",
        "invalid value",
        "invalid length",
        "unknown variant",
    ] {
        if message.starts_with(kind) {
            // The expected clause comes last, so a value that itself contains ", expected " is cut.
            return match message.rfind(", expected ") {
                Some(at) => format!("{kind}{}", &message[at..]),
                None => kind.to_owned(),
            };
        }
    }
    message.to_owned()
}

fn invalid(why: impl Into<String>) -> ConfigError {
    ConfigError::Invalid(why.into())
}

fn validate(config: &OrchestratorConfig) -> Result<(), ConfigError> {
    let orchestrator = &config.orchestrator;
    if orchestrator.max_concurrent_decisions == 0 {
        return Err(invalid(
            "orchestrator.max_concurrent_decisions must be positive",
        ));
    }
    if let Some(origin) = &orchestrator.operator_origin {
        validate_origin(origin)?;
    }
    for (name, decider) in &config.deciders {
        validate_decider(name, decider, &config.deciders)?;
    }
    if let Some(ntfy) = &config.notify.ntfy {
        validate_ntfy(ntfy)?;
    }
    let mut hosts = BTreeSet::new();
    for (name, profile) in &config.profiles {
        validate_profile(name, profile, &config.deciders)?;
        if let Some(auto) = &profile.auto_enroll
            && !hosts.insert(auto.host.as_str())
        {
            return Err(invalid(format!(
                "profiles.{name}.auto_enroll.host is used by another profile"
            )));
        }
    }
    for (table, list) in [
        ("delegate_versions", &config.delegate_versions),
        ("direct_versions", &config.direct_versions),
    ] {
        for tuple in list {
            if [&tuple.adapter, &tuple.recognizer, &tuple.claude_code]
                .iter()
                .any(|v| v.trim().is_empty())
            {
                return Err(invalid(format!("{table} entries need every version")));
            }
        }
    }
    Ok(())
}

fn validate_origin(origin: &str) -> Result<(), ConfigError> {
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"));
    match rest {
        Some(host) if !host.is_empty() && !host.contains(['/', '?', '#', '@']) => Ok(()),
        _ => Err(invalid(
            "orchestrator.operator_origin must be a scheme and host, such as https://host:8787",
        )),
    }
}

fn validate_decider(
    name: &str,
    decider: &DeciderConfig,
    all: &BTreeMap<String, DeciderConfig>,
) -> Result<(), ConfigError> {
    if name.trim().is_empty() {
        return Err(invalid("decider names must not be empty"));
    }
    let positive = |secs: u64| {
        if secs == 0 {
            Err(invalid(format!(
                "deciders.{name}.timeout_secs must be positive"
            )))
        } else {
            Ok(())
        }
    };
    let absolute = |path: &Path, field: &str| {
        if path.is_absolute() {
            Ok(())
        } else {
            Err(invalid(format!(
                "deciders.{name}.{field} must be an absolute path"
            )))
        }
    };
    match decider {
        DeciderConfig::Jev(jev) => {
            absolute(&jev.command, "command")?;
            positive(jev.timeout_secs)?;
            if jev.args.iter().any(|arg| looks_secret(arg)) {
                return Err(invalid(format!(
                    "deciders.{name}.args must not carry credentials; use the environment"
                )));
            }
        }
        DeciderConfig::ClaudeCli(cli) => {
            absolute(&cli.executable, "executable")?;
            positive(cli.timeout_secs)?;
            if cli.max_budget_usd.is_some_and(|usd| !positive_usd(usd)) {
                return Err(invalid(format!(
                    "deciders.{name}.max_budget_usd must be positive"
                )));
            }
        }
        DeciderConfig::CodexCli(cli) => {
            absolute(&cli.executable, "executable")?;
            positive(cli.timeout_secs)?;
        }
        DeciderConfig::AnthropicApi(api) => {
            positive(api.timeout_secs)?;
            if api.model.trim().is_empty() || api.max_tokens == 0 {
                return Err(invalid(format!(
                    "deciders.{name} needs a model and a positive max_tokens"
                )));
            }
        }
        DeciderConfig::Chain(chain) => {
            match all.get(&chain.reviewer) {
                Some(
                    DeciderConfig::ClaudeCli(_)
                    | DeciderConfig::CodexCli(_)
                    | DeciderConfig::AnthropicApi(_),
                ) => {}
                Some(_) => {
                    return Err(invalid(format!(
                        "deciders.{name}.reviewer must be a CLI or API decider"
                    )));
                }
                None => {
                    return Err(invalid(format!(
                        "deciders.{name}.reviewer names no decider"
                    )));
                }
            }
            match all.get(&chain.judge) {
                Some(DeciderConfig::Jev(_)) => {}
                Some(_) => {
                    return Err(invalid(format!(
                        "deciders.{name}.judge must be a jev decider"
                    )));
                }
                None => return Err(invalid(format!("deciders.{name}.judge names no decider"))),
            }
        }
    }
    Ok(())
}

/// A positive, finite amount (NaN and infinity are refused).
fn positive_usd(usd: f64) -> bool {
    usd.is_finite() && usd > 0.0
}

/// An argument that looks like it carries a credential.
fn looks_secret(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    [
        "token", "secret", "password", "api-key", "api_key", "apikey",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

fn validate_ntfy(ntfy: &NtfyConfig) -> Result<(), ConfigError> {
    let host = ntfy.url.strip_prefix("https://").unwrap_or_default();
    let authority = host.split('/').next().unwrap_or_default();
    if host.is_empty()
        || authority.is_empty()
        || authority.contains('@')
        || ntfy.url.contains(['?', '#'])
    {
        return Err(invalid(
            "notify.ntfy.url must be https with no user info, query or fragment",
        ));
    }
    if !ntfy.topic_file.is_absolute() {
        return Err(invalid("notify.ntfy.topic_file must be an absolute path"));
    }
    Ok(())
}

fn validate_profile(
    name: &str,
    profile: &Profile,
    deciders: &BTreeMap<String, DeciderConfig>,
) -> Result<(), ConfigError> {
    let fail = |why: &str| Err(invalid(format!("profiles.{name}: {why}")));
    if name.trim().is_empty() {
        return Err(invalid("profile names must not be empty"));
    }
    if !profile.workspace_root.is_absolute() {
        return fail("workspace_root must be an absolute path");
    }
    for attachment in &profile.attachments {
        let escapes = attachment
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
        if attachment.as_os_str().is_empty() || escapes {
            return fail("attachments must be relative paths inside workspace_root");
        }
    }
    if profile.budget.bytes == 0 || profile.budget.seconds == 0 {
        return fail("budget bytes and seconds must be positive");
    }
    match (&profile.mode, &profile.decider) {
        (Mode::Observe, Some(_)) => return fail("observe takes no decider"),
        (Mode::Recommend | Mode::Delegate, None) => {
            return fail("recommend and delegate need a decider");
        }
        (_, Some(decider)) if !deciders.contains_key(decider) => {
            return fail("decider names no [deciders] entry");
        }
        _ => {}
    }
    if profile.writer.is_some() && profile.mode != Mode::Delegate {
        return fail("only delegate may select a writer");
    }
    let direct = profile.writer == Some(Writer::Direct);
    if direct != profile.unsafe_direct_write {
        return fail(
            "unsafe_direct_write = true is required by, and only accepted with, writer = \"direct\"",
        );
    }
    if direct
        && (profile.max_attempts.is_none()
            || profile.max_runtime_secs.is_none()
            || profile.max_cost_usd.is_none())
    {
        return fail("writer = \"direct\" needs max_attempts, max_runtime_secs and max_cost_usd");
    }
    if profile.max_attempts == Some(0)
        || profile.max_runtime_secs == Some(0)
        || profile.max_cost_usd.is_some_and(|usd| !positive_usd(usd))
    {
        return fail("max_attempts, max_runtime_secs and max_cost_usd must be positive");
    }
    if profile
        .auto_enroll
        .as_ref()
        .is_some_and(|auto| auto.host.trim().is_empty())
    {
        return fail("auto_enroll.host must not be empty");
    }
    Ok(())
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
