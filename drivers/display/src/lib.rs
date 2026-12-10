//! Prostir Display: the virtual monitor driver of Prostir for Windows.
//!
//! A user-mode (UMDF) driver on IddCx, the indirect display class extension. It makes
//! one adapter, and on the Prostir program's request one monitor at a time; a monitor
//! lives as long as the handle that asked for it. The control interface is in the
//! `prostir-driver-interface` crate, the EDID in `prostir-display-edid`. The design is
//! `design/windows-driver.md` in prostir-app/prostir.

mod callbacks;
mod entry;
mod iddcx;
mod ioctl;

/// The most monitors the driver offers Windows, all handles together: 16.
///
/// IddCx fixes the number when the adapter starts (`MaxMonitorsSupported`), so a
/// larger one needs a driver update; 16 leaves room above what any headset decodes
/// today. The Prostir program keeps its own, lower limits (6, or 10 with "No limits"),
/// which follow what the GPU and the headset's decoder can do.
pub const MAX_MONITORS: u32 = 16;
