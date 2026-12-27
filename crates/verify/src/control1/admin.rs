//! Kind 2, the admin of a proxy (`docs/control-index.md`, "Kind 2"): EIP-1967 gives it a fixed
//! slot, whatever contract the proxy is. The storage says who is named there; that the proxy's
//! code obeys it is not said.

use alloy_primitives::{Address, B256, b256};

use super::as_address;

/// The version of the rule.
pub const RULE: u16 = 1;

/// `keccak256("eip1967.proxy.admin") − 1`.
pub const ADMIN_SLOT: B256 =
    b256!("0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103");

/// The admin the slot's value names: `None` for zero, and for what is no address.
pub fn admin(value: &B256) -> Option<Address> {
    as_address(value).filter(|a| !a.is_zero())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{U256, keccak256};

    #[test]
    fn the_slot_is_eip_1967_s() {
        let h = U256::from_be_bytes(keccak256("eip1967.proxy.admin").0);
        assert_eq!(B256::from(h - U256::from(1)), ADMIN_SLOT);
    }

    #[test]
    fn only_an_address_is_an_admin() {
        let a = Address::repeat_byte(7);
        assert_eq!(admin(&a.into_word()), Some(a));
        assert_eq!(admin(&B256::ZERO), None);
        assert_eq!(admin(&B256::repeat_byte(7)), None);
    }
}
