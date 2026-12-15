// The site as build.sh lays it out: every relative import of explorer/src resolves to a
// file the build copies, and every module parses. main.mjs, worker.mjs and dom.mjs need a
// browser to run, so no other test loads them.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const repo = fileURLToPath(new URL('../../', import.meta.url));
const src = `${repo}explorer/src/`;
const modules = readdirSync(src).filter((f) => f.endsWith('.mjs'));

// Imports a build may lack: the worker loads them only when present.
const OPTIONAL = new Set(['wasm/tx1.mjs', 'wasm/addr1.mjs', 'wasm/state1.mjs']);

// Where a site path comes from in the repository (build.sh).
function origin(sitePath) {
  if (sitePath.startsWith('src/')) return `${repo}explorer/${sitePath}`;
  if (sitePath === 'wasm/ethswarm_wasm.wasm' || sitePath === 'wasm/ethswarm_evm.wasm') return null; // built by cargo
  if (sitePath.startsWith('wasm/')) return `${repo}crates/wasm/js/${sitePath.slice(5)}`;
  return `${repo}explorer/${sitePath}`;
}

test('every module parses', () => {
  for (const m of modules) execFileSync(process.execPath, ['--check', `${src}${m}`]);
  assert.ok(modules.includes('main.mjs') && modules.includes('worker.mjs'));
});

test('every relative import resolves in the built layout', () => {
  const specifiers = /(?:from\s+|import\s*\(\s*|new URL\(\s*)'(\.{1,2}\/[^']+)'/g;
  let seen = 0;
  for (const m of modules) {
    for (const [, spec] of readFileSync(`${src}${m}`, 'utf8').matchAll(specifiers)) {
      const site = new URL(spec, `https://site/src/${m}`).pathname.slice(1);
      const file = origin(site);
      if (file === null) continue;
      // Optional until M7b ships it (worker.mjs, loadReaders): checked once it exists.
      if (OPTIONAL.has(site) && !existsSync(file)) continue;
      assert.ok(existsSync(file), `${m} imports ${spec}: the build has no ${site}`);
      seen++;
    }
  }
  assert.ok(seen > 10);
});

test('index.html loads what the build copies', () => {
  const html = readFileSync(`${repo}explorer/index.html`, 'utf8');
  for (const [, ref] of html.matchAll(/(?:src|href)="(\.\/[^"]+)"/g)) {
    assert.ok(existsSync(origin(ref.slice(2))), `index.html names ${ref}`);
  }
});

test('style.css loads what the build copies', () => {
  const css = readFileSync(`${repo}explorer/style.css`, 'utf8');
  let seen = 0;
  for (const [, ref] of css.matchAll(/url\("(\.\/[^"]+)"\)/g)) {
    assert.ok(existsSync(origin(ref.slice(2))), `style.css names ${ref}`);
    // A font ships with its license (build.sh, SIL OFL 1.1).
    if (ref.endsWith('.woff2')) assert.ok(existsSync(origin(ref.slice(2).replace(/\.woff2$/, '-OFL.txt'))), `${ref} has no license beside it`);
    seen++;
  }
  assert.equal(seen, 3);
});
