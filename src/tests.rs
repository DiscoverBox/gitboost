use super::*;
use iced::{mouse, Color, Event, Pixels, Point, Renderer};
use iced_runtime::{
    core::{clipboard, renderer::Headless},
    UserInterface,
};

fn setup() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(AppCore::new(dir.path().to_owned()).unwrap());
    let mut app = App::new(Services::new(
        core,
        false,
        iced::futures::channel::mpsc::unbounded().0,
    ));
    app.snapshot = Some(app.services.core.snapshot().unwrap());
    (dir, app)
}

#[test]
fn desktop_window_leaves_room_for_the_title_bar_and_taskbar() {
    assert_eq!(fit_window(Size::new(1920., 1040.), DEFAULT_SIZE), DEFAULT_SIZE);
    assert_eq!(fit_window(Size::new(1024., 728.), DEFAULT_SIZE), DEFAULT_SIZE);
    assert_eq!(
        fit_window(Size::new(900., 650.), DEFAULT_SIZE),
        Size::new(868., 586.)
    );
    assert_eq!(fit_window(Size::new(1024., 728.), MAIN_SIZE), MAIN_SIZE);
    // 1366x768 at 150% DPI has ~911x472 logical work area after taskbar.
    assert_eq!(
        fit_window(Size::new(911., 472.), MAIN_SIZE),
        Size::new(380., 408.)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_chinese_page_titles_use_one_face_per_weight() {
    use iced::advanced::graphics::text::{
        cosmic_text::{Buffer, Metrics, Shaping},
        font_system, to_attributes,
    };
    let (regular, emphasis) = *ui::CHINESE;
    let mut fonts = font_system().write().unwrap();
    let system = fonts.raw();
    for font in [regular, emphasis] {
        let mut buffer = Buffer::new(system, Metrics::new(30., 36.));
        buffer.set_text(
            system,
            "总览路由清单文件下载使用日志环境诊断设置",
            &to_attributes(font),
            Shaping::Advanced,
            None,
        );
        let ids = buffer
            .layout_runs()
            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.font_id))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(ids.len(), 1, "mixed Chinese glyphs for {font:?}");
    }
}

#[tokio::test]
async fn multiline_import_keeps_feedback_and_round_trips_a_json_file() {
    use iced::futures::StreamExt;
    use text_editor::{Action, Edit};
    let (dir, mut app) = setup();
    let _ = app.update(Message::AddNodes);
    let paste = "https://one.example\r\nhttps://two.example\r\nhttps://one.example/\r\nhttp://invalid.example";
    let _ = app.update(Message::EditImport(Action::Edit(Edit::Paste(Arc::new(
        paste.into(),
    )))));
    let mut stream = iced_runtime::task::into_stream(app.update(Message::SubmitImport)).unwrap();
    while let Some(event) = stream.next().await {
        if let iced_runtime::Action::Output(msg) = event {
            let _ = app.update(msg);
        }
    }
    let Some(Dialog::Import {
        editor,
        feedback: Some(result),
    }) = &app.dialog
    else {
        panic!("partial import should leave the editor open");
    };
    assert_eq!(editor.line_count(), 4);
    assert_eq!(
        (result.imported, result.duplicates, result.rejected.len()),
        (2, 1, 1)
    );
    assert_eq!(
        app.snapshot
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .filter(|n| !n.node.built_in)
            .count(),
        2
    );
    let _ = app.update(Message::EditImport(Action::Edit(Edit::Enter)));
    assert!(matches!(
        app.dialog,
        Some(Dialog::Import { feedback: None, .. })
    ));
    let _ = app.update(Message::Cancel);
    assert!(app.dialog.is_none());

    let path = dir.path().join("测试 节点.json");
    Job::Export(Some(path.clone()))
        .execute(&app.services, |_, _| {})
        .unwrap();
    let (_other_dir, other) = setup();
    let import = Job::ImportFile(path);
    for expected in [(2, 0), (0, 2)] {
        let ResultData::Imported(result) = import.execute(&other.services, |_, _| {}).unwrap()
        else {
            panic!("missing import details");
        };
        assert_eq!((result.imported, result.duplicates), expected);
        assert!(result.rejected.is_empty());
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn native_picker_cancel_and_stale_results_do_not_mutate_state() {
    let (_dir, mut app) = setup();
    let id = window::Id::unique();
    app.settings_window = Some(id);
    app.path = "original".into();
    for picker in [Picker::Repository, Picker::Import, Picker::Export] {
        let _ = app.update(Message::Pick(picker));
        assert!(app.picking);
        let _ = app.update(Message::Picked(id, picker, None));
        assert!(!app.picking && app.busy.is_none());
    }
    let _ = app.update(Message::Picked(
        window::Id::unique(),
        Picker::Repository,
        Some("old".into()),
    ));
    assert_eq!(app.path, "original");
    let _ = app.update(Message::Picked(
        id,
        Picker::Repository,
        Some("新 仓库".into()),
    ));
    assert_eq!(app.path, "新 仓库");
}

#[test]
fn background_check_waits_for_dialog_and_rechecks_settings_when_idle() {
    let (_dir, mut app) = setup();
    for minutes in [0, 60] {
        let _ = app.update(Message::Run(Job::Acceleration(true)));
        assert!(matches!(app.main_dialog, Some(MainDialog::Consent)));
        let _ = app.update(Message::Run(Job::CheckPool));
        let _ = app.update(Message::Run(Job::CheckPool));
        assert!(app.check_pending && app.busy.is_none());
        app.snapshot.as_mut().unwrap().settings.health_check_minutes = minutes;
        let _ = app.update(Message::CloseMainDialog);
        assert!(!app.check_pending);
        assert_eq!(matches!(app.busy, Some(Job::CheckPool)), minutes > 0);
    }
}

#[tokio::test]
async fn scheduled_check_runs_after_a_snapshot_finishes() {
    use iced::futures::StreamExt;
    let (_dir, mut app) = setup();
    let mut load = iced_runtime::task::into_stream(app.update(Message::Run(Job::Load))).unwrap();
    let _ = app.update(Message::Run(Job::CheckPool));
    assert!(matches!(app.busy, Some(Job::Load)));
    while let Some(action) = load.next().await {
        if let iced_runtime::Action::Output(message) = action {
            let _ = app.update(message);
        }
    }
    assert!(matches!(app.busy, Some(Job::CheckPool)));
    assert!(!app.check_pending);
}

#[test]
fn disabling_background_checks_cancels_pending_discovery() {
    let (_dir, mut app) = setup();
    app.snapshot.as_mut().unwrap().settings.health_check_minutes = 0;
    let _ = app.update(Message::Run(Job::CheckPool));
    assert!(app.busy.is_none());
}

#[test]
fn login_items_preserve_the_selected_profile_and_use_separate_mcp_ports() {
    let (_dir, app) = setup();
    let isolated = &app.services;
    let mut system = isolated.clone();
    system.system_git = true;
    assert!(system_profile([]));
    assert!(system_profile(["--system-git".into()]));
    assert_eq!(system.login_item().0, "GitBoost");
    assert_eq!(system.login_item().1, ["--background"]);
    assert_ne!(isolated.login_item().0, system.login_item().0);
    assert_eq!(isolated.login_item().1, ["--background", "--isolated"]);
    for service in [isolated, &system] {
        assert_eq!(
            system_profile(service.login_item().1.iter().map(Into::into)),
            service.system_git
        );
    }
    assert_eq!(isolated.mcp_port(), 38477);
    assert_eq!(system.mcp_port(), 38476);
}

#[test]
fn external_changes_update_the_ui_without_overwriting_in_flight_work() {
    let (_dir, mut app) = setup();
    let (tx, mut rx) = iced::futures::channel::mpsc::unbounded();
    let host = Services::new(app.services.core.clone(), false, tx);
    host.snapshot_updated(host.core.add_route("rust-lang/rust").unwrap());
    let _ = app.update(rx.try_recv().unwrap());
    assert_eq!(app.snapshot.as_ref().unwrap().routes.len(), 1);
    host.usage_changed();
    let _ = app.update(rx.try_recv().unwrap());
    assert!(app.busy.is_none());
    app.settings_window = Some(window::Id::unique());
    app.page = Page::Usage;
    host.usage_changed();
    let _ = app.update(rx.try_recv().unwrap());
    assert!(matches!(app.busy, Some(Job::ReadLog)));
    host.snapshot_updated(host.core.add_route("iced-rs/iced").unwrap());
    let _ = app.update(rx.try_recv().unwrap());
    assert!(app.reload_pending);
    assert_eq!(app.snapshot.as_ref().unwrap().routes.len(), 1);
    let _ = app.update(Message::Finished(Box::new(Completion {
        result: Ok(ResultData::Note(String::new())),
        snapshot: None,
        usage: host.core.usage_log(),
    })));
    assert!(matches!(app.busy, Some(Job::Load)));
    assert!(!app.reload_pending);
}

// Run in a child so other tests and the developer's actual Git profile are unaffected.
fn isolated_git_config() -> Option<PathBuf> {
    const MARKER: &str = "GITBOOST_ICED_TEST_HOME";
    let Some(home) = std::env::var_os(MARKER) else {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .current_dir(dir.path())
            .env(MARKER, dir.path())
            .env("HOME", dir.path())
            .env("GIT_CONFIG_GLOBAL", dir.path().join("test.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", dir.path().join("system.gitconfig"))
            .status()
            .unwrap();
        assert!(status.success());
        return None;
    };
    let global = Path::new(&home).join("test.gitconfig");
    assert_eq!(
        std::env::var_os("GIT_CONFIG_GLOBAL").as_deref(),
        Some(global.as_os_str())
    );
    Some(global)
}

fn available_health() -> HealthSummary {
    HealthSummary {
        status: NodeStatus::Available,
        in_auto_pool: true,
        attempt_count: 1,
        success_count: 1,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_checks_the_next_planned_node_and_finalizes_revoked_tasks() {
    use gitboost::control::{self, Attempt, Outcome, Plan};
    use std::{collections::HashMap, fs};

    let Some(_) = isolated_git_config() else {
        return;
    };
    let (dir, app) = setup();
    let core = &app.services.core;
    core.import_nodes("https://a.example\nhttps://b.example\nhttps://c.example\nhttps://d.example")
        .unwrap();
    let mut health = HashMap::new();
    for entry in core.snapshot().unwrap().nodes {
        if !entry.node.built_in {
            health.insert(entry.node.id, available_health());
        }
    }
    fs::write(
        dir.path().join("health.json"),
        serde_json::to_vec(&health).unwrap(),
    )
    .unwrap();
    core.set_route_scope(RouteScope::Global, false).unwrap();
    core.acknowledge_consent().unwrap();
    core.set_acceleration(true, false).unwrap();
    core.set_smart_retry(true).unwrap();
    control::start(app.services.clone()).unwrap();

    for delete in [false, true] {
        let (socket, plan) = control::request_plan(dir.path(), TEST_REPOSITORY.into()).unwrap();
        let Plan::Accelerated { task, nodes, .. } = plan else {
            panic!("{plan:?}")
        };
        let report = |index: usize| {
            control::report(
                &socket,
                Attempt {
                    task: task.clone(),
                    number: index as u8 + 1,
                    node_id: Some(nodes[index].id.clone()),
                    outcome: Outcome::Limited,
                    exit_code: 128,
                    duration_ms: 17,
                    finished: false,
                },
            )
            .unwrap()
        };
        let index = if delete {
            core.delete_node(&nodes[1].id).unwrap();
            0
        } else {
            // Changing the current route must not invalidate the next enabled candidate.
            core.set_node_enabled(&nodes[0].id, false).unwrap();
            assert!(report(0));
            assert!(core.usage_log().unwrap().events.is_empty());
            core.set_node_enabled(&nodes[2].id, false).unwrap();
            1
        };
        assert!(!report(index));
        let log = core.usage_log().unwrap();
        let mut events = log.events.iter().filter(|e| e.id == task);
        let event = events.next().unwrap();
        assert_eq!(event.attempts, Some(index as u8 + 1));
        assert_eq!(event.duration_ms, 17 * (index as u64 + 1));
        assert_eq!(event.exit_code, 128);
        assert!(events.next().is_none());
    }
    core.restore_git_config().unwrap();
}

#[test]
fn system_git_enable_and_restore_preserve_existing_config() {
    use gitboost::git;
    use std::{fs, process::Command};

    let Some(global) = isolated_git_config() else {
        return;
    };
    let original = "[test]\n\tkeep = true\n";
    fs::write(&global, original).unwrap();
    let (dir, mut app) = setup();
    app.services.system_git = true;
    fs::write(
        dir.path().join("health.json"),
        serde_json::to_vec(&std::collections::HashMap::from([(
            FASTGIT_REWRITE_BASE,
            available_health(),
        )]))
        .unwrap(),
    )
    .unwrap();
    let effective_url = |url: &str| {
        let output = Command::new("git")
            .args(["ls-remote", "--get-url", url])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let run = |job: Job| job.execute(&app.services, |_, _| {}).unwrap();
    run(Job::Add("rust-lang/rust".into()));
    run(Job::Consent);
    let manual = "https://github.com/rust-lang/rust.git";
    let unlisted = "https://github.com/octocat/Hello-World.git";
    let snapshot = app.services.core.snapshot().unwrap();
    assert!(snapshot.settings.discovery_consent);
    assert!(snapshot.environment.routing_active);
    assert!(effective_url(unlisted).starts_with("http://127.0.0.1:"));
    run(Job::Discovery(false));
    assert_eq!(effective_url(unlisted), unlisted);
    run(Job::Discovery(true));
    assert!(effective_url(unlisted).starts_with("http://127.0.0.1:"));
    assert_eq!(
        effective_url(manual),
        format!("{FASTGIT_REWRITE_BASE}rust-lang/rust.git")
    );
    assert!(git::effective_trace2_target()
        .unwrap()
        .unwrap()
        .ends_with("trace2.sock"));
    run(Job::Restore);
    assert_eq!(effective_url(manual), manual);
    assert_eq!(effective_url(unlisted), unlisted);
    assert_eq!(git::effective_trace2_target().unwrap(), None);
    assert_eq!(fs::read_to_string(global).unwrap(), original);
}

#[test]
fn enabling_requires_consent_and_cancel_keeps_git_untouched() {
    let (_dir, mut app) = setup();
    let _ = app.update(Message::Run(Job::Acceleration(true)));
    assert!(matches!(app.main_dialog, Some(MainDialog::Consent)));
    assert!(app.busy.is_none());
    let _ = app.update(Message::CloseMainDialog);
    let settings = app.services.core.snapshot().unwrap().settings;
    assert!(!settings.acceleration_enabled);
    assert!(settings.consent_acknowledged_at.is_none());
}

#[test]
fn existing_consent_does_not_silently_enable_discovery() {
    let (_dir, mut app) = setup();
    let settings = &mut app.snapshot.as_mut().unwrap().settings;
    settings.consent_acknowledged_at = Some(chrono::Utc::now());
    assert!(!settings.discovery_consent);
    let _ = app.run(Job::Acceleration(true));
    assert!(matches!(app.main_dialog, Some(MainDialog::Consent)));
    let _ = app.update(Message::CloseMainDialog);
    let settings = &mut app.snapshot.as_mut().unwrap().settings;
    settings.route_scope = RouteScope::Global;
    settings.acceleration_enabled = true;
    let _ = app.run(Job::Scope(RouteScope::Allowlist));
    assert!(matches!(app.dialog, Some(Dialog::Discovery)));
    let _ = app.update(Message::Cancel);
    assert!(app.busy.is_none());
    let settings = &app.snapshot.as_ref().unwrap().settings;
    assert_eq!(settings.route_scope, RouteScope::Global);
    assert!(!settings.discovery_consent);
}

#[test]
fn worker_applies_real_core_results_and_resets_busy() {
    use iced::futures::StreamExt;
    let (dir, mut app) = setup();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for (job, expect_error) in [
            (Job::Add("rust-lang/rust".into()), false),
            (Job::Add("rust-lang/rust".into()), true),
            (Job::Diagnose(String::new()), false),
        ] {
            let task = app.update(Message::Run(job));
            let _ = app.update(Message::Run(Job::Clear));
            assert!(!matches!(app.busy, Some(Job::Clear)));
            let mut stream = iced_runtime::task::into_stream(task).unwrap();
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message) = action {
                    let _ = app.update(message);
                }
            }
            assert!(app.busy.is_none());
            assert_eq!(app.notice.as_ref().is_some_and(|n| n.1), expect_error);
            assert_eq!(app.snapshot.as_ref().unwrap().routes.len(), 1);
        }
    });
    assert!(app
        .report
        .as_ref()
        .unwrap()
        .report_text
        .contains("GitBoost"));
    drop(app);
    let core = AppCore::new(dir.path().to_owned()).unwrap();
    assert_eq!(
        core.snapshot().unwrap().routes[0].repository_url,
        "https://github.com/rust-lang/rust.git"
    );
}

#[test]
fn changing_download_resets_failed_attempts() {
    let (_dir, mut app) = setup();
    app.url = "https://github.com/iced-rs/iced".into();
    app.busy = Some(Job::Download(app.url.clone(), vec![]));
    let _ = app.update(Message::Url("https://github.com/rust-lang/rust".into()));
    assert_eq!(app.url, "https://github.com/iced-rs/iced");
    app.busy = None;
    app.attempted.push("one".into());
    let _ = app.update(Message::Url("https://github.com/rust-lang/rust".into()));
    assert!(app.attempted.is_empty());
}

#[test]
fn consent_error_refreshes_the_snapshot_and_stays_visible() {
    let (_dir, mut app) = setup();
    app.apply_snapshot(
        app.services
            .core
            .set_auto_discover_public_repos(false)
            .unwrap(),
    );
    let _ = app.run(Job::Acceleration(true));
    assert!(matches!(app.main_dialog, Some(MainDialog::Consent)));
    let _ = app.run(Job::Consent);
    assert!(app.main_dialog.is_none());
    let result = Job::Consent.execute(&app.services, |_, _| {});
    assert!(result.is_err()); // manual mode with an empty list
    let _ = app.finish(Completion {
        result,
        snapshot: Some(app.services.core.snapshot().unwrap()),
        usage: app.services.core.usage_log(),
    });
    let settings = &app.snapshot.as_ref().unwrap().settings;
    assert!(settings.consent_acknowledged_at.is_some());
    assert!(!settings.acceleration_enabled);
    let _ = app.update(Message::Expire(0));
    assert!(app.notice.is_some_and(|(_, error)| error));
}

#[test]
fn render_settings_and_switch_from_sidebar() {
    let (_dir, mut app) = setup();
    app.services.system_git = true;
    let mut renderer = Renderer::new(FONT, Pixels(16.));
    let export = std::env::var_os("GITBOOST_SCREENSHOTS").map(std::path::PathBuf::from);
    for (width, height) in [(960, 660), (820, 580)] {
        app.snapshot
            .as_mut()
            .unwrap()
            .nodes
            .retain(|n| n.node.built_in);
        let text = "https://example.org\nhttp://invalid.example";
        let import = Dialog::Import {
            editor: text_editor::Content::with_text(text),
            feedback: Some(app.services.core.import_nodes(text).unwrap()),
        };
        for (page, dialog) in [
            (Page::Nodes, None),
            (Page::Routes, None),
            (Page::Usage, None),
            (Page::Diagnostics, None),
            (Page::Settings, None),
            (Page::Nodes, Some(import)),
            (Page::Routes, Some(Dialog::Discovery)),
            (Page::Settings, Some(Dialog::Notices)),
        ] {
            // The renderer has no executor for the log reload scheduled by Go.
            app.page = page;
            app.dialog = dialog;
            if page == Page::Nodes && app.dialog.is_none() {
                let mut entry = app.snapshot.as_ref().unwrap().nodes[0].clone();
                entry.node.id = "trial".into();
                entry.node.name = "Trial".into();
                entry.node.built_in = false;
                entry.node.enabled = false;
                entry.node.rewrite_base = "https://example.org/https://github.com/".into();
                app.snapshot.as_mut().unwrap().nodes.push(entry);
            }
            let mut ui = UserInterface::build(
                app.content(true),
                Size::new(width as f32, height as f32),
                Default::default(),
                &mut renderer,
            );
            let mut messages = vec![];
            let redraw = Event::Window(window::Event::RedrawRequested(iced::time::Instant::now()));
            let _ = ui.update(
                &[redraw],
                mouse::Cursor::Unavailable,
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            ui.draw(
                &mut renderer,
                &Theme::Light,
                &Default::default(),
                mouse::Cursor::Unavailable,
            );
            let pixels = renderer.screenshot(Size::new(width, height), 1., Color::WHITE);
            // The notices overlay has only secondary buttons and dims the sidebar.
            let expected = if matches!(app.dialog, Some(Dialog::Notices)) {
                [0xb9, 0xd2, 0xe4]
            } else {
                [0x13, 0x77, 0xcc]
            };
            assert!(pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|c| c[..3] == expected));
            if let Some(dir) = &export {
                std::fs::create_dir_all(dir).unwrap();
                let name = match &app.dialog {
                    Some(Dialog::Import { .. }) => "Import".into(),
                    Some(Dialog::Discovery) => "Discovery".into(),
                    Some(Dialog::Notices) => "Notices".into(),
                    _ => format!("{page:?}"),
                };
                image::save_buffer(
                    dir.join(format!("{name}-{width}.png")),
                    &pixels,
                    width,
                    height,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            let y = if cfg!(windows) { 105. } else { 134. };
            let click = mouse::Button::Left;
            let _ = ui.update(
                &[
                    Event::Mouse(mouse::Event::ButtonPressed(click)),
                    Event::Mouse(mouse::Event::ButtonReleased(click)),
                ],
                mouse::Cursor::Available(Point::new(60., y)),
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            assert_eq!(
                messages
                    .iter()
                    .any(|msg| matches!(msg, Message::Go(Page::Routes))),
                app.dialog.is_none()
            );
        }
    }
}

#[test]
fn node_editor_commits_chinese_once_and_does_not_save_preedit() {
    use iced_runtime::core::{input_method::Event as Ime, widget::operation::focusable};
    let (_dir, mut app) = setup();
    app.page = Page::Nodes;
    app.dialog = Some(Dialog::Edit("trial".into()));
    let mut renderer = Renderer::new(FONT, Pixels(16.));
    let mut ui = UserInterface::build(
        app.content(true),
        DEFAULT_SIZE,
        Default::default(),
        &mut renderer,
    );
    ui.operate(&renderer, &mut focusable::focus("node-name".into()));
    let mut messages = vec![];
    let events = [
        Ime::Opened,
        Ime::Preedit("zhongwen".into(), Some(8..8)),
        Ime::Preedit(String::new(), None),
        Ime::Commit("中文".into()),
    ]
    .map(Event::InputMethod);
    let _ = ui.update(
        &events,
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut clipboard::Null,
        &mut messages,
    );
    assert!(matches!(messages.as_slice(), [Message::Input(value)] if value == "中文"));
}

#[test]
fn independent_windows_scope_focus_escape_picker_and_paste() {
    let (_dir, mut app) = setup();
    let _ = app.show();
    let main = app.window.unwrap();
    let _ = app.update(Message::Go(Page::Routes));
    let settings = app.settings_window.unwrap();
    assert_ne!(main, settings);
    let _ = app.update(Message::Go(Page::Nodes));
    assert_eq!(app.settings_window, Some(settings));
    let url = "https://github.com/u/r/releases/latest/download/bin.zip";
    let paste = || Message::Pasted(main, Some(url.into()));
    let _ = app.update(Message::Focus(settings, true));
    let _ = app.update(paste());
    assert!(app.main_dialog.is_none());
    let _ = app.update(Message::Notices);
    let _ = app.update(Message::Focus(main, true));
    let _ = app.update(Message::Pasted(main, Some("https://github.com/u/r".into())));
    assert!(app.main_dialog.is_none());
    let _ = app.update(paste());
    assert_eq!(app.main_dialog, Some(MainDialog::Download));
    assert_eq!(app.url, url);
    assert!(app.busy.is_none());
    let _ = app.update(Message::Url("editing".into()));
    let _ = app.update(paste());
    assert_eq!(app.url, "editing");
    let _ = app.update(Message::Escape(settings));
    assert!(app.dialog.is_some());
    let _ = app.update(Message::Escape(main));
    assert!(app.dialog.is_some() && app.main_dialog.is_none());
    let _ = app.update(Message::Closed(main));
    assert!(app.window.is_none() && app.settings_window == Some(settings));
    let _ = app.update(Message::Closed(settings));
    assert!(app.dialog.is_none() && app.settings_window.is_none());
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = app.update(Message::Tray(tray::Event::Download));
        let main = app.window.unwrap();
        assert_eq!(app.main_dialog, Some(MainDialog::Download));
        let _ = app.update(Message::Tray(tray::Event::Settings));
        assert!(app.settings_window.is_some());
        let _ = app.update(Message::Closed(app.settings_window.unwrap()));
        assert_eq!(app.window, Some(main));
        assert_eq!(app.main_dialog, Some(MainDialog::Download));
    }
}

#[test]
fn main_window_states_and_clicks() {
    let (_dir, mut app) = setup();
    app.services.system_git = true;
    let mut renderer = Renderer::new(FONT, Pixels(16.));
    let export = std::env::var_os("GITBOOST_SCREENSHOTS").map(PathBuf::from);
    let original = app.snapshot.clone().unwrap();
    for name in [
        "Direct",
        "Consent",
        "Conflict",
        "DownloadEmpty",
        "Testing",
        "Download",
        "Probing",
        "Success",
        "Failure",
        "Active",
        "Broken",
        "CoreError",
        "Isolated",
    ] {
        let mut s = original.clone();
        s.environment.git_available = true;
        s.environment.trace2_target_overridden = false;
        s.environment.conflicts = 0;
        s.environment.conflict_scan_error = None;
        s.environment.discovery_warning = None;
        app.services.system_git = name != "Isolated";
        app.core_error = (name == "CoreError").then(|| "核心库故障".into());
        app.main_dialog = match name {
            "Consent" => Some(MainDialog::Consent),
            "Conflict" => Some(MainDialog::Conflict("existing".into())),
            "DownloadEmpty" | "Download" | "Probing" | "Success" | "Failure" => {
                Some(MainDialog::Download)
            }
            _ => None,
        };
        if !matches!(
            name,
            "Direct" | "DownloadEmpty" | "Testing" | "Isolated" | "CoreError"
        ) {
            let node = &mut s.nodes[0];
            node.health = available_health();
            node.health.median_latency_ms = Some(86);
            if matches!(name, "Active" | "Broken") {
                s.settings.current_node_id = Some(node.node.id.clone());
                s.settings.acceleration_enabled = true;
                s.environment.routing_active = name == "Active";
            }
        }
        app.progress = (name == "Testing").then_some((3, 10));
        app.url = "https://github.com/user/project/archive/main.zip".into();
        app.busy = (name == "Probing").then(|| Job::Download(app.url.clone(), vec![]));
        app.download = matches!(name, "Success" | "Failure").then(|| DownloadAttempt {
            target: downloads::prepare_target(&app.url, &s.nodes[0].node).unwrap(),
            attempted_node_ids: vec![s.nodes[0].node.id.clone()],
            has_remaining: true,
            failure: (name == "Failure").then(|| DownloadFailure {
                message: "无法通过该节点获取此文件".into(),
                detail: "连接超时".into(),
            }),
        });
        app.snapshot = Some(s);
        let mut ui = UserInterface::build(
            app.content(false),
            MAIN_SIZE,
            Default::default(),
            &mut renderer,
        );
        let mut messages = vec![];
        let _ = ui.update(
            &[Event::Window(window::Event::RedrawRequested(
                iced::time::Instant::now(),
            ))],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        ui.draw(
            &mut renderer,
            &Theme::Light,
            &Default::default(),
            mouse::Cursor::Unavailable,
        );
        if let Some(dir) = &export {
            std::fs::create_dir_all(dir).unwrap();
            let pixels = renderer.screenshot(Size::new(380, 520), 1., Color::WHITE);
            image::save_buffer(
                dir.join(format!("{name}-380.png")),
                &pixels,
                380,
                520,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
        let mut click = |x, y| {
            messages.clear();
            let _ = ui.update(
                &[
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                ],
                mouse::Cursor::Available(Point::new(x, y)),
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            messages.pop()
        };
        if matches!(name, "Direct" | "Active" | "Broken") {
            let Some(Message::Run(Job::Acceleration(enable))) = click(190., 200.) else {
                panic!("{name}")
            };
            assert_eq!(enable, name == "Direct");
            assert!(matches!(
                click(340., if cfg!(windows) { 30. } else { 52. }),
                Some(Message::Go(Page::Settings))
            ));
            assert!(matches!(click(190., 490.), Some(Message::Download)));
        } else if name == "CoreError" {
            assert!(click(190., 200.).is_none());
        }
    }
}

#[test]
fn download_result_keeps_only_attempted_nodes_and_notices_stay_with_origin() {
    let (_dir, mut app) = setup();
    let main = window::Id::unique();
    let settings = window::Id::unique();
    app.window = Some(main);
    app.settings_window = Some(settings);
    app.focused_window = Some(main);
    let _ = app.update(Message::Download);
    let url = "https://github.com/u/r/archive/main.zip";
    app.url = url.into();
    for id in ["first", "second"] {
        let _ = app.run(Job::Download(url.into(), app.attempted.clone()));
        let attempt = DownloadAttempt {
            target: downloads::prepare_target(url, &app.snapshot.as_ref().unwrap().nodes[0].node)
                .unwrap(),
            attempted_node_ids: vec![id.into()],
            has_remaining: true,
            failure: None,
        };
        let _ = app.update(Message::Finished(Box::new(Completion {
            result: Ok(ResultData::Download(attempt)),
            snapshot: None,
            usage: app.services.core.usage_log(),
        })));
        assert_eq!(app.main_dialog, Some(MainDialog::Download));
    }
    assert_eq!(app.attempted, ["first", "second"]);
    let _ = app.update(Message::CloseMainDialog);
    assert!(app.url.is_empty() && app.download.is_none() && app.attempted.is_empty());
    let _ = app.run(Job::TestAll);
    app.focused_window = Some(settings);
    let _ = app.update(Message::Finished(Box::new(Completion {
        result: Err("线路 核心库 检测失败，已切换到 FastGit。".into()),
        snapshot: None,
        usage: app.services.core.usage_log(),
    })));
    assert!(app.core_error.is_none());
    assert_eq!(app.notice_window, Some(main));
}

#[test]
fn background_errors_attach_to_next_opened_window_and_compact_height_renders() {
    let (_dir, mut app) = setup();
    let _ = app.update(Message::Error("线路 核心库 检测失败，已恢复直连。".into()));
    assert!(app.core_error.is_none());
    assert!(app.notice.is_some());
    assert!(app.notice_window.is_none());

    // Closing dialogs while no window is open must not wipe pending background errors.
    let _ = app.update(Message::Cancel);
    let _ = app.update(Message::CloseMainDialog);
    assert!(app.notice.is_some());
    assert!(app.notice_window.is_none());

    // Opening a window via show() binds the pending background error to it.
    let _ = app.show();
    assert!(app.window.is_some());
    assert_eq!(app.notice_window, app.window);

    // Compact height (Windows 1366x768 @ 150% -> 380x408) renders overview & modals cleanly.
    let mut renderer = Renderer::new(FONT, Pixels(16.));
    for dialog in [None, Some(MainDialog::Consent), Some(MainDialog::Download)] {
        app.main_dialog = dialog;
        let mut ui = UserInterface::build(
            app.content(false),
            Size::new(380., 408.),
            Default::default(),
            &mut renderer,
        );
        let mut messages = vec![];
        let _ = ui.update(
            &[Event::Window(window::Event::RedrawRequested(
                iced::time::Instant::now(),
            ))],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        ui.draw(
            &mut renderer,
            &Theme::Light,
            &Default::default(),
            mouse::Cursor::Unavailable,
        );
        let pixels = renderer.screenshot(Size::new(380, 408), 1., Color::WHITE);
        assert!(pixels.as_chunks::<4>().0.iter().any(|c| c[..3] != [255, 255, 255]));
    }
}
