use gitboost_iced::models::AppSnapshot;
use iced::futures::{channel::mpsc, Stream};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Show,
    Test,
    Toggle,
    Quit,
}

pub fn events() -> impl Stream<Item = Event> {
    let (sender, receiver) = mpsc::unbounded();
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
            "test" => Event::Test,
            "toggle" => Event::Toggle,
            "quit" => Event::Quit,
            _ => return,
        });
    }));
    receiver
}

pub struct Tray {
    _icon: TrayIcon,
    profile: &'static str,
    status: MenuItem,
    toggle: MenuItem,
}
impl Tray {
    pub fn new(system_git: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let profile = if system_git {
            "系统 Git"
        } else {
            "独立配置"
        };
        let title = format!("GitBoost · Iced（{profile}）");
        let status = MenuItem::new(&title, false, None);
        let toggle = MenuItem::with_id("toggle", "开启加速", true, None);
        let menu = Menu::with_items(&[
            &status,
            &toggle,
            &MenuItem::with_id("test", "重新测速并切换", true, None),
            &MenuItem::with_id("show", "打开 GitBoost · Iced", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "退出原型", true, None),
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
        let name = s
            .nodes
            .iter()
            .find(|n| Some(&n.node.id) == s.settings.current_node_id.as_ref())
            .map_or("GitHub 直连", |n| n.node.name.as_str());
        self.status.set_text(format!("{}：{name}", self.profile));
        self.toggle
            .set_text(if on { "关闭加速" } else { "开启加速" });
    }
}
