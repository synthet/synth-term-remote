use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

use anyhow::Context as _;
use clap::Parser;
use native_windows_gui as nwg;
use remote_control_server::launch::{self, Args};
use remote_control_server::orchestrator::OrchestratorHandle;
use remote_control_server::orchestrator::ui::{self, MenuChoice, UiAction};
use remote_control_server::tray_support::{
    COLUMNS, LogTail, SessionRow, cells, dashboard_url, enroll_items, lan_url,
    load_or_create_token, perform, session_rows,
};
use session_sharing_protocol::common::SessionId;
use winapi::shared::winerror::ERROR_ALREADY_EXISTS;
use winapi::um::errhandlingapi::GetLastError;
use winapi::um::shellapi::ShellExecuteW;
use winapi::um::synchapi::CreateMutexW;
use winapi::um::winuser::{
    FindWindowW, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
};

const TITLE: &str = "Synth Remote Control";
const WINDOW_CLASS: &str = "NativeWindowsGuiWindow";
const INSTANCE_MUTEX: &str = "Local\\SynthRemoteControlTray";
/// The icon's id in `assets/app.rc`.
const ICON_RESOURCE_ID: usize = 1;
/// How often the session list is drawn again, so that Age moves on.
const SESSIONS_REFRESH: Duration = Duration::from_secs(5);

enum Status {
    Starting,
    Running,
    Failed(String),
}

/// The context menu of one row. Fields drop in order, so the items go before their menus.
struct RowMenu {
    /// The row's session when the menu opened.
    session_id: SessionId,
    items: Vec<(nwg::MenuItem, MenuChoice)>,
    /// Destroyed with this value; never read.
    _enroll: nwg::Menu,
    menu: nwg::Menu,
}

#[derive(Default)]
struct App {
    /// Shown and copied: the LAN address when there is one, for a phone.
    url: String,
    /// Opened on this machine. Loopback counts as a secure context, so the PWA works there.
    local_url: String,
    token: String,
    status: Arc<Mutex<Option<Status>>>,
    /// Set once the orchestrator starts.
    orchestrator: Arc<Mutex<Option<OrchestratorHandle>>>,
    log: OnceCell<LogTail>,
    /// The rows the list shows, in its order.
    rows: RefCell<Vec<SessionRow>>,
    /// Kept after it closes: the event for the picked item comes later. Never borrow it, or
    /// `rows`, across a popup, which runs a message loop of its own.
    row_menu: RefCell<Option<Rc<RowMenu>>>,

    icon: nwg::Icon,
    window: nwg::Window,
    status_label: nwg::Label,
    open_button: nwg::Button,
    copy_url_button: nwg::Button,
    copy_token_button: nwg::Button,
    orchestrator_label: nwg::Label,
    session_list: nwg::ListView,
    log_box: nwg::TextBox,
    notice: nwg::Notice,
    sessions_notice: nwg::Notice,
    tray: nwg::TrayNotification,
    menu: nwg::Menu,
    menu_show: nwg::MenuItem,
    menu_open: nwg::MenuItem,
    menu_copy_token: nwg::MenuItem,
    menu_reload: nwg::MenuItem,
    menu_separator: nwg::MenuSeparator,
    menu_quit: nwg::MenuItem,
}

impl App {
    fn build(&mut self) -> Result<(), nwg::NwgError> {
        let resources = nwg::EmbedResource::load(None)?;
        nwg::Icon::builder()
            .source_embed(Some(&resources))
            .source_embed_id(ICON_RESOURCE_ID)
            .build(&mut self.icon)?;
        nwg::Window::builder()
            .flags(nwg::WindowFlags::WINDOW | nwg::WindowFlags::MINIMIZE_BOX)
            .size((900, 560))
            .center(true)
            .title(TITLE)
            .icon(Some(&self.icon))
            .build(&mut self.window)?;
        nwg::Label::builder()
            .parent(&self.window)
            .position((12, 12))
            .size((876, 24))
            .text("Starting...")
            .build(&mut self.status_label)?;
        for (button, text, x) in [
            (&mut self.open_button, "Open dashboard", 12),
            (&mut self.copy_url_button, "Copy URL", 172),
            (&mut self.copy_token_button, "Copy token", 332),
        ] {
            nwg::Button::builder()
                .parent(&self.window)
                .position((x, 44))
                .size((150, 30))
                .text(text)
                .build(button)?;
        }
        nwg::Label::builder()
            .parent(&self.window)
            .position((500, 50))
            .size((388, 24))
            .text(ui::status_line(None))
            .build(&mut self.orchestrator_label)?;
        nwg::ListView::builder()
            .parent(&self.window)
            .position((12, 84))
            .size((876, 220))
            .list_style(nwg::ListViewStyle::Detailed)
            .flags(
                nwg::ListViewFlags::VISIBLE
                    | nwg::ListViewFlags::TAB_STOP
                    | nwg::ListViewFlags::SINGLE_SELECTION,
            )
            .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT)
            .double_buffer(true)
            .build(&mut self.session_list)?;
        self.session_list.set_headers_enabled(true);
        for (text, width) in COLUMNS {
            self.session_list.insert_column(nwg::InsertListViewColumn {
                index: None,
                fmt: None,
                width: Some(width),
                text: Some(text.to_owned()),
            });
        }
        nwg::TextBox::builder()
            .parent(&self.window)
            .position((12, 314))
            .size((876, 234))
            .readonly(true)
            .flags(
                nwg::TextBoxFlags::VISIBLE
                    | nwg::TextBoxFlags::VSCROLL
                    | nwg::TextBoxFlags::AUTOVSCROLL,
            )
            .build(&mut self.log_box)?;
        nwg::Notice::builder()
            .parent(&self.window)
            .build(&mut self.notice)?;
        nwg::Notice::builder()
            .parent(&self.window)
            .build(&mut self.sessions_notice)?;
        nwg::TrayNotification::builder()
            .parent(&self.window)
            .icon(Some(&self.icon))
            .tip(Some(TITLE))
            .build(&mut self.tray)?;
        nwg::Menu::builder()
            .popup(true)
            .parent(&self.window)
            .build(&mut self.menu)?;
        for (item, text) in [
            (&mut self.menu_show, "Show window"),
            (&mut self.menu_open, "Open dashboard"),
            (&mut self.menu_copy_token, "Copy token"),
        ] {
            nwg::MenuItem::builder()
                .parent(&self.menu)
                .text(text)
                .build(item)?;
        }
        nwg::MenuItem::builder()
            .parent(&self.menu)
            .text("Reload orchestrator config")
            .disabled(true)
            .build(&mut self.menu_reload)?;
        nwg::MenuSeparator::builder()
            .parent(&self.menu)
            .build(&mut self.menu_separator)?;
        nwg::MenuItem::builder()
            .parent(&self.menu)
            .text("Quit")
            .build(&mut self.menu_quit)
    }

    fn collapse(&self) {
        self.window.set_visible(false);
    }

    fn reveal(&self) {
        self.window.restore();
        self.window.set_visible(true);
        self.refresh();
        if let Some(hwnd) = self.window.handle.hwnd() {
            // SAFETY: `hwnd` is this app's live window.
            unsafe { SetForegroundWindow(hwnd) };
        }
    }

    fn toggle(&self) {
        if self.window.visible() {
            self.collapse();
        } else {
            self.reveal();
        }
    }

    /// Shows the latest status and log. Runs on the UI thread.
    fn refresh(&self) {
        let (text, failed) = match self.status.lock().expect("status lock").as_ref() {
            Some(Status::Running) => (format!("Running at {}", self.url), false),
            Some(Status::Failed(error)) => (format!("Stopped: {error}"), true),
            Some(Status::Starting) | None => ("Starting...".to_owned(), false),
        };
        self.status_label.set_text(&text);
        self.tray.set_tip(&format!("{TITLE}\n{text}"));
        if self.window.visible()
            && let Some(log) = self.log.get()
        {
            self.log_box.set_text(&log.text());
            self.log_box.scroll_lastline();
        }
        self.refresh_sessions();
        // A failed server is otherwise invisible while the window is collapsed.
        if failed && !self.window.visible() {
            self.reveal();
        }
    }

    fn orchestrator(&self) -> Option<OrchestratorHandle> {
        self.orchestrator.lock().expect("orchestrator lock").clone()
    }

    /// Shows the orchestrator's state, its sessions and a balloon per new notice. Must not log:
    /// each log line brings another `refresh`.
    fn refresh_sessions(&self) {
        let handle = self.orchestrator();
        // Without a handle there is nothing to reload; a config added later needs a restart.
        self.menu_reload.set_enabled(handle.is_some());
        if self.window.visible() {
            let line = ui::status_line(handle.as_ref());
            if self.orchestrator_label.text() != line {
                self.orchestrator_label.set_text(line);
            }
            self.show_rows(session_rows(handle.as_ref(), SystemTime::now()));
        }
        for notice in handle.iter().flat_map(|handle| handle.drain_notices()) {
            if let Some((title, text)) = ui::balloon(&notice) {
                // Pass the title as it is: nwg 1.0.13 panics on one over 63 UTF-16 units.
                self.tray.show(
                    &text,
                    Some(&title),
                    // Windows shows no balloon for an icon of this size without LARGE_ICON.
                    Some(
                        nwg::TrayNotificationFlags::USER_ICON
                            | nwg::TrayNotificationFlags::LARGE_ICON,
                    ),
                    Some(&self.icon),
                );
            }
        }
    }

    /// Draws only what changed, so the list keeps its selection and scroll position.
    fn show_rows(&self, rows: Vec<SessionRow>) {
        let old = self.rows.replace(rows.clone());
        let item = |column: usize, text: &str| nwg::InsertListViewItem {
            index: None,
            column_index: column as i32,
            text: Some(text.to_owned()),
        };
        let ids = |rows: &[SessionRow]| -> Vec<SessionId> {
            rows.iter().map(|row| row.text.session_id).collect()
        };
        if ids(&old) == ids(&rows) {
            for (index, (old, new)) in old.iter().zip(&rows).enumerate() {
                let texts = cells(&old.text).into_iter().zip(cells(&new.text));
                for (column, (old, new)) in texts.enumerate() {
                    if old != new {
                        self.session_list.update_item(index, item(column, new));
                    }
                }
            }
        } else {
            self.session_list.clear();
            for row in &rows {
                let texts = cells(&row.text);
                let items: Vec<_> = (0..).zip(texts).map(|(i, text)| item(i, text)).collect();
                self.session_list.insert_items_row(None, &items);
            }
        }
    }

    /// Opens the context menu of the row at `index`. Its items act on the session shown there now,
    /// even if the list changes while the menu is open.
    fn open_row_menu(&self, index: usize) {
        let row = self.rows.borrow().get(index).cloned();
        let (Some(row), Some(handle)) = (row, self.orchestrator()) else {
            return;
        };
        match self.build_row_menu(&row, &handle) {
            Ok(menu) => {
                let menu = Rc::new(menu);
                let closed = self.row_menu.replace(Some(menu.clone()));
                drop(closed);
                let (x, y) = nwg::GlobalCursor::position();
                menu.menu.popup(x, y);
            }
            Err(error) => log::error!("Cannot open the session menu: {error}"),
        }
    }

    fn build_row_menu(
        &self,
        row: &SessionRow,
        handle: &OrchestratorHandle,
    ) -> Result<RowMenu, nwg::NwgError> {
        let profiles = enroll_items(&handle.profiles());
        let mut menu = nwg::Menu::default();
        nwg::Menu::builder()
            .popup(true)
            .parent(&self.window)
            .build(&mut menu)?;
        let mut enroll = nwg::Menu::default();
        nwg::Menu::builder()
            .parent(&menu)
            .text("Enroll as")
            .disabled(!row.menu.enroll || profiles.is_empty())
            .build(&mut enroll)?;
        let mut items = Vec::new();
        let mut add = |parent: &nwg::Menu, text: &str, enabled: bool, choice: MenuChoice| {
            let mut item = nwg::MenuItem::default();
            nwg::MenuItem::builder()
                .parent(parent)
                .text(text)
                .disabled(!enabled)
                .build(&mut item)?;
            items.push((item, choice));
            Ok::<(), nwg::NwgError>(())
        };
        for profile in profiles {
            add(&enroll, &profile.label, profile.enabled, profile.choice)?;
        }
        add(&menu, "Unenroll", row.menu.unenroll, MenuChoice::Unenroll)?;
        add(&menu, "Take over", row.menu.take_over, MenuChoice::TakeOver)?;
        add(&menu, "Resume", row.menu.resume, MenuChoice::Resume)?;
        Ok(RowMenu {
            session_id: row.text.session_id,
            items,
            _enroll: enroll,
            menu,
        })
    }

    /// The action behind an item of the last opened context menu.
    fn row_action(&self, handle: nwg::ControlHandle) -> Option<UiAction> {
        let menu = self.row_menu.borrow();
        let menu = menu.as_ref()?;
        let (_, choice) = menu.items.iter().find(|(item, _)| item.handle == handle)?;
        Some(ui::action(choice.clone(), menu.session_id))
    }

    fn act(&self, action: UiAction) {
        let Some(handle) = self.orchestrator() else {
            return;
        };
        match perform(&handle, action) {
            Ok(done) => log::info!("{done}"),
            Err(error) => {
                log::error!("{error:#}");
                // The tray menu works while the window, which shows the error, is collapsed.
                self.reveal();
            }
        }
        // A reload that drops no session tells nobody.
        self.refresh_sessions();
    }

    fn copy(&self, what: &str, text: &str) {
        nwg::Clipboard::set_data_text(&self.window, text);
        log::info!("Copied the {what} to the clipboard");
    }

    fn open_dashboard(&self) {
        let operation = wide("open");
        let url = wide(&self.local_url);
        // SAFETY: both strings are nul-terminated and outlive the call.
        unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation.as_ptr(),
                url.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn handle_event(&self, event: nwg::Event, data: &nwg::EventData, handle: nwg::ControlHandle) {
        use nwg::Event as E;

        match event {
            E::OnWindowClose if handle == self.window.handle => {
                if let nwg::EventData::OnWindowClose(close) = data {
                    close.close(false);
                }
                self.collapse();
            }
            E::OnWindowMinimize if handle == self.window.handle => self.collapse(),
            E::OnNotice if handle == self.notice.handle => self.refresh(),
            E::OnNotice if handle == self.sessions_notice.handle => self.refresh_sessions(),
            E::OnListViewRightClick if handle == self.session_list.handle => {
                // Off the rows, the index is out of range.
                let (row, _) = data.on_list_view_item_index();
                self.open_row_menu(row);
            }
            E::OnMousePress(nwg::MousePressEvent::MousePressLeftUp)
                if handle == self.tray.handle =>
            {
                self.toggle();
            }
            E::OnContextMenu if handle == self.tray.handle => {
                let (x, y) = nwg::GlobalCursor::position();
                self.menu.popup(x, y);
            }
            E::OnButtonClick if handle == self.open_button.handle => self.open_dashboard(),
            E::OnButtonClick if handle == self.copy_url_button.handle => {
                self.copy("URL", &self.url);
            }
            E::OnButtonClick if handle == self.copy_token_button.handle => {
                self.copy("token", &self.token);
            }
            E::OnMenuItemSelected if handle == self.menu_show.handle => self.reveal(),
            E::OnMenuItemSelected if handle == self.menu_open.handle => self.open_dashboard(),
            E::OnMenuItemSelected if handle == self.menu_copy_token.handle => {
                self.copy("token", &self.token);
            }
            E::OnMenuItemSelected if handle == self.menu_reload.handle => {
                self.act(UiAction::ReloadConfig);
            }
            E::OnMenuItemSelected if handle == self.menu_quit.handle => {
                nwg::stop_thread_dispatch();
            }
            E::OnMenuItemSelected => {
                if let Some(action) = self.row_action(handle) {
                    self.act(action);
                }
            }
            _ => {}
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Claims the single-instance mutex, which stays held until the process exits.
fn is_first_instance() -> bool {
    let name = wide(INSTANCE_MUTEX);
    // SAFETY: `name` is nul-terminated and outlives the call.
    let (mutex, error) = unsafe {
        let mutex = CreateMutexW(ptr::null_mut(), 0, name.as_ptr());
        (mutex, GetLastError())
    };
    mutex.is_null() || error != ERROR_ALREADY_EXISTS
}

/// Brings up the window of the instance that is already running, even if it is collapsed.
fn reveal_running_instance() {
    let class = wide(WINDOW_CLASS);
    let title = wide(TITLE);
    // SAFETY: both strings are nul-terminated and outlive the call, and null windows are skipped.
    unsafe {
        let window = FindWindowW(class.as_ptr(), title.as_ptr());
        if !window.is_null() {
            ShowWindow(window, SW_RESTORE);
            SetForegroundWindow(window);
        }
    }
}

fn data_dir() -> anyhow::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(base).join("SynthRemoteControl"))
}

/// Runs the server on its own thread. The thread ends with the process, so Quit needs no shutdown
/// step: sessions live in memory and terminals reconnect on their own.
fn spawn_server(
    args: Args,
    token: String,
    dir: PathBuf,
    status: Arc<Mutex<Option<Status>>>,
    orchestrator: Arc<Mutex<Option<OrchestratorHandle>>>,
    notice: nwg::NoticeSender,
    sessions_notice: nwg::NoticeSender,
) {
    std::thread::spawn(move || {
        let set_status = |new: Status| {
            *status.lock().expect("status lock") = Some(new);
            notice.notice();
        };
        let result = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("starting the async runtime")
            .and_then(|runtime| {
                runtime.block_on(async {
                    let listener = launch::bind(&args).await?;
                    set_status(Status::Running);
                    let on_orchestrator = move |handle: OrchestratorHandle| {
                        handle.on_change(move || sessions_notice.notice());
                        *orchestrator.lock().expect("orchestrator lock") = Some(handle);
                        sessions_notice.notice();
                    };
                    launch::serve(
                        listener,
                        &args,
                        token,
                        Some(Path::new(&dir)),
                        std::future::pending(),
                        on_orchestrator,
                    )
                    .await
                })
            });
        if let Err(error) = result {
            log::error!("{error:#}");
            set_status(Status::Failed(format!("{error:#}")));
        }
    });
}

fn start() -> anyhow::Result<()> {
    let args = Args::try_parse().map_err(|e| anyhow::anyhow!("{e}"))?;
    let dir = data_dir()?;
    let token = match args.configured_token()? {
        Some(token) => token,
        None => load_or_create_token(&dir.join("token"))?,
    };

    nwg::init().context("starting the Windows UI")?;
    nwg::Font::set_global_family("Segoe UI").context("setting the UI font")?;

    let mut app = App {
        url: lan_url(args.bind).unwrap_or_else(|| dashboard_url(args.bind)),
        local_url: dashboard_url(args.bind),
        token: token.clone(),
        status: Arc::new(Mutex::new(Some(Status::Starting))),
        ..App::default()
    };
    app.build().context("building the window")?;
    let app = Rc::new(app);

    // A notice sent from the UI thread is handled before the call returns. The hub logs with its
    // lock held, also when the UI thread enrolls, and showing the sessions takes that lock. So
    // another thread sends the notice.
    let notice = app.notice.sender();
    let (written, writes) = mpsc::channel();
    std::thread::spawn(move || {
        while writes.recv().is_ok() {
            // One notice covers every line written so far.
            while writes.try_recv().is_ok() {}
            notice.notice();
        }
    });
    let log = LogTail::create(&dir.join("server.log"), move || {
        let _ = written.send(());
    })?;
    let _ = app.log.set(log.clone());
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .write_style(env_logger::WriteStyle::Never)
        .target(env_logger::Target::Pipe(Box::new(log)))
        .init();

    let weak = Rc::downgrade(&app);
    let handler = nwg::full_bind_event_handler(&app.window.handle, move |event, data, handle| {
        if let Some(app) = weak.upgrade() {
            app.handle_event(event, &data, handle);
        }
    });

    app.window.set_visible(true);
    spawn_server(
        args,
        token,
        dir.clone(),
        app.status.clone(),
        app.orchestrator.clone(),
        app.notice.sender(),
        app.sessions_notice.sender(),
    );
    let tick = app.sessions_notice.sender();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(SESSIONS_REFRESH);
            tick.notice();
        }
    });
    nwg::dispatch_thread_events();

    nwg::unbind_event_handler(&handler);
    Ok(())
}

pub fn run() {
    if !is_first_instance() {
        reveal_running_instance();
        return;
    }
    if let Err(error) = start() {
        nwg::error_message(TITLE, &format!("{error:#}"));
    }
}
