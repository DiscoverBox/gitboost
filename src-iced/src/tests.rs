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
fn login_items_preserve_the_selected_profile_and_use_separate_mcp_ports() {
    let (_dir, app) = setup();
    let isolated = &app.services;
    let mut system = isolated.clone();
    system.system_git = true;
    assert_ne!(isolated.login_item().0, system.login_item().0);
    assert_eq!(isolated.login_item().1, ["--background"]);
    assert_eq!(system.login_item().1, ["--background", "--system-git"]);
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
    app.window = Some(window::Id::unique());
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

#[test]
fn system_git_enable_and_restore_preserve_existing_config() {
    use gitboost_iced::git;
    use std::{fs, process::Command};

    // Run in a child so other tests and the developer's actual Git profile are unaffected.
    const MARKER: &str = "GITBOOST_ICED_TEST_HOME";
    let Some(home) = std::env::var_os(MARKER) else {
        let dir = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::system_git_enable_and_restore_preserve_existing_config",
            ])
            .current_dir(dir.path())
            .env(MARKER, dir.path())
            .env("HOME", dir.path())
            .env("GIT_CONFIG_GLOBAL", dir.path().join("test.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", dir.path().join("system.gitconfig"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    let global = Path::new(&home).join("test.gitconfig");
    assert_eq!(
        std::env::var_os("GIT_CONFIG_GLOBAL").as_deref(),
        Some(global.as_os_str())
    );
    let original = "[test]\n\tkeep = true\n";
    fs::write(&global, original).unwrap();
    let (dir, mut app) = setup();
    app.services.system_git = true;
    let health = HealthSummary {
        status: NodeStatus::Available,
        in_auto_pool: true,
        attempt_count: 1,
        success_count: 1,
        ..Default::default()
    };
    fs::write(
        dir.path().join("health.json"),
        serde_json::to_vec(&std::collections::HashMap::from([(
            FASTGIT_REWRITE_BASE,
            health,
        )]))
        .unwrap(),
    )
    .unwrap();
    let effective_url = || {
        let output = Command::new("git")
            .args([
                "ls-remote",
                "--get-url",
                "https://github.com/rust-lang/rust.git",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let run = |job: Job| job.execute(&app.services, |_, _| {}).unwrap();
    run(Job::Add("rust-lang/rust".into()));
    run(Job::Consent);
    assert_eq!(
        effective_url(),
        format!("{FASTGIT_REWRITE_BASE}rust-lang/rust.git")
    );
    assert!(git::effective_trace2_target()
        .unwrap()
        .unwrap()
        .ends_with("trace2.sock"));
    run(Job::Restore);
    assert_eq!(effective_url(), "https://github.com/rust-lang/rust.git");
    assert_eq!(git::effective_trace2_target().unwrap(), None);
    assert_eq!(fs::read_to_string(global).unwrap(), original);
}

#[test]
fn enabling_requires_consent_and_cancel_keeps_git_untouched() {
    let (_dir, mut app) = setup();
    let _ = app.update(Message::Run(Job::Acceleration(true)));
    assert!(matches!(app.dialog, Some(Dialog::Consent)));
    assert!(app.busy.is_none());
    let _ = app.update(Message::Cancel);
    let settings = app.services.core.snapshot().unwrap().settings;
    assert!(!settings.acceleration_enabled);
    assert!(settings.consent_acknowledged_at.is_none());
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
    let _ = app.run(Job::Acceleration(true));
    assert!(matches!(app.dialog, Some(Dialog::Consent)));
    let _ = app.run(Job::Consent);
    assert!(app.dialog.is_none());
    let result = Job::Consent.execute(&app.services, |_, _| {});
    assert!(result.is_err()); // no repositories yet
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
fn render_pages_and_switch_from_sidebar() {
    let (_dir, mut app) = setup();
    let mut renderer = Renderer::new(FONT, Pixels(16.));
    let export = std::env::var_os("GITBOOST_SCREENSHOTS").map(std::path::PathBuf::from);
    for (width, height) in [(1100, 760), (920, 640)] {
        for page in [
            Page::Overview,
            Page::Routes,
            Page::Download,
            Page::Usage,
            Page::Diagnostics,
            Page::Settings,
        ] {
            let _ = app.update(Message::Go(page));
            let mut ui = UserInterface::build(
                app.content(),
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
            assert!(pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|c| c[..3] == [0x13, 0x77, 0xcc]));
            if let Some(dir) = &export {
                std::fs::create_dir_all(dir).unwrap();
                image::save_buffer(
                    dir.join(format!("{page:?}-{width}.png")),
                    &pixels,
                    width,
                    height,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            let y = if cfg!(windows) { 141. } else { 170. };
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
            assert!(matches!(messages.last(), Some(Message::Go(Page::Routes))));
        }
    }
}
