//! Seed a disposable desktop trial with production catalog, health and Git rules.
use gitboost::core::AppCore;
use std::{env, fs, path::PathBuf};

#[test]
#[ignore = "requires an empty test profile and live public Git access"]
fn prepare_public_profile() {
    let root = PathBuf::from(env::var_os("GITBOOST_TRIAL_PROFILE").expect("run via trial.py"));
    assert!(root.is_absolute());
    assert_eq!(
        env::var_os("GIT_CONFIG_GLOBAL").unwrap(),
        root.join("global.gitconfig")
    );
    assert_eq!(env::var("GIT_CONFIG_NOSYSTEM").unwrap(), "1");
    fs::create_dir(&root).expect("refusing to reuse any existing profile");
    env::set_current_dir(&root).unwrap();
    let core = AppCore::new(root).unwrap();
    core.update_settings(0, "info").unwrap();
    // The live benchmark compares manual routes with a direct, unlisted control.
    core.set_auto_discover_public_repos(false).unwrap();
    for repo in [
        "octocat/Hello-World",
        "rust-lang/regex",
        "DiscoverBox/gitboost",
        "git/git",
    ] {
        core.add_route(repo).unwrap();
    }
    core.acknowledge_consent().unwrap();
    // A CDN outage still leaves the built-in route available for a live probe.
    if core.refresh_system_nodes().is_err() {
        eprintln!("catalog refresh unavailable, trying built-in route");
    }
    core.test_all_nodes_or_join_with_progress(|_, _| {})
        .unwrap();
    let state = core.set_acceleration(true, false).unwrap();
    assert!(state.settings.acceleration_enabled && state.environment.include_registered);
}
