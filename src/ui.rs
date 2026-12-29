use super::*;
use iced::{
    border, color, padding,
    widget::{
        button, column, container, image, opaque, pick_list, responsive, row, scrollable, space,
        stack, text, text_input, toggler, Column, Text,
    },
    Bottom, Center, Color, Fill, FillPortion,
};
use std::sync::LazyLock;

type View<'a> = Element<'a, Message>;
const INK: Color = color!(0x17324d);
const MUTED: Color = color!(0x526b80);
const BLUE: Color = color!(0x1377cc);
const DARK: Color = color!(0x0d65b6);
const SOFT: Color = color!(0xe2f2ff);
const LINE: Color = color!(0xd5e7f3);
const EDGE: Color = color!(0xb9d2e4);
const RED: Color = color!(0xb83f55);
const WHITE: Color = Color::WHITE;
const BOLD: Font = Font {
    weight: iced::font::Weight::Bold,
    ..FONT
};

// On macOS a requested 700 weight may not exist for the Chinese family.
// cosmic-text then picks fallback faces character by character. Pick actual
// installed weights once on first use and keep only the two descriptors.
#[cfg(target_os = "macos")]
pub(super) static CHINESE: LazyLock<(Font, Font)> = LazyLock::new(|| {
    use iced::advanced::graphics::text::{cosmic_text::fontdb, font_system};
    use iced::font::Weight;
    let Ok(mut fonts) = font_system().write() else {
        return (FONT, BOLD);
    };
    let system = fonts.raw();
    for name in [
        "PingFang SC",
        ".PingFang SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
        "Noto Sans CJK SC",
        "Arial Unicode MS",
        "Songti SC",
    ] {
        let mut find = |weight| {
            let id = system.db().query(&fontdb::Query {
                families: &[fontdb::Family::Name(name)],
                weight,
                ..Default::default()
            })?;
            let weight = system.db().face(id)?.weight;
            let face = system.get_font(id, weight)?;
            let chars = face.as_swash().charmap();
            if !"设置环境诊断线路清单文件下载"
                .chars()
                .all(|c| chars.map(c) != 0)
            {
                return None;
            }
            let weight = match weight {
                fontdb::Weight::LIGHT => Weight::Light,
                fontdb::Weight::NORMAL => Weight::Normal,
                fontdb::Weight::MEDIUM => Weight::Medium,
                fontdb::Weight::SEMIBOLD => Weight::Semibold,
                fontdb::Weight::BOLD => Weight::Bold,
                _ => return None,
            };
            Some(Font {
                weight,
                ..Font::with_name(name)
            })
        };
        if let Some(regular) = find(fontdb::Weight::NORMAL) {
            return (regular, find(fontdb::Weight::SEMIBOLD).unwrap_or(regular));
        }
    }
    (FONT, BOLD)
});

const NAV: [(Page, &str); 5] = [
    (Page::Routes, "加速规则"),
    (Page::Nodes, "节点管理"),
    (Page::Usage, "使用日志"),
    (Page::Diagnostics, "诊断与恢复"),
    (Page::Settings, "常规"),
];

pub(super) fn node_summary(s: &AppSnapshot) -> Option<String> {
    let id = s.settings.current_node_id.as_ref()?;
    let n = s.nodes.iter().find(|n| &n.node.id == id)?;
    Some(match n.health.median_latency_ms {
        Some(ms) => format!("{} · {ms} ms", n.node.name),
        None => n.node.name.clone(),
    })
}
fn has_pool(s: &AppSnapshot) -> bool {
    s.nodes.iter().any(|n| {
        n.node.enabled
            && n.health.in_auto_pool
            && matches!(n.health.status, NodeStatus::Available | NodeStatus::Slow)
    })
}
pub(super) fn fatal(error: &String) -> Element<'_, ()> {
    container(
        column![
            bold("核心库故障", 22).color(RED),
            label("请重新安装 GitBoost。", 14),
            scrollable(hint(error).wrapping(text::Wrapping::WordOrGlyph)).height(180)
        ]
        .spacing(16),
    )
    .padding(28)
    .center(Fill)
    .style(|_| container::background(WHITE))
    .into()
}

fn ui_text<'a>(value: impl Into<String>, size: u32, font: Font) -> Text<'a> {
    let value = value.into();
    #[cfg(target_os = "macos")]
    let font = if value.is_ascii() {
        font
    } else if font == BOLD {
        CHINESE.1
    } else {
        CHINESE.0
    };
    text(value).size(size).font(font)
}
fn label<'a>(value: impl Into<String>, size: u32) -> Text<'a> {
    ui_text(value, size, FONT).color(INK)
}
fn bold<'a>(value: impl Into<String>, size: u32) -> Text<'a> {
    ui_text(value, size, BOLD).color(INK)
}
fn hint<'a>(value: impl Into<String>) -> Text<'a> {
    label(value, 12).color(MUTED)
}
fn line() -> View<'static> {
    container(space())
        .height(1)
        .width(Fill)
        .style(|_| container::background(LINE))
        .into()
}
fn divider() -> View<'static> {
    container(space())
        .width(1)
        .height(Fill)
        .style(|_| container::background(LINE))
        .into()
}
// Blurred shadows accumulate outside the dirty region on tiny-skia partial redraws.
fn card(_: &Theme) -> container::Style {
    container::background(WHITE).border(border::rounded(14).width(1).color(LINE))
}
fn select_style(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let stroke = if matches!(status, pick_list::Status::Active) {
        EDGE
    } else {
        BLUE
    };
    pick_list::Style {
        text_color: INK,
        placeholder_color: MUTED,
        handle_color: MUTED,
        background: color!(0xfbfdff).into(),
        border: border::rounded(7).width(1).color(stroke),
    }
}
fn panel(_: &Theme) -> container::Style {
    container::background(color!(0xfbfdff)).border(border::rounded(10).width(1).color(LINE))
}

fn button_style(status: button::Status, primary: bool) -> button::Style {
    let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let disabled = status == button::Status::Disabled;
    let (bg, fg, stroke) = if primary {
        (
            if disabled {
                color!(0x98bce0)
            } else if hover {
                DARK
            } else {
                BLUE
            },
            WHITE,
            Color::TRANSPARENT,
        )
    } else {
        (
            if hover { color!(0xf1f8fe) } else { WHITE },
            if disabled { EDGE } else { INK },
            if hover { BLUE } else { EDGE },
        )
    };
    button::Style {
        background: Some(bg.into()),
        text_color: fg,
        border: border::rounded(8).color(stroke).width(1),
        ..Default::default()
    }
}

fn btn(title: impl Into<String>, msg: impl Into<Option<Message>>, primary: bool) -> View<'static> {
    button(ui_text(title, 12, BOLD).center())
        .on_press_maybe(msg.into())
        .padding([7, 13])
        .style(move |_, s| button_style(s, primary))
        .into()
}
fn link(title: impl Into<String>, msg: Message) -> View<'static> {
    button(ui_text(title, 12, FONT))
        .on_press(msg)
        .padding([4, 5])
        .style(|_, s| button::Style {
            text_color: if s == button::Status::Hovered {
                DARK
            } else {
                BLUE
            },
            ..Default::default()
        })
        .into()
}
fn input<'a>(
    placeholder: &str,
    value: &str,
    change: fn(String) -> Message,
) -> iced::widget::TextInput<'a, Message> {
    text_input(placeholder, value)
        .on_input(change)
        .padding([9, 11])
        .size(12)
        .style(|theme, status| {
            let edge = if matches!(status, text_input::Status::Focused { .. }) {
                BLUE
            } else {
                EDGE
            };
            text_input::Style {
                background: color!(0xfbfdff).into(),
                border: border::rounded(8).width(1).color(edge),
                placeholder: MUTED,
                value: INK,
                ..text_input::default(theme, status)
            }
        })
}
fn header<'a>(title: &str, desc: &str, action: impl Into<View<'a>>) -> View<'a> {
    container(
        row![
            column![
                bold(title, if title.chars().count() > 12 { 30 } else { 32 }),
                label(desc, 13).color(MUTED)
            ]
            .spacing(10)
            .width(Fill),
            action.into()
        ]
        .spacing(18)
        .align_y(Bottom),
    )
    .padding(padding::bottom(32))
    .into()
}
fn section<'a>(title: &str, desc: &str, actions: impl Into<View<'a>>) -> View<'a> {
    column![
        space().height(26),
        line(),
        space().height(21),
        row![
            column![bold(title, 14), hint(desc)].spacing(5).width(Fill),
            actions.into()
        ]
        .spacing(12),
        space().height(16)
    ]
    .into()
}
fn foot(value: &str) -> View<'static> {
    column![
        space().height(32),
        line(),
        space().height(13),
        label(value, 11).color(MUTED)
    ]
    .into()
}
fn empty(title: &str, detail: &str) -> View<'static> {
    container(
        column![bold(title, 12), hint(detail)]
            .align_x(Center)
            .spacing(5),
    )
    .center_x(Fill)
    .center_y(92)
    .into()
}
fn switch(on: bool, first: (&str, Job), second: (&str, Job)) -> View<'static> {
    let option = |(name, job): (&str, Job), active| {
        button(ui_text(name, 11, FONT).center())
            .width(82)
            .padding([5, 3])
            .on_press(Message::Run(job))
            .style(move |_, status| {
                if active {
                    button_style(status, true)
                } else {
                    button::Style {
                        text_color: if status == button::Status::Hovered {
                            BLUE
                        } else {
                            MUTED
                        },
                        ..Default::default()
                    }
                }
            })
    };
    container(row![option(first, on), option(second, !on)])
        .padding(3)
        .style(|_| container::background(SOFT).border(border::rounded(9).color(LINE).width(1)))
        .into()
}

fn status(health: &HealthSummary) -> String {
    let state = match health.status {
        NodeStatus::Untested => "未检测",
        NodeStatus::Available => "可用",
        NodeStatus::Slow => "较慢",
        NodeStatus::Incompatible => "不兼容",
        NodeStatus::Unavailable => "不可用",
    };
    match health.median_latency_ms {
        Some(ms) => format!("{state} · {ms} ms"),
        None => state.into(),
    }
}
fn checked(health: &HealthSummary) -> String {
    let Some(time) = health.checked_at else {
        return "尚未检测".into();
    };
    let minutes = (chrono::Utc::now() - time).num_minutes();
    match minutes {
        ..=0 => "刚刚".into(),
        1..=59 => format!("{minutes} 分钟前"),
        60..=1439 => format!("{} 小时前", minutes / 60),
        _ => time
            .with_timezone(&chrono::Local)
            .format("%m/%d")
            .to_string(),
    }
}

impl App {
    pub(super) fn content(&self, settings: bool) -> View<'_> {
        let mut layers = stack![];
        if let Some(s) = &self.snapshot {
            if settings {
                let scroll = responsive(move |size| {
                    let body = match self.page {
                        Page::Nodes => self.nodes(s),
                        Page::Routes => self.routes(s),

                        Page::Diagnostics => self.diagnostics(s),
                        Page::Usage => self.logs(s),
                        Page::Settings => self.settings(s),
                    };
                    let inset = if size.width <= 720. {
                        22
                    } else if size.width <= 852. {
                        34
                    } else {
                        54
                    };
                    let page = container(body)
                        .width(Fill)
                        .max_width(1020)
                        .padding([39, inset]);
                    scrollable(page)
                        .id("content")
                        .height(Fill)
                        .width(Fill)
                        .direction(scrollable::Direction::Vertical(
                            scrollable::Scrollbar::new().width(5).scroller_width(5),
                        ))
                        .into()
                });
                let top = if cfg!(windows) { 0 } else { 29 };
                let main = container(scroll).width(Fill).padding(padding::top(top));
                layers = layers.push(row![self.sidebar(), main]);
                if let Some(dialog) = &self.dialog {
                    layers = layers.push(opaque(
                        container(self.modal(dialog, s))
                            .center(Fill)
                            .style(|_| container::background(Color { a: 0.32, ..INK })),
                    ));
                }
            } else {
                layers = layers.push(responsive(move |size| {
                    let compact = size.height < 450.;
                    let view = self.overview(s, compact);
                    if compact {
                        scrollable(view)
                            .height(Fill)
                            .width(Fill)
                            .direction(scrollable::Direction::Vertical(
                                scrollable::Scrollbar::new().width(5).scroller_width(5),
                            ))
                            .into()
                    } else {
                        view
                    }
                }));
                if let Some(dialog) = &self.main_dialog {
                    layers = layers.push(opaque(responsive(move |size| {
                        let top = if size.height < 450. { 8 } else { 24 };
                        let max_height = (size.height - 165.).clamp(110., 300.);
                        container(self.main_modal(dialog, s, max_height))
                            .padding(padding::top(top))
                            .center(Fill)
                            .style(|_| container::background(Color { a: 0.32, ..INK }))
                            .into()
                    })));
                }
            }
        } else {
            let body: View = if self.busy.is_some() {
                hint("正在读取 Git 环境…").into()
            } else {
                btn("重新读取", Message::Run(Job::Load), true)
            };
            layers = layers.push(container(body).center(Fill));
        }
        let current_window = if settings {
            self.settings_window
        } else {
            self.window
        };
        if let Some((note, error)) = &self.notice
            && self.notice_window.is_some()
            && self.notice_window == current_window
        {
            let banner = container(
                row![
                    label(note, 12)
                        .color(if *error { RED } else { INK })
                        .width(Fill),
                    link("关闭", Message::Dismiss)
                ]
                .spacing(10)
                .align_y(Center),
            )
            .width(if settings { 430 } else { 344 })
            .padding([11, 16])
            .style(|theme| card(theme).border(border::rounded(10).width(1).color(LINE)));
            layers = layers.push(
                container(opaque(banner))
                    .padding(16)
                    .align_right(Fill)
                    .align_bottom(Fill),
            );
        }
        container(layers)
            .center(Fill)
            .style(|_| container::background(WHITE))
            .into()
    }

    fn sidebar(&self) -> View<'_> {
        static LOGO: LazyLock<image::Handle> = LazyLock::new(|| image::Handle::from_bytes(ICON));
        let logo = button(
            row![
                image(LOGO.clone()).width(34).height(34),
                bold("GitBoost", 21).color(DARK)
            ]
            .spacing(10)
            .align_y(Center),
        )
        .style(button::text)
        .padding([0, 10])
        .on_press(Message::Run(Job::Link(
            "https://github.com/DiscoverBox/gitboost",
        )));
        let nav = Column::with_children(NAV.into_iter().map(|(page, title)| {
            let selected = self.page == page;
            button(ui_text(title, 13, if selected { BOLD } else { FONT }))
                .padding([9, 13])
                .width(Fill)
                .on_press(Message::Go(page))
                .style(move |_, s| {
                    if selected {
                        button_style(s, true)
                    } else {
                        button::Style {
                            background: (s == button::Status::Hovered)
                                .then_some(color!(0xd3ecfc).into()),
                            text_color: color!(0x365a74),
                            border: border::rounded(9),
                            ..Default::default()
                        }
                    }
                })
                .into()
        }))
        .spacing(4);
        let top = if cfg!(windows) { 25 } else { 54 };
        container(column![logo, space().height(29), nav])
            .width(188)
            .height(Fill)
            .padding(padding::top(top).left(14).right(14))
            .style(|_| container::background(color!(0xe4f4ff)))
            .into()
    }

    fn test_button(&self, name: &str) -> View<'static> {
        let title = if let Some((n, total)) = self.progress {
            format!("可用 {n}/{total}")
        } else if matches!(self.busy, Some(Job::TestAll | Job::CheckPool)) {
            "检测中…".into()
        } else {
            name.into()
        };
        btn(title, self.idle(Job::TestAll), false)
    }

    fn idle(&self, job: Job) -> Option<Message> {
        self.busy.is_none().then_some(Message::Run(job))
    }

    fn overview(&self, s: &AppSnapshot, compact: bool) -> View<'_> {
        static LOGO: LazyLock<image::Handle> = LazyLock::new(|| image::Handle::from_bytes(ICON));
        let mut top = row![
            image(LOGO.clone()).width(28).height(28),
            bold("GitBoost", 19)
        ]
        .spacing(8)
        .align_y(Center);
        if !self.services.system_git {
            top = top.push(
                container(hint("独立配置").color(DARK))
                    .padding([3, 7])
                    .style(|_| container::background(SOFT).border(border::rounded(6))),
            );
        }
        let gear = button(text("⚙").size(24).center())
            .width(36)
            .padding(2)
            .on_press(Message::Go(Page::Settings))
            .style(button::text);
        let top = top.push(space().width(Fill)).push(gear);
        let on = s.settings.acceleration_enabled;
        let env = &s.environment;
        let broken = on && !env.routing_active;
        let fatal = self.core_error.is_some();
        let title = if fatal {
            "核心库故障"
        } else if broken {
            "路由未完全生效"
        } else if on {
            "加速已开启"
        } else {
            "当前为直连"
        };
        let active = on && !broken && !fatal;
        let fg = if active { WHITE } else { DARK };
        let bg = if active { BLUE } else { SOFT };
        let icon = stack![
            container(space())
                .width(46)
                .height(46)
                .style(move |_| container::Style::default()
                    .border(border::rounded(23).color(fg).width(4))),
            container(
                container(
                    container(space())
                        .width(4)
                        .height(23)
                        .style(move |_| container::background(fg).border(border::rounded(2)))
                )
                .center_x(16)
                .height(24)
                .style(move |_| container::background(bg))
            )
            .center_x(46)
        ];
        let action = button(container(icon).center(116))
            .padding(0)
            .on_press_maybe(self.idle(Job::Acceleration(!on)).filter(|_| !fatal))
            .style(move |_, state| button::Style {
                background: Some(bg.into()),
                border: border::rounded(58)
                    .width(2)
                    .color(if state == button::Status::Hovered {
                        DARK
                    } else {
                        bg
                    }),
                ..Default::default()
            });
        let power = container(action).center(130).style(|_| {
            container::Style::default().border(border::rounded(65).color(LINE).width(1))
        });
        let scope = if s.settings.discovery_requested() {
            "仅加速清单 · 自动发现  ›"
        } else if s.settings.route_scope == RouteScope::Allowlist {
            "仅加速清单  ›"
        } else {
            "全局加速  ›"
        };
        let scope = button(ui_text(scope, 13, FONT))
            .padding([7, 14])
            .on_press(Message::Go(Page::Routes))
            .style(|_, status| button::Style {
                background: Some(
                    if status == button::Status::Hovered {
                        SOFT
                    } else {
                        color!(0xf3f7fb)
                    }
                    .into(),
                ),
                text_color: INK,
                border: border::rounded(18),
                ..Default::default()
            });
        let alert = if fatal {
            Some(("请重新安装 GitBoost。", None))
        } else if !env.git_available {
            Some(("未检测到 Git", Some(Page::Diagnostics)))
        } else if env.trace2_target_overridden {
            Some(("Git Trace2 接入已失效", Some(Page::Diagnostics)))
        } else if env.conflicts > 0 || env.conflict_scan_error.is_some() {
            Some(("URL 重写冲突或检查失败", Some(Page::Diagnostics)))
        } else if broken {
            Some(("请检查 Git 配置", Some(Page::Diagnostics)))
        } else if s.settings.discovery_requested()
            && s.settings.consent_acknowledged_at.is_some()
            && !s.settings.discovery_consent
        {
            Some(("请重新开启加速并确认自动发现", Some(Page::Routes)))
        } else if s.settings.discovery_requested() && env.discovery_warning.is_some() {
            Some(("自动发现异常", Some(Page::Routes)))
        } else {
            None
        };
        let testing =
            self.progress.is_some() || matches!(self.busy, Some(Job::TestAll | Job::CheckPool));
        let flex = if compact {
            iced::Length::Fixed(16.)
        } else {
            Fill
        };
        let mut body = column![
            top,
            space().height(flex),
            power,
            space().height(16),
            bold(title, 22).color(if broken || fatal { RED } else { INK }),
            space().height(9)
        ]
        .align_x(Center);
        if !fatal && (has_pool(s) || testing) {
            let summary = node_summary(s).unwrap_or_else(|| "自动选路".into());
            let name = if summary.chars().count() > 19 {
                let tail = summary.rsplit_once(" · ").map_or("", |(_, ms)| ms);
                format!("{}… {}", summary.chars().take(10).collect::<String>(), tail)
            } else {
                summary
            };
            body = body.push(
                row![hint(name), self.test_button("重新测速")]
                    .align_y(Center)
                    .spacing(10),
            );
            if let Some((n, total)) = self.progress {
                body = body.push(
                    iced::widget::progress_bar(0.0..=total.max(1) as f32, n as f32)
                        .length(180)
                        .girth(3),
                );
            }
        }
        body = body
            .push(space().height(16))
            .push(scope)
            .push(space().height(flex));
        if let Some((warning, dest)) = alert {
            let mut bar = row![hint(warning).color(RED)].align_y(Center).spacing(6);
            if let Some(page) = dest {
                bar = bar.push(link(
                    if page == Page::Diagnostics {
                        "查看诊断 ›"
                    } else {
                        "加速规则 ›"
                    },
                    Message::Go(page),
                ));
            }
            body = body.push(bar).push(space().height(14));
        } else if !has_pool(s) && !testing {
            body = body
                .push(
                    row![
                        hint("自动线路池中还没有可用线路"),
                        link("立即检测", Message::Run(Job::TestAll))
                    ]
                    .spacing(6)
                    .align_y(Center),
                )
                .push(space().height(14));
        }
        body.push(line())
            .push(
                container(link("↓  文件下载", Message::Download))
                    .center_x(Fill)
                    .padding([12, 0]),
            )
            .padding(
                padding::top(if cfg!(windows) { 16 } else { 38 })
                    .left(22)
                    .right(22)
                    .bottom(5),
            )
            .height(if compact {
                iced::Length::Shrink
            } else {
                Fill
            })
            .width(Fill)
            .into()
    }

    fn routes(&self, s: &AppSnapshot) -> View<'_> {
        let global = s.settings.route_scope == RouteScope::Global;
        let discovery = s.settings.discovery_requested();
        let mut page = column![
            header(
                "加速规则",
                if global {
                    "所有 GitHub HTTPS 仓库读取都会经过当前加速节点。"
                } else if discovery {
                    "清单内仓库优先使用加速线路。自动发现需要 GitBoost 在后台运行。"
                } else {
                    "只有清单中的公开仓库会走外部节点。"
                },
                space()
            ),
            container(
                row![
                    column![
                        bold("路由范围", 13),
                        hint("如需隐藏私有仓库名称，请选择仅加速清单并关闭自动发现。")
                    ]
                    .spacing(5)
                    .width(Fill),
                    switch(
                        !global,
                        ("仅加速清单", Job::Scope(RouteScope::Allowlist)),
                        ("全局加速", Job::Scope(RouteScope::Global))
                    )
                ]
                .align_y(Center)
            )
            .padding(18)
            .style(panel)
        ];
        if global {
            return page
                .push(space().height(20))
                .push(hint("全局加速不会使用项目清单。Git 无法自动区分公开和私有仓库。").color(RED))
                .into();
        }
        page = page.push(
            container(row![
                column![
                    bold("自动发现公开仓库", 13),
                    hint("匿名检测清单外的仓库，无法公开读取时直连 GitHub。第三方节点可能获知私有仓库名称。")
                ].spacing(5).width(Fill),
                toggler(discovery).size(19).on_toggle_maybe(self.busy.is_none().then_some(|enabled| {
                    if enabled { Message::EnableDiscovery } else { Message::Run(Job::Discovery(false)) }
                })),
            ].spacing(16).align_y(Center)).padding(18)
        );
        if discovery && let Some(warning) = &s.environment.discovery_warning {
            page = page.push(hint(warning).color(RED));
        }
        let add = self
            .idle(Job::Add(self.route.clone()))
            .filter(|_| !self.route.trim().is_empty());
        let query = self.filter.trim().to_lowercase();
        let visible: Vec<_> = s
            .routes
            .iter()
            .filter(|r| r.repository_url.to_lowercase().contains(&query))
            .collect();
        let count = if query.is_empty() {
            format!("{} 个", visible.len())
        } else {
            format!("{} / {} 个", visible.len(), s.routes.len())
        };
        let mut toolbar = row![bold("已添加仓库", 12), hint(count), space().width(Fill)]
            .spacing(9)
            .align_y(Center);
        if !s.routes.is_empty() {
            toolbar = toolbar.push(input("搜索仓库地址", &self.filter, Message::Search).width(250))
        }
        page = page
            .push(section(
                "公开加速仓库",
                "输入 owner/repository，或完整的 GitHub HTTPS 地址，可带或不带 .git。",
                space(),
            ))
            .push(
                row![
                    input(
                        "owner/repository 或完整 GitHub 地址",
                        &self.route,
                        Message::Route
                    )
                    .on_submit_maybe(add.clone()),
                    btn("加入清单", add, true)
                ]
                .spacing(8)
                .align_y(Center),
            )
            .push(container(toolbar).padding(padding::top(22).bottom(9)))
            .push(line());
        if s.routes.is_empty() {
            page = page.push(empty(
                "清单为空",
                if discovery {
                    "自动发现已开启，无需手动添加仓库。"
                } else {
                    "添加公开仓库或开启自动发现后即可启用。"
                },
            ))
        } else if visible.is_empty() {
            page = page.push(empty("没有匹配的仓库", "换个关键词试试。"))
        }
        for route in visible {
            page = page
                .push(
                    container(
                        row![
                            label(&route.repository_url, 13)
                                .font(Font::MONOSPACE)
                                .width(Fill),
                            link("删除", Message::Run(Job::Remove(route.id.clone())))
                        ]
                        .spacing(8)
                        .align_y(Center),
                    )
                    .padding([11, 3]),
                )
                .push(line())
        }
        page.into()
    }

    fn downloads(&self, s: &AppSnapshot) -> View<'_> {
        let waiting = matches!(self.busy, Some(Job::Download(..)));
        let ready = has_pool(s) && self.core_error.is_none();
        let start = self
            .idle(Job::Download(self.url.clone(), self.attempted.clone()))
            .filter(|_| {
                ready
                    && !self.url.trim().is_empty()
                    && self.download.as_ref().is_none_or(|d| d.has_remaining)
            });
        let mut body = column![
            hint("粘贴公开的 GitHub 或 Raw 文件地址。"),
            input("https://github.com/…", &self.url, Message::Url)
                .id("download-url")
                .on_input_maybe((!waiting).then_some(Message::Url))
                .on_submit_maybe(start.clone()),
        ]
        .spacing(12);
        if self.core_error.is_some() {
            body = body.push(bold("核心库故障，请重新安装 GitBoost。", 13).color(RED));
        } else if waiting {
            body = body.push(hint("检测线路…"));
        } else if let Some(d) = &self.download {
            if let Some(f) = &d.failure {
                body = body
                    .push(bold(&f.message, 13).color(RED))
                    .push(hint(&f.detail).wrapping(text::Wrapping::WordOrGlyph));
            } else {
                body = body.push(
                    bold(
                        format!("已通过 {} 打开 {}", d.target.node_name, d.target.file_name),
                        13,
                    )
                    .wrapping(text::Wrapping::WordOrGlyph),
                );
            }
            if d.has_remaining && ready {
                body = body.push(btn("换线重试", start, false));
            } else if d.failure.is_some() && !d.has_remaining {
                body = body.push(hint("已尝试所有可用线路。"));
            }
        } else if ready {
            body = body.push(btn("开始下载", start, true));
        }
        if !ready && self.core_error.is_none() && !waiting {
            body = body
                .push(hint("自动线路池中还没有可用线路"))
                .push(self.test_button("先检测线路"));
            if let Some((n, total)) = self.progress {
                body = body
                    .push(iced::widget::progress_bar(0.0..=total.max(1) as f32, n as f32).girth(3));
            }
        }
        body.push(hint(
            "第三方节点可见仓库路径和文件名。请勿粘贴带凭据或 Token 的地址。",
        ))
        .into()
    }

    fn diagnostics(&self, s: &AppSnapshot) -> View<'_> {
        let env = &s.environment;
        let check = self.idle(Job::Diagnose(self.path.clone()));
        let path_row = row![input("仓库本地路径（可留空）", &self.path, Message::Path)
            .on_submit_maybe(check.clone())];
        #[cfg(any(windows, target_os = "macos"))]
        let path_row = path_row.push(btn(
            "选择目录",
            self.busy
                .is_none()
                .then_some(Message::Pick(Picker::Repository)),
            false,
        ));
        let item = |name: &str, value: &str, detail: &str| {
            container(
                column![
                    hint(name),
                    bold(value, 13),
                    label(detail, 10)
                        .color(MUTED)
                        .width(Fill)
                        .wrapping(iced::widget::text::Wrapping::Glyph)
                ]
                .spacing(8),
            )
            .width(Fill)
            .padding(17)
        };
        let conflicts = if env.conflict_scan_error.is_some() {
            "检查失败".into()
        } else if env.conflicts == 0 {
            "未发现".into()
        } else {
            format!("{} 条", env.conflicts)
        };
        let mut page = column![
            header(
                "诊断与恢复",
                "检查 Git 路径、配置、URL 重写冲突和显式 pushurl，报告会自动脱敏。",
                btn("运行诊断", check.clone(), true)
            ),
            line(),
            row![
                item(
                    "系统 Git",
                    env.git_version.as_deref().unwrap_or("未找到"),
                    env.git_path.as_deref().unwrap_or("—")
                ),
                divider(),
                item(
                    if self.services.system_git {
                        "系统配置"
                    } else {
                        "独立配置"
                    },
                    if env.include_registered {
                        "已注册"
                    } else {
                        "未注册"
                    },
                    &env.config_path
                ),
                divider(),
                item(
                    "重写冲突",
                    &conflicts,
                    env.conflict_scan_error
                        .as_deref()
                        .unwrap_or(if self.services.system_git {
                            "检查系统 Git 和指定仓库。"
                        } else {
                            "仅检查独立配置和指定仓库。"
                        })
                )
            ]
            .height(iced::Length::Shrink),
            line(),
            section(
                "仓库检查",
                "选择本地仓库，检查 origin 的读取、推送和显式 pushurl。留空时使用示例地址。",
                space()
            ),
            path_row
                .push(btn("清空", Message::Path(String::new()), false))
                .spacing(8)
                .align_y(Center)
        ];
        if let Some(report) = &self.report {
            page = page
                .push(section(
                    "诊断结果",
                    if self.services.system_git {
                        "使用系统 Git 配置。"
                    } else {
                        "使用独立 Git 配置。"
                    },
                    btn(
                        "复制脱敏报告",
                        Message::Copy(report.report_text.clone()),
                        false,
                    ),
                ))
                .push(
                    container(
                        label(&report.report_text, 12)
                            .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                    )
                    .width(Fill)
                    .padding(16)
                    .style(panel),
                );
        }
        page.push(section(
            "数据与恢复",
            if self.services.system_git {
                "恢复将移除系统 Git 中的 GitBoost 包含项，不修改仓库 remote。"
            } else {
                "恢复只清空独立配置的重写规则，不修改仓库 remote。"
            },
            space(),
        ))
        .push(
            row![
                btn("清理日志", self.idle(Job::Clear), false),
                btn("恢复 Git 配置", self.idle(Job::Restore), false)
            ]
            .spacing(8),
        )
        .into()
    }

    fn logs(&self, s: &AppSnapshot) -> View<'_> {
        let events = self.usage.as_ref().map_or(&[][..], |u| u.events.as_slice());
        let enabled = s.settings.usage_logging_enabled;
        let configured =
            s.environment.include_registered && (enabled || s.settings.acceleration_enabled);
        let summary =
            |name: &str, value: String| column![hint(name), bold(value, 13)].spacing(6).width(Fill);
        let log_row = |fields: [String; 5]| {
            row(fields
                .into_iter()
                .zip([22, 32, 23, 11, 12])
                .map(|(v, w)| label(v, 11).width(FillPortion(w)).into()))
            .spacing(6)
            .padding(12)
        };
        let table = events
            .iter()
            .map(|e| {
                [
                    e.occurred_at
                        .with_timezone(&chrono::Local)
                        .format("%m/%d %H:%M:%S")
                        .to_string(),
                    format!(
                        "git {}  {}{}",
                        e.command,
                        e.repository,
                        e.attempts
                            .map(|n| format!(" · {n} 次尝试"))
                            .unwrap_or_default()
                    ),
                    e.node_name
                        .clone()
                        .unwrap_or_else(|| e.connection_host.clone()),
                    if e.succeeded {
                        "成功".into()
                    } else {
                        format!("失败 {}", e.exit_code)
                    },
                    format!("{} ms", e.duration_ms),
                ]
            })
            .collect::<Vec<_>>();
        let copy = (!table.is_empty()).then(|| {
            Message::Copy(
                table
                    .iter()
                    .map(|r| r.join("\t"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        });
        let toggle = toggler(enabled)
            .size(19)
            .style(move |t, s| toggler::Style {
                background: if enabled { BLUE } else { EDGE }.into(),
                ..toggler::default(t, s)
            })
            .on_toggle(|v| Message::Run(Job::Usage(v)));
        let listening = self.usage.as_ref().is_some_and(|u| u.listening);
        let state = if !enabled {
            "已关闭"
        } else if !listening {
            "未监听"
        } else if !configured {
            "等待接入"
        } else if s.environment.trace2_target_overridden {
            "接入已失效"
        } else {
            "正在记录"
        };
        let config = if configured {
            if self.services.system_git {
                "已写入系统 Git"
            } else {
                "已写入独立配置"
            }
        } else {
            "开启加速后接入"
        };
        let mut page = column![
            header(
                "使用日志",
                "记录 Git 实际启动的 HTTPS 远端连接，用来确认本次 clone、fetch 或 pull 走了哪条线路。",
                row![btn("复制日志", copy, false), btn("清空", self.idle(Job::Clear), false)].spacing(8)
            ),
            container(
                row![
                    summary("审计状态", state.into()),
                    summary("配置状态", config.into()),
                    summary("本机记录", format!("{} 条", events.len())),
                    toggle
                ].align_y(Center)
            ).style(card).padding(22),
            container(hint(if self.services.system_git {"仅保存脱敏结果。节点检测和自动发现的重定向请求不会出现在这里。"}else{"仅记录使用独立配置的 Git 操作。终端的默认 Git 操作不会出现在这里。"})).padding([22, 0]),
            line(),
            log_row(["时间", "操作 / 仓库", "实际线路", "结果", "耗时"].map(String::from)),
            line()
        ];
        if events.is_empty() {
            page = page.push(empty(
                "还没有使用记录",
                "开启记录并接入后，Git 的 HTTPS 读取结果会出现在这里。",
            ))
        }
        for data in table {
            page = page.push(log_row(data)).push(line())
        }
        page.into()
    }

    fn settings(&self, s: &AppSnapshot) -> View<'_> {
        const INTERVALS: [(&str, u32); 6] = [
            ("关闭", 0),
            ("每小时", 60),
            ("每 8 小时", 480),
            ("每天", 1440),
            ("每周", 10080),
            ("每月", 43200),
        ];
        const LEVELS: [(&str, &str); 3] =
            [("仅错误", "error"), ("信息", "info"), ("调试", "debug")];
        let interval = pick_list(
            INTERVALS.map(|i| i.0),
            INTERVALS.iter().find(|i| i.1 == self.minutes).map(|i| i.0),
            |v| Message::Minutes(INTERVALS.iter().find(|i| i.0 == v).unwrap().1),
        );
        let level = pick_list(
            LEVELS.map(|i| i.0),
            LEVELS.iter().find(|i| i.1 == self.level).map(|i| i.0),
            |v| Message::Level(LEVELS.iter().find(|i| i.0 == v).unwrap().1),
        );
        let setting = |name: &str, detail: &str, control: View<'static>| {
            column![
                container(
                    row![
                        column![bold(name, 12), hint(detail)].spacing(4).width(Fill),
                        control
                    ]
                    .align_y(Center)
                    .spacing(12)
                )
                .padding([18, 4]),
                line()
            ]
        };
        let switch = |on, job: fn(bool) -> Job| {
            toggler(on)
                .size(19)
                .style(move |t, s| toggler::Style {
                    background: if on { BLUE } else { EDGE }.into(),
                    ..toggler::default(t, s)
                })
                .on_toggle_maybe(self.busy.is_none().then_some(move |v| Message::Run(job(v))))
        };
        #[cfg(any(windows, target_os = "macos"))]
        let login = match &self.login {
            Ok(enabled) => switch(*enabled, Job::Login).into(),
            Err(error) => hint(error).color(RED).into(),
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let login = hint("仅 macOS / Windows").into();
        let endpoint = format!(
            "允许本机 MCP 客户端通过 http://127.0.0.1:{}/mcp 添加公开仓库。",
            self.services.mcp_port()
        );
        let page = column![
            header(
                "常规",
                "GitBoost 不上传使用数据，节点、健康状态和诊断日志均保存在本机。",
                btn(
                    "保存设置",
                    self.idle(Job::Save(self.minutes, self.level.into())),
                    true
                )
            ),
            line(),
            setting(
                "后台健康检查",
                "维护 10 条可用线路，不足时继续检测，找到 10 条后停止。",
                interval
                    .width(140)
                    .text_size(12)
                    .padding(8)
                    .style(select_style)
                    .into()
            ),
            setting(
                "登录时启动",
                "登录后在托盘启动 GitBoost，保留当前配置模式。",
                login
            ),
            setting(
                "MCP 服务",
                &endpoint,
                switch(s.settings.mcp_enabled, Job::Mcp).into()
            ),
            setting("智能重试", "克隆持续低速或断开时，最多尝试 3 个加速节点，最后尝试 GitHub 直连。换线会从头下载。",
                switch(s.settings.smart_retry,Job::Retry).into()),
            setting("终端接入", if !self.services.system_git {"隔离实例不修改终端，仅接受隔离入口。"}
                else if s.settings.smart_retry {&self.access} else {"未接入。关闭后请重开终端或运行 hash -r。"},
                if self.services.system_git && s.settings.smart_retry {
                    row![btn("检测",self.idle(Job::Detect),false),
                    btn("复制 IDE 路径",self.wrapper.clone().map(Message::Copy),false)].spacing(6).into()
                } else {space().into()}),
            setting(
                "日志级别",
                "日志会移除凭据、查询参数和命令环境。",
                level
                    .width(140)
                    .text_size(12)
                    .padding(8)
                    .style(select_style)
                    .into()
            ),
        ];
        page.push(
            row![
                link(
                    "DiscoverBox",
                    Message::Run(Job::Link("https://github.com/DiscoverBox"))
                ),
                link("第三方许可", Message::Notices)
            ]
            .spacing(10)
            .padding(padding::top(16)),
        )
        .push(foot(if self.services.system_git {
            "GitBoost · 系统 Git 配置"
        } else {
            "GitBoost · 独立配置，不影响系统 Git"
        }))
        .into()
    }

    fn nodes(&self, s: &AppSnapshot) -> View<'_> {
        #[cfg(any(windows, target_os = "macos"))]
        let export = self.busy.is_none().then_some(Message::Pick(Picker::Export));
        #[cfg(not(any(windows, target_os = "macos")))]
        let export = self.idle(Job::Export(None));
        let mut page = column![header(
            "节点管理",
            "添加并管理自己的代理地址，系统节点由 GitBoost 维护。",
            row![
                btn(
                    "添加节点",
                    self.busy.is_none().then_some(Message::AddNodes),
                    false
                ),
                self.test_button("检测线路")
            ]
            .spacing(8)
        )];
        let custom = s
            .nodes
            .iter()
            .filter(|n| !n.node.built_in)
            .collect::<Vec<_>>();
        let count = s.nodes.len() - custom.len();
        if custom.is_empty() {
            page = page.push(
                container(empty(
                    "还没有自定义节点",
                    "通常无需添加，GitBoost 会自动使用系统线路。",
                ))
                .style(panel),
            )
        }
        for n in custom {
            let id = &n.node.id;
            let state = if n.node.enabled {
                status(&n.health)
            } else {
                "已停用".into()
            };
            page = page.push(
                container(
                    row![
                        column![bold(&n.node.name, 13), hint(&n.node.rewrite_base)]
                            .spacing(5)
                            .width(Fill),
                        column![bold(state, 12), hint(checked(&n.health))]
                            .spacing(5)
                            .width(140),
                        link("检测", Message::Run(Job::Test(id.clone()))),
                        link("管理", Message::EditNode(id.clone()))
                    ]
                    .align_y(Center)
                    .spacing(10),
                )
                .padding(12),
            );
            if let Some(error) = &n.health.failure_reason {
                page = page.push(hint(error).color(RED))
            }
            page = page.push(line())
        }
        let refreshing = matches!(self.busy, Some(Job::Refresh));
        page.push(
            container(
                row![
                    label(
                        format!(
                            "系统线路 {count} 个 · 使用公开仓库进行隔离检测，不修改全局 Git 配置"
                        ),
                        11
                    )
                    .color(MUTED)
                    .width(Fill),
                    link(
                        if refreshing {
                            "正在更新…"
                        } else {
                            "刷新系统线路"
                        },
                        Message::Run(Job::Refresh)
                    )
                ]
                .align_y(Center),
            )
            .padding(padding::top(8)),
        )
        .push(btn("导出自定义节点", export, false))
        .into()
    }

    fn discovery_notice(&self, s: &AppSnapshot) -> View<'static> {
        let mut body = column![
                    label("GitBoost 会通过第三方节点匿名检测清单外的仓库，不使用你的 GitHub 登录凭据。节点可能获知仓库名称，包括私有仓库名称。", 14),
                    hint("第三方节点可见仓库路径和传输内容。请只加速公开仓库。"),
                    hint("请保持 GitBoost 在后台运行。若异常退出后 Git 无法访问，请重启 GitBoost。"),
                    hint(if self.services.system_git {"规则和 Trace2 监听会写入系统 Git 配置，影响终端和其他 Git 客户端。"} else {"仅写入独立配置，不影响系统 Git。"})
                ].spacing(12);
        if let Some(warning) = &s.environment.discovery_warning {
            body = body.push(hint(warning).color(RED));
        }
        body.into()
    }

    fn main_modal<'a>(&'a self, dialog: &'a MainDialog, s: &AppSnapshot, max_height: f32) -> View<'a> {
        let completed = self.download.as_ref().is_some_and(|d| d.failure.is_none())
            && !matches!(self.busy, Some(Job::Download(..)));
        let (title, body, action): (&str, View, View) = match dialog {
            MainDialog::Download => (
                "文件下载",
                self.downloads(s),
                btn("完成", Message::CloseMainDialog, false),
            ),
            MainDialog::Consent if !s.settings.discovery_requested() => {
                let scope = if s.settings.route_scope == RouteScope::Global {
                    "当前是全局加速，所有 GitHub HTTPS 读取都会经过第三方节点。"
                } else {
                    "当前只加速清单中的公开仓库。"
                };
                let body = column![
                    label("第三方加速节点可以看到被访问的仓库路径和传输内容。请只使用公开仓库，勿传输私有内容或敏感信息。", 14),
                    hint(scope),
                    hint(if self.services.system_git {"开启后将向系统 Git 注册规则和 Trace2 监听，影响终端及其他 Git 客户端。"}else{"本次确认仅用于独立配置，写入的配置不会作用于系统 Git。"})
                ].spacing(12);
                (
                    "首次开启加速",
                    body.into(),
                    btn("了解并开启加速", self.idle(Job::Consent), true),
                )
            }
            MainDialog::Consent => {
                let (title, job) = ("开启加速与自动发现", Job::Consent);
                (
                    title,
                    self.discovery_notice(s),
                    btn("了解并开启", self.idle(job), true),
                )
            }
            MainDialog::Conflict(target) => (
                "Git Trace2 已被其他工具使用",
                hint(format!(
                    "当前目标为 {target}。可保留原目标，或将当前配置切换到 GitBoost。"
                ))
                .into(),
                btn("切换到 GitBoost", self.idle(Job::ReplaceTrace), true),
            ),
        };
        let mut actions = row![space().width(Fill)].spacing(8);
        if matches!(dialog, MainDialog::Conflict(_)) {
            actions = actions.push(btn("保留原配置", self.idle(Job::Restore), false));
        } else if !matches!(dialog, MainDialog::Download) {
            actions = actions.push(btn("取消", Message::CloseMainDialog, false));
        }
        let mut content = column![
            row![
                bold(title, 17).width(Fill),
                link("关闭", Message::CloseMainDialog)
            ]
            .align_y(Center),
            container(scrollable(container(body).padding(padding::right(8))))
                .max_height(max_height)
        ]
        .spacing(16);
        if !matches!(dialog, MainDialog::Download) || completed {
            content = content.push(actions.push(action));
        }
        container(content).width(340).padding(18).style(card).into()
    }

    fn modal<'a>(&'a self, dialog: &'a Dialog, s: &AppSnapshot) -> View<'a> {
        let (title, body, action): (&str, View, View) = match dialog {
            Dialog::Retry(entries) => (
                "开启智能重试？",
                column![
                    hint("将添加用户级命令入口并更新以下终端配置。请重开终端，已有同名函数或改动会阻止接入。"),
                    scrollable(label(entries.preview(),12)).height(145),
                    hint("仅适用于公开仓库。全局加速和自动发现可能向第三方暴露仓库路径。")
                ].spacing(10).into(),
                btn("确认并开启",self.idle(Job::Retry(true)),true)
            ),
            Dialog::Notices => (
                "第三方许可",
                scrollable(
                    container(label(include_str!("../NOTICE"), 12)).padding(padding::right(16)),
                )
                .height(280)
                .into(),
                btn(
                    "访问 MirrorHub",
                    self.idle(Job::Link("https://github.com/mihsian77/MirrorHub")),
                    false,
                ),
            ),
            Dialog::Discovery => {
                let (title, job) = if s.settings.route_scope == RouteScope::Global {
                    ("切换到清单并开启自动发现？", Job::ConfirmAllowlist)
                } else {
                    ("开启自动发现公开仓库？", Job::Discovery(true))
                };
                (
                    title,
                    container(scrollable(container(self.discovery_notice(s)).padding(padding::right(16))))
                        .max_height(235)
                        .into(),
                    btn("了解并开启", self.idle(job), true),
                )
            }
            Dialog::Import { editor, feedback } => {
                let field = text_editor(editor)
                    .id("node-import")
                    .placeholder("https://proxy.example")
                    .height(132)
                    .padding(11)
                    .size(13)
                    .on_action(Message::EditImport)
                    .style(|theme, state| text_editor::Style {
                        background: color!(0xfbfdff).into(),
                        border: border::rounded(8).width(1).color(
                            if matches!(state, text_editor::Status::Focused { .. }) {
                                BLUE
                            } else {
                                EDGE
                            },
                        ),
                        value: INK,
                        ..text_editor::default(theme, state)
                    });
                let mut body = column![
                    label("每行输入一个 HTTPS 代理地址，也可以粘贴节点 JSON。", 13),
                    field,
                    hint("会自动补全 GitHub 重写路径。请勿包含账号、密码、令牌或查询参数。")
                ]
                .spacing(10);
                if let Some(result) = feedback {
                    body = body.push(bold(
                        format!(
                            "新增 {} 个，重复 {} 个，未添加 {} 个",
                            result.imported,
                            result.duplicates,
                            result.rejected.len()
                        ),
                        12,
                    ));
                    if !result.rejected.is_empty() {
                        let errors = Column::with_children(result.rejected.iter().map(|item| {
                            column![label(&item.input, 12), hint(&item.reason).color(RED)]
                                .spacing(3)
                                .into()
                        }))
                        .spacing(9);
                        body = body.push(scrollable(errors).height(96));
                    }
                }
                let add =
                    (self.busy.is_none() && !editor.is_empty()).then_some(Message::SubmitImport);
                ("添加自定义节点", body.into(), btn("添加", add, true))
            }
            Dialog::Edit(id) => {
                let enabled = s.nodes.iter().any(|n| &n.node.id == id && n.node.enabled);
                let save = self
                    .idle(Job::Rename(id.clone(), self.input.trim().into()))
                    .filter(|_| !self.input.trim().is_empty());
                let toggle = btn(
                    if enabled {
                        "停用节点"
                    } else {
                        "启用节点"
                    },
                    self.idle(Job::EnableNode(id.clone(), !enabled)),
                    false,
                );
                let delete = btn("删除节点", self.idle(Job::DeleteNode(id.clone())), false);
                let body = column![
                    hint("节点名称"),
                    input("名称", &self.input, Message::Input)
                        .id("node-name")
                        .on_submit_maybe(save.clone()),
                    hint("重写前缀"),
                    label(
                        s.nodes
                            .iter()
                            .find(|n| &n.node.id == id)
                            .map(|n| n.node.rewrite_base.as_str())
                            .unwrap_or("—"),
                        12
                    ),
                    row![toggle, delete].spacing(8)
                ]
                .spacing(12);
                ("管理节点", body.into(), btn("保存", save, true))
            }
        };
        let cancel = btn("取消", Message::Cancel, false);
        let actions = row![];
        #[cfg(any(windows, target_os = "macos"))]
        let actions = if matches!(dialog, Dialog::Import { .. }) {
            actions.push(btn(
                "从 JSON 导入",
                self.busy.is_none().then_some(Message::Pick(Picker::Import)),
                false,
            ))
        } else {
            actions
        };
        container(
            column![
                row![bold(title, 18).width(Fill), link("关闭", Message::Cancel)],
                body,
                actions
                    .push(space().width(Fill))
                    .push(cancel)
                    .push(action)
                    .spacing(10)
            ]
            .spacing(22),
        )
        .width(if matches!(dialog, Dialog::Import { .. }) {
            540
        } else {
            490
        })
        .padding(26)
        .style(card)
        .into()
    }
}
