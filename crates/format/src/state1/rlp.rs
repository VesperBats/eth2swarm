//! The RLP that state1's reader needs: encoding of byte strings and lists, and a strict
//! decoder that accepts only the canonical encoding (one byte string has one encoding, so a
//! record cannot carry the same account in two forms).

use anyhow::{Result, bail, ensure};

/// The encoding of the byte string `b`.
pub fn bytes(b: &[u8]) -> Vec<u8> {
    if b.len() == 1 && b[0] < 0x80 {
        return b.to_vec();
    }
    let mut out = length_prefix(0x80, b.len());
    out.extend_from_slice(b);
    out
}

/// The encoding of a list whose items are already encoded.
pub fn list(items: &[&[u8]]) -> Vec<u8> {
    let len = items.iter().map(|i| i.len()).sum();
    let mut out = length_prefix(0xc0, len);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

/// The encoding of an unsigned integer given as big-endian bytes: leading zeros dropped,
/// zero as the empty string.
pub fn uint(be: &[u8]) -> Vec<u8> {
    let first = be.iter().position(|&b| b != 0).unwrap_or(be.len());
    bytes(&be[first..])
}

fn length_prefix(offset: u8, len: usize) -> Vec<u8> {
    if len < 56 {
        return vec![offset + len as u8];
    }
    let be = (len as u64).to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(7);
    let mut out = vec![offset + 55 + (8 - first) as u8];
    out.extend_from_slice(&be[first..]);
    out
}

/// One decoded item: a byte string or the encoded items of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item<'a> {
    Bytes(&'a [u8]),
    /// The payload of a list: its items, each still encoded.
    List(&'a [u8]),
}

/// Decodes the item at the start of `buf`, returning it and the bytes after it. Refuses
/// every non-canonical form: a single byte below 0x80 written with a prefix, a long form
/// for a length below 56, and a length with leading zeros.
pub fn item(buf: &[u8]) -> Result<(Item<'_>, &[u8])> {
    ensure!(!buf.is_empty(), "rlp: empty input");
    let tag = buf[0];
    let (is_list, header, len) = match tag {
        0x00..=0x7f => return Ok((Item::Bytes(&buf[..1]), &buf[1..])),
        0x80..=0xb7 => (false, 1, (tag - 0x80) as usize),
        0xb8..=0xbf => {
            let n = (tag - 0xb7) as usize;
            (false, 1 + n, long_len(&buf[1..], n)?)
        }
        0xc0..=0xf7 => (true, 1, (tag - 0xc0) as usize),
        0xf8..=0xff => {
            let n = (tag - 0xf7) as usize;
            (true, 1 + n, long_len(&buf[1..], n)?)
        }
    };
    ensure!(buf.len() - header >= len, "rlp: item truncated");
    let payload = &buf[header..header + len];
    if !is_list && len == 1 {
        ensure!(
            payload[0] >= 0x80,
            "rlp: single byte below 0x80 with a prefix"
        );
    }
    let item = if is_list {
        Item::List(payload)
    } else {
        Item::Bytes(payload)
    };
    Ok((item, &buf[header + len..]))
}

fn long_len(buf: &[u8], n: usize) -> Result<usize> {
    ensure!(n <= 8 && buf.len() >= n, "rlp: length truncated");
    ensure!(buf[0] != 0, "rlp: length with a leading zero");
    let mut len = 0usize;
    for &b in &buf[..n] {
        len = len
            .checked_mul(256)
            .ok_or_else(|| anyhow::anyhow!("rlp: length overflow"))?
            + b as usize;
    }
    ensure!(len >= 56, "rlp: long form for a short length");
    Ok(len)
}

/// Decodes `buf` as exactly one list and returns its items, each still encoded.
pub fn list_items(buf: &[u8]) -> Result<Vec<&[u8]>> {
    let (item, rest) = item(buf)?;
    ensure!(rest.is_empty(), "rlp: trailing bytes");
    let Item::List(mut payload) = item else {
        bail!("rlp: expected a list")
    };
    let mut items = Vec::new();
    while !payload.is_empty() {
        let (_, after) = self::item(payload)?;
        items.push(&payload[..payload.len() - after.len()]);
        payload = after;
    }
    Ok(items)
}

/// Decodes an encoded item as a byte string.
pub fn as_bytes(encoded: &[u8]) -> Result<&[u8]> {
    let (item, rest) = item(encoded)?;
    ensure!(rest.is_empty(), "rlp: trailing bytes");
    match item {
        Item::Bytes(b) => Ok(b),
        Item::List(_) => bail!("rlp: expected a byte string"),
    }
}

/// Decodes an encoded item as an unsigned integer of at most `max` bytes, with no leading
/// zero.
pub fn as_uint(encoded: &[u8], max: usize) -> Result<&[u8]> {
    let b = as_bytes(encoded)?;
    ensure!(b.len() <= max, "rlp: integer too long");
    ensure!(b.first() != Some(&0), "rlp: integer with a leading zero");
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_the_yellow_paper() {
        assert_eq!(bytes(b""), [0x80]);
        assert_eq!(bytes(&[0x7f]), [0x7f]);
        assert_eq!(bytes(&[0x80]), [0x81, 0x80]);
        assert_eq!(bytes(b"dog"), [0x83, b'd', b'o', b'g']);
        let long = [7u8; 56];
        assert_eq!(&bytes(&long)[..2], [0xb8, 56]);
        assert_eq!(list(&[]), [0xc0]);
        assert_eq!(
            list(&[&bytes(b"cat"), &bytes(b"dog")]),
            [0xc8, 0x83, b'c', b'a', b't', 0x83, b'd', b'o', b'g']
        );
        assert_eq!(uint(&[0, 0, 1, 0]), [0x82, 1, 0]);
        assert_eq!(uint(&[0, 0]), [0x80]);
    }

    #[test]
    fn decodes_what_it_encodes() {
        let long = vec![9u8; 300];
        let enc = list(&[&bytes(b"a"), &bytes(&long), &list(&[])]);
        let items = list_items(&enc).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(as_bytes(items[0]).unwrap(), b"a");
        assert_eq!(as_bytes(items[1]).unwrap(), &long[..]);
        assert!(as_bytes(items[2]).is_err());
    }

    #[test]
    fn refuses_non_canonical_forms() {
        assert!(item(&[0x81, 0x05]).is_err(), "single byte with a prefix");
        assert!(
            item(&[0xb8, 0x05, 1, 2, 3, 4, 5]).is_err(),
            "long form for 5 bytes"
        );
        assert!(
            item(&[0xb9, 0x00, 0x40]).is_err(),
            "length with a leading zero"
        );
        assert!(item(&[0x83, 1, 2]).is_err(), "truncated");
        assert!(list_items(&[0xc0, 0x00]).is_err(), "trailing bytes");
        assert!(
            as_uint(&[0x82, 0, 1], 32).is_err(),
            "integer with a leading zero"
        );
    }
}
