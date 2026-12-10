//! Prostir Display, the virtual monitor driver: its device interface, calls and events.
//!
//! The program opens the driver's device interface ([`INTERFACE_GUID`]) and sends the
//! calls below with `DeviceIoControl`. A monitor lives exactly as long as the handle
//! that added it: when the handle closes (the program exits or crashes), the driver
//! removes the handle's monitors. A handle sees and removes only its own monitors.
//!
//! Frames, cursor moves and lost monitors reach the program as answers to
//! [`IOCTL_WAIT_EVENT`] calls it keeps pending, so nothing polls.

use crate::wire::{Message, Reader, Writer};
use crate::{
    FILE_ANY_ACCESS, FILE_DEVICE_UNKNOWN, FILE_READ_WRITE_ACCESS, Guid, Luid, METHOD_BUFFERED,
    METHOD_OUT_DIRECT, ctl_code,
};

/// The device interface the driver registers: `{1A0EB958-043B-4444-8D5A-593E77292490}`.
pub const INTERFACE_GUID: Guid = Guid {
    data1: 0x1A0E_B958,
    data2: 0x043B,
    data3: 0x4444,
    data4: [0x8D, 0x5A, 0x59, 0x3E, 0x77, 0x29, 0x24, 0x90],
};

/// Interface major version: the program works only with a driver of the same major
/// and otherwise asks for a driver update and runs on physical screens.
pub const INTERFACE_MAJOR: u16 = 1;
/// Interface minor version: raised when calls, flags or fields are added.
pub const INTERFACE_MINOR: u16 = 0;

/// How many textures each monitor's frames go through, in turn.
pub const TEXTURE_RING: usize = 3;

/// Longest monitor name, in ASCII characters (the EDID's name field holds 13).
pub const NAME_MAX: usize = 13;

const fn call(function: u32, method: u32, access: u32) -> u32 {
    ctl_code(FILE_DEVICE_UNKNOWN, function, method, access)
}

/// No input; answers [`VersionReply`]. Any handle may ask.
pub const IOCTL_VERSION: u32 = call(0x800, METHOD_BUFFERED, FILE_ANY_ACCESS);
/// [`AddRequest`]; answers [`AddReply`].
pub const IOCTL_ADD: u32 = call(0x801, METHOD_BUFFERED, FILE_READ_WRITE_ACCESS);
/// [`UpdateModeRequest`]; no output. The monitor keeps its place and its windows.
pub const IOCTL_UPDATE_MODE: u32 = call(0x802, METHOD_BUFFERED, FILE_READ_WRITE_ACCESS);
/// [`RemoveRequest`]; no output.
pub const IOCTL_REMOVE: u32 = call(0x803, METHOD_BUFFERED, FILE_READ_WRITE_ACCESS);
/// [`SetRenderAdapterRequest`]; no output. Which GPU draws the monitors (laptops with
/// two GPUs).
pub const IOCTL_SET_RENDER_ADAPTER: u32 = call(0x804, METHOD_BUFFERED, FILE_READ_WRITE_ACCESS);
/// No input; completes with one [`Event`] when there is one. The program keeps a few
/// pending; closing the handle cancels them.
pub const IOCTL_WAIT_EVENT: u32 = call(0x805, METHOD_BUFFERED, FILE_READ_WRITE_ACCESS);
/// [`CursorShapeRequest`]; answers [`CursorShapeReply`] followed by the shape's
/// pixels, in the caller's own buffer (`METHOD_OUT_DIRECT`).
pub const IOCTL_CURSOR_SHAPE: u32 = call(0x806, METHOD_OUT_DIRECT, FILE_READ_WRITE_ACCESS);

/// [`VersionReply::features`]: the hardware cursor, as shape and position apart from
/// the frames.
pub const FEATURE_HARDWARE_CURSOR: u64 = 1 << 0;
/// [`VersionReply::features`]: frames through shared textures ([`Event::Textures`],
/// [`Event::Frame`]).
pub const FEATURE_FRAMES: u64 = 1 << 1;
/// [`VersionReply::features`]: HDR10 monitors (IddCx 1.10 and later).
pub const FEATURE_HDR10: u64 = 1 << 2;

/// [`AddRequest::flags`]: an HDR10 monitor. Only when [`FEATURE_HDR10`] is offered.
pub const ADD_HDR10: u32 = 1 << 0;
/// [`AddRequest::flags`]: the cursor drawn into the frames instead of apart.
pub const ADD_CURSOR_IN_FRAME: u32 = 1 << 1;

/// A monitor's name as Windows shows it: printable ASCII, at most [`NAME_MAX`]
/// characters, padded with zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MonitorName([u8; 16]);

impl MonitorName {
    /// The name, if it is printable ASCII and not longer than [`NAME_MAX`].
    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        let b = name.as_bytes();
        if b.len() > NAME_MAX || !b.iter().all(|c| (0x20..0x7F).contains(c)) {
            return None;
        }
        let mut v = [0; 16];
        v[..b.len()].copy_from_slice(b);
        Some(Self(v))
    }

    /// The name's characters, without the padding.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        let len = self.0[..NAME_MAX]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(NAME_MAX);
        &self.0[..len]
    }
}

/// What the driver is and can do; the answer to [`IOCTL_VERSION`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VersionReply {
    /// [`INTERFACE_MAJOR`] of the driver.
    pub interface_major: u16,
    /// [`INTERFACE_MINOR`] of the driver.
    pub interface_minor: u16,
    /// The driver's own version: major, minor, patch.
    pub driver_version: [u16; 3],
    /// The IddCx version Windows runs, as `IddCxGetVersion` gives it (`0x1A80` is 1.10).
    pub iddcx_version: u32,
    /// The most monitors the driver offers at once (all handles together).
    pub max_monitors: u32,
    /// `FEATURE_*` bits.
    pub features: u64,
}

impl Message for VersionReply {
    const SIZE: usize = 4 + 2 + 2 + 6 + 2 + 4 + 4 + 8;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u16(self.interface_major);
        w.u16(self.interface_minor);
        for v in self.driver_version {
            w.u16(v);
        }
        w.u16(0);
        w.u32(self.iddcx_version);
        w.u32(self.max_monitors);
        w.u64(self.features);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        let interface_major = r.u16();
        let interface_minor = r.u16();
        let driver_version = [r.u16(), r.u16(), r.u16()];
        let _ = r.u16();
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
    /// Refresh rate in millihertz (60 Hz is 60 000).
    pub refresh_mhz: u32,
    /// `ADD_*` bits.
    pub flags: u32,
    /// The name Windows shows.
    pub name: MonitorName,
}

impl Message for AddRequest {
    const SIZE: usize = 4 + 5 * 4 + 16;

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
}

/// The monitor that [`IOCTL_ADD`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AddReply {
    /// The driver's number for it, used in the other calls and in events.
    pub monitor: u32,
    /// The adapter Windows shows it on, for the display configuration (CCD) calls.
    pub adapter_luid: Luid,
    /// Its target id on that adapter, for the same calls.
    pub target_id: u32,
}

impl Message for AddReply {
    const SIZE: usize = 4 + 4 + 8 + 4;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.monitor);
        w.u32(self.adapter_luid.low);
        w.i32(self.adapter_luid.high);
        w.u32(self.target_id);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            monitor: r.u32(),
            adapter_luid: Luid {
                low: r.u32(),
                high: r.i32(),
            },
            target_id: r.u32(),
        }
    }
}

/// Change a monitor's size or rate: [`IOCTL_UPDATE_MODE`].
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
    const SIZE: usize = 4 + 4 * 4;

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
}

/// Remove a monitor: [`IOCTL_REMOVE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemoveRequest {
    /// [`AddReply::monitor`].
    pub monitor: u32,
}

impl Message for RemoveRequest {
    const SIZE: usize = 4 + 4;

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
    /// The GPU's adapter LUID (the one with the better encoder).
    pub luid: Luid,
}

impl Message for SetRenderAdapterRequest {
    const SIZE: usize = 4 + 8;

    fn write_fields(&self, w: &mut Writer<'_>) {
        w.u32(self.luid.low);
        w.i32(self.luid.high);
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        Self {
            luid: Luid {
                low: r.u32(),
                high: r.i32(),
            },
        }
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
    const SIZE: usize = 4 + 4 + 4;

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
    /// IddCx's shape type: 1 monochrome, 2 colour (BGRA), 4 masked colour.
    pub kind: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels (for monochrome: twice the shape, AND mask then XOR mask).
    pub height: u32,
    /// Bytes per row of the pixels.
    pub pitch: u32,
    /// The hot spot, from the top left.
    pub x_hot: u32,
    /// The hot spot, from the top left.
    pub y_hot: u32,
}

impl Message for CursorShapeReply {
    const SIZE: usize = 4 + 7 * 4;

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

/// [`Event::Gone`]: the driver could not keep the monitor or bring it back (after
/// sleep, a GPU reset or a driver host restart). More reasons may be added.
pub const GONE_FAILED: u32 = 1;

/// Longest texture name, in UTF-16 units, the closing zero included.
pub const TEXTURE_NAME_MAX: usize = 64;

/// What [`IOCTL_WAIT_EVENT`] answers.
#[allow(
    clippy::large_enum_variant,
    reason = "one event at a time, no allocator in no_std"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A new frame is in texture `slot`; the program holds the texture's keyed mutex
    /// while it reads it. If the program holds all of them, the driver drops frames.
    Frame {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// Which texture of the ring.
        slot: u32,
        /// The frame's number, counting from 1 for each texture generation.
        number: u64,
        /// When Windows presented it (`QueryPerformanceCounter`).
        qpc: u64,
    },
    /// The cursor moved or changed; position with every event, the shape by id.
    Cursor {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// Position of the shape's top left, in the monitor's pixels.
        x: i32,
        /// Position of the shape's top left, in the monitor's pixels.
        y: i32,
        /// Whether it shows.
        visible: bool,
        /// The current shape; fetch it with [`IOCTL_CURSOR_SHAPE`] when it is new.
        shape_id: u32,
    },
    /// The monitor's textures, made anew: at the start, after a mode change, a GPU
    /// reset or a driver update (a new generation, maybe a new adapter).
    Textures {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// Counts up with each new set.
        generation: u32,
        /// The textures' `DXGI_FORMAT`.
        format: u32,
        /// The adapter they are on.
        adapter_luid: Luid,
        /// Their names for `OpenSharedResourceByName`, zero-terminated UTF-16.
        names: [[u16; TEXTURE_NAME_MAX]; TEXTURE_RING],
    },
    /// The monitor is gone and will not come back (`GONE_*`).
    Gone {
        /// [`AddReply::monitor`].
        monitor: u32,
        /// `GONE_*`.
        reason: u32,
    },
    /// An event of a newer driver that this side does not know; skip it.
    Unknown {
        /// Its kind number.
        kind: u32,
        /// [`AddReply::monitor`].
        monitor: u32,
    },
}

const EVENT_FRAME: u32 = 1;
const EVENT_CURSOR: u32 = 2;
const EVENT_TEXTURES: u32 = 3;
const EVENT_GONE: u32 = 4;

impl Event {
    fn kind_and_monitor(&self) -> (u32, u32) {
        match *self {
            Self::Frame { monitor, .. } => (EVENT_FRAME, monitor),
            Self::Cursor { monitor, .. } => (EVENT_CURSOR, monitor),
            Self::Textures { monitor, .. } => (EVENT_TEXTURES, monitor),
            Self::Gone { monitor, .. } => (EVENT_GONE, monitor),
            Self::Unknown { kind, monitor } => (kind, monitor),
        }
    }
}

impl Message for Event {
    // Kind and monitor, then room for the largest kind (Textures); each kind's fields
    // are appended to by the wire rules like any structure's.
    const SIZE: usize = 4 + 4 + 4 + 4 + 4 + 8 + TEXTURE_RING * TEXTURE_NAME_MAX * 2;

    fn write_fields(&self, w: &mut Writer<'_>) {
        let (kind, monitor) = self.kind_and_monitor();
        w.u32(kind);
        w.u32(monitor);
        let mut written = 0;
        match *self {
            Self::Frame {
                slot, number, qpc, ..
            } => {
                w.u32(slot);
                w.u64(number);
                w.u64(qpc);
                written = 4 + 8 + 8;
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
                written = 4 * 4;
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
                w.u32(adapter_luid.low);
                w.i32(adapter_luid.high);
                for name in names {
                    for unit in name {
                        w.u16(unit);
                    }
                }
                written = Self::SIZE - 12;
            }
            Self::Gone { reason, .. } => {
                w.u32(reason);
                written = 4;
            }
            Self::Unknown { .. } => {}
        }
        for _ in written..Self::SIZE - 12 {
            w.bytes(&[0]);
        }
    }

    fn read_fields(r: &mut Reader<'_>) -> Self {
        let kind = r.u32();
        let monitor = r.u32();
        match kind {
            EVENT_FRAME => Self::Frame {
                monitor,
                slot: r.u32(),
                number: r.u64(),
                qpc: r.u64(),
            },
            EVENT_CURSOR => Self::Cursor {
                monitor,
                x: r.i32(),
                y: r.i32(),
                visible: r.u32() != 0,
                shape_id: r.u32(),
            },
            EVENT_TEXTURES => {
                let generation = r.u32();
                let format = r.u32();
                let adapter_luid = Luid {
                    low: r.u32(),
                    high: r.i32(),
                };
                let mut names = [[0; TEXTURE_NAME_MAX]; TEXTURE_RING];
                for name in &mut names {
                    for unit in name.iter_mut() {
                        *unit = r.u16();
                    }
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
                reason: r.u32(),
            },
            kind => Self::Unknown { kind, monitor },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    fn round_trip<M: Message + PartialEq + core::fmt::Debug>(m: &M) {
        let mut buf = [0xAA; 1024];
        let n = m.encode(&mut buf).unwrap();
        assert_eq!(n, M::SIZE);
        assert_eq!(
            u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize,
            M::SIZE
        );
        let (back, size) = M::decode(&buf[..n]).unwrap();
        assert_eq!(&back, m);
        assert_eq!(size, M::SIZE);
    }

    #[test]
    fn every_structure_survives_the_wire() {
        round_trip(&VersionReply {
            interface_major: INTERFACE_MAJOR,
            interface_minor: INTERFACE_MINOR,
            driver_version: [0, 1, 2],
            iddcx_version: 0x1A80,
            max_monitors: 16,
            features: FEATURE_HARDWARE_CURSOR | FEATURE_FRAMES,
        });
        round_trip(&AddRequest {
            serial: 7,
            width: 2560,
            height: 1440,
            refresh_mhz: 90_000,
            flags: ADD_CURSOR_IN_FRAME,
            name: MonitorName::new("Prostir-3").unwrap(),
        });
        round_trip(&AddReply {
            monitor: 2,
            adapter_luid: Luid {
                low: 0x1234,
                high: -1,
            },
            target_id: 257,
        });
        round_trip(&UpdateModeRequest {
            monitor: 2,
            width: 3840,
            height: 2160,
            refresh_mhz: 72_000,
        });
        round_trip(&RemoveRequest { monitor: 2 });
        round_trip(&SetRenderAdapterRequest {
            luid: Luid { low: 9, high: 0 },
        });
        round_trip(&CursorShapeRequest { monitor: 1, id: 4 });
        round_trip(&CursorShapeReply {
            id: 4,
            kind: 2,
            width: 32,
            height: 32,
            pitch: 128,
            x_hot: 1,
            y_hot: 2,
        });
    }

    #[test]
    fn every_event_survives_the_wire() {
        let mut names = [[0; TEXTURE_NAME_MAX]; TEXTURE_RING];
        for (i, name) in names.iter_mut().enumerate() {
            for (unit, c) in name.iter_mut().zip("Prostir-0".encode_utf16()) {
                *unit = c;
            }
            name[8] = u16::from(b'0') + u16::try_from(i).unwrap();
        }
        for e in [
            Event::Frame {
                monitor: 1,
                slot: 2,
                number: 3,
                qpc: 4,
            },
            Event::Cursor {
                monitor: 1,
                x: -5,
                y: 6,
                visible: true,
                shape_id: 7,
            },
            Event::Textures {
                monitor: 1,
                generation: 2,
                format: 87,
                adapter_luid: Luid { low: 3, high: 4 },
                names,
            },
            Event::Gone {
                monitor: 1,
                reason: GONE_FAILED,
            },
            Event::Unknown {
                kind: 99,
                monitor: 1,
            },
        ] {
            round_trip(&e);
        }
    }

    #[test]
    fn an_older_sender_reads_as_zeros_past_its_size() {
        // An AddRequest from a version that had no flags and no name: 4 + 4 * 4 bytes.
        let mut buf = [0; 64];
        AddRequest {
            serial: 7,
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            flags: 3,
            name: MonitorName::new("x").unwrap(),
        }
        .encode(&mut buf)
        .unwrap();
        buf[..4].copy_from_slice(&20u32.to_le_bytes());
        let (old, size) = AddRequest::decode(&buf[..20]).unwrap();
        assert_eq!(size, 20);
        assert_eq!(old.refresh_mhz, 60_000);
        assert_eq!(old.flags, 0);
        assert_eq!(old.name, MonitorName::default());
    }

    #[test]
    fn a_newer_sender_has_its_extra_fields_skipped() {
        let mut buf = [0; 64];
        RemoveRequest { monitor: 5 }.encode(&mut buf).unwrap();
        // A later RemoveRequest with a field appended.
        buf[..4].copy_from_slice(&12u32.to_le_bytes());
        buf[8..12].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let (r, size) = RemoveRequest::decode(&buf[..12]).unwrap();
        assert_eq!(r, RemoveRequest { monitor: 5 });
        assert_eq!(size, 12);
    }

    #[test]
    fn bad_bytes_are_refused() {
        assert_eq!(RemoveRequest::decode(&[8, 0]), Err(Error::TooShort));
        assert_eq!(RemoveRequest::decode(&[3, 0, 0, 0]), Err(Error::BadSize));
        assert_eq!(
            RemoveRequest::decode(&[16, 0, 0, 0, 1, 0, 0, 0]),
            Err(Error::TooShort)
        );
        let mut small = [0; 7];
        assert_eq!(
            RemoveRequest { monitor: 1 }.encode(&mut small),
            Err(Error::BufferTooSmall { needed: 8 })
        );
    }

    #[test]
    fn names_are_short_printable_ascii() {
        assert_eq!(
            MonitorName::new("Prostir-10").unwrap().as_bytes(),
            b"Prostir-10"
        );
        assert_eq!(
            MonitorName::new("Thirteen-char").unwrap().as_bytes(),
            b"Thirteen-char"
        );
        assert!(MonitorName::new("Fourteen-chars").is_none());
        assert!(MonitorName::new("Простір").is_none());
        assert!(MonitorName::new("tab\there").is_none());
    }

    #[test]
    fn calls_have_distinct_codes() {
        let codes = [
            IOCTL_VERSION,
            IOCTL_ADD,
            IOCTL_UPDATE_MODE,
            IOCTL_REMOVE,
            IOCTL_SET_RENDER_ADAPTER,
            IOCTL_WAIT_EVENT,
            IOCTL_CURSOR_SHAPE,
        ];
        for (i, a) in codes.iter().enumerate() {
            for b in &codes[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(IOCTL_VERSION, 0x0022_2000);
    }
}
