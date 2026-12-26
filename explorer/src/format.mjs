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

/** A day, in seconds: how long `when` writes a time as an age. */
const DAY = 86400;

/**
 * A block's time beside its number (the owner's request, 2026-12-22): "3 min ago" within a
 * day of `now`, else its date and time, "19 Dec 2026, 14:03", as the browser's language and
 * time zone write it (`locale`, `timeZone`: for the tests). A time more than 90 s ahead (a
 * device's clock that is behind) gets its date too, not "0 s ago".
 */
export function when(unix, now = Date.now() / 1000, { locale, timeZone } = {}) {
  if (now - unix < DAY && unix - now <= 90) return age(unix, now);
  return new Date(unix * 1000).toLocaleString(locale, { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', timeZone });
}

/** "about 25 min" for a duration of `s` seconds. */
export function duration(s) {
  if (s < 90) return 'about a minute';
  if (s < 5400) return `about ${Math.round(s / 60)} min`;
  if (s < 172800) return `about ${Math.round(s / 3600)} h`;
  return `about ${Math.round(s / 86400)} days`;
}

/**
 * What the home page says while blocks1 does not reach the light client's block yet, from
 * `Chain`'s progress guess (`{published, timestamp, target, firstBlock, perMinute,
 * etaSeconds, stalledSince}`): sentences, newest knowledge first. A guess from the
 * publisher's signed records, not from verified blocks, and it says so. `targetTime`: the
 * time of the light client's block `target`, if the caller has it.
 */
export function progressText(p, now = Date.now() / 1000, targetTime = null) {
  if (!p) return [];
  const target = `${count(p.target ?? 0)}${targetTime === null ? '' : ` (${when(targetTime, now)})`}`;
  const out = [];
  if (p.end) {
    const wait = p.readyAt > now ? `in ${duration(p.readyAt - now)}` : "now due, as soon as lc1's records reach that period";
    out.push(`blocks1's window ended at block ${count(p.end.lastBlock)}, in period ${count(p.end.lastPeriod)}. The light client can verify it once it has finalized a block of the next period: ${wait}.`);
  } else if (p.published !== null && p.published >= p.target) {
    out.push(`blocks1 has reached the light client's block, ${target}; a record it needs was not there, and the page reads it again in a minute.`);
  } else if (p.published === null) {
    out.push(p.firstBlock === null
      ? 'Nothing of blocks1 is on this node yet: its origin record is not there, so its upload has not started.'
      : `Nothing of blocks1 is on this node yet: not even its first block, ${count(p.firstBlock)}.`);
  } else {
    const done = p.firstBlock !== null && p.target > p.firstBlock
      ? ` (${Math.floor((100 * (p.published - p.firstBlock + 1)) / (p.target - p.firstBlock + 1))} % of the way from its first block, ${count(p.firstBlock)})`
      : '';
    out.push(`blocks1 has published up to block ${count(p.published)}${p.timestamp === null ? '' : `, a block from ${when(p.timestamp, now)}`}; the light client is at ${target}, ${count(p.target - p.published)} blocks further${done}.`);
    if (p.etaSeconds !== null) {
      const r = Math.round(p.perMinute);
      const rate = p.perMinute < 1 ? 'less than one block a minute' : r === 1 ? 'one block a minute' : `${count(r)} blocks a minute`;
      out.push(`At the ${rate} seen since this page started watching, it gets there in ${duration(p.etaSeconds)}.`);
    } else if (p.stalledSince !== null) {
      out.push(`No new block since ${age(p.stalledSince, now)}. If its window has ended there, the page waits for the end record, which the publisher writes after the last period's record.`);
    } else {
      out.push('A first estimate of when it gets there comes with the next check, in a minute.');
    }
  }
  out.push('This is read from the publisher\'s signed records, not yet verified against the chain; the page checks again every minute.');
  return out;
}

/** addr1's role bits (docs/wasm-readers.md, *addr1*; `src/addr/detect.rs`), with names for the page. */
export const ROLES = [
  [0x01, 'from'],
  [0x02, 'to'],
  [0x04, 'log emitter'],
  [0x08, 'log topic'],
  [0x10, 'word in data'],
  [0x20, 'trace'],
  [0x40, 'block'],
  [0x80, 'authorization'],
];

/** The roles `roles=tx` shows (the plan's default): FROM, TO, AUTH. */
export const TX_ROLES = 0x01 | 0x02 | 0x80;
/**
 * The roles the address page lists by default: `TX_ROLES`, and a log topic, where a token
 * transfer to or from the address appears (the owner's request, 2026-12-18: incoming and
 * outgoing ERC-20 amounts in the list).
 */
export const LIST_ROLES = TX_ROLES | 0x08;

/** The trace role, which a block cannot show: the importer's claim. */
export const TRACE = 0x20;

/** "from, log emitter" for role bits. */
export function roleNames(bits) {
  return ROLES.filter(([b]) => bits & b).map(([, n]) => n).join(', ');
}

const unreadText = (g) => (g.first === null ? `up to block ${count(g.last)}` : `for blocks ${count(g.first)} to ${count(g.last)}`);

/**
 * What an address page of `a` (`Chain.addressEntries`) cannot show: the blocks no index
 * covers, and an older index that the node did not return. Empty when nothing is missing.
 */
export function indexNote(a) {
  const gaps = a.gaps.length ? `No index covers ${a.gaps.map((g) => `blocks ${count(g.first)} to ${count(g.last)}`).join(', ')}: what is there is missing above. ` : '';
  const unread = a.unread ? `The node did not return the older index ${unreadText(a.unread)}: what is there is missing above. Reload to ask again, or choose another node in the settings. ` : '';
  return gaps + unread;
}

/**
 * How many blocks the address index may be behind the finalized block before the page calls
 * it late: it grows by 64 finalized blocks at a time, so up to 63 of them wait for their
 * unit, plus those finalized while a unit is built and uploaded.
 */
export const INDEX_LATE = 256;

/**
 * How far the newest page of `a` (`Chain.addressEntries`) reaches: `{text, late}`, or null
 * when no index was read. The balances on that page can be of a block newer than the list's
 * last one, so they can already count a transaction that the list does not show yet
 * (`balances`: the page shows them). `head`: the page lists newer blocks on their own
 * (`headReach`), so nothing is said to be missing.
 */
export function indexReach(a, balances, head = false) {
  if (a.indexLast === null) return null;
  const reach = `${head ? 'The list below' : 'This list'} reaches block ${count(a.indexLast)}`;
  // Short of its end, it is read as an open index is: still growing, or late.
  if (a.indexEnd !== null && a.indexLast >= a.indexEnd) return { text: `${reach}, where this address index ends.`, late: false };
  const to = Math.min(a.finalNumber, a.indexEnd ?? Infinity);
  const behind = to - a.indexLast;
  if (behind > INDEX_LATE) {
    return { text: `${reach}, ${count(behind)} blocks short of block ${count(to)}, which is final. That is more than usual: the index is late${head ? '' : ', and newer transactions are missing here'}.`, late: true };
  }
  if (a.lcStale) return { text: `${reach}. The light client could not verify a newer finalized block${head ? '' : ', so newer transactions can be missing here'}.`, late: true };
  if (head) return { text: `${reach}, which is final.`, late: false };
  return { text: `${reach}. A newer transaction appears once its block is final and indexed, usually 15 to 40 minutes after it was sent: reload the page then.${balances ? ' The balances above can already include it.' : ''}`, late: false };
}

/** What follows when the blocks not final yet could not be read. */
export const HEAD_MISSING = ', so newer transactions can be missing here. They appear in the list once they are final and indexed, usually 15 to 40 minutes after they were sent.';

/** What the page says when `Chain.addressHead` failed with `e`: `{text, node}`, `node` true when the node's lack of records is all it is. */
export function headFailed(e) {
  if (e.name === 'Missing') return { text: `This node did not return the index of the blocks that are not final yet${HEAD_MISSING}`, node: true };
  if (e.name === 'TooFarBehind') return { text: 'The index of final blocks is too far behind the newest blocks for those between to be listed, so newer transactions are missing here until it has caught up.', node: false };
  return { text: `The blocks that are not final yet could not be read (${shownAsData(e.message ?? String(e), 300)})${HEAD_MISSING}`, node: false };
}

/**
 * What the page says of the blocks past the finalized index: `got` is `Chain.addressHead`'s
 * answer, `shown` the number of its entries the page lists, `all` whether it lists every role.
 */
export function headReach(got, shown, all) {
  if (!got) return `No newest block signed by the sync committee was found${HEAD_MISSING}`;
  const { from, signed } = got;
  const newest = signed === null ? '' : signed > from.block ? ` (the sync committee signed up to block ${count(signed)}, which is not indexed)` : ', the newest signed one this node returned';
  // Withdrawals and fees, which the page lists only among all roles.
  const more = got.entries.length - shown;
  const none = more ? 'No newer transaction or token transfer up to' : 'Nothing newer up to';
  const text = `${shown ? `${count(shown)} newer, up to` : none} block ${count(from.block)}${newest}.${more ? ` ${count(more)} more under "Every appearance".` : ''} Blocks not final yet can still be replaced.`;
  return all ? `${text} Internal transfers, the senders of logs and the words in data are not listed until they are final.` : text;
}

/**
 * Why an address page of `a` has no row; `before`: it is a page of older appearances; `head`:
 * the page lists blocks not final yet on their own.
 */
export function noAppearance(a, before, head = false) {
  if (a.entries.length) return 'No transaction or log on this page of its appearances; see every appearance, or older ones.';
  if (a.unread) return `No ${before ? 'older ' : ''}appearance in the index this node returned. There is an older index ${unreadText(a.unread)}, which it did not return.`;
  if (head) return `No appearance in this explorer's index of final blocks, up to block ${count(a.indexLast)}.`;
  return before ? 'No older appearance.' : 'No appearance in this explorer\'s window.';
}

/**
 * A checked claim's verdict: `{ok, text}`. Every claimed bit but the trace one must be
 * shown by the block, or be undecided (not checked). "verified" names only what the block
 * showed: all the claimed roles, or `verified as …` for some; a claim none of whose roles
 * was checked is not called verified.
 */
export function verdict(v) {
  if (v.noTx) return { ok: false, text: "the block has no transaction at this position: the index's claim is wrong" };
  const checkable = v.roles & ~TRACE;
  const missing = checkable & ~v.verifiedRoles & ~v.undecided;
  if (missing) return { ok: false, text: `the block does not show it as ${roleNames(missing)}: the index's claim is wrong` };
  const shown = v.verifiedRoles & checkable;
  const parts = [];
  if (shown && shown === checkable) parts.push('verified');
  else if (shown) parts.push(`verified as ${roleNames(shown)}`);
  if (v.undecided) parts.push(`${roleNames(v.undecided)} not checked`);
  if (v.roles & TRACE) parts.push("trace: the importer's claim");
  return { ok: true, text: parts.join('; ') };
}

/**
 * A user's checkpoint the light client cannot start from, `e` as the worker gave it: past
 * the bound (`Stale`), or the bootstrap is for another block (`crates/verify/src/lc1/
 * verify.rs`, `check_bootstrap`), does not verify for the root, or is of a block in
 * another period (`crates/wasm/js/lc1.mjs`, `sync`). Not a record not returned or a chunk
 * that does not verify, which may be the node's moment.
 */
export const MISMATCH = /the bootstrap is for block|the bootstrap of 0x[0-9a-f]+ does not verify|bootstrap of period \d+ is for a block in period/i;
export const anchorBroken = (e) => e?.name === 'Stale' || MISMATCH.test(e?.message ?? '');

/** `anchorBroken`, or its bootstrap record not there (this node's answer, maybe for now). */
export const anchorRefused = (e) => anchorBroken(e) || (e?.name === 'Missing' && /^lc1 bootstrap:\d+ is not there/.test(e.message ?? ''));

/** Bytes as the footer writes them: B, KiB, or MiB with one decimal where it has one. */
export function size(b) {
  if (b >= 1023.5 * 1024) return `${Number((b / (1 << 20)).toFixed(1))} MiB`;
  if (b >= 1024) return `${Math.round(b / 1024)} KiB`;
  return `${b} B`;
}

// Text from outside (a wallet, a node, a contract, an error of the app's actions) shown as
// data in an error line: the line and its reading order stay the page's. Control, format and line separator characters (a line
// break, a bidi override, a zero-width space, a tag) are spaces, except the joiners (U+200C,
// U+200D) and the marks Arabic, Syriac and Kaithi write numbers with; a soft hyphen goes. A
// character keeps at most 8 combining marks, variation selectors and joiners together
// (pointed Hebrew with cantillation needs 5; more stack over the lines around), and a run of
// selectors and joiners keeps its first, or an emoji's U+FE0F then U+200D (UTS #51); the
// rest of the run becomes a space, as a run can carry hidden text. Cut on purpose, as
// every kept pair is room for hidden bits: the other sequences scripts write (Mongolian's
// variation selector then U+200D, U+200C then U+200D, Arabic's U+200D U+200C U+200D),
// the tags of a subdivision flag (a flag of England shows as a black one and spaces), and
// the joiner of an emoji's pair on a character that already has 7 marks. This is no filter
// for every way text can hide bits (a joiner or a selector after each letter): the text is
// only shown, as text, never acted on.
export const NUMBER_MARKS = '\\u0600-\\u0605\\u0890\\u0891\\u06dd\\u070f\\u08e2\\u{110BD}\\u{110CD}';
export const SELECTORS = '\\ufe00-\\ufe0f\\u180b-\\u180d\\u180f\\u{E0100}-\\u{E01EF}';
const PAIR = '\\ufe0f\\u200d';
export const INVISIBLE = `${SELECTORS}\\u200c\\u200d`;
// The input is capped first (`INPUT_CAP` code units, never half a surrogate pair, and an
// ellipsis where it was cut), so the work is bounded whatever a wallet or a node sends.
const INPUT_CAP = 8192;
export const capped = (t) => (t.length > INPUT_CAP ? `${t.slice(0, INPUT_CAP).replace(/[\ud800-\udbff]$/, '')}…` : t);
export const plain = (t) => capped(String(t)).replace(/\u00ad/g, '')
  .replace(new RegExp(`(${PAIR}(?=[${INVISIBLE}])|(?!${PAIR})[${INVISIBLE}])[${INVISIBLE}]+`, 'gu'), '$1 ')
  // Marks and those count together toward a character's 8.
  .replace(new RegExp(`((?:\\p{M}|[${INVISIBLE}]){8})(?:\\p{M}|[${INVISIBLE}])+`, 'gu'), '$1 ')
  .replace(new RegExp(`(?![\\u200c\\u200d${NUMBER_MARKS}])[\\p{Cc}\\p{Cf}\\p{Zl}\\p{Zp}]`, 'gu'), ' ');
/** Words from outside for the page: plain (see above) and at most `n` code points. */
export const shownAsData = (t, n = 400) => cut(plain(t), n);
// `t` cut to at most `n` code points (never half a surrogate pair), with an ellipsis; a
// joiner, a number mark or half a pair of regional indicators (a flag) left at the cut goes.
export const cut = (t, n) => {
  const c = Array.from(t);
  if (c.length <= n) return t;
  const kept = c.slice(0, n - 1);
  const dangling = new RegExp(`[\\u200c\\u200d${NUMBER_MARKS}]`, 'u');
  for (let changed = true; changed;) {
    changed = false;
    while (kept.length && dangling.test(kept.at(-1))) { kept.pop(); changed = true; }
    let ri = 0;
    for (let i = kept.length - 1; i >= 0 && /\p{RI}/u.test(kept[i]); i--) ri++;
    if (ri % 2) { kept.pop(); changed = true; }
  }
  return `${kept.join('')}…`;
};
