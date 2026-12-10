//! Reading and writing structures by the wire rules (see the crate's documentation).

use core::fmt;

/// Why bytes could not be read or written as a structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Fewer bytes than the size field says, or not even a size field.
    TooShort,
    /// A size smaller than the size field itself.
    BadSize,
    /// The output buffer cannot hold the structure; `needed` bytes would.
    BufferTooSmall {
        /// Bytes the structure takes.
        needed: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("fewer bytes than the structure's size"),
            Self::BadSize => f.write_str("a size smaller than the size field"),
            Self::BufferTooSmall { needed } => write!(f, "the buffer needs {needed} bytes"),
        }
    }
}

/// Bytes of the size field that starts every structure.
const SIZE_FIELD: usize = 4;

/// A structure of the interface.
pub trait Message: Sized {
    /// Bytes this version of the structure takes, the size field included.
    const SIZE: usize;

    /// Writes the fields after the size field, in order.
    fn write_fields(&self, w: &mut Writer<'_>);

    /// Reads the fields after the size field, in order; a field the sender did not
    /// send reads as zero.
    fn read_fields(r: &mut Reader<'_>) -> Self;

    /// Writes the structure at the start of `out` and says how many bytes it took.
    ///
    /// # Errors
    ///
    /// [`Error::BufferTooSmall`] when `out` is shorter than [`Message::SIZE`].
    fn encode(&self, out: &mut [u8]) -> Result<usize, Error> {
        let Some(out) = out.get_mut(..Self::SIZE) else {
            return Err(Error::BufferTooSmall { needed: Self::SIZE });
        };
        let mut w = Writer { out, at: 0 };
        // A structure takes a few hundred bytes at most.
        w.u32(Self::SIZE as u32);
        self.write_fields(&mut w);
        debug_assert_eq!(w.at, Self::SIZE, "SIZE and the fields written differ");
        Ok(Self::SIZE)
    }

    /// Reads a structure from the start of `bytes` by the wire rules, and says how many
    /// bytes the sender's structure took (its size field), so whatever follows it can
    /// be found.
    ///
    /// # Errors
    ///
    /// [`Error::TooShort`] or [`Error::BadSize`] when the bytes are not a structure.
    fn decode(bytes: &[u8]) -> Result<(Self, usize), Error> {
        let head = bytes.get(..SIZE_FIELD).ok_or(Error::TooShort)?;
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if size < SIZE_FIELD {
            return Err(Error::BadSize);
        }
        let sent = bytes.get(SIZE_FIELD..size).ok_or(Error::TooShort)?;
        let known = &sent[..sent.len().min(Self::SIZE - SIZE_FIELD)];
        let mut r = Reader {
            bytes: known,
            at: 0,
        };
        Ok((Self::read_fields(&mut r), size))
    }
}

/// Writes fields one after another.
pub struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    /// Writes raw bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        self.out[self.at..self.at + b.len()].copy_from_slice(b);
        self.at += b.len();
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

impl Reader<'_> {
    /// Reads `N` raw bytes.
    pub fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut v = [0; N];
        let start = self.at.min(self.bytes.len());
        let end = (self.at + N).min(self.bytes.len());
        v[..end - start].copy_from_slice(&self.bytes[start..end]);
        self.at += N;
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
