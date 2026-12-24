//! A block body checked against its header: the transactions, ommers and withdrawals roots.

use alloy_consensus::{BlockBody, Header, TxEnvelope};
use alloy_rlp::Decodable;
use anyhow::{Context, Result, ensure};

pub type Body = BlockBody<TxEnvelope>;

/// The body in a blocks1 body file (its RLP, nothing after it), refusing more than `max`
/// transactions before decoding any ([`super::max_transactions`] of the block's header).
/// Whether it is the block's is [`check_body`]'s.
pub fn decode_body(file: &[u8], max: usize) -> Result<Body> {
    // The body is `[transactions, ommers, withdrawals?]`: count the first list's items.
    let mut peek = file;
    let outer = alloy_rlp::Header::decode(&mut peek).context("decoding the body")?;
    ensure!(outer.list, "decoding the body: not a list");
    let txs = alloy_rlp::Header::decode(&mut peek).context("decoding the body's transactions")?;
    ensure!(
        txs.list,
        "decoding the body: its transactions are not a list"
    );
    ensure!(
        peek.len() >= txs.payload_length,
        "decoding the body: its transactions are truncated"
    );
    super::at_most_items(&peek[..txs.payload_length], max, "transaction")?;
    let mut buf = file;
    let body = Body::decode(&mut buf).context("decoding the body")?;
    ensure!(buf.is_empty(), "{} bytes after the body", buf.len());
    Ok(body)
}

/// Checks that `body` is the body of `header`: its transactions, ommers and withdrawals hash
/// to the header's roots.
pub fn check_body(header: &Header, body: &Body) -> Result<()> {
    let tx_root = alloy_consensus::proofs::calculate_transaction_root(&body.transactions);
    ensure!(
        tx_root == header.transactions_root,
        "transactions root {tx_root} != header {}",
        header.transactions_root
    );
    let ommers_root = body.calculate_ommers_root();
    ensure!(
        ommers_root == header.ommers_hash,
        "ommers hash {ommers_root} != header {}",
        header.ommers_hash
    );
    let withdrawals_root = body.calculate_withdrawals_root();
    ensure!(
        withdrawals_root == header.withdrawals_root,
        "withdrawals root {withdrawals_root:?} != header {:?}",
        header.withdrawals_root
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::Transaction;
    use alloy_consensus::transaction::SignerRecoverable;

    /// Mainnet block 26,547,105 (types 0, 2, 3 and 4, 16 withdrawals): its header as zbox's
    /// geth served it on 2026-12-03 and its body, RLP of `eth_getBlockByNumber` with full
    /// transactions from the same node on 2026-12-05.
    pub(crate) fn mainnet() -> (Header, Vec<u8>) {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/blocks1");
        let block: alloy::rpc::types::Block = serde_json::from_str(
            &std::fs::read_to_string(format!("{dir}/block-26547105.json")).unwrap(),
        )
        .unwrap();
        let body = std::fs::read(format!("{dir}/body-26547105.rlp")).unwrap();
        (block.header.inner, body)
    }

    #[test]
    fn a_mainnet_body_checks() {
        let (header, file) = mainnet();
        let max = super::super::max_transactions(&header);
        let body = decode_body(&file, max).unwrap();
        check_body(&header, &body).unwrap();
        assert_eq!(body.transactions.len(), 139);
        assert_eq!(body.withdrawals.as_ref().unwrap().len(), 16);
        assert!(body.transactions.iter().all(|t| t.recover_signer().is_ok()));
        assert!(
            body.transactions
                .iter()
                .any(|t| t.authorization_list().is_some())
        );

        // Another block's body, or one transaction dropped, is refused.
        let mut short = body.clone();
        short.transactions.pop();
        assert!(check_body(&header, &short).is_err());
        let mut no_w = body.clone();
        no_w.withdrawals.as_mut().unwrap().pop();
        assert!(check_body(&header, &no_w).is_err());
        // Bytes after the body.
        let mut long = file.clone();
        long.push(0);
        assert!(decode_body(&long, max).is_err());
        // One list item holding two typed transactions back to back: never two transactions.
        {
            use alloy_eips::eip2718::Encodable2718;
            let typed: Vec<_> = body
                .transactions
                .iter()
                .filter(|t| !t.is_legacy())
                .take(2)
                .collect();
            let mut both = typed[0].encoded_2718();
            both.extend(typed[1].encoded_2718());
            let mut txs = Vec::new();
            alloy_rlp::Encodable::encode(&alloy_primitives::Bytes::from(both), &mut txs);
            let mut inner = Vec::new();
            alloy_rlp::Header {
                list: true,
                payload_length: txs.len(),
            }
            .encode(&mut inner);
            inner.extend(&txs);
            inner.extend([0xc0, 0xc0]);
            let mut forged = Vec::new();
            alloy_rlp::Header {
                list: true,
                payload_length: inner.len(),
            }
            .encode(&mut forged);
            forged.extend(&inner);
            let got = decode_body(&forged, 1);
            assert!(
                got.map_or(true, |b| b.transactions.len() <= 1),
                "two from one item"
            );
        }
        // A header whose gas holds fewer transactions than the body lists.
        let e = format!("{:#}", decode_body(&file, 138).unwrap_err());
        assert!(
            e.contains("more transactions than the block can hold"),
            "{e}"
        );
    }
}
