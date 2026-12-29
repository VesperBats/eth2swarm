// ERC-20 balances on the address page (docs/explorer-app.md, *Token balances*): the
// token's own `balanceOf` and `decimals` (and, for a token not on the list, `symbol`) run as
// local eth_calls in the browser's EVM (crates/wasm/js/evm.mjs) over state proved from
// state1. No RPC, no per-token layout:
// proxies (USDC) and odd tokens run their own code.

/**
 * The tokens every address page offers, per chain (the owner's decision, 2026-12-14: a fixed
 * list plus a box for any token's address). Each address and its symbol and decimals
 * checked against mainnet on 2026-12-14; SAFE and GNO added at the owner's request and
 * checked on 2026-12-20 (safe.global/token, docs.gnosischain.com/about/tokens/gno); COW
 * (CoW Protocol's token, not its vCOW 0xd057…8048; github.com/cowprotocol/token, Etherscan's
 * verified contract) and Gnosis' OWL (its TokenOWLProxy; npm @gnosis.pm/owl-token) added at
 * the owner's request and checked on 2026-12-23, each `name()` and `symbol()` read on chain.
 * A listed token's symbol is the list's; its balance and decimals are what the token answers.
 */
export const TOKENS = {
  1: [
    ['USDC', '0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48', 6],
    ['USDT', '0xdac17f958d2ee523a2206206994597c13d831ec7', 6],
    ['DAI', '0x6b175474e89094c44da98b954eedeac495271d0f', 18],
    ['WETH', '0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2', 18],
    ['WBTC', '0x2260fac5e5542a773aa44fbcfedf7c193bc2c599', 8],
    ['stETH', '0xae7ab96520de3a18e5e111b5eaab095312d7fe84', 18],
    ['wstETH', '0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0', 18],
    ['LINK', '0x514910771af9ca656af840dff83e8264ecf986ca', 18],
    ['UNI', '0x1f9840a85d5af5bf1d1762f925bdaddc4201f984', 18],
    ['MKR', '0x9f8f72aa9304c8b593d555f12ef6589cc3a579a2', 18],
    ['BZZ', '0x19062190b1925b5b6689d7073fdfc8c2976ef8cb', 16],
    ['SAFE', '0x5afe3855358e112b5647b952709e6165e1c1eeee', 18],
    ['GNO', '0x6810e776880c02933d47db1b9fc05908e5386b96', 18],
    ['COW', '0xdef1ca1fb7fbcdc777520aa7f396b4e015f497ab', 18],
    ['OWL', '0x1a5f9352af8af974bfc03399e3767df6370d82e4', 18],
  ].map(([symbol, address, decimals]) => ({ symbol, address, decimals })),
};

/**
 * The fixed list of chain `chainId`, or none: `[{symbol, address, decimals}]`. `decimals`
 * is what each token's `decimals()` answers (fixed in their code), for showing a transfer's
 * amount without running the token; a balance still reads the token's own answer.
 */
export const tokensOf = (chainId) => TOKENS[chainId] ?? [];

const ADDRESS = /^0x[0-9a-fA-F]{40}$/;

/** `0x` and 40 hex digits, lower case, or a `TypeError`. */
export function tokenAddress(s) {
  const a = String(s ?? '').trim();
  if (!ADDRESS.test(a)) throw new TypeError(`not an address: ${a || '(empty)'}`);
  return a.toLowerCase();
}

/**
 * The most accounts, slots and code one token's three calls may read, over all their rounds:
 * a proxied token reads about ten. A pasted address whose code reads more is refused rather
 * than read through the page's request budget.
 */
export const READ_BUDGET = 64;

/** Calldata of the three calls. */
export const calls = {
  balanceOf: (holder) => '0x70a08231' + tokenAddress(holder).slice(2).padStart(64, '0'),
  decimals: '0x313ce567',
  symbol: '0x95d89b41',
};

const words = (hex) => {
  const s = hex.startsWith('0x') ? hex.slice(2) : hex;
  return s.length % 64 === 0 ? s.match(/.{64}/g) ?? [] : null;
};

/** A `uint256` return value, or null when the output is not one word or more. */
export function decodeUint(out) {
  const w = words(out);
  return w && w.length >= 1 ? BigInt('0x' + w[0]) : null;
}

/** `decimals()`: 0 to 255 (the type is `uint8`), else null. */
export function decodeDecimals(out) {
  const d = decodeUint(out);
  return d !== null && d <= 255n ? Number(d) : null;
}

/**
 * `symbol()`: an ABI `string`, or a `bytes32` (MKR, SAI) up to its first zero byte; null for
 * anything else, or text that is not short printable UTF-8.
 */
export function decodeSymbol(out) {
  const w = words(out);
  if (!w || w.length === 0) return null;
  let bytes;
  const offset = BigInt('0x' + w[0]);
  if (w.length >= 3 && offset === 32n) {
    const len = Number(BigInt('0x' + w[1]));
    if (len > 64 || len > (w.length - 2) * 32) return null;
    bytes = hexBytes(w.slice(2).join('')).slice(0, len);
  } else if (w.length === 1) {
    bytes = hexBytes(w[0]);
    const end = bytes.indexOf(0);
    bytes = end < 0 ? bytes : bytes.slice(0, end);
  } else {
    return null;
  }
  let text;
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
  // No control or format characters (a symbol that steers the text around it), at most 32.
  if (text.length === 0 || text.length > 32 || /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(text)) return null;
  return text;
}

function hexBytes(s) {
  const b = new Uint8Array(s.length / 2);
  for (let i = 0; i < b.length; i++) b[i] = parseInt(s.slice(2 * i, 2 * i + 2), 16);
  return b;
}

/**
 * The `read` an EVM world asks for state through (evm.mjs, `World.call`), over a state1
 * reader at the base's block, or `atVersion` of one at a version's, whose verified header is
 * `header`: each account with its code (`code()`), slots per account (`storage()`), all proved against the
 * header's state root. An address the base does not hold (a part) cannot be read: the call
 * fails with `Outside`.
 */
export function stateReader(state, header) {
  const make = (budget) => Object.assign(reader(state, header, budget), { withBudget: make });
  return make({ left: Infinity });
}

/**
 * A state1 reader's versioned reads (`accountAt()`, `codeAt()`, `storageAt()`) under the
 * names `stateReader` reads by, for a header above the base's block.
 */
export const atVersion = (state) => ({
  account: (address, header) => state.accountAt(address, header),
  code: (address, header) => state.codeAt(address, header),
  storage: (address, slots, header) => state.storageAt(address, slots, header),
});

function reader(state, header, budget) {
  const outside = (a) => Object.assign(new Error(`the state data this explorer reads does not hold ${a}`), { name: 'Outside' });
  return async (needs) => {
    // A bound on what one token (or lookup: `budget.what`) may cost the page: accounts,
    // slots and code read, all rounds.
    const n = needs.accounts.length + needs.slots.length + needs.code.length;
    if (n > budget.left) throw Object.assign(new Error(`the call reads more state than ${budget.what ?? 'a token balance'} may (${budget.limit ?? READ_BUDGET} items)`), { name: 'OverBudget' });
    budget.left -= n;
    const bySlots = new Map();
    for (const { address, slot } of needs.slots) {
      if (!bySlots.has(address)) bySlots.set(address, []);
      bySlots.get(address).push(slot);
    }
    if (needs.code.some((c) => !c.from?.length)) throw new Error('code asked for through no account');
    const codeFrom = new Set(needs.code.map((c) => c.from[0]));
    const [accounts, slots, code] = await Promise.all([
      Promise.all(needs.accounts.map(async (address) => {
        // With its code, which a call mostly runs; code not on the node fails only a call
        // that asks for it (the account alone then, read from the same records).
        let r;
        try {
          r = await state.code(address, header);
        } catch (e) {
          if (e?.name !== 'Missing') throw e;
          r = await state.account(address, header);
        }
        if (r.outside) throw outside(address);
        return r;
      })),
      Promise.all([...bySlots].map(async ([address, list]) => {
        const r = await state.storage(address, list, header);
        if (r.outside) throw outside(address);
        return list.map((slot) => ({ address, slot, value: r.slots?.get(slot) ?? 0n }));
      })),
      Promise.all([...codeFrom].filter((a) => !needs.accounts.includes(a)).map(async (a) => {
        const r = await state.code(a, header);
        if (r.outside) throw outside(a);
        return r;
      })),
    ]);
    return {
      // What they were proved against: the module refuses them for a world at another root.
      stateRoot: header.stateRoot,
      accounts: accounts.map((r, i) => ({ address: needs.accounts[i], account: r.account })),
      slots: slots.flat(),
      code: [...accounts, ...code].filter((r) => r.code?.length).map((r) => r.code),
    };
  };
}

/** Failures that are not a token's own: the list stops, and the read throws them. */
const NOT_THE_TOKEN = new Set(['NoStorage', 'Unavailable', 'Replaced', 'Stopped', 'ReleaseGone']);

export function notTheToken(e) {
  return NOT_THE_TOKEN.has(e?.name) || e instanceof WebAssembly.RuntimeError || /trapped earlier/.test(e?.message ?? '');
}

/**
 * The balances of `holder` in `tokens` (`[{address, symbol?}]`) in `world` (an EVM world at
 * the block read): `[{address, symbol, listed, decimals, balance, notes}]`. `symbol` is the
 * list's for a listed token (`listed` true), else what the contract answers (null when it
 * does not, or not as text the page shows); `decimals` as the token answers, or null;
 * `balance` a bigint; `notes` what of `decimals` and `symbol` could not be read (the balance
 * stands). `{address, error}` for a token whose `balanceOf` failed: not a contract, a revert,
 * or state that could not be read (`missing` true when it is not on the node yet, `unread`
 * the failure's name, `Missing` or `VerifyError`, when another block's may do). Failures
 * that are not the token's (a node that refuses, a chain replaced, a module that trapped)
 * end the list and are thrown; so does `stop()` turning true before a token or a call. One
 * token at a time: its reads are paced like the rest of the page's. A call that fails with
 * an error `again` accepts (one lost request of the thousands a version's list takes) is
 * run once more: what it read already is cached.
 */
export async function balances(world, read, holder, tokens, stop = () => false, again = () => false) {
  const out = [];
  const halt = () => {
    if (stop()) throw Object.assign(new Error('the read was stopped: its chain or reader changed'), { name: 'Stopped' });
  };
  for (const t of tokens) {
    halt();
    const address = tokenAddress(t.address);
    // A budget per token (`READ_BUDGET`): `read` may be a `stateReader` or any function.
    const budget = { left: READ_BUDGET };
    const readOne = typeof read === 'function' && read.withBudget ? read.withBudget(budget) : read;
    const run = async (data) => {
      halt();
      const left = budget.left;
      const r = await world.call(address, data, readOne).catch((e) => {
        if (notTheToken(e) || !again(e)) throw e;
        halt();
        budget.left = left;
        return world.call(address, data, readOne);
      });
      return r.status === 'done' ? r.output : null;
    };
    let balance;
    try {
      balance = decodeUint((await run(calls.balanceOf(holder))) ?? '0x');
    } catch (e) {
      if (notTheToken(e)) throw e;
      out.push({ address, symbol: t.symbol ?? null, listed: !!t.symbol, error: e.message, missing: e.name === 'Missing', outside: e.name === 'Outside', unread: e.name === 'Missing' || e.name === 'VerifyError' ? e.name : null });
      continue;
    }
    if (balance === null) {
      out.push({ address, symbol: t.symbol ?? null, listed: !!t.symbol, error: 'no balanceOf: not an ERC-20 token, or no contract at this address' });
      continue;
    }
    // The balance stands whatever these two do: a field that fails is null, with a note.
    const notes = [];
    const field = async (name, data, decode) => {
      try {
        return decode((await run(data)) ?? '0x');
      } catch (e) {
        if (notTheToken(e)) throw e;
        const why = {
          Missing: 'not readable from this node yet',
          Outside: 'not in the state data this explorer reads',
          OverBudget: 'past the reads a token may take',
        }[e.name] ?? 'not answered';
        notes.push(`${name} ${why}`);
        return null;
      }
    };
    const decimals = await field('decimals', calls.decimals, decodeDecimals);
    const answered = t.symbol ? null : await field('symbol', calls.symbol, decodeSymbol);
    out.push({ address, symbol: t.symbol ?? answered, listed: !!t.symbol, decimals, balance, notes });
  }
  return out;
}
