//! Settings and startup shared by the console server and the Windows tray app.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use clap::Parser;
use session_sharing_protocol::common::Role;
use tokio::net::TcpListener;

use crate::orchestrator::{OrchestratorHandle, config};
use crate::tray_support::lan_url;
use crate::{AppState, Hub, HubConfig, router, spawn_reaper};

/// Self-hosted remote-control server for Synth Warp terminals.
#[derive(Debug, Parser)]
#[command(name = "synth-remote-control-server", version)]
pub struct Args {
    /// Address to listen on; the default covers every local IPv4 address. Put a TLS-terminating
    /// proxy in front for anything but a trusted LAN or tailnet.
    #[arg(long, env = "SYNTH_RC_BIND", default_value = "0.0.0.0:8787")]
    pub bind: SocketAddr,

    /// Shared secret that authorizes terminals and the web app. Generated and printed if unset.
    #[arg(long, env = "SYNTH_RC_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// Read the shared secret from a file instead (first line, trimmed).
    #[arg(long, env = "SYNTH_RC_TOKEN_FILE", conflicts_with = "token")]
    token_file: Option<PathBuf>,

    /// Name shown for the terminal owner in participant lists.
    #[arg(long, env = "SYNTH_RC_OWNER_NAME", default_value = "Owner")]
    owner_name: String,

    /// Role granted to viewers on join: `reader` (watch only), `executor`, or `full`.
    #[arg(long, env = "SYNTH_RC_VIEWER_ROLE", default_value = "full")]
    viewer_role: String,

    /// Per-session memory cap for scrollback plus live output, in MiB.
    #[arg(long, env = "SYNTH_RC_MAX_SESSION_MIB", default_value_t = 256)]
    max_session_mib: u64,

    /// Minutes a session is kept while its terminal is disconnected.
    #[arg(long, env = "SYNTH_RC_RECONNECT_GRACE_MINUTES", default_value_t = 10)]
    reconnect_grace_minutes: u64,

    /// Orchestrator config file. Defaults to `orchestrator.toml` in the data dir; with neither set
    /// the orchestrator is off.
    #[arg(long, env = "SYNTH_RC_ORCHESTRATOR_CONFIG")]
    pub orchestrator_config: Option<PathBuf>,

    /// Directory for orchestrator state (`<data-dir>/orchestrator/`) and the default config.
    /// The tray defaults it to its own data folder.
    #[arg(long, env = "SYNTH_RC_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
}

/// Where the orchestrator reads its config and keeps its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrchestratorPaths {
    pub config: PathBuf,
    pub state_dir: PathBuf,
}

fn parse_role(role: &str) -> anyhow::Result<Role> {
    match role.to_ascii_lowercase().as_str() {
        "reader" => Ok(Role::Reader),
        "executor" => Ok(Role::Executor),
        "full" => Ok(Role::Full),
        other => anyhow::bail!("unknown viewer role {other:?}; use reader, executor, or full"),
    }
}

impl Args {
    /// The config is `--orchestrator-config`, else `orchestrator.toml` in `--data-dir` or
    /// `default_dir`. State lives in `orchestrator/` under that data dir, or next to the config
    /// when there is none. `None` when nothing names a config.
    pub fn orchestrator_paths(&self, default_dir: Option<&Path>) -> Option<OrchestratorPaths> {
        let data_dir = self.data_dir.as_deref().or(default_dir);
        let config = match (&self.orchestrator_config, data_dir) {
            (Some(config), _) => config.clone(),
            (None, Some(dir)) => dir.join("orchestrator.toml"),
            (None, None) => return None,
        };
        let base = match data_dir {
            Some(dir) => dir.to_owned(),
            None => config.parent().map(Path::to_owned).unwrap_or_default(),
        };
        Some(OrchestratorPaths {
            state_dir: base.join("orchestrator"),
            config,
        })
    }

    /// The token from `--token-file` or `--token`, if either is set.
    pub fn configured_token(&self) -> anyhow::Result<Option<String>> {
        if let Some(path) = &self.token_file {
            let contents = std::fs::read_to_string(path)
                .with_context(|| format!("reading token file {}", path.display()))?;
            let token = contents
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            anyhow::ensure!(!token.is_empty(), "token file {} is empty", path.display());
            return Ok(Some(token));
        }
        Ok(self
            .token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned))
    }
}

/// Binds the listen address, so callers can report a failure before serving.
pub async fn bind(args: &Args) -> anyhow::Result<TcpListener> {
    let listener = TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("binding {}", args.bind))?;
    if let Some(url) = lan_url(args.bind) {
        log::info!("Open {url} from a phone on this network");
    }
    log::info!(
        "Synth Warp remote control listening on http://{}",
        args.bind
    );
    Ok(listener)
}

/// Starts the orchestrator when a valid config loads. A missing config file leaves it off quietly;
/// a config that fails to load or validate leaves it off with one error naming the file. Neither
/// stops the server. `token` is redacted from everything the orchestrator sends to a decider.
pub fn start_orchestrator(
    paths: Option<&OrchestratorPaths>,
    hub: Arc<Hub>,
    token: &str,
) -> Option<OrchestratorHandle> {
    let paths = paths?;
    if !paths.config.exists() {
        log::info!(
            "No orchestrator config at {}; the orchestrator is off",
            paths.config.display()
        );
        return None;
    }
    let loaded = match config::load(&paths.config) {
        Ok(loaded) => loaded,
        Err(error) => {
            log::error!(
                "Orchestrator config {} is not valid, so the orchestrator is off: {error}",
                paths.config.display()
            );
            return None;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&paths.state_dir) {
        log::error!(
            "Cannot create orchestrator state dir {}, so the orchestrator is off: {error}",
            paths.state_dir.display()
        );
        return None;
    }
    log::info!(
        "Orchestrator on with {} (revision {:016x})",
        paths.config.display(),
        loaded.policy_revision
    );
    Some(OrchestratorHandle::new(
        paths.config.clone(),
        paths.state_dir.clone(),
        loaded,
        hub,
        vec![token.to_owned()],
    ))
}

/// Serves on `listener` until `shutdown` completes. `default_dir` is the data dir used when
/// `--data-dir` is unset (the tray passes its own); `on_orchestrator` gets the handle when the
/// orchestrator starts, and is not called otherwise.
pub async fn serve(
    listener: TcpListener,
    args: &Args,
    token: String,
    default_dir: Option<&Path>,
    shutdown: impl Future<Output = ()> + Send + 'static,
    on_orchestrator: impl FnOnce(OrchestratorHandle) + Send + 'static,
) -> anyhow::Result<()> {
    if token.len() < 16 {
        log::warn!("The remote-control token is shorter than 16 characters; use a longer secret");
    }

    let max_session_bytes = args.max_session_mib.saturating_mul(1024 * 1024);
    let hub = Arc::new(Hub::new(HubConfig {
        owner_uid: "synth-owner".to_owned(),
        owner_display_name: args.owner_name.clone(),
        max_session_bytes,
        sharer_reconnect_grace: Duration::from_secs(args.reconnect_grace_minutes * 60),
        viewer_role: parse_role(&args.viewer_role)?,
    }));
    spawn_reaper(hub.clone());
    let paths = args.orchestrator_paths(default_dir);
    if let Some(handle) = start_orchestrator(paths.as_ref(), hub.clone(), &token) {
        on_orchestrator(handle);
    }

    let state = AppState {
        hub,
        token: token.into(),
        max_message_bytes: usize::try_from(max_session_bytes).unwrap_or(usize::MAX),
    };
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
