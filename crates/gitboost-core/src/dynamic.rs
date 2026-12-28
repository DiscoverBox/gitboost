//! Load once, from the installation containing this executable. Never search
//! PATH, the invoking repository, or the directory of a shell symlink.
use libloading::Library;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

type Normalize = unsafe extern "C" fn(*const u8, usize, *mut u8, usize, *mut usize) -> i32;
type Score = unsafe extern "C" fn(u32, u32, u32, u32, u64) -> u64;
struct Core {
    repository: Normalize,
    proxy: Normalize,
    score: Score,
    _library: Library,
}
static CORE: OnceLock<Result<Core, String>> = OnceLock::new();

fn library_path(exe: &Path) -> PathBuf {
    let dir = exe.parent().expect("absolute executable path");
    let filename = libloading::library_filename("gitboost_core");
    // Cargo 1.101 runs each test from build/gitboost/<hash>/out/<name>-<hash>.
    // Only that exact layout shares the library staged beside the application.
    if dir.ends_with("out")
        && let Some(unit) = dir.parent()
        && let Some(package) = unit.parent()
        && package.ends_with("build/gitboost")
        && let Some(hash) = unit.file_name().and_then(|s| s.to_str())
        && hash.len() == 16
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && exe
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.rsplit_once('-'))
            .is_some_and(|(_, suffix)| suffix == hash)
        && let Some(profile) = package.ancestors().nth(2)
    {
        return profile.join(filename);
    }
    #[cfg(target_os = "macos")]
    if dir.ends_with("Contents/MacOS") || dir.ends_with("Contents/Helpers") {
        return dir.parent().unwrap().join("Frameworks").join(filename);
    }
    #[cfg(windows)]
    if dir.ends_with("bin") || dir.ends_with("wrapper") {
        return dir.parent().unwrap().join(filename);
    }
    dir.join(filename)
}

fn load(path: &Path) -> Result<Core, String> {
    // SAFETY: the release pipeline verifies the pinned library and its exports.
    // Only use the v1 function signatures after checking the ABI. Core keeps
    // the handle alive for every call, including concurrent worker threads.
    unsafe {
        #[cfg(windows)]
        let library = {
            use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WinLibrary};
            WinLibrary::load_with_flags(path, LOAD_LIBRARY_SEARCH_SYSTEM32).map(Library::from)
        };
        #[cfg(not(windows))]
        let library = Library::new(path);
        let library =
            library.map_err(|e| format!("无法加载 GitBoost 核心库 {}：{e}", path.display()))?;
        let missing = |e| format!("GitBoost 核心库接口不完整：{e}");
        let version = library
            .get::<unsafe extern "C" fn() -> u32>(b"gb_abi_version\0")
            .map_err(missing)?();
        if version != super::ABI {
            return Err(format!(
                "GitBoost 核心库版本不兼容（ABI {version}），请重新安装。"
            ));
        }
        Ok(Core {
            repository: *library.get(b"gb_normalize_repository\0").map_err(missing)?,
            proxy: *library.get(b"gb_normalize_proxy\0").map_err(missing)?,
            score: *library.get(b"gb_health_score\0").map_err(missing)?,
            _library: library,
        })
    }
}

fn core() -> Result<&'static Core, String> {
    CORE.get_or_init(|| {
        let exe = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(|e| e.to_string())?;
        load(&library_path(&exe))
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub fn ensure_loaded() -> Result<(), String> {
    core().map(|_| ())
}

/// Query a prior failure without loading the library on Git passthrough.
pub fn load_error() -> Option<String> {
    CORE.get()?.as_ref().err().cloned()
}

fn normalize(input: &str, convert: Normalize) -> Result<String, String> {
    let mut buffer = vec![0; input.len().saturating_add(128)];
    for attempt in 0..2 {
        let mut len = 0;
        // SAFETY: the input and output are disjoint and alive for the call.
        let status = unsafe {
            convert(
                input.as_ptr(),
                input.len(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut len,
            )
        };
        if status == 2 && attempt == 0 && len > buffer.len() {
            buffer
                .try_reserve_exact(len - buffer.len())
                .map_err(|_| "核心库输出过长")?;
            buffer.resize(len, 0);
            continue;
        }
        if !matches!(status, 0 | 1) || len > buffer.len() {
            break;
        }
        buffer.truncate(len);
        let value = String::from_utf8(buffer).map_err(|_| "核心库返回无效 UTF-8")?;
        return if status == 0 { Ok(value) } else { Err(value) };
    }
    Err("GitBoost 核心库返回异常".into())
}

pub fn normalize_repository_url(input: &str) -> Result<String, String> {
    normalize(input, core()?.repository)
}
pub fn normalize_rewrite_base(input: &str) -> Result<String, String> {
    normalize(input, core()?.proxy)
}
pub fn health_score(failures: u32, attempts: u32, successes: u32, median: Option<u64>) -> u64 {
    // AppCore checks the library before it can read or rank any nodes.
    let api = core().expect("GitBoost core must be ready before scoring");
    unsafe {
        (api.score)(
            failures,
            attempts,
            successes,
            median.is_some().into(),
            median.unwrap_or(0),
        )
    }
}

#[test]
fn cargo_tests_use_the_profile_library_only_for_matching_unit_paths() {
    let name = libloading::library_filename("gitboost_core");
    let profile = Path::new("target/custom/debug");
    let out = profile.join("build/gitboost/cb5a5998b1ca2e78/out");
    for stem in ["gitboost", "GitBoost", "gitboost_cli", "live_profile"] {
        let exe = out.join(format!(
            "{stem}-cb5a5998b1ca2e78{}",
            std::env::consts::EXE_SUFFIX
        ));
        assert_eq!(library_path(&exe), profile.join(&name));
    }
    for other in ["GitBoost", "gitboost-0123456789abcdef", "gitboost-cli"] {
        assert_eq!(library_path(&out.join(other)), out.join(&name));
    }
}
