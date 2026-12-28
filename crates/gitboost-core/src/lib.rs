//! The host either calls the original Rust functions or loads the same logic
//! from a versioned C ABI. The dynamic host contains no fallback implementation.
#[cfg(any(feature = "ffi", feature = "dynamic"))]
const ABI: u32 = 1;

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
