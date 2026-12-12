//! Prostir Display, the virtual monitor driver: its device interface, calls and events.
//!
//! INTERFACE.md is the reference for everything here: names, codes, sizes and limits
//! are copied from it. The program opens the driver's device interface
//! ([`INTERFACE_GUID`]), sends [`IOCTL_VERSION`] first, and then the other calls with
//! `DeviceIoControl`. A monitor lives exactly as long as the handle that added it, and
//! a handle sees and changes only its own monitors.
//!
//! Frames, cursor moves and lost monitors reach the program as answers to
//! [`IOCTL_WAIT_EVENT`] calls it keeps pending, so nothing polls.

use crate::wire::{Message, Reader, Writer};
use crate::{
    FILE_ANY_ACCESS, FILE_DEVICE_UNKNOWN, FILE_READ_WRITE_ACCESS, Guid, Luid, METHOD_BUFFERED,
    Status, ctl_code,
};

/// The device interface the driver registers: `{1A0EB958-043B-4444-8D5A-593E77292490}`.
/// Frozen.
pub const INTERFACE_GUID: Guid = Guid {
    data1: 0x1A0E_B958,
    data2: 0x043B,
    data3: 0x4444,
    data4: [0x8D, 0x5A, 0x59, 0x3E, 0x77, 0x29, 0x24, 0x90],
};

/// Interface major version: a handle works only when the program's and the driver's
/// majors are equal (INTERFACE.md, section 4).
pub const INTERFACE_MAJOR: u16 = 1;
/// Interface minor version: raised by every addition.
pub const INTERFACE_MINOR: u16 = 1;

// Limits (INTERFACE.md, section 9). `MAX_MONITORS` is the driver's own.

/// Pending [`IOCTL_WAIT_EVENT`] calls a handle may have.
pub const WAIT_EVENT_MAX_PENDING: u32 = 8;
/// Handles with a version, all users together.
pub const MAX_HANDLES: u32 = 64;
/// Handles with a version of one user.
pub const MAX_HANDLES_PER_USER: u32 = 8;
/// The narrowest monitor, in pixels.
pub const MIN_WIDTH: u32 = 640;
/// The lowest monitor, in pixels.
pub const MIN_HEIGHT: u32 = 480;
/// The widest and the highest monitor, in pixels.
pub const MAX_SIDE: u32 = 16384;
/// The lowest refresh rate, in millihertz.
pub const MIN_REFRESH_MHZ: u32 = 1000;
/// The highest refresh rate, in millihertz.
pub const MAX_REFRESH_MHZ: u32 = 500_000;
/// Longest monitor name, in printable ASCII bytes (the EDID's name field holds 13).
pub const NAME_MAX: usize = 13;
/// How many textures each monitor's frames go through, in turn.
pub const TEXTURE_RING: usize = 3;
/// Longest texture name, in UTF-16 units, the closing zero included.
pub const TEXTURE_NAME_MAX: usize = 64;
/// The widest and the highest cursor shape, in pixels.
pub const CURSOR_MAX_SIDE: u32 = 256;
/// The least output buffer of [`IOCTL_CURSOR_SHAPE`]: the reply and the pixels of the
/// largest shape, 32-bit each.
pub const CURSOR_SHAPE_BUFFER: usize =
    CursorShapeReply::MIN_SIZE + (CURSOR_MAX_SIDE * CURSOR_MAX_SIDE * 4) as usize;
/// The longest output buffer of [`IOCTL_CURSOR_SHAPE`]; a longer one is refused.
pub const CURSOR_SHAPE_OUTPUT_MAX: usize = 512 * 1024;
/// The longest output buffer of [`IOCTL_WAIT_EVENT`]; a longer one is refused. Pending
/// calls are held in the driver host, so their buffers are kept small.
pub const WAIT_EVENT_OUTPUT_MAX: usize = 4096;

const _: () = assert!(CURSOR_SHAPE_OUTPUT_MAX >= CURSOR_SHAPE_BUFFER);
const _: () = assert!(WAIT_EVENT_OUTPUT_MAX >= Event::MIN_SIZE);

const fn call(function: u32, access: u32) -> u32 {
    ctl_code(FILE_DEVICE_UNKNOWN, function, METHOD_BUFFERED, access)
}

/// [`VersionRequest`] or no input; answers [`VersionReply`]. Any handle may ask. The
/// code is frozen.
pub const IOCTL_VERSION: u32 = call(0x800, FILE_ANY_ACCESS);
/// [`AddRequest`]; answers [`AddReply`].
pub const IOCTL_ADD: u32 = call(0x801, FILE_READ_WRITE_ACCESS);
/// [`UpdateModeRequest`]; answers [`UpdateModeReply`]. The monitor keeps its id and
/// serial, and its place when the reply says [`UPDATE_IN_PLACE`].
pub const IOCTL_UPDATE_MODE: u32 = call(0x802, FILE_READ_WRITE_ACCESS);
/// [`RemoveRequest`]; no output.
pub const IOCTL_REMOVE: u32 = call(0x803, FILE_READ_WRITE_ACCESS);
/// [`SetRenderAdapterRequest`]; no output. Which GPU draws the monitors (laptops with
/// two GPUs).
pub const IOCTL_SET_RENDER_ADAPTER: u32 = call(0x804, FILE_READ_WRITE_ACCESS);
/// No input; completes with one [`Event`] when there is one.
pub const IOCTL_WAIT_EVENT: u32 = call(0x805, FILE_READ_WRITE_ACCESS);
/// [`CursorShapeRequest`]; answers [`CursorShapeReply`] followed by the shape's
/// pixels, in an output buffer of at least [`CURSOR_SHAPE_BUFFER`] bytes.
pub const IOCTL_CURSOR_SHAPE: u32 = call(0x806, FILE_READ_WRITE_ACCESS);

/// [`VersionReply::features`]: cursor events and [`IOCTL_CURSOR_SHAPE`] work.
pub const FEATURE_HARDWARE_CURSOR: u64 = 1 << 0;
/// [`VersionReply::features`]: [`Event::Textures`] and [`Event::Frame`] work.
pub const FEATURE_FRAMES: u64 = 1 << 1;
/// [`VersionReply::features`]: [`ADD_HDR10`] works (IddCx 1.10 and later).
pub const FEATURE_HDR10: u64 = 1 << 2;

/// [`AddRequest::flags`]: an HDR10 monitor.
pub const ADD_HDR10: u32 = 1 << 0;
/// [`AddRequest::flags`]: no hardware cursor; Windows draws the cursor into the frames.
pub const ADD_CURSOR_IN_FRAME: u32 = 1 << 1;
/// Every `ADD_*` flag of this version.
const ADD_KNOWN: u32 = ADD_HDR10 | ADD_CURSOR_IN_FRAME;

/// [`Event`] kind: a new frame.
pub const EVENT_FRAME: u32 = 1;
/// [`Event`] kind: the cursor moved or changed.
pub const EVENT_CURSOR: u32 = 2;
/// [`Event`] kind: a new set of textures.
pub const EVENT_TEXTURES: u32 = 3;
/// [`Event`] kind: the monitor is gone.
pub const EVENT_GONE: u32 = 4;
/// [`Event`] kind: the monitor was made again, with new CCD ids.
pub const EVENT_ARRIVED: u32 = 5;

/// [`Event::Gone`]: the driver could not keep the monitor or bring it back.
pub const GONE_FAILED: u32 = 1;
/// [`Event::Gone`]: the handle's session left the console.
pub const GONE_SESSION: u32 = 2;

// The cursor kinds are the interface's own numbers, not IddCx's: the driver maps each
// IddCx shape type to one of them by name (INTERFACE.md, section 8).

/// [`CursorShapeReply::kind`]: 32-bit BGRA with alpha.
pub const CURSOR_ALPHA: u32 = 1;
/// [`CursorShapeReply::kind`]: 32-bit BGRA whose alpha byte is a mask: 0 replaces the
/// screen pixel, `0xFF` is XOR with it.
pub const CURSOR_MASKED_COLOR: u32 = 2;

/// Bytes of an event's header (size, kind, monitor, reserved).
pub const EVENT_HEADER: usize = 16;
/// Bytes of an event's body, read by kind.
const EVENT_BODY: usize = 400;

/// A monitor's name as Windows shows it: up to [`NAME_MAX`] printable ASCII bytes,
/// then zeros to the 16th byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MonitorName([u8; 16]);

impl MonitorName {
    /// The name, if it is printable ASCII and not longer than [`NAME_MAX`].
    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        let b = name.as_bytes();
        let mut v = [0; 16];
        v.get_mut(..b.len())?.copy_from_slice(b);
        let name = Self(v);
        name.is_valid().then_some(name)
    }

    /// The 16 bytes as they go on the wire.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 16] {
        self.0
    }

    /// Whether the bytes are 0 to [`NAME_MAX`] printable ASCII bytes (`0x20` to
    /// `0x7E`) followed only by zeros. Bytes read from the wire may be anything.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let len = self.0.iter().position(|&c| c == 0).unwrap_or(self.0.len());
        let (text, rest) = self.0.split_at(len);
        len <= NAME_MAX
            && text.iter().all(|c| (0x20..=0x7E).contains(c))
            && rest.iter().all(|&c| c == 0)
    }

    /// The name's bytes before the first zero, at most [`NAME_MAX`].
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        let len = self.0.iter().position(|&c| c == 0).unwrap_or(self.0.len());
        self.0.get(..len.min(NAME_MAX)).unwrap_or_default()
    }
}

/// The checks of `ADD` and `UPDATE_MODE` on a mode (INTERFACE.md, section 5).
fn validate_mode(width: u32, height: u32, refresh_mhz: u32) -> Result<(), Status> {
    let ok = (MIN_WIDTH..=MAX_SIDE).contains(&width)
        && (MIN_HEIGHT..=MAX_SIDE).contains(&height)
        && (MIN_REFRESH_MHZ..=MAX_REFRESH_MHZ).contains(&refresh_mhz);
    if ok {
        Ok(())
    } else {
        Err(Status::InvalidParameter)
    }
}

fn luid_bytes(l: Luid) -> [u8; 8] {
    let mut b = [0; 8];
    let (low, high) = b.split_at_mut(4);
    low.copy_from_slice(&l.low.to_le_bytes());
    high.copy_from_slice(&l.high.to_le_bytes());
    b
}

fn read_luid(r: &mut Reader<'_>) -> Luid {
    let b: [u8; 8] = r.array();
    let mut half = Reader::new(&b);
    Luid {
        low: half.u32(),
        high: half.i32(),
    }
}

/// The program's version: the input of [`IOCTL_VERSION`]. Its first 8 bytes are
/// frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VersionRequest {
    /// [`INTERFACE_MAJOR`] of the program.
    pub interface_major: u16,
    /// [`INTERFACE_MINOR`] of the program.
    pub interface_minor: u16,
}

impl Message for VersionRequest {
    const MIN_SIZE: usize = 8;
    const SIZE: usize = 8;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u16(self.interface_major);
        w.u16(self.interface_minor);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            interface_major: r.u16(),
            interface_minor: r.u16(),
        }
    }
}

/// What the driver is and can do; the answer to [`IOCTL_VERSION`]. Its first 8 bytes
/// are frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VersionReply {
    /// [`INTERFACE_MAJOR`] of the driver.
    pub interface_major: u16,
    /// [`INTERFACE_MINOR`] of the driver.
    pub interface_minor: u16,
    /// The driver's own version: major, minor, patch.
    pub driver_version: [u16; 3],
    /// The IddCx version Windows runs, as `IddCxGetVersion` gives it; 0 if unknown.
    /// Informational: the program decides by [`VersionReply::features`].
    pub iddcx_version: u32,
    /// The most monitors at once, all handles together.
    pub max_monitors: u32,
    /// `FEATURE_*` bits.
    pub features: u64,
}

impl Message for VersionReply {
    const MIN_SIZE: usize = 32;
    const SIZE: usize = 32;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u16(self.interface_major);
        w.u16(self.interface_minor);
        // One field, written whole.
        let [a, b, c] = self.driver_version.map(u16::to_le_bytes);
        w.bytes(&[a[0], a[1], b[0], b[1], c[0], c[1]]);
        // reserved
        w.u16(0);
        w.u32(self.iddcx_version);
        w.u32(self.max_monitors);
        w.u64(self.features);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        let interface_major = r.u16();
        let interface_minor = r.u16();
        let driver_version = [r.u16(), r.u16(), r.u16()];
        let _reserved = r.u16();
        Self {
            interface_major,
            interface_minor,
            driver_version,
            iddcx_version: r.u32(),
            max_monitors: r.u32(),
            features: r.u64(),
        }
    }
}

/// Add one monitor: [`IOCTL_ADD`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AddRequest {
    /// The EDID serial number: the program's screen id, the same in every run, so
    /// Windows remembers the monitor's place and scale.
    pub serial: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz (60 Hz is 60000).
    pub refresh_mhz: u32,
    /// `ADD_*` bits.
    pub flags: u32,
    /// The name Windows shows.
    pub name: MonitorName,
}

impl Message for AddRequest {
    const MIN_SIZE: usize = 40;
    const SIZE: usize = 40;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.serial);
        w.u32(self.width);
        w.u32(self.height);
        w.u32(self.refresh_mhz);
        w.u32(self.flags);
        w.bytes(&self.name.0);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            serial: r.u32(),
            width: r.u32(),
            height: r.u32(),
            refresh_mhz: r.u32(),
            flags: r.u32(),
            name: MonitorName(r.array()),
        }
    }

    /// The mode's ranges and the name: [`Status::InvalidParameter`]; a flag this
    /// version does not know: [`Status::NotSupported`]. Whether [`ADD_HDR10`] is
    /// offered, and whether an EDID can describe the mode, the driver checks.
    fn validate(&self) -> Result<(), Status> {
        validate_mode(self.width, self.height, self.refresh_mhz)?;
        if !self.name.is_valid() {
            return Err(Status::InvalidParameter);
        }
        if self.flags & !ADD_KNOWN != 0 {
            return Err(Status::NotSupported);
        }
        Ok(())
    }
}

/// The monitor that [`IOCTL_ADD`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AddReply {
    /// The driver's id of the monitor, never 0, used in the other calls and in events.
    pub monitor: u32,
    /// The display adapter's LUID, for the display configuration (CCD) calls.
    pub adapter_luid: Luid,
    /// The target id on that adapter, for the same calls.
    pub target_id: u32,
}

impl Message for AddReply {
    const MIN_SIZE: usize = 20;
    const SIZE: usize = 20;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.monitor);
        w.bytes(&luid_bytes(self.adapter_luid));
        w.u32(self.target_id);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            monitor: r.u32(),
            adapter_luid: read_luid(r),
            target_id: r.u32(),
        }
    }
}

/// [`UpdateModeReply::outcome`]: Windows changed the mode in place; the monitor kept its
/// place and its windows.
pub const UPDATE_IN_PLACE: u32 = 1;
/// [`UpdateModeReply::outcome`]: the monitor left Windows and came back with the new mode,
/// the same id and serial; Windows may have moved its windows.
pub const UPDATE_MADE_AGAIN: u32 = 2;
/// [`UpdateModeReply::outcome`]: Windows refused the new mode, so the monitor came back
/// with its old mode: the mode did not change, but the monitor left Windows and came
/// back, as with [`UPDATE_MADE_AGAIN`].
pub const UPDATE_OLD_MODE_RESTORED: u32 = 3;

/// How [`IOCTL_UPDATE_MODE`] changed the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UpdateModeReply {
    /// [`UPDATE_IN_PLACE`], [`UPDATE_MADE_AGAIN`] or [`UPDATE_OLD_MODE_RESTORED`]; a
    /// program reads one it does not know as [`UPDATE_MADE_AGAIN`].
    pub outcome: u32,
    /// As in [`AddReply`]: the display adapter's LUID now.
    pub adapter_luid: Luid,
    /// As in [`AddReply`]: the target id now.
    pub target_id: u32,
}

impl Message for UpdateModeReply {
    const MIN_SIZE: usize = 20;
    const SIZE: usize = 20;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.outcome);
        w.bytes(&luid_bytes(self.adapter_luid));
        w.u32(self.target_id);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            outcome: r.u32(),
            adapter_luid: read_luid(r),
            target_id: r.u32(),
        }
    }
}

/// Change a monitor's mode: [`IOCTL_UPDATE_MODE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UpdateModeRequest {
    /// [`AddReply::monitor`].
    pub monitor: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz.
    pub refresh_mhz: u32,
}

impl Message for UpdateModeRequest {
    const MIN_SIZE: usize = 20;
    const SIZE: usize = 20;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.monitor);
        w.u32(self.width);
        w.u32(self.height);
        w.u32(self.refresh_mhz);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            monitor: r.u32(),
            width: r.u32(),
            height: r.u32(),
            refresh_mhz: r.u32(),
        }
    }

    /// The same mode rules as [`AddRequest`]: [`Status::InvalidParameter`].
    fn validate(&self) -> Result<(), Status> {
        validate_mode(self.width, self.height, self.refresh_mhz)
    }
}

/// Remove a monitor: [`IOCTL_REMOVE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemoveRequest {
    /// [`AddReply::monitor`].
    pub monitor: u32,
}

impl Message for RemoveRequest {
    const MIN_SIZE: usize = 8;
    const SIZE: usize = 8;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.monitor);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self { monitor: r.u32() }
    }
}

/// Which GPU draws the monitors: [`IOCTL_SET_RENDER_ADAPTER`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SetRenderAdapterRequest {
    /// A GPU's adapter LUID; zero for no preference.
    pub luid: Luid,
}

impl Message for SetRenderAdapterRequest {
    const MIN_SIZE: usize = 12;
    const SIZE: usize = 12;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.bytes(&luid_bytes(self.luid));
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self { luid: read_luid(r) }
    }
}

/// Fetch a cursor shape: [`IOCTL_CURSOR_SHAPE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorShapeRequest {
    /// [`AddReply::monitor`].
    pub monitor: u32,
    /// The shape id from [`Event::Cursor`].
    pub id: u32,
}

impl Message for CursorShapeRequest {
    const MIN_SIZE: usize = 12;
    const SIZE: usize = 12;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.monitor);
        w.u32(self.id);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            monitor: r.u32(),
            id: r.u32(),
        }
    }
}

/// A cursor shape; its pixels follow it in the output buffer, `pitch * height` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorShapeReply {
    /// The shape id.
    pub id: u32,
    /// [`CURSOR_ALPHA`] or [`CURSOR_MASKED_COLOR`].
    pub kind: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row of the pixels.
    pub pitch: u32,
    /// The hot spot, from the top left.
    pub x_hot: u32,
    /// The hot spot, from the top left.
    pub y_hot: u32,
}

impl Message for CursorShapeReply {
    const MIN_SIZE: usize = 32;
    const SIZE: usize = 32;

    fn write_fields(&self, w: &mut Writer<'_>) {
        for v in [
            self.id,
            self.kind,
            self.width,
            self.height,
            self.pitch,
            self.x_hot,
            self.y_hot,
        ] {
            w.u32(v);
        }
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            id: r.u32(),
            kind: r.u32(),
            width: r.u32(),
            height: r.u32(),
            pitch: r.u32(),
            x_hot: r.u32(),
            y_hot: r.u32(),
        }
    }
}

/// What [`IOCTL_WAIT_EVENT`] answers: a 16-byte header (size, kind, monitor, reserved)
/// and a 400-byte body read by kind.
#[allow(
    clippy::large_enum_variant,
    reason = "one event at a time, no allocator in no_std"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A new frame is in texture `slot` of generation `generation`, with key `number`.
    Frame {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// The texture generation this frame is in.
        generation: u32,
        /// 0, 1 or 2: the texture of the ring.
        slot: u32,
        /// Frame number in the generation, from 1; also the keyed mutex's key.
        number: u64,
        /// When Windows presented it (`QueryPerformanceCounter`).
        qpc: u64,
    },
    /// The cursor moved, changed shape, appeared or hid.
    Cursor {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// Where the cursor image's top left is, in the monitor's pixels.
        x: i32,
        /// Where the cursor image's top left is, in the monitor's pixels.
        y: i32,
        /// Whether it shows.
        visible: bool,
        /// The current shape, 0 if none yet; fetch it with [`IOCTL_CURSOR_SHAPE`]
        /// when it is new.
        shape_id: u32,
    },
    /// The monitor has a new set of textures.
    Textures {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// Counts up from 1 for each new set.
        generation: u32,
        /// The textures' `DXGI_FORMAT`.
        format: u32,
        /// The GPU the textures are on.
        adapter_luid: Luid,
        /// Their names for `OpenSharedResourceByName`, UTF-16, each zero terminated.
        names: [[u16; TEXTURE_NAME_MAX]; TEXTURE_RING],
    },
    /// The monitor is gone and will not come back.
    Gone {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// `GONE_*`.
        reason: u32,
    },
    /// The driver made the monitor again after its adapter restarted; the CCD ids may
    /// be new.
    Arrived {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// As in [`AddReply`].
        adapter_luid: Luid,
        /// As in [`AddReply`].
        target_id: u32,
    },
    /// An event kind this side does not know; skip it.
    Unknown {
        /// Its kind number.
        kind: u32,
        /// [`AddReply::monitor`].
        monitor: u32,
    },
}

impl Event {
    /// The event's `EVENT_*` number.
    #[must_use]
    pub const fn kind(&self) -> u32 {
        match *self {
            Self::Frame { .. } => EVENT_FRAME,
            Self::Cursor { .. } => EVENT_CURSOR,
            Self::Textures { .. } => EVENT_TEXTURES,
            Self::Gone { .. } => EVENT_GONE,
            Self::Arrived { .. } => EVENT_ARRIVED,
            Self::Unknown { kind, .. } => kind,
        }
    }

    /// The monitor it is about.
    #[must_use]
    pub const fn monitor(&self) -> u32 {
        match *self {
            Self::Frame { monitor, .. }
            | Self::Cursor { monitor, .. }
            | Self::Textures { monitor, .. }
            | Self::Gone { monitor, .. }
            | Self::Arrived { monitor, .. }
            | Self::Unknown { monitor, .. } => monitor,
        }
    }

    /// The body's bytes; bytes no field uses are zero.
    fn body(&self) -> [u8; EVENT_BODY] {
        let mut body = [0; EVENT_BODY];
        let mut w = Writer::new(&mut body);
        match *self {
            Self::Frame {
                generation,
                slot,
                number,
                qpc,
                ..
            } => {
                w.u32(generation);
                w.u32(slot);
                w.u64(number);
                w.u64(qpc);
            }
            Self::Cursor {
                x,
                y,
                visible,
                shape_id,
                ..
            } => {
                w.i32(x);
                w.i32(y);
                w.u32(u32::from(visible));
                w.u32(shape_id);
            }
            Self::Textures {
                generation,
                format,
                adapter_luid,
                names,
                ..
            } => {
                w.u32(generation);
                w.u32(format);
                w.bytes(&luid_bytes(adapter_luid));
                for unit in names.iter().flatten() {
                    w.u16(*unit);
                }
            }
            Self::Gone { reason, .. } => w.u32(reason),
            Self::Arrived {
                adapter_luid,
                target_id,
                ..
            } => {
                w.bytes(&luid_bytes(adapter_luid));
                w.u32(target_id);
            }
            Self::Unknown { .. } => {}
        }
        body
    }
}

impl Message for Event {
    const MIN_SIZE: usize = EVENT_HEADER + EVENT_BODY;
    const SIZE: usize = EVENT_HEADER + EVENT_BODY;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.kind());
        w.u32(self.monitor());
        // reserved
        w.u32(0);
        w.bytes(&self.body());
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        let kind = r.u32();
        let monitor = r.u32();
        let _reserved = r.u32();
        let body: [u8; EVENT_BODY] = r.array();
        let mut b = Reader::new(&body);
        match kind {
            EVENT_FRAME => Self::Frame {
                monitor,
                generation: b.u32(),
                slot: b.u32(),
                number: b.u64(),
                qpc: b.u64(),
            },
            EVENT_CURSOR => Self::Cursor {
                monitor,
                x: b.i32(),
                y: b.i32(),
                visible: b.u32() != 0,
                shape_id: b.u32(),
            },
            EVENT_TEXTURES => {
                let generation = b.u32();
                let format = b.u32();
                let adapter_luid = read_luid(&mut b);
                let mut names = [[0; TEXTURE_NAME_MAX]; TEXTURE_RING];
                for unit in names.iter_mut().flatten() {
                    *unit = b.u16();
                }
                Self::Textures {
                    monitor,
                    generation,
                    format,
                    adapter_luid,
                    names,
                }
            }
            EVENT_GONE => Self::Gone {
                monitor,
                reason: b.u32(),
            },
            EVENT_ARRIVED => Self::Arrived {
                monitor,
                adapter_luid: read_luid(&mut b),
                target_id: b.u32(),
            },
            kind => Self::Unknown { kind, monitor },
        }
    }
}

#[cfg(test)]
mod tests;
