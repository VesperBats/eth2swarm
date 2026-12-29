//! The cases: what each one alters, and what the explorer's reader must say of it.

use alloy::consensus::{
    Eip658Value, Header, Receipt, ReceiptEnvelope, Signed, TxEnvelope, TxReceipt, TxType,
};
use alloy::primitives::{Address, U256, keccak256};
use alloy::rlp::Encodable;
use anyhow::{Context, Result};
use ethswarm_verify::blocks1::max_transactions;

use super::Honest;
use crate::blocks1::codec::{Codec, max_window};
use crate::blocks1::layout::HeaderRecord;
use crate::blocks1::pack::{Compression, pack};
use crate::blocks1::receipts;

/// How reading a case ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expect {
    Verifies,
    /// Refused, the message holding this.
    Refused(&'static str),
    /// A record or file that is not there.
    Missing,
}

macro_rules! cases {
    ($($name:ident, $id:literal, $title:literal, $what:literal, $expect:expr;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Case { $($name),* }

        impl Case {
            #[cfg(test)]
            pub const ALL: &[Case] = &[$(Case::$name),*];
            /// Its name in links, files and messages.
            pub fn id(self) -> &'static str { match self { $(Case::$name => $id),* } }
            pub fn title(self) -> &'static str { match self { $(Case::$name => $title),* } }
            /// What was done to the block.
            pub fn what(self) -> &'static str { match self { $(Case::$name => $what),* } }
            pub fn expect(self) -> Expect { use Expect::*; match self { $(Case::$name => $expect),* } }
        }
    };
}

cases! {
    OriginHash, "origin-hash", "Origin record names a wrong first block hash",
        "The dataset's origin record gives a made-up hash for its first block. No reader compares it: the block is proven on its own.",
        Verifies;
    EndHash, "end-hash", "End record names a wrong last block hash",
        "The dataset's end record gives a made-up hash for its last block, so none of its blocks can be read.",
        Refused("end record names");
    OutsidePeriod, "outside-period", "Block outside its period record",
        "The period record says that the period starts one block later.",
        Refused("holds blocks");
    WrongBlock, "wrong-block", "Record of another block",
        "The header record holds the parent block's number.",
        Refused("holds the header of block");
    RecordCut, "record-cut", "Record cut short",
        "The header record's last 40 bytes are missing.",
        Refused("record truncated");
    AnchorKind, "anchor-kind", "Unknown kind of proof",
        "The header record names a kind of proof that this version does not support.",
        Refused("anchor kind 2");
    Timestamp, "timestamp", "Timestamp between two slots",
        "The header's timestamp is one second late.",
        Refused("not on a slot boundary");
    HeaderField, "header-field", "Header changed",
        "The header's fee recipient is replaced by 0x…dEaD, so its hash is no longer the block's.",
        Refused("the execution branch leads to");
    ProofEmpty, "proof-empty", "No proof for the block",
        "The block's entry in the period's proofs file is empty.",
        Refused("has no entry for slot");
    ProofWrong, "proof-wrong", "Proof leads elsewhere",
        "One hash of the block's proof is changed, so it does not lead to the root the light client verified.",
        Refused("block summary root");
    ProofPadding, "proof-padding", "Stray bytes after the proof",
        "The unused end of the block's proof entry is not zero.",
        Refused("entry padding is not zero");
    TxValue, "tx-value", "Transaction changed",
        "One transaction sends 1 ETH more than it did.",
        Refused("transactions root");
    Ommer, "ommer", "Uncle added",
        "The body lists an uncle block that the header does not commit to.",
        Refused("ommers hash");
    Withdrawal, "withdrawal", "Withdrawal changed",
        "One validator withdrawal is 1 Gwei larger than it was.",
        Refused("withdrawals root");
    BodyTail, "body-tail", "Bytes after the body",
        "The body file has four more bytes at its end.",
        Refused("bytes after the body");
    BodyCount, "body-count", "Too many transactions",
        "The body file lists more transactions than the block's gas allows.",
        Refused("more transactions than the block can hold");
    ZstdCut, "zstd-cut", "Compressed file damaged",
        "The compressed body file is cut in half.",
        Refused("zstd file");
    ZstdLonger, "zstd-longer", "Compressed file unpacks to more",
        "The record says that the body is one byte shorter than it is.",
        Refused("decodes to more than");
    ZstdShorter, "zstd-shorter", "Compressed file unpacks to less",
        "The record says that the body is one byte longer than it is.",
        Refused("its record names");
    ReceiptStatus, "receipt-status", "Receipt changed",
        "A transaction that succeeded is shown as failed in its receipt.",
        Refused("receipts root");
    ReceiptsCut, "receipts-cut", "Receipts cut short",
        "The receipts file's last 10 bytes are missing.",
        Refused("lean receipts");
    ReceiptsCount, "receipts-count", "One receipt too many",
        "The last receipt is listed twice.",
        Refused("more lean receipts than the block can hold");
    HeaderMissing, "header-missing", "Header record missing",
        "The block's header record was never uploaded.",
        Missing;
    BodyMissing, "body-missing", "Body missing",
        "The header record names a body file that was never uploaded.",
        Missing;
    ReceiptsMissing, "receipts-missing", "Receipts missing",
        "The header record names a receipts file that was never uploaded.",
        Missing;
    Control, "control", "Good block, for comparison",
        "Copied unchanged.",
        Verifies;
}

impl Case {
    /// The cases on single blocks, in block order.
    pub const MAIN: &[Case] = &[
        Case::OutsidePeriod,
        Case::WrongBlock,
        Case::RecordCut,
        Case::AnchorKind,
        Case::Timestamp,
        Case::HeaderField,
        Case::ProofEmpty,
        Case::ProofWrong,
        Case::ProofPadding,
        Case::TxValue,
        Case::Ommer,
        Case::Withdrawal,
        Case::BodyTail,
        Case::BodyCount,
        Case::ZstdCut,
        Case::ZstdLonger,
        Case::ZstdShorter,
        Case::ReceiptStatus,
        Case::ReceiptsCut,
        Case::ReceiptsCount,
        Case::HeaderMissing,
        Case::BodyMissing,
        Case::ReceiptsMissing,
        Case::Control,
    ];
}

/// A block's altered record, and the files that replace the ones it names.
pub(crate) struct Forged {
    pub record: HeaderRecord,
    pub body: Option<(Vec<u8>, Codec)>,
    pub receipts: Option<(Vec<u8>, Codec)>,
}

/// Block `h` altered for `case`; `None` when the block has nothing the case could alter.
pub(crate) fn forge(case: Case, h: &Honest) -> Result<Option<Forged>> {
    let mut f = Forged {
        record: h.v.record.clone(),
        body: None,
        receipts: None,
    };
    let plain = |data: Vec<u8>| Some((data, Codec::None));
    let raw_body = || alloy::rlp::encode(&h.body);
    let absent = |what: &str| keccak256(format!("bad-blocks: no {what} here"));
    match case {
        Case::WrongBlock => f.record.header.number -= 1,
        Case::Timestamp => f.record.header.timestamp += 1,
        Case::HeaderField => {
            f.record.header.beneficiary = Address::left_padding_from(&[0xde, 0xad])
        }
        Case::TxValue => {
            let mut body = h.body.clone();
            let Some(tx) = body.transactions.iter_mut().find_map(|tx| {
                let more = raised(tx)?;
                Some((tx, more))
            }) else {
                return Ok(None);
            };
            *tx.0 = tx.1;
            f.body = plain(alloy::rlp::encode(&body));
        }
        Case::Ommer => {
            let mut body = h.body.clone();
            body.ommers.push(Header::default());
            f.body = plain(alloy::rlp::encode(&body));
        }
        Case::Withdrawal => {
            let mut body = h.body.clone();
            let Some(w) = body.withdrawals.as_mut().and_then(|w| w.0.first_mut()) else {
                return Ok(None);
            };
            w.amount += 1;
            f.body = plain(alloy::rlp::encode(&body));
        }
        Case::BodyTail => f.body = plain([raw_body(), vec![0; 4]].concat()),
        Case::BodyCount => {
            // `[[0x80, …], ommers, withdrawals]`: items as small as they get.
            let txs = vec![0x80; max_transactions(&h.v.header) + 1];
            let mut inner = Vec::new();
            list_header(txs.len(), &mut inner);
            inner.extend(txs);
            h.body.ommers.encode(&mut inner);
            if let Some(w) = &h.body.withdrawals {
                w.encode(&mut inner);
            }
            let mut file = Vec::new();
            list_header(inner.len(), &mut file);
            file.extend(inner);
            f.body = plain(file);
        }
        Case::ZstdCut | Case::ZstdLonger | Case::ZstdShorter => {
            let (mut data, codec) = pack(Compression::Zstd, raw_body())?;
            let length = codec.length().context("a zstd file without a length")?;
            let length = match case {
                // The smaller length must still allow the frame's window, or it is refused for
                // that (a body of 2^k + 1 bytes).
                Case::ZstdLonger if max_window(length - 1) < u64::from(length) => return Ok(None),
                Case::ZstdLonger => length - 1,
                Case::ZstdShorter => length + 1,
                _ => {
                    data.truncate(data.len() / 2);
                    length
                }
            };
            f.body = Some((data, Codec::Zstd { length }));
        }
        Case::ReceiptStatus => {
            let mut rs = h.receipts.clone();
            let ok = Eip658Value::Eip658(true);
            let Some(r) = rs.iter_mut().find(|r| r.status_or_post_state() == ok) else {
                return Ok(None);
            };
            *r = failed(r);
            f.receipts = plain(receipts::encode(&rs));
        }
        Case::ReceiptsCut => {
            let mut data = receipts::encode(&h.receipts);
            if data.len() <= 20 {
                return Ok(None);
            }
            data.truncate(data.len() - 10);
            f.receipts = plain(data);
        }
        Case::ReceiptsCount => {
            let mut rs = h.receipts.clone();
            let Some(last) = rs.last().cloned() else {
                return Ok(None);
            };
            rs.push(last);
            f.receipts = plain(receipts::encode(&rs));
        }
        Case::BodyMissing => f.record.body.reference = absent("body"),
        Case::ReceiptsMissing => f.record.receipts.reference = absent("receipts"),
        // The record's bytes ([`payload`]), the proofs ([`forge_entry`]), the period record,
        // or nothing at all.
        Case::RecordCut
        | Case::AnchorKind
        | Case::HeaderMissing
        | Case::ProofEmpty
        | Case::ProofWrong
        | Case::ProofPadding
        | Case::OutsidePeriod
        | Case::OriginHash
        | Case::EndHash
        | Case::Control => {}
    }
    Ok(Some(f))
}

/// The header record's bytes as `case` stores them; `None`: not at all.
pub(crate) fn payload(case: Case, mut encoded: Vec<u8>) -> Option<Vec<u8>> {
    match case {
        Case::HeaderMissing => return None,
        Case::RecordCut => encoded.truncate(encoded.len() - 40),
        // After `"E2S" ‖ version ‖ kind`.
        Case::AnchorKind => encoded[5] = 2,
        _ => {}
    }
    Some(encoded)
}

/// The block's 1,024-byte entry in the proofs file as `case` stores it.
pub(crate) fn forge_entry(case: Case, entry: &mut [u8]) {
    match case {
        Case::ProofEmpty => entry.fill(0),
        // The first hash of the branch to the period's root, after the beacon block root.
        Case::ProofWrong => entry[32] ^= 1,
        Case::ProofPadding => *entry.last_mut().expect("1,024 bytes") = 1,
        _ => {}
    }
}

fn list_header(payload_length: usize, out: &mut Vec<u8>) {
    alloy::rlp::Header {
        list: true,
        payload_length,
    }
    .encode(out);
}

/// `tx` sending 1 ETH more under the signature it had; `None` for the types left alone.
fn raised(tx: &TxEnvelope) -> Option<TxEnvelope> {
    let more = U256::from(10).pow(U256::from(18));
    macro_rules! raise {
        ($signed:expr) => {{
            let mut t = $signed.tx().clone();
            t.value += more;
            Signed::new_unhashed(t, *$signed.signature()).into()
        }};
    }
    Some(match tx {
        TxEnvelope::Legacy(s) => raise!(s),
        TxEnvelope::Eip2930(s) => raise!(s),
        TxEnvelope::Eip1559(s) => raise!(s),
        _ => return None,
    })
}

/// `r` with the status "failed".
fn failed(r: &ReceiptEnvelope) -> ReceiptEnvelope {
    let tx_type: TxType = r.tx_type();
    let receipt = Receipt {
        status: Eip658Value::Eip658(false),
        cumulative_gas_used: r.cumulative_gas_used(),
        logs: r.logs().to_vec(),
    };
    ReceiptEnvelope::from_typed(tx_type, receipt.with_bloom())
}
