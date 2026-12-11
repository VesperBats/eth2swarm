// Files joined from Freedom's chunks (transport.mjs, `freedomSource`, for a Freedom without
// `swarm_readData`, as on iOS) on real chunk trees: every file of more than one chunk in
// crates/wasm/tests/blocks1-store.bin, checked by the wasm module against its address.
// Needs the wasm module built, as trust.test.mjs; E2S_WASM names another.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { load, hex } from '../wasm/e2s.mjs';
import { readFile } from '../wasm/swarm.mjs';
import { ReadQueue } from '../src/queue.mjs';
import { freedomSource } from '../src/transport.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));
const e2s = await load(readFileSync(process.env.E2S_WASM ?? `${repo}target/wasm32-unknown-unknown/wasm/ethswarm_wasm.wasm`));

// The store: `tag ‖ address ‖ length (u32 LE) ‖ wire` per chunk, up to a 0xff (as
// crates/wasm/js/test/blocks1.test.mjs reads it).
const fixture = new Uint8Array(readFileSync(`${repo}crates/wasm/tests/blocks1-store.bin`));
const chunks = new Map();
for (let at = 0; fixture[at] !== 0xff;) {
  const address = hex(fixture.slice(at + 1, at + 33)).replace(/^0x/, '');
  const len = new DataView(fixture.buffer, fixture.byteOffset + at + 33, 4).getUint32(0, true);
  chunks.set(address, fixture.slice(at + 37, at + 37 + len));
  at += 37 + len;
}

// The content-addressed chunks, as `swarm_readChunk` answers them: `{span, payload}`.
const cacs = new Map();
for (const [address, wire] of chunks) {
  try {
    const c = e2s.checkedFileChunk(wire, '0x' + address);
    cacs.set(address, { span: c.span, data: c.payload });
  } catch {
    // a SOC
  }
}

test('files joined from swarm_readChunk check against their address', async () => {
  const calls = [];
  const call = async (method, params) => {
    calls.push(method);
    if (method !== 'swarm_readChunk') throw Object.assign(new Error(`Method not supported: ${method}`), { code: 4200 });
    const c = cacs.get(params.reference);
    if (!c) throw Object.assign(new Error('nf'), { data: { reason: 'chunk_not_found' } });
    return { span: c.span, data: c.data };
  };
  const src = freedomSource(call, new ReadQueue());
  // Every chunk over 4,096 bytes of span is the root of a file (a subtree is one too).
  const roots = [...cacs].filter(([, c]) => c.span > 4096n).map(([a]) => a);
  assert.ok(roots.some((a) => cacs.get(a).span > 4096n * 128n), 'a tree of more than two levels');
  for (const a of roots) {
    const data = await readFile(e2s, src, Buffer.from(a, 'hex'), { max: 1 << 30 }, 'a file');
    assert.equal(BigInt(data.length), cacs.get(a).span);
  }
  assert.equal(calls.filter((m) => m === 'swarm_readData').length, 1, 'swarm_readData is asked once');
});
