//! Reading an account of a published state1 base (docs/state1.md, *Reading an account*)
//! through the reader's step API (`ethswarm_verify::state1::step`), as the wasm module does,
//! with records fetched from a Bee node and the header from the RPC node.

use crate::swarm::bee::Bee;
use crate::swarm::soc;
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::state1::account::Account;
use ethswarm_verify::state1::records::Origin;
use ethswarm_verify::state1::step::{Need, OpenBase, StateRead};

/// What a read proved: the base's block and state root, and the account or its absence.
pub struct Read {
    pub origin: Origin,
    pub state_root: B256,
    pub account: Option<Account>,
}

/// The payload of record `id`, a SOC of `owner`, checked against its signature.
async fn fetch(bee: &Bee, owner: Address, id: B256) -> Result<Vec<u8>> {
    let address = soc::soc_address(&id, &owner);
    let raw = bee
        .get_chunk(&address)
        .await
        .with_context(|| format!("fetching state1 record {id} (chunk {address})"))?;
    soc::verify(&raw, &address, &owner)
        .with_context(|| format!("state1 record {id} (chunk {address})"))
}

/// Proves the account at `address`, or its absence, in the base `owner` published on
/// `chain`. The base's block header comes from `provider` and is verified against the hash
/// the origin names; its state root is what the read proves against.
pub async fn account(
    provider: &impl Provider,
    bee: &Bee,
    owner: Address,
    chain: u64,
    address: Address,
) -> Result<Read> {
    let mut open = OpenBase::new(chain);
    let mut header = None;
    let base = loop {
        // As soon as the origin is fed, its header is verified (docs/state1.md, step 1).
        if header.is_none()
            && let Some(origin) = open.origin()
        {
            header = Some(verified_root(provider, &origin).await?);
        }
        match open.next()? {
            Need::Done(base) => break base,
            Need::Record(id) => open.feed(id, fetch(bee, owner, id).await?)?,
        }
    };
    let state_root = match header {
        Some(root) => root,
        None => verified_root(provider, &base.origin).await?,
    };
    let origin = base.origin.clone();
    let mut read = StateRead::at(base, state_root, &address.0.0);
    let account = loop {
        match read.next()? {
            Need::Done(a) => break a,
            Need::Record(id) => read.feed(id, fetch(bee, owner, id).await?)?,
        }
    };
    Ok(Read {
        origin,
        state_root,
        account,
    })
}

/// Header `origin.block` from `provider`, verified, with the origin's hash: its state root.
async fn verified_root(provider: &impl Provider, origin: &Origin) -> Result<B256> {
    let b = crate::chain::fetch_verified_block(provider, origin.block).await?;
    ensure!(
        b.hash == origin.block_hash,
        "the state1 origin names block {} with hash {}; the chain has {}",
        origin.block,
        origin.block_hash,
        b.hash
    );
    Ok(b.header.state_root)
}
