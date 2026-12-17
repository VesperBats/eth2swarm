//! Lean receipts: a block's receipts without their logs bloom, which follows from the logs
//! (`docs/blocks1.md`, "Lean receipts").
//!
//! The file is the RLP list of `rlp([tx_type, status_or_root, cumulative_gas_used, logs])`,
//! one per transaction. The encoding is canonical: [`decode`] refuses bytes that
//! [`encode`] would not have produced.

use alloy_consensus::proofs::calculate_receipt_root;
use alloy_consensus::{Eip658Value, Header, Receipt, ReceiptEnvelope, TxReceipt, TxType};
use alloy_primitives::{Bloom, Log};
use alloy_rlp::{Decodable, Encodable};
use anyhow::{Context, Result, ensure};

/// The lean receipts file of a block's receipts.
pub fn encode(receipts: &[ReceiptEnvelope]) -> Vec<u8> {
    let items: Vec<Vec<u8>> = receipts.iter().map(encode_one).collect();
    let mut out = Vec::new();
    alloy_rlp::Header {
        list: true,
        payload_length: items.iter().map(Vec::len).sum(),
    }
    .encode(&mut out);
    items.iter().for_each(|i| out.extend_from_slice(i));
    out
}

fn encode_one(r: &ReceiptEnvelope) -> Vec<u8> {
    let tx_type = r.tx_type() as u8;
    let status = r.status_or_post_state();
    let gas = r.cumulative_gas_used();
    let logs = r.logs();
    let payload_length =
        tx_type.length() + status.length() + gas.length() + alloy_rlp::list_length(logs);
    let mut out = Vec::with_capacity(payload_length + 4);
    alloy_rlp::Header {
        list: true,
        payload_length,
    }
    .encode(&mut out);
    tx_type.encode(&mut out);
    status.encode(&mut out);
    gas.encode(&mut out);
    alloy_rlp::encode_list(logs, &mut out);
    out
}

/// The receipts of a lean receipts file, with their blooms recomputed. Refuses an encoding
/// that is not canonical, and more than `max` receipts before building any (a block's
/// transaction count, or [`super::max_transactions`] of its header): a receipt can take 5
/// bytes of the file and some 300 of memory. Whether they are the block's is [`check`]'s.
pub fn decode(file: &[u8], max: usize) -> Result<Vec<ReceiptEnvelope>> {
    let mut buf = file;
    let list = alloy_rlp::Header::decode(&mut buf).context("lean receipts: list header")?;
    ensure!(list.list, "lean receipts: not a list");
    ensure!(
        buf.len() == list.payload_length,
        "lean receipts: {} bytes after a list of {}",
        buf.len(),
        list.payload_length
    );
    super::at_most_items(buf, max, "lean receipt")?;
    let mut receipts = Vec::new();
    while !buf.is_empty() {
        let i = receipts.len();
        receipts.push(decode_one(&mut buf).with_context(|| format!("lean receipt {i}"))?);
    }
    // Every RLP item has one shortest encoding, so re-encoding gives the input back exactly
    // when it was canonical.
    ensure!(
        encode(&receipts) == file,
        "lean receipts: not canonical RLP"
    );
    Ok(receipts)
}

fn decode_one(buf: &mut &[u8]) -> Result<ReceiptEnvelope> {
    let h = alloy_rlp::Header::decode(buf)?;
    ensure!(h.list, "not a list");
    ensure!(buf.len() >= h.payload_length, "truncated");
    let (mut item, rest) = buf.split_at(h.payload_length);
    *buf = rest;
    let tx_type = u8::decode(&mut item)?;
    let tx_type = TxType::try_from(tx_type)
        .map_err(|_| anyhow::anyhow!("unknown transaction type {tx_type}"))?;
    let status = Eip658Value::decode(&mut item)?;
    let cumulative_gas_used = u64::decode(&mut item)?;
    let logs = Vec::<Log>::decode(&mut item)?;
    ensure!(item.is_empty(), "{} trailing bytes", item.len());
    let receipt = Receipt {
        status,
        cumulative_gas_used,
        logs,
    };
    Ok(ReceiptEnvelope::from_typed(tx_type, receipt.with_bloom()))
}

/// Checks receipts against the header: their trie root is `receipts_root`, and their blooms
/// together are `logs_bloom`.
pub fn check(header: &Header, receipts: &[ReceiptEnvelope]) -> Result<()> {
    let root = calculate_receipt_root(receipts);
    ensure!(
        root == header.receipts_root,
        "receipts root {root} != header {}",
        header.receipts_root
    );
    let bloom = receipts
        .iter()
        .fold(Bloom::ZERO, |acc, r| acc | *r.logs_bloom());
    ensure!(
        bloom == header.logs_bloom,
        "logs bloom of the receipts differs from the header's"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{Address, B256, Bytes, LogData, b256};

    /// A mainnet block's header and receipts, as zbox's geth served them on 2026-12-03
    /// (`testdata/blocks1`, the receipts cut to the fields a lean receipt keeps).
    fn mainnet(n: u64) -> (Header, Vec<ReceiptEnvelope>) {
        let read = |name: &str| -> serde_json::Value {
            let path = format!(
                "{}/../../testdata/blocks1/{name}-{n}.json",
                env!("CARGO_MANIFEST_DIR")
            );
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        let block: alloy::rpc::types::Block = serde_json::from_value(read("block")).unwrap();
        let receipts = read("receipts")
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let quantity = |k: &str| {
                    u64::from_str_radix(r[k].as_str().unwrap().trim_start_matches("0x"), 16)
                        .unwrap()
                };
                let status = match r.get("root") {
                    Some(root) => {
                        Eip658Value::PostState(serde_json::from_value(root.clone()).unwrap())
                    }
                    None => Eip658Value::Eip658(quantity("status") == 1),
                };
                let logs = serde_json::from_value(r["logs"].clone()).unwrap();
                receipt(
                    TxType::try_from(quantity("type") as u8).unwrap(),
                    status,
                    quantity("cumulativeGasUsed"),
                    logs,
                )
            })
            .collect();
        (block.header.inner, receipts)
    }

    #[test]
    fn mainnet_receipts_rebuild() {
        // 4,000,000: before Byzantium, state roots. 26,547,105: types 0, 2, 3 and 4.
        for n in [4_000_000, 26_547_105] {
            let (header, receipts) = mainnet(n);
            check(&header, &receipts).unwrap();
            let file = encode(&receipts);
            // The real blocks stay within the bound their gas sets.
            let back = decode(&file, super::super::max_transactions(&header)).unwrap();
            assert_eq!(back, receipts, "block {n}");
            check(&header, &back).unwrap();
        }
        let (_, receipts) = mainnet(26_547_105);
        let mut types: Vec<_> = receipts.iter().map(|r| r.tx_type() as u8).collect();
        types.dedup();
        types.sort();
        types.dedup();
        assert_eq!(types, [0, 2, 3, 4]);
    }

    /// The Node test's mainnet block (`crates/wasm/js/test/blocks1.test.mjs`):
    /// `crates/wasm/tests/blocks1-mainnet.bin`, each part its length (u32 LE) first: the
    /// header's RLP, its lean receipts file, then the root chunks (wire form) of the body file
    /// (`testdata/blocks1/body-26547105.rlp`) and of the receipts file, which a reader checks
    /// a file's size against before it reads the file.
    #[test]
    fn the_node_mainnet_fixture_is_current() {
        use alloy_rlp::Encodable;
        let (header, receipts) = mainnet(26_547_105);
        let mut rlp = Vec::new();
        header.encode(&mut rlp);
        let file = encode(&receipts);
        let body = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/blocks1/body-26547105.rlp"
        ))
        .unwrap();
        let root_chunk = |data: &[u8]| {
            let mut last = Vec::new();
            crate::file::file_tree(data, &mut |_, span, p| {
                last = crate::file::chunk_wire(span, p);
                Ok(())
            })
            .unwrap();
            last
        };
        let mut want = Vec::new();
        for part in [rlp, file.clone(), root_chunk(&body), root_chunk(&file)] {
            want.extend((part.len() as u32).to_le_bytes());
            want.extend(part);
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../wasm/tests/blocks1-mainnet.bin"
        );
        if std::env::var_os("E2S_REGENERATE").is_some() {
            std::fs::write(path, &want).unwrap();
        }
        assert!(
            std::fs::read(path).unwrap() == want,
            "{path} is stale: E2S_REGENERATE=1 cargo test -p ethswarm-verify blocks1"
        );
    }

    fn log(n: u8) -> Log {
        Log {
            address: Address::repeat_byte(n),
            data: LogData::new_unchecked(
                vec![B256::repeat_byte(n), B256::repeat_byte(n + 1)],
                Bytes::from(vec![n; n as usize]),
            ),
        }
    }

    fn receipt(tx_type: TxType, status: Eip658Value, gas: u64, logs: Vec<Log>) -> ReceiptEnvelope {
        ReceiptEnvelope::from_typed(
            tx_type,
            Receipt {
                status,
                cumulative_gas_used: gas,
                logs,
            }
            .with_bloom(),
        )
    }

    fn sample() -> Vec<ReceiptEnvelope> {
        vec![
            receipt(TxType::Legacy, Eip658Value::Eip658(true), 21_000, vec![]),
            receipt(
                TxType::Eip1559,
                Eip658Value::Eip658(false),
                80_000,
                vec![log(1), log(2)],
            ),
            receipt(
                TxType::Eip4844,
                Eip658Value::Eip658(true),
                100_000,
                vec![log(3)],
            ),
            receipt(TxType::Eip7702, Eip658Value::Eip658(true), 150_000, vec![]),
        ]
    }

    fn header_for(receipts: &[ReceiptEnvelope]) -> Header {
        Header {
            receipts_root: calculate_receipt_root(receipts),
            logs_bloom: receipts
                .iter()
                .fold(Bloom::ZERO, |acc, r| acc | *r.logs_bloom()),
            ..Default::default()
        }
    }

    #[test]
    fn roundtrip_rebuilds_the_blooms() {
        let receipts = sample();
        let file = encode(&receipts);
        let decoded = decode(&file, usize::MAX).unwrap();
        assert_eq!(decoded, receipts);
        check(&header_for(&receipts), &decoded).unwrap();
        // The bloom is not stored: 256 bytes per receipt less than the canonical encoding.
        let canonical: usize = receipts
            .iter()
            .map(alloy_eips::eip2718::Encodable2718::encode_2718_len)
            .sum();
        assert!(
            file.len() + 4 * 256 - 64 < canonical,
            "{} {canonical}",
            file.len()
        );
    }

    #[test]
    fn empty_block_is_an_empty_list() {
        assert_eq!(encode(&[]), vec![0xc0]);
        assert!(decode(&[0xc0], usize::MAX).unwrap().is_empty());
        check(&header_for(&[]), &[]).unwrap();
    }

    #[test]
    fn receipts_before_byzantium_keep_their_root() {
        let root = b256!("0x1111111111111111111111111111111111111111111111111111111111111111");
        let receipts = vec![receipt(
            TxType::Legacy,
            Eip658Value::PostState(root),
            21_000,
            vec![log(4)],
        )];
        let decoded = decode(&encode(&receipts), usize::MAX).unwrap();
        assert_eq!(decoded, receipts);
        check(&header_for(&receipts), &decoded).unwrap();
    }

    #[test]
    fn non_canonical_and_foreign_bytes_are_refused() {
        let file = encode(&sample());
        // Trailing bytes.
        let mut long = file.clone();
        long.push(0);
        assert!(decode(&long, usize::MAX).is_err());
        // A list header in a longer form than needed: a short list behind a one-byte length.
        let short = encode(&[receipt(
            TxType::Legacy,
            Eip658Value::Eip658(true),
            1,
            vec![],
        )]);
        assert!(short[0] < 0xf8, "a short list");
        let mut wide = vec![0xf8, short.len() as u8 - 1];
        wide.extend_from_slice(&short[1..]);
        assert!(decode(&wide, usize::MAX).is_err());
        // An unknown transaction type.
        let mut bad = encode(&[receipt(
            TxType::Legacy,
            Eip658Value::Eip658(true),
            1,
            vec![],
        )]);
        let at = bad.iter().position(|&b| b == 0x80).unwrap();
        bad[at] = 0x09;
        let e = format!("{:#}", decode(&bad, usize::MAX).unwrap_err());
        assert!(e.contains("unknown transaction type 9"), "{e}");
    }

    #[test]
    fn more_receipts_than_the_block_can_hold_are_refused_unbuilt() {
        // 1,000 of the smallest lean receipt (5 bytes each), for a block whose gas holds 3
        // transactions net of refunds.
        let one = [0xc4, 0x80, 0x80, 0x80, 0xc0];
        let mut file = Vec::new();
        alloy_rlp::Header {
            list: true,
            payload_length: one.len() * 1_000,
        }
        .encode(&mut file);
        (0..1_000).for_each(|_| file.extend_from_slice(&one));
        let header = Header {
            gas_used: 3 * super::super::MIN_TX_GAS,
            ..Header::default()
        };
        let max = super::super::max_transactions(&header);
        assert_eq!(max, 3);
        // Three transfers and a transaction a refund left 13,000 of (before London): four
        // real ones, within the bound of 7 (every one taken at the largest refund).
        let refunded = Header {
            gas_used: 3 * 21_000 + 13_000,
            ..Header::default()
        };
        assert_eq!(super::super::max_transactions(&refunded), 7);
        let e = format!("{:#}", decode(&file, max).unwrap_err());
        assert!(
            e.contains("more lean receipts than the block can hold (at most 3)"),
            "{e}"
        );
        assert_eq!(decode(&file, 1_000).unwrap().len(), 1_000);
    }

    #[test]
    fn wrong_receipts_fail_the_header() {
        let receipts = sample();
        let header = header_for(&receipts);
        let mut other = receipts.clone();
        other.swap(0, 1);
        assert!(
            check(&header, &other)
                .unwrap_err()
                .to_string()
                .contains("receipts root")
        );
        // Same receipts, a header whose bloom says otherwise.
        let header = Header {
            logs_bloom: Bloom::ZERO,
            ..header
        };
        assert!(
            check(&header, &receipts)
                .unwrap_err()
                .to_string()
                .contains("bloom")
        );
    }
}
