#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod services;
mod shell;
#[cfg(test)]
mod tests;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod ui;
use gitboost::desktop::{self, Desktop};
use services::Services;

use gitboost::{core::AppCore, downloads, models::*};
use iced::{
    futures::SinkExt, keyboard, widget::text_editor, window, Element, Font, Size, Subscription,
    Task, Theme,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const ICON: &[u8] = include_bytes!("../icons/128x128.png");
#[cfg(target_os = "macos")]
// Use a proportional Latin face. Advanced shaping selects the system CJK
// fallback per script, including on macOS versions with hidden PingFang faces.
const FONT: Font = Font::with_name("Helvetica Neue");
#[cfg(windows)]
const FONT: Font = Font::with_name("Microsoft YaHei UI");
#[cfg(not(any(windows, target_os = "macos")))]
const FONT: Font = Font::with_name("Noto Sans CJK SC");
const MAIN_SIZE: Size = Size::new(380., 520.);
const DEFAULT_SIZE: Size = Size::new(960., 660.);
const MIN_SIZE: Size = Size::new(820., 580.);

#[cfg(any(windows, test))]
fn fit_window(work: Size, target: Size) -> Size {
    // Reserve room for the system title bar, resize borders and a little space
    // between the frame and the edges of the desktop.
    Size::new(
        (work.width - 32.).clamp(1., target.width),
        (work.height - 64.).clamp(1., target.height),
    )
}

#[cfg(windows)]
fn initial_window(target: Size) -> (Size, window::Position) {
    use windows_sys::Win32::{
        Foundation::RECT,
        UI::{
            HiDpi::GetDpiForSystem,
            WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA},
        },
    };
    let mut area = RECT::default();
    // SAFETY: SPI_GETWORKAREA writes one RECT to the supplied buffer.
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) } == 0 {
        return (target, window::Position::Centered);
    }
    // SAFETY: GetDpiForSystem has no arguments or preconditions.
    let scale = unsafe { GetDpiForSystem() }.max(96) as f32 / 96.;
    let work = Size::new(
        (area.right - area.left) as f32 / scale,
        (area.bottom - area.top) as f32 / scale,
    );
    let size = fit_window(work, target);
    let origin = iced::Point::new(
        area.left as f32 / scale + (work.width - size.width) / 2. - 8.,
        area.top as f32 / scale + (work.height - size.height) / 2. - 20.,
    );
    (size, window::Position::Specific(origin))
}

#[cfg(target_os = "macos")]
fn release_window_memory() {
    use iced::advanced::graphics::text::{cosmic_text, font_system};

    // Iced drops the last window's compositor, but its process-wide text
    // system still holds shaped fonts and shared mappings of font collections.
    // Keep the face IDs, locale and embedded fonts across the next open.
    if let Ok(mut fonts) = font_system().write() {
        let system = fonts.raw();
        let mut db = system.db().clone();
        for face in system.db().faces() {
            if matches!(face.source, cosmic_text::fontdb::Source::SharedFile(..)) {
                db.make_face_data_unshared(face.id);
            }
        }
        *system = cosmic_text::FontSystem::new_with_locale_and_db(system.locale().into(), db);
    }

    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: libSystem documents NULL and 0 as a request to release unused
    // pages across all malloc zones, with no byte limit.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

fn system_profile(args: impl IntoIterator<Item = std::ffi::OsString>) -> bool {
    !args.into_iter().any(|arg| arg == "--isolated")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let system_git = system_profile(std::env::args_os().skip(1));
    let background = std::env::args_os().any(|arg| arg == "--background");
    let root = desktop::profile_path(system_git)?;
    #[cfg(windows)]
    if std::env::args_os().any(|arg| arg == "--remove-entries") {
        // MSI and NSIS may coexist. Only remove Run entries pointing to this executable.
        let exe = std::env::current_exe()?;
        use winreg::{
            enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE},
            RegKey,
        };
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            KEY_READ | KEY_WRITE,
        ) {
            for (name, args) in [
                ("GitBoost", "--background"),
                ("GitBoostIsolated", "--background --isolated"),
            ] {
                if key
                    .get_value::<String, _>(name)
                    .is_ok_and(|value| value == format!("\"{}\" {args}", exe.display()))
                {
                    key.delete_value(name)?;
                }
            }
        }
        if system_git
            && root.join("entrypoints.json").exists()
            && let Ok(entries) = shell::Entries::current()
        {
            let core = AppCore::new(root)?;
            entries.apply(shell::Mode::Remove)?;
            core.restore_git_config()?;
        }
        return Ok(());
    }
    #[cfg(windows)]
    let foreground = if system_git {
        let Some(event) = tray::claim_instance(background)? else {
            return Ok(());
        };
        Some(Arc::new(event))
    } else {
        None
    };
    let _profile_lock = desktop::lock_profile(&root)?;
    // Only the optional isolated profile overrides the Git environment.
    if !system_git {
        // SAFETY: startup is still single-threaded, before Iced, Tokio or any workers.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", root.join("global.gitconfig"));
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        }
    }
    let core = match AppCore::new(root) {
        Ok(core) => Arc::new(core),
        Err(error) if gitboost_core::load_error().is_some() => {
            eprintln!("{error}");
            #[cfg(windows)]
            let (size, position) = initial_window(MAIN_SIZE);
            #[cfg(not(windows))]
            let (size, position) = (MAIN_SIZE, window::Position::Centered);
            iced::application(move || error.clone(), |_: &mut String, _: ()| {}, ui::fatal)
                .title("GitBoost")
                .window_size(size)
                .position(position)
                .resizable(false)
                .default_font(FONT)
                .run()?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    // AppKit's Quit menu and Cmd+Q can terminate the process without returning
    // from the event loop. Remove the loopback rule synchronously on that path.
    #[cfg(target_os = "macos")]
    let _termination_observer = {
        use objc2_foundation::{NSNotification, NSNotificationCenter};
        let core = core.clone();
        let cleanup = block2::RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
            core.shutdown();
        });
        // SAFETY: the center copies the block, which owns its thread-safe core.
        // A nil queue runs it synchronously on the posting thread.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(objc2_app_kit::NSApplicationWillTerminateNotification),
                None,
                None,
                &cleanup,
            )
        }
    };
    iced::daemon(
        move || {
            let (sender, events) = iced::futures::channel::mpsc::unbounded();
            #[cfg(windows)]
            if let Some(event) = foreground.clone() {
                tray::listen_for_launches(event, sender.clone());
            }
            let services = Services::new(core.clone(), system_git, sender);
            let mut app = App::new(services);
            let open = if background {
                Task::done(Message::Opened)
            } else {
                app.show()
            };
            let load = app.run(Job::Startup);
            (
                app,
                Task::batch([open, load, Task::run(events, |event| event)]),
            )
        },
        App::update,
        App::view,
    )
    .title(|app: &App, id| {
        String::from(if app.settings_window == Some(id) {
            "GitBoost 设置"
        } else if app.services.system_git {
            "GitBoost"
        } else {
            "GitBoost（独立配置）"
        })
    })
    .theme(|_: &App, _| Theme::Light)
    .default_font(FONT)
    .subscription(App::subscription)
    .run()?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Routes,
    Nodes,
    Usage,
    Diagnostics,
    Settings,
}

#[derive(Debug, PartialEq, Eq)]
enum MainDialog {
    Download,
    Consent,
    Conflict(String),
}

enum Dialog {
    Retry(shell::Entries),
    Discovery,
    Notices,
    Import {
        editor: text_editor::Content,
        feedback: Option<ImportResult>,
    },
    Edit(String),
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, Copy)]
enum Picker {
    Import,
    Export,
    Repository,
}

#[derive(Debug, Clone)]
enum Job {
    Startup,
    Load,
    ReadLog,
    Mcp(bool),
    Retry(bool),
    Detect,
    #[cfg(any(windows, target_os = "macos"))]
    Login(bool),
    Acceleration(bool),
    Consent,
    ReplaceTrace,
    Restore,
    Scope(RouteScope),
    ConfirmAllowlist,
    Discovery(bool),
    Add(String),
    Remove(String),
    TestAll,
    CheckPool,
    Test(String),
    Refresh,
    Diagnose(String),
    Download(String, Vec<String>),
    Usage(bool),
    Clear,
    Save(u32, String),
    Import(String),
    #[cfg(any(test, windows, target_os = "macos"))]
    ImportFile(PathBuf),
    Export(Option<PathBuf>),
    Rename(String, String),
    EnableNode(String, bool),
    DeleteNode(String),
    Link(&'static str),
}

#[derive(Debug, Clone)]
enum ResultData {
    Snapshot(AppSnapshot),
    Access(AppSnapshot, String),
    Conflict(String),
    Report(DiagnosticReport),
    Download(DownloadAttempt),
    Imported(ImportResult),
    Note(String),
}

impl Job {
    fn execute(
        &self,
        services: &Services,
        progress: impl Fn(usize, usize) + Sync,
    ) -> Result<ResultData, String> {
        let core = &services.core;
        let snapshot = match self {
            Self::Startup => services.start()?,
            Self::ReadLog => return Ok(ResultData::Note(String::new())),
            Self::Mcp(enabled) => services.toggle_mcp(*enabled)?,
            #[cfg(any(windows, target_os = "macos"))]
            Self::Login(enabled) => {
                services.toggle_autostart(*enabled)?;
                return Ok(ResultData::Note("登录启动项已更新".into()));
            }
            Self::Load => core.snapshot()?,
            Self::Consent | Self::Acceleration(true) | Self::ReplaceTrace => {
                if matches!(self, Self::Consent) {
                    core.acknowledge_consent()?;
                }
                let replace = matches!(self, Self::ReplaceTrace);
                if !replace && let Some(target) = core.trace2_target_conflict()? {
                    return Ok(ResultData::Conflict(target));
                }
                core.enable_with_progress(replace, progress)?
            }
            Self::Acceleration(false) => core.set_acceleration(false, false)?,
            Self::Restore => {
                if services.system_git
                    && desktop::profile_path(true)?
                        .join("entrypoints.json")
                        .exists()
                {
                    shell::Entries::current()?.apply(shell::Mode::Remove)?;
                }
                core.restore_git_config()?
            }
            Self::Retry(enabled) => {
                if services.system_git {
                    let entries = shell::Entries::current()?;
                    entries.apply(if *enabled {
                        shell::Mode::Enable
                    } else {
                        shell::Mode::Explicit
                    })?;
                    let snapshot = core.set_smart_retry(*enabled)?;
                    let status = if *enabled {
                        entries.detect()
                    } else {
                        "未接入，请重开终端或运行 hash -r".into()
                    };
                    return Ok(ResultData::Access(snapshot, status));
                }
                core.set_smart_retry(*enabled)?
            }
            Self::Detect => {
                return Ok(ResultData::Access(
                    core.snapshot()?,
                    shell::Entries::current()?.detect(),
                ));
            }
            Self::Scope(scope) => core.set_route_scope(*scope, false)?,
            Self::ConfirmAllowlist => core.set_route_scope(RouteScope::Allowlist, true)?,
            Self::Discovery(enabled) => core.set_auto_discover_public_repos(*enabled)?,
            Self::Add(url) => core.add_route(url)?,
            Self::Remove(id) => core.delete_route(id)?,
            Self::TestAll => {
                core.test_all_nodes_or_join_with_progress(progress)?;
                core.snapshot()?
            }
            Self::CheckPool => {
                core.test_background_nodes_with_progress(progress)?;
                core.snapshot()?
            }
            Self::Test(id) => {
                core.test_node(id)?;
                core.snapshot()?
            }
            Self::Refresh => {
                let changed = core.refresh_system_nodes()?;
                return Ok(ResultData::Note(
                    if changed {
                        "系统线路已更新"
                    } else {
                        "系统线路已是最新"
                    }
                    .into(),
                ));
            }
            Self::Diagnose(path) => {
                let path = path.trim();
                return core
                    .diagnostics((!path.is_empty()).then(|| Path::new(path)))
                    .map(ResultData::Report);
            }
            Self::Download(url, excluded) => {
                let (targets, more) = core.prepare_download_batch(url, excluded)?;
                return downloads::open_batch(targets, more).map(ResultData::Download);
            }
            Self::Usage(enabled) => core.set_usage_logging(*enabled)?,
            Self::Clear => core.clear_logs()?,
            Self::Save(minutes, level) => core.update_settings(*minutes, level)?,
            Self::Import(input) => return core.import_nodes(input).map(ResultData::Imported),
            #[cfg(any(test, windows, target_os = "macos"))]
            Self::ImportFile(path) => return core.import_node_file(path).map(ResultData::Imported),
            Self::Rename(id, name) => core.rename_node(id, name)?,
            Self::EnableNode(id, enabled) => core.set_node_enabled(id, *enabled)?,
            Self::DeleteNode(id) => core.delete_node(id)?,
            Self::Export(destination) => {
                let file = match destination {
                    Some(path) => path.clone(),
                    None => dirs::download_dir()
                        .ok_or("无法定位下载目录")?
                        .join(format!("GitBoost-{}.json", uuid::Uuid::new_v4())),
                };
                core.export_nodes(&file)?;
                return Ok(ResultData::Note(format!("已导出到 {}", file.display())));
            }
            Self::Link(url) => {
                downloads::open_in_browser(url)?;
                return Ok(ResultData::Note(String::new()));
            }
        };
        Ok(ResultData::Snapshot(snapshot))
    }
}

#[derive(Debug, Clone)]
struct Completion {
    result: Result<ResultData, String>,
    snapshot: Option<AppSnapshot>,
    usage: Result<UsageLogSnapshot, String>,
}

#[derive(Debug, Clone)]
enum Message {
    External(Box<AppSnapshot>),
    UsageChanged,
    ProbeFailed(String, bool),
    Notices,
    EnableDiscovery,
    Error(String),
    Exit,
    Opened,
    Closed(window::Id),
    Focus(window::Id, bool),
    Paste(window::Id),
    Pasted(window::Id, Option<String>),
    Download,
    CloseMainDialog,
    Escape(window::Id),
    #[cfg(target_os = "macos")]
    ReleaseWindowMemory,
    #[cfg(any(windows, target_os = "macos"))]
    Tray(tray::Event),
    Go(Page),
    Run(Job),
    Progress(usize, usize),
    Finished(Box<Completion>),
    Route(String),
    Search(String),
    Url(String),
    Path(String),
    Minutes(u32),
    Level(&'static str),
    EditNode(String),
    AddNodes,
    EditImport(text_editor::Action),
    SubmitImport,
    #[cfg(any(windows, target_os = "macos"))]
    Pick(Picker),
    #[cfg(any(windows, target_os = "macos"))]
    Picked(window::Id, Picker, Option<PathBuf>),
    Input(String),
    Cancel,
    Copy(String),
    Dismiss,
    Expire(u64),
}

struct App {
    services: Services,
    #[cfg(any(windows, target_os = "macos"))]
    login: Result<bool, String>,
    reload_pending: bool,
    check_pending: bool,
    #[cfg(any(windows, target_os = "macos"))]
    picking: bool,
    window: Option<window::Id>,
    settings_window: Option<window::Id>,
    focused_window: Option<window::Id>,
    notice_window: Option<window::Id>,
    job_window: Option<window::Id>,
    main_dialog: Option<MainDialog>,
    core_error: Option<String>,
    #[cfg(any(windows, target_os = "macos"))]
    tray: Option<tray::Tray>,
    page: Page,
    snapshot: Option<AppSnapshot>,
    busy: Option<Job>,
    progress: Option<(usize, usize)>,
    dialog: Option<Dialog>,
    access: String,
    wrapper: Option<String>,
    input: String,
    notice: Option<(String, bool)>,
    revision: u64,
    route: String,
    filter: String,
    url: String,
    attempted: Vec<String>,
    download: Option<DownloadAttempt>,
    path: String,
    report: Option<DiagnosticReport>,
    usage: Option<UsageLogSnapshot>,
    minutes: u32,
    level: &'static str,
}

impl App {
    fn new(services: Services) -> Self {
        Self {
            #[cfg(any(windows, target_os = "macos"))]
            login: services.autostart(),
            services,
            reload_pending: false,
            check_pending: false,
            #[cfg(any(windows, target_os = "macos"))]
            picking: false,
            window: None,
            settings_window: None,
            focused_window: None,
            notice_window: None,
            job_window: None,
            main_dialog: None,
            core_error: None,
            page: Page::Settings,
            snapshot: None,
            busy: None,
            progress: None,
            #[cfg(any(windows, target_os = "macos"))]
            tray: None,
            dialog: None,
            access: "需重开终端，请检测新会话".into(),
            wrapper: None,
            input: String::new(),
            notice: None,
            revision: 0,
            route: String::new(),
            filter: String::new(),
            url: String::new(),
            attempted: vec![],
            download: None,
            path: String::new(),
            report: None,
            usage: None,
            minutes: DEFAULT_HEALTH_CHECK_MINUTES,
            level: "info",
        }
    }

    fn show(&mut self) -> Task<Message> {
        self.show_window(false)
    }

    #[cfg(target_os = "macos")]
    fn sync_dock_visibility(&self) {
        use objc2_app_kit::{NSApp, NSApplicationActivationPolicy as Policy};

        let app = NSApp(objc2::MainThreadMarker::new().expect("AppKit event thread"));
        let policy = if self.window.is_some() || self.settings_window.is_some() {
            Policy::Regular
        } else {
            Policy::Accessory
        };
        if app.activationPolicy() != policy {
            app.setActivationPolicy(policy);
        }
    }

    fn show_window(&mut self, settings: bool) -> Task<Message> {
        let slot = if settings {
            &mut self.settings_window
        } else {
            &mut self.window
        };
        if let Some(id) = *slot {
            if self.notice.is_some() && self.notice_window.is_none() {
                self.notice_window = Some(id);
            }
            let restore = window::minimize(id, false).chain(window::gain_focus(id));
            // winit skips focus while a window is hidden or still animating
            // out of the Dock. Activate the app independently of that state.
            #[cfg(target_os = "macos")]
            let restore = window::run(id, |_| {
                let main = objc2::MainThreadMarker::new().expect("AppKit window thread");
                let app = objc2_app_kit::NSApp(main);
                if app.isHidden() {
                    app.unhide(None);
                }
                if objc2::available!(macos = 14.0) {
                    app.activate();
                } else {
                    #[allow(deprecated)]
                    app.activateIgnoringOtherApps(true);
                }
            })
            .discard()
            .chain(restore);
            return restore;
        }
        let target = if settings { DEFAULT_SIZE } else { MAIN_SIZE };
        #[cfg(windows)]
        let (size, position) = initial_window(target);
        #[cfg(not(windows))]
        let (size, position) = (target, window::Position::Centered);
        let (id, open) = window::open(window::Settings {
            size,
            resizable: settings,
            min_size: Some(if settings { MIN_SIZE.min(size) } else { size }),
            max_size: (!settings).then_some(size),
            position,
            icon: image::load_from_memory(ICON).ok().and_then(|i| {
                window::icon::from_rgba(i.to_rgba8().into_raw(), i.width(), i.height()).ok()
            }),
            #[cfg(target_os = "macos")]
            platform_specific: window::settings::PlatformSpecific {
                title_hidden: true,
                titlebar_transparent: true,
                fullsize_content_view: true,
            },
            ..Default::default()
        });
        *slot = Some(id);
        // Restore regular activation before AppKit orders the new window front.
        #[cfg(target_os = "macos")]
        if self.tray.is_some() {
            self.sync_dock_visibility();
        }
        if self.notice.is_some() && self.notice_window.is_none() {
            self.notice_window = Some(id);
        }
        let opened = open.map(|_| Message::Opened);
        // On macOS a window recreated from the status item can be visible
        // without activating the application. Request focus once it is visible.
        #[cfg(target_os = "macos")]
        let opened = opened.chain(window::gain_focus(id));
        opened
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            window::close_events().map(Message::Closed),
            iced::event::listen_with(|event, status, id| match event {
                iced::Event::Window(window::Event::Focused) => Some(Message::Focus(id, true)),
                iced::Event::Window(window::Event::Unfocused) => Some(Message::Focus(id, false)),
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Escape),
                    ..
                }) => Some(Message::Escape(id)),
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Character(c),
                    modifiers,
                    repeat: false,
                    ..
                }) if status == iced::event::Status::Ignored
                    && modifiers == keyboard::Modifiers::COMMAND
                    && c.eq_ignore_ascii_case("v") =>
                {
                    Some(Message::Paste(id))
                }
                _ => None,
            }),
        ];
        if let Some(s) = &self.snapshot {
            let mins = s.settings.health_check_minutes;
            if mins > 0 {
                subs.push(
                    iced::time::every(Duration::from_secs(u64::from(mins) * 60))
                        .map(|_| Message::Run(Job::CheckPool)),
                );
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        subs.push(Subscription::run(tray::events).map(Message::Tray));
        Subscription::batch(subs)
    }

    fn run(&mut self, job: Job) -> Task<Message> {
        if self.busy.is_some() {
            return Task::none();
        }
        if matches!(job, Job::Retry(true)) && self.services.system_git {
            if let Some(Dialog::Retry(confirmed)) = &self.dialog {
                match shell::Entries::current() {
                    Ok(entries) if entries.preview() == confirmed.preview() => self.dialog = None,
                    _ => return self.notify("终端配置已变化，请重新确认。", true),
                }
            } else {
                match shell::Entries::current() {
                    Ok(entries) => self.dialog = Some(Dialog::Retry(entries)),
                    Err(error) => return self.notify(error, true),
                }
                return Task::none();
            }
        }
        if matches!(job, Job::Acceleration(true))
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| !s.settings.has_consent())
        {
            self.main_dialog = Some(MainDialog::Consent);
            return Task::none();
        }
        if matches!(job, Job::Scope(RouteScope::Allowlist))
            && self.snapshot.as_ref().is_some_and(|s| {
                s.settings.acceleration_enabled
                    && s.settings.auto_discover_public_repos
                    && !s.settings.discovery_consent
            })
        {
            self.dialog = Some(Dialog::Discovery);
            return Task::none();
        }
        if matches!(job, Job::Consent | Job::ReplaceTrace)
            || (matches!(job, Job::Restore)
                && matches!(self.main_dialog, Some(MainDialog::Conflict(_))))
        {
            self.main_dialog = None;
        }
        if matches!(job, Job::ConfirmAllowlist | Job::Discovery(true)) {
            self.dialog = None;
        }
        if matches!(&job, Job::Download(_, excluded) if excluded.is_empty()) {
            self.attempted.clear();
            self.download = None;
        }
        if !matches!(job, Job::Load | Job::ReadLog | Job::CheckPool) {
            self.notice = None;
            self.notice_window = None;
        }
        self.job_window = match job {
            Job::Acceleration(_) | Job::Download(..) | Job::Consent | Job::ReplaceTrace => {
                self.window
            }
            _ => self.focused_window.or(self.window).or(self.settings_window),
        };
        self.busy = Some(job.clone());
        let services = self.services.clone();
        // Git, disk and blocking HTTP operations must never run on the window thread.
        let stream = iced::stream::channel(32, async move |mut tx| {
            let progress = tx.clone();
            let result = tokio::task::spawn_blocking(move || {
                let core = &services.core;
                let result = job.execute(&services, |n, total| {
                    let _ = progress.clone().try_send(Message::Progress(n, total));
                });
                // Refresh after partial mutations too (e.g. some imported nodes were rejected).
                let snapshot = if result.is_err()
                    || matches!(job, Job::Refresh)
                    || matches!(result, Ok(ResultData::Imported(_)))
                {
                    core.snapshot().ok()
                } else {
                    None
                };
                Completion {
                    result,
                    snapshot,
                    usage: core.usage_log(),
                }
            })
            .await
            .unwrap_or_else(|e| Completion {
                result: Err(format!("后台任务失败：{e}")),
                snapshot: None,
                usage: Err(e.to_string()),
            });
            let _ = tx.send(Message::Finished(Box::new(result))).await;
        });
        Task::run(stream, |message| message)
    }

    fn clear_notice(&mut self, window: Option<window::Id>) {
        if window.is_some() && self.notice_window == window {
            self.notice = None;
            self.notice_window = None;
        }
    }

    fn notify(&mut self, text: impl Into<String>, error: bool) -> Task<Message> {
        self.notice_window = self
            .job_window
            .filter(|id| Some(*id) == self.window || Some(*id) == self.settings_window)
            .or(self.focused_window)
            .or(self.window)
            .or(self.settings_window);
        let text = text.into();
        if error && let Some(core_error) = gitboost_core::load_error() {
            self.core_error = Some(core_error);
        }
        self.revision += 1;
        let revision = self.revision;
        self.notice = Some((text, error));
        if error {
            Task::none()
        } else {
            Task::perform(
                async { tokio::time::sleep(Duration::from_secs(4)).await },
                move |_| Message::Expire(revision),
            )
        }
    }

    fn apply_snapshot(&mut self, s: AppSnapshot) {
        if self.snapshot.is_none() {
            self.minutes = s.settings.health_check_minutes;
            self.level = match s.settings.log_level.as_str() {
                "debug" => "debug",
                "error" => "error",
                _ => "info",
            };
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(tray) = &self.tray {
            tray.refresh(&s);
        }
        self.snapshot = Some(s);
    }

    fn finish(&mut self, completion: Completion) -> Task<Message> {
        // A full probe during first activation also satisfies a deferred tick.
        if self.progress.take().is_some() && completion.result.is_ok() {
            self.check_pending = false;
        }
        let job = self.busy.take();
        #[cfg(any(windows, target_os = "macos"))]
        if matches!(job, Some(Job::Login(_))) {
            self.login = self.services.autostart();
        }
        if let Some(s) = completion.snapshot {
            self.apply_snapshot(s)
        }
        let log_error = match completion.usage {
            Ok(log) => {
                self.usage = Some(log);
                None
            }
            Err(error) => Some(error),
        };
        let note = match completion.result {
            Err(e) => return self.notify(e, true),
            Ok(ResultData::Access(s, status)) => {
                self.wrapper = shell::Entries::current()
                    .ok()
                    .map(|e| e.wrapper().display().to_string());
                self.apply_snapshot(s);
                self.access = status;
                String::new()
            }
            Ok(ResultData::Conflict(target)) => {
                self.main_dialog = Some(MainDialog::Conflict(target));
                return Task::none();
            }
            Ok(ResultData::Report(r)) => {
                self.report = Some(r);
                String::new()
            }
            Ok(ResultData::Download(d)) => {
                self.attempted.extend(d.attempted_node_ids.iter().cloned());
                let failure = d
                    .failure
                    .as_ref()
                    .map(|f| format!("{}\n{}", f.message, f.detail));
                let msg = format!("已通过 {} 在浏览器中打开地址", d.target.node_name);
                self.download = Some(d);
                if self.main_dialog == Some(MainDialog::Download) {
                    return Task::none();
                }
                if let Some(e) = failure {
                    return self.notify(e, true);
                }
                msg
            }
            Ok(ResultData::Note(msg)) => msg,
            Ok(ResultData::Imported(result)) => {
                let note = format!(
                    "已添加 {} 个节点，跳过 {} 个重复地址",
                    result.imported, result.duplicates
                );
                if result.imported > 0 && result.rejected.is_empty() {
                    self.dialog = None;
                } else if let Some(Dialog::Import { feedback, .. }) = &mut self.dialog {
                    *feedback = Some(result);
                    return Task::none();
                }
                note
            }
            Ok(ResultData::Snapshot(s)) => {
                self.apply_snapshot(s);
                match job {
                    Some(Job::Load | Job::Startup | Job::CheckPool) => "",
                    Some(Job::Add(_)) => {
                        self.route.clear();
                        self.filter.clear();
                        "已加入清单"
                    }
                    Some(Job::TestAll | Job::Test(_)) => "线路检测完成",
                    Some(Job::Save(..)) => "设置已保存",
                    Some(Job::Restore) => "已恢复为直连",
                    Some(Job::Mcp(true)) => "MCP 服务已开启",
                    Some(Job::Mcp(false)) => "MCP 服务已关闭",
                    Some(Job::Clear) => "本地日志已清理",
                    _ if self.services.system_git => "系统配置已更新",
                    _ => "已更新独立配置",
                }
                .into()
            }
        };
        if matches!(job, Some(Job::Rename(..) | Job::DeleteNode(_))) {
            self.dialog = None;
        }
        if let Some(e) = log_error {
            return self.notify(e, true);
        }
        if !note.is_empty() {
            return self.notify(note, false);
        }
        Task::none()
    }

    fn quit(&self) -> Task<Message> {
        let services = self.services.clone();
        Task::perform(
            async move {
                services.server().stop().await;
                let _ = tokio::task::spawn_blocking(move || services.core.shutdown()).await;
            },
            |_| Message::Exit,
        )
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        // Coalesce timer ticks while the window is busy. Retry after any event
        // that releases the dialog, picker or running task, using current settings.
        let task = if matches!(msg, Message::Run(Job::CheckPool)) {
            self.check_pending = !matches!(self.busy, Some(Job::CheckPool | Job::TestAll));
            Task::none()
        } else {
            self.handle_message(msg)
        };
        #[cfg(any(windows, target_os = "macos"))]
        if self.picking {
            return task;
        }
        if self.check_pending
            && self.busy.is_none()
            && self.dialog.is_none()
            && self.main_dialog.is_none()
        {
            self.check_pending = false;
            if self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.settings.health_check_minutes > 0)
            {
                return Task::batch([task, self.run(Job::CheckPool)]);
            }
        }
        task
    }

    fn handle_message(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Exit => return iced::exit(),
            Message::ProbeFailed(id, smart) => {
                gitboost::usage::start_recheck(self.services.clone(), id, smart)
            }
            Message::Notices => self.dialog = Some(Dialog::Notices),
            Message::EnableDiscovery => self.dialog = Some(Dialog::Discovery),
            Message::Error(error) => return self.notify(error, true),
            Message::External(snapshot) => {
                if self.busy.is_some() {
                    self.reload_pending = true;
                } else {
                    self.apply_snapshot(*snapshot);
                }
            }
            Message::UsageChanged => {
                if self.settings_window.is_some() && self.page == Page::Usage {
                    if self.busy.is_some() {
                        self.reload_pending = true;
                    } else {
                        return self.run(Job::ReadLog);
                    }
                }
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            Message::Opened => {}
            #[cfg(any(windows, target_os = "macos"))]
            Message::Opened => {
                if self.tray.is_none() {
                    match tray::Tray::new(self.services.system_git) {
                        Ok(t) => {
                            if let Some(s) = &self.snapshot {
                                t.refresh(s);
                            }
                            self.tray = Some(t);
                            // Background startup creates only the menu bar item.
                            #[cfg(target_os = "macos")]
                            self.sync_dock_visibility();
                        }
                        Err(e) => {
                            return Task::batch([
                                self.show(),
                                self.notify(format!("托盘不可用：{e}"), true),
                            ])
                        }
                    }
                }
            }
            Message::Focus(id, on) => {
                if on {
                    self.focused_window = Some(id)
                } else if self.focused_window == Some(id) {
                    self.focused_window = None
                }
            }
            Message::Escape(id) if self.focused_window == Some(id) => {
                return self.handle_message(if self.window == Some(id) {
                    Message::CloseMainDialog
                } else {
                    Message::Cancel
                });
            }
            Message::Paste(id) if self.can_paste(id) => {
                return iced::clipboard::read().map(move |text| Message::Pasted(id, text));
            }
            Message::Pasted(id, Some(text))
                if self.can_paste(id) && downloads::is_quick_download_url(&text) =>
            {
                let _ = self.handle_message(Message::Url(text.trim().into()));
                return self.handle_message(Message::Download);
            }
            Message::Paste(_) | Message::Pasted(..) | Message::Escape(_) => {}
            Message::Download => {
                if self.main_dialog.is_none() {
                    self.clear_notice(self.window);
                    self.main_dialog = Some(MainDialog::Download);
                    return iced::widget::operation::focus("download-url");
                }
            }
            Message::CloseMainDialog => {
                if matches!(self.main_dialog, Some(MainDialog::Download))
                    && !matches!(self.busy, Some(Job::Download(..)))
                {
                    self.url.clear();
                    self.download = None;
                    self.attempted.clear();
                }
                self.main_dialog = None;
                self.clear_notice(self.window);
            }
            Message::Closed(id) => {
                if self.window == Some(id) {
                    let _ = self.handle_message(Message::CloseMainDialog);
                    self.window = None;
                } else if self.settings_window == Some(id) {
                    self.settings_window = None;
                    self.dialog = None;
                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        self.picking = false;
                    }
                } else {
                    return Task::none();
                }
                if self.focused_window == Some(id) {
                    self.focused_window = None
                }
                self.clear_notice(Some(id));
                if self.window.is_some() || self.settings_window.is_some() {
                    return Task::none();
                }
                #[cfg(any(windows, target_os = "macos"))]
                if self.tray.is_some() {
                    #[cfg(target_os = "macos")]
                    self.sync_dock_visibility();
                    #[cfg(target_os = "macos")]
                    return Task::perform(
                        async { tokio::time::sleep(Duration::from_millis(650)).await },
                        |_| Message::ReleaseWindowMemory,
                    );
                    #[cfg(windows)]
                    return Task::none();
                }
                return self.quit();
            }

            #[cfg(target_os = "macos")]
            Message::ReleaseWindowMemory => {
                if self.window.is_none() && self.settings_window.is_none() {
                    release_window_memory();
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Message::Tray(event) => match event {
                tray::Event::Show => return Task::batch([self.show(), self.run(Job::Load)]),
                tray::Event::Quit => return self.quit(),
                tray::Event::Test => return self.run(Job::TestAll),
                tray::Event::Settings => return self.handle_message(Message::Go(Page::Settings)),
                tray::Event::Download => {
                    let download = self.handle_message(Message::Download);
                    return self.show().chain(download);
                }
                tray::Event::Toggle => {
                    let Some(s) = &self.snapshot else {
                        return self.show();
                    };
                    if let Some(tray) = &self.tray {
                        tray.refresh(s)
                    }
                    if self.main_dialog.is_some() {
                        return self.show();
                    }
                    let enable = !s.settings.acceleration_enabled;
                    return Task::batch([self.show(), self.run(Job::Acceleration(enable))]);
                }
            },
            Message::Go(page) => {
                let show = self.show_window(true);
                if self.dialog.is_some() {
                    return show;
                }
                self.page = page;
                let scroll = iced::widget::operation::snap_to(
                    "content",
                    iced::widget::scrollable::RelativeOffset::START,
                );
                let scroll = show.chain(scroll);
                return if page == Page::Usage {
                    Task::batch([scroll, self.run(Job::ReadLog)])
                } else if page == Page::Settings
                    && self.services.system_git
                    && self.wrapper.is_none()
                    && self
                        .snapshot
                        .as_ref()
                        .is_some_and(|s| s.settings.smart_retry)
                {
                    Task::batch([scroll, self.run(Job::Detect)])
                } else {
                    scroll
                };
            }
            Message::Run(job) => return self.run(job),
            Message::Progress(n, total) => self.progress = Some((n, total)),
            Message::Finished(result) => {
                let finish = self.finish(*result);
                self.job_window = None;
                if std::mem::take(&mut self.reload_pending) {
                    return Task::batch([finish, self.run(Job::Load)]);
                }
                return finish;
            }
            Message::Route(value) => {
                if !matches!(self.busy, Some(Job::Add(_))) {
                    self.route = value
                }
            }
            Message::Search(value) => self.filter = value,
            Message::Url(value) => {
                if !matches!(self.busy, Some(Job::Download(..))) {
                    self.clear_notice(self.window);
                    self.url = value;
                    self.attempted.clear();
                    self.download = None
                }
            }
            Message::Path(value) => {
                if !matches!(self.busy, Some(Job::Diagnose(_))) {
                    self.path = value;
                    self.report = None
                }
            }
            Message::Minutes(value) => self.minutes = value,
            Message::Level(value) => self.level = value,
            Message::EditNode(id) => {
                self.input = self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.nodes.iter().find(|n| n.node.id == id))
                    .map(|n| n.node.name.clone())
                    .unwrap_or_default();
                self.dialog = Some(Dialog::Edit(id));
                return iced::widget::operation::focus("node-name");
            }
            Message::AddNodes => {
                self.dialog = Some(Dialog::Import {
                    editor: text_editor::Content::new(),
                    feedback: None,
                });
                return iced::widget::operation::focus("node-import");
            }
            Message::EditImport(action) => {
                if let Some(Dialog::Import { editor, feedback }) = &mut self.dialog {
                    if action.is_edit() {
                        if self.busy.is_some() {
                            return Task::none();
                        }
                        *feedback = None;
                    }
                    editor.perform(action);
                }
            }
            Message::SubmitImport => {
                if let Some(Dialog::Import { editor, .. }) = &self.dialog {
                    let value = editor.text();
                    if !value.trim().is_empty() {
                        return self.run(Job::Import(value));
                    }
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Message::Pick(picker) => {
                use iced::futures::FutureExt;
                let Some(id) = self.settings_window else {
                    return Task::none();
                };
                if self.picking || self.busy.is_some() {
                    return Task::none();
                }
                self.picking = true;
                // Create the sheet with a live native parent on the window
                // thread. Await its result without blocking the event loop.
                return window::run(id, move |parent| {
                    let panel = rfd::AsyncFileDialog::new().set_parent(parent);
                    match picker {
                        Picker::Import => panel
                            .set_title("导入自定义节点")
                            .add_filter("GitBoost 节点", &["json"])
                            .pick_file()
                            .boxed(),
                        Picker::Export => panel
                            .set_title("导出自定义节点")
                            .set_file_name("gitboost-nodes.json")
                            .add_filter("GitBoost 节点", &["json"])
                            .save_file()
                            .boxed(),
                        Picker::Repository => {
                            panel.set_title("选择本地 Git 仓库").pick_folder().boxed()
                        }
                    }
                })
                .then(move |selection| {
                    Task::perform(selection, move |file| {
                        Message::Picked(id, picker, file.map(|f| f.path().to_owned()))
                    })
                });
            }
            #[cfg(any(windows, target_os = "macos"))]
            Message::Picked(id, picker, selected) => {
                if self.settings_window != Some(id) {
                    return Task::none();
                }
                self.picking = false;
                let Some(path) = selected else {
                    return Task::none();
                };
                if self.busy.is_some() {
                    return self.notify("正在处理其他任务，请稍后再试", true);
                }
                match picker {
                    Picker::Import if matches!(self.dialog, Some(Dialog::Import { .. })) => {
                        return self.run(Job::ImportFile(path))
                    }
                    Picker::Import => {}
                    Picker::Export => return self.run(Job::Export(Some(path))),
                    Picker::Repository => {
                        return match path.into_os_string().into_string() {
                            Ok(path) => self.update(Message::Path(path)),
                            Err(_) => self.notify("请选择路径为有效 Unicode 的仓库", true),
                        }
                    }
                }
            }
            Message::Input(value) => {
                if self.busy.is_none() {
                    self.input = value
                }
            }
            Message::Cancel => {
                self.dialog = None;
                self.clear_notice(self.settings_window);
            }
            Message::Copy(value) => return iced::clipboard::write(value),
            Message::Dismiss => {
                self.notice = None;
                self.notice_window = None;
            }
            Message::Expire(n) if self.revision == n => {
                self.notice = None;
                self.notice_window = None;
            }
            Message::Expire(_) => {}
        }
        Task::none()
    }

    fn can_paste(&self, id: window::Id) -> bool {
        self.window == Some(id)
            && self.focused_window == Some(id)
            && self.main_dialog.is_none()
            && !matches!(self.busy, Some(Job::Download(..)))
    }

    fn view(&self, id: window::Id) -> Element<'_, Message> {
        self.content(self.settings_window == Some(id))
    }
}
