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
    update_health:
        unsafe extern "C" fn(Counts, *const u64, u64, *const RawSample, *mut RawHealth) -> i32,
    plan_probes: unsafe extern "C" fn(*const RawNode, u64, *mut u64, u64, *mut RawPlan) -> i32,
    rank_nodes: unsafe extern "C" fn(
        u32,
        *const RawNode,
        u64,
        *mut Row,
        u64,
        *mut Output,
        *mut RawRanking,
    ) -> i32,
    next_attempt: unsafe extern "C" fn(u32, u32, u32, u32, u32, *mut RawAttempt) -> i32,
    recheck_action: unsafe extern "C" fn(u32, u32, u32, *mut u32) -> i32,
    download_target: unsafe extern "C" fn(Bytes, Bytes, *mut Output, *mut Span) -> i32,
    route_request: unsafe extern "C" fn(u32, Bytes, u32, Bytes, *mut Output, *mut u32) -> i32,
    match_rewrite: unsafe extern "C" fn(Bytes, *const Bytes, u64, *mut u64) -> i32,
    classify_probe: unsafe extern "C" fn(Bytes, *mut RawProbe) -> i32,
    classify_clone: unsafe extern "C" fn(Bytes, *mut u32) -> i32,
    _library: Library,
}
static CORE_FAILURE: OnceLock<String> = OnceLock::new();
static CORE: OnceLock<Result<Core, String>> = OnceLock::new();

fn protocol() -> String {
    CORE_FAILURE.get_or_init(|| PROTOCOL.into()).clone()
}

fn library_path(exe: &Path) -> PathBuf {
    let dir = exe.parent().expect("absolute executable path");
    let filename = libloading::library_filename("gitboost_core");
    // Cargo 1.101 runs each test from build/gitboost/<hash>/out/<name>-<hash>.
    // Only that exact layout shares the library staged beside the application.
    if dir.ends_with("out")
        && let Some(unit) = dir.parent()
        && let Some(package) = unit.parent()
        && (package.ends_with("build/gitboost")
            || (cfg!(test) && package.ends_with("build/gitboost-core")))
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
    // Only use the v2 function signatures after checking the ABI. Core keeps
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
            update_health: *library.get(b"gb_update_health\0").map_err(missing)?,
            plan_probes: *library.get(b"gb_plan_probes\0").map_err(missing)?,
            rank_nodes: *library.get(b"gb_rank_nodes\0").map_err(missing)?,
            next_attempt: *library.get(b"gb_next_attempt\0").map_err(missing)?,
            recheck_action: *library.get(b"gb_recheck_action\0").map_err(missing)?,
            download_target: *library.get(b"gb_download_target\0").map_err(missing)?,
            route_request: *library.get(b"gb_route_request\0").map_err(missing)?,
            match_rewrite: *library.get(b"gb_match_rewrite\0").map_err(missing)?,
            classify_probe: *library.get(b"gb_classify_probe\0").map_err(missing)?,
            classify_clone: *library.get(b"gb_classify_clone\0").map_err(missing)?,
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
    CORE.get()?
        .as_ref()
        .err()
        .or_else(|| CORE_FAILURE.get())
        .cloned()
}

fn normalize(input: &str, convert: Normalize) -> Result<String, String> {
    // Parsing Git commands and checking saved catalogs distinguish a normal
    // rejection from an unusable library before taking any fallback action.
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
                .map_err(|_| protocol())?;
            buffer.resize(len, 0);
            continue;
        }
        if !matches!(status, 0 | 1) || len == 0 || len > buffer.len() {
            break;
        }
        buffer.truncate(len);
        let value = String::from_utf8(buffer).map_err(|_| protocol())?;
        return if status == 0 { Ok(value) } else { Err(value) };
    }
    Err(protocol())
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

use super::{Counts, Health, Node, PROTOCOL, Probes, Purpose, Ranking, Sample, wire::*};

fn check(status: i32) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(protocol())
    }
}
fn flag(v: u32) -> Result<bool, String> {
    match v {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(protocol()),
    }
}
fn decode<T: TryFrom<u32, Error = &'static str>>(v: u32) -> Result<T, String> {
    v.try_into().map_err(|_| protocol())
}
fn bytes(b: &[u8]) -> Bytes {
    Bytes {
        ptr: b.as_ptr(),
        len: b.len() as u64,
    }
}
fn text(s: &str) -> Bytes {
    bytes(s.as_bytes())
}
fn raw_nodes(nodes: &[Node<'_>]) -> Vec<RawNode> {
    nodes
        .iter()
        .map(|v| RawNode {
            id: text(v.id),
            base: text(v.base),
            counts: v.counts,
            status: v.status as u32,
            median: v.median.unwrap_or(0),
            has_median: v.median.is_some().into(),
            enabled: v.enabled.into(),
            pooled: v.pooled.into(),
            candidate: v.candidate.into(),
            required: v.required.into(),
            current: v.current.into(),
            cooling: v.cooling.into(),
            excluded: v.excluded.into(),
        })
        .collect()
}

enum BufferError {
    Rejected(String),
    Protocol,
}

fn buffer(cap: usize, mut call: impl FnMut(&mut Output) -> i32) -> Result<Vec<u8>, BufferError> {
    let mut data = Vec::new();
    let mut size = cap;
    for attempt in 0..2 {
        data.try_reserve_exact(size - data.len())
            .map_err(|_| BufferError::Protocol)?;
        data.resize(size, 0u8);
        let mut out = Output {
            ptr: data.as_mut_ptr(),
            cap: size as u64,
            len: 0,
        };
        let status = call(&mut out);
        if status == 2 && attempt == 0 && out.len > out.cap {
            size = out.len as usize;
            continue;
        }
        if out.len > size as u64 {
            return Err(BufferError::Protocol);
        }
        data.truncate(out.len as usize);
        return match status {
            0 => Ok(data),
            1 if !data.is_empty() => Err(BufferError::Rejected(
                String::from_utf8(data).map_err(|_| BufferError::Protocol)?,
            )),
            _ => Err(BufferError::Protocol),
        };
    }
    Err(BufferError::Protocol)
}
fn part(data: &[u8], s: Span) -> Result<String, String> {
    let end = s.offset.checked_add(s.len).ok_or(PROTOCOL)?;
    let b = data.get(s.offset as usize..end as usize).ok_or(PROTOCOL)?;
    Ok(std::str::from_utf8(b).map_err(|_| PROTOCOL)?.to_owned())
}
fn indices(n: usize, rows: impl Iterator<Item = u64>) -> Result<Vec<usize>, String> {
    let mut seen = vec![false; n];
    rows.map(|v| {
        let i = v as usize;
        if i >= n || std::mem::replace(&mut seen[i], true) {
            Err(PROTOCOL.into())
        } else {
            Ok(i)
        }
    })
    .collect()
}
pub fn update_health(
    counts: Counts,
    window: &[u64],
    samples: [Sample<'_>; 2],
) -> Result<Health, String> {
    let s = samples.map(|sample| RawSample {
        ms: sample.unwrap_or(0),
        failed: sample.is_err().into(),
        reason: text(sample.err().unwrap_or("")),
    });
    let mut h = RawHealth::default();
    check(unsafe {
        (core()?.update_health)(
            counts,
            window.as_ptr(),
            window.len() as u64,
            s.as_ptr(),
            &mut h,
        )
    })?;
    if h.failed != if samples[1].is_err() { 2 } else { 0 }
        || flag(h.has_median)? != (h.len != 0)
        || h.counts.successes > h.counts.attempts
    {
        return Err(protocol());
    }
    Ok(Health {
        counts: h.counts,
        status: decode(h.status)?,
        latencies: h.window.get(..h.len as usize).ok_or_else(protocol)?.to_vec(),
        median: (h.has_median == 1).then_some(h.median),
        failed: h.failed.checked_sub(1).map(|i| i as usize),
    })
}
pub fn plan_probes(nodes: &[Node<'_>]) -> Result<Probes, String> {
    let v = raw_nodes(nodes);
    let mut plan = RawPlan::default();
    let mut order = vec![0; v.len()];
    let n = v.len() as u64;
    check(unsafe { (core()?.plan_probes)(v.as_ptr(), n, order.as_mut_ptr(), n, &mut plan) })?;
    if plan.len > n
        || plan.maintained > plan.len
        || plan.maintained > plan.target
        || plan.usable > n
        || plan.target != super::POOL_SIZE as u64
        || plan.batch != super::BATCH as u64
    {
        return Err(protocol());
    }
    Ok(Probes {
        order: indices(v.len(), order.into_iter().take(plan.len as usize))
            .map_err(|_| protocol())?,
        maintained: plan.maintained as usize,
        usable: plan.usable as usize,
        target: plan.target as usize,
        batch: plan.batch as usize,
    })
}
pub fn rank_nodes(purpose: Purpose, nodes: &[Node<'_>]) -> Result<Ranking, String> {
    let v = raw_nodes(nodes);
    let n = v.len() as u64;
    let mut rows = vec![Row::default(); v.len()];
    let mut out = RawRanking::default();
    let rank = core()?.rank_nodes;
    let data = buffer(
        if purpose == Purpose::Clone { 512 } else { 0 },
        |buf| unsafe {
            rank(
                purpose as u32,
                v.as_ptr(),
                n,
                rows.as_mut_ptr(),
                n,
                buf,
                &mut out,
            )
        },
    )
    .map_err(|_| protocol())?;
    let limit = match purpose {
        Purpose::Pool => super::POOL_SIZE,
        Purpose::Clone => super::MAX_MIRRORS,
        Purpose::Download => super::BATCH,
        Purpose::Default => v.len(),
    };
    if out.len > n || out.len as usize > limit {
        return Err(protocol());
    }
    rows.truncate(out.len as usize);
    let indices = indices(v.len(), rows.iter().map(|r| r.index)).map_err(|_| protocol())?;
    let mut bases = vec![];
    if purpose == Purpose::Clone {
        for r in rows {
            let base = part(&data, r.base).map_err(|_| protocol())?;
            if !base.starts_with("https://") || !base.ends_with("/https://github.com/") {
                return Err(protocol());
            }
            bases.push(base);
        }
    }
    Ok(Ranking {
        indices,
        bases,
        more: flag(out.more)?,
    })
}

#[test]
fn rejects_out_of_range_or_duplicate_indices_and_invalid_spans() {
    assert!(indices(2, [0, 0].into_iter()).is_err());
    assert!(indices(2, [2].into_iter()).is_err());
    assert!(
        part(
            &[],
            Span {
                offset: u64::MAX,
                len: 1
            }
        )
        .is_err()
    );
}

#[test]
#[ignore = "requires a matching local cdylib"]
fn staged_decisions() {
    ensure_loaded().unwrap();
    assert_eq!(plan_probes(&[]).unwrap().target, 10);
    assert!(
        rank_nodes(Purpose::Default, &[])
            .unwrap()
            .indices
            .is_empty()
    );
    assert_eq!(
        update_health(Counts::default(), &[], [Ok(30), Ok(10)])
            .unwrap()
            .median,
        Some(20)
    );
}

use super::{AttemptDecision, Outcome, Recheck};
pub fn next_attempt(
    outcome: Outcome,
    index: usize,
    count: usize,
    discovered: bool,
    direct: bool,
) -> Result<AttemptDecision, String> {
    if count > super::MAX_MIRRORS || index > count {
        return Err(protocol());
    }
    let mut d = RawAttempt::default();
    check(unsafe {
        (core()?.next_attempt)(
            outcome as u32,
            index as u32,
            count as u32,
            discovered.into(),
            direct.into(),
            &mut d,
        )
    })?;
    let next = (d.next != u32::MAX).then_some(d.next as usize);
    if next.is_some_and(|n| {
        n <= index || n > count || (n == count && !direct) || (n < count && n != index + 1)
    }) {
        return Err(protocol());
    }
    Ok(AttemptDecision {
        next,
        recheck: flag(d.recheck)?,
        cooldown: flag(d.cooldown)?,
        invalidate: flag(d.invalidate)?,
    })
}
pub fn recheck_action(smart: bool, current: bool, usable: bool) -> Result<Recheck, String> {
    let mut out = u32::MAX;
    check(unsafe {
        (core()?.recheck_action)(smart.into(), current.into(), usable.into(), &mut out)
    })?;
    decode(out)
}

use super::{ProbeReason, Route};
pub fn download_target(url: &str, base: &str) -> Result<[String; 3], String> {
    let mut spans = [Span::default(); 3];
    let target = core()?.download_target;
    let buf = buffer(256 + url.len().min(4096) * 2, |out| unsafe {
        target(text(url), text(base), out, spans.as_mut_ptr())
    })
    .map_err(|err| match err {
        BufferError::Rejected(msg) => msg,
        BufferError::Protocol => protocol(),
    })?;
    let [a, b, c] = spans;
    if a.len == 0
        || b.len == 0
        || c.len == 0
        || a.offset != 0
        || a.len != b.offset
        || b.offset.checked_add(b.len) != Some(c.offset)
        || c.offset.checked_add(c.len) != Some(buf.len() as u64)
    {
        return Err(protocol());
    }
    Ok([
        part(&buf, a).map_err(|_| protocol())?,
        part(&buf, b).map_err(|_| protocol())?,
        part(&buf, c).map_err(|_| protocol())?,
    ])
}
pub fn route_request(
    get: bool,
    path: &str,
    query: Option<&str>,
) -> Result<(Route, String), String> {
    let mut kind = 0;
    let route = core()?.route_request;
    let data = buffer(path.len().saturating_add(64), |out| unsafe {
        route(
            get.into(),
            text(path),
            query.is_some().into(),
            text(query.unwrap_or("")),
            out,
            &mut kind,
        )
    })
    .map_err(|_| protocol())?;
    let action = decode(kind)?;
    if (action == Route::Read) == data.is_empty() {
        return Err(protocol());
    }
    Ok((action, String::from_utf8(data).map_err(|_| protocol())?))
}
pub fn match_rewrite(url: &str, bases: &[&str]) -> Result<Option<usize>, String> {
    let v: Vec<_> = bases.iter().map(|s| text(s)).collect();
    let mut index = u64::MAX;
    check(unsafe { (core()?.match_rewrite)(text(url), v.as_ptr(), v.len() as u64, &mut index) })?;
    if index == u64::MAX {
        return Ok(None);
    }
    if index >= v.len() as u64 || !url.starts_with(bases[index as usize]) {
        return Err(protocol());
    }
    Ok(Some(index as usize))
}
pub fn classify_probe(raw: &str) -> Result<(ProbeReason, bool), String> {
    let mut r = RawProbe::default();
    check(unsafe { (core()?.classify_probe)(text(raw), &mut r) })?;
    Ok((decode(r.reason)?, flag(r.transport)?))
}
pub fn classify_clone(tail: &[u8]) -> Result<Outcome, String> {
    let mut out = u32::MAX;
    check(unsafe { (core()?.classify_clone)(bytes(tail), &mut out) })?;
    decode(out)
}
