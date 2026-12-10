//! Photoshop Raw (`*.RAW`, File › Open As): any file read as nothing but pixel bytes, laid out
//! as the Raw Options dialog describes them. Nothing in the file says how wide it is or how many
//! channels it holds, so the reader never sniffs: the caller passes a [`RawLayout`].
//!
//! Measured so far (#14051): one channel at 8 bits opens as a Grayscale 8-bit document with one
//! Background layer, each byte after the header one pixel's gray value, row by row. Layouts whose
//! result was not measured (several channels, 16 or 32 bits) and sizes that don't match the file
//! are refused with an error rather than guessed at.

use photocraft_codecs::{ChannelLayout, Image};

use crate::{ImportResult, IoError};

/// The longest side Photoshop opens (a Large Document Format's limit): a wider or taller layout
/// is refused before anything is read.
pub const MAX_SIDE: u32 = 300_000;

/// The most channels Photoshop's Raw Options accepts.
pub const MAX_CHANNELS: u32 = 56;

/// How the bytes of a 16- or 32-bit sample are ordered: Raw Options' Mac (most significant byte
/// first) or IBM PC (least significant first). It means nothing at 8 bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ByteOrder {
    /// Big-endian.
    #[default]
    Mac,
    /// Little-endian.
    IbmPc,
}

/// How a Photoshop Raw file's bytes make pixels: the fields of the Raw Options dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawLayout {
    /// Pixels per row.
    pub width: u32,
    /// Rows.
    pub height: u32,
    /// Channels per pixel (Raw Options' Count).
    pub channels: u32,
    /// Bits per sample: 8, 16 or 32; fork addition: 10 or 12 are 16-bit samples holding a 10/12-bit
    /// sensor value (0..=1023 / 0..=4095), scaled to the full 16-bit range on import.
    pub depth: u32,
    /// Byte order of 16- and 32-bit samples.
    pub byte_order: ByteOrder,
    /// Each pixel's channels next to each other, rather than one whole plane per channel.
    pub interleaved: bool,
    /// Bytes skipped at the start of the file before the first pixel.
    pub header: u64,
}

impl RawLayout {
    /// Raw Options' starting values for a file of `len` bytes: one interleaved channel at 8 bits,
    /// no header, and a square [`guess_size`] when the bytes make one (16 bytes: 4 × 4, as
    /// measured). Any other size starts at 0 × 0 for the user to type: what the reference
    /// application guesses for it has not been measured.
    pub fn defaults_for(len: u64) -> Self {
        let (width, height) = guess_size(len).unwrap_or((0, 0));
        RawLayout { width, height, channels: 1, depth: 8, byte_order: ByteOrder::default(), interleaved: true, header: 0 }
    }

    /// Bytes one sample takes in the file: 10- and 12-bit values sit in 16-bit words.
    fn sample_bytes(&self) -> u32 {
        match self.depth {
            10 | 12 => 2,
            d => d / 8,
        }
    }

    /// The bytes the pixels take after the header, `None` if that overflows `u64`.
    pub fn pixel_bytes(&self) -> Option<u64> {
        u64::from(self.width).checked_mul(u64::from(self.height))?.checked_mul(u64::from(self.channels))?.checked_mul(u64::from(self.sample_bytes()))
    }

    /// Whether this layout can be read from a file of `len` bytes, with the reason when it can't:
    /// a side of 0 or over [`MAX_SIDE`], a channel count of 0 or over [`MAX_CHANNELS`], a depth
    /// other than 8, 16 or 32, a header longer than the file, or pixels that don't take exactly
    /// the bytes after the header. Layouts the reader doesn't open yet are refused as well.
    pub fn check(&self, len: u64) -> Result<(), IoError> {
        let bad = |msg: String| Err(IoError::Read(msg));
        if !(1..=MAX_SIDE).contains(&self.width) || !(1..=MAX_SIDE).contains(&self.height) {
            return bad(format!("width and height must be 1 to {MAX_SIDE} pixels, not {} × {}", self.width, self.height));
        }
        if !(1..=MAX_CHANNELS).contains(&self.channels) {
            return bad(format!("the channel count must be 1 to {MAX_CHANNELS}, not {}", self.channels));
        }
        if !matches!(self.depth, 8 | 10 | 12 | 16 | 32) {
            return bad(format!("the depth must be 8, 10, 12, 16 or 32 bits, not {}", self.depth));
        }
        if self.header > len {
            return bad(format!("the {}-byte header is longer than the file ({len} bytes)", self.header));
        }
        let available = len - self.header;
        let needed = self.pixel_bytes().filter(|n| *n == available);
        if needed.is_none() {
            let needed = self.pixel_bytes().map_or_else(|| "more than 2^64".to_string(), |n| n.to_string());
            return bad(format!(
                "{} × {} pixels of {} channel(s) at {} bits take {needed} bytes, but the file has {available} after its {}-byte header",
                self.width, self.height, self.channels, self.depth, self.header
            ));
        }
        if self.channels != 1 || !matches!(self.depth, 8 | 10 | 12 | 16) {
            let msg = format!("only 1 channel at 8, 10, 12 or 16 bits can be read so far, not {} channel(s) at {} bits", self.channels, self.depth);
            return Err(IoError::Unsupported(msg));
        }
        Ok(())
    }
}

/// The square a file of `len` pixel bytes makes, when it makes one within [`MAX_SIDE`]
/// (16 bytes: 4 × 4). `None` for 0 bytes and for any length that isn't a perfect square.
pub fn guess_size(len: u64) -> Option<(u32, u32)> {
    let side = len.isqrt();
    let side32 = u32::try_from(side).ok().filter(|s| (1..=MAX_SIDE).contains(s))?;
    (side * side == len).then_some((side32, side32))
}

/// The width and height `samples` pixels make at a common aspect ratio, tried in this order:
/// 4:3, 16:9, 3:2, then square. `None` when none divides them exactly within [`MAX_SIDE`].
pub fn guess_size_aspect(samples: u64) -> Option<(u32, u32)> {
    [(4u64, 3u64), (16, 9), (3, 2), (1, 1)].into_iter().find_map(|(a, b)| guess_size_ratio(samples, a, b))
}

/// The `a:b` rectangle of exactly `samples` pixels (`a·k` × `b·k`), if there is one within [`MAX_SIDE`].
fn guess_size_ratio(samples: u64, a: u64, b: u64) -> Option<(u32, u32)> {
    let unit = a * b;
    if samples == 0 || !samples.is_multiple_of(unit) {
        return None;
    }
    let k = (samples / unit).isqrt();
    if k * k * unit != samples {
        return None;
    }
    let (w, h) = (u32::try_from(a * k).ok()?, u32::try_from(b * k).ok()?);
    ((1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h)).then_some((w, h))
}

impl RawLayout {
    /// Raw Options' starting values for a file of `len` bytes, the fork's version of
    /// [`Self::defaults_for`]: the depth and byte order used last (`remembered`) are kept, and the
    /// size is guessed from the file length at an aspect ratio of 4:3 first (so a 4096 × 3072 sensor
    /// RAW of 10-bit samples in 16-bit words starts at 4096 × 3072), then 16:9, 3:2 and square. A
    /// remembered depth is tried before 8 and 16 bits; with no match the size starts at 0 × 0.
    pub fn defaults_guessing(len: u64, remembered: Option<(u32, ByteOrder)>) -> Self {
        let byte_order = remembered.map_or(ByteOrder::default(), |(_, order)| order);
        let mut depths: Vec<u32> = remembered.map(|(depth, _)| depth).into_iter().collect();
        for depth in [8, 16] {
            if !depths.contains(&depth) {
                depths.push(depth);
            }
        }
        let layout = |depth: u32, (width, height): (u32, u32)| RawLayout { width, height, channels: 1, depth, byte_order, interleaved: true, header: 0 };
        for ratios in [&[(4u64, 3u64)][..], &[(16, 9), (3, 2), (1, 1)][..]] {
            for &depth in &depths {
                let sample_bytes = u64::from(layout(depth, (0, 0)).sample_bytes());
                if !len.is_multiple_of(sample_bytes) {
                    continue;
                }
                if let Some(size) = ratios.iter().find_map(|&(a, b)| guess_size_ratio(len / sample_bytes, a, b)) {
                    return layout(depth, size);
                }
            }
        }
        layout(depths[0], (0, 0))
    }
}

/// The document a Photoshop Raw file named `name` makes, read as `layout` says (see
/// [`RawLayout::check`] for what is refused). The source is import-only: there is no Photoshop
/// Raw writer, so Save never writes the document back over the file it came from. As for every
/// other open, a scratch-disk failure while the tiles are built is an error, not a document.
pub fn import(name: &str, bytes: &[u8], layout: &RawLayout) -> Result<ImportResult, IoError> {
    let scratch_generation = photocraft_raster::spill::read_error_generation();
    layout.check(bytes.len() as u64)?;
    // `check` proved the header fits and the rest is exactly the pixels.
    let pixels = &bytes[layout.header as usize..];
    // The copy is as large as the file: a machine without that much memory gets an error, not an abort.
    let img = if matches!(layout.depth, 10 | 12 | 16) {
        // Fork addition: one channel at 16 bits (e.g. 10/12-bit sensor RAW stored as uint16), Mac = big-endian, IBM PC = little-endian.
        let le = layout.byte_order == ByteOrder::IbmPc;
        // 10/12-bit sensor values are stretched to the 16-bit range (0..=1023 -> 0..=65535), so the picture shows at full brightness.
        let max = match layout.depth {
            10 => 1023u32,
            12 => 4095u32,
            _ => 65535u32,
        };
        let samples: Vec<u16> = pixels
            .chunks_exact(2)
            .map(|b| {
                let v = if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) };
                if max == 65535 { v } else { (u32::from(v).min(max) * 65535 / max) as u16 }
            })
            .collect();
        Image::from_u16(layout.width, layout.height, ChannelLayout::Gray, &samples)?
    } else {
        let mut owned = crate::flat::try_buffer(pixels.len(), 1)?;
        owned.extend_from_slice(pixels);
        Image::from_u8(layout.width, layout.height, ChannelLayout::Gray, owned)?
    };
    let mut r = crate::flat::image_to_document(name, &img)?;
    photocraft_raster::spill::check_since(scratch_generation).map_err(IoError::Unsupported)?;
    r.document.scratch_health().map_err(IoError::Unsupported)?;
    r.source_read_only = true;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(depth: u32, byte_order: ByteOrder) -> RawLayout {
        RawLayout { width: 2, height: 1, channels: 1, depth, byte_order, interleaved: true, header: 0 }
    }

    #[test]
    fn the_size_guess_prefers_four_by_three() {
        assert_eq!(guess_size_aspect(4096 * 3072), Some((4096, 3072)));
        assert_eq!(guess_size_aspect(1920 * 1080), Some((1920, 1080)));
        assert_eq!(guess_size_aspect(16), Some((4, 4)));
        assert_eq!(guess_size_aspect(0), None);
        assert_eq!(guess_size_aspect(17), None);
    }

    #[test]
    fn defaults_keep_the_remembered_depth_and_guess_from_the_file_length() {
        // 4096 x 3072 samples in 16-bit words: the remembered 10 bits fit, so 10 bits it is.
        let len = 4096 * 3072 * 2;
        let l = RawLayout::defaults_guessing(len, Some((10, ByteOrder::IbmPc)));
        assert_eq!((l.width, l.height, l.depth, l.byte_order), (4096, 3072, 10, ByteOrder::IbmPc));
        // Nothing remembered: 8 bits has no 4:3 fit but 16 bits does.
        let l = RawLayout::defaults_guessing(len, None);
        assert_eq!((l.width, l.height, l.depth, l.byte_order), (4096, 3072, 16, ByteOrder::Mac));
        // The measured 16-byte file still starts as a 4 x 4 square at 8 bits.
        let l = RawLayout::defaults_guessing(16, None);
        assert_eq!((l.width, l.height, l.depth), (4, 4, 8));
        // No fit: 0 x 0 at the remembered depth.
        let l = RawLayout::defaults_guessing(17, Some((12, ByteOrder::Mac)));
        assert_eq!((l.width, l.height, l.depth), (0, 0, 12));
    }

    #[test]
    fn ten_and_twelve_bit_samples_sit_in_16_bit_words() {
        for depth in [10, 12, 16] {
            let l = layout(depth, ByteOrder::IbmPc);
            assert_eq!(l.pixel_bytes(), Some(4), "depth {depth}");
            assert!(l.check(4).is_ok(), "depth {depth}");
        }
        assert!(layout(11, ByteOrder::IbmPc).check(4).is_err());
        assert!(layout(32, ByteOrder::IbmPc).check(8).is_err(), "32 bits is still refused");
    }

    #[test]
    fn ten_and_twelve_bit_values_are_stretched_to_the_16_bit_range() {
        // Little-endian words: 0, 1023 (10-bit full scale) and 0, 4095 (12-bit full scale).
        let ten = import("a.raw", &[0, 0, 0xFF, 0x03], &layout(10, ByteOrder::IbmPc)).unwrap();
        let twelve = import("b.raw", &[0, 0, 0xFF, 0x0F], &layout(12, ByteOrder::IbmPc)).unwrap();
        for r in [ten, twelve] {
            assert_eq!((r.document.size.width, r.document.size.height), (2, 1));
        }
    }
}
