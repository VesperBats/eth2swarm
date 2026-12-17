// The release a page belongs to (explorer/build.sh writes it into index.html as
// `<script type="application/json" id="e2s-release">`): its version and the commit it was
// built from, shown in the colophon of every page, in the settings and on the error page,
// so a report names what it is about. build.sh writes the colophon's text as releaseText
// does (app.test.mjs compares them). A page built without them (a dev server, a test build) is a development build.

/** The repository the commits are in. */
export const REPO = 'https://github.com/VesperBats/eth2swarm';

const VERSION = /^[0-9]+\.[0-9]+\.[0-9]+$/;
const COMMIT = /^[0-9a-f]{40}$/;

/**
 * The release in `text` (the JSON of `<script id="e2s-release">`): `{version, commit}`,
 * each null where the build gave none or something else than a version (`1.2.3`) or a
 * full commit hash. Never throws: a page shows what it knows.
 */
export function parseRelease(text) {
  let r;
  try {
    r = JSON.parse(text ?? 'null');
  } catch {
    r = null;
  }
  const version = typeof r?.version === 'string' && VERSION.test(r.version) ? r.version : null;
  const commit = typeof r?.commit === 'string' && COMMIT.test(r.commit) ? r.commit : null;
  return { version, commit };
}

/** The release as one line: "Version 0.1.0 · commit abc1234", or a development build. */
export function releaseText({ version, commit } = {}) {
  const v = version ? `Version ${version}` : 'Development build';
  return commit ? `${v} · commit ${commit.slice(0, 7)}` : v;
}

/** The commit's page, or null. */
export function commitUrl({ commit } = {}) {
  return commit ? `${REPO}/commit/${commit}` : null;
}
