//! How the publisher stores a body or lean receipts file (`docs/blocks1.md`, "Compression").
//!
//! zstd at level 3, through libzstd: the `zstd` crate is pinned with `=` in Cargo.toml and
//! its libzstd (`zstd-sys`) by Cargo.lock, so that a rerun, a resumed run included, writes
//! the same chunks. A test below fixes the bytes of one mainnet body: a bump that changes
//! the output fails it, and is then a format decision, not a dependency update.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::codec::{Codec, MAX_DECODED};

/// zstd's level for blocks1's files: level 19 saves 3 % more at 70 times the time.
pub const ZSTD_LEVEL: i32 = 3;

/// What a dataset compresses its files with: `--blocks1-codec`, kept in its state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    /// Stored as they are, as before codecs (records of kinds 11 and 27).
    #[default]
    None,
    /// zstd at level 3 (records of kinds 28 and 29).
    Zstd,
}

impl std::fmt::Display for Compression {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::Zstd => "zstd",
        })
    }
}

/// The file to store for `raw`, and the codec its record names. Each zstd file is decoded
/// again with the readers' decoder before it is handed out: a file no reader can unpack is
/// never written.
pub fn pack(c: Compression, raw: Vec<u8>) -> Result<(Vec<u8>, Codec)> {
    match c {
        Compression::None => Ok((raw, Codec::None)),
        Compression::Zstd => {
            let length = u32::try_from(raw.len())
                .ok()
                .filter(|&l| l <= MAX_DECODED)
                .with_context(|| format!("a file of {} bytes to compress", raw.len()))?;
            let file = zstd::bulk::compress(&raw, ZSTD_LEVEL).context("zstd")?;
            let codec = Codec::Zstd { length };
            ensure!(
                file.len() <= MAX_DECODED as usize,
                "zstd made a file of {} bytes",
                file.len()
            );
            ensure!(
                codec.decode(file.clone())? == raw,
                "zstd's file does not decode to its input"
            );
            Ok((file, codec))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::file::file_reference;

    fn mainnet_body() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/blocks1/body-26547105.rlp"
        ))
        .unwrap()
    }

    #[test]
    fn zstd_files_decode_to_their_input_and_none_is_the_input() {
        let body = mainnet_body();
        let (file, codec) = pack(Compression::Zstd, body.clone()).unwrap();
        assert_eq!(
            codec,
            Codec::Zstd {
                length: body.len() as u32
            }
        );
        assert!(
            file.len() < body.len() * 3 / 4,
            "{} of {}",
            file.len(),
            body.len()
        );
        assert_eq!(codec.decode(file).unwrap(), body);
        assert_eq!(
            pack(Compression::None, body.clone()).unwrap(),
            (body, Codec::None)
        );
        // An empty receipts list.
        let (file, codec) = pack(Compression::Zstd, vec![0xc0]).unwrap();
        assert_eq!(codec.decode(file).unwrap(), vec![0xc0]);
    }

    /// The chunks a rerun writes are the same: the file of one mainnet body, fixed. If a
    /// zstd bump changes it, a resumed dataset would write a second version of a block's
    /// files (and of its header record, were it not saved yet): keep the old version, or
    /// make the change a format decision.
    #[test]
    fn zstd_output_is_fixed() {
        let (file, _) = pack(Compression::Zstd, mainnet_body()).unwrap();
        assert_eq!(
            (file.len(), file_reference(&file).to_string()),
            (
                32_212,
                "0x3268ff5cb551d22c5ef00303d45865494416138c863e750c8bbf26810be1b1f2".to_string()
            )
        );
    }

    /// `crates/wasm/tests/blocks1-mainnet-zstd.bin`, for blocks1.test.mjs: mainnet block
    /// 26,547,105's body and lean receipts files as a zstd dataset stores them, each part its
    /// length (u32 LE) first: the body's zstd file, the receipts' zstd file, then the root
    /// chunks (wire form) of each. The raw receipts file is blocks1-mainnet.bin's.
    #[test]
    fn the_node_zstd_fixture_is_current() {
        use crate::swarm::file::{chunk_wire, file_tree};
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/wasm/tests/");
        let plain = std::fs::read(format!("{dir}blocks1-mainnet.bin")).unwrap();
        let mut parts = Vec::new();
        let mut i = 0;
        while i < plain.len() {
            let len = u32::from_le_bytes(plain[i..i + 4].try_into().unwrap()) as usize;
            parts.push(&plain[i + 4..i + 4 + len]);
            i += 4 + len;
        }
        let (body, _) = pack(Compression::Zstd, mainnet_body()).unwrap();
        let (receipts, _) = pack(Compression::Zstd, parts[1].to_vec()).unwrap();
        let root_chunk = |data: &[u8]| {
            let mut last = Vec::new();
            file_tree(data, &mut |_, span, p| {
                last = chunk_wire(span, p);
                Ok(())
            })
            .unwrap();
            last
        };
        let mut want = Vec::new();
        let (rb, rr) = (root_chunk(&body), root_chunk(&receipts));
        for part in [body, receipts, rb, rr] {
            want.extend((part.len() as u32).to_le_bytes());
            want.extend(part);
        }
        let path = format!("{dir}blocks1-mainnet-zstd.bin");
        if std::env::var_os("E2S_REGENERATE").is_some() {
            std::fs::write(&path, &want).unwrap();
        }
        assert!(
            std::fs::read(&path).unwrap() == want,
            "{path} is stale: E2S_REGENERATE=1 cargo test blocks1::pack"
        );
    }
}
