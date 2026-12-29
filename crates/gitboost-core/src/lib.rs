//! The host either calls the original Rust functions or loads the same logic
//! from a versioned C ABI. The dynamic host contains no fallback implementation.
#[cfg(any(feature = "ffi", feature = "dynamic"))]
const ABI: u32 = 2;

#[cfg(not(feature = "dynamic"))]
mod logic;
#[cfg(not(feature = "dynamic"))]
pub use logic::*;

#[cfg(all(feature = "ffi", not(feature = "dynamic")))]
mod ffi;

#[cfg(feature = "dynamic")]
mod dynamic;
#[cfg(feature = "dynamic")]
pub use dynamic::*;

#[cfg(any(feature = "ffi", feature = "dynamic"))]
mod wire;

// Fixed numeric codes are converted at the boundary. Rust enums never cross it.
macro_rules! codes {
    ($(#[$attr:meta])* $name:ident { $($item:ident=$n:literal),+ }) => {
        $(#[$attr])*
        #[derive(Clone,Copy,Debug,PartialEq,Eq)]
        pub enum $name { $($item=$n),+ }
        impl TryFrom<u32> for $name {
            type Error=&'static str;
            fn try_from(n:u32)->Result<Self,Self::Error> {
                match n { $($n=>Ok(Self::$item),)+ _=>Err(PROTOCOL) }
            }
        }
    }
}
const PROTOCOL: &str = "GitBoost 核心库接口返回异常，请重新安装。";
codes!(#[derive(serde::Serialize,serde::Deserialize)] #[serde(rename_all="camelCase")]
NodeStatus{Untested=0,Available=1,Slow=2,Incompatible=3,Unavailable=4});
codes!(Purpose{Pool=0,Default=1,Clone=2,Download=3});

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    pub attempts: u32,
    pub successes: u32,
    pub failures: u32,
}

pub struct Health {
    pub counts: Counts,
    pub latencies: Vec<u64>,
    pub median: Option<u64>,
    pub status: NodeStatus,
    pub failed: Option<usize>,
}
pub type Sample<'a> = Result<u64, &'a str>;

pub struct Node<'a> {
    pub id: &'a str,
    pub base: &'a str,
    pub counts: Counts,
    pub median: Option<u64>,
    pub status: NodeStatus,
    pub enabled: bool,
    pub pooled: bool,
    pub candidate: bool,
    pub required: bool,
    pub current: bool,
    pub cooling: bool,
    pub excluded: bool,
}
pub struct Probes {
    pub order: Vec<usize>,
    pub maintained: usize,
    pub usable: usize,
    pub target: usize,
    pub batch: usize,
}
#[derive(Default, Debug)]
pub struct Ranking {
    pub indices: Vec<usize>,
    pub bases: Vec<String>,
    pub more: bool,
}
pub const POOL_SIZE: usize = 10;
pub const BATCH: usize = 4;
pub const MAX_MIRRORS: usize = 3;

codes!(#[derive(serde::Serialize,serde::Deserialize)] #[serde(rename_all="camelCase")]
Outcome{Success=0,Slow=1,Transport=2,Tls=3,Limited=4,Denied=5,Local=6,Cancelled=7,Unknown=8});
codes!(Recheck{Skip=0,HealthOnly=1,Keep=2,Reselect=3});
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttemptDecision {
    pub next: Option<usize>,
    pub recheck: bool,
    pub cooldown: bool,
    pub invalidate: bool,
}
codes!(ProbeReason{Auth=1,Limited=2,NotFound=3,Timeout=4,Dns=5,Tls=6,Connect=7,Redirect=8,Html=9,Unknown=10});
codes!(Route{Lfs=1,Write=2,Read=3,Invalid=400,NotFound=404,Method=405});

// Direct builds have no loader. Both hosts make the same readiness checks.
#[cfg(not(feature = "dynamic"))]
pub fn ensure_loaded() -> Result<(), String> {
    Ok(())
}
#[cfg(not(feature = "dynamic"))]
pub fn load_error() -> Option<String> {
    None
}
