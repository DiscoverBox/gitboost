use super::{ABI, logic};

#[unsafe(no_mangle)]
pub extern "C" fn gb_abi_version() -> u32 {
    ABI
}

// The host owns both buffers. On success (0) or rejection (1), len is the
// UTF-8 byte count of the normalized value or the original error message.
// 2 means retry with len bytes. Negative statuses are interface failures.
// SAFETY: input must be readable for n bytes. len must be writable. If cap is
// sufficient, output must be writable for cap bytes. No buffers may overlap.
#[inline(always)]
unsafe fn convert(
    input: *const u8,
    n: usize,
    output: *mut u8,
    cap: usize,
    len: *mut usize,
    normalize: fn(&str) -> Result<String, String>,
) -> i32 {
    if input.is_null() || len.is_null() || n > isize::MAX as usize {
        return -1;
    }
    let Ok(text) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(input, n) }) else {
        return -1;
    };
    let (status, value) = match normalize(text) {
        Ok(value) => (0, value),
        Err(error) => (1, error),
    };
    unsafe { len.write(value.len()) };
    if cap < value.len() {
        return 2;
    }
    if output.is_null() {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(value.as_ptr(), output, value.len());
    }
    status
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_normalize_repository(
    p: *const u8,
    n: usize,
    out: *mut u8,
    cap: usize,
    len: *mut usize,
) -> i32 {
    unsafe { convert(p, n, out, cap, len, logic::normalize_repository_url) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_normalize_proxy(
    p: *const u8,
    n: usize,
    out: *mut u8,
    cap: usize,
    len: *mut usize,
) -> i32 {
    unsafe { convert(p, n, out, cap, len, logic::normalize_rewrite_base) }
}

#[unsafe(no_mangle)]
pub extern "C" fn gb_health_score(
    failures: u32,
    attempts: u32,
    successes: u32,
    has_median: u32,
    median: u64,
) -> u64 {
    logic::health_score(
        failures,
        attempts,
        successes,
        (has_median != 0).then_some(median),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    #[test]
    fn reports_required_byte_count_and_never_writes_partial_results() {
        let input = b"owner/repo";
        let mut len = 0;
        let mut out = [0xa5; 64];
        let normalize = |out: &mut [u8], len: &mut usize| unsafe {
            gb_normalize_repository(
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                out.len(),
                len,
            )
        };
        assert_eq!(normalize(&mut out[..1], &mut len), 2);
        assert_eq!(out, [0xa5; 64]);
        let expected = b"https://github.com/owner/repo.git";
        assert_eq!(len, expected.len());
        assert_eq!(normalize(&mut out[..len], &mut len), 0);
        assert_eq!(&out[..len], expected);
        assert_eq!(out[len], 0xa5);
    }

    #[test]
    fn distinguishes_rejection_from_invalid_buffer_or_utf8() {
        let mut len = 0;
        let mut out = [0; 64];
        let input = b"http://example.org";
        unsafe {
            assert_eq!(
                gb_normalize_proxy(
                    input.as_ptr(),
                    input.len(),
                    out.as_mut_ptr(),
                    out.len(),
                    &mut len
                ),
                1
            );
            assert_eq!(&out[..len], "仅接受 HTTPS".as_bytes());
            assert_eq!(
                gb_normalize_proxy([0xff].as_ptr(), 1, null_mut(), 0, &mut len),
                -1
            );
            assert_eq!(
                gb_normalize_proxy(input.as_ptr(), input.len(), null_mut(), 0, null_mut()),
                -1
            );
        }
    }

    #[test]
    fn missing_latency_is_distinct_from_zero() {
        assert_eq!(gb_abi_version(), 2);
        assert_eq!(gb_health_score(1, 2, 1, 1, 0), 150_000);
        assert_eq!(gb_health_score(0, 0, 0, 0, 99), u64::MAX / 4 + 100_000);
    }
}

use super::{Counts, Node, Purpose, wire::*};
use std::{mem::size_of, panic::catch_unwind};
type Checked<T> = Result<T, ()>;

fn boundary(f: impl FnOnce() -> Checked<i32> + std::panic::UnwindSafe) -> i32 {
    catch_unwind(f).ok().and_then(Result::ok).unwrap_or(-1)
}
fn flag(n: u32) -> Checked<bool> {
    match n {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(()),
    }
}

// SAFETY for all ABI 2 exports: nonempty ranges must be live, aligned,
// disjoint buffers for the duration of the call. No pointer is retained.
unsafe fn array<'a, T>(p: *const T, n: u64) -> Checked<&'a [T]> {
    if n == 0 {
        return Ok(&[]);
    }
    if p.is_null() || !p.is_aligned() || n as usize > isize::MAX as usize / size_of::<T>() {
        return Err(());
    }
    Ok(unsafe { std::slice::from_raw_parts(p, n as usize) })
}
unsafe fn string<'a>(b: Bytes) -> Checked<&'a str> {
    std::str::from_utf8(unsafe { array(b.ptr, b.len)? }).map_err(|_| ())
}
// Keep O(N) FFI marshalling loops out of the virtualized instruction loop.
#[inline(never)]
unsafe fn nodes<'a>(p: *const RawNode, n: u64) -> Checked<Vec<Node<'a>>> {
    unsafe { array(p, n)? }
        .iter()
        .map(|v| {
            Ok(Node {
                id: unsafe { string(v.id)? },
                base: unsafe { string(v.base)? },
                counts: v.counts,
                median: flag(v.has_median)?.then_some(v.median),
                status: v.status.try_into().map_err(|_| ())?,
                enabled: flag(v.enabled)?,
                pooled: flag(v.pooled)?,
                candidate: flag(v.candidate)?,
                required: flag(v.required)?,
                current: flag(v.current)?,
                cooling: flag(v.cooling)?,
                excluded: flag(v.excluded)?,
            })
        })
        .collect()
}
unsafe fn write<T>(out: *mut T, value: T) -> Checked<i32> {
    if out.is_null() || !out.is_aligned() {
        return Err(());
    }
    unsafe { out.write(value) };
    Ok(0)
}
// Only the required byte count is written when storage is insufficient.
#[inline(never)]
unsafe fn strings(out: *mut Output, values: &[String], spans: &mut [Span]) -> Checked<i32> {
    if !out.is_aligned() {
        return Err(());
    }
    let out = unsafe { out.as_mut() }.ok_or(())?;
    let mut len = 0usize;
    if values.len() > spans.len() {
        return Err(());
    }
    for (s, span) in values.iter().zip(spans) {
        *span = Span {
            offset: len as u64,
            len: s.len() as u64,
        };
        len = len.checked_add(s.len()).ok_or(())?;
    }
    if len > isize::MAX as usize || out.cap > isize::MAX as u64 {
        return Err(());
    }
    out.len = len as u64;
    if out.cap < out.len {
        return Ok(2);
    }
    if len > 0 {
        if out.ptr.is_null() {
            return Err(());
        }
        let mut dest = out.ptr;
        for s in values {
            unsafe {
                std::ptr::copy_nonoverlapping(s.as_ptr(), dest, s.len());
                dest = dest.add(s.len());
            }
        }
    }
    Ok(0)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_update_health(
    counts: Counts,
    window: *const u64,
    n: u64,
    samples: *const RawSample,
    out: *mut RawHealth,
) -> i32 {
    boundary(|| unsafe {
        let s = array(samples, 2)?;
        let sample = |r: RawSample| {
            Ok::<_, ()>(if flag(r.failed)? {
                Err(string(r.reason)?)
            } else {
                Ok(r.ms)
            })
        };
        let h = logic::update_health(counts, array(window, n)?, [sample(s[0])?, sample(s[1])?])
            .map_err(|_| ())?;
        let mut result = RawHealth {
            counts: h.counts,
            status: h.status as u32,
            len: h.latencies.len() as u32,
            failed: h.failed.map_or(0, |i| i as u32 + 1),
            median: h.median.unwrap_or(0),
            has_median: h.median.is_some().into(),
            ..Default::default()
        };
        result.window[..h.latencies.len()].copy_from_slice(&h.latencies);
        write(out, result)
    })
}
#[inline(never)]
unsafe fn write_u64s(order: *mut u64, indices: &[usize]) {
    for (i, &index) in indices.iter().enumerate() {
        unsafe { order.add(i).write(index as u64) };
    }
}
#[inline(never)]
unsafe fn write_rows(rows: *mut Row, indices: &[usize], spans: &[Span]) {
    for (i, &index) in indices.iter().enumerate() {
        unsafe {
            rows.add(i).write(Row {
                index: index as u64,
                base: spans.get(i).copied().unwrap_or_default(),
            });
        }
    }
}
#[inline(never)]
unsafe fn collect_prefixes<'a>(bases: *const Bytes, n: u64) -> Checked<Vec<&'a str>> {
    unsafe { array(bases, n)? }
        .iter()
        .map(|&b| unsafe { string(b) })
        .collect()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_plan_probes(
    p: *const RawNode,
    n: u64,
    order: *mut u64,
    cap: u64,
    out: *mut RawPlan,
) -> i32 {
    boundary(|| unsafe {
        let plan = logic::plan_probes(&nodes(p, n)?).map_err(|_| ())?;
        let len = plan.order.len() as u64;
        if cap < len {
            write(
                out,
                RawPlan {
                    len,
                    ..Default::default()
                },
            )?;
            return Ok(2);
        }
        if cap > isize::MAX as u64 / 8 || len > 0 && (order.is_null() || !order.is_aligned()) {
            return Err(());
        }
        write(
            out,
            RawPlan {
                len,
                maintained: plan.maintained as u64,
                usable: plan.usable as u64,
                target: plan.target as u64,
                batch: plan.batch as u64,
            },
        )?;
        write_u64s(order, &plan.order);
        Ok(0)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_rank_nodes(
    mode: u32,
    p: *const RawNode,
    n: u64,
    rows: *mut Row,
    cap: u64,
    text: *mut Output,
    out: *mut RawRanking,
) -> i32 {
    boundary(|| unsafe {
        let result = logic::rank_nodes(Purpose::try_from(mode).map_err(|_| ())?, &nodes(p, n)?)
            .map_err(|_| ())?;
        let len = result.indices.len() as u64;
        if cap < len {
            write(out, RawRanking { len, more: 0 })?;
            return Ok(2);
        }
        if cap > isize::MAX as u64 / size_of::<Row>() as u64
            || len > 0 && (rows.is_null() || !rows.is_aligned())
            || out.is_null()
            || !out.is_aligned()
        {
            return Err(());
        }
        let mut spans = [Span::default(); super::MAX_MIRRORS];
        let status = strings(text, &result.bases, &mut spans)?;
        if status != 0 {
            return Ok(status);
        }
        write_rows(rows, &result.indices, &spans);
        write(
            out,
            RawRanking {
                len,
                more: result.more.into(),
            },
        )
    })
}

#[test]
fn health_and_array_boundaries() {
    let mut out = RawHealth::default();
    let sample = |ms, failed| RawSample {
        ms,
        failed,
        reason: Bytes {
            ptr: std::ptr::null(),
            len: 0,
        },
    };
    let window = [1, 4, 6, 3, 8, 2, 9];
    unsafe {
        for (ms, status) in [(0, 1), (2500, 1), (2501, 2)] {
            assert_eq!(
                gb_update_health(
                    Counts::default(),
                    std::ptr::null(),
                    0,
                    [sample(ms, 0); 2].as_ptr(),
                    &mut out
                ),
                0
            );
            assert_eq!((out.median, out.status, out.has_median), (ms, status, 1));
        }
        for (a, b, failed, failures) in [(0, 1, 2, 1), (1, 0, 0, 0), (1, 1, 2, 2)] {
            assert_eq!(
                gb_update_health(
                    Counts {
                        attempts: u32::MAX,
                        successes: u32::MAX,
                        failures: 0
                    },
                    window.as_ptr(),
                    7,
                    [sample(10, a), sample(10, b)].as_ptr(),
                    &mut out
                ),
                0
            );
            assert_eq!(
                (out.failed, out.counts.failures, out.counts.attempts),
                (failed, failures, u32::MAX)
            );
            if a != b {
                assert_eq!(out.window, [4, 6, 3, 8, 2, 9, 10]);
                assert_eq!(out.median, 6)
            }
        }
        assert_eq!(
            gb_update_health(
                Counts::default(),
                window.as_ptr(),
                u64::MAX,
                [sample(1, 0); 2].as_ptr(),
                &mut out
            ),
            -1
        );
        assert_eq!(
            gb_update_health(
                Counts::default(),
                window.as_ptr(),
                0,
                [sample(1, 2); 2].as_ptr(),
                &mut out
            ),
            -1
        );
        let mut plan = RawPlan::default();
        assert_eq!(
            gb_plan_probes(std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut plan),
            0
        );
        assert_eq!((plan.len, plan.batch, plan.target), (0, 4, 10));
        assert_eq!(
            gb_plan_probes(
                std::ptr::null(),
                u64::MAX,
                std::ptr::null_mut(),
                0,
                &mut plan
            ),
            -1
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_next_attempt(
    outcome: u32,
    index: u32,
    count: u32,
    discovered: u32,
    direct: u32,
    out: *mut RawAttempt,
) -> i32 {
    boundary(|| unsafe {
        let d = logic::next_attempt(
            outcome.try_into().map_err(|_| ())?,
            index as usize,
            count as usize,
            flag(discovered)?,
            flag(direct)?,
        )
        .map_err(|_| ())?;
        write(
            out,
            RawAttempt {
                next: d.next.map_or(u32::MAX, |i| i as u32),
                recheck: d.recheck.into(),
                cooldown: d.cooldown.into(),
                invalidate: d.invalidate.into(),
            },
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_recheck_action(
    smart: u32,
    current: u32,
    usable: u32,
    out: *mut u32,
) -> i32 {
    boundary(|| unsafe {
        let r =
            logic::recheck_action(flag(smart)?, flag(current)?, flag(usable)?).map_err(|_| ())?;
        write(out, r as u32)
    })
}

#[test]
fn retry_matrix() {
    use super::Outcome::*;
    for outcome in [
        Success, Slow, Transport, Tls, Limited, Denied, Local, Cancelled, Unknown,
    ] {
        for index in 0..=2 {
            for discovered in [false, true] {
                for direct in [false, true] {
                    let mut r = RawAttempt::default();
                    assert_eq!(
                        unsafe {
                            gb_next_attempt(
                                outcome as u32,
                                index,
                                2,
                                discovered.into(),
                                direct.into(),
                                &mut r,
                            )
                        },
                        0
                    );
                    let expected = match outcome {
                        _ if index == 2 => u32::MAX,
                        Slow | Transport | Tls | Limited if index == 0 || direct => index + 1,
                        Denied if discovered && direct => 2,
                        _ => u32::MAX,
                    };
                    assert_eq!(r.next, expected);
                    assert_eq!(
                        r.recheck != 0,
                        index < 2 && matches!(outcome, Slow | Transport | Tls)
                    );
                    assert_eq!(r.cooldown != 0, index < 2 && outcome == Slow);
                    assert_eq!(
                        r.invalidate != 0,
                        index < 2 && outcome == Denied && discovered
                    );
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_download_target(
    url: Bytes,
    base: Bytes,
    out: *mut Output,
    parts: *mut Span,
) -> i32 {
    boundary(|| unsafe {
        if parts.is_null() || !parts.is_aligned() {
            return Err(());
        }
        match logic::download_target(string(url)?, string(base)?) {
            Ok(values) => {
                let mut spans = [Span::default(); 3];
                let status = strings(out, &values, &mut spans)?;
                if status == 0 {
                    std::ptr::copy_nonoverlapping(spans.as_ptr(), parts, 3)
                }
                Ok(status)
            }
            Err(reason) => {
                let status = strings(out, &[reason], &mut [Span::default()])?;
                Ok(if status == 0 { 1 } else { status })
            }
        }
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_route_request(
    get: u32,
    path: Bytes,
    present: u32,
    query: Bytes,
    out: *mut Output,
    kind: *mut u32,
) -> i32 {
    boundary(|| unsafe {
        if kind.is_null() || !kind.is_aligned() {
            return Err(());
        }
        let q = if flag(present)? {
            Some(string(query)?)
        } else {
            None
        };
        let (route, repo) = logic::route_request(flag(get)?, string(path)?, q).map_err(|_| ())?;
        let status = strings(out, &[repo], &mut [Span::default()])?;
        if status != 0 {
            return Ok(status);
        }
        write(kind, route as u32)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_match_rewrite(
    url: Bytes,
    bases: *const Bytes,
    n: u64,
    out: *mut u64,
) -> i32 {
    boundary(|| unsafe {
        let prefixes = collect_prefixes(bases, n)?;
        let m = logic::match_rewrite(string(url)?, &prefixes).map_err(|_| ())?;
        write(out, m.map_or(u64::MAX, |i| i as u64))
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_classify_probe(raw: Bytes, out: *mut RawProbe) -> i32 {
    boundary(|| unsafe {
        let (reason, transport) = logic::classify_probe(string(raw)?).map_err(|_| ())?;
        write(
            out,
            RawProbe {
                reason: reason as u32,
                transport: transport.into(),
            },
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gb_classify_clone(raw: Bytes, out: *mut u32) -> i32 {
    boundary(|| unsafe {
        write(
            out,
            logic::classify_clone(array(raw.ptr, raw.len)?).map_err(|_| ())? as u32,
        )
    })
}

#[test]
fn ranked_prefixes_are_atomic_and_deduplicate_in_order() {
    fn b(s: &str) -> Bytes {
        Bytes {
            ptr: s.as_ptr(),
            len: s.len() as u64,
        }
    }
    let nodes = [
        ("a", "http://invalid"),
        ("a", "https://x"),
        ("b", "https://x/"),
        ("b", "https://y"),
        ("c", "https://z"),
        ("d", "https://d"),
        ("e", "https://e"),
    ]
    .map(|(id, base)| RawNode {
        id: b(id),
        base: b(base),
        counts: Counts::default(),
        status: 1,
        median: 0,
        has_median: 1,
        enabled: 1,
        pooled: 1,
        candidate: 1,
        required: 0,
        current: 0,
        cooling: 0,
        excluded: 0,
    });
    let mut rows = [Row {
        index: 99,
        ..Row::default()
    }; 7];
    let mut out = RawRanking::default();
    let mut bytes = [0xa5; 512];
    let mut text = Output {
        ptr: bytes.as_mut_ptr(),
        cap: 1,
        len: 0,
    };
    let rank = |purpose, rows: &mut [Row], text: &mut Output, out: &mut RawRanking| unsafe {
        gb_rank_nodes(
            purpose,
            nodes.as_ptr(),
            7,
            rows.as_mut_ptr(),
            rows.len() as u64,
            text,
            out,
        )
    };
    assert_eq!(rank(9, &mut rows, &mut text, &mut out), -1);
    assert_eq!(rank(2, &mut rows, &mut text, &mut out), 2);
    assert_eq!(rows[0].index, 99);
    assert_eq!(bytes, [0xa5; 512]);
    text.cap = text.len;
    assert_eq!(rank(2, &mut rows, &mut text, &mut out), 0);
    assert_eq!(
        (rows[0].index, rows[1].index, rows[2].index, out.len),
        (1, 4, 5, 3)
    );
    assert_eq!(rank(3, &mut rows, &mut text, &mut out), 0);
    assert_eq!((out.more, out.len), (1, 4));
    let mut idx = 0;
    assert_eq!(
        unsafe { gb_match_rewrite(b("abcd"), [b("ab"), b("a"), b("ab")].as_ptr(), 3, &mut idx) },
        0
    );
    assert_eq!(idx, 2);
}

#[test]
fn concurrent_download_outputs_are_atomic_and_caller_owned() {
    std::thread::scope(|scope| {
        for name in ["a.zip", "b.zip", "c.zip", "d.zip"] {
            scope.spawn(move || {
                let bytes = |s: &str| Bytes {
                    ptr: s.as_ptr(),
                    len: s.len() as u64,
                };
                let input = format!("https://github.com/org/repo/archive/{name}");
                let base = "https://proxy.example/https://github.com/";
                let mut data = [0xa5; 256];
                let mut output = Output {
                    ptr: data.as_mut_ptr(),
                    cap: 1,
                    len: 0,
                };
                let mut parts = [Span::default(); 3];
                let run = |url: &str, out: &mut Output, spans: &mut [Span; 3]| unsafe {
                    gb_download_target(bytes(url), bytes(base), out, spans.as_mut_ptr())
                };
                assert_eq!(run(&input, &mut output, &mut parts), 2);
                assert_eq!(data, [0xa5; 256]);
                assert!(parts.iter().all(|span| span.len == 0));
                assert!(output.len <= data.len() as u64);
                output.cap = output.len;
                assert_eq!(run(&input, &mut output, &mut parts), 0);
                let filename = parts[2];
                assert_eq!(
                    &data[filename.offset as usize..output.len as usize],
                    name.as_bytes()
                );
                assert_eq!(run("bad", &mut output, &mut parts), 1);
                assert_eq!(
                    &data[..output.len as usize],
                    "请输入完整的 GitHub 地址".as_bytes()
                );
            });
        }
    });
}
