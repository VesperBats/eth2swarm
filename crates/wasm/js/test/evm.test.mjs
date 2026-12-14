// evm.mjs in Node: the calls of crates/evm's tests (a token, and a proxy in front of it),
// run in the EVM module over the world they write (crates/evm/tests/world.json,
// `the_node_fixture_is_current` in crates/evm/src/tests.rs), `read` answering from it.
// Run after building the module:
//   cargo build -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { EvmError, context, load } from '../evm.mjs';

const repo = fileURLToPath(new URL('../../../../', import.meta.url));
const wasmPath = process.env.E2S_EVM_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_evm.wasm`;
const evm = await load(readFileSync(wasmPath));
const world = JSON.parse(readFileSync(`${repo}crates/evm/tests/world.json`, 'utf8'));

const accounts = new Map(world.accounts.map((a) => [a.address, a.account]));
const storage = new Map(world.storage.map((s) => [`${s.address}:${s.slot}`, s.value]));
const code = new Map(world.code.map((c) => [c.hash, c.code]));

/** `read` over the world, keeping what it is asked for in `log`. */
function reader(log = [], change = (x) => x) {
  return async (needs) => {
    log.push(needs);
    return change({
      accounts: needs.accounts.map((address) => ({ address, account: accounts.get(address) ?? null })),
      slots: needs.slots.map(({ address, slot }) => ({ address, slot, value: BigInt(storage.get(`${address}:${slot}`) ?? 0) })),
      code: needs.code.map(({ hash, from }) => {
        assert.ok(from.length > 0, 'code is asked for through an account that has it');
        return code.get(hash);
      }),
    });
  };
}

test('every call of the Rust tests gives the same answer here', async () => {
  const w = evm.world(world.header, world.chainId);
  for (const c of world.calls) {
    const log = [];
    const got = await w.call(c.to, c.data, reader(log));
    assert.deepEqual(got, c.outcome, `${c.to} ${c.data}`);
  }
  // Asked again, a call reads nothing: the world holds it all.
  const log = [];
  const again = world.calls[1];
  assert.deepEqual(await w.call(again.to, again.data, reader(log)), again.outcome);
  assert.equal(log.length, 0);
  w.close();
});

test('the first round asks for the caller and the target at once', async () => {
  const w = evm.world(world.header, world.chainId);
  const log = [];
  const c = world.calls[0];
  await w.call(c.to, c.data, reader(log));
  assert.deepEqual(new Set(log[0].accounts), new Set(['0x' + '00'.repeat(20), c.to]));
  // Then the token's code and the coinbase, then its slot: no read asked twice.
  const seen = log.flatMap((n) => [...n.accounts, ...n.slots.map((s) => `${s.address}:${s.slot}`), ...n.code.map((x) => x.hash)]);
  assert.equal(new Set(seen).size, seen.length);
  assert.ok(log.length <= 5, `${log.length} rounds`);
  w.close();
});

test('code that is not its hash never runs as the account\'s; too few rounds is an EvmError', async () => {
  const c = world.calls[0];
  const w = evm.world(world.header, world.chainId);
  const forged = reader([], (s) => ({ ...s, code: s.code.map((x) => x.slice(0, -2) + '00') }));
  // Forged code hashes to something else: the module holds it under that hash, and the
  // call asks for the real code again until it runs out of rounds.
  await assert.rejects(w.call(c.to, c.data, forged, { rounds: 4 }), EvmError);
  w.close();
  const short = evm.world(world.header, world.chainId);
  await assert.rejects(short.call(world.calls[1].to, world.calls[1].data, reader(), { rounds: 1 }), EvmError);
  short.close();
});

test('the context comes from a verified header; a header without its fields is refused', () => {
  const ctx = context(world.header, 1);
  assert.equal(ctx.stateRoot, world.header.stateRoot);
  assert.equal(ctx.coinbase, world.header.beneficiary);
  assert.equal(ctx.prevRandao, world.header.mixHash);
  assert.throws(() => context({ ...world.header, stateRoot: undefined }, 1), TypeError);
  // A context the module cannot read is refused.
  assert.throws(() => evm.world({ ...world.header, number: 'x' }, 1));
});
