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
const OPTIONAL = new Set(['wasm/tx1.mjs', 'wasm/addr1.mjs', 'wasm/addr1-tip.mjs', 'wasm/state1.mjs']);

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

// What the build ships of explorer/ beside the modules is style.css and fonts/*.woff2 with
// their *-OFL.txt (build.sh): every url() in style.css is one of those fonts, written
// url("./fonts/<name>.woff2"), and has its license beside it. app.test.mjs checks a
// build holds every one.
test('style.css loads only fonts, each with its license', () => {
  // Without comments, which may name a url() of their own.
  const css = readFileSync(`${repo}explorer/style.css`, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const refs = [...css.matchAll(/url\("\.\/(fonts\/[A-Za-z0-9_-]+\.woff2)"\)/g)].map((m) => m[1]);
  assert.equal(refs.length, (css.match(/url\(/g) || []).length, 'a url() in another form or to another file');
  assert.ok(refs.length > 0);
  for (const ref of refs) {
    assert.ok(existsSync(origin(ref)), `style.css names ${ref}`);
    assert.ok(existsSync(origin(ref.replace(/\.woff2$/, '-OFL.txt'))), `${ref} has no license beside it`);
  }
});
