//! The control interface between the Prostir program and Prostir's Windows drivers:
//! device interface GUIDs, IOCTL codes and the structures that go through them.
//!
//! Both sides compile this crate, so they cannot drift apart. It has no `std` and no
//! Windows calls: it builds and is tested on any OS.
//!
//! # Wire rules
//!
//! Every structure is little-endian and starts with its own size in bytes (a `u32`,
//! the size field included). Fields are only ever appended. A reader takes the fields
//! it knows that the sender's size covers and fills the rest with zeros, so an older
//! and a newer side understand each other (the same rule as Prostir's protocol). New
//! calls and flags are added beside the old ones; a change that cannot follow these
//! rules is a new interface major version.

#![no_std]

pub mod display;
mod wire;

pub use wire::{Error, Message, Reader, Writer};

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
/// `METHOD_OUT_DIRECT`: the output buffer is the caller's memory, mapped (large data).
pub const METHOD_OUT_DIRECT: u32 = 2;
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
        // ... FILE_READ_DATA | FILE_WRITE_DATA, METHOD_OUT_DIRECT
        assert_eq!(
            ctl_code(
                FILE_DEVICE_UNKNOWN,
                0x806,
                METHOD_OUT_DIRECT,
                FILE_READ_WRITE_ACCESS
            ),
            0x0022_E01A
        );
    }
}
