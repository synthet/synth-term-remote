//! Platform-independent parts of the tray app: the dashboard address, the saved token, the log kept
//! for the window, and what the session list and its menus show and do.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::Context as _;

use crate::auth;
use crate::orchestrator::config::Mode;
use crate::orchestrator::decision::Status;
use crate::orchestrator::enroll::EnrollError;
use crate::orchestrator::supervisor::SessionView;
use crate::orchestrator::ui::{self, MenuChoice, RowText, UiAction};
use crate::orchestrator::{HandleError, OrchestratorHandle};

/// Lines of log kept for the window. The log file keeps everything from this run.
const MAX_LOG_LINES: usize = 500;

/// The address to open on this machine. An unspecified bind address can't be browsed to, so it maps
/// to loopback.
pub fn dashboard_url(bind: SocketAddr) -> String {
    let ip = match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(ip, bind.port()))
}

/// The address a phone on the same network can open, when the bind address covers every IPv4
/// interface. `None` for a specific or IPv6 bind, or when this machine has no LAN address.
pub fn lan_url(bind: SocketAddr) -> Option<String> {
    lan_url_from(bind, primary_ipv4())
}

fn lan_url_from(bind: SocketAddr, lan: Option<Ipv4Addr>) -> Option<String> {
    match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            let lan = lan.filter(|ip| !ip.is_loopback() && !ip.is_unspecified())?;
            Some(format!(
                "http://{}",
                SocketAddr::new(IpAddr::V4(lan), bind.port())
            ))
        }
        _ => None,
    }
}

/// The IPv4 address of the interface that holds the default route. Connecting a UDP socket only
/// looks up the route; it sends nothing.
fn primary_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

/// Reads the token saved at `path`, or generates and saves one. A saved token keeps working across
/// restarts, which a tray app needs because nobody sees a token printed at startup.
pub fn load_or_create_token(path: &Path) -> anyhow::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            let token = contents.lines().next().unwrap_or_default().trim();
            if !token.is_empty() {
                return Ok(token.to_owned());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("reading token file {}", path.display()));
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let token = auth::generate_token();
    std::fs::write(path, &token).with_context(|| format!("writing {}", path.display()))?;
    Ok(token)
}

struct LogState {
    file: File,
    lines: VecDeque<String>,
    partial: String,
}

/// A log sink that writes to a file and keeps the latest lines for display. Clones share one log.
#[derive(Clone)]
pub struct LogTail {
    state: Arc<Mutex<LogState>>,
    on_write: Arc<dyn Fn() + Send + Sync>,
}

impl LogTail {
    /// Starts a new log at `path`, replacing the previous run's. `on_write` runs after each write,
    /// on the writing thread.
    pub fn create(
        path: &Path,
        on_write: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        Ok(Self {
            state: Arc::new(Mutex::new(LogState {
                file,
                lines: VecDeque::new(),
                partial: String::new(),
            })),
            on_write: Arc::new(on_write),
        })
    }

    /// The kept lines, with Windows line endings for a text box.
    pub fn text(&self) -> String {
        let state = self.state.lock().expect("log lock");
        Vec::from_iter(state.lines.iter().map(String::as_str)).join("\r\n")
    }
}

impl Write for LogTail {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        {
            let mut state = self.state.lock().expect("log lock");
            state.file.write_all(buf)?;
            state.partial.push_str(&String::from_utf8_lossy(buf));
            while let Some(end) = state.partial.find('\n') {
                let line = state.partial[..end].trim_end_matches('\r').to_owned();
                state.partial.drain(..=end);
                state.lines.push_back(line);
                if state.lines.len() > MAX_LOG_LINES {
                    state.lines.pop_front();
                }
            }
        }
        (self.on_write)();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.state.lock().expect("log lock").file.flush()
    }
}

/// The session list's columns and their widths.
pub const COLUMNS: [(&str, i32); 7] = [
    ("Host", 90),
    ("Folder", 180),
    ("Task", 150),
    ("Mode", 85),
    ("Status", 150),
    ("Question", 150),
    ("Age", 45),
];

/// The texts of a row, in the order of [`COLUMNS`].
pub fn cells(row: &RowText) -> [&str; COLUMNS.len()] {
    [
        &row.host,
        &row.folder,
        &row.task,
        &row.mode,
        &row.status,
        &row.question,
        &row.age,
    ]
}

/// Which items of a row's context menu can be picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuState {
    pub enroll: bool,
    pub unenroll: bool,
    pub take_over: bool,
    pub resume: bool,
}

fn menu_state(on: bool, session: &SessionView) -> MenuState {
    let enrolled = session.enrolled.as_ref().filter(|_| on);
    let manual = enrolled.is_some_and(|enrolled| enrolled.status == Status::Manual);
    MenuState {
        // Enrolling needs a connected terminal.
        enroll: on && session.sharer_connected,
        unenroll: enrolled.is_some(),
        take_over: enrolled.is_some() && !manual,
        resume: manual,
    }
}

/// One row of the session list with the state of its context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub text: RowText,
    pub menu: MenuState,
}

/// The session list, by host, folder and id. The snapshot is ordered by activity, which would move
/// rows under the cursor. Empty without a handle.
pub fn session_rows(handle: Option<&OrchestratorHandle>, now: SystemTime) -> Vec<SessionRow> {
    let Some(handle) = handle else {
        return Vec::new();
    };
    let on = handle.policy_revision().is_some();
    let sessions = handle.snapshot();
    let mut rows: Vec<SessionRow> = ui::rows(&sessions, now)
        .into_iter()
        .zip(&sessions)
        .map(|(text, session)| SessionRow {
            text,
            menu: menu_state(on, session),
        })
        .collect();
    rows.sort_by_cached_key(|row| {
        let text = &row.text;
        (
            text.host.clone(),
            text.folder.clone(),
            text.session_id.to_string(),
        )
    });
    rows
}

/// An item of the Enroll submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollItem {
    pub label: String,
    pub choice: MenuChoice,
    pub enabled: bool,
}

/// The Enroll submenu for the loaded profiles. Delegate profiles are listed but cannot be picked:
/// enrolling refuses them in M1.
pub fn enroll_items(profiles: &[(String, Mode)]) -> Vec<EnrollItem> {
    ui::enroll_entries(profiles)
        .into_iter()
        .map(|entry| EnrollItem {
            enabled: !profiles
                .iter()
                .any(|(name, mode)| *name == entry.label && *mode == Mode::Delegate),
            label: menu_label(&entry.label),
            choice: entry.choice,
        })
        .collect()
}

/// `text` as a menu label. Windows reads a single `&` as the mark of an access key.
fn menu_label(text: &str) -> String {
    text.replace('&', "&&")
}

/// Does what was picked in a menu, and says what happened.
pub fn perform(handle: &OrchestratorHandle, action: UiAction) -> anyhow::Result<String> {
    const NOT_ENROLLED: &str = "The session is not enrolled any more";
    match action {
        UiAction::Enroll {
            session_id,
            profile,
        } => match handle.enroll(session_id, &profile) {
            Ok(_) => Ok(format!("Enrolled session {session_id} as {profile}")),
            Err(error) => anyhow::bail!(
                "Cannot enroll session {session_id} as {profile}: {}",
                enroll_error(error)
            ),
        },
        UiAction::Unenroll { session_id } => {
            handle.unenroll(session_id).context(NOT_ENROLLED)?;
            Ok(format!("Unenrolled session {session_id}"))
        }
        UiAction::TakeOver { session_id } => {
            anyhow::ensure!(handle.take_over(session_id), NOT_ENROLLED);
            Ok(format!("Took over session {session_id}"))
        }
        UiAction::Resume { session_id } => {
            anyhow::ensure!(handle.resume(session_id), NOT_ENROLLED);
            Ok(format!("Resumed session {session_id}"))
        }
        UiAction::ReloadConfig => match handle.reload_config() {
            Ok(dropped) => Ok(format!(
                "Reloaded the orchestrator config; sessions unenrolled: {}",
                dropped.len()
            )),
            Err(error) => anyhow::bail!(
                "The orchestrator config is not valid, so the orchestrator is off: {error}"
            ),
        },
    }
}

fn enroll_error(error: HandleError) -> &'static str {
    match error {
        HandleError::Enroll(EnrollError::UnknownProfile) => "the profile is not in the config",
        HandleError::Enroll(EnrollError::SessionNotLive) => "its terminal is not connected",
        HandleError::Enroll(EnrollError::DelegateUnavailable) => {
            "Delegate profiles are not available yet"
        }
        HandleError::ConfigUnavailable => "the orchestrator is off",
        HandleError::NoRuntime => "the server is not running",
        HandleError::JournalUnavailable => "the orchestrator journal could not be opened",
    }
}

#[cfg(test)]
#[path = "tray_support_tests.rs"]
mod tests;
