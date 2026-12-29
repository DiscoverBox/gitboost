//! ABI 2. Lengths are element counts for arrays and byte counts for text.
//! On our two 64-bit targets a pointer and u64 are both eight bytes.
use super::Counts;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytes {
    pub ptr: *const u8,
    pub len: u64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Span {
    pub offset: u64,
    pub len: u64,
}
#[repr(C)]
pub struct Output {
    pub ptr: *mut u8,
    pub cap: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawNode {
    pub id: Bytes,
    pub base: Bytes,
    pub counts: Counts,
    pub status: u32,
    pub median: u64,
    pub has_median: u32,
    pub enabled: u32,
    pub pooled: u32,
    pub candidate: u32,
    pub required: u32,
    pub current: u32,
    pub cooling: u32,
    pub excluded: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawSample {
    pub ms: u64,
    pub failed: u32,
    pub reason: Bytes,
}
#[repr(C)]
#[derive(Default)]
pub struct RawHealth {
    pub counts: Counts,
    pub status: u32,
    pub window: [u64; 7],
    pub len: u32,
    pub failed: u32, // zero or one-based sample
    pub median: u64,
    pub has_median: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RawPlan {
    pub len: u64,
    pub maintained: u64,
    pub usable: u64,
    pub target: u64,
    pub batch: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Row {
    pub index: u64,
    pub base: Span,
}
#[repr(C)]
#[derive(Default)]
pub struct RawRanking {
    pub len: u64,
    pub more: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct RawAttempt {
    pub next: u32,
    pub recheck: u32,
    pub cooldown: u32,
    pub invalidate: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct RawProbe {
    pub reason: u32,
    pub transport: u32,
}

#[test]
fn layout_64() {
    use std::mem::{align_of, offset_of, size_of};
    // Also evaluate during a cross-target test build, before the native run.
    const {
        assert!(size_of::<Bytes>() == 16 && offset_of!(Bytes, len) == 8);
        assert!(size_of::<Span>() == 16 && offset_of!(Span, len) == 8);
        assert!(size_of::<Output>() == 24 && offset_of!(Output, len) == 16);
        assert!(size_of::<Counts>() == 12 && align_of::<Counts>() == 4);
        assert!(size_of::<RawNode>() == 88 && align_of::<RawNode>() == 8);
        assert!(offset_of!(RawNode, median) == 48 && offset_of!(RawNode, excluded) == 84);
        assert!(size_of::<RawSample>() == 32 && offset_of!(RawSample, reason) == 16);
        assert!(size_of::<RawHealth>() == 96 && offset_of!(RawHealth, median) == 80);
        assert!(size_of::<RawPlan>() == 40 && offset_of!(RawPlan, batch) == 32);
        assert!(size_of::<Row>() == 24 && offset_of!(Row, base) == 8);
        assert!(size_of::<RawRanking>() == 16 && offset_of!(RawRanking, more) == 8);
        assert!(size_of::<RawAttempt>() == 16 && offset_of!(RawAttempt, invalidate) == 12);
        assert!(size_of::<RawProbe>() == 8 && offset_of!(RawProbe, transport) == 4);
    }
}
