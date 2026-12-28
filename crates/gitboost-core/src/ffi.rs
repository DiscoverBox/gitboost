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
        assert_eq!(gb_abi_version(), 1);
        assert_eq!(gb_health_score(1, 2, 1, 1, 0), 150_000);
        assert_eq!(gb_health_score(0, 0, 0, 0, 99), u64::MAX / 4 + 100_000);
    }
}
