//! The control interface between the Prostir program and Prostir's Windows drivers:
//! device interface GUIDs, IOCTL codes and the structures that go through them.
//!
//! Both sides compile this crate, so they cannot drift apart. It has no `std` and no
//! Windows calls: it builds and is tested on any OS.
//!
//! # Wire rules
//!
//! INTERFACE.md, section 3, is the reference. Every structure is little-endian and
//! starts with its own size in bytes (a `u32`, the size field included). Fields are
//! only ever appended. A reader refuses a structure whose size is below its 1.0 size or
//! beyond the bytes it was given, takes the fields it knows that the size covers and
//! reads the rest as zero. A writer of an answer needs a buffer of at least the 1.0
//! size and writes whole fields only. A change that cannot follow these rules is a new
//! interface major version.

#![no_std]

pub mod display;
mod wire;

pub use wire::{Error, Message, Reader, Writer};

/// An error the driver completes a call with (INTERFACE.md, section 10): its
/// `NTSTATUS` for the driver, and the Win32 error the program sees for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    /// Malformed input: a wrong `size`, a value out of range, a bad name.
    InvalidParameter,
    /// The output buffer is shorter than the answer's 1.0 size.
    BufferTooSmall,
    /// An unknown call code.
    InvalidDeviceRequest,
    /// No successful `VERSION` of the same major on this handle.
    InvalidDeviceState,
    /// An unknown flag, or a feature not offered.
    NotSupported,
    /// A monitor id this handle does not own, or a cursor shape id that is not current.
    NotFound,
    /// The serial number is in use.
    ObjectNameCollision,
    /// Too many monitors, pending `WAIT_EVENT` or handles; on a handle of minor 0, also
    /// an event space full.
    QuotaExceeded,
    /// The caller is not the handle's user and session, or that session is not the
    /// console session.
    AccessDenied,
    /// The adapter is not started.
    DeviceNotReady,
    /// A pending `WAIT_EVENT` ended because the handle closed.
    Cancelled,
    /// Windows refused the monitor.
    Unsuccessful,
    /// `ADD` on a handle of minor 1 or newer whose event space is full of events the
    /// program has not read: read them, then try again (interface 1.1).
    Retry,
}

impl Status {
    /// Every status, in the order of INTERFACE.md's table.
    pub const ALL: [Self; 13] = [
        Self::InvalidParameter,
        Self::BufferTooSmall,
        Self::InvalidDeviceRequest,
        Self::InvalidDeviceState,
        Self::NotSupported,
        Self::NotFound,
        Self::ObjectNameCollision,
        Self::QuotaExceeded,
        Self::AccessDenied,
        Self::DeviceNotReady,
        Self::Cancelled,
        Self::Unsuccessful,
        Self::Retry,
    ];

    /// The `NTSTATUS` the driver completes the call with (`STATUS_*` of `ntstatus.h`).
    #[must_use]
    #[allow(
        clippy::cast_possible_wrap,
        reason = "NTSTATUS is a LONG; errors have the top bit set"
    )]
    pub const fn ntstatus(self) -> i32 {
        (match self {
            Self::InvalidParameter => 0xC000_000D_u32,
            Self::BufferTooSmall => 0xC000_0023,
            Self::InvalidDeviceRequest => 0xC000_0010,
            Self::InvalidDeviceState => 0xC000_0184,
            Self::NotSupported => 0xC000_00BB,
            Self::NotFound => 0xC000_0225,
            Self::ObjectNameCollision => 0xC000_0035,
            Self::QuotaExceeded => 0xC000_0044,
            Self::AccessDenied => 0xC000_0022,
            Self::DeviceNotReady => 0xC000_00A3,
            Self::Cancelled => 0xC000_0120,
            Self::Unsuccessful => 0xC000_0001,
            Self::Retry => 0xC000_022D,
        }) as i32
    }

    /// The Win32 error the program gets from `DeviceIoControl` or
    /// `GetOverlappedResult` for it.
    #[must_use]
    pub const fn win32_error(self) -> u32 {
        match self {
            Self::InvalidParameter => 87,
            Self::BufferTooSmall => 122,
            Self::InvalidDeviceRequest => 1,
            Self::InvalidDeviceState => 22,
            Self::NotSupported => 50,
            Self::NotFound => 1168,
            Self::ObjectNameCollision => 183,
            Self::QuotaExceeded => 1816,
            Self::AccessDenied => 5,
            Self::DeviceNotReady => 21,
            Self::Cancelled => 995,
            Self::Unsuccessful => 31,
            Self::Retry => 1237,
        }
    }

    /// The status of a Win32 error, if it is one of the interface's. Any other error
    /// means the handle is lost (INTERFACE.md, section 10).
    #[must_use]
    pub fn from_win32_error(error: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.win32_error() == error)
    }
}

/// A GUID, laid out as Windows lays it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid {
    /// The first 8 hex digits.
    pub data1: u32,
    /// The next 4.
    pub data2: u16,
    /// The next 4.
    pub data3: u16,
    /// The last 16, as bytes.
    pub data4: [u8; 8],
}

/// A locally unique identifier, here always a graphics adapter's (`LUID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Luid {
    /// `LowPart`.
    pub low: u32,
    /// `HighPart`.
    pub high: i32,
}

/// `METHOD_BUFFERED`: input and output copied through one system buffer.
pub const METHOD_BUFFERED: u32 = 0;
/// `FILE_ANY_ACCESS`: any open handle may send the call.
pub const FILE_ANY_ACCESS: u32 = 0;
/// `FILE_READ_DATA | FILE_WRITE_DATA`: only a handle opened for reading and writing.
pub const FILE_READ_WRITE_ACCESS: u32 = 0x1 | 0x2;
/// `FILE_DEVICE_UNKNOWN`, the device type of drivers that fit no other.
pub const FILE_DEVICE_UNKNOWN: u32 = 0x22;

/// An IOCTL code as Windows' `CTL_CODE` macro builds it.
#[must_use]
pub const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctl_code_matches_windows() {
        // CTL_CODE(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS)
        assert_eq!(
            ctl_code(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS),
            0x0022_2000
        );
        // ... FILE_READ_DATA | FILE_WRITE_DATA
        assert_eq!(
            ctl_code(
                FILE_DEVICE_UNKNOWN,
                0x806,
                METHOD_BUFFERED,
                FILE_READ_WRITE_ACCESS
            ),
            0x0022_E018
        );
    }

    #[test]
    fn statuses_match_interface_md() {
        // INTERFACE.md, section 10: the Win32 error of each status.
        let win32 = [87, 122, 1, 22, 50, 1168, 183, 1816, 5, 21, 995, 31, 1237];
        for (status, error) in Status::ALL.into_iter().zip(win32) {
            assert_eq!(status.win32_error(), error, "{status:?}");
            assert_eq!(Status::from_win32_error(error), Some(status));
            // Every one is an NTSTATUS error: severity bits 11.
            assert_eq!(status.ntstatus() as u32 >> 30, 0b11, "{status:?}");
        }
        assert_eq!(Status::from_win32_error(0), None);
        for (i, a) in Status::ALL.iter().enumerate() {
            for b in &Status::ALL[i + 1..] {
                assert_ne!(a.ntstatus(), b.ntstatus());
            }
        }
    }
}
