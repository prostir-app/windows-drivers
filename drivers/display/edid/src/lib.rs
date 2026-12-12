//! The EDID that Prostir Display gives each virtual monitor: who made it, which one it
//! is (the serial number, from the program's screen id, so Windows remembers each
//! monitor's place and scale) and its one mode.
//!
//! The timing is VESA CVT 1.2 reduced blanking version 2 (CVT-RB v2), with the pixel
//! clock rounded down to the EDID's 10 kHz step. A mode that a detailed timing of the
//! base block cannot hold (wider or taller than 4095 pixels, a pixel clock above
//! 655.35 MHz, or a vertical front porch above 63 lines, which high refresh rates
//! need) goes into a DisplayID 1.3 extension block as its preferred timing; the base
//! block then carries 1920 x 1080 at 60 Hz for readers that know no DisplayID.
//!
//! Pure Rust without `std`: built and tested on any OS.

#![no_std]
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

/// The manufacturer code, three letters (EDID's PNP ID): `PSR`, from ProStiR.
///
/// The UEFI Forum stopped issuing three-letter PNP IDs at the end of 2024, so this
/// code is one that is in no registry: `PSR` is not in the official UEFI PNP ID list
/// (checked on 2026-12-10 against uefi.org's export, whose last entry is from
/// 2025-01-28), and as no new ones are issued, no company will get it. Windows shows
/// the monitors as `DISPLAY\PSR0001`, and the uninstaller finds their hidden device
/// nodes by it.
pub const MANUFACTURER: [u8; 3] = *b"PSR";

/// The product code, the same for every Prostir monitor (`0001` after the
/// manufacturer code in Windows' hardware id).
pub const PRODUCT_CODE: u16 = 0x0001;

/// Year of manufacture written into the EDID.
const YEAR: u16 = 2026;

/// Longest monitor name, in ASCII characters.
pub const NAME_MAX: usize = 13;

/// A monitor's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz (60 Hz is 60 000).
    pub refresh_mhz: u32,
}

/// Why no EDID could be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// A width, height or refresh rate of zero.
    EmptyMode,
    /// A mode no timing can describe (over 65 536 pixels, a pixel clock over
    /// 167 GHz, or a refresh rate over 2 kHz).
    TooLarge,
    /// A name longer than [`NAME_MAX`] or not printable ASCII.
    BadName,
}

// CVT-RB v2 (VESA CVT 1.2). Nothing here comes from version 1.

/// Horizontal front porch, in pixels.
const H_FRONT: u32 = 8;
/// Horizontal sync, in pixels.
const H_SYNC: u32 = 32;
/// Horizontal blanking, in pixels: front porch, sync and a back porch of 40.
const H_BLANK: u32 = 80;
/// Vertical sync, in lines.
const V_SYNC: u32 = 8;
/// Vertical back porch, in lines.
const V_BACK: u32 = 6;
/// The least vertical front porch, in lines; it takes the rest of the blanking.
const V_FRONT_MIN: u32 = 1;
/// Vertical blanking lasts at least this long (`RB_MIN_V_BLANK`, 460 us).
const MIN_V_BLANK_NS: u64 = 460_000;

/// A mode's full timing: what a display cable would carry. A virtual monitor has no
/// cable, but the EDID needs a consistent timing, and Windows takes the refresh rate
/// from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Visible pixels per line.
    pub h_active: u32,
    /// Pixels between the visible part and sync.
    pub h_front: u32,
    /// Sync pulse width in pixels.
    pub h_sync: u32,
    /// All pixels of a line that are not visible.
    pub h_blank: u32,
    /// Visible lines.
    pub v_active: u32,
    /// Lines between the visible part and sync.
    pub v_front: u32,
    /// Sync pulse width in lines.
    pub v_sync: u32,
    /// All lines of a frame that are not visible.
    pub v_blank: u32,
    /// Pixel clock in units of 10 kHz, as EDID and DisplayID count it.
    pub clock_10khz: u32,
}

impl Timing {
    /// The timing for a mode, or why there is none.
    ///
    /// # Errors
    ///
    /// [`Error::EmptyMode`] or [`Error::TooLarge`].
    pub fn for_mode(mode: Mode) -> Result<Self, Error> {
        if mode.width == 0 || mode.height == 0 || mode.refresh_mhz == 0 {
            return Err(Error::EmptyMode);
        }
        let rate = u128::from(mode.refresh_mhz);
        let lines = u128::from(mode.height);
        // CVT-RB v2: H_PERIOD = (1 / rate - RB_MIN_V_BLANK) / lines, and
        // VBI_LINES = floor(RB_MIN_V_BLANK / H_PERIOD) + 1. With f the part of a frame
        // that RB_MIN_V_BLANK takes (MIN_V_BLANK_NS * rate / 1e12, rate in mHz), that
        // is floor(f * lines / (1 - f)) + 1, here in integers.
        let per_frame = u128::from(MIN_V_BLANK_NS)
            .checked_mul(rate)
            .ok_or(Error::TooLarge)?;
        let den = 1_000_000_000_000u128
            .checked_sub(per_frame)
            .filter(|&d| d > 0)
            .ok_or(Error::TooLarge)?;
        let v_blank = per_frame
            .checked_mul(lines)
            .and_then(|n| n.checked_div(den))
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::TooLarge)?
            .max(u128::from(V_FRONT_MIN + V_SYNC + V_BACK));
        let v_blank = u32::try_from(v_blank).map_err(|_| Error::TooLarge)?;
        let h_total = u128::from(mode.width)
            .checked_add(u128::from(H_BLANK))
            .ok_or(Error::TooLarge)?;
        let v_total = lines
            .checked_add(u128::from(v_blank))
            .ok_or(Error::TooLarge)?;
        // Hz = h_total * v_total * rate / 1000; in 10 kHz units, rounded down.
        let clock = h_total
            .checked_mul(v_total)
            .and_then(|n| n.checked_mul(rate))
            .map(|n| n / 10_000_000)
            .ok_or(Error::TooLarge)?;
        Ok(Self {
            h_active: mode.width,
            h_front: H_FRONT,
            h_sync: H_SYNC,
            h_blank: H_BLANK,
            v_active: mode.height,
            v_front: v_blank.saturating_sub(V_SYNC + V_BACK),
            v_sync: V_SYNC,
            v_blank,
            clock_10khz: u32::try_from(clock.max(1)).map_err(|_| Error::TooLarge)?,
        })
    }

    /// The 18-byte detailed timing descriptor of the base block, if the timing fits.
    fn detailed_timing(&self) -> Option<[u8; 18]> {
        let fits = self.h_active <= 0xFFF
            && self.v_active <= 0xFFF
            && self.h_blank <= 0xFFF
            && self.v_blank <= 0xFFF
            && self.h_front <= 0x3FF
            && self.h_sync <= 0x3FF
            && self.v_front <= 0x3F
            && self.v_sync <= 0x3F
            && self.clock_10khz <= 0xFFFF;
        if !fits {
            return None;
        }
        let lo = |v: u32| (v & 0xFF) as u8;
        let hi4 = |v: u32| ((v >> 8) & 0xF) as u8;
        let mut d = [0; 18];
        d[0..2].copy_from_slice(&(self.clock_10khz as u16).to_le_bytes());
        d[2] = lo(self.h_active);
        d[3] = lo(self.h_blank);
        d[4] = (hi4(self.h_active) << 4) | hi4(self.h_blank);
        d[5] = lo(self.v_active);
        d[6] = lo(self.v_blank);
        d[7] = (hi4(self.v_active) << 4) | hi4(self.v_blank);
        d[8] = lo(self.h_front);
        d[9] = lo(self.h_sync);
        d[10] = (((self.v_front & 0xF) as u8) << 4) | (self.v_sync & 0xF) as u8;
        d[11] = ((((self.h_front >> 8) & 3) as u8) << 6)
            | ((((self.h_sync >> 8) & 3) as u8) << 4)
            | ((((self.v_front >> 4) & 3) as u8) << 2)
            | (((self.v_sync >> 4) & 3) as u8);
        // Image size unknown (0 mm), no borders; digital separate sync, horizontal
        // positive and vertical negative, which marks reduced blanking in CVT.
        d[17] = 0x1A;
        Some(d)
    }

    /// The 20-byte DisplayID 1.3 type I timing, marked preferred, if the timing fits.
    fn displayid_timing(&self) -> Option<[u8; 20]> {
        let field = |v: u32| u16::try_from(v.checked_sub(1)?).ok();
        let clock = self.clock_10khz.checked_sub(1).filter(|&c| c < 1 << 24)?;
        // Bit 15 of a sync offset: positive polarity (horizontal only, as above).
        let positive = 0x8000;
        let mut d = [0; 20];
        d[0..3].copy_from_slice(&clock.to_le_bytes()[..3]);
        // Preferred; aspect ratio not given (worked out from the size).
        d[3] = 0x88;
        let fields = [
            field(self.h_active)?,
            field(self.h_blank)?,
            field(self.h_front).filter(|&v| v < positive)? | positive,
            field(self.h_sync)?,
            field(self.v_active)?,
            field(self.v_blank)?,
            field(self.v_front).filter(|&v| v < positive)?,
            field(self.v_sync)?,
        ];
        for (out, f) in d[4..].as_chunks_mut::<2>().0.iter_mut().zip(fields) {
            *out = f.to_le_bytes();
        }
        Some(d)
    }
}

/// An EDID: the base block and at most one extension block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edid {
    bytes: [u8; 256],
    blocks: usize,
}

impl Edid {
    /// The EDID's bytes, 128 or 256.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes
            .get(..self.blocks.saturating_mul(128))
            .unwrap_or(&self.bytes)
    }
}

/// The EDID of one monitor: `serial` is the program's screen id, `name` what Windows
/// shows (printable ASCII, up to [`NAME_MAX`] characters).
///
/// # Errors
///
/// [`Error::BadName`], or an error of [`Timing::for_mode`].
pub fn build(serial: u32, name: &[u8], mode: Mode) -> Result<Edid, Error> {
    if name.len() > NAME_MAX || !name.iter().all(|c| (0x20..0x7F).contains(c)) {
        return Err(Error::BadName);
    }
    let timing = Timing::for_mode(mode)?;
    let mut bytes = [0; 256];
    let (dtd, blocks) = if let Some(dtd) = timing.detailed_timing() {
        (dtd, 1_usize)
    } else {
        let extension = displayid_block(&timing).ok_or(Error::TooLarge)?;
        bytes[128..].copy_from_slice(&extension);
        let fallback = Timing::for_mode(Mode {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
        })?;
        (fallback.detailed_timing().ok_or(Error::TooLarge)?, 2)
    };
    bytes[..128].copy_from_slice(&base_block(serial, name, dtd, blocks.saturating_sub(1)));
    Ok(Edid { bytes, blocks })
}

/// The 2-byte manufacturer id: three letters of 5 bits each ('A' is 1), big-endian.
#[must_use]
pub const fn manufacturer_id(code: [u8; 3]) -> [u8; 2] {
    let v = ((code[0].wrapping_sub(b'@') as u16) << 10)
        | ((code[1].wrapping_sub(b'@') as u16) << 5)
        | (code[2].wrapping_sub(b'@') as u16);
    v.to_be_bytes()
}

/// sRGB primaries and white point as EDID's 10-bit fractions (value / 1024):
/// red x, red y, green x, green y, blue x, blue y, white x, white y.
const SRGB: [u16; 8] = [655, 338, 307, 614, 154, 61, 320, 337];

fn chromaticity(c: [u16; 8]) -> [u8; 10] {
    let low = |i: usize| c.get(i).map_or(0, |v| (v & 3) as u8);
    let mut b = [0; 10];
    b[0] = (low(0) << 6) | (low(1) << 4) | (low(2) << 2) | low(3);
    b[1] = (low(4) << 6) | (low(5) << 4) | (low(6) << 2) | low(7);
    for (out, v) in b[2..].iter_mut().zip(c) {
        *out = (v >> 2) as u8;
    }
    b
}

/// An 18-byte display descriptor holding text (`tag` 0xFC name, 0xFF serial).
fn text_descriptor(tag: u8, text: &[u8]) -> [u8; 18] {
    let mut d = [0x20; 18];
    d[..5].copy_from_slice(&[0, 0, 0, tag, 0]);
    let body = &mut d[5..];
    for (out, &c) in body.iter_mut().zip(text) {
        *out = c;
    }
    // A text shorter than the 13 bytes ends with a line feed.
    if let Some(end) = body.get_mut(text.len()) {
        *end = 0x0A;
    }
    d
}

fn decimal(mut n: u32, out: &mut [u8; 10]) -> &[u8] {
    // From the last byte back; ten digits hold any u32.
    let mut at = out.len();
    for slot in out.iter_mut().rev() {
        *slot = b'0'.wrapping_add((n % 10) as u8);
        at = at.saturating_sub(1);
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.get(at..).unwrap_or_default()
}

fn checksum(block: &mut [u8]) {
    if let Some((last, body)) = block.split_last_mut() {
        let sum = body.iter().fold(0u8, |s, &b| s.wrapping_add(b));
        *last = 0u8.wrapping_sub(sum);
    }
}

fn base_block(serial: u32, name: &[u8], dtd: [u8; 18], extensions: usize) -> [u8; 128] {
    let mut b = [0; 128];
    b[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    b[8..10].copy_from_slice(&manufacturer_id(MANUFACTURER));
    b[10..12].copy_from_slice(&PRODUCT_CODE.to_le_bytes());
    b[12..16].copy_from_slice(&serial.to_le_bytes());
    // Week unknown; the year counts from 1990.
    b[17] = (YEAR - 1990) as u8;
    // EDID 1.4.
    b[18] = 1;
    b[19] = 4;
    // Digital input, 8 bits per colour; size unknown (0 cm); gamma 2.2.
    b[20] = 0xA0;
    b[23] = 120;
    // sRGB is the default colour space; the first timing is the native one.
    b[24] = 0x06;
    b[25..35].copy_from_slice(&chromaticity(SRGB));
    // No established timings; the eight standard timings unused.
    for t in b[38..54].chunks_mut(2) {
        t.copy_from_slice(&[0x01, 0x01]);
    }
    b[54..72].copy_from_slice(&dtd);
    b[72..90].copy_from_slice(&text_descriptor(0xFC, name));
    b[90..108].copy_from_slice(&text_descriptor(0xFF, decimal(serial, &mut [0; 10])));
    // Dummy descriptor.
    b[108..126].copy_from_slice(&[0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    b[126] = extensions as u8;
    checksum(&mut b);
    b
}

/// A DisplayID 1.3 extension block with the timing as its one, preferred timing.
fn displayid_block(timing: &Timing) -> Option<[u8; 128]> {
    let descriptor = timing.displayid_timing()?;
    let mut b = [0; 128];
    // EDID extension tag for DisplayID.
    b[0] = 0x70;
    // Section: version 1.3, 23 bytes of data blocks, product type 0, no extensions.
    b[1..5].copy_from_slice(&[0x13, 3 + 20, 0, 0]);
    // Type I detailed timing block: tag 0x03, revision 0, 20 bytes.
    b[5..8].copy_from_slice(&[0x03, 0, 20]);
    b[8..28].copy_from_slice(&descriptor);
    // The section's checksum covers its header and data blocks.
    checksum(&mut b[1..29]);
    checksum(&mut b);
    Some(b)
}

/// The one timing an EDID made by [`build`] describes: the preferred timing of its
/// DisplayID extension if it has one, otherwise the first detailed timing of its base
/// block. `None` when the bytes hold neither.
///
/// The driver reads the EDID that IddCx hands back to it
/// (`EvtIddCxParseMonitorDescription`), so this takes any bytes, of any length, and
/// never panics. It does not check the checksums: the bytes are the driver's own.
#[must_use]
pub fn preferred_timing(edid: &[u8]) -> Option<Timing> {
    let base = edid.get(..128)?;
    if base.get(..8)? != [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00] {
        return None;
    }
    if *base.get(126)? > 0
        && let Some(timing) = edid.get(128..256).and_then(read_displayid_block)
    {
        return Some(timing);
    }
    read_detailed_timing(base.get(54..72)?.first_chunk::<18>()?)
}

/// The timing of an 18-byte detailed timing descriptor; `None` for a display
/// descriptor (a pixel clock of 0) or an empty mode.
fn read_detailed_timing(d: &[u8; 18]) -> Option<Timing> {
    let [c0, c1, h, hb, hhi, v, vb, vhi, hf, hs, vfs, low, ..] = *d;
    let clock_10khz = u32::from(u16::from_le_bytes([c0, c1]));
    let twelve = |lo: u8, hi: u8| u32::from(lo) | (u32::from(hi & 0xF) << 8);
    let timing = Timing {
        h_active: twelve(h, hhi >> 4),
        h_blank: twelve(hb, hhi),
        v_active: twelve(v, vhi >> 4),
        v_blank: twelve(vb, vhi),
        h_front: u32::from(hf) | (u32::from((low >> 6) & 3) << 8),
        h_sync: u32::from(hs) | (u32::from((low >> 4) & 3) << 8),
        v_front: u32::from(vfs >> 4) | (u32::from((low >> 2) & 3) << 4),
        v_sync: u32::from(vfs & 0xF) | (u32::from(low & 3) << 4),
        clock_10khz,
    };
    (clock_10khz > 0 && timing.h_active > 0 && timing.v_active > 0).then_some(timing)
}

/// The preferred type I timing of a DisplayID extension block (or its first one).
fn read_displayid_block(block: &[u8]) -> Option<Timing> {
    if *block.first()? != 0x70 {
        return None;
    }
    // The section: version, bytes of data blocks, product type, extension count.
    let len = usize::from(*block.get(2)?);
    let mut rest = block.get(5..)?.get(..len)?;
    let mut first = None;
    while let Some((head, after)) = rest.split_first_chunk::<3>() {
        let (tag, payload) = (head[0], usize::from(head[2]));
        let (body, after) = after.split_at_checked(payload)?;
        rest = after;
        if tag == 0x03 {
            for d in body.as_chunks::<20>().0 {
                let preferred = d[3] & 0x80 != 0;
                let timing = read_displayid_timing(d);
                if preferred && timing.is_some() {
                    return timing;
                }
                first = first.or(timing);
            }
        }
    }
    first
}

/// The timing of a 20-byte DisplayID 1.3 type I descriptor.
fn read_displayid_timing(d: &[u8; 20]) -> Option<Timing> {
    let clock_10khz = u32::from_le_bytes([d[0], d[1], d[2], 0]).saturating_add(1);
    // Each field is the value less one; bit 15 of the sync offsets is the polarity.
    let field = |b: [u8; 2], mask: u16| u32::from(u16::from_le_bytes(b) & mask).saturating_add(1);
    Some(Timing {
        h_active: field([d[4], d[5]], 0xFFFF),
        h_blank: field([d[6], d[7]], 0xFFFF),
        h_front: field([d[8], d[9]], 0x7FFF),
        h_sync: field([d[10], d[11]], 0xFFFF),
        v_active: field([d[12], d[13]], 0xFFFF),
        v_blank: field([d[14], d[15]], 0xFFFF),
        v_front: field([d[16], d[17]], 0x7FFF),
        v_sync: field([d[18], d[19]], 0xFFFF),
        clock_10khz,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD60: Mode = Mode {
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
    };

    fn sums_to_zero(block: &[u8]) -> bool {
        block.iter().fold(0u8, |s, &b| s.wrapping_add(b)) == 0
    }

    /// (width, height, refresh in mHz) as the 18-byte descriptor says them.
    fn read_dtd(d: &[u8]) -> (u32, u32, u32) {
        let clock = u32::from(u16::from_le_bytes([d[0], d[1]])) * 10_000;
        let h = u32::from(d[2]) | (u32::from(d[4] >> 4) << 8);
        let hb = u32::from(d[3]) | (u32::from(d[4] & 0xF) << 8);
        let v = u32::from(d[5]) | (u32::from(d[7] >> 4) << 8);
        let vb = u32::from(d[6]) | (u32::from(d[7] & 0xF) << 8);
        let rate = u64::from(clock) * 1000 / (u64::from(h + hb) * u64::from(v + vb));
        (h, v, rate as u32)
    }

    /// The same for a DisplayID type I descriptor, and whether it is preferred.
    fn read_displayid(d: &[u8]) -> (u32, u32, u32, bool) {
        let f = |i: usize| u32::from(u16::from_le_bytes([d[i], d[i + 1]]) & 0x7FFF) + 1;
        let clock = (u32::from(d[0]) | u32::from(d[1]) << 8 | u32::from(d[2]) << 16) + 1;
        let (h, hb, v, vb) = (f(4), f(6), f(12), f(14));
        let rate = u64::from(clock) * 10_000 * 1000 / (u64::from(h + hb) * u64::from(v + vb));
        (h, v, rate as u32, d[3] & 0x80 != 0)
    }

    fn close(a: u32, b: u32) -> bool {
        a.abs_diff(b) * 1000 <= b * 5
    }

    #[test]
    fn the_manufacturer_is_psr() {
        assert_eq!(manufacturer_id(MANUFACTURER), [0x42, 0x72]);
        let e = build(1, b"Prostir-1", FHD60).unwrap();
        assert_eq!(&e.as_bytes()[8..10], &[0x42, 0x72]);
        assert_eq!(&e.as_bytes()[10..12], &[0x01, 0x00]);
    }

    #[test]
    fn a_full_hd_monitor_has_one_block() {
        let e = build(0x0102_0304, b"Prostir-1", FHD60).unwrap();
        let b = e.as_bytes();
        assert_eq!(b.len(), 128);
        assert_eq!(&b[..8], &[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
        assert_eq!(&b[12..16], &[4, 3, 2, 1], "serial number, little-endian");
        assert_eq!((b[18], b[19]), (1, 4), "EDID 1.4");
        assert_eq!(b[126], 0, "no extension");
        assert!(sums_to_zero(b));
        let (w, h, rate) = read_dtd(&b[54..72]);
        assert_eq!((w, h), (1920, 1080));
        assert!(close(rate, 60_000), "{rate} mHz");
    }

    #[test]
    fn name_and_serial_are_in_text_descriptors() {
        let e = build(42, b"Prostir-10", FHD60).unwrap();
        let b = e.as_bytes();
        assert_eq!(&b[72..77], &[0, 0, 0, 0xFC, 0]);
        assert_eq!(&b[77..90], b"Prostir-10\n  ");
        assert_eq!(&b[90..95], &[0, 0, 0, 0xFF, 0]);
        assert_eq!(&b[95..108], b"42\n          ");
        let full = build(u32::MAX, b"Thirteen-char", FHD60).unwrap();
        assert_eq!(&full.as_bytes()[77..90], b"Thirteen-char");
        assert_eq!(&full.as_bytes()[95..108], b"4294967295\n  ");
    }

    #[test]
    fn modes_a_detailed_timing_cannot_hold_go_to_displayid() {
        // Wider than 4095 pixels; and 4K at 120 Hz, a clock above 655.35 MHz.
        for mode in [
            Mode {
                width: 5120,
                height: 1440,
                refresh_mhz: 60_000,
            },
            Mode {
                width: 3840,
                height: 2160,
                refresh_mhz: 120_000,
            },
            Mode {
                width: 7680,
                height: 4320,
                refresh_mhz: 60_000,
            },
        ] {
            let e = build(3, b"Prostir-2", mode).unwrap();
            let b = e.as_bytes();
            assert_eq!(b.len(), 256);
            assert_eq!(b[126], 1, "one extension");
            assert!(sums_to_zero(&b[..128]));
            assert!(sums_to_zero(&b[128..]));
            // The base block keeps a timing for readers without DisplayID.
            assert_eq!(read_dtd(&b[54..72]).0, 1920);
            let ext = &b[128..];
            assert_eq!(ext[0], 0x70);
            assert_eq!(ext[1], 0x13);
            let section_len = 4 + usize::from(ext[2]) + 1;
            assert!(sums_to_zero(&ext[1..1 + section_len]));
            assert_eq!(&ext[5..8], &[0x03, 0, 20]);
            let (w, h, rate, preferred) = read_displayid(&ext[8..28]);
            assert_eq!((w, h), (mode.width, mode.height));
            assert!(close(rate, mode.refresh_mhz), "{rate} mHz");
            assert!(preferred);
        }
    }

    #[test]
    fn the_largest_detailed_timing_stays_in_the_base_block() {
        let e = build(
            1,
            b"",
            Mode {
                width: 4095,
                height: 2160,
                refresh_mhz: 60_000,
            },
        )
        .unwrap();
        assert_eq!(e.as_bytes().len(), 128);
        assert_eq!(read_dtd(&e.as_bytes()[54..72]).0, 4095);
    }

    #[test]
    fn odd_rates_keep_their_rate() {
        for refresh_mhz in [23_976, 59_940, 72_000, 90_000, 120_000, 144_000] {
            let e = build(
                1,
                b"x",
                Mode {
                    width: 2560,
                    height: 1440,
                    refresh_mhz,
                },
            )
            .unwrap();
            let b = e.as_bytes();
            let rate = if b.len() == 128 {
                read_dtd(&b[54..72]).2
            } else {
                read_displayid(&b[136..156]).2
            };
            assert!(close(rate, refresh_mhz), "{rate} for {refresh_mhz}");
        }
    }

    #[test]
    fn bad_input_is_refused() {
        assert_eq!(build(1, b"Fourteen-chars", FHD60), Err(Error::BadName));
        assert_eq!(build(1, b"tab\there", FHD60), Err(Error::BadName));
        let empty = Mode { width: 0, ..FHD60 };
        assert_eq!(build(1, b"x", empty), Err(Error::EmptyMode));
        let huge = Mode {
            width: 70_000,
            ..FHD60
        };
        assert_eq!(build(1, b"x", huge), Err(Error::TooLarge));
        let fast = Mode {
            refresh_mhz: 3_000_000,
            ..FHD60
        };
        assert_eq!(build(1, b"x", fast), Err(Error::TooLarge));
    }

    #[test]
    fn the_timing_reads_back() {
        let modes = [
            (1920, 1080, 60_000),
            (640, 480, 1_000),
            (2560, 1440, 59_940),
            (4095, 2160, 60_000),
            // DisplayID: a vertical front porch over 63 lines, over 4095 pixels, a
            // pixel clock over 655.35 MHz, and the largest the interface allows.
            (2560, 1440, 144_000),
            (5120, 1440, 60_000),
            (3840, 2160, 120_000),
            (16384, 16384, 60_000),
        ];
        for (width, height, refresh_mhz) in modes {
            let mode = Mode {
                width,
                height,
                refresh_mhz,
            };
            let e = build(7, b"Prostir-1", mode).unwrap();
            assert_eq!(
                preferred_timing(e.as_bytes()),
                Some(Timing::for_mode(mode).unwrap()),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn reading_any_bytes_never_panics() {
        assert_eq!(preferred_timing(&[]), None);
        assert_eq!(preferred_timing(&[0; 128]), None);
        let good = build(1, b"x", FHD60).unwrap();
        assert_eq!(preferred_timing(&good.as_bytes()[..127]), None);
        let wide = build(
            1,
            b"x",
            Mode {
                width: 5120,
                height: 1440,
                refresh_mhz: 60_000,
            },
        )
        .unwrap();
        // A pseudo-random walk over every byte of both kinds of EDID, cut short too.
        let mut seed = 0x9E37_79B9_u32;
        for source in [good.as_bytes(), wide.as_bytes()] {
            for _ in 0..20_000 {
                let mut b = [0u8; 256];
                b[..source.len()].copy_from_slice(source);
                for _ in 0..4 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    b[(seed % 256) as usize] = (seed >> 8) as u8;
                }
                let len = (seed >> 16) as usize % 300;
                let _ = preferred_timing(&b[..len.min(256)]);
            }
        }
        // A data block whose length runs past the section.
        let mut b = [0u8; 256];
        b[..256].copy_from_slice(wide.as_bytes());
        b[128 + 7] = 0xFF;
        assert_eq!(
            preferred_timing(&b),
            read_detailed_timing(b[54..72].try_into().unwrap())
        );
    }

    #[test]
    fn srgb_chromaticity_bytes() {
        // The usual sRGB bytes of EDIDs.
        assert_eq!(
            chromaticity(SRGB),
            [0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]
        );
    }
}

/// Golden EDIDs, pinned byte for byte, and the timing checked against CVT-RB v2.
#[cfg(test)]
mod golden {
    extern crate std;

    use super::*;

    /// 1920 x 1080 at 60 Hz: one block.
    const FHD60: [u8; 128] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x42, 0x72, 0x01, 0x00, 0x07, 0x00, 0x00,
        0x00, 0x00, 0x24, 0x01, 0x04, 0xA0, 0x00, 0x00, 0x78, 0x06, 0xEE, 0x91, 0xA3, 0x54, 0x4C,
        0x99, 0x26, 0x0F, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x14, 0x34, 0x80, 0x50, 0x70, 0x38,
        0x1F, 0x40, 0x08, 0x20, 0x18, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0x00, 0x00, 0x00,
        0xFC, 0x00, 0x50, 0x72, 0x6F, 0x73, 0x74, 0x69, 0x72, 0x2D, 0x31, 0x0A, 0x20, 0x20, 0x20,
        0x00, 0x00, 0x00, 0xFF, 0x00, 0x37, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
        0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xDB,
    ];

    /// 3840 x 2160 at 60 Hz: still one block.
    const UHD60: [u8; 128] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x42, 0x72, 0x01, 0x00, 0x07, 0x00, 0x00,
        0x00, 0x00, 0x24, 0x01, 0x04, 0xA0, 0x00, 0x00, 0x78, 0x06, 0xEE, 0x91, 0xA3, 0x54, 0x4C,
        0x99, 0x26, 0x0F, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x25, 0xCC, 0x00, 0x50, 0xF0, 0x70,
        0x3E, 0x80, 0x08, 0x20, 0x08, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0x00, 0x00, 0x00,
        0xFC, 0x00, 0x50, 0x72, 0x6F, 0x73, 0x74, 0x69, 0x72, 0x2D, 0x31, 0x0A, 0x20, 0x20, 0x20,
        0x00, 0x00, 0x00, 0xFF, 0x00, 0x37, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
        0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xA3,
    ];

    /// 2560 x 1440 at 144 Hz: a front porch of 89 lines, so DisplayID.
    const QHD144: [u8; 256] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x42, 0x72, 0x01, 0x00, 0x07, 0x00, 0x00,
        0x00, 0x00, 0x24, 0x01, 0x04, 0xA0, 0x00, 0x00, 0x78, 0x06, 0xEE, 0x91, 0xA3, 0x54, 0x4C,
        0x99, 0x26, 0x0F, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x14, 0x34, 0x80, 0x50, 0x70, 0x38,
        0x1F, 0x40, 0x08, 0x20, 0x18, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0x00, 0x00, 0x00,
        0xFC, 0x00, 0x50, 0x72, 0x6F, 0x73, 0x74, 0x69, 0x72, 0x2D, 0x31, 0x0A, 0x20, 0x20, 0x20,
        0x00, 0x00, 0x00, 0xFF, 0x00, 0x37, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
        0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xDA, 0x70, 0x13, 0x17, 0x00, 0x00, 0x03, 0x00,
        0x14, 0x21, 0xE5, 0x00, 0x88, 0xFF, 0x09, 0x4F, 0x00, 0x07, 0x80, 0x1F, 0x00, 0x9F, 0x05,
        0x66, 0x00, 0x58, 0x00, 0x07, 0x00, 0xCB, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x90,
    ];

    /// 5120 x 1440 at 60 Hz: wider than 4095, so DisplayID.
    const WIDE60: [u8; 256] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x42, 0x72, 0x01, 0x00, 0x07, 0x00, 0x00,
        0x00, 0x00, 0x24, 0x01, 0x04, 0xA0, 0x00, 0x00, 0x78, 0x06, 0xEE, 0x91, 0xA3, 0x54, 0x4C,
        0x99, 0x26, 0x0F, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x14, 0x34, 0x80, 0x50, 0x70, 0x38,
        0x1F, 0x40, 0x08, 0x20, 0x18, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0x00, 0x00, 0x00,
        0xFC, 0x00, 0x50, 0x72, 0x6F, 0x73, 0x74, 0x69, 0x72, 0x2D, 0x31, 0x0A, 0x20, 0x20, 0x20,
        0x00, 0x00, 0x00, 0xFF, 0x00, 0x37, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
        0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xDA, 0x70, 0x13, 0x17, 0x00, 0x00, 0x03, 0x00,
        0x14, 0x7E, 0xB4, 0x00, 0x88, 0xFF, 0x13, 0x4F, 0x00, 0x07, 0x80, 0x1F, 0x00, 0x9F, 0x05,
        0x28, 0x00, 0x1A, 0x00, 0x07, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x90,
    ];

    fn edid(width: u32, height: u32, refresh_mhz: u32) -> Edid {
        build(
            7,
            b"Prostir-1",
            Mode {
                width,
                height,
                refresh_mhz,
            },
        )
        .unwrap()
    }

    fn sums_to_zero(block: &[u8]) -> bool {
        block.iter().fold(0u8, |s, &b| s.wrapping_add(b)) == 0
    }

    #[test]
    fn golden_edids() {
        for (bytes, (w, h, r)) in [
            (&FHD60[..], (1920, 1080, 60_000)),
            (&UHD60[..], (3840, 2160, 60_000)),
            (&QHD144[..], (2560, 1440, 144_000)),
            (&WIDE60[..], (5120, 1440, 60_000)),
        ] {
            assert_eq!(edid(w, h, r).as_bytes(), bytes, "{w}x{h}@{r}");
            for block in bytes.chunks(128) {
                assert!(sums_to_zero(block), "{w}x{h}@{r}: checksum");
            }
        }
        // DisplayID's own section checksum: header, 23 bytes of data and itself.
        for ext in [&QHD144[128..], &WIDE60[128..]] {
            assert!(sums_to_zero(&ext[1..29]));
        }
    }

    /// CVT-RB v2 as VESA CVT 1.2 computes it, step by step in floating point: the
    /// total pixels and lines, the vertical front porch, and the clock rounded down to
    /// CVT's 1 kHz step, then to EDID's 10 kHz.
    fn cvt_rb2(width: u32, height: u32, hz: f64) -> (u32, u32, u32, u32) {
        const RB_MIN_V_BLANK: f64 = 460.0; // us
        const RB_V_FPORCH: u32 = 1;
        const V_SYNC_RND: u32 = 8;
        const RB_MIN_V_BPORCH: u32 = 6;
        const RB_H_BLANK: u32 = 80;
        let h_period = (1_000_000.0 / hz - RB_MIN_V_BLANK) / f64::from(height);
        let vbi_lines = (RB_MIN_V_BLANK / h_period).floor() as u32 + 1;
        let act_vbi_lines = vbi_lines.max(RB_V_FPORCH + V_SYNC_RND + RB_MIN_V_BPORCH);
        let v_front = act_vbi_lines - V_SYNC_RND - RB_MIN_V_BPORCH;
        let total_v_lines = height + act_vbi_lines;
        let total_pixels = width + RB_H_BLANK;
        let khz = (hz * f64::from(total_v_lines) * f64::from(total_pixels) / 1000.0).floor();
        (
            total_pixels,
            total_v_lines,
            v_front,
            (khz / 10.0).floor() as u32,
        )
    }

    #[test]
    fn the_timing_is_cvt_rb_v2() {
        for width in [640, 1280, 1920, 2560, 3440, 3840, 5120, 7680] {
            for height in [480, 720, 1080, 1440, 1600, 2160, 4320] {
                for hz in [24, 30, 50, 60, 72, 75, 90, 120, 144, 165, 240] {
                    let t = Timing::for_mode(Mode {
                        width,
                        height,
                        refresh_mhz: hz * 1000,
                    })
                    .unwrap();
                    let (h_total, v_total, v_front, clock) = cvt_rb2(width, height, f64::from(hz));
                    let at = std::format!("{width}x{height}@{hz}");
                    assert_eq!(t.h_active + t.h_blank, h_total, "{at}");
                    assert_eq!(t.v_active + t.v_blank, v_total, "{at}");
                    assert_eq!((t.h_front, t.h_sync), (8, 32), "{at}");
                    assert_eq!((t.v_front, t.v_sync), (v_front, 8), "{at}");
                    assert_eq!(t.v_blank - t.v_front - t.v_sync, 6, "{at}: back porch");
                    assert_eq!(t.clock_10khz, clock, "{at}");
                }
            }
        }
    }

    #[test]
    fn published_cvt_rb_v2_modes() {
        // 1920 x 1080 at 60 Hz: 133.320 MHz, 2000 x 1111, front porch 17.
        let t = Timing::for_mode(Mode {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
        })
        .unwrap();
        assert_eq!(
            (t.h_active + t.h_blank, t.v_active + t.v_blank),
            (2000, 1111)
        );
        assert_eq!((t.v_front, t.clock_10khz), (17, 13_332));
        // 3840 x 2160 at 60 Hz: 522.614 MHz, 3920 x 2222.
        let t = Timing::for_mode(Mode {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
        })
        .unwrap();
        assert_eq!(
            (t.h_active + t.h_blank, t.v_active + t.v_blank),
            (3920, 2222)
        );
        assert_eq!(t.clock_10khz, 52_261);
    }
}
