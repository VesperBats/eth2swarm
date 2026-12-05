// How values are written on the pages. Pure functions; `keccak` is the wasm module's
// keccak256 (bytes in, 32 bytes out), passed in so this file needs no module.

/** `address` (`0x` and 40 hex digits) in its EIP-55 mixed-case form. */
export function eip55(keccak, address) {
  const a = String(address).toLowerCase().replace(/^0x/, '');
  if (!/^[0-9a-f]{40}$/.test(a)) throw new TypeError(`not an address: ${address}`);
  const h = keccak(new TextEncoder().encode(a));
  let out = '0x';
  for (let i = 0; i < 40; i++) {
    const nibble = (h[i >> 1] >> (i % 2 === 0 ? 4 : 0)) & 0xf;
    out += nibble >= 8 ? a[i].toUpperCase() : a[i];
  }
  return out;
}

/** A `bigint` amount of the smallest unit as a decimal with `decimals` places, trailing zeros dropped. */
export function units(amount, decimals) {
  const v = BigInt(amount);
  const neg = v < 0n;
  const abs = neg ? -v : v;
  const base = 10n ** BigInt(decimals);
  const whole = abs / base;
  let frac = (abs % base).toString().padStart(decimals, '0').replace(/0+$/, '');
  const w = whole.toString().replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  return `${neg ? '-' : ''}${w}${frac ? '.' + frac : ''}`;
}

/** wei as ETH. */
export const eth = (wei) => `${units(wei, 18)} ETH`;

/** wei as gwei. */
export const gwei = (wei) => `${units(wei, 9)} gwei`;

/** A whole number with thousands separators. */
export const count = (n) => String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ',');

/** "0x1234…abcd" for a long hex string. */
export function short(hex, keep = 6) {
  const s = String(hex);
  return s.length <= 2 + 2 * keep ? s : `${s.slice(0, 2 + keep)}…${s.slice(-keep)}`;
}

/** "3 min ago" for unix time `unix` at `now` (seconds). */
export function age(unix, now = Date.now() / 1000) {
  const s = Math.max(0, Math.round(now - unix));
  if (s < 90) return `${s} s ago`;
  if (s < 5400) return `${Math.round(s / 60)} min ago`;
  if (s < 172800) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} days ago`;
}
