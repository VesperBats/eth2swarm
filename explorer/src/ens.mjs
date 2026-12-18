// ENS names in the explorer (docs/explorer-app.md, *ENS names*): which names the page looks
// up, and in which form. The lookup itself runs in the browser's EVM (crates/evm/src/ens.rs,
// Myotis's resolver walk) over state proved from state1; nothing here reads the network.
//
// ENS hashes a name in its ENSIP-15 normalized form, and a name hashed in another form is
// another node: a wrong answer, not a missing one. Full ENSIP-15 (emoji, scripts, confusable
// characters) is not in this explorer yet, so it looks up only names whose normalized form
// it can tell for certain: labels of ASCII letters, digits, hyphens and leading underscores.
// For those, ENSIP-15 maps A–Z to a–z and keeps the rest; every other character is refused,
// never guessed.

/** The most a name may be, in characters: longer ones are refused before any lookup. */
export const MAX_NAME = 255;

const LABEL = /^_*[a-z0-9-]*$/;

/**
 * `input` as the name ENS hashes (ENSIP-15, for the ASCII names this explorer reads):
 * `{name}`, or `{error}` saying why it is not one this explorer can look up.
 */
export function normalizeName(input) {
  const s = String(input ?? '').trim();
  if (s === '') return { error: 'type a name such as vitalik.eth' };
  if (s.length > MAX_NAME) return { error: `a name of at most ${MAX_NAME} characters` };
  if (/[^\x00-\x7f]/.test(s)) {
    return { error: 'names with characters other than a–z, 0–9, hyphens and underscores cannot be looked up here yet: this explorer does not have ENSIP-15\'s full normalization, and a name hashed in another form would resolve to another name' };
  }
  const name = s.replace(/[A-Z]/g, (c) => c.toLowerCase());
  const labels = name.split('.');
  for (const l of labels) {
    if (l === '') return { error: `an empty label: ${name}` };
    if (!LABEL.test(l)) {
      const bad = [...l].find((c) => !/[a-z0-9_-]/.test(c));
      return { error: bad ? `"${bad}": this explorer looks up only names of ASCII letters, digits, hyphens and leading underscores (${name})` : `an underscore only at the start of a label (${name})` };
    }
    // ENSIP-15's label extension: "--" at the third and fourth characters is refused.
    if (l.length >= 4 && l[2] === '-' && l[3] === '-') return { error: `a label with "--" at its third and fourth characters (${l}) is not a valid ENS name` };
  }
  return { name };
}

/**
 * Whether `name`, a primary name as an address's reverse record gives it, is one this
 * explorer shows as checked: `true` when it is its own normalized form, `false` when it is
 * not (ENS's apps show no primary name then), `null` when it holds characters this
 * explorer cannot normalize (not checked).
 */
export function isNormalized(name) {
  if (typeof name !== 'string' || /[^\x00-\x7f]/.test(name)) return null;
  const r = normalizeName(name);
  return !r.error && r.name === name;
}

/**
 * What the browser's EVM can look up on chain `chain`, as Myotis's name trees have it
 * (`myotis_evm::ens::Namespace`): ENS on mainnet, Sepolia and Holesky, any name and
 * primary names; Genome's `.gno` names on Gnosis Chain, with no primary names; nothing
 * elsewhere. `{names, reverse}`: `names` true, a TLD the names must end in, or false.
 */
export function ensOn(chain) {
  if ([1, 11155111, 17000].includes(chain)) return { names: true, reverse: true };
  if (chain === 100) return { names: 'gno', reverse: false };
  return { names: false, reverse: false };
}

/** Why `name` cannot be looked up on `chain` (`ensOn`), or null when it can. */
export function ensRefusal(chain, name) {
  const on = ensOn(chain);
  if (!on.names) return 'This chain has no name service this explorer reads.';
  if (on.names !== true && !name.endsWith(`.${on.names}`)) return `Only .${on.names} names are looked up on this chain.`;
  return null;
}

const BASE32 = 'abcdefghijklmnopqrstuvwxyz234567';

function base32(bytes) {
  let out = '';
  let bits = 0;
  let value = 0;
  for (const b of bytes) {
    value = (value << 8) | b;
    bits += 8;
    while (bits >= 5) {
      out += BASE32[(value >>> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) out += BASE32[(value << (5 - bits)) & 31];
  return out;
}

/**
 * A content hash record (ENSIP-7, `0x` hex of its multicodec bytes) as a URL, for the
 * codecs this explorer reads: `bzz://<reference>` for Swarm (`swarm-ns` 0xe4, a
 * `swarm-manifest` CIDv1 of keccak-256), `ipfs://` and `ipns://` with the CID in base32
 * (`ipfs-ns` 0xe3, `ipns-ns` 0xe5). Null for any other, or bytes that do not parse.
 */
export function contenthashUrl(hex) {
  if (typeof hex !== 'string' || !/^0x([0-9a-fA-F]{2})*$/.test(hex)) return null;
  const b = Uint8Array.from(hex.slice(2).match(/../g) ?? [], (x) => parseInt(x, 16));
  const [c0, c1] = b;
  const cid = b.subarray(2);
  // CIDv1 (0x01), then the content codec and the multihash.
  if (c0 === 0xe4 && c1 === 0x01) {
    // 0x01, swarm-manifest 0xfa 0x01, keccak-256 0x1b, 32 bytes.
    if (cid.length === 37 && cid[0] === 0x01 && cid[1] === 0xfa && cid[2] === 0x01 && cid[3] === 0x1b && cid[4] === 0x20) {
      return 'bzz://' + [...cid.subarray(5)].map((x) => x.toString(16).padStart(2, '0')).join('');
    }
    return null;
  }
  if ((c0 === 0xe3 || c0 === 0xe5) && c1 === 0x01 && cid.length > 2 && cid[0] === 0x01) {
    return `${c0 === 0xe3 ? 'ipfs' : 'ipns'}://b${base32(cid)}`;
  }
  return null;
}
