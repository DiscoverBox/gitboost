fn main() {
    #[cfg(feature = "protected-core")]
    {
        use std::{env, process::Command};

        let target = env::var("TARGET").unwrap();
        let python = if cfg!(windows) { "python" } else { "python3" };
        let status = Command::new(python)
            .args(["scripts/desktop/protected_core.py", "stage", &target])
            .status()
            .expect("VMProtect builds require Python 3.11+");
        assert!(
            status.success(),
            "Cannot stage the pinned GitBoost core for {target}. Use --no-default-features for a source build."
        );
    }

    // rustc's MSVC linker currently ignores `strip` and still requests a PDB.
    if std::env::var("PROFILE").as_deref() == Ok("release")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=GitBoost=/DEBUG:NONE");
        println!("cargo:rustc-link-arg-bin=gitboost-cli=/DEBUG:NONE");
    }
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=icons/icon.ico");
        println!("cargo:rerun-if-changed=icons/app.rc");
        embed_resource::compile_for("icons/app.rc", ["GitBoost"], embed_resource::NONE)
            .manifest_required()
            .expect("cannot embed the GitBoost Windows icon");
    }
}
