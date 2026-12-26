//! Kind 1, the owners of a Safe (`docs/control-index.md`, "Kind 1").
//!
//! A Safe is a proxy whose storage says what it is, in every version from 1.0.0 to 1.5.0: slot
//! 0 holds its singleton (the contract its code runs), slot 2 the owners, slot 3 how many they
//! are and slot 4 the threshold. The owners are a linked list in a mapping: `owners[0x1]` is
//! the first, `owners[a]` the one after `a`, and the last points back to `0x1`.
//!
//! [`OwnerWalk`] is the one place that decides which owner lists count: the base builder walks
//! a database with it, the follower a node. A reader checks one owner without a walk
//! ([`check`]) as the Safe's own `isOwner` does: `owners[a]` is not zero. In a Safe that is so
//! exactly for the addresses on the list; a contract that only looks like one can have a link
//! outside of its list, or no list, and still pass.

use alloy_primitives::{Address, B256, U256, address, keccak256};

/// The version of the rule: [`SINGLETONS`], the slots and [`MAX_OWNERS`]. Any change of them
/// is a new version.
pub const RULE: u16 = 1;

/// What the list of owners starts from and ends at. It is not an owner.
pub const SENTINEL: Address = address!("0x0000000000000000000000000000000000000001");

/// A list longer than this is not walked to its end: the contract gives no entry. No Safe
/// comes near it (each owner costs a transaction's gas); it bounds the walk over a contract
/// that only looks like one.
pub const MAX_OWNERS: usize = 4096;

/// A listed singleton: the address in a Safe's slot 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Singleton {
    pub address: Address,
    pub version: &'static str,
    /// The variant that emits an event for each transaction, made for L2s.
    pub l2: bool,
}

const fn s(address: Address, version: &'static str, l2: bool) -> Singleton {
    Singleton {
        address,
        version,
        l2,
    }
}

/// The singletons safe-global/safe-deployments lists for Ethereum mainnet (its canonical and
/// eip155 deployments, read on 2026-12-26). A Safe on any other singleton is not covered.
pub const SINGLETONS: [Singleton; 11] = [
    s(
        address!("0xb6029EA3B2c51D09a50B53CA8012FeEB05bDa35A"),
        "1.0.0",
        false,
    ),
    s(
        address!("0x34CfAC646f301356fAa8B21e94227e3583Fe3F5F"),
        "1.1.1",
        false,
    ),
    s(
        address!("0x6851D6fDFAfD08c0295C392436245E5bc78B0185"),
        "1.2.0",
        false,
    ),
    s(
        address!("0xd9Db270c1B5E3Bd161E8c8503c55cEABeE709552"),
        "1.3.0",
        false,
    ),
    s(
        address!("0x69f4D1788e39c87893C980c06EdF4b7f686e2938"),
        "1.3.0",
        false,
    ),
    s(
        address!("0x3E5c63644E683549055b9Be8653de26E0B4CD36E"),
        "1.3.0",
        true,
    ),
    s(
        address!("0xfb1bffC9d739B8D520DaF37dF666da4C687191EA"),
        "1.3.0",
        true,
    ),
    s(
        address!("0x41675C099F32341bf84BFc5382aF534df5C7461a"),
        "1.4.1",
        false,
    ),
    s(
        address!("0x29fcB43b46531BcA003ddC8FCB67FFE91900C762"),
        "1.4.1",
        true,
    ),
    s(
        address!("0xFf51A5898e281Db6DfC7855790607438dF2ca44b"),
        "1.5.0",
        false,
    ),
    s(
        address!("0xEdd160fEBBD92E350D4D398fb636302fccd67C7e"),
        "1.5.0",
        true,
    ),
];

/// The singleton's slot.
pub const SINGLETON_SLOT: B256 = B256::ZERO;

fn position(n: u64) -> B256 {
    B256::from(U256::from(n))
}

/// The slot of the number of owners.
pub fn count_slot() -> B256 {
    position(3)
}

/// The slot of the threshold.
pub fn threshold_slot() -> B256 {
    position(4)
}

/// The slot of `owners[a]`.
pub fn owner_slot(a: &Address) -> B256 {
    let mut buf = [0u8; 64];
    buf[12..32].copy_from_slice(a.as_slice());
    buf[63] = 2;
    keccak256(buf)
}

/// A slot's value read as an address: `None` with anything above its low 20 bytes.
fn as_address(v: &B256) -> Option<Address> {
    v[..12]
        .iter()
        .all(|b| *b == 0)
        .then(|| Address::from_slice(&v[12..]))
}

/// The listed singleton slot 0's value `v` names. The whole word counts: a proxy writes it
/// from an address alone.
pub fn singleton(v: &B256) -> Option<&'static Singleton> {
    let a = as_address(v)?;
    SINGLETONS.iter().find(|s| s.address == a)
}

/// Whether `a` can be an owner at all: the zero address and the sentinel cannot, although
/// `owners[0x1]` is set in every Safe.
pub fn can_own(a: &Address) -> bool {
    !a.is_zero() && *a != SENTINEL
}

/// What walking a list of owners ends with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owners {
    /// The owners, in list order.
    List(Vec<Address>),
    /// `owners[0x1]` is zero: a proxy nobody has set up.
    NotSetUp,
    /// No list: it ends in a zero or a value that is no address, comes back to an owner it
    /// had, names nobody, or is longer than [`MAX_OWNERS`].
    Broken,
}

impl Owners {
    /// The owners the index lists: none but for a whole list.
    pub fn list(self) -> Vec<Address> {
        match self {
            Owners::List(l) => l,
            _ => Vec::new(),
        }
    }
}

/// Walks a list of owners, one slot at a time: read [`OwnerWalk::slot`], hand its value to
/// [`OwnerWalk::next`], until that gives the result.
#[derive(Debug, Clone)]
pub struct OwnerWalk {
    at: Address,
    owners: Vec<Address>,
    seen: std::collections::HashSet<Address>,
}

impl Default for OwnerWalk {
    fn default() -> Self {
        Self {
            at: SENTINEL,
            owners: Vec::new(),
            seen: Default::default(),
        }
    }
}

impl OwnerWalk {
    pub fn slot(&self) -> B256 {
        owner_slot(&self.at)
    }

    pub fn next(&mut self, value: &B256) -> Option<Owners> {
        let first = self.owners.is_empty();
        if first && value.is_zero() {
            return Some(Owners::NotSetUp);
        }
        let Some(a) = as_address(value) else {
            return Some(Owners::Broken);
        };
        if a == SENTINEL && !first {
            return Some(Owners::List(std::mem::take(&mut self.owners)));
        }
        if !can_own(&a) || self.owners.len() == MAX_OWNERS || !self.seen.insert(a) {
            return Some(Owners::Broken);
        }
        self.owners.push(a);
        self.at = a;
        None
    }

    /// The whole walk over `read(slot)`.
    pub fn run<E>(mut read: impl FnMut(&B256) -> Result<B256, E>) -> Result<Owners, E> {
        let mut w = Self::default();
        loop {
            if let Some(done) = w.next(&read(&w.slot())?) {
                return Ok(done);
            }
        }
    }
}

/// The slots a reader proves to check that `owner` owns a Safe, in the order [`check`] takes
/// their values: the singleton, `owners[owner]`, the number of owners, the threshold.
pub fn check_slots(owner: &Address) -> [B256; 4] {
    [
        SINGLETON_SLOT,
        owner_slot(owner),
        count_slot(),
        threshold_slot(),
    ]
}

/// What the proven values of [`check_slots`] say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// `owner` is on the list of a Safe on a listed singleton.
    Owner {
        singleton: &'static Singleton,
        owners: U256,
        threshold: U256,
    },
    /// Slot 0 names no listed singleton: not a Safe this rule knows.
    NotListed,
    /// A Safe on a listed singleton, and `owner` is not on its list.
    NotOwner { singleton: &'static Singleton },
}

/// Whether `owner` owns the contract with these proven values.
pub fn check(owner: &Address, values: &[B256; 4]) -> Check {
    let [slot0, next, owners, threshold] = values;
    let Some(singleton) = singleton(slot0) else {
        return Check::NotListed;
    };
    // Every Safe that is set up has an owner and a threshold.
    if !can_own(owner) || next.is_zero() || owners.is_zero() || threshold.is_zero() {
        return Check::NotOwner { singleton };
    }
    Check::Owner {
        singleton,
        owners: U256::from_be_bytes(owners.0),
        threshold: U256::from_be_bytes(threshold.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn a(n: u8) -> Address {
        Address::repeat_byte(n)
    }

    fn walk(links: &[(Address, B256)]) -> Owners {
        let m: HashMap<B256, B256> = links.iter().map(|(k, v)| (owner_slot(k), *v)).collect();
        OwnerWalk::run(|s| Ok::<_, ()>(m.get(s).copied().unwrap_or_default())).unwrap()
    }

    fn w(x: Address) -> B256 {
        x.into_word()
    }

    #[test]
    fn owner_slots_are_solidity_s() {
        // owners[0x1] of a Safe: keccak256(1 ‖ 2), as every Safe tool reads it.
        assert_eq!(
            owner_slot(&SENTINEL).to_string(),
            "0xe90b7bceb6e7df5418fb78d8ee546e97c83a08bbccc01a0644d599ccd2a7c2e0"
        );
    }

    #[test]
    fn a_list_is_walked_in_its_order() {
        let l = walk(&[(SENTINEL, w(a(9))), (a(9), w(a(3))), (a(3), w(SENTINEL))]);
        assert_eq!(l, Owners::List(vec![a(9), a(3)]));
    }

    #[test]
    fn a_list_that_is_none_gives_no_owner() {
        assert_eq!(walk(&[]), Owners::NotSetUp);
        assert_eq!(walk(&[(SENTINEL, w(SENTINEL))]), Owners::Broken);
        assert_eq!(walk(&[(SENTINEL, w(a(9)))]), Owners::Broken, "ends in zero");
        assert_eq!(
            walk(&[(SENTINEL, w(a(9))), (a(9), w(a(3))), (a(3), w(a(9)))]),
            Owners::Broken,
            "a circle"
        );
        assert_eq!(
            walk(&[(SENTINEL, B256::repeat_byte(1))]),
            Owners::Broken,
            "not an address"
        );
        let mut n = 0u64;
        let endless = OwnerWalk::run(|_| {
            n += 1;
            Ok::<_, ()>(B256::from(U256::from(n + 100)))
        });
        assert_eq!(endless, Ok(Owners::Broken));
        assert_eq!(n as usize, MAX_OWNERS + 1);
    }

    #[test]
    fn a_check_tells_owner_stranger_and_other_contracts_apart() {
        let v141 = &SINGLETONS[7];
        let word = |n: u64| B256::from(U256::from(n));
        let slots = |s0: B256, next: B256| [s0, next, word(3), word(2)];
        assert_eq!(
            check(&a(9), &slots(w(v141.address), w(SENTINEL))),
            Check::Owner {
                singleton: v141,
                owners: U256::from(3),
                threshold: U256::from(2)
            }
        );
        assert_eq!(
            check(&a(9), &slots(w(v141.address), B256::ZERO)),
            Check::NotOwner { singleton: v141 }
        );
        assert_eq!(
            check(&SENTINEL, &slots(w(v141.address), w(a(9)))),
            Check::NotOwner { singleton: v141 },
            "the sentinel's slot is set in every Safe"
        );
        assert_eq!(check(&a(9), &slots(w(a(8)), w(SENTINEL))), Check::NotListed);
        for (n, t) in [(0, 2), (3, 0)] {
            assert_eq!(
                check(&a(9), &[w(v141.address), w(SENTINEL), word(n), word(t)]),
                Check::NotOwner { singleton: v141 },
                "nobody has set it up"
            );
        }
        let mut dirty = w(v141.address);
        dirty[0] = 1;
        assert_eq!(singleton(&dirty), None);
    }
}
