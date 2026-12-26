//! What each kind of control looks for: in a contract's storage (is it one, and who controls
//! it), and in a block's changes (must it be read again). Adding a kind is a variant here, its
//! rule in `ethswarm_verify::control1`, and a new base. The one kind that is not in the storage
//! at a known place, the owner a contract's `owner()` answers, comes from the logs
//! ([`super::chain::Transfers`]) and has no variant here.

use std::collections::BTreeSet;
use std::future::Future;

use alloy::primitives::{Address, B256};
use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::admin::{self, ADMIN_SLOT};
use super::safe::{self, OwnerWalk, Owners};
use super::{KindRule, ownable};

/// What a run of blocks did to one account's storage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    /// The slots written, whatever they hold in the end.
    pub slots: BTreeSet<B256>,
    /// What slot 0 was set to, each value it had after a transaction.
    pub slot0: BTreeSet<B256>,
    /// The account was deleted.
    pub gone: bool,
}

impl Touched {
    pub fn merge(&mut self, later: Touched) {
        self.slots.extend(later.slots);
        self.slot0.extend(later.slot0);
        self.gone |= later.gone;
    }
}

/// How a contract of a kind stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum Standing {
    /// It has controllers, all listed.
    Whole = 0,
    /// It is one by its storage, but its list of controllers is none; any change of its
    /// storage has it read again.
    Broken = 1,
    /// Nobody has set it up yet; read again as `Broken`.
    NotSetUp = 2,
}

impl Standing {
    pub fn from_u8(v: u8) -> Option<Self> {
        [Self::Whole, Self::Broken, Self::NotSetUp]
            .into_iter()
            .find(|s| *s as u8 == v)
    }
}

/// A contract of a kind as its storage has it at one block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub standing: Standing,
    /// Empty unless [`Standing::Whole`].
    pub controllers: Vec<Address>,
}

/// The slots by which a contract is found to be of a kind.
pub const MARKS: [B256; 2] = [safe::SINGLETON_SLOT, ADMIN_SLOT];

/// The kinds found in the storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detector {
    Safe,
    ProxyAdmin,
}

impl Detector {
    pub const ALL: [Detector; 2] = [Detector::Safe, Detector::ProxyAdmin];

    pub fn rule(self) -> KindRule {
        match self {
            Detector::Safe => KindRule {
                kind: super::SAFE_OWNER,
                rule: safe::RULE,
            },
            Detector::ProxyAdmin => KindRule {
                kind: super::PROXY_ADMIN,
                rule: admin::RULE,
            },
        }
    }

    pub fn kind(self) -> u8 {
        self.rule().kind
    }

    /// Whether a contract with these values of [`MARKS`] is worth reading: the seed reads
    /// those slots of every contract.
    pub fn marked(self, [slot0, admin]: &[B256; 2]) -> bool {
        match self {
            Detector::Safe => safe::singleton(slot0).is_some(),
            Detector::ProxyAdmin => admin::admin(admin).is_some(),
        }
    }

    /// Whether these changes can have made the contract one of the kind, ended that, or
    /// changed who controls it: only then is it read again. `known`: as it was before.
    pub fn concerns(self, t: &Touched, known: Option<&Reading>) -> bool {
        match (self, known) {
            (Detector::Safe, None) => t.slot0.iter().any(|v| safe::singleton(v).is_some()),
            (Detector::ProxyAdmin, known) => {
                t.slots.contains(&ADMIN_SLOT) || (t.gone && known.is_some())
            }
            (Detector::Safe, Some(r)) => {
                t.gone
                    || t.slots.contains(&safe::SINGLETON_SLOT)
                    || match r.standing {
                        // Every slot the walk read: a change of the list changes one of them.
                        Standing::Whole => std::iter::once(&safe::SENTINEL)
                            .chain(&r.controllers)
                            .any(|a| t.slots.contains(&safe::owner_slot(a))),
                        _ => !t.slots.is_empty(),
                    }
            }
        }
    }

    /// Reads a contract with `slot`: `None` if it is not one of the kind.
    pub async fn read<F, Fut>(self, slot: F) -> Result<Option<Reading>>
    where
        F: Fn(B256) -> Fut,
        Fut: Future<Output = Result<B256>>,
    {
        match self {
            Detector::Safe => {
                if safe::singleton(&slot(safe::SINGLETON_SLOT).await?).is_none() {
                    return Ok(None);
                }
                let mut walk = OwnerWalk::default();
                let owners = loop {
                    if let Some(done) = walk.next(&slot(walk.slot()).await?) {
                        break done;
                    }
                };
                Ok(Some(match owners {
                    Owners::List(controllers) => Reading {
                        standing: Standing::Whole,
                        controllers,
                    },
                    Owners::Broken => none(Standing::Broken),
                    Owners::NotSetUp => none(Standing::NotSetUp),
                }))
            }
            Detector::ProxyAdmin => Ok(admin::admin(&slot(ADMIN_SLOT).await?).map(one)),
        }
    }
}

/// A contract with one controller.
pub fn one(controller: Address) -> Reading {
    Reading {
        standing: Standing::Whole,
        controllers: vec![controller],
    }
}

fn none(standing: Standing) -> Reading {
    Reading {
        standing,
        controllers: Vec::new(),
    }
}

/// The kinds and rules of an index this build writes, ascending.
pub fn kinds() -> Vec<KindRule> {
    let owner = KindRule {
        kind: super::OWNER,
        rule: ownable::RULE,
    };
    Detector::ALL
        .map(Detector::rule)
        .into_iter()
        .chain([owner])
        .collect()
}
