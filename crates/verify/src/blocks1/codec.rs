//! How a blocks1 body or lean receipts file is stored (`docs/blocks1.md`, "Compression"):
//! as it is, or as zstd frames. The record that names the file says which, and for zstd the
//! length of the decoded bytes, so that a reader knows how much it unpacks before it does
//! and refuses a file that unpacks to more (a decompression bomb) or to anything else.
//!
//! Decoding is ruzstd's, pure Rust, so that the browser's wasm module shares it. Nothing it
//! decodes is trusted: the decoded body or receipts are checked against the header's roots
//! as before.

use alloy_primitives::B256;
use anyhow::{Result, bail, ensure};
use ruzstd::decoding::FrameDecoder;

use crate::format::{Reader, Writer};

/// The longest decoded file a record may name: the readers' `MAX_FILE`, 64 MiB.
pub const MAX_DECODED: u32 = 64 << 20;

/// How a file is stored. The ids are part of the format: 0 as it is, 1 zstd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// The file is the bytes themselves.
    None,
    /// The file is zstd frames that decode to `length` bytes.
    Zstd { length: u32 },
}

impl Codec {
    pub const ID_NONE: u8 = 0;
    pub const ID_ZSTD: u8 = 1;

    pub fn id(self) -> u8 {
        match self {
            Self::None => Self::ID_NONE,
            Self::Zstd { .. } => Self::ID_ZSTD,
        }
    }

    /// The decoded length the record names, if any (a file stored as it is has its own).
    pub fn length(self) -> Option<u32> {
        match self {
            Self::None => None,
            Self::Zstd { length } => Some(length),
        }
    }

    /// Refuses what no reader would unpack.
    pub fn validate(self) -> Result<()> {
        if let Self::Zstd { length } = self {
            ensure!(
                length <= MAX_DECODED,
                "a file that decodes to {length} bytes, more than {MAX_DECODED}"
            );
        }
        Ok(())
    }

    pub(crate) fn write(self, w: &mut Writer) {
        w.u8(self.id());
        if let Self::Zstd { length } = self {
            w.u32(length);
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Self> {
        let codec = match r.u8()? {
            Self::ID_NONE => Self::None,
            Self::ID_ZSTD => Self::Zstd { length: r.u32()? },
            v => bail!("unknown file codec {v}"),
        };
        codec.validate()?;
        Ok(codec)
    }

    /// The bytes a file stored with this codec holds: the file itself, or its zstd frames
    /// decoded, refused unless they decode to exactly the length named and declare no window
    /// above [`max_window`] of it, whatever the frames say.
    pub fn decode(self, file: Vec<u8>) -> Result<Vec<u8>> {
        let Self::Zstd { length } = self else {
            return Ok(file);
        };
        self.validate()?;
        let mut out = vec![0; length as usize];
        let mut d = FrameDecoder::new();
        d.set_max_window_size(max_window(length));
        let n = match d.decode_all(&file, &mut out) {
            Ok(n) => n,
            Err(ruzstd::decoding::errors::FrameDecoderError::TargetTooSmall) => {
                bail!("zstd file decodes to more than the {length} bytes its record names")
            }
            Err(e) => bail!("zstd file: {e}"),
        };
        ensure!(
            n == length as usize,
            "zstd file decodes to {n} bytes, its record names {length}"
        );
        Ok(out)
    }
}

/// The largest window a zstd file of `length` decoded bytes may declare (`docs/blocks1.md`,
/// "Compression"): `length` rounded up to a power of two, at least zstd's 1 KiB. No frame of
/// that size needs more, libzstd shrinks its window to the input when it knows the size, and
/// ruzstd reserves the whole declared window before it decodes: the bound keeps a reader's
/// memory at about twice `length`, a small file's small.
pub fn max_window(length: u32) -> u64 {
    u64::from(length).next_power_of_two().max(1 << 10)
}

/// Where a body or lean receipts file is and how it is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRef {
    pub reference: B256,
    pub codec: Codec,
}

impl FileRef {
    /// A file stored as it is.
    pub fn plain(reference: B256) -> Self {
        Self {
            reference,
            codec: Codec::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 1,000 bytes of 0xab as one zstd frame, built by hand: a frame header with its content
    // size and one RLE block.
    fn frame() -> Vec<u8> {
        let mut f = vec![0x28, 0xb5, 0x2f, 0xfd]; // magic
        // Frame header: single segment, content size in 2 bytes (FCS flag 1), no checksum.
        f.extend([0x60, 0xe8, 0x02]); // 1000 - 256 = 744 = 0x02e8
        // One RLE block, last: header = last | type 1 (RLE) << 1 | size 1000 << 3.
        let h: u32 = 1 | (1 << 1) | (1000 << 3);
        f.extend(&h.to_le_bytes()[..3]);
        f.push(0xab);
        f
    }

    #[test]
    fn zstd_decodes_to_exactly_its_length() {
        let out = Codec::Zstd { length: 1000 }.decode(frame()).unwrap();
        assert_eq!(out, vec![0xab; 1000]);
        // More than named: refused, whatever the room.
        let e = Codec::Zstd { length: 999 }.decode(frame()).unwrap_err();
        assert!(format!("{e:#}").contains("more than the 999"), "{e:#}");
        // Less than named.
        let e = Codec::Zstd { length: 1001 }.decode(frame()).unwrap_err();
        assert!(format!("{e:#}").contains("decodes to 1000"), "{e:#}");
        // Not zstd, or cut short.
        assert!(
            Codec::Zstd { length: 1000 }
                .decode(vec![1, 2, 3, 4])
                .is_err()
        );
        let mut cut = frame();
        cut.pop();
        assert!(Codec::Zstd { length: 1000 }.decode(cut).is_err());
        // Stored as it is: the file.
        assert_eq!(Codec::None.decode(vec![1, 2]).unwrap(), vec![1, 2]);
    }

    /// 1,000 bytes of 0xab in a frame without its content size, whose window descriptor
    /// declares a window of 2^(10 + `exponent`) bytes.
    fn windowed(exponent: u8) -> Vec<u8> {
        let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, exponent << 3];
        let h: u32 = 1 | (1 << 1) | (1000 << 3);
        f.extend(&h.to_le_bytes()[..3]);
        f.push(0xab);
        f
    }

    #[test]
    fn a_window_over_the_length_rounded_up_is_refused() {
        let c = Codec::Zstd { length: 1000 };
        // 1 KiB: the largest for 1,000 bytes.
        assert_eq!(c.decode(windowed(0)).unwrap(), vec![0xab; 1000]);
        // 2 KiB, and 128 MiB, over any length's bound.
        assert!(c.decode(windowed(1)).is_err());
        assert!(c.decode(windowed(17)).is_err());
        assert_eq!(max_window(0), 1024);
        assert_eq!(max_window(1025), 2048);
        assert_eq!(max_window(MAX_DECODED), 64 << 20);
    }

    #[test]
    fn a_length_over_the_bound_is_refused() {
        let c = Codec::Zstd {
            length: MAX_DECODED + 1,
        };
        assert!(c.validate().is_err());
        assert!(c.decode(frame()).is_err());
        let mut w = Writer::new(11);
        c.write(&mut w);
        let mut r = Reader::new(&w.0, 11).unwrap();
        assert!(Codec::read(&mut r).is_err());
    }

    #[test]
    fn codec_ids_round_trip() {
        for c in [Codec::None, Codec::Zstd { length: 7 }] {
            let mut w = Writer::new(11);
            c.write(&mut w);
            let mut r = Reader::new(&w.0, 11).unwrap();
            assert_eq!(Codec::read(&mut r).unwrap(), c);
            r.finish().unwrap();
        }
        let mut w = Writer::new(11);
        w.u8(2);
        let mut r = Reader::new(&w.0, 11).unwrap();
        assert!(Codec::read(&mut r).is_err());
    }
}
