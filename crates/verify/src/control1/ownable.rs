//! Kind 3, the single owner of a contract (`docs/control-index.md`, "Kind 3"): the one its
//! `owner()` answers. Where a contract keeps it differs, so the index goes by the event
//! `OwnershipTransferred(address,address)` (OpenZeppelin's `Ownable`, ERC-173), which any
//! contract can emit with anything in it, and a reader by running `owner()` over proven state.

use alloy_primitives::{Address, B256, b256};

use super::as_address;

/// The version of the rule: which events count and how the new owner is read from them.
pub const RULE: u16 = 1;

/// `keccak256("OwnershipTransferred(address,address)")`.
pub const TRANSFERRED: B256 =
    b256!("0x8be0079c531659141344cd1fd0a4f28419497f9722a3daafe3b4186f6b6457e0");

/// The call data of `owner()`.
pub const OWNER_CALL: [u8; 4] = [0x8d, 0xa5, 0xcb, 0x5b];

/// The new owner an event names, zero when the ownership was given up. Both addresses are
/// indexed, or neither is; `None` for any other log, which does not count.
pub fn transferred(topics: &[B256], data: &[u8]) -> Option<Address> {
    let word = match (topics, data.len()) {
        ([t, _, new], 0) if *t == TRANSFERRED => *new,
        ([t], 64) if *t == TRANSFERRED => B256::from_slice(&data[32..]),
        _ => return None,
    };
    as_address(&word)
}

/// The owner in what `owner()` returned: `None` unless it is one address, as Solidity
/// returns it. Zero is an answer: nobody owns the contract.
pub fn answer(output: &[u8]) -> Option<Address> {
    <[u8; 32]>::try_from(output)
        .ok()
        .and_then(|w| as_address(&B256::from(w)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::keccak256;

    #[test]
    fn the_constants_are_solidity_s() {
        assert_eq!(
            keccak256("OwnershipTransferred(address,address)"),
            TRANSFERRED
        );
        assert_eq!(keccak256("owner()")[..4], OWNER_CALL);
    }

    #[test]
    fn both_forms_of_the_event_name_the_new_owner() {
        let (a, b) = (
            Address::repeat_byte(1).into_word(),
            Address::repeat_byte(2).into_word(),
        );
        let new = Some(Address::repeat_byte(2));
        let both = [a, b].concat();
        assert_eq!(transferred(&[TRANSFERRED, a, b], &[]), new);
        assert_eq!(transferred(&[TRANSFERRED], &both), new);
        assert_eq!(
            transferred(&[TRANSFERRED, a, B256::ZERO], &[]),
            Some(Address::ZERO)
        );
        // One of two indexed: which one is not said. Another event, too much, no address.
        assert_eq!(transferred(&[TRANSFERRED, a], b.as_slice()), None);
        assert_eq!(transferred(&[a, a, b], &[]), None);
        assert_eq!(transferred(&[TRANSFERRED, a, b], &both), None);
        let junk = B256::repeat_byte(9);
        assert_eq!(transferred(&[TRANSFERRED, a, junk], &[]), None);
        assert_eq!(transferred(&[], &[]), None);
    }

    #[test]
    fn an_answer_is_one_address() {
        let a = Address::repeat_byte(1);
        assert_eq!(answer(a.into_word().as_slice()), Some(a));
        assert_eq!(answer(&[0; 32]), Some(Address::ZERO));
        assert_eq!(answer(&[]), None);
        assert_eq!(answer(&[0; 64]), None);
        assert_eq!(answer(&[1; 32]), None);
    }
}
