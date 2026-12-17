import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseRelease, releaseText, commitUrl } from '../src/version.mjs';

const C = '0123456789abcdef0123456789abcdef01234567';

test('a release names its version and commit', () => {
  const r = parseRelease(JSON.stringify({ version: '0.1.0', commit: C }));
  assert.deepEqual(r, { version: '0.1.0', commit: C });
  assert.equal(releaseText(r), 'Version 0.1.0 · commit 0123456');
  assert.equal(commitUrl(r), `https://github.com/VesperBats/eth2swarm/commit/${C}`);
});

test('anything else is a development build, never an error', () => {
  for (const text of [null, '', '{', 'null', '{"version":"dev","commit":null}',
    JSON.stringify({ version: 'v0.1.0', commit: C.slice(0, 7) }),
    JSON.stringify({ version: '0.1.0<script>', commit: C.toUpperCase() })]) {
    const r = parseRelease(text);
    assert.equal(r.version, null, text);
    assert.equal(r.commit, null, text);
    assert.equal(releaseText(r), 'Development build');
    assert.equal(commitUrl(r), null);
  }
  // A commit without a version: a build from a commit that is not a release.
  assert.equal(releaseText(parseRelease(JSON.stringify({ commit: C }))), 'Development build · commit 0123456');
});
