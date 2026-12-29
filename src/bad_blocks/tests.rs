//! The whole catalogue written to a Wasp from a made-up honest dataset and read back.

use alloy::consensus::{
    Header, Receipt, ReceiptEnvelope, SignableTransaction, TxEip1559, TxEnvelope, TxType, proofs,
};
use alloy::eips::eip4895::Withdrawal;
use alloy::primitives::{B256, Bloom, Log, U256, keccak256};
use alloy::signers::SignerSync;
use alloy::signers::local::PrivateKeySigner;

use serde_json::json;

use super::cases::{Case, Expect};
use super::*;
use crate::blocks1::beacon::{Fork, VectorTree};
use crate::blocks1::publish::{Planned, Publisher, State};
use crate::wasp::tests::{start_default, tempdir};

const FIRST: u64 = 24_000_000;
const PERIOD: u64 = 1_700;

/// Block `number` at `slot` with one transaction, its receipt and one withdrawal, or empty.
fn block(
    number: u64,
    slot: u64,
    parent: B256,
    empty: bool,
) -> (Header, Body, Vec<ReceiptEnvelope>) {
    let sender = PrivateKeySigner::from_bytes(&B256::repeat_byte(7)).unwrap();
    let tx = TxEip1559 {
        chain_id: 1,
        nonce: number,
        gas_limit: 21_000,
        value: U256::from(5),
        ..Default::default()
    };
    let sig = sender.sign_hash_sync(&tx.signature_hash()).unwrap();
    let receipt = Receipt {
        status: true.into(),
        cumulative_gas_used: 21_000,
        logs: vec![Log::new_unchecked(
            Default::default(),
            vec![B256::repeat_byte(4)],
            Default::default(),
        )],
    };
    let (txs, receipts): (Vec<TxEnvelope>, Vec<ReceiptEnvelope>) = if empty {
        (vec![], vec![])
    } else {
        (
            vec![tx.into_signed(sig).into()],
            vec![ReceiptEnvelope::from_typed(
                TxType::Eip1559,
                receipt.with_bloom(),
            )],
        )
    };
    let w = Withdrawal {
        index: number,
        amount: 9,
        ..Default::default()
    };
    let body = Body {
        transactions: txs,
        ommers: vec![],
        withdrawals: Some(vec![w].into()),
    };
    let header = Header {
        number,
        parent_hash: parent,
        timestamp: 1_606_824_023 + 12 * slot,
        gas_used: 21_000 * receipts.len() as u64,
        transactions_root: proofs::calculate_transaction_root(&body.transactions),
        ommers_hash: body.calculate_ommers_root(),
        withdrawals_root: body.calculate_withdrawals_root(),
        receipts_root: proofs::calculate_receipt_root(&receipts),
        logs_bloom: (receipts.iter()).fold(Bloom::ZERO, |b, r| b | *r.logs_bloom()),
        base_fee_per_gas: Some(7),
        blob_gas_used: Some(0),
        excess_blob_gas: Some(0),
        parent_beacon_block_root: Some(B256::repeat_byte(2)),
        requests_hash: Some(B256::repeat_byte(3)),
        ..Default::default()
    };
    (header, body, receipts)
}

async fn put(bee: &Bee, batch: &B256, key: &PrivateKeySigner, planned: Planned) {
    for f in planned.files {
        bee.upload_file(batch, f.data).await.unwrap();
    }
    for r in planned.records {
        let s = soc::sign(key, r.identifier, r.payload).unwrap();
        bee.upload_soc(batch, &key.address(), &s).await.unwrap();
    }
}

/// An honest dataset of three closed periods of 40 blocks each, one per slot, on a beacon
/// chain made up as the reader's tests make theirs. Every tenth block is empty.
async fn honest(bee: &Bee, batch: &B256, key: &PrivateKeySigner) {
    let mut p = Publisher::new(1, State::default()).unwrap();
    let (mut parent, mut n) = (B256::repeat_byte(0xaa), FIRST);
    let branch: Vec<B256> = (0..12u64).map(|i| keccak256(i.to_be_bytes())).collect();
    for period in PERIOD - 2..=PERIOD {
        let mut roots: Vec<B256> = (0..SLOTS_PER_PERIOD)
            .map(|i| keccak256((i + period).to_be_bytes()))
            .collect();
        for root in &mut roots[..40] {
            let slot = period * SLOTS_PER_PERIOD + (n - FIRST) % 40;
            let (h, b, r) = block(n, slot, parent, n % 10 == 5);
            let planned = p.block(&h, &b, &r).unwrap();
            p.commit(planned.state.clone());
            put(bee, batch, key, planned).await;
            parent = h.hash_slow();
            *root = branch_root(&parent, &branch, Fork::Fulu.execution_gindex()).unwrap();
            n += 1;
        }
        let tree = VectorTree::new(&roots);
        let mut entries = vec![None; SLOTS_PER_PERIOD as usize];
        for (i, e) in entries.iter_mut().enumerate().take(40) {
            *e = Some(Entry {
                beacon_block_root: roots[i],
                roots_branch: tree.branch(i),
                execution_branch: branch.clone(),
            });
        }
        let (next, _, _) = block(n, (period + 1) * SLOTS_PER_PERIOD, parent, true);
        let planned = p.period(&next, period, &entries).unwrap();
        p.commit(planned.state.clone());
        put(bee, batch, key, planned).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_case_ends_as_it_says() {
    let dir = tempdir();
    let bee = start_default(dir.to_path_buf()).await;
    // Three proofs files and their altered copies: the default batch's buckets are too small.
    let batch = bee.buy_batch(100_000_000_000, 24, "bad").await.unwrap();
    let source = PrivateKeySigner::from_bytes(&B256::repeat_byte(5)).unwrap();
    honest(&bee, &batch, &source).await;

    let key = PrivateKeySigner::from_bytes(&B256::repeat_byte(6)).unwrap();
    // `build` itself refuses a case that does not end as it says.
    let segments = build(&bee, source.address(), PERIOD, Some(batch), &key)
        .await
        .unwrap();
    let placed: Vec<_> = segments.iter().flat_map(|s| &s.cases).collect();
    assert_eq!(placed.len(), Case::ALL.len());
    for c in Case::ALL {
        assert_eq!(placed.iter().filter(|p| p.case == *c).count(), 1, "{c:?}");
    }
    // One key per dataset, and segments the explorer's config takes: in order, apart.
    assert!(segments.windows(2).all(|w| w[0].last < w[1].first));
    let mut owners: Vec<_> = segments.iter().map(|s| s.owner).collect();
    owners.push(source.address());
    owners.sort();
    owners.dedup();
    assert_eq!(owners.len(), 4);
    // An empty block has no transaction to change: that case went further down.
    assert!(
        placed
            .iter()
            .all(|p| p.case != Case::TxValue || p.block % 10 != 5)
    );

    // A second run writes the same records again.
    let again = build(&bee, source.address(), PERIOD, Some(batch), &key)
        .await
        .unwrap();
    for (a, b) in segments.iter().zip(&again) {
        assert_eq!((a.owner, a.first, a.last), (b.owner, b.first, b.last));
        for id in [origin_id(1), end_id(1), header_id(1, a.last)] {
            let at = soc::soc_address(&id, &a.owner);
            assert!(bee.get_chunk(&at).await.is_ok());
        }
    }

    let base = json!({ "chain": 1, "owners": { "blocks1": source.address(), "tx1": null } });
    let last = segments[2].last;
    let live = output::live_segment(&base, last, async |_| Ok(FIRST))
        .await
        .unwrap();
    let config: Value =
        serde_json::from_str(&output::config(base, &segments, live).unwrap()).unwrap();
    let list = config["owners"]["blocks1"].as_array().unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(list[3]["first"], last + 1);
    let html = output::html(&segments);
    for p in placed {
        assert!(html.contains(&format!("#/block/{}\"", p.block)));
        assert!(p.case.expect() != Expect::Missing || p.said == "not there");
    }
}

#[tokio::test]
async fn an_ended_live_segment_is_refused() {
    let owner = "0x00000000000000000000000000000000000000aa";
    let base =
        json!({ "chain": 1, "owners": { "blocks1": [{ "owner": owner, "first": 5, "last": 9 }] } });
    let no_read = async |_| anyhow::bail!("not read");
    assert!(output::live_segment(&base, 3, no_read).await.is_err());
    let base = json!({ "chain": 1, "owners": { "blocks1": [{ "owner": owner, "first": 5 }] } });
    let live = output::live_segment(&base, 3, no_read).await.unwrap();
    assert_eq!(live["first"], 5);
}
