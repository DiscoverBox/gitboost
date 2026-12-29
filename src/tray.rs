use gitboost::models::AppSnapshot;
use iced::futures::{channel::mpsc, Stream};
use tray_icon::{
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Show,
    Settings,
    Download,
    Test,
    Toggle,
    Quit,
}

pub fn events() -> impl Stream<Item = Event> {
    let (sender, receiver) = mpsc::unbounded();
    #[cfg(target_os = "macos")]
    listen_for_reopen(sender.clone());
    let click = sender.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        ) {
            let _ = click.unbounded_send(Event::Show);
        }
    }));
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let _ = sender.unbounded_send(match event.id.as_ref() {
            "show" => Event::Show,
            "settings" => Event::Settings,
            "download" => Event::Download,
            "test" => Event::Test,
            "toggle" => Event::Toggle,
            "quit" => Event::Quit,
            _ => return,
        });
    }));
    receiver
}

// Winit owns the application delegate and requires its original instance.
// Add only the optional Dock/Finder callback, leaving ordinary activation alone.
#[cfg(target_os = "macos")]
fn listen_for_reopen(sender: mpsc::UnboundedSender<Event>) {
    use block2::RcBlock;
    use objc2::{
        ffi,
        runtime::{AnyObject, Bool},
        sel, Encode,
    };
    use objc2_app_kit::{NSApp, NSApplication};

    let app = NSApp(objc2::MainThreadMarker::new().expect("AppKit event thread"));
    let delegate = app.delegate().expect("Winit application delegate");
    let object: &AnyObject = (*delegate).as_ref();
    let selector = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
    // AppKit may not publish NSApplicationDelegate protocol metadata. Encode
    // BOOL, self, _cmd, NSApplication *, BOOL directly using the target ABI.
    let types = std::ffi::CString::new(format!("{0}@:@{0}", Bool::ENCODING))
        .expect("Objective-C method encoding");
    let reopen = RcBlock::new(move |_: &AnyObject, _: &NSApplication, _: Bool| {
        let _ = sender.unbounded_send(Event::Show);
        Bool::NO
    });

    // SAFETY: The runtime copies the block. Its parameters are the delegate
    // and the two method arguments, with BOOL matching AppKit on each CPU.
    unsafe {
        let class = std::ptr::from_ref(object.class()).cast_mut();
        let imp = ffi::imp_implementationWithBlock(RcBlock::as_ptr(&reopen).cast());
        if !ffi::class_addMethod(class, selector, imp, types.as_ptr()).as_bool() {
            ffi::imp_removeBlock(imp);
        }
    }
}

pub struct Tray {
    _icon: TrayIcon,
    profile: &'static str,
    status: MenuItem,
    toggle: CheckMenuItem,
}
impl Tray {
    pub fn new(system_git: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let profile = if system_git {
            "系统 Git"
        } else {
            "独立配置"
        };
        let title = format!("GitBoost（{profile}）");
        let status = MenuItem::new(&title, false, None);
        let toggle = CheckMenuItem::with_id("toggle", "开启加速", true, false, None);
        let menu = Menu::with_items(&[
            &status,
            &PredefinedMenuItem::separator(),
            &toggle,
            &MenuItem::with_id("download", "文件下载…", true, None),
            &MenuItem::with_id("test", "重新测速", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("show", "打开 GitBoost", true, None),
            &MenuItem::with_id("settings", "设置…", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "退出 GitBoost", true, None),
        ])?;
        let image = image::load_from_memory(super::ICON)?.into_rgba8();
        let icon = Icon::from_rgba(image.to_vec(), image.width(), image.height())?;
        let icon = TrayIconBuilder::new()
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(title)
            .build()?;
        Ok(Self {
            _icon: icon,
            profile,
            status,
            toggle,
        })
    }

    pub fn refresh(&self, s: &AppSnapshot) {
        let on = s.settings.acceleration_enabled;
        let status = if on && !s.environment.routing_active {
            "路由未完全生效".into()
        } else if on {
            super::ui::node_summary(s).unwrap_or_else(|| "加速已开启".into())
        } else {
            "当前为直连".into()
        };
        self.status.set_text(format!("{}：{status}", self.profile));
        self.toggle.set_checked(on);
    }
}

// Windows may launch a shortcut before Iced has opened a window. The auto-reset
// event holds a pending request until the original process starts listening.
#[cfg(windows)]
pub fn claim_instance(
    background: bool,
) -> std::io::Result<Option<std::os::windows::io::OwnedHandle>> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::{CreateEventW, SetEvent},
    };

    let name: Vec<u16> = "Local\\GitBoost.pro.gitboost.desktop.Show\0"
        .encode_utf16()
        .collect();
    // SAFETY: name is NUL-terminated, and the default security attributes are used.
    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: read the last error before any other Win32 call, then take ownership
    // of the non-null event handle returned by CreateEventW.
    let existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let event = unsafe { OwnedHandle::from_raw_handle(handle) };
    if existing {
        // SAFETY: the event remains open until the signal has been sent.
        if !background && unsafe { SetEvent(event.as_raw_handle()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        return Ok(None);
    }
    Ok(Some(event))
}

#[cfg(windows)]
pub fn listen_for_launches(
    event: std::sync::Arc<std::os::windows::io::OwnedHandle>,
    sender: mpsc::UnboundedSender<super::Message>,
) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{WaitForSingleObject, INFINITE},
    };

    std::thread::spawn(move || {
        // SAFETY: the thread owns a reference to the event for the entire wait.
        while unsafe { WaitForSingleObject(event.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
            if sender
                .unbounded_send(super::Message::Tray(Event::Show))
                .is_err()
            {
                break;
            }
        }
    });
}
