//! The reader as steps, for callers that fetch on their own schedule (the tool's async
//! client, the wasm module whose JavaScript does the I/O): no callback crosses into the
//! caller. Each step asks for one record by its identifier with [`Need::Record`]; the caller
//! fetches it (checking the SOC against the dataset's owner) and hands its payload to
//! `feed`, until the step answers with [`Need::Done`].
//!
//! Two steps, as in docs/state1.md, *Reading an account*:
//! - [`OpenBase`]: the origin, the head of the origin's block and the crown, giving a
//!   [`Base`]. The caller verifies header `origin.block` and checks its hash is
//!   `origin.block_hash` (docs/state1.md, step 1): as soon as the origin is fed, since it
//!   names both (`next` then asks for the head), or once the base is open. That header's
//!   state root is what the read proves against.
//! - [`StateRead`]: one account, or its absence, at that state root.
//!
//! A step keeps only the records it asked for, and runs the reader of [`super::read`] over
//! them: each run stops at the first record not fed yet, which is what `next` asks for.
//! A caller may fetch ahead (the head and the crown once the origin names the block, or in
//! the mainnet cut the path record and the bucket, whose identifiers `id::path` and
//! `id::bucket` give), but feeds each record when `next` asks for it. `feed` runs it at once, so a record that the read can check on
//! arrival (a node record against the reference its parent holds, a record's own format) is
//! refused by the `feed` that brings it. The records on the path from the bucket up are
//! checked together, by the root they rebuild, when the last one arrives: nothing is
//! answered before that.
//!
//! A refusal is one of two kinds, which [`read_over`] tells apart:
//! - A record refused on arrival is not kept: the caller may fetch it again elsewhere and
//!   feed that copy.
//! - A rebuilt root that does not match the state root cannot say which record was wrong.
//!   The read is over: the step drops every record it holds, and `next` starts again from
//!   the first, which the caller fetches from other sources.
//!
//! Each step runs the read from its first record, so a read of n records runs it about 2n
//! times; reads are short (the mainnet cut's open is five records, a read seven to about
//! fifteen), so this is kept simple.

use super::account::Account;
use super::read::{Base, RootMismatch};
use super::records::MAX_RECORD;
use alloy_primitives::{B256, keccak256};
use anyhow::{Result, bail, ensure};
use std::collections::HashMap;

/// What a step needs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need<T> {
    /// The payload of the record with this identifier.
    Record(B256),
    /// The step's answer.
    Done(T),
}

/// The identifier a run of the reader stopped at: not fed yet.
#[derive(Debug)]
struct Missing(B256);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "state1: record {} not fed yet", self.0)
    }
}

impl std::error::Error for Missing {}

/// The records a step has been fed, and the reader run over them.
#[derive(Debug, Clone, Default)]
struct Fed {
    records: HashMap<B256, Vec<u8>>,
}

impl Fed {
    fn run<T>(&self, read: impl FnOnce(&mut super::read::Fetch) -> Result<T>) -> Result<Need<T>> {
        let mut fetch = |id: B256| -> Result<Vec<u8>> {
            match self.records.get(&id) {
                Some(p) => Ok(p.clone()),
                None => Err(Missing(id).into()),
            }
        };
        match read(&mut fetch) {
            Ok(t) => Ok(Need::Done(t)),
            Err(e) => match e.downcast_ref::<Missing>() {
                Some(Missing(id)) => Ok(Need::Record(*id)),
                None => Err(e),
            },
        }
    }

    /// Stores `payload` as `id` if `id` is what `next` asks for, then runs the read again so
    /// that what can be checked now is.
    fn feed<T>(
        &mut self,
        id: B256,
        payload: Vec<u8>,
        next: impl Fn(&Self) -> Result<Need<T>>,
    ) -> Result<()> {
        // Before the read runs again: no oversized payload is held even briefly.
        ensure!(
            payload.len() <= MAX_RECORD,
            "state1: a record of {} bytes",
            payload.len()
        );
        match next(self)? {
            Need::Record(want) if want == id => {}
            Need::Record(want) => bail!("state1: fed record {id}, the read needs {want}"),
            Need::Done(_) => bail!("state1: fed record {id} to a finished read"),
        }
        self.records.insert(id, payload);
        if let Err(e) = next(self) {
            if read_over(&e) {
                self.records.clear();
            } else {
                self.records.remove(&id);
            }
            return Err(e);
        }
        Ok(())
    }
}

/// Whether an error of `feed` ends the read: the records rebuild another root. The step has
/// dropped its records, and `next` asks for the first again. Any other refusal concerns the
/// record just fed, which was not kept.
pub fn read_over(e: &anyhow::Error) -> bool {
    e.is::<RootMismatch>()
}

/// Opening a base, step by step ([`Base::open`]).
#[derive(Debug, Clone)]
pub struct OpenBase {
    chain: u64,
    fed: Fed,
}

impl OpenBase {
    pub fn new(chain: u64) -> Self {
        Self {
            chain,
            fed: Fed::default(),
        }
    }

    /// The next record to fetch, or the opened base.
    pub fn next(&self) -> Result<Need<Base>> {
        self.fed.run(|fetch| Base::open(self.chain, fetch))
    }

    /// Hands over the payload of the record `next` asked for. Fails if it is not that
    /// record, or if the read refuses it.
    pub fn feed(&mut self, id: B256, payload: Vec<u8>) -> Result<()> {
        let chain = self.chain;
        self.fed
            .feed(id, payload, |fed| fed.run(|fetch| Base::open(chain, fetch)))
    }
}

/// Reading one account of a base, step by step ([`Base::account`]).
#[derive(Debug, Clone)]
pub struct StateRead {
    base: Base,
    state_root: B256,
    key: B256,
    fed: Fed,
}

impl StateRead {
    /// A read of the account with this key hash, proved against `state_root`: the state
    /// root of header `base.origin.block`, which the caller has verified.
    pub fn new(base: Base, state_root: B256, key: B256) -> Self {
        Self {
            base,
            state_root,
            key,
            fed: Fed::default(),
        }
    }

    /// A read of the account at this address.
    pub fn at(base: Base, state_root: B256, address: &[u8; 20]) -> Self {
        Self::new(base, state_root, keccak256(address))
    }

    /// The next record to fetch, or the account (`None`: proved absent).
    pub fn next(&self) -> Result<Need<Option<Account>>> {
        read(&self.base, self.state_root, &self.key, &self.fed)
    }

    /// Hands over the payload of the record `next` asked for. Fails if it is not that
    /// record, or if the read refuses it.
    pub fn feed(&mut self, id: B256, payload: Vec<u8>) -> Result<()> {
        let (base, root, key) = (&self.base, self.state_root, self.key);
        self.fed
            .feed(id, payload, |fed| read(base, root, &key, fed))
    }
}

fn read(base: &Base, root: B256, key: &B256, fed: &Fed) -> Result<Need<Option<Account>>> {
    fed.run(|fetch| base.account(root, key, fetch))
}
