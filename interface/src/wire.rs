//! Reading and writing structures by the wire rules (INTERFACE.md, section 3).
//!
//! The driver runs this code inside its callbacks, so nothing here panics: every slice
//! is taken with `get`, and arithmetic cannot overflow for any input.

use core::fmt;

use crate::Status;

/// Why bytes could not be read or written as a structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Fewer bytes than the size field says, or not even a size field.
    TooShort,
    /// A size smaller than the structure's 1.0 size.
    BadSize,
    /// The output buffer is shorter than the structure's 1.0 size; `needed` bytes
    /// would do.
    BufferTooSmall {
        /// The structure's 1.0 size.
        needed: usize,
    },
}

impl Error {
    /// The status a call fails with for it: malformed input is
    /// [`Status::InvalidParameter`], a short output buffer [`Status::BufferTooSmall`].
    #[must_use]
    pub const fn status(self) -> Status {
        match self {
            Self::TooShort | Self::BadSize => Status::InvalidParameter,
            Self::BufferTooSmall { .. } => Status::BufferTooSmall,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("fewer bytes than the structure's size"),
            Self::BadSize => f.write_str("a size smaller than the structure's 1.0 size"),
            Self::BufferTooSmall { needed } => write!(f, "the buffer needs {needed} bytes"),
        }
    }
}

/// Bytes of the size field that starts every structure.
const SIZE_FIELD: usize = 4;

/// A structure of the interface.
pub trait Message: Sized {
    /// The structure's 1.0 size: the least a reader accepts and the least output
    /// buffer a writer needs. It never changes.
    const MIN_SIZE: usize;

    /// Bytes this version of the structure takes, the size field included.
    const SIZE: usize;

    /// Writes the fields after the size field, in order, one [`Writer`] call per
    /// field.
    fn write_fields(&self, w: &mut Writer<'_>);

    /// Reads the fields after the size field, in order; a field the sender did not
    /// send reads as zero.
    fn read_fields(r: &mut Reader<'_>) -> Self;

    /// Checks the rules a request must meet on its own (INTERFACE.md, section 5):
    /// ranges, names, flags. What depends on the driver's state (monitors, features,
    /// the session) is checked by the driver.
    ///
    /// # Errors
    ///
    /// The status the call is refused with.
    fn validate(&self) -> Result<(), Status> {
        Ok(())
    }

    /// Writes the structure at the start of `out` and says how many bytes it took:
    /// the fields that fit whole, in order, with the size field set to that count.
    ///
    /// # Errors
    ///
    /// [`Error::BufferTooSmall`] when `out` is shorter than [`Message::MIN_SIZE`].
    fn encode(&self, out: &mut [u8]) -> Result<usize, Error> {
        if out.len() < Self::MIN_SIZE {
            return Err(Error::BufferTooSmall {
                needed: Self::MIN_SIZE,
            });
        }
        let len = out.len().min(Self::SIZE);
        let Some(out) = out.get_mut(..len) else {
            return Err(Error::BufferTooSmall {
                needed: Self::MIN_SIZE,
            });
        };
        let mut w = Writer {
            out,
            at: SIZE_FIELD,
            full: false,
        };
        self.write_fields(&mut w);
        let written = w.at;
        // A structure takes a few hundred bytes at most.
        let size = u32::try_from(written).unwrap_or(u32::MAX).to_le_bytes();
        if let Some(head) = w.out.get_mut(..SIZE_FIELD) {
            head.copy_from_slice(&size);
        }
        Ok(written)
    }

    /// Reads a structure from the start of `bytes` by the wire rules, and says how many
    /// bytes the sender's structure took (its size field), so whatever follows it can
    /// be found.
    ///
    /// # Errors
    ///
    /// [`Error::TooShort`] when `bytes` hold no size field or fewer bytes than it says,
    /// [`Error::BadSize`] when the size is below [`Message::MIN_SIZE`].
    fn decode(bytes: &[u8]) -> Result<(Self, usize), Error> {
        let head = bytes.first_chunk::<SIZE_FIELD>().ok_or(Error::TooShort)?;
        let size = usize::try_from(u32::from_le_bytes(*head)).map_err(|_| Error::TooShort)?;
        if size < Self::MIN_SIZE {
            return Err(Error::BadSize);
        }
        let sent = bytes.get(SIZE_FIELD..size).ok_or(Error::TooShort)?;
        let known = sent
            .get(..sent.len().min(Self::SIZE.saturating_sub(SIZE_FIELD)))
            .unwrap_or(sent);
        let mut r = Reader {
            bytes: known,
            at: 0,
        };
        Ok((Self::read_fields(&mut r), size))
    }
}

/// Writes fields one after another. A field that does not fit whole is not written,
/// and neither is any after it.
pub struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
    full: bool,
}

impl<'a> Writer<'a> {
    /// A writer into `out`, for a part of a structure (an event's body).
    pub(crate) const fn new(out: &'a mut [u8]) -> Self {
        Self {
            out,
            at: 0,
            full: false,
        }
    }

    /// Writes one field's bytes, if they all fit.
    pub fn bytes(&mut self, b: &[u8]) {
        if self.full {
            return;
        }
        let end = self.at.saturating_add(b.len());
        match self.out.get_mut(self.at..end) {
            Some(to) => {
                to.copy_from_slice(b);
                self.at = end;
            }
            None => self.full = true,
        }
    }

    /// Writes a `u16`.
    pub fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }

    /// Writes a `u32`.
    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    /// Writes an `i32`.
    pub fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }

    /// Writes a `u64`.
    pub fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
}

/// Reads fields one after another; past the bytes sent, everything reads as zero.
pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// A reader of `bytes`, for a part of a structure (an event's body).
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    /// Reads `N` raw bytes as one field. A field the bytes do not hold whole (the
    /// sender's size ends before it, or inside it) reads as zero.
    pub fn array<const N: usize>(&mut self) -> [u8; N] {
        let end = self.at.saturating_add(N);
        let v = self
            .bytes
            .get(self.at..end)
            .and_then(|b| b.first_chunk::<N>())
            .copied()
            .unwrap_or([0; N]);
        self.at = end;
        v
    }

    /// Reads a `u16`.
    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.array())
    }

    /// Reads a `u32`.
    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.array())
    }

    /// Reads an `i32`.
    pub fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.array())
    }

    /// Reads a `u64`.
    pub fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.array())
    }
}
