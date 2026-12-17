// Topping up a postage batch from the reader's own wallet (docs/explorer-app.md, *Batch
// funding*): a browser wallet found through EIP-6963 or `window.ethereum` (MetaMask,
// Rabby, Freedom Browser), switched to Gnosis Chain, sets its allowance to exactly the xBZZ
// a top-up takes and calls PostageStamp's `topUp`. Every transaction is the wallet's: it shows the
// call and the reader signs it there. The app holds no key and no funds. Its outside world
// (the provider, timers) comes in as arguments, tested with fakes.

import { DAY_BLOCKS, BATCHES, LAST_PRICE, GNOSIS_OWN_RPC } from './funding.mjs';
import { isFreedom } from './freedom.mjs';
import { plain, cut, capped, INVISIBLE, NUMBER_MARKS, SELECTORS } from './format.mjs';

// What `wallet_addEthereumChain` gets for a wallet that does not know Gnosis Chain. Its RPC is
// Gnosis's own public one on purpose, not the one the visitor chose for the batches: the
// wallet keeps the network for good and for every site, so a session's choice (Myotis on
// localhost, say) would become its only Gnosis RPC; the wallet shows it before adding.
export const GNOSIS_CHAIN = {
  chainId: '0x64',
  chainName: 'Gnosis',
  nativeCurrency: { name: 'xDAI', symbol: 'XDAI', decimals: 18 },
  rpcUrls: [GNOSIS_OWN_RPC],
  blockExplorerUrls: ['https://gnosisscan.io'],
};

// Function selectors (keccak256 of each signature, first four bytes), checked against
// keccak256 in test/selectors.test.mjs; PostageStamp's also against its deployed code.
export const TOP_UP = '0xb67644b9'; // topUp(bytes32,uint256)
export const BZZ_TOKEN = '0x420fc4db'; // bzzToken()
export const APPROVE = '0x095ea7b3'; // approve(address,uint256)
export const ALLOWANCE = '0xdd62ed3e'; // allowance(address,address)
export const BALANCE_OF = '0x70a08231'; // balanceOf(address)
export const TRANSFER = '0xa9059cbb'; // transfer(address,uint256)
export const REMAINING = '0xd71ba7c4'; // remainingBalance(bytes32)
export const MIN_VALIDITY = '0xdd483cfb'; // minimumValidityBlocks()
export const PAUSED = '0x5c975abb'; // paused()
// Solidity's built-in revert selectors, which knownRevert reads.
export const PANIC = '0x4e487b71'; // Panic(uint256)
export const ERROR_STRING = '0x08c379a0'; // Error(string)

// How long a request that needs nothing from the reader (a read, a receipt, the chain) may
// take before it counts as failed: a wallet whose background page or node stopped answering
// must not leave the page waiting for good. A request the reader answers in the wallet (an
// account, a chain switch, a transaction) has no bound.
export const ASK_MS = 30000;

/** `provider.request(args)`, failed after `ms` without an answer. */
export function ask(provider, args, ms = ASK_MS) {
  return within(Promise.resolve().then(() => provider.request(args)), ms, `the wallet gave no answer to ${args.method} within ${ms / 1000} s`);
}

// `promise`, failed with `message` after `ms`.
function within(promise, ms, message) {
  let timer;
  const late = new Promise((_, no) => { timer = setTimeout(() => no(new Error(message)), ms); });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

const word = (v) => BigInt(v).toString(16).padStart(64, '0');
const addr = (a) => a.toLowerCase().replace(/^0x/, '').padStart(64, '0');
function uint(hex) {
  if (typeof hex !== 'string' || !/^0x[0-9a-fA-F]{64,}$/.test(hex)) throw new Error(`not the ABI result expected: ${String(hex).slice(0, 80)}`);
  return BigInt('0x' + hex.slice(2, 66));
}

/**
 * The browser wallets on this page: those that announce themselves through EIP-6963 within
 * `waitMs`, else `window.ethereum`. Each `{name, provider}`.
 */
export async function findWallets(win = globalThis.window, waitMs = 300) {
  const found = [];
  if (!win?.addEventListener) return found;
  const seen = new Set();
  const on = (e) => {
    const d = e?.detail;
    if (!d?.provider?.request || seen.has(d.info?.uuid ?? d.provider)) return;
    seen.add(d.info?.uuid ?? d.provider);
    // The wallet's words, as data (plain caps its input and keeps the joiners, selectors
    // and number marks scripts and emoji need). Other default-ignorable and private-use
    // code points show as nothing and go, before `plain`, so its caps on runs see the name
    // as shown; the input is capped first (as `plain` caps it), so the work is bounded.
    // Then a space or blank Braille pattern takes with it the nonspacing and enclosing
    // marks, joiners and selectors after it (but a ZWJ before a letter or pictograph: it
    // shapes it; one before a lone skin-tone modifier goes, and so does an accent or a
    // frame, such as a keycap's, drawn alone on a space: accepted),
    // and a run of them, with number marks between them too, is made one space, so no
    // padding can push the rest of the name out of the 40 shown. A number mark after the
    // run stays, and so does a joiner before the run, as after a virama. (A spacing mark,
    // which shows, stays and counts.) What shows nothing at the start (spaces, joiners,
    // selectors, marks, a blank Braille pattern) goes before the cut, and so does a
    // joiner, number mark or space at the end (with any selectors after it), and again
    // before the ellipsis of a cut. A selector on a letter or emoji stays: it is its style.
    // A name with nothing visible left reads as any wallet.
    // A run of joiners keeps its first only: `plain` would make the rest of it a space.
    // (Taking out what showed as nothing can join what was apart, such as two regional
    // indicators into a flag: accepted, the name is the wallet's own words.)
    const raw = capped(String(d.info?.name ?? '')).replace(HIDDEN, (c) => (KEPT.test(c) ? c : '')).replace(/([\u200c\u200d])[\u200c\u200d]+/g, '$1');
    const whole = trimEnd(plain(raw).replace(BLANK_RUN, ' ').replace(LEADING, ''));
    const shown = cut(whole, 40);
    const name = shown === whole ? shown : `${trimEnd(shown.slice(0, -1))}…`;
    found.push({ name: BLANK.test(name) ? 'Browser wallet' : name, provider: d.provider });
  };
  win.addEventListener('eip6963:announceProvider', on);
  win.dispatchEvent(new win.Event('eip6963:requestProvider'));
  await new Promise((r) => setTimeout(r, waitMs));
  win.removeEventListener('eip6963:announceProvider', on);
  if (!found.length && win.ethereum?.request) {
    found.push({ name: isFreedom(win.swarm) ? 'Freedom Browser' : win.ethereum.isMetaMask ? 'MetaMask' : 'Browser wallet', provider: win.ethereum });
  }
  return found;
}

/**
 * A link that opens this page in the MetaMask app's own browser, which has the wallet that
 * a phone's Chrome, Firefox or Safari lacks (MetaMask's deeplink `link.metamask.io/dapp/`;
 * without the app installed it leads to the app's download page). Only for a page served
 * over https: the app's browser cannot reach a page on plain http (this machine's). The
 * caller offers no wallet on a Bee node's shared `/bzz/` origin (walletLine), so it never
 * asks for one there. The route after `#` is left out, as the deeplink is not documented
 * to keep it: the page opens at its start.
 */
export function metamaskLink(loc) {
  if (loc?.protocol !== 'https:' || !loc.host) return null;
  return `https://link.metamask.io/dapp/${loc.host}${loc.pathname ?? '/'}`;
}

/**
 * Whether `nav` is a phone's or tablet's browser, where wallets come as apps, not
 * extensions. Either sign counts: Chrome on an Android tablet reports `mobile: false` in its
 * client hints, and an iPad's Safari sends a Mac's user agent (told apart by its touch points).
 */
export function isMobile(nav) {
  const ua = String(nav?.userAgent ?? '');
  return nav?.userAgentData?.mobile === true || /Android|iPhone|iPad|iPod|Mobile/.test(ua)
    || (/Macintosh/.test(ua) && (nav?.maxTouchPoints ?? 0) > 1);
}

/**
 * Whether a wallet event changes what the app is connected to: `chainChanged` to another
 * chain than Gnosis (a hex string in either case, or a number from older wallets), or `accountsChanged` to
 * another first account than `account` (lowercase). The app's own switch to Gnosis is none.
 */
export function walletChanged(v, account) {
  if (Array.isArray(v)) return String(v[0] ?? '').toLowerCase() !== account;
  return !onGnosis(v);
}

// A chain ID as a wallet gives it (a hex string in either case, or a number from older
// wallets) is Gnosis Chain's; anything else, a missing answer included, is not.
const onGnosis = (id) => (typeof id === 'string' ? /^0x[0-9a-f]{1,16}$/i.test(id) && parseInt(id, 16) : id) === parseInt(GNOSIS_CHAIN.chainId, 16);

/** Asks the wallet for an account and switches it to Gnosis Chain (adding the chain if it does not know it). The account, lowercase. */
export async function connect(provider) {
  const accounts = await provider.request({ method: 'eth_requestAccounts' });
  try {
    if (!Array.isArray(accounts) || !/^0x[0-9a-fA-F]{40}$/.test(accounts[0] ?? '')) throw new Error('the wallet gave no account');
    await toGnosis(provider);
  } catch (e) {
    // The wallet may have connected this site for this try. Not revoked here: a revoke ends
    // every connection of the site, one the reader made before included, and which it was
    // cannot be told for sure (a locked wallet lists no accounts). Said instead.
    // The wallet's words capped, so the advice after them is never cut off with the line.
    const why = cut(plain(String(e?.message ?? (typeof e === 'string' ? e : ''))).replace(/[.\s]+$/, ''), 200) || (e?.code != null ? `error ${e.code}` : 'the wallet refused');
    throw Object.assign(new Error(`${why}${/[.!?…]$/.test(why) ? '' : '.'} The wallet may list this site as connected now (or still, from before): remove it in the wallet's connected sites if you do not want that.`), { code: e?.code });
  }
  return accounts[0].toLowerCase();
}

async function toGnosis(provider) {
  if (onGnosis(await ask(provider, { method: 'eth_chainId' }))) return;
  try {
    await provider.request({ method: 'wallet_switchEthereumChain', params: [{ chainId: GNOSIS_CHAIN.chainId }] });
  } catch (e) {
    if (e?.code !== 4902 && e?.data?.originalError?.code !== 4902) throw e;
    await provider.request({ method: 'wallet_addEthereumChain', params: [GNOSIS_CHAIN] });
  }
  if (!onGnosis(await ask(provider, { method: 'eth_chainId' }))) throw new Error('the wallet is not on Gnosis Chain');
}

// In a wallet's name (see `findWallets`): what shows as nothing, taken out, but for what
// `plain` keeps on purpose (KEPT). Unassigned code points stay: a browser with older
// Unicode tables would take a new emoji for one.
const HIDDEN = /[\p{DI}\p{Co}\p{Noncharacter_Code_Point}]/gu;
const KEPT = new RegExp(`[${INVISIBLE}]`, 'u');
const LEADING = new RegExp(`^[\\s\\p{M}${INVISIBLE}\\u2800]+`, 'u');
const TRAILING = new RegExp(`^[\\u200c\\u200d${NUMBER_MARKS}\\s]$`, 'u');
const SELECTOR = new RegExp(`^[${SELECTORS}]$`, 'u');
const BLANK_RUN = new RegExp(`[\\s\\u2800](?:[\\p{Mn}\\p{Me}${INVISIBLE}${NUMBER_MARKS}]*[\\s\\u2800])*(?:[\\p{Mn}\\p{Me}\\u200c]|\\u200d(?![\\p{L}\\p{Extended_Pictographic}]))*`, 'gu');
// Walked back one code point at a time: a regex anchored only at the end would retry from
// every start, quadratic on a long name.
const trimEnd = (s) => {
  const a = Array.from(s);
  for (;;) {
    let k = a.length;
    while (k && SELECTOR.test(a[k - 1])) k--;
    if (k && !TRAILING.test(a[k - 1])) break;
    a.length = Math.max(k - 1, 0);
    if (!k) break;
  }
  return a.join('');
};
// A name that then shows nothing: spaces, marks, joiners, selectors, the number marks
// alone, a blank Braille pattern and ellipses (the mark of a cut). (The Hangul fillers are
// default-ignorable: gone by then.)
const BLANK = new RegExp(`^[\\s\\p{M}${INVISIBLE}${NUMBER_MARKS}\\u2800…]*$`, 'u');

/** What the page says where it forgets a wallet that may still list this site (`connect` words its own failure apart: the connection may be from before). */
export const LEFT_CONNECTED = 'The wallet may still list this site as connected: remove it in the wallet\'s connected sites.';

/**
 * Ends the page's connection in the wallet where it can (`wallet_revokePermissions`, which
 * MetaMask has): whether it did. Without it the wallet keeps listing this site as connected.
 */
export async function disconnect(provider) {
  try {
    await ask(provider, { method: 'wallet_revokePermissions', params: [{ eth_accounts: {} }] }, 10000);
    return true;
  } catch {
    return false;
  }
}

/**
 * What a top-up of `days` more days for `row` (a `fundingRows` row) at `price` takes:
 * `{perChunk, total}` in PLUR, the amount per chunk rounded up so it buys at least that.
 */
export function topUpAmount(row, price, days) {
  if (!(days > 0)) throw new Error('days must be more than 0');
  const perChunk = BigInt(Math.ceil(days * DAY_BLOCKS)) * BigInt(price);
  return { perChunk, total: perChunk << BigInt(row.depth) };
}

/** The xBZZ token PostageStamp takes, and `account`'s balance and allowance of it (PLUR). */
export async function tokenState(provider, contract, account) {
  const call = (to, data) => ask(provider, { method: 'eth_call', params: [{ to, data }, 'latest'] });
  const t = await call(contract, BZZ_TOKEN);
  if (typeof t !== 'string' || !/^0x0{24}[0-9a-fA-F]{40}$/.test(t)) throw new Error(`the wallet's node gave no token address for PostageStamp (${String(t).slice(0, 80)}): is it on Gnosis Chain?`);
  const token = '0x' + t.slice(26, 66).toLowerCase();
  const [balance, allowance] = await Promise.all([
    call(token, BALANCE_OF + addr(account)).then(uint),
    call(token, ALLOWANCE + addr(account) + addr(contract)).then(uint),
  ]);
  return { token, balance, allowance };
}

// Codes of a send that was refused before anything was signed (EIP-1193 and JSON-RPC).
const BEFORE_SEND = new Set([4001, 4100, 4200, -32602]);

/**
 * An error after a transaction was sent: its outcome is not known (a receipt not found in
 * time, the wallet's node not answering). The reader must look before trying again.
 */
export class Sent extends Error {
  constructor(message, hash, what) {
    super(message);
    this.name = 'Sent';
    this.hash = hash;
    this.what = what; // 'the approval' or 'the top-up'
  }
}

/**
 * Sends one transaction from `account` through the wallet (`provider`) on Gnosis Chain and
 * waits for it to be in a block: `{hash, block}`. `what` names it in the messages ("the
 * top-up"). Refused before anything was signed: the wallet's error, thrown as is. Anything
 * after which it may be out: a `Sent`. Mined and failed on a sure sign: an Error.
 */
export async function sendTx(provider, account, to, data, what, { step = () => {}, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), timeoutMs = 300000 } = {}) {
  if (!onGnosis(await ask(provider, { method: 'eth_chainId' }))) {
    throw new Error(`the wallet is no longer on Gnosis Chain: ${what} was not sent`);
  }
  step(`Confirm ${what} in your wallet…`);
  let hash;
  try {
    hash = await provider.request({ method: 'eth_sendTransaction', params: [{ from: account, to, data }] });
  } catch (e) {
    // Refused before anything was signed: a cancel, a provider error (not allowed, not
    // supported, bad parameters), or the wallet's own check (a gas estimate that reverts:
    // code 3, a -32015 with Nethermind's "Reverted 0x…", any data after it, or with plain
    // revert data in whole bytes, a selector long at least, since a bare "0x" is no sure
    // sign; or "execution reverted"; too little xDAI for gas). A disconnect (4900, 4901)
    // is not among them: a remote wallet may have sent it before its link dropped.
    // Where unsure, an error is a Sent: "may have been sent" when nothing was is a check
    // in the wallet's activity, the other way round a second payment.
    // Read from the error and the wrappers of the same request (its data, MetaMask's
    // `originalError`, ethers' `error` and `info.error`), not from a `cause`, which may be
    // of another request.
    const near = [e, e?.data, e?.data?.originalError, e?.error, e?.info?.error].filter((x) => x && typeof x === 'object');
    if (e?.code !== 4001 && (e?.code === 'ACTION_REJECTED' || near.some((x) => x.code === 4001))) {
      throw Object.assign(new Error(String(e?.message ?? 'Cancelled'), { cause: e }), { code: 4001 });
    }
    const words = near.map((x) => `${x.message ?? ''}`).join(' ');
    const estimateReverted = (x) => x.code === 3 || (x.code === -32015 && /^\s*(?:Reverted\s+0x[0-9a-f]*|0x(?:[0-9a-f]{2}){4,})\s*$/i.test(String(x.data ?? '')));
    if (near.some((x) => BEFORE_SEND.has(x.code) || estimateReverted(x)) || /execution reverted|insufficient funds|gas required exceeds/i.test(words)) throw e;
    // Any other error may come after the wallet sent it (a relay's timeout, an internal
    // error): its outcome is not known.
    const why = cut(plain(String(e?.message ?? (typeof e === 'string' ? e : ''))).replace(/[.\s]+$/, '') || (e?.code != null ? `error ${e.code}` : 'no reason given'), 300);
    throw Object.assign(new Sent(`${what} may have been sent: the wallet answered "${why}" when asked to send it. Check your wallet's activity and read the batches again before another try`, null, what), { code: e?.code });
  }
  if (typeof hash !== 'string' || !/^0x[0-9a-f]{64}$/i.test(hash)) {
    throw new Sent(`${what} may have been sent, but the wallet gave no transaction hash to follow: check your wallet's activity and read the batches again before another try`, null, what);
  }
  step(`Waiting for ${what} to be in a block…`);
  const end = Date.now() + timeoutMs;
  for (;;) {
    let r = null;
    try {
      r = await ask(provider, { method: 'eth_getTransactionReceipt', params: [hash] });
    } catch {
      // The transaction is out: a failed or unanswered poll says nothing about it. Ask again.
    }
    // A receipt that names no block (a pending one, as some nodes answer) is asked again,
    // whatever status it carries. One that names a block in any form is mined.
    if (r && pendingReceipt(r)) r = null;
    if (r) {
      // The receipt is mined (above), and its status does not change. Failed on a sure 0
      // in a block this page can read: a failure is the one answer that lets the reader
      // try again, so it rests on sure signs. A 0 in a block named in a form not read, or a
      // status not read (none, or a form not known), is said at once as a Sent. Done on a
      // sure 1 (its block, if read).
      const st = typeof r.status === 'string' ? r.status.trim() : r.status;
      const status = typeof st === 'boolean' || typeof st === 'bigint' || Number.isSafeInteger(st) ? BigInt(st)
        : typeof st === 'string' && /^0x[0-9a-f]{1,64}$/i.test(st) ? BigInt(st) : null;
      const at = blockOf(r.blockNumber);
      if (status === 0n && at !== null) throw new Error(`${what} failed on chain (${hash})`);
      if (status === 0n) {
        throw new Sent(`${what} was sent (${hash}) and its receipt says it failed, but names its block in a form this page cannot read: check your wallet's activity and read the batches again before another try`, hash, what);
      }
      if (status !== 1n) {
        throw new Sent(`${what} was sent (${hash}) and is in ${at !== null ? `block ${at}` : 'a block'}, but its receipt gives no status this page can read: check your wallet's activity and read the batches again before another try`, hash, what);
      }
      return { hash, block: at };
    }
    // A wallet may have replaced it (sped up or cancelled) under another hash.
    if (Date.now() > end) throw new Sent(`${what} was sent (${hash}) but is not in a block after ${timeoutMs / 60000} min. It may still go through, or the wallet may have replaced it: check your wallet's activity and read the batches again before another try`, hash, what);
    await sleep(2000);
  }
}

/**
 * Sends `amount` PLUR of xBZZ from `account` to `to`: the wallet that pays a publisher's
 * rolling batches (docs/rolling-batches.md), a plain token transfer. Checks the balance
 * first; returns `{hash, block}` as `sendTx` does.
 */
export async function fundWallet(provider, { contract, account, to, amount }, { step = () => {}, sleep, timeoutMs } = {}) {
  if (typeof to !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(to)) throw new Error('not an address to send to');
  if (typeof amount !== 'bigint' || amount <= 0n) throw new Error('enter an amount of xBZZ above 0');
  await toGnosis(provider);
  step('Reading your xBZZ…');
  const { token, balance } = await tokenState(provider, contract, account);
  if (balance < amount) throw new Error(`this account holds ${fmt(balance)} xBZZ, the transfer takes ${fmt(amount)}`);
  return sendTx(provider, account, token, TRANSFER + addr(to) + word(amount), 'the transfer', { step, sleep, timeoutMs });
}

/**
 * Tops up batch `id` by `perChunk` from `account`, `total` PLUR in all, the amount computed
 * from `depth` and `price` as the page read them. First, before anything is signed, it
 * checks what the contract would refuse or what would differ from what the reader was
 * shown: too little xBZZ, a paused contract, a batch that expired or ran out, another depth
 * (the batch grew since the read: the contract would take another amount), a price more
 * than 1 % off the one read, a balance after the top-up under the contract's floor
 * (`minimumValidityBlocks` at the price). Then, if the allowance falls short, it sets it to
 * exactly `total` (`approve`) and reads the allowance again until it shows at least `total`
 * (the wallet's node may not have the approval's block yet; the reader may have changed
 * the amount in the wallet, which is then named). It tries `topUp` as an `eth_call` and
 * sends it. The `eth_call` is tried once more a few seconds later after an approval (a
 * load-balanced node's backends may differ) or after an error that is no revert (a node
 * rate limiting); a revert without an approval is final. Every error after the approval went
 * through carries `approved: true` and `allowance`, the allowance last read (null if none
 * could be, or if it still read as before the approval: then it says nothing of it). Before each transaction the
 * wallet must still be on Gnosis. `step(text)` is told each stage. Resolves with `{hash,
 * block}` of the top-up once it is in a block; after a transaction was sent, a failure is
 * a `Sent` (its `what` says which transaction), and so is an error of the send itself,
 * which the wallet may have sent first, unless it shows it was refused before signing (a
 * cancel, codes 4100, 4200 and -32602, a gas estimate's revert (code 3, -32015 with
 * "Reverted 0x…" or at least a selector's worth of plain data in whole bytes, "execution
 * reverted"), too little xDAI for gas, each read from the error and the wrappers of the
 * same request, never a `cause`: thrown as they are; where unsure, a Sent); `block` is
 * null if the receipt names none. A check that found the batch's depth or the price moved since the read throws with
 * `stale: true` (the caller reads the batches again).
 */
export async function topUp(provider, { contract, account, id, perChunk, total, depth, price }, { step = () => {}, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), timeoutMs = 300000 } = {}) {
  await toGnosis(provider);
  step('Reading your xBZZ…');
  const { token, balance, allowance } = await tokenState(provider, contract, account);
  if (balance < total) throw new Error(`this account holds ${fmt(balance)} xBZZ, the top-up takes ${fmt(total)}`);
  const call = (data) => ask(provider, { method: 'eth_call', params: [{ to: contract, data }, 'latest'] });
  if (uint(await call(PAUSED))) throw new Error('the postage contract is paused');
  const stored = await call(BATCHES + id);
  if (uint(stored) === 0n) throw new Error('this batch has expired: a top-up cannot bring it back');
  const nowDepth = uint('0x' + String(stored).slice(66, 130));
  if (nowDepth !== BigInt(depth)) throw Object.assign(new Error(`the batch is at depth ${nowDepth} now, not ${depth} as read: the batches are being read again: try once the table shows the change (it may take a minute)`), { stale: true });
  if (total !== perChunk << nowDepth) throw new Error('the amount does not match the batch\'s depth: nothing was sent');
  const [remaining, nowPrice, floor] = await Promise.all([call(REMAINING + id), call(LAST_PRICE), call(MIN_VALIDITY)].map((p) => p.then(uint)));
  const p = BigInt(price);
  if (nowPrice * 100n > p * 101n || nowPrice * 101n < p * 100n) throw Object.assign(new Error(`the price is ${nowPrice} PLUR now, not ${p} as read: the batches are being read again: try once the table shows the change (it may take a minute)`), { stale: true });
  if (remaining === 0n) throw new Error('this batch has run out: a top-up cannot bring it back');
  if (remaining + perChunk < floor * nowPrice) throw new Error(`after this top-up the batch would hold less than the contract's minimum of ${floor} blocks: add more days`);
  const send = (to, data, what) => sendTx(provider, account, to, data, what, { step, sleep, timeoutMs });
  if (allowance < total) {
    await send(token, APPROVE + addr(contract) + word(total), 'the approval');
    let now = null; // the allowance last read
    try {
      step(`Reading the allowance the approval set (about ${Math.max(1, Math.ceil(timeoutMs / 10000))} s at most)…`);
      const end = Date.now() + timeoutMs / 10;
      for (;;) {
        try {
          // Each read bounded by the time left, but given at least 2 s: the loop ends at
          // most that past its bound, and its last read has a real chance.
          now = (await within(tokenState(provider, contract, account), Math.max(2000, end - Date.now()), 'no answer in time')).allowance;
        } catch {
          // ask again
        }
        if (now !== null && now >= total) break;
        // Any value short of the total is waited for, up to the bound: a node behind, or an
        // earlier approval still pending that lands before this one, shows another value
        // than the one from before as well as an amount changed in the wallet does.
        if (Date.now() >= end) {
          throw new Error(now === null
            ? 'the allowance could not be read after the approval: read the batches again and try again in a minute'
            // The old allowance still: the wallet's node is behind, or the reader set that
            // amount in the wallet; another one: the reader changed the amount there.
            : now === allowance
              ? `the allowance still reads ${fmt(now)} xBZZ, as before the approval: the wallet's node may be behind, or the amount was changed in the wallet. Try the top-up again in a minute: it reads the allowance first and asks for an approval only if it still falls short. If it asks, approve the amount as shown`
              : `the allowance is ${fmt(now)} xBZZ after the approval, the top-up takes ${fmt(total)}: if you changed the amount in the wallet, top up again and approve it as shown`);
        }
        await sleep(Math.min(2000, end - Date.now())); // the last read starts at the bound
      }
      return await checkAndSend(true);
    } catch (e) {
      // An allowance still as before tells nothing of what was approved (a node behind).
      throw withApproved(e, now === allowance ? null : now);
    }
  }
  return checkAndSend(false);

  async function checkAndSend(approved) {
    const data = TOP_UP + id + word(perChunk);
    step('Checking the top-up…');
    const dry = () => ask(provider, { method: 'eth_call', params: [{ from: account, to: contract, data }, 'latest'] });
    try {
      await dry();
    } catch (e) {
      // Asked again once: right after the approval (a load-balanced node may answer from a
      // backend behind the one that showed the allowance), or after an error that is no
      // revert (a node rate limiting, a dropped connection).
      if (isRevert(e) && !approved) throw new Error(`the contract would refuse this top-up: ${revertReason(e)}`);
      await sleep(approved ? 5000 : 2000);
      try {
        await dry();
      } catch (e2) {
        const why = revertReason(e2);
        const hasData = revertData(e2).some((d) => d.length >= 10); // here, data that is no known revert
        throw new Error(isRevert(e2) ? `the contract would refuse this top-up: ${why}` : `the top-up could not be checked${why ? ` (${why})` : ''}. Read the batches again and try again in a minute; if it fails the same way, unlock or reconnect the wallet. If that does not help either, the contract may be refusing it${hasData ? ' (the data in parentheses may say why)' : ''}`);
      }
    }
    return send(contract, data, 'the top-up');
  }
}

// The error `e` marked `approved: true` (the approval went through before it) with
// `allowance`, the allowance last read; a copy if the wallet's error cannot take the marks
// (frozen).
function withApproved(e, allowance) {
  if (!e || typeof e !== 'object') return Object.assign(new Error(String(e)), { approved: true, allowance });
  try {
    e.approved = true;
    e.allowance = allowance;
    if (e.approved === true && e.allowance === allowance) return e;
  } catch {
    // not extensible
  }
  const copy = new Error(String(e.message ?? e), { cause: e });
  if (e instanceof Error) Object.setPrototypeOf(copy, Object.getPrototypeOf(e)); // a Sent stays one
  for (const k of ['name', 'code', 'data', 'what', 'hash']) if (e[k] !== undefined) copy[k] = e[k];
  copy.approved = true;
  copy.allowance = allowance;
  return copy;
}

// PostageStamp's own errors (custom errors, found in its code on Gnosis 2026-12-08; there is
// no InsufficientBalance or TransferFailed in it), by selector: a refusal of the contract
// whatever a wallet or a node wraps it in (neither makes up these selectors).
export const POSTAGE_ERRORS = Object.freeze({
  '0x4ee9bc0f': 'BatchDoesNotExist',
  '0x68aebbc5': 'BatchExpired',
  '0x7103b805': 'BatchTooSmall',
  '0xd92e233d': 'ZeroAddress',
  '0xb72bcb2f': 'NotBatchOwner',
  '0xd5fd03fc': 'DepthNotIncreasing',
});

// The revert a failed eth_call's data plainly is, by its whole shape (so a hash that starts
// with a selector is none): one of PostageStamp's errors (no arguments: the selector, at
// most zero padding after it), an Error(string) (offset, length, text), a Panic (one word).
// Its name, null if none.
function knownRevert(d) {
  const sel = d.slice(0, 10).toLowerCase();
  const body = d.slice(10);
  if (POSTAGE_ERRORS[sel] && /^0*$/.test(body)) return POSTAGE_ERRORS[sel];
  if (sel === PANIC && /^[0-9a-f]{64}$/i.test(body)) return `Panic(${cut(`0x${BigInt('0x' + body).toString(16)}`, 12)})`;
  if (sel === ERROR_STRING && /^([0-9a-f]{64}){2,}$/i.test(body)) {
    const at = Number.parseInt(body.slice(0, 64), 16) * 2;
    const len = Number.parseInt(body.slice(at, at + 64), 16);
    const bytes = body.slice(at + 64, at + 64 + len * 2).match(/../g) ?? [];
    if (Number.isSafeInteger(at) && len >= 0 && bytes.length === len) {
      // Its text, shown as data: quoted, its own double quotes as ” (so it cannot close the
      // quote), cut by code point.
      return `"${cut(plain(new TextDecoder().decode(new Uint8Array(bytes.map((b) => Number.parseInt(b, 16))))).replaceAll('"', '”'), 56)}"`;
    }
  }
  return null;
}

// Whether a failed eth_call is plainly the contract's revert: code 3 (EIP-1474) at either
// level; data that is plainly a revert (`knownRevert`), own or nested by a wallet, whatever
// code is on it; any data under Nethermind's -32015 (a revert, or out of gas: the call
// carries no gas limit, so the wallet or the node picks one, and a top-up needs far less
// than either gives an eth_call); or "revert" in its words (Nethermind's "Reverted 0x…")
// unless a node failure's code and no execution error's answer is on it. Anything else is not told apart: it is asked
// again once, then reported in words naming both causes, with its data.
// A node failure's codes: a limit (-32005, HTTP 429), a resource not found or unavailable
// (-32001, -32002, which a wallet also gives for a request already pending).
const NODE_FAILURES = [-32005, 429, -32001, -32002];
function isRevert(e) {
  const codes = [e?.code, e?.data?.code];
  if (codes.includes(3)) return true;
  const data = revertData(e);
  if (data.some((d) => knownRevert(d))) return true;
  if (codes.includes(-32015) && data.some((d) => d.length >= 10)) return true;
  // An execution error's answer beside a node failure's code: -32015, or a -32000 in a
  // revert's known words, as its message or data: "execution reverted" anywhere, "reverted"
  // at the start (Nethermind's "Reverted 0x…") or after ":" or "=" (Hardhat's "…: reverted
  // with reason string", a status line's "status: reverted"); a server's -32000 may be
  // anything else ("failed to revert state" is none).
  const revertWords = (t) => typeof t === 'string' && /\bexecution reverted\b|^reverted\b|[:=]\s*reverted\b/i.test(t.trim());
  const exec = codes.includes(-32015) || [e, e?.data].some((x) => x?.code === -32000 && (revertWords(x?.message) || revertWords(x?.data)));
  const failed = codes.some((c) => NODE_FAILURES.includes(c)) && !exec;
  const inner = [typeof e?.data === 'string' ? e.data : e?.data?.message, typeof e?.data?.data === 'string' ? e.data.data : ''].join(' ');
  return !failed && /revert/i.test(`${e?.message ?? ''} ${inner}`);
}

// The hex in a failed eth_call's data: the string itself, or what follows Nethermind's
// "Reverted ".
function hexOf(d) {
  if (typeof d !== 'string') return null;
  const m = /^(?:Reverted\s+)?(0x[0-9a-f]*)$/i.exec(d.trim());
  return m ? m[1] : null;
}

// The hex strings a failed eth_call carries: `data`, or `data.data` where a wallet nests it.
const revertData = (e) => [hexOf(e?.data), hexOf(e?.data?.data)].filter(Boolean);

// A failed eth_call's reason, at most about 160 characters: the node's message, then what
// its data says: an Error(string)'s text, a Panic's code, else the selector and the start
// of its arguments.
function revertReason(e) {
  const raw = e?.data?.message || e?.message || (e == null || typeof e === 'object' ? '' : e);
  const text = cut(plain(raw).replace(/[.:\s]+$/, ''), 100);
  const d = revertData(e).find((x) => x.length >= 10);
  if (!d) return text;
  const known = knownRevert(d);
  const why = known ?? cut(d, 26);
  return text ? `${text} (${why})` : why;
}

/**
 * The page's words for a failed `topUp`: a cancel, a top-up sent whose outcome is not known,
 * an approval lost on its way, any other failure; and, after an approval went through,
 * that its allowance stands (as last read, if it was), unless a top-up that may be in a
 * block used it.
 */
export function topUpFailure(e) {
  const end = (t) => (/[.!?…]$/.test(t) ? t : `${t}.`);
  // A wallet's words, shown as data and capped; the page's own (a Sent's advice) whole.
  const words = e?.message || e?.data?.message || (e?.code != null ? `error ${e.code}` : e && typeof e === 'object' ? 'no reason given' : String(e ?? 'no reason given'));
  const said = e?.name === 'Sent' ? plain(words) : cut(plain(words), 600);
  const sentTopUp = e?.name === 'Sent' && e.what === 'the top-up';
  const msg = e?.code === 4001 ? 'Cancelled in the wallet.'
    : sentTopUp ? end(`${e.hash ? 'Sent, outcome' : 'Outcome'} not known yet: ${said}`)
      : e?.name === 'Sent' ? end(`The top-up was not sent: ${said}`)
        : end(`The top-up did not go through: ${said}`);
  if (!e?.approved || sentTopUp) return msg;
  const amount = typeof e.allowance === 'bigint' ? `up to ${fmt(e.allowance)} xBZZ` : 'the amount approved';
  return `${msg} The approval went through: it lets the postage contract take ${amount} from this account, and nothing more.`;
}

/** What the page says when a transfer to the rolling batches' wallet (`fundWallet`) failed. */
export function fundFailure(e) {
  const end = (t) => (/[.!?…]$/.test(t) ? t : `${t}.`);
  const words = e?.message || e?.data?.message || (e?.code != null ? `error ${e.code}` : 'no reason given');
  const said = (e?.name === 'Sent' ? plain(words) : cut(plain(words), 600)).replaceAll('read the batches again', 'read its balance again');
  return e?.code === 4001 ? 'Cancelled in the wallet.'
    : e?.name === 'Sent' ? end(`${e.hash ? 'Sent, outcome' : 'Outcome'} not known yet: ${said}`)
      : end(`The transfer did not go through: ${said}`);
}

/**
 * Waits until the wallet's node is `ahead` blocks past `block` (a read that many blocks
 * behind the head then shows it), at most `timeoutMs`. Whether it got there.
 */
export async function waitForBlock(provider, block, { ahead = 3, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), timeoutMs = 30000 } = {}) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    try {
      if (blockOf(await ask(provider, { method: 'eth_blockNumber' }, 10000)) >= block + ahead) return true;
    } catch {
      // ask again
    }
    if (Date.now() > end) return false;
    await sleep(2000);
  }
}

// A receipt naming no block: its number and its hash missing, or placeholders (zero, hex or
// decimal, an empty string, or the word "pending").
const placeholder = (x) => x == null || x === 0 || x === 0n || (typeof x === 'string' && /^((0x)?0*|pending)$/i.test(x.trim()));
const pendingReceipt = (r) => placeholder(r.blockNumber) && placeholder(r.blockHash);

// A block number as a node gives it (a 0x hex string) or a wallet that normalizes it (a
// number or bigint); null for anything else, a decimal string included.
function blockOf(x) {
  const n = typeof x === 'number' ? x : typeof x === 'bigint' && x <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(x) : typeof x === 'string' && /^0x[0-9a-f]{1,13}$/i.test(x.trim()) ? Number.parseInt(x.trim(), 16) : NaN;
  return Number.isSafeInteger(n) && n > 0 ? n : null;
}

const fmt = (plur) => (Number(plur) / 1e16).toFixed(2);
