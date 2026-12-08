// Topping up a postage batch from the reader's own wallet (docs/explorer-app.md, *Batch
// funding*): a browser wallet found through EIP-6963 or `window.ethereum` (MetaMask,
// Rabby, Freedom Browser), switched to Gnosis Chain, sets its allowance to exactly the xBZZ
// a top-up takes and calls PostageStamp's `topUp`. Every transaction is the wallet's: it shows the
// call and the reader signs it there. The app holds no key and no funds. Its outside world
// (the provider, timers) comes in as arguments, tested with fakes.

import { DAY_BLOCKS } from './funding.mjs';

export const GNOSIS_CHAIN = {
  chainId: '0x64',
  chainName: 'Gnosis',
  nativeCurrency: { name: 'xDAI', symbol: 'XDAI', decimals: 18 },
  rpcUrls: ['https://rpc.gnosischain.com'],
  blockExplorerUrls: ['https://gnosisscan.io'],
};

// Function selectors (keccak256 of each signature, first four bytes).
const TOP_UP = '0xb67644b9'; // topUp(bytes32,uint256)
const BZZ_TOKEN = '0x420fc4db'; // bzzToken()
const APPROVE = '0x095ea7b3'; // approve(address,uint256)
const ALLOWANCE = '0xdd62ed3e'; // allowance(address,address)
const BALANCE_OF = '0x70a08231'; // balanceOf(address)
const BATCHES = '0xc81e25ab'; // batches(bytes32): owner first
const REMAINING = '0xd71ba7c4'; // remainingBalance(bytes32)
const LAST_PRICE = '0x053f14da'; // lastPrice()
const MIN_VALIDITY = '0xdd483cfb'; // minimumValidityBlocks()
const PAUSED = '0x5c975abb'; // paused()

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
    found.push({ name: String(d.info?.name ?? 'Browser wallet').slice(0, 40), provider: d.provider });
  };
  win.addEventListener('eip6963:announceProvider', on);
  win.dispatchEvent(new win.Event('eip6963:requestProvider'));
  await new Promise((r) => setTimeout(r, waitMs));
  win.removeEventListener('eip6963:announceProvider', on);
  if (!found.length && win.ethereum?.request) {
    found.push({ name: win.ethereum.isFreedom ? 'Freedom Browser' : win.ethereum.isMetaMask ? 'MetaMask' : 'Browser wallet', provider: win.ethereum });
  }
  return found;
}

/**
 * Whether a wallet event changes what the app is connected to: `chainChanged` to another
 * chain than Gnosis (a hex string, or a number from older wallets), or `accountsChanged` to
 * another first account than `account` (lowercase). The app's own switch to Gnosis is none.
 */
export function walletChanged(v, account) {
  if (Array.isArray(v)) return String(v[0] ?? '').toLowerCase() !== account;
  return Number(v) !== 100;
}

/** Asks the wallet for an account and switches it to Gnosis Chain (adding the chain if it does not know it). The account, lowercase. */
export async function connect(provider) {
  const accounts = await provider.request({ method: 'eth_requestAccounts' });
  if (!Array.isArray(accounts) || !/^0x[0-9a-fA-F]{40}$/.test(accounts[0] ?? '')) throw new Error('the wallet gave no account');
  await toGnosis(provider);
  return accounts[0].toLowerCase();
}

async function toGnosis(provider) {
  if ((await provider.request({ method: 'eth_chainId' }))?.toLowerCase() === GNOSIS_CHAIN.chainId) return;
  try {
    await provider.request({ method: 'wallet_switchEthereumChain', params: [{ chainId: GNOSIS_CHAIN.chainId }] });
  } catch (e) {
    if (e?.code !== 4902 && e?.data?.originalError?.code !== 4902) throw e;
    await provider.request({ method: 'wallet_addEthereumChain', params: [GNOSIS_CHAIN] });
  }
  if ((await provider.request({ method: 'eth_chainId' }))?.toLowerCase() !== GNOSIS_CHAIN.chainId) throw new Error('the wallet is not on Gnosis Chain');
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
  const call = (to, data) => provider.request({ method: 'eth_call', params: [{ to, data }, 'latest'] });
  const t = await call(contract, BZZ_TOKEN);
  if (typeof t !== 'string' || !/^0x0{24}[0-9a-fA-F]{40}$/.test(t)) throw new Error(`the wallet's node gave no token address for PostageStamp (${String(t).slice(0, 80)}): is it on Gnosis Chain?`);
  const token = '0x' + t.slice(26, 66).toLowerCase();
  const [balance, allowance] = await Promise.all([
    call(token, BALANCE_OF + addr(account)).then(uint),
    call(token, ALLOWANCE + addr(account) + addr(contract)).then(uint),
  ]);
  return { token, balance, allowance };
}

/**
 * Tops up batch `id` by `perChunk` from `account`, `total` PLUR in all. First, before
 * anything is signed, it checks what the contract would refuse: too little xBZZ, a paused
 * contract, a batch that expired, a balance after the top-up under the contract's floor
 * (`minimumValidityBlocks` at today's price). Then, if the allowance falls short, it sets it
 * to exactly `total` (`approve`), tries `topUp` as an `eth_call` and sends it. `step(text)`
 * is told each stage. Resolves with the top-up's transaction hash once it is in a block.
 */
export async function topUp(provider, { contract, account, id, perChunk, total }, { step = () => {}, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), timeoutMs = 300000 } = {}) {
  await toGnosis(provider);
  step('Reading your xBZZ…');
  const { token, balance, allowance } = await tokenState(provider, contract, account);
  if (balance < total) throw new Error(`this account holds ${fmt(balance)} xBZZ, the top-up takes ${fmt(total)}`);
  const call = (data) => provider.request({ method: 'eth_call', params: [{ to: contract, data }, 'latest'] });
  if (uint(await call(PAUSED))) throw new Error('the postage contract is paused');
  if (uint(await call(BATCHES + id)) === 0n) throw new Error('this batch has expired: a top-up cannot bring it back');
  const [remaining, price, floor] = await Promise.all([call(REMAINING + id), call(LAST_PRICE), call(MIN_VALIDITY)].map((p) => p.then(uint)));
  if (remaining === 0n) throw new Error('this batch has run out: a top-up cannot bring it back');
  if (remaining + perChunk < floor * price) throw new Error(`after this top-up the batch would hold less than the contract's minimum of ${floor} blocks: add more days`);
  const send = async (to, data, what) => {
    step(`Confirm ${what} in your wallet…`);
    const hash = await provider.request({ method: 'eth_sendTransaction', params: [{ from: account, to, data }] });
    step(`Waiting for ${what} to be in a block…`);
    const end = Date.now() + timeoutMs;
    for (;;) {
      const r = await provider.request({ method: 'eth_getTransactionReceipt', params: [hash] });
      if (r) {
        if (r.status !== '0x1') throw new Error(`${what} failed on chain (${hash})`);
        return hash;
      }
      // A wallet may have replaced it (sped up or cancelled) under another hash: it may
      // still go through, so the reader is told to look before trying again.
      if (Date.now() > end) throw new Error(`${what} (${hash}) is not in a block after ${timeoutMs / 60000} min. It may still go through, or the wallet may have replaced it: check your wallet's activity and the table above before trying again`);
      await sleep(2000);
    }
  };
  if (allowance < total) await send(token, APPROVE + addr(contract) + word(total), 'the approval');
  const data = TOP_UP + id + word(perChunk);
  step('Checking the top-up…');
  try {
    await provider.request({ method: 'eth_call', params: [{ from: account, to: contract, data }, 'latest'] });
  } catch (e) {
    throw new Error(`the contract would refuse this top-up: ${e?.data?.message ?? e?.message ?? e}`);
  }
  return send(contract, data, 'the top-up');
}

const fmt = (plur) => (Number(plur) / 1e16).toFixed(2);
