//! Prostir Display: the virtual monitor driver of Prostir for Windows.
//!
//! A user-mode (UMDF) driver on IddCx, the indirect display class extension. It makes
//! one adapter, and on the Prostir program's request one monitor at a time; a monitor
//! lives as long as the handle that asked for it. The control interface is in the
//! `prostir-driver-interface` crate, the EDID in `prostir-display-edid`, and the rules
//! (the monitor table, ownership, limits) in `prostir-display-core`. The design is
//! ARCHITECTURE.md.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects
    )
)]
#![deny(clippy::undocumented_unsafe_blocks)]

mod callbacks;
mod caller;
mod context;
mod device;
mod entry;
mod frames;
mod iddcx;
mod ioctl;
mod wipe;

/// The driver's own version, from the workspace's: major, minor, patch.
pub(crate) const DRIVER_VERSION: [u16; 3] = [
    number(env!("CARGO_PKG_VERSION_MAJOR")),
    number(env!("CARGO_PKG_VERSION_MINOR")),
    number(env!("CARGO_PKG_VERSION_PATCH")),
];

/// A decimal number from Cargo's version parts.
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "used only at compile time, where a panic is a build error"
)]
const fn number(digits: &str) -> u16 {
    let digits = digits.as_bytes();
    let mut n = 0;
    let mut i = 0;
    while i < digits.len() {
        n = n * 10 + (digits[i] - b'0') as u16;
        i += 1;
    }
    n
}
