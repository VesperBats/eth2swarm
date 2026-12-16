// Every release of the site has URLs of its own (explorer/build.sh, `v/<version>/`). A page
// kept from an earlier release may name files the site no longer has; these helpers tell
// such a release from a node that is only slow or refuses a request.

/** An AbortSignal that fires after `ms`, also where `AbortSignal.timeout` is missing. */
export function timeoutSignal(ms) {
  if (typeof AbortSignal.timeout === 'function') return AbortSignal.timeout(ms);
  const ac = new AbortController();
  setTimeout(() => ac.abort(new Error(`no answer within ${ms / 1000} s`)), ms);
  return ac.signal;
}

/**
 * Whether a status says the file is not there: 404 or 410, what Bee, the gateway and
 * eth.limo answer for a path a manifest lacks (checked 2026-12-06).
 */
export function absentStatus(status) {
  return status === 404 || status === 410;
}

/**
 * Asks with `GET`, past the cache, for at most 5 s: true if the site says `url` is not
 * there, false if it is, null if it did not say (a network error, no answer, another
 * status). `GET`, not `HEAD`, so the answer does not rest on how a node or Freedom's
 * `bzz://` handler treats `HEAD`; it runs on failure paths only, for small files.
 */
export async function absent(url, fetchFn = fetch) {
  try {
    const r = await fetchFn(url, { cache: 'no-store', signal: timeoutSignal(5000) });
    r.body?.cancel?.().catch?.(() => {});
    if (r.ok) return false;
    return absentStatus(r.status) ? true : null;
  } catch {
    return null;
  }
}
