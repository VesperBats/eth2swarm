// The page's main thread (docs/explorer-app-plan.md, *Code layout in the browser*):
// routing, rendering, the settings panel, the data-node choice and, in Freedom Browser,
// the `window.swarm` transport the worker's reads go through. It shows only what the
// worker verified, but for the upload progress of a page that waits and the settings'
// batch funding when it is read through an RPC (funding.mjs), both marked unverified, and
// the batches' fill, the publisher's word (fill records, marked reported, not proven); read
// from the release's postage records on Swarm, the funding is verified like the rest.

import { parseConfig } from './config.mjs';
import { parseRoute, parseAnchor, href, classifySearch } from './routes.mjs';
import { nodeCandidates, parseNodeUrl, mixedContent, sharedOrigin, isLoopback, LOCAL_NODE, GATEWAY } from './node.mjs';
import { connectFreedom, freedomConnected, isFreedom, serveFreedom } from './freedom.mjs';
import { FREEDOM_BUDGET } from './queue.mjs';
import { absent } from './release.mjs';
import { h, clear, labelCells } from './dom.mjs';
import { keepCheckpoint, checkKept } from './keep.mjs';
import { steps } from './loading.mjs';
import { fillStatus, currentBatches, readFunding, provenFunding, fundingRows, fundingDue, topUpHint, rpcUrl, bzz, parseBzz, walletRow, LOW_DAYS, CRITICAL_DAYS, TARGET_DAYS, WALLET_LOW_DAYS } from './funding.mjs';
import { findWallets, isMobile, metamaskLink, walletChanged, connect as connectAccount, tokenState, fundWallet, fundFailure, topUp, topUpAmount, topUpFailure, waitForBlock, disconnect, LEFT_CONNECTED } from './wallet.mjs';
import { age, when, count, eth, gwei, progressText, roleNames, short, size, TRACE, LIST_ROLES, units, verdict, shownAsData, indexNote, indexReach, headReach, headFailed, noAppearance } from './format.mjs';
import { tokensOf, tokenAddress } from './tokens.mjs';
import { Resync } from './resync.mjs';
import { explain as explainFor } from './explain.mjs';
import { isNormalized, ensOn, ensRefusal, contenthashUrl } from './ens.mjs';
import { parseRelease, releaseText, commitUrl } from './version.mjs';
import { feedbackUrl, hideHostText, lightClientText, nodeKey, nodeNamed, pickedPrivate, publicSite, reportedNode, reportedRoute, reportedSite, ISSUE_URL } from './feedback.mjs';

const app = {
  config: null, // the release's (index.html), its owners those of the catalog in use (catalog.mjs)
  shippedLc1: null, // the release's lc1 owner, which a kept checkpoint is filed under
  catalog: null, // what the worker says of the catalog feed (catalog.mjs, `catalogInfo`)
  worker: null,
  workerUrl: null, // the worker's module, asked again when the worker did not load
  reloading: false, // releaseGone is loading the page once more
  calls: new Map(),
  nextCall: 1,
  chain: null,
  node: null, // {kind, url?, why, name}
  chosen: null, // a node chosen for this session (settings, or an accepted `node=`)
  triedPrivate: false, // a node that may name someone was tried in this visit (feedback.mjs `hideHostText`)
  freedomOff: null, // why Freedom's node refused reads (Identity & Wallet off, node stopped, origin refused)
  fallback: null, // the one switch away from Freedom's node, shared by concurrent pages
  nodeSeq: 0, // the newest node switch: an older one that ends later is not applied
  anchor: null, // an anchor the user accepted (a link or the settings), else the shipped one
  anchorFrom: null, // where `anchor` came from: 'link', 'settings' (this session) or 'remembered' (this browser); 'fallback': the shipped anchor for this visit, a kept checkpoint's bootstrap not returned
  anchorGen: 0, // bumped by every anchor change, when it starts
  keeping: null, // a waiting "Use and keep": the generations of its own anchor changes
  notice: null, // a line about the anchor shown above every page (a kept one dropped or not kept)
  dismissed: new Set(), // `node=` / `anchor=` / `anchor-error=` values the user declined this session
  resync: new Resync(), // a new anchor or node since a reading render drew (resync.mjs)
  persistent: false,
  shown: null, // shownKey of the light client's answer on the home page
  trust: null, // the light client's newest answer any page asked for, for a problem report (feedback.mjs)
  drawn: null, // the route the view shows (a redraw of it keeps it up while it reads)
  budgetLeft: 0,
  usage: null, // {requests, bytes, budget}: what reads used of Freedom's window
  usageTimer: null,
  shownOffer: false, // whether the footer drew the Connect offer (`usageOffer`)
  freedomConnected: false, // this origin is connected in Freedom: the larger read budget
  freedomUnknown: false, // Freedom did not say whether it is (no answer, or none we read)
  freedomDeclined: false, // the user declined Freedom's connection prompt
  connects: 0, // counts connects, so an answer asked for before one does not undo it
  budgetTimer: null,
  ready: false,
  error: null,
  activity: { reads: 0, net: 0, bytes: 0, last: null }, // the worker's newest read counters (loading.mjs)
  watchers: new Set(), // the loading steps shown, told of each new `activity`
  synced: null, // where the light client's newest sync started (the worker's `sync` event)
  syncing: false, // a light client sync is running: the newest one started (`synced.id`) has not ended
  boot: null, // the start's loading steps, which the first page's steps carry on
  nodeStep: null, // the start's Data node step, told when a fallback moves off Freedom's node
  funding: null, // the settings' batch funding (funding.mjs, wallet.mjs): the read and its RPC choice, the wallet, a running top-up; see `fundingSettings`
};

const view = document.getElementById('view');
const footer = document.getElementById('node');
// The release this page is (version.mjs), from index.html: a page without one is a
// development build.
const release = parseRelease(document.getElementById('e2s-release')?.textContent);
// The release, linked to its commit when it names one.
function releaseLine() {
  const url = commitUrl(release);
  return url ? h('a', { href: url, target: '_blank', rel: 'noopener noreferrer' }, releaseText(release)) : releaseText(release);
}
// Into the colophon, on every page.
function showRelease() {
  const el = document.getElementById('e2s-version');
  if (el) {
    clear(el);
    el.append(releaseLine(), '.');
  }
}

// The colophon's "Report a problem" link (feedback.mjs): its URL is made from what the page
// knows at the moment it is used, so a report names the page and state the visitor was on.
// It reads nothing: no node, no RPC, no storage.
function feedbackInfo() {
  const route = parseRoute(location.hash);
  const node = app.node;
  // A node someone picked (`node=`, or the settings once its probe answered).
  const private_ = (url) => pickedPrivate(url, { gateway: GATEWAY, loopback: isLoopback, parse: parseNodeUrl });
  // The site and the page's own node are named only where the site names no one; text
  // that may name a host the report does not (warnings, error messages: one names the
  // site's origin for a node's CORS setting) is left out, also for a site not named.
  const siteShown = publicSite(location, isLoopback);
  const opts = { gateway: GATEWAY, loopback: isLoopback, siteShown };
  const named = reportedNode(node, opts);
  const hideNodeText = hideHostText({ siteShown, nodeShown: nodeNamed(node, opts), picked: [private_(route.node), private_(app.chosen), app.triedPrivate] });
  // The light client's answer only for the anchor and node it was given for.
  const mine = app.trust?.gen === app.anchorGen && app.trust?.node === nodeKey(app.node) ? app.trust : null;
  const t = mine?.t;
  const lightClient = lightClientText({
    syncing: app.syncing,
    slot: t?.state?.finalizedSlot ?? null,
    epoch: t?.epoch ?? null,
    refreshError: t?.refreshError ?? null,
    failed: mine?.error ?? null,
  }, hideNodeText);
  // The page's own warnings, but on the settings page, which shows a connected wallet.
  const warnings = [app.error?.message, app.notice, app.freedomOff,
    ...(route.page === 'settings' ? [] : [...view.querySelectorAll('.warn')].map((e) => e.textContent)
      .filter((x) => !app.notice || !x.includes(app.notice)))]
    .filter((x) => typeof x === 'string' && x.trim() !== '');
  return {
    release,
    page: route.page,
    notFound: Boolean(route.error) || route.page === 'notfound',
    route: reportedRoute(location.hash, { hide: hideNodeText }),
    origin: reportedSite(location, isLoopback),
    node: named,
    chain: app.config?.chain,
    configRelease: app.config?.release,
    anchor: app.anchor ? { period: app.anchor.period, from: app.anchorFrom } : null,
    lightClient,
    persistent: app.ready ? app.persistent : null,
    freedom: isFreedom(window.swarm)
      ? (app.freedomConnected ? 'this site is connected' : app.freedomUnknown ? 'did not say whether this site is connected' : 'this site is not connected')
      : null,
    userAgent: navigator.userAgent,
    viewport: `${window.innerWidth}×${window.innerHeight}`,
    warnings: [...new Set(warnings)],
    hideNodeText,
  };
}

function setupFeedback() {
  const a = document.getElementById('e2s-feedback');
  if (!a) return;
  // Before the browser follows or copies it: a click, a middle click, the keyboard, a
  // context menu.
  const fill = () => {
    try {
      a.href = feedbackUrl(feedbackInfo());
    } catch (e) {
      // The empty form, never one filled in for an earlier page.
      a.href = ISSUE_URL;
      console.error('The problem report link:', e);
    }
  };
  for (const ev of ['pointerdown', 'focus', 'click', 'contextmenu']) a.addEventListener(ev, fill);
}

function call(op, args) {
  return new Promise((resolve, reject) => {
    if (app.error) return reject(app.error);
    const id = app.nextCall++;
    app.calls.set(id, { resolve, reject });
    app.worker.postMessage({ type: 'call', id, op, args });
  });
}

// This load is index.html's or releaseGone's one more try: read before `start()` takes the
// parameter off the address, so a release that is really incomplete is not retried again.
const reloaded = new URL(location.href).searchParams.has('e2s-reload');

/**
 * The page's own release is no longer on the site (explorer/build.sh: every release has
 * URLs of its own): load the page once more under a URL no cache holds, as index.html's
 * fallback does. False if this load already is that one.
 */
function releaseGone() {
  if (reloaded) return false;
  if (app.reloading) return true;
  app.reloading = true;
  const u = new URL(location.href);
  u.searchParams.set('e2s-reload', String(Date.now()));
  location.replace(u.href);
  return true;
}

// Before `init` answered, an error means the worker did not load (a module missing or
// served with the wrong type, no module workers): every call fails, and the page says
// why; if the worker's own file is gone from the site, the release is, and the page loads
// once more. Later it is an uncaught exception in the worker, which stays usable: logged only.
async function onWorkerError(event) {
  event.preventDefault?.();
  // Decided on the state when the error came, not after the check below.
  const early = !app.ready;
  if (early && event.type === 'error' && !reloaded && app.workerUrl && (await absent(app.workerUrl)) === true && releaseGone()) return;
  if (!early) {
    console.error("The explorer's worker:", event.message || event);
    return;
  }
  app.error = new Error(`The explorer's worker failed: ${event.message || 'a module did not load'}. Reload the page; if it stays, this release may be incomplete on the node that serves it.`);
  for (const c of app.calls.values()) c.reject(app.error);
  app.calls.clear();
  render();
}

/** Whether a Bee API answers at `url` (one `GET /health` from the main thread, where Chrome shows its Local Network Access prompt). */
async function answers(url) {
  try {
    return (await fetch(`${url}/health`, { signal: AbortSignal.timeout(5000) })).ok;
  } catch {
    return false;
  }
}

/**
 * Asks the worker. If Freedom's node refuses reads (`4900`: Identity & Wallet off, or
 * its node stopped; `4100`: this page's origin may not use it; `4200`: a chunk read method
 * it does not offer, transport.mjs), the app moves to the next data node once and says why
 * in the footer and in the start's Data node step.
 */
async function ask(op, args) {
  try {
    return await call(op, args);
  } catch (e) {
    if (e.name !== 'Unavailable' || app.node?.kind !== 'freedom') throw e;
    app.fallback ??= (async () => {
      app.freedomOff = e.message;
      if (await useNode()) {
        app.node.why += `; ${e.message}`;
        app.nodeStep?.detail(`now ${app.node.kind === 'freedom' ? 'Freedom Browser' : app.node.url}: ${e.message}`);
        renderFooter();
      }
    })();
    await app.fallback;
    return call(op, args);
  }
}

function onWorkerMessage(event) {
  const m = event.data;
  if (m?.type === 'reply') {
    const c = app.calls.get(m.id);
    if (!c) return;
    app.calls.delete(m.id);
    if (m.ok) c.resolve(m.value);
    else c.reject(Object.assign(new Error(m.error.message), { name: m.error.name, progress: m.error.progress ?? null, lags: m.error.lags === true, gnosis: m.error.gnosis ?? null, worded: m.error.worded === true }));
  } else if (m?.type === 'event' && m.name === 'activity') {
    app.activity = { reads: m.reads, net: m.net, bytes: m.bytes, last: m.last };
    for (const fn of app.watchers) fn(app.activity);
  } else if (m?.type === 'event' && m.name === 'sync') {
    // The end of an older sync (one replaced by a checkpoint) leaves a newer one running.
    if (m.end) {
      if (m.id === app.synced?.id) app.syncing = false;
    } else {
      app.syncing = true;
      app.synced = { id: m.id, from: m.from, period: m.period };
    }
    for (const fn of app.watchers) fn(app.activity);
  } else if (m?.type === 'event' && m.name === 'catalog') {
    app.catalog = m.info;
    // Other owners than the page was drawn from: drawn again from theirs, but for a page
    // that reads no dataset and may hold what the user is typing.
    if (m.config) {
      app.config = { ...app.config, ...m.config };
      app.resync.bump();
      if (app.ready && !['settings', 'verification'].includes(parseRoute(location.hash).page)) render();
    }
  } else if (m?.type === 'event' && m.name === 'usage') {
    showUsage(m);
  } else if (m?.type === 'event' && m.name === 'budget') {
    showWait(m.msLeft);
    // A wait while the site counts as connected (it may have been disconnected in
    // Freedom's own settings, which then allows only the smaller budget) or while Freedom
    // has not said (its node perhaps still starting): ask again, and follow a plain answer.
    if (m.msLeft > 0 && (app.freedomConnected || app.freedomUnknown) && app.node?.kind === 'freedom') recheckFreedom().catch((e) => console.warn('Freedom connection check:', e));
  }
}

let rechecking = false;
async function recheckFreedom() {
  if (rechecking) return;
  rechecking = true;
  try {
    const connects = app.connects;
    const seq = app.nodeSeq;
    const said = await freedomConnected(window.swarm);
    // Not past a connect or a node switch made meanwhile (useNode asked afresh); only a
    // plain answer changes the budget.
    if (app.connects !== connects || app.nodeSeq !== seq || app.node?.kind !== 'freedom' || said === null) return;
    if (said === app.freedomConnected) {
      // An unknown that turned out not connected: the footer says so now.
      if (app.freedomUnknown) {
        app.freedomUnknown = false;
        renderFooter();
      }
      return;
    }
    app.freedomConnected = said;
    app.freedomUnknown = false;
    app.freedomDeclined = false;
    try {
      showWait((await call('setFreedomBudget', { connected: said })).msLeft);
    } finally {
      renderFooter();
      if (parseRoute(location.hash).page === 'settings') render();
    }
  } finally {
    rechecking = false;
  }
}

/** Shows what reads used of Freedom's window, until the window ends. */
function showUsage({ requests, bytes, budget, msLeft }) {
  clearTimeout(app.usageTimer);
  const had = Boolean(app.usage);
  // A count from before a smaller budget (a site disconnected) counts as the whole of it.
  app.usage = msLeft > 0 ? { requests: Math.min(requests, budget.requests), bytes: Math.min(bytes, budget.bytes), budget } : null;
  if (app.usage) {
    app.usageTimer = setTimeout(() => {
      app.usage = null;
      renderFooter();
    }, msLeft);
  }
  // The line changes in place; the footer (and a Connect button in it) is rebuilt only
  // when what it shows besides changes, so a button being pressed is not replaced.
  if (had === Boolean(app.usage) && app.shownOffer === usageOffer() && usageLine.isConnected) usageLine.textContent = usageText();
  else renderFooter();
}

const usageLine = h('div', {});

function usageText() {
  const u = app.usage;
  // The app's own count of Freedom's (queue.mjs): reads in flight count at their cap.
  return `This minute: ${u.requests} of ${u.budget.requests} reads and about ${size(u.bytes)} of ${size(u.budget.bytes)} used.`;
}

// While unconnected, once half of a minute's share is used and no wait is shown (it has its
// own button): the larger budget is a click away (Freedom asks the user).
function usageOffer() {
  const u = app.node?.kind === 'freedom' ? app.usage : null;
  const busy = u && (u.requests >= u.budget.requests / 2 || u.bytes >= u.budget.bytes / 2);
  return Boolean(busy && app.budgetLeft <= 0 && !app.freedomConnected && !app.freedomDeclined);
}

/** Shows reads waiting `ms` for Freedom's budget window (0: none waiting). */
function showWait(ms) {
  app.budgetLeft = ms;
  clearTimeout(app.budgetTimer);
  if (ms > 0) {
    app.budgetTimer = setTimeout(() => {
      app.budgetLeft = 0;
      renderFooter();
    }, ms);
  }
  renderFooter();
}

// The node to read from: the first candidate that answers. The page's own node is probed
// here; an explicit choice was probed when it was made (`chooseExplicit`); Freedom and the
// gateway are used as they are, Freedom until it refuses (`ask`).
async function chooseNode() {
  const freedom = isFreedom(window.swarm) && !app.freedomOff;
  for (const c of nodeCandidates({ chosen: app.chosen, freedom, location, configNode: app.config.node })) {
    if (c.kind === 'freedom') return c;
    if (!c.probe || (await answers(c.url))) return c;
  }
  throw new Error('no data node');
}

/** Switches to the node `chooseNode` picks; false if a later switch won meanwhile. */
async function useNode() {
  const seq = ++app.nodeSeq;
  const c = await chooseNode();
  // A connect that finished while this asked is kept: the answer may predate it.
  const connects = app.connects;
  const said = c.kind === 'freedom' ? await freedomConnected(window.swarm) : null;
  const connected = c.kind === 'freedom' && (said === true || app.connects !== connects);
  if (seq !== app.nodeSeq) return false;
  if (c.kind === 'freedom') {
    app.freedomConnected = connected;
    app.freedomUnknown = !connected && said === null;
  }
  const { name } = await call('setNode', { node: c.kind === 'freedom' ? { ...c, connected } : c });
  if (seq !== app.nodeSeq) return false;
  app.node = { ...c, name };
  // A spent Freedom window is no longer this page's concern on another node.
  app.budgetLeft = 0;
  app.usage = null;
  clearTimeout(app.usageTimer);
  clearTimeout(app.budgetTimer);
  renderFooter();
  return true;
}

/**
 * Switches to a node the user chose (settings, or a link they accepted), once it answers.
 * One switch at a time: a redraw during the probe draws the prompt again, and every button
 * shares the one in flight (issue 177).
 */
let switching = null; // { url, done }
function chooseExplicit(url) {
  if (switching && switching.url !== url) {
    return Promise.reject(new Error(`a switch to ${shownAsData(switching.url, 120)} is still running: wait for it`));
  }
  // A private node tried once keeps its text out of every later report of this visit
  // (feedbackInfo): a notice or error it caused outlives the switch away from it.
  app.triedPrivate ||= pickedPrivate(url, { gateway: GATEWAY, loopback: isLoopback, parse: parseNodeUrl });
  switching ??= { url, done: null };
  return (switching.done ??= (async () => {
    if (!(await answers(url))) {
      throw new Error(`${shownAsData(url, 120)} does not answer as a Bee API (GET /health). A node of your own needs --cors-allowed-origins=${location.origin}.`);
    }
    app.chosen = url;
    await useNode();
    app.resync.bump();
    render();
  })().finally(() => { switching = null; }));
}

// A button that starts a sync (a node or an anchor): disabled once clicked, so that a
// second click does not start the sync again (issue 177); the render it starts replaces it.
// Enabled again only when its action failed.
function once(fn, where) {
  return guarded(async (ev) => {
    const b = ev?.currentTarget;
    if (b) b.disabled = true;
    try {
      await fn(ev);
    } catch (e) {
      if (b) b.disabled = false;
      throw e;
    }
  }, where);
}

// An action from a button or form: a failure is shown in `where` (or the view), never lost.
function guarded(fn, where) {
  return async (...args) => {
    try {
      await fn(...args);
    } catch (e) {
      const msg = `That did not work: ${shownAsData(e?.message ?? e)}`;
      if (where) where.textContent = msg;
      else view.prepend(h('p', { class: 'warn' }, msg));
    }
  };
}

// What the footer names as not verified: the upload progress, and in the settings the
// funding read through an RPC and the batches' fill, the publisher's word.
function unverified() {
  const f = app.config?.funding;
  const list = ['the upload progress marked as a guess'];
  if (f && (app.funding?.source ?? (f.proof ? 'swarm' : 'rpc')) === 'rpc') list.push('the batch funding in the settings, marked not verified');
  if (app.funding?.fill?.batches?.length) list.push("the batches' fill in the settings, marked reported, not proven");
  if (app.funding?.list?.batches?.length) list.push('the list of batches in the settings, signed by the publisher, not proven');
  return list.length > 1 ? `${list.slice(0, -1).join(', ')} and ${list.at(-1)}` : list[0];
}

// The link to the page on what is not verified.
const gapsLink = (text = 'What is not verified') => h('a', { href: href({ page: 'verification' }) }, text);

function renderFooter() {
  clear(footer);
  if (!app.node) {
    footer.append('Connecting…');
    return;
  }
  footer.append('Data from ', h('strong', {}, app.node.name), ` (${app.node.why}). Every value shown is verified in this browser, except ${unverified()}. `, gapsLink());
  if (app.node.kind === 'freedom') {
    footer.append(app.freedomConnected
      ? ` This site is connected in Freedom: ${budgetText(FREEDOM_BUDGET.connected)}.`
      : app.freedomUnknown
        ? ` Freedom did not say whether this site is connected: reading on ${budgetText(FREEDOM_BUDGET.unconnected)}.`
        : ` This site is not connected in Freedom: ${budgetText(FREEDOM_BUDGET.unconnected)}.`);
  }
  if (app.node.kind === 'freedom' && app.usage) {
    usageLine.textContent = usageText();
    footer.append(usageLine);
  }
  app.shownOffer = usageOffer();
  if (app.shownOffer) {
    const { connected: c, unconnected: n } = FREEDOM_BUDGET;
    footer.append(h('div', {}, `Pages load faster when this site is connected in Freedom: ${c.requests / n.requests} times the reads and ${c.bytes / n.bytes} times the data a minute. `, connectButton()));
  }
  if (app.budgetLeft > 0) {
    // Freedom's own limit per site, not a Swarm one: the reads wait for its next minute
    // (RATE_LIMIT_RETRIES). What was read is kept (cache.mjs) and not read again.
    footer.append(h('div', { class: 'warn' }, `Freedom Browser limits how much a site may read per minute, and this minute's share is used: the next reads go out in ${Math.ceil(app.budgetLeft / 1000)} s. The page waits for them, and what was read is kept as far as this browser allows.`,
      ...(app.node.kind === 'freedom' && !app.freedomConnected
        ? [' ', connectButton()]
        : [])));
  }
}

/**
 * Freedom gives a page 120 reads and 512 KiB a minute, a connected one 600 and 5 MiB
 * (*Freedom Browser*). The button asks Freedom to connect this origin; Freedom prompts.
 */
function budgetText({ requests, bytes, windowMs }) {
  return `${requests} reads and ${size(bytes)} a ${windowMs === 60_000 ? 'minute' : `${windowMs / 1000} s`}`;
}

let connecting = null; // the connect in flight, shared by every button

// Outcomes go to app state, shown by the footer and the settings page, since a budget
// event may rebuild the footer (and its button) while Freedom's prompt is open.
async function connect() {
  const ok = await connectFreedom(window.swarm);
  app.freedomDeclined = !ok;
  try {
    if (ok) {
      app.connects++;
      app.freedomConnected = true;
      app.freedomUnknown = false;
      // Sent whatever `app.node` says: a switch to Freedom may have posted its `setNode`
      // and not been answered yet, and the worker takes them in order (it ignores this
      // when Freedom is not its source). It answers with the wait left under the larger
      // budget: `budget` events posted before its reply may be from the smaller one, so
      // the reply sets the notice.
      const { msLeft } = await call('setFreedomBudget', { connected: true });
      showWait(msLeft);
    }
  } finally {
    renderFooter();
    if (parseRoute(location.hash).page === 'settings') render();
  }
}

function connectButton() {
  const out = h('span', {});
  // One connect at a time: every button shares the one in flight, prompt and all.
  out.append(h('button', { onclick: guarded(() => (connecting ??= connect().finally(() => { connecting = null; }))) }, 'Connect this site in Freedom'), ` for ${budgetText(FREEDOM_BUDGET.connected)} instead of ${budgetText(FREEDOM_BUDGET.unconnected)}.`,
  ...(app.freedomDeclined ? [' (Declined last time: reads keep to the smaller budget.)'] : []));
  return out;
}

// ---- Global parameters from a link: shown, never applied silently (*Routes*) ----

function linkPrompts(route) {
  const out = [];
  const parsed = route.node ? parseNodeUrl(route.node) : null;
  if (parsed?.error && !app.dismissed.has(`node=${route.node}`)) {
    out.push(
      h('div', { class: 'prompt' }, `The link names a data node that is not usable: ${parsed.error} `,
        h('button', { onclick: () => { app.dismissed.add(`node=${route.node}`); render(); } }, 'Ignore')),
    );
  } else if (parsed && !app.dismissed.has(`node=${route.node}`) && parsed.url !== app.chosen && parsed.url !== app.node?.url) {
    if (isFreedom(window.swarm) && isLoopback(parsed.url)) {
      out.push(h('div', { class: 'prompt' }, `The link names a node on this machine (${parsed.url}); Freedom Browser's pages cannot reach it${app.freedomOff ? '' : ", so the explorer keeps reading through Freedom's own node"}. `,
        h('button', { onclick: () => { app.dismissed.add(`node=${route.node}`); render(); } }, 'Ignore')));
    } else {
      const blocked = mixedContent(location.protocol, parsed.url);
      out.push(
        h('div', { class: 'prompt' },
          h('p', {}, 'This link asks the explorer to read from ', h('code', {}, parsed.url), ' instead of ',
            h('code', {}, app.node?.name ?? '…'), '. That node would see every lookup of this session and could withhold records.'),
          blocked ? h('p', { class: 'warn' }, blocked) : null,
          h('button', { disabled: blocked ? true : null, onclick: once(() => chooseExplicit(parsed.url)) }, 'Use it for this session'),
          ' ',
          h('button', { onclick: () => { app.dismissed.add(`node=${route.node}`); render(); } }, 'Ignore'),
        ),
      );
    }
  }
  // The anchor in use: one accepted this session, else the shipped one.
  const held = app.anchor ?? app.config.anchor;
  const same = (a) => a.period === held.period && a.root === held.root;
  if (route.anchorError && !app.dismissed.has(`anchor-error=${route.anchorError}`)) {
    out.push(h('div', { class: 'prompt' }, `${route.anchorError} `,
      h('button', { onclick: () => { app.dismissed.add(`anchor-error=${route.anchorError}`); render(); } }, 'Ignore')));
  } else if (route.anchor && !app.dismissed.has(`anchor=${route.anchor.period}:${route.anchor.root}`) && !same(route.anchor)) {
    const a = route.anchor;
    out.push(
      h('div', { class: 'prompt' },
        h('p', {}, `This link names a checkpoint for period ${a.period}: `, h('code', {}, a.root), '. The explorer holds ',
          h('code', {}, `${held.period}:${held.root}`), '. Use it only if a source you trust gave you that root.'),
        h('button', { onclick: once(async () => { await setAnchor(a, 'link'); app.resync.bump(); render(); }) }, 'Use it for this session'),
        ' ',
        h('button', { onclick: () => { app.dismissed.add(`anchor=${a.period}:${a.root}`); render(); } }, 'Ignore'),
      ),
    );
  }
  return out;
}

// ---- The trust anchor ----

// localStorage, or null where the browser refuses site data (its getter throws then).
const storage = () => {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
};

// The settings' lines on the catalog feed (docs/explorer-app.md, *The catalog*): where the
// owners in use come from. Nothing for a release that names no catalog.
function catalogSettings() {
  if (!app.config.catalog) return [];
  const c = app.catalog;
  const day = (t) => new Date(t * 1000).toISOString().slice(0, 10);
  return [
    h('h2', {}, 'Where the data is'),
    c?.index == null
      ? h('p', {}, 'The addresses that publish the datasets are the ones this release ships: the catalog feed has not been read yet.')
      : h('p', {}, `The addresses that publish the datasets come from the catalog feed: update ${c.index}, made on ${day(c.updated)}. It says where to look; the data itself is verified as before.`),
    c?.error ? h('p', { class: 'muted' }, `The last try to read it failed: ${shownAsData(c.error, 200)}`) : null,
    c?.newer?.length ? h('p', { class: 'warn' }, `A newer release of the explorer is needed to read all of ${c.newer.join(', ')}.`) : null,
  ];
}

// A checkpoint the user set in the settings and asked this browser to keep: per chain and
// lc1 owner. Never on an origin shared with other Swarm sites, which keeps nothing.
const anchorKey = () => `e2s-anchor:${app.config.chain}:${app.shippedLc1}`;
function rememberedAnchor() {
  if (sharedOrigin(location)) return null;
  try {
    const v = JSON.parse(storage()?.getItem(anchorKey()) ?? 'null');
    const a = v && parseAnchor(`${v.period}:${v.root}`);
    return a ? { ...a, set: typeof v.set === 'string' ? v.set : null } : null;
  } catch {
    return null;
  }
}

/**
 * Starts the light client over from `a` (null: the shipped anchor); `from` as
 * `app.anchorFrom`. Answers this change's generation, bumped at once, before the worker
 * answers: a pending keep or check compares it with `app.anchorGen`.
 */
async function setAnchor(a, from) {
  const gen = ++app.anchorGen;
  await call('setAnchor', { anchor: a ? { period: a.period, root: a.root } : null, remember: from === 'remembered' });
  // 'fallback' is the shipped anchor as a session one: not the user's, so `app.anchor` null.
  app.anchor = from === 'fallback' ? null : a;
  app.anchorFrom = a ? from : null;
  app.shown = null;
  return gen;
}

// The settings' batch funding section (funding.mjs): how long each postage batch of this
// release is paid for. A release that publishes postage proofs (`funding.proof`,
// docs/lc1-postage.md) has them read from Swarm, like every other page, and verified in
// the worker (`f.source` 'swarm', read as soon as the settings open). Otherwise, or when the
// visitor asks for a newer figure, they are read from Gnosis Chain only once the visitor
// chose an RPC in `rpcChoice`, their own or the release's public ones (no RPC is
// contacted unasked: the owner, 2026-12-08). Then again at most once in 10 minutes while
// the settings are open in this session (`fundingDue`). `f.asked` is set there (and, for
// Swarm, here) and nowhere else. One element, kept across renders and filled in place, so a
// redraw neither reads again nor loses the answer.
function fundingSettings() {
  const funding = app.config?.funding;
  if (app.config?.fundingError) {
    return [h('section', { class: 'funding' }, h('h2', {}, 'Batch funding'),
      h('p', { class: 'warn' }, `Not shown: this release's list of postage batches does not parse (${shownAsData(app.config.fundingError, 200)}). The rest of the explorer is not affected.`))];
  }
  if (!funding) return [];
  const f = (app.funding ??= { el: h('section', { class: 'funding' }), asked: false, rpc: null, choosing: false, gen: 0, read: null, error: null, reading: false, tried: 0, walletMsg: h('span', { class: 'muted' }), busy: null, disconnecting: false, walletChanged: false,
    rpcDraft: null, mined: null, wallet: null, open: null, days: null, topMsg: '', topErr: false,
    source: funding.proof ? 'swarm' : 'rpc' });
  // Swarm is the explorer's own source: reading there contacts nothing new.
  if (f.source === 'swarm') f.asked = true;
  if (fundingDue(f, Date.now())) void refreshFunding();
  else drawFunding();
  return [f.el];
}

// The RPCs the visitor chose: their own (`f.rpc`), or the release's public ones.
const fundingRpcs = (f) => (f.rpc ? [f.rpc] : app.config.funding.rpc);

async function refreshFunding() {
  const f = app.funding;
  if (!f.asked) return void (f.mined = null); // never a read the visitor did not ask for
  const gen = ++f.gen; // a newer read wins over one that ends later
  // and stops the older one, which asks no further RPC (one the visitor may have just
  // chosen not to read through).
  f.readAbort?.abort(new Error('superseded by a newer read'));
  const stopper = (f.readAbort = new AbortController());
  f.reading = true;
  const started = (f.tried = Date.now());
  f.error = null;
  drawFunding();
  let fresh = null; // this read, once it succeeded and was not superseded
  // The batches' fill, from the publisher's fill record on Swarm (no RPC), with every read.
  if (app.config.funding.proof) {
    askx('fill', {}).then(
      (r) => { if (gen === f.gen) { f.fill = r; renderFooter(); } },
      (e) => { if (gen === f.gen) { f.fill = { error: shownAsData(e?.message ?? e, 200) }; renderFooter(); } },
    ).finally(() => { if (gen === f.gen && !f.reading) drawFunding(); });
  }
  try {
    // Which batches: the publisher's current list from Swarm (no RPC), with every read, so
    // a new or replaced batch shows without a release; the release's own list when there is
    // none (docs/lc1-postage.md, *Batch lists*). A list that cannot be read is said, and the
    // release's is shown.
    if (app.config.funding.proof) {
      try {
        const list = await askx('batches', {});
        if (gen === f.gen) { [f.list, f.listError] = [list, null]; renderFooter(); }
      } catch (e) {
        if (gen === f.gen) { [f.list, f.listError] = [null, shownAsData(e?.message ?? e, 200)]; renderFooter(); }
      }
    }
    const listed = !!f.list?.batches?.length;
    const funding = { ...app.config.funding, batches: currentBatches(app.config.funding, f.list) };
    const read = f.source === 'swarm'
      ? provenFunding(await askx('postage', listed ? { ids: funding.batches.map((b) => b.id), listed } : {}), funding)
      : await readFunding({ ...funding, rpc: fundingRpcs(f) }, { origin: location.origin, latest: !!f.rpc, signal: stopper.signal });
    if (gen === f.gen) {
      f.read = fresh = read;
      // The read has the transfer from this page once it shows the same balance, or was
      // started a minute after it.
      if (f.nodeFresh && read.wallet && (read.wallet.bzz === f.nodeBzz || started - f.nodeFreshAt > 60000)) f.nodeFresh = false;
    }
  } catch (e) {
    if (gen === f.gen) f.error = shownAsData(e?.message ?? e, 600);
  } finally {
    if (gen === f.gen) {
      f.reading = false;
      // After a top-up, each read that is not superseded says whether the table shows it:
      // the RPC may be behind the top-up's block (another node than the wallet's).
      if (f.mined) {
        const next = topUpHint(f.mined, f.topMsg, fresh);
        f.topMsg = next.msg;
        if (!next.again) f.mined = null;
      }
      drawFunding();
    }
  }
}

// Where the funding is read from: the visitor's own Gnosis RPC (Myotis on this machine, a
// node of their own) or the release's public ones, chosen before anything is read; for
// this session, like the data node.
function rpcChoice() {
  const f = app.funding;
  const input = h('input', { type: 'url', placeholder: 'http://localhost:8545', value: f.rpcDraft ?? f.rpc ?? '', size: 32, 'aria-label': 'Your Gnosis Chain RPC', oninput: (e) => { f.rpcDraft = e.target.value; } });
  const msg = h('span', { class: 'warn' });
  const use = (url) => {
    if (f.busy) return; // a safeguard: the choice is not drawn during a top-up
    if (url !== null) {
      // rpcUrl takes plain http on this machine only, which an https page may read.
      if (!rpcUrl(url)) return void (msg.textContent = 'An https URL, or http on this machine (localhost and its subdomains, 127.x.x.x, [::1]), without a user name or password in it.');
    }
    f.rpc = url;
    f.rpcDraft = null;
    f.read = null;
    // The table goes, and with it "Connect a wallet": a chooser from it goes too (its
    // wallets may be gone when the table is back). A notice in the line stays.
    if (!f.wallet && f.walletMsg.querySelector('button')) f.walletMsg.textContent = '';
    f.asked = true;
    f.choosing = false;
    f.source = 'rpc';
    renderFooter(); // its note on the funding follows the source
    refreshFunding();
  };
  const publicHosts = app.config.funding.rpc.map((u) => new URL(u).host).join(', or if it fails ');
  return h('div', {},
    h('form', { onsubmit: (e) => { e.preventDefault(); use(input.value.trim()); } },
      'Your own Gnosis Chain RPC (Myotis, a node of your own): ', input, ' ', h('button', { disabled: !!f.busy }, 'Read through it')),
    h('p', {}, h('button', { onclick: () => use(null), disabled: !!f.busy }, `Read through ${publicHosts}`),
      ' (public: it sees your IP address and these batch IDs).'),
    msg);
}

// When a top-up shows in the verified figures: with a record every epoch, once Gnosis
// Chain finalizes it; otherwise with the next hourly one.
const nextProof = () => (app.config?.funding?.proof?.fast
  ? 'A top-up shows a few minutes after Gnosis Chain finalizes it: Read again.'
  : 'A top-up shows in the next hourly proof.');

// A batch ID (no `0x`) as the funding table shows it, and names its copy button.
const idShown = (id) => `${id.slice(0, 8)}…${id.slice(-4)}`;

// The funding table's columns: the top-up form spans them all (topUpRow).
const FUNDING_COLUMNS = ['Dataset', 'Batch', 'Depth', 'Fullest bucket', 'Left', 'Funded until', 'Worst case', 'Cost a day', `Top-up to ${TARGET_DAYS} days`, ''];

function drawFunding() {
  const f = app.funding;
  const date = (ms) => new Date(ms).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' });
  const days = (d) => (d < 1 ? `${Math.round(d * 24)} h` : `${d.toFixed(1)} days`);
  const refresh = () => h('button', { onclick: () => refreshFunding(), disabled: f.reading }, 'Read again');
  const out = [h('h2', {}, 'Batch funding')];
  out.push(h('p', {}, 'The data of this explorer stays on Swarm while its postage batches are paid for. Each batch pays rent every block; a batch that runs out is deleted, and its data with it. ',
    `Batches with less than ${LOW_DAYS} days left need a top-up soon, those with less than ${CRITICAL_DAYS} days urgently. `,
    f.source === 'swarm'
      ? 'They are proven from Gnosis Chain once an hour, published on Swarm and verified in this browser; an RPC you choose gives newer, unverified figures.'
      : 'They are read from Gnosis Chain through an RPC you choose; nothing is read until you do.'));
  // Before the first read, on request, and after a read that failed (a dead RPC of their
  // own, a typo; an older table stays below it). Not during a top-up, whose progress stays.
  if (!f.busy && (!f.asked || f.choosing || f.error)) out.push(rpcChoice());
  if (f.reading && !f.read) {
    out.push(h('p', { class: 'muted' }, h('span', { class: 'spin', 'aria-hidden': 'true' }),
      f.source === 'swarm' ? 'Verifying the batches from Swarm (a light client of Gnosis Chain)…' : 'Reading the batches from Gnosis Chain…'));
  } else if (f.read) {
    const { rows, total } = fundingRows(f.read, Date.now());
    // A rolling batch is replaced by the publisher before it runs out: never a top-up, and
    // never low (status 'rolling'); one that expired was not renewed, and is said.
    const needy = rows.filter((r) => r.status === 'low' || r.status === 'critical');
    const gone = rows.filter((r) => r.status === 'expired');
    const rolling = rows.some((r) => r.rolling);
    out.push(h('p', { class: needy.length || gone.length ? 'warn' : null },
      needy.length
        ? `${needy.length} of ${rows.filter((r) => !r.rolling).length} batches ${needy.length === 1 ? 'needs' : 'need'} a top-up: ${needy.map((r) => r.dataset).join(', ')}${rolling ? ' (rolling batches not counted: the publisher replaces them)' : ''}. `
        : gone.length ? '' : `At today's price every batch${rolling ? ' but the rolling ones (short by design, replaced by the publisher)' : ''} is paid for at least ${LOW_DAYS} more days.`,
      gone.length ? `Expired (a top-up cannot bring a batch back; its data is going or gone): ${gone.map((r) => r.dataset).join(', ')}.` : null));
    out.push(h('div', { class: 'scroll' }, labelCells(h('table', { class: 'funding cards' },
      h('thead', {}, h('tr', {}, FUNDING_COLUMNS.map((t) => h('th', {}, t)))),
      h('tbody', {}, rows.flatMap((r) => [h('tr', { class: `fund-${r.status}` },
        h('td', {}, r.dataset),
        h('td', {}, copyable(r.id, h('code', { title: r.id }, idShown(r.id)), idShown(r.id))),
        h('td', {}, r.depth ?? '–', r.exists && !r.immutable ? h('span', { class: 'warn', title: 'A mutable batch: its oldest chunks are overwritten when it is full. This release should use immutable ones only.' }, ' mutable') : null),
        fillCell(r.status === 'expired' ? null : fillOf(r.id)), // an expired batch takes nothing
        h('td', {}, r.status === 'expired' ? 'expired' : days(r.days)),
        h('td', {}, r.until ? `about ${date(r.until)}` : '–'),
        h('td', {}, r.worstUntil ? date(r.worstUntil) : '–'),
        h('td', {}, r.costPerDay !== null ? bzz(r.costPerDay) : '–'),
        h('td', {}, r.rolling ? h('span', { title: 'A rolling batch: the publisher buys the next one before this one runs out, and lets this one expire.' }, 'rolling, renewed by the publisher') : r.topUp === null ? '–' : r.topUp === 0n ? 'none needed' : bzz(r.topUp)),
        // No wallet on a shared origin (walletLine), so no top-up there; none for a rolling batch.
        h('td', {}, r.status === 'expired' || r.rolling || sharedOrigin(location) ? null : h('button', { onclick: () => openTopUp(r), disabled: !!f.busy }, f.open === r.id ? 'Close' : 'Top up'))),
        f.open === r.id && r.status !== 'expired' && !r.rolling ? topUpRow(r) : null]))))));
    out.push(...fillLines(rows));
    out.push(listLine());
    out.push(walletLine());
    if (app.config.funding.wallet) out.push(...nodeWallet());
    out.push(h('p', {}, `Keeping every batch costs ${bzz(total)} a day at today's price (${f.read.price.toLocaleString('en')} PLUR per chunk and block). `,
      'The worst case assumes the price rises every round as fast as the contract allows (about +9.5 % a day); it has risen far slower so far. ',
      'A top-up adds time, not room: a batch that is full needs the owner to grow it.'));
    if (f.read.proven) {
      out.push(h('p', { class: 'muted' }, h('strong', {}, 'Verified: '),
        `Swarm's postage contract as of Gnosis block ${f.read.block.toLocaleString('en')} (${new Date(f.read.at).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })}, `, timeOf(f.read.at / 1000, true), `), proven against a header finalized by Gnosis Chain's sync committee. ${nextProof()} `,
        refresh(), ' ',
        h('button', { onclick: () => { f.choosing = !f.choosing; drawFunding(); }, disabled: f.reading || !!f.busy }, f.choosing ? 'Keep the proof' : 'Read newer figures through an RPC')));
    } else {
      out.push(h('p', { class: 'muted' }, `Read ${new Date(f.read.at).toLocaleTimeString()} from Swarm's postage contract on Gnosis Chain through ${new URL(f.read.rpc).host}. `,
        h('strong', {}, 'Not verified: '), 'these numbers come from that RPC, which the light client cannot check, so it could report them wrong. ', refresh(), ' ',
        h('button', { onclick: () => { f.choosing = !f.choosing; drawFunding(); }, disabled: f.reading || !!f.busy }, f.choosing ? 'Keep this RPC' : 'Use another RPC'),
        app.config.funding.proof ? [' ', h('button', { onclick: () => { f.source = 'swarm'; f.read = null; f.choosing = false; renderFooter(); refreshFunding(); }, disabled: f.reading || !!f.busy }, 'Back to the verified proof')] : null));
    }
  }
  // With no table shown (a read running, or one that failed): a connected wallet keeps its
  // line, and "Disconnect", which needs no RPC. With none, only what the line says stays (a
  // disconnect's or a change's outcome, a connect running or its error), without "Connect a
  // wallet" or the chooser: with no batch listed there is nothing to top up yet, and a
  // connect would leave the wallet connected for nothing. Both come back with the table.
  // f.asked: nothing of this before the visitor chose to read. A connect running when the
  // table goes stops before it asks the wallet (connectWallet, useWallet); one the wallet
  // was already asking for is shown once answered, with its Disconnect.
  if (!f.read && f.asked && f.wallet) out.push(walletLine());
  else if (!f.read && f.asked && f.walletMsg.textContent && !f.walletMsg.querySelector('button') && !sharedOrigin(location)) out.push(h('p', {}, f.walletMsg));
  if (f.error) {
    out.push(h('p', { class: 'warn' }, `Funding status unavailable: ${f.error}${/[.!?…]$/.test(f.error) ? '' : '.'} `, refresh()));
  }
  clear(f.el);
  f.el.append(...out);
}

// Under the table: where the list of batches comes from. The publisher's batch-list record
// (signed, not proven; the balances are) or this release's list.
function listLine() {
  const f = app.funding;
  if (!app.config.funding.proof) return null;
  if (f.list?.batches?.length) {
    // The list picks the top-up targets: said when its key publishes none of this release's data.
    const owner = String(app.config.funding.proof.owner).toLowerCase();
    const keys = [...Object.values(app.config.owners ?? {}), ...(app.config.state1Sources ?? []).map((b) => b.owner)];
    const ours = keys.some((o) => typeof o === 'string' && o.toLowerCase() === owner);
    return h('p', { class: ours ? 'muted' : 'warn' }, h('strong', {}, 'Which batches: '),
      'the publisher\'s current list, from a record on Swarm signed with its key and renewed every hour, so a new or replaced batch shows without a new release. ',
      ours ? null : `That key (${owner}) publishes none of this release's data; this release trusts it for the list. `,
      'Signed, not proven: the publisher could leave a batch out or name another. The balances above are proven for every batch it names.');
  }
  return h('p', { class: 'muted' }, h('strong', {}, 'Which batches: '),
    f.listError
      ? `this release's list. The publisher's current list could not be read (${f.listError}), so a batch replaced since this release is not shown.`
      : 'this release\'s list: the publisher writes no current list of its own (or none in the last hours), so a batch replaced since this release is not shown.');
}

// ---- How full the batches are (docs/lc1-postage.md, *Fill records*) ----
// `app.funding.fill`: the newest fill record (`{at, batches}`), null when none is within
// reach, `{error}` when it could not be read, undefined before it is.

/** The fill record's entry for batch `id`, or null. */
function fillOf(id) {
  return app.funding.fill?.batches?.find((b) => b.id === id) ?? null;
}

// The table's cell: the fullest bucket's chunks of what a bucket holds, with a warning from
// 70 % and "full" where the streaming publishers stop by default (fillStatus). No percentage: an average of the buckets says nothing, uploads stop
// when one bucket is full.
function fillCell(b) {
  if (!b) return h('td', {}, '–');
  const s = fillStatus(b);
  return h('td', { title: `Chunks in this batch's fullest bucket, of the ${b.capacity} a bucket holds (2^(depth ${b.depth} − bucket depth ${b.bucketDepth})).` },
    `${b.utilization} of ${b.capacity}`,
    s === 'full' ? h('span', { class: 'warn' }, ' full') : s === 'nearly' ? h('span', { class: 'warn' }, ' nearly full') : null);
}

// Under the table: which batches are (nearly) full and what that means, and where the
// figures come from.
function fillLines(rows) {
  const f = app.funding;
  if (!app.config.funding.proof || f.fill === undefined) return [];
  if (f.fill === null) return [h('p', { class: 'muted' }, 'Fullest bucket: no fill record in the last hours (the publisher does not write them, could not read its Bee node, or that node holds none of these batches).')];
  if (f.fill.error) return [h('p', { class: 'muted' }, `Fullest bucket: not shown, the publisher's fill record could not be read (${f.fill.error}).`)];
  if (!rows.some((r) => fillOf(r.id))) return [h('p', { class: 'muted' }, 'Fullest bucket: the publisher\'s fill record lists none of these batches.')];
  const out = [];
  // An expired batch takes nothing any more: named apart above the table, not here.
  const full = rows.map((r) => ({ r, b: fillOf(r.id) })).filter(({ r, b }) => b && r.status !== 'expired' && fillStatus(b) !== 'room');
  const listed = (list) => list.map(({ r, b }) => `${r.dataset} (fullest bucket ${b.utilization} of ${b.capacity})`).join(', ');
  // Mutable or not as the chain says it (the row's, as the Depth column): a row here is
  // never expired, so the chain holds it.
  const immutable = ({ r }) => r.immutable;
  const stopped = full.filter(({ b }) => fillStatus(b) === 'full');
  const nearly = full.filter(({ b }) => fillStatus(b) === 'nearly');
  const grow = 'the owner can grow the batch (a dilute: twice the room, half the time left) or name a new one. A top-up adds time, not room.';
  if (stopped.length) {
    out.push(h('p', { class: 'warn' }, `Full: ${listed(stopped)}. `,
      'This project\'s streaming publishers stop stamping on a batch here by default, a little before a bucket is full, to keep room. ',
      stopped.some((x) => immutable(x)) ? 'An immutable batch takes no more uploads once any one of its buckets is full, however empty the others are. ' : '',
      stopped.some((x) => !immutable(x)) ? 'A mutable batch takes more, but once a bucket is full each new chunk overwrites that bucket\'s oldest one, and that data is lost. ' : '',
      `For more data ${grow}`));
  }
  if (nearly.length) {
    out.push(h('p', { class: 'warn' }, `Nearly full: ${listed(nearly)}. `,
      'The fullest bucket is at 70 % or more; this project\'s streaming publishers still stamp, and by default stop once the table says full. ', `Before then ${grow}`));
  }
  out.push(h('p', { class: 'muted' }, h('strong', {}, 'Reported, not proven: '),
    `the fullest bucket is what the publisher's Bee node counted at ${new Date(f.fill.at * 1000).toLocaleString()}, in a record signed with the publisher's key. No contract holds it, so nothing can check it.`));
  return out;
}

// ---- Topping up a batch from the reader's wallet (wallet.mjs) ----
// `app.funding.wallet`: {name, provider, account, balance} once connected; `open`: the batch
// whose top-up form is shown, `days` its amount; `busy`: the stage of a running top-up;
// `walletChanged`: an account or chain change during it, handled when it ends;
// `disconnecting`: a disconnect waiting for the wallet's revoke (the wallet's buttons wait).

function walletLine() {
  const f = app.funding;
  const w = f.wallet;
  // A wallet connects an origin, and keeps it connected: here that is the node's, shared
  // with every other Swarm site opened through it (docs/explorer-app-plan.md, *Shared
  // origins*), which could then read the account and ask for transactions as a site the
  // wallet knows. So no wallet here.
  if (sharedOrigin(location)) {
    return h('p', {}, 'Anyone holding xBZZ on Gnosis Chain can top up a batch from their own wallet, but not on this page: its origin is this node\'s, shared with every other Swarm site opened through it, and a wallet connected here would be connected to all of them. ',
      'Open the explorer through an ENS gateway such as eth.limo, or in Freedom Browser, to top up.');
  }
  if (w) {
    return h('p', {}, `Wallet: ${w.name}, account ${short(w.account, 4)} on Gnosis Chain`,
      w.balance !== null ? `, ${bzz(w.balance)}.` : '.',
      ' A top-up is paid by this account in xBZZ: the wallet shows each transaction, and nothing is sent without your confirmation there. Anyone can top up any batch; the xBZZ goes into the batch, to no one. ',
      h('button', { onclick: guarded(disconnectWallet, f.walletMsg), disabled: !!(f.busy || f.disconnecting) }, f.disconnecting ? 'Disconnecting…' : 'Disconnect'));
  }
  return h('p', {}, 'Anyone holding xBZZ on Gnosis Chain can top up a batch from their own wallet (MetaMask, Rabby, Freedom Browser). ',
    h('button', { onclick: guarded(connectWallet, f.walletMsg) }, 'Connect a wallet'), ' ', f.walletMsg);
}

// Ends the connection in the wallet where it can, then forgets the wallet here: only then
// can another connection start, which a late revoke would otherwise end.
async function disconnectWallet() {
  const f = app.funding;
  const w = f.wallet;
  // Never during a top-up: `walletChanged` is set only while one runs, and its end clears it.
  if (!w || f.busy || f.disconnecting) return;
  // Its own flag, not `busy`: only the wallet's buttons wait, and the wallet's own
  // accountsChanged on the revoke is no change to keep for later.
  f.disconnecting = true;
  drawFunding();
  let done = false;
  try {
    done = await disconnect(w.provider);
  } finally {
    f.disconnecting = false;
    if (f.wallet === w) f.wallet = null;
    dropDisconnectHint();
    f.walletMsg.textContent = done ? 'Disconnected.' : `Forgotten here. ${LEFT_CONNECTED}`;
    drawFunding();
  }
}

async function connectWallet() {
  const f = app.funding;
  f.walletMsg.textContent = 'Looking for a browser wallet…';
  const found = await findWallets(window);
  if (f.wallet || f.disconnecting) return; // connected meanwhile, by an earlier click
  if (!f.read) { // the table went meanwhile: nothing to top up
    f.walletMsg.textContent = '';
    return void drawFunding();
  }
  if (!found.length) {
    // A phone's browser has no wallet extension: the wallet app's own browser has one.
    // Freedom's origin (a virtual one on Android) is no address for another app: there
    // its own wallet is the way. (A Freedom whose wallet is off but whose provider is
    // there is found, and its connect fails with Freedom's own error.)
    f.walletMsg.textContent = '';
    if (isFreedom(window.swarm)) {
      f.walletMsg.textContent = 'No wallet in Freedom Browser: turn it on in Settings → Advanced → Enable Identity & Wallet, then Connect a wallet again.';
      return;
    }
    const mm = metamaskLink(location);
    const openIn = (open, attrs = {}) => (mm ? [h('a', { href: mm, ...attrs }, `${open} the explorer in the MetaMask app`), ', then Settings and Connect a wallet there (choose an RPC or node of your own there again)']
      : [`${open} the explorer in your wallet app's browser`]);
    // A phone or tablet that asks for the desktop site looks like a desktop
    // (isMobile): there the desktop advice comes first, and the app's after it, in a new
    // tab (on a desktop the link leads to MetaMask's download page, not away from here).
    if (isMobile(navigator)) {
      f.walletMsg.append('No wallet in this browser: on a phone or tablet, a wallet works inside its own app. ',
        ...openIn('Open'), '; or open it in Freedom Browser with its wallet on.');
    } else {
      f.walletMsg.append('No browser wallet found on this page: install MetaMask or Rabby, or open the explorer in Freedom Browser with its wallet on. On a phone or tablet, ', ...openIn('open', { target: '_blank', rel: 'noopener' }), '.');
    }
    return;
  }
  if (found.length > 1) {
    f.walletMsg.textContent = '';
    f.walletMsg.append('Which wallet? ', ...found.map((w) => h('button', { onclick: guarded(() => useWallet(w), f.walletMsg) }, w.name)));
    return;
  }
  await useWallet(found[0]);
}

async function useWallet(w) {
  const f = app.funding;
  if (f.wallet || f.disconnecting) return; // a click from before a wallet was connected, or during its disconnect
  // No table (another RPC chosen since): nothing to top up, so not asked. Only a chooser's
  // click can find it so (connectWallet checks just before its own call), and rpcChoice
  // clears the chooser when the table goes, so no stale line is left.
  if (!f.read) return;
  f.walletMsg.textContent = `Asking ${w.name} for an account on Gnosis Chain…`;
  const account = await connectAccount(w.provider);
  // A connect answered while a wallet is connected, or during a disconnect (two windows
  // open, one answered late), is not used: it would replace the wallet a top-up runs with,
  // or one being disconnected. Concurrent connects, and what the page says of them, are
  // for the follow-up that gives this sequence its tests.
  if (f.wallet || f.disconnecting) return;
  f.wallet = { ...w, account, balance: null };
  f.walletMsg.textContent = '';
  drawFunding(); // shown at once; its balance follows
  // Another account or chain chosen in the wallet: connect again (after a running top-up).
  if (!watched.has(w.provider)) {
    watched.add(w.provider);
    const changed = (v) => {
      // During a disconnect (the revoke's own accountsChanged, or any other change): the
      // wallet is forgotten when it ends, whatever the revoke did, so nothing is lost.
      if (f.wallet?.provider !== w.provider || f.disconnecting) return;
      // Our own switch to Gnosis, or the same account again, is no change.
      if (!walletChanged(v, f.wallet.account)) return;
      // No account at all ('gone': locked, or the wallet ended the connection) stays so.
      if (f.busy) return void (f.walletChanged = f.walletChanged === 'gone' || (Array.isArray(v) && !v.length) ? 'gone' : true);
      forgetChanged(Array.isArray(v) && !v.length);
      drawFunding();
    };
    w.provider.on?.('accountsChanged', changed);
    w.provider.on?.('chainChanged', changed);
  }
  await walletBalance();
  drawFunding();
}

const DISCONNECT_HINT = 'Disconnect the wallet below once you are finished: a connected wallet stays connected to this site.';

// Forgets a wallet whose account or chain changed, and says so: `gone`, the wallet gave
// no account (locked, or it ended the connection). Not revoked here: the reader chose the
// change, and may still want the site connected.
function forgetChanged(gone) {
  const f = app.funding;
  f.wallet = null;
  dropDisconnectHint();
  f.walletMsg.textContent = gone
    ? 'The wallet gave no account (locked, or it ended the connection): connect again to top up. If it is only locked, it still lists this site as connected.'
    : `The wallet changed account or chain: connect again to top up. ${LEFT_CONNECTED}`;
}

// Once no wallet is connected here, a top-up's message no longer points to its Disconnect.
function dropDisconnectHint() {
  const f = app.funding;
  const cut = (t) => (typeof t === 'string' ? t.replace(` ${DISCONNECT_HINT}`, '') : t);
  f.topMsg = cut(f.topMsg);
  if (f.mined) f.mined.msg = cut(f.mined.msg);
}

// The providers whose account and chain changes are listened to (once each).
const watched = new WeakSet();

async function walletBalance() {
  const f = app.funding;
  const w = f.wallet;
  if (!w) return;
  try {
    w.balance = (await tokenState(w.provider, app.config.funding.contract, w.account)).balance;
  } catch {
    w.balance = null; // shown without it; a top-up reads it again
  }
  // The rolling batches' wallet, read through the reader's wallet when no RPC read has it
  // (a verified table): its xBZZ only.
  const node = app.config.funding.wallet;
  if (node) {
    try {
      f.nodeBzz = (await tokenState(w.provider, app.config.funding.contract, node.address)).balance;
    } catch {
      f.nodeBzz = null;
    }
  }
}

// ---- The node wallet that pays the rolling batches (docs/rolling-batches.md) ----
// Its balance from the read (an RPC read has its xBZZ and xDAI) or, with a verified table,
// through the reader's connected wallet; the days it lasts at the release's expected spend;
// and a form to send it xBZZ from the reader's wallet: a plain transfer, to the node.
function nodeWallet() {
  const f = app.funding;
  const node = app.config.funding.wallet;
  // After a transfer from this page, the balance read through the reader's wallet at the
  // newest block (f.nodeFresh) wins over the RPC read until that read has the transfer's block.
  const read = f.nodeFresh && f.nodeBzz != null
    ? { bzz: f.nodeBzz, xdai: f.read?.wallet?.xdai ?? null }
    : f.read?.wallet ?? (f.nodeBzz != null ? { bzz: f.nodeBzz, xdai: null } : null);
  const out = [h('h3', {}, `Wallet of the ${node.label}`)];
  const row = read ? walletRow(node, read) : null;
  out.push(h('p', { class: row && row.status !== 'ok' ? 'warn' : null },
    `The publisher buys small, short-lived batches by itself for its records of every epoch (the per-epoch postage proofs), paid from its node's wallet `,
    h('code', { title: node.address }, short(node.address, 4)),
    ` on Gnosis Chain, at about ${bzz(node.perDay)} a day. `,
    row
      ? [`It holds ${bzz(row.bzz)}${row.xdai !== null ? ` and ${(Number(row.xdai / 10n ** 14n) / 1e4).toFixed(4)} xDAI for gas` : ''}: `,
        row.status === 'empty' ? 'not enough for another day. Without xBZZ it stops buying, and the per-epoch proofs stop (the hourly ones go on).'
          : `about ${Math.floor(row.days)} days${row.status === 'low' ? `, less than ${WALLET_LOW_DAYS}` : ''}.`]
      : 'Its balance shows once the batches are read through an RPC, or with a wallet connected.'));
  if (sharedOrigin(location)) return out; // no wallet here (walletLine says why)
  const msg = h('span', { class: f.fundErr ? 'warn' : null }, f.fundBusy ?? f.fundMsg ?? '');
  const input = h('input', { type: 'text', inputmode: 'decimal', value: f.fundDraft ?? '', size: 8, disabled: !!(f.busy || f.fundBusy), 'aria-label': 'xBZZ to send', oninput: (e) => { f.fundDraft = e.target.value; } });
  const go = async () => {
    if (f.busy || f.fundBusy || f.disconnecting || !f.wallet) return;
    const amount = parseBzz(f.fundDraft ?? '');
    f.fundErr = false;
    if (!amount) {
      f.fundErr = true;
      f.fundMsg = 'Enter an amount of xBZZ, such as 2.5.';
      return void drawFunding();
    }
    f.fundMsg = '';
    f.fundBusy = f.busy = 'Starting…';
    drawFunding();
    try {
      const { hash, block } = await fundWallet(f.wallet.provider, { contract: app.config.funding.contract, account: f.wallet.account, to: node.address, amount },
        { step: (t) => { f.fundBusy = f.busy = t; drawFunding(); } });
      f.fundMsg = `Done: ${bzz(amount)} sent to the wallet of the ${node.label} (transaction ${short(hash, 4)}). Thank you! ${DISCONNECT_HINT}`;
      f.fundDraft = '';
      f.fundBusy = f.busy = 'In a block. Waiting a few seconds until the balance can be read with it…';
      drawFunding();
      if (block !== null) await waitForBlock(f.wallet.provider, block);
      f.nodeFresh = true;
      f.nodeFreshAt = Date.now();
    } catch (e) {
      f.fundErr = true;
      f.fundMsg = fundFailure(e);
    } finally {
      f.fundBusy = f.busy = null;
      if (f.walletChanged) {
        forgetChanged(f.walletChanged === 'gone');
        f.walletChanged = false;
      }
      await walletBalance();
      drawFunding();
      if (f.source === 'rpc') void refreshFunding();
    }
  };
  out.push(h('p', {}, 'Send it ', input, ' xBZZ ',
    f.wallet ? h('button', { onclick: go, disabled: !!(f.busy || f.fundBusy || f.disconnecting) }, 'Send from my wallet') : '(connect a wallet above to send).',
    ' Anyone can. It goes to the publisher\'s node wallet, a key on the publisher\'s machine that pays for whatever that node buys, these batches included; nothing sets your xBZZ aside for them. ', msg));
  return out;
}

function openTopUp(r) {
  const f = app.funding;
  f.open = f.open === r.id ? null : r.id;
  // Default: up to the target, else a week.
  f.days = r.days < TARGET_DAYS ? Math.max(1, Math.ceil(TARGET_DAYS - r.days)) : 7;
  f.topMsg = '';
  f.topErr = false;
  drawFunding();
}

function topUpRow(r) {
  const f = app.funding;
  const price = f.read.price;
  const cost = h('span', {});
  const show = () => {
    try {
      const { total } = topUpAmount(r, price, Number(f.days));
      cost.textContent = ` days: ${bzz(total)} at today's price, then about ${(r.days + Number(f.days)).toFixed(1)} days left.`;
    } catch {
      cost.textContent = ' days: enter a number of days.';
    }
  };
  // Fixed while a top-up runs, so the row shows what the transaction carries.
  const input = h('input', { type: 'number', min: 1, step: 1, value: f.days, size: 5, disabled: !!f.busy, 'aria-label': 'Days to add', oninput: (e) => { f.days = e.target.value; show(); } });
  show();
  const msg = h('span', { class: f.topErr ? 'warn' : null }, (f.fundBusy ? null : f.busy) ?? f.topMsg ?? '');
  const go = async () => {
    if (f.busy || f.disconnecting || !f.wallet) return;
    let mined; // the top-up's block, once it is in one (null: the receipt named none)
    let done = null; // this top-up's message, while no later one replaced it
    let reread = false; // the top-up may be out, or the read is out of date (else no read)
    const proven = f.source === 'swarm'; // the table is a verified postage record's
    f.topErr = false;
    f.topMsg = '';
    f.busy = 'Starting…';
    drawFunding();
    try {
      const { perChunk, total } = topUpAmount(r, price, Number(f.days));
      const { hash, block } = await topUp(f.wallet.provider, { contract: app.config.funding.contract, account: f.wallet.account, id: r.id, perChunk, total, depth: r.depth, price },
        { step: (t) => { f.busy = t; drawFunding(); } });
      mined = block;
      // The read is a few blocks behind the head: give the RPC it uses a few seconds to get
      // there (the wallet's node stands in for it; the read below says whether it did).
      f.busy = 'In a block. Waiting a few seconds until the batches can be read with it…';
      drawFunding();
      if (block !== null) await waitForBlock(f.wallet.provider, block);
      f.topMsg = done = `Done: ${r.dataset} topped up by ${bzz(total)} (transaction ${short(hash, 4)}). Thank you! ${DISCONNECT_HINT}`;
      // The verified table shows it only with a later hourly proof: no read to wait for.
      if (proven) {
        f.topMsg = done += ` ${app.config.funding.proof?.fast ? 'The verified table shows it a few minutes after Gnosis Chain finalizes it (Read again), or now through an RPC.' : 'The verified table shows it with the next hourly proof, or now through an RPC.'}`;
      }
    } catch (e) {
      // `stale`: the batch or the price moved since the read, which is read again for the next try.
      reread = mined !== undefined || (e?.name === 'Sent' && e.what === 'the top-up') || e?.stale === true;
      f.topErr = true;
      f.topMsg = topUpFailure(e);
      // A verified read is the newest postage record, up to some hours old: reading it
      // again gives the same figures, so the visitor is sent to an RPC instead.
      if (e?.stale === true && proven) {
        reread = mined !== undefined;
        const moved = String(e.message).split(':')[0];
        f.topMsg = `${topUpFailure(Object.assign(new Error(moved), { approved: e.approved, allowance: e.allowance }))} The verified figures are from Gnosis block ${f.read.block}, an hourly proof: read newer figures through an RPC to top up now.`;
      }
    } finally {
      f.busy = null;
      if (f.walletChanged) {
        forgetChanged(f.walletChanged === 'gone');
        f.walletChanged = false;
      }
      // With no await in between: `f.mined` is the message as shown (f.topMsg, without the
      // hint if the wallet was forgotten), and the read started next supersedes every older
      // one at once (its generation is raised before its first await), so no older read
      // decides the hint; later reads may change it (refreshFunding); a disconnect
      // meanwhile cuts both alike (dropDisconnectHint).
      if (done !== null && !proven) f.mined = { block: mined, msg: f.topMsg }; // see refreshFunding
      // The read also after a failure once the top-up may be out: a replaced transaction may
      // have gone through. A try that sent no top-up (a failed check, a cancel, a failed
      // dry run) changed no batch, and asks the RPC nothing more, unless the check found the
      // read out of date.
      const read = (done !== null && !proven) || reread ? refreshFunding() : null;
      await walletBalance();
      drawFunding();
      await read;
    }
  };
  return h('tr', { class: 'topup' }, h('td', { colspan: FUNDING_COLUMNS.length },
    'Add ', input, cost, ' ',
    f.wallet ? h('button', { onclick: go, disabled: !!(f.busy || f.disconnecting) }, `Top up ${r.dataset}`) : 'Connect a wallet below to top up.',
    ' ', msg));
}

// The settings' trust anchor section: the checkpoint in use and where it came from, and a
// form to set another one (docs/explorer-app-plan.md, *Trust configuration in the HTML*).
function anchorSettings() {
  const a = app.anchor ?? app.config.anchor;
  const from = {
    link: 'from a link, for this session',
    settings: 'set here, for this session',
    remembered: `set here and kept in this browser${app.anchor?.set ? ` since ${app.anchor.set.slice(0, 10)}` : ''}`,
    fallback: 'shipped with this release, for this visit: the bootstrap of the checkpoint kept in this browser was not returned',
  }[app.anchorFrom] ?? 'shipped with this release';
  const input = h('input', { type: 'text', placeholder: `${app.config.anchor.period}:0x…`, size: 76, spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Checkpoint, period:root' });
  const msg = h('p', { class: 'warn', 'aria-live': 'polite' });
  // The periods with a published bootstrap, read once the section is shown.
  const list = h('p', { class: 'muted' }, 'Looking up which periods have a starting record…');
  const avail = call('anchors', {}).catch(() => null);
  avail.then((r) => {
    if (!r) return void (list.textContent = 'Which periods have a starting record could not be read from this node.');
    list.textContent = r.published.length
      ? `Periods with a published starting record (bootstrap): ${r.published.map(String).join(', ')}. The current period is ${r.current}; a checkpoint more than ${r.bound} periods old is too old to start from.`
      : `No period of the last ${r.bound} has a published starting record (bootstrap) on this node.`;
    if (r.newest) {
      list.append(' ', `The record for period ${r.newest.period} is for the block of slot ${count(r.newest.slot)} (`, timeOf(slotTime(r.newest.slot)), `): ask a source you trust for that block's root (on a beacon node of your own, GET /eth/v1/beacon/headers/${r.newest.slot}), and write it here as ${r.newest.period}:<root>.`);
    }
  });
  const use = (keep) => guarded(async () => {
    const p = parseAnchor(input.value.trim());
    if (!p) return void (msg.textContent = 'Not a checkpoint: write <period>:<root>, the period as a number and the root as 0x and 64 hex digits.');
    if (p.period === a.period && p.root === a.root && !keep) return void (msg.textContent = 'That is the anchor in use.');
    // A period without a bootstrap cannot be started from: said before the light client tries.
    let r = await avail;
    // A record published since the list was read: asked again before it is refused.
    if (r && !r.published.includes(p.period) && p.period <= r.current && p.period >= r.current - r.bound) {
      r = await call('anchors', { fresh: true }).catch(() => r);
    }
    if (r && p.period > r.current) return void (msg.textContent = `Period ${p.period} has not begun yet: the current period is ${r.current}.`);
    const useHint = r?.published.length ? ` Use one of: ${r.published.map(String).join(', ')}.` : '';
    if (r && p.period < r.current - r.bound) {
      return void (msg.textContent = `Period ${p.period} is too old: a checkpoint more than ${r.bound} periods before the current one (${r.current}) cannot be started from.${useHint}`);
    }
    if (r && !r.published.includes(p.period)) {
      // The oldest bootstrap in the window is the publisher's first only when the window
      // reaches below it.
      const oldest = r.published.at(-1);
      const began = oldest !== undefined && p.period < oldest && oldest > r.current - r.bound;
      return void (msg.textContent = `Period ${p.period} cannot be used: the light client starts from a published starting record (bootstrap) of the checkpoint's period, and this node returned none for ${p.period}.` +
        (began ? ` This explorer's publisher began at period ${oldest}, so earlier periods have none.` : '') + useHint);
    }
    // One keep at a time: a second one while one waits would take it for the anchor in use.
    // One that another anchor change has overtaken no longer counts.
    const busy = 'A checkpoint is still being started: wait for it.';
    if (keep && app.keeping?.has(app.anchorGen)) return void (msg.textContent = busy);
    const set = keep ? new Date().toISOString() : null;
    app.notice = null;
    if (!keep) {
      await setAnchor({ ...p, set }, 'settings');
      app.resync.bump();
      location.hash = '#/';
      return;
    }
    const starting = 'Starting the light client from it…';
    msg.textContent = starting;
    let kept;
    // The generations of this keep's own changes: while the newest is one of them, it waits.
    const mine = new Set();
    app.keeping = mine;
    try {
      kept = await keepCheckpoint(p, set, {
        setAnchor: (x, from) => {
          const started = setAnchor(x, from); // bumps app.anchorGen before its first await
          mine.add(app.anchorGen);
          app.resync.bump(); // the user's change, and its restore
          return started;
        },
        newest: () => app.anchorGen,
        trust: () => ask('trust', {}),
        store: {
          get: rememberedAnchor,
          set: (v) => {
            const s = storage();
            if (!s) throw new Error('site data is off in this browser');
            s.setItem(anchorKey(), JSON.stringify(v));
          },
          remove: () => storage()?.removeItem(anchorKey()),
        },
        before: { anchor: app.anchor, from: app.anchorFrom },
        shipped: app.config.anchor,
      });
    } finally {
      if (app.keeping === mine) app.keeping = null;
      if (msg.textContent === starting || msg.textContent === busy) msg.textContent = '';
    }
    if (kept.outcome === 'superseded') return;
    app.notice = kept.notice;
    if (parseRoute(location.hash).page !== 'settings') return void render(); // the user moved on
    location.hash = '#/';
  }, msg);
  const reset = guarded(async () => {
    // setAnchor bumps the generation in this same tick: a pending keep stores nothing after.
    if (!sharedOrigin(location)) storage()?.removeItem(anchorKey());
    app.notice = null;
    await setAnchor(null, null);
    app.resync.bump();
    location.hash = '#/';
  }, msg);
  const canKeep = !sharedOrigin(location) && storage() !== null;
  // A checkpoint kept earlier stays kept under one set for this session: said, with the way out.
  const keptOther = () => {
    const k = app.anchorFrom === 'remembered' ? null : rememberedAnchor();
    if (k && k.period === a.period && k.root === a.root) return null;
    return k ? h('p', { class: 'muted' }, `A checkpoint of period ${k.period} is still kept in this browser and is used again on the next visit. The button below removes it.`) : null;
  };
  return [
    h('h2', {}, 'Trust anchor'),
    h('p', {}, `Period ${a.period}, root `, h('code', {}, a.root), ` (${from}).`),
    h('p', {}, 'The light client starts from this checkpoint, and every value this explorer verifies follows from it. ',
      'Another one is a beacon block root and its sync committee period, written ', h('code', {}, '<period>:<root>'),
      '. The light client accepts it only if it matches the bootstrap record published for that period, but it cannot tell an honest root from one made up by whoever handed it to you: ',
      h('strong', {}, 'take it only from a source you trust'), ', such as your own beacon node.'),
    list,
    h('form', { onsubmit: (e) => { e.preventDefault(); use(false)(); } },
      input, ' ',
      h('button', {}, 'Use for this session'), ' ',
      canKeep ? h('button', { type: 'button', onclick: use(true) }, 'Use and keep in this browser') : null),
    keptOther(),
    app.anchor || rememberedAnchor() ? h('p', {}, h('button', { onclick: reset }, `Back to the shipped anchor (period ${app.config.anchor.period})`)) : null,
    msg,
    canKeep ? null : h('p', {}, 'This page shares its origin with other Swarm sites, so an anchor set here holds for this session only.'),
  ];
}

// The address's balance from state1, filled in when it is read (docs/wasm-readers.md,
// *state1*): at the newest block with a stored version, or else at the base's block,
// proved against that block's verified header.
function balanceLine(address) {
  const el = h('p', { class: 'muted' }, h('span', { class: 'spin', 'aria-hidden': 'true' }), 'Reading the balance from state1 and proving it against the block\'s state root…');
  (async () => {
    let b;
    try {
      b = await askx('balance', { address });
    } catch (e) {
      // Not uploaded yet, or a record this node did not return: said quietly, the rest of the page stands.
      if (e.name === 'Missing') return void (el.textContent = 'Balance: the state is not readable from this node yet.');
      el.textContent = `The balance could not be read: ${e.message}`;
      el.className = 'warn';
      return;
    }
    clear(el);
    el.className = '';
    if (!b) return el.remove();
    // A release with more than one state1 base says which key's base this was.
    // So does one read from another follower's versions, and one behind the head how far.
    const base = (app.config.state1Sources ?? []).some((s) => s.owner === b.owner);
    const by = b.owner && (!base || app.config.state1Sources.length > 1) ? [base ? ' from the state1 base of ' : ' from the versions of ', h('code', { title: b.owner }, short(b.owner, 4))] : [];
    const late = b.behind > 300 ? ` (${count(Math.round(b.behind / 60))} minutes behind the head)` : '';
    const at = ['as of block ', blockAt(b.block, b.timestamp), late, ...by];
    if (b.outside) el.append('Balance: not in the state data this explorer reads, which holds one sixteenth of the accounts (', ...at, ').');
    else if (!b.account) el.append('No account: the state proves this address empty ', ...at, b.head ? ' (not final yet)' : '', ', verified.');
    else el.append('Balance: ', h('strong', {}, eth(b.account.balance)), `, nonce ${count(b.account.nonce)}`, b.account.contract ? ', a contract' : '', ', ', ...at, b.head ? ' (not final yet)' : '', ', verified.');
  })();
  return el;
}

// The address's ERC-20 balances (docs/explorer-app.md, *Token balances*): each token's own
// balanceOf, decimals and symbol run in the browser's EVM over state proved from state1, at
// the newest block published with storage, else the base's. The chain's fixed list is read on its own once the page is drawn, and
// the tokens the address holds shown; any token's address pasted in is read on request.
function tokenSection(address, seq) {
  // A call reads more than the token (its caller, the block's coinbase, a proxy's
  // implementation): a part of the base cannot run one.
  if (!(app.config.state1Sources ?? []).some((b) => b.nibble === null)) {
    return h('section', { class: 'tokens' }, h('h2', {}, 'Token balances'),
      h('p', { class: 'muted' }, 'Token balances need the whole state with contract storage and code, which this release does not publish yet.'));
  }
  const fixed = tokensOf(app.config.chain);
  const listBody = h('div', {});
  const pastedBody = h('div', {});
  const input = h('input', { type: 'text', placeholder: '0x… token address', size: 44, spellcheck: 'false', autocomplete: 'off', 'aria-label': 'A token\'s address' });
  const submit = h('button', { type: 'submit' }, 'Read this token');
  const busy = (on) => {
    for (const el of [input, submit]) el.disabled = on;
  };
  // `tokens` read into `body`; `nonZero`: the fixed list, read on its own, shows only the
  // tokens the address holds (the owner's request, 2026-12-18), a pasted one always.
  // `current` false: at the base block only. Gives the answer shown.
  const read = async (tokens, body, nonZero, current = true) => {
    clear(body);
    body.append(h('p', { class: 'muted' }, h('span', { class: 'spin', 'aria-hidden': 'true' }), `Running balanceOf for ${tokens.length === 1 ? 'the token' : `${tokens.length} tokens`} in the browser, over state proved from state1…`));
    let r;
    try {
      r = await askx('tokenBalances', { address, tokens, current });
      // Moved off Freedom's node meanwhile (`ask`): no budget to spare.
      if (r?.atBase === 'Asked' && app.node?.kind !== 'freedom') r = await askx('tokenBalances', { address, tokens }).catch(() => r);
    } catch (e) {
      clear(body);
      if (e.name === 'Missing') return void body.append(h('p', { class: 'muted' }, 'Token balances: the contract state is not readable from this node yet.'));
      if (e.name === 'NoEvm') return void body.append(h('p', { class: 'muted' }, 'This build of the explorer does not include the EVM that runs token contracts.'));
      return void body.append(h('p', { class: 'warn' }, `The token balances could not be read: ${e.message}`));
    }
    clear(body);
    if (!r) return void body.append(h('p', { class: 'muted' }, 'This release reads no contract state.'));
    if (r.noWholeBase) return void body.append(h('p', { class: 'muted' }, 'Token balances need the whole state with contract storage and code, which this node does not hold.'));
    const missing = r.tokens.filter((t) => t.missing).length;
    const shown = nonZero ? r.tokens.filter((t) => t.error ? !t.missing : t.balance > 0n) : r.tokens;
    const at = ['As of block ', blockAt(r.block, r.timestamp), r.atBase ? ', the state1 base' : r.head ? ' (not final yet)' : '', ', verified: each balance comes from the token\'s own code run in your browser, over storage proved against that block\'s state root.',
      r.atBase ? h('span', r.atBase === 'VerifyError' ? { class: 'warn' } : {}, ` Not the current balance: ${{
        Asked: 'reading the newest block takes far more of Freedom\'s read budget, so it waits for your request',
        NoVersion: 'no newer block whose state is published could be read from this node',
        NoStorage: 'contract storage is published for that block only',
        Missing: 'the newer contract storage is not readable from this node yet',
        VerifyError: 'this node served newer contract storage that does not verify',
      }[r.atBase]}. A transfer since then does not show here.`) : ''];
    const olderWhy = (o) => (o.why === 'VerifyError' ? 'this node served newer storage that does not verify' : 'the newer storage is not readable from this node yet');
    if (!shown.length) {
      const gotten = r.tokens.filter((t) => !t.missing && !t.older);
      if (gotten.length) body.append(h('p', {}, nonZero ? `No balance in the ${gotten.length} listed tokens read (${gotten.map((t) => t.symbol).join(', ')}). ` : '', ...at));
    } else {
      body.append(
        h('p', {}, ...at),
        h('div', { class: 'scroll' }, labelCells(h('table', { class: 'tokens cards' },
          h('thead', {}, h('tr', {}, ['Token', 'Balance', 'Contract'].map((t) => h('th', {}, t)))),
          h('tbody', {}, shown.map((t) => h('tr', {},
            // A listed token's symbol is the list's; another's is the contract's own word,
            // shown as data and said to be its.
            h('td', {}, t.listed ? t.symbol : t.symbol === null ? '(no symbol)' : [shownAsData(t.symbol, 32), h('span', { class: 'muted' }, ' (as the contract names itself)')]),
            h('td', {}, t.error
              ? h('span', { class: t.missing ? 'muted' : 'warn' }, t.missing ? 'not readable from this node yet' : t.outside ? 'not in the state data this explorer reads' : shownAsData(t.error, 200))
              : [t.decimals === null ? `${count(t.balance)} (raw: no decimals read)` : units(t.balance, t.decimals),
                t.older ? h('span', { class: t.older.why === 'VerifyError' ? 'warn' : 'muted' }, ' (as of block ', blockAt(t.older.block, t.older.timestamp), `, the state1 base: ${olderWhy(t.older)})`) : null,
                t.notes?.length ? h('span', { class: 'muted' }, ` (${t.notes.join('; ')})`) : null]),
            h('td', {}, addrLink(t.address)))))))));
    }
    // Read at the base only, and none held there: not said of the newer block.
    const none = nonZero ? r.tokens.filter((t) => t.older && t.balance === 0n) : [];
    for (const t of none) body.append(h('p', { class: t.older.why === 'VerifyError' ? 'warn' : 'muted' }, `${t.symbol}: none as of block `, blockAt(t.older.block, t.older.timestamp), `, the state1 base; ${olderWhy(t.older)}.`));
    if (r.atBase === 'Asked') {
      // The base's stay until the newest are read, and the button comes back if they are not.
      const out = h('div', {});
      const button = h('button', { type: 'button', onclick: async () => {
        button.disabled = true;
        const got = await read(tokens, out, nonZero);
        button.disabled = false;
        if (got && !got.atBase && !got.tokens.some((t) => t.error && !t.missing)) body.replaceChildren(out);
        else if (got?.atBase) out.replaceChildren(h('p', { class: 'muted' }, 'The newest block\'s contract storage could not be read from this node. Try again shortly.'));
      } }, 'Read the current balances');
      body.append(h('p', {}, button, h('span', { class: 'muted' }, ' About 3,000 small reads for the whole list: several minutes in Freedom Browser.')), out);
    }
    if (missing) body.append(h('p', { class: 'muted' }, `${missing} of ${r.tokens.length} could not be read: contract storage and code are not all on this node yet.`));
    return r;
  };
  const add = async () => {
    let a;
    try {
      a = tokenAddress(input.value);
    } catch (e) {
      clear(pastedBody);
      return void pastedBody.append(h('p', { class: 'warn' }, e.message));
    }
    input.value = '';
    // A listed token pasted in is read as the list has it.
    const listed = fixed.find((t) => t.address === a);
    busy(true);
    try {
      await read([listed ?? { address: a }], pastedBody, false);
    } finally {
      busy(false);
    }
  };
  // The fixed list is read on its own once the page is drawn, unless it was left first.
  // In Freedom, whose read budget the list at a new block would take for minutes, at the
  // base block, with a button for the newest (measured 2026-12-25: some 3,200 chunks, against 163).
  if (fixed.length) whenShown(listBody, seq, () => read(fixed, listBody, true, app.node?.kind !== 'freedom'));
  return h('section', { class: 'tokens' },
    h('h2', {}, 'Token balances'),
    listBody,
    h('form', { onsubmit: (e) => { e.preventDefault(); add(); } }, input, ' ', submit),
    pastedBody);
}

const wholeStateInRelease = () => (app.config.state1Sources ?? []).some((b) => b.nibble === null);

// What a lookup's failure says, for the name page and the address page alike.
function ensFailure(e, what) {
  if (e.name === 'Missing') return h('p', { class: 'muted' }, 'The ENS contracts\' state is not readable from this node yet.');
  if (e.name === 'NoEvm') return h('p', { class: 'muted' }, 'This build of the explorer does not include the EVM that runs ENS\'s contracts.');
  if (e.name === 'OverBudget') return h('p', { class: 'warn' }, `${what} could not be looked up: ENS's contracts read more state for it than this explorer allows one lookup.`);
  return h('p', { class: 'warn' }, `${what} could not be looked up: ${e.message}`);
}

// What a lookup's answer says when there is none to show: no state, no whole base.
function ensNoAnswer(r) {
  if (!r) return h('p', { class: 'muted' }, 'This release reads no contract state.');
  if (r.noWholeBase) return h('p', { class: 'muted' }, 'ENS names need the whole state with contract storage and code, which this node does not hold.');
  return null;
}

// An off-chain answer (EIP-3668): which gateways would answer, by host only, none contacted.
function offchainText(r, what) {
  const hosts = [...new Set((r.lookup?.urls ?? []).map((u) => {
    try {
      return new URL(u.replaceAll('{sender}', 'x').replaceAll('{data}', 'x')).host;
    } catch {
      return null;
    }
  }).filter(Boolean))];
  return [
    ...[what].flat(), ' is answered off-chain, through a CCIP-Read gateway (EIP-3668)',
    hosts.length ? [' at ', ...hosts.flatMap((x, i) => [i ? ', ' : '', h('code', {}, shownAsData(x, 80))])] : '',
    '. This explorer contacts nothing but Swarm, so it is not shown and not verified.',
  ];
}

// Runs `start` once `el`, made by render `mine` (`render`'s `seq`), is in the document: a page
// draws only when all its reads are back, so a read it starts on its own waits for that.
// Never if another render came first (the page was left); a render that failed draws none
// of its sections, and its checks end with the next render.
function whenShown(el, mine, start) {
  const tick = () => {
    if (mine !== renderSeq) return;
    if (el.isConnected) return void start();
    setTimeout(tick, 100);
  };
  setTimeout(tick, 0);
}

// The primary name of an address, read on its own: a reverse lookup with its forward check.
function ensSection(address, seq) {
  if (!ensOn(app.config.chain).reverse) return null;
  if (!wholeStateInRelease()) {
    return h('section', { class: 'ens' }, h('h2', {}, 'ENS name'),
      h('p', { class: 'muted' }, 'ENS names need the whole state with contract storage and code, which this release does not publish yet.'));
  }
  // Looked up on its own when the page is drawn (the owner's request, 2026-12-18).
  const body = h('div', {}, h('p', { class: 'muted' }, h('span', { class: 'spin', 'aria-hidden': 'true' }), 'Running ENS\'s reverse lookup and its forward check in the browser, over state proved from state1…'));
  // Started once the page is drawn, unless it was left first.
  whenShown(body, seq, async () => {
    let r;
    try {
      r = await askx('ensName', { address });
    } catch (e) {
      return void body.replaceChildren(ensFailure(e, 'Its ENS name'));
    }
    body.replaceChildren(...ensNameAnswer(r));
  });
  return h('section', { class: 'ens' }, h('h2', {}, 'ENS name'), body);
}

// What a reverse lookup's answer says, as paragraphs.
function ensNameAnswer(r) {
  const none = ensNoAnswer(r);
  if (none) return [none];
  const at = ['as of block ', blockAt(r.block, r.timestamp), ', the state1 base'];
  if (r.status === 'offchain') {
    return [h('p', {}, ...offchainText(r, r.claim ? ['The reverse record names ', h('code', {}, shownAsData(r.claim, 100)), ', whose address'] : 'Its reverse record'), ' (', ...at, ')')];
  }
  // Myotis's `verify_reverse_claim` (myotis-evm/src/ens/mod.rs at the pinned commit) takes
  // a claim it cannot encode as no name, so the module gives no `invalid` here today; one
  // after a Myotis bump is said as what it is, unchecked.
  if (r.status === 'invalid') {
    return [h('p', { class: 'warn' }, `Its reverse record names something Myotis's resolver walk refuses (${shownAsData(r.reason, 200)}): not shown as a name (`, ...at, ').')];
  }
  if (r.name === null) {
    return [h('p', {}, 'No primary name ', ...at, ', verified: no reverse record, or one whose name does not resolve back to this address.')];
  }
  const ok = isNormalized(r.name);
  if (ok === false) {
    return [h('p', { class: 'warn' }, 'Its reverse record names ', h('code', {}, shownAsData(r.name, 100)), ', which is not a normalized ENS name (ENSIP-15): not shown as its name, as ENS\'s own apps do (', ...at, ').')];
  }
  if (ok === null) {
    return [h('p', { class: 'warn' }, 'Its reverse record names ', h('code', {}, shownAsData(r.name, 100)), ', which has characters this explorer cannot normalize (ENSIP-15) yet: it cannot tell whether that is a valid ENS name or one made to look like another, so it is not shown as its name (', ...at, ').')];
  }
  return [h('p', {},
    'Primary name: ', h('a', { href: href({ page: 'name', name: r.name }) }, h('strong', {}, r.name)),
    ', ', ...at, ', verified: its reverse record names it, and the name\'s address record is this address.')];
}

// A content hash record (ENSIP-7) as its URL where this explorer knows the codec
// (`contenthashUrl`), with the bytes as data otherwise.
function contenthashCell(hex) {
  const url = contenthashUrl(hex);
  return url ? h('code', {}, url) : h('code', { class: 'data' }, shownAsData(hex, 200));
}

// What transaction moved for the address in an appearance row (chain.mjs, `movementOf`):
// its ETH value and its ERC-20 transfers, each in, out or to itself.
function movementText(m) {
  if (!m) return '';
  if (m.failed) return h('span', { class: 'muted' }, 'failed: nothing moved');
  const word = { in: 'in', out: 'out', self: 'to itself' };
  const listed = new Map(tokensOf(app.config.chain).map((t) => [t.address, t]));
  const parts = [];
  if (m.dir) parts.push([h('span', { class: `dir ${m.dir}` }, word[m.dir]), ' ', eth(m.value)]);
  for (const t of m.tokens) {
    const known = listed.get(String(t.token).toLowerCase());
    parts.push([h('span', { class: `dir ${t.dir}` }, word[t.dir]), ' ', known
      ? `${units(t.amount, known.decimals)} ${known.symbol}`
      : [`${count(t.amount)} (raw) of `, h('a', { href: href({ page: 'address', address: String(t.token).toLowerCase(), roles: 'tx', before: null }) }, h('code', {}, short(t.token, 4)))]]);
  }
  if (!parts.length) return h('span', { class: 'muted' }, 'no direct value, no ERC-20 transfer');
  return h('span', {}, ...parts.flatMap((x, i) => (i ? [h('br'), x] : [x])).flat(Infinity));
}

const entryTable = (rows) => table(['Block', 'Where', 'Roles', 'Amount', 'Checked'], rows.map((x) => x.tr));

// A row of the address page, before its check (`verifyRows` fills it in).
function entryRow(e, blocksFirst) {
  const item = h('td', {}, e.slot === 0 ? 'the block' : `transaction ${e.slot - 1}`);
  const status = h('td', {},
    e.state === 'above' ? "the index's claim: newer than the light client's verified block"
      : e.state === 'outside' ? `the index's claim: before this explorer's blocks start (${count(blocksFirst)})`
        : typeof IntersectionObserver === 'function' ? 'checked once shown' : 'checking…');
  // What the transaction moved for the address: filled in once its row is checked.
  const amount = h('td', {});
  // The block's time, under its number: from its header, once the row's check has read it.
  const time = h('div', { class: 'muted' });
  const tr = h('tr', e.state === 'head' ? { class: 'newest' } : {}, h('td', {}, blockLink(e.block), time, e.state === 'head' ? h('div', { class: 'tag' }, 'not final') : null), item, h('td', {}, roleNames(e.roles)), amount, status);
  return { e, item, status, amount, time, tr };
}

// The newest page's appearances in the blocks past the finalized index `a` (chain.mjs,
// `addressHead`), above its list: read on their own, so that the list never waits for them.
const HEAD_ROWS = 25; // drawn at once; the rest on a click
function headRows(address, a, all, seq) {
  const el = h('section', { class: 'newer' }, h('p', { class: 'muted' }, h('span', { class: 'spin', 'aria-hidden': 'true' }), 'Reading the blocks that are not final yet…'));
  const read = async () => {
    let got;
    try {
      got = await askx('addressHead', { address, above: a.indexTop, listed: all ? 0xff : LIST_ROLES });
    } catch (e) {
      const { text, node } = headFailed(e);
      if (!node) console.warn('the newest blocks\' index:', e);
      return void el.replaceChildren(h('p', { class: node ? 'muted' : 'warn' }, text));
    }
    const shown = (got?.entries ?? []).filter((e) => all || e.roles & LIST_ROLES);
    el.replaceChildren(h('p', { class: 'muted' }, headReach(got, shown.length, all)));
    const draw = (list) => {
      if (!list.length) return;
      const rows = list.slice(0, HEAD_ROWS).map((e) => entryRow(e, a.blocksFirst));
      const rest = list.slice(HEAD_ROWS);
      el.append(entryTable(rows));
      if (rest.length) {
        const more = h('button', { type: 'button', onclick: () => {
          more.remove();
          draw(rest);
        } }, `Show ${count(Math.min(rest.length, HEAD_ROWS))} more of ${count(rest.length)}`);
        el.append(more);
      }
      verifyRows(address, rows, seq, true);
    };
    draw(shown);
  };
  read();
  return el;
}

// The address page below its heading, which the name page shows too for the name's
// address: its balance, primary name and token balances from state1, then its
// appearances from addr1, each row checked against its block. `r` an address route.
// `keep`: a list that cannot be read is said below the sections, which stand (the name
// page, whose records stand too), unless it did not verify or the chain or reader changed.
async function addressBody(r, seq, { keep = false } = {}) {
  const out = [];
  if (app.config.owners.state1) out.push(balanceLine(r.address), ensSection(r.address, seq), tokenSection(r.address, seq));
  let a;
  try {
    a = await askx('addressEntries', { address: r.address, before: r.before, limit: 25 });
  } catch (e) {
    if (e.name === 'NoDataset') return [...out, h('p', { class: 'todo' }, e.message)];
    if (keep && !['VerifyError', 'Replaced', 'Swapped', 'Stopped'].includes(e.name)) {
      return [...out, h('p', { class: 'warn' }, `The address's appearances could not be read: ${shownAsData(e.message ?? String(e), 300)}`)];
    }
    throw e;
  }
  const all = r.roles === 'all';
  out.push(h('p', {},
    all ? 'Every appearance. ' : 'Transactions from or to this address, its authorizations, and transactions with a log naming it (token transfers). ',
    h('a', { href: href({ ...r, roles: all ? 'tx' : 'all', before: null }) }, all ? 'Transactions and token transfers' : 'Every appearance (logs, words in data, traces, blocks)')));
  const newer = !r.before && app.config.addrTip && a.indexTop;
  if (newer) out.push(headRows(r.address, a, all, seq));
  const reach = r.before ? null : indexReach(a, Boolean(app.config.owners.state1), Boolean(newer));
  if (reach) out.push(h('p', { class: reach.late ? 'warn' : 'muted' }, reach.text));
  const shown = a.entries.filter((e) => all || e.roles & LIST_ROLES);
  if (!shown.length) {
    out.push(h('p', {}, noAppearance(a, r.before, Boolean(newer))));
  } else {
    // Step 2 of the plan: the index's claims at once; step 3: checked against their
    // blocks in the background, in page order as each scrolls into view, at most 4
    // blocks at a time (`verifyRows`).
    const rows = shown.map((e) => entryRow(e, a.blocksFirst));
    out.push(entryTable(rows));
    // Nothing is awaited after this: `render` draws before verifyRows' timeout runs.
    verifyRows(r.address, rows.filter((x) => x.e.state === 'claim'), seq);
  }
  const last = a.entries.at(-1);
  if (a.more && last) out.push(h('p', {}, h('a', { href: href({ ...r, before: { block: last.block, slot: last.slot } }) }, 'older →')));
  if (r.before) out.push(h('p', {}, h('a', { href: href({ ...r, before: null }) }, '← newest')));
  out.push(h('p', {}, `The index starts at block ${count(a.indexFirst)}, the blocks at ${count(a.blocksFirst)}. Each row is the index's claim until it is checked against its verified block; log topic and word in data roles are not checked yet${all || shown.some((e) => e.roles & TRACE) ? ', and trace entries stay the importer\'s claim' : ''}; the index cannot prove that no appearance is missing. `, indexNote(a), gapsLink()));
  return out;
}

// ---- Pages ----

/** Asks the worker (`ask`: a refusing Freedom node is left once); refusals explained for the page. */
async function askx(op, args) {
  try {
    return await ask(op, args);
  } catch (e) {
    throw explain(e);
  }
}

/** The light client's newest finalized block. */
// Each answer is kept for a problem report (feedbackInfo) with the anchor generation and the
// node it was asked under, and only while both are still those at its answer: an answer
// that spans a switch is dropped, and the report says no answer yet rather than credit it
// to the wrong node or anchor (`setAnchor` bumps the generation as it posts the change,
// `useNode` sets `app.node` after the worker took the new one; a switch to the same node
// keeps the answer). A failed one keeps the
// answer before it, beside its error.
const trusted = () => {
  const gen = app.anchorGen;
  const node = nodeKey(app.node);
  const same = () => gen === app.anchorGen && node === nodeKey(app.node);
  return askx('trust').then((t) => {
    if (same()) app.trust = { t, gen, node, error: null };
    return t;
  }, (e) => {
    if (same()) app.trust = { t: app.trust?.gen === gen && app.trust?.node === node ? app.trust.t : null, gen, node, error: e };
    throw e;
  });
};

// What the page says for the readers' refusals (`explain.mjs`).
const explain = (e) => explainFor(e, app.anchor);

const addrLink = (a) => (a ? copyable(a, h('a', { href: href({ page: 'address', address: a.toLowerCase(), roles: 'tx', before: null }) }, h('code', {}, a))) : '—');
// In a table: shortened like the hash column, the whole address in the tooltip.
const addrCell = (a) => (a ? h('a', { href: href({ page: 'address', address: a.toLowerCase(), roles: 'tx', before: null }), title: a }, h('code', {}, short(a, 4))) : '—');
const blockLink = (n) => h('a', { href: href({ page: 'block', number: n }) }, count(n));
// A block's time (`when`: an age within a day, else its date), the exact time in the tooltip.
// `asAge`: always an age, where the page writes the date beside it.
const timeOf = (unix, asAge = false) => {
  const iso = new Date(unix * 1000).toISOString();
  return h('time', { datetime: iso, title: iso, 'data-age': asAge }, (asAge ? age : when)(unix));
};
// The ages `timeOf` drew kept current, so rows filled in at different moments agree.
const tickTimes = () => {
  if (document.hidden) return;
  for (const el of document.querySelectorAll('time[datetime]')) {
    const text = ('age' in el.dataset ? age : when)(Date.parse(el.dateTime) / 1000);
    if (el.textContent !== text) el.textContent = text;
  }
};
setInterval(tickTimes, 10_000);
document.addEventListener('visibilitychange', tickTimes);
// A block's number linked with its time beside it: "26,651,700 (19 Dec 2026, 14:03)". Without
// one (`unix` null: its header is not read here), the number alone; no read is made for it.
const blockAt = (n, unix) => (unix == null ? blockLink(n) : h('span', {}, blockLink(n), ' (', timeOf(unix), ')'));
// The time of beacon slot `slot`, which consensus sets its block's timestamp to. Beside a block
// number only where the light-client header names that number (before Gloas).
const slotTime = (slot) => app.chain.genesisTime + slot * app.chain.secondsPerSlot;

function lightClientLine(t) {
  const s = t.state;
  return [
    h('p', { class: 'muted' }, 'Finalized by the light client: ',
      // A Gloas light-client header carries an execution block's hash, not its number, and
      // that block is an earlier slot's (crates/format/src/blocks1/beacon.rs): the time is
      // said to be the slot's.
      s.blockNumber === null ? [h('code', {}, short(s.blockHash)), `, as of slot ${count(s.finalizedSlot)}`] : blockLink(s.blockNumber),
      ', ', timeOf(slotTime(s.finalizedSlot)), '. ',
      t.from === 'saved' ? 'Resumed from the state kept in this browser.' : `Synced from ${app.anchor ? 'your' : 'the'} anchor of period ${(app.anchor ?? app.config.anchor).period}.`),
    t.refreshError
      ? h('p', { class: 'warn' }, `Could not refresh: ${explain(Object.assign(new Error(t.refreshError.message), { name: t.refreshError.name })).message} `,
        `This is the block verified an epoch or more ago; the explorer tries again ${t.refreshError.name === 'Stale' ? 'in the next epoch' : 'within a minute'}.`)
      : null,
    t.behind
      ? h('p', { class: 'warn' }, 'No finality record of the last 8 epochs verified: the publisher is behind, or finality has stalled. This is the newest block the light client could verify.')
      : null,
  ];
}

// What the home page shows: drawn again only when it changes.
// The head (docs/explorer-live.md, *Head blocks*): blocks newer than the finalized ones,
// signed by the sync committee but not final. Filled in place, and again every slot while
// the page is shown and visible.
const SLOT_MS = 12_000;
// A redraw of the home page while it is shown (the minute tick while blocks1 lags) takes the
// head section as it is, filled, instead of a new one from its skeleton; coming back to the
// home page from another one starts a new one.
let headEl = null;
function headSection() {
  if (headEl?.isConnected) return headEl;
  const el = h('section', { class: 'head' }, h('h2', {}, 'Head, not finalized'),
    h('p', { class: 'muted' }, h('span', { class: 'spin', 'aria-hidden': 'true' }), 'Reading the head blocks the sync committee signed…'),
    skeletonTable(6, 4));
  // One fill at a time, unless one hangs for more than a few slots; then one more at most.
  // A fill draws unless a fill started after it has drawn already.
  const running = new Map(); // fill → when it started
  let started = 0;
  let drawn = 0;
  const fill = async () => {
    const oldest = Math.min(...running.values());
    if (running.size && (performance.now() - oldest < 4 * SLOT_MS || running.size >= 2)) return;
    const mine = ++started;
    running.set(mine, performance.now());
    try {
      await fillOnce(() => mine > drawn && (drawn = mine) > 0);
    } finally {
      running.delete(mine);
    }
  };
  const fillOnce = async (newest) => {
    let r;
    try {
      r = await askx('headBlocks', { count: 10 });
    } catch (e) {
      r = { error: e };
    }
    if (!el.isConnected || !newest()) return;
    const body = [h('h2', {}, 'Head, not finalized')];
    if (r?.error) body.push(h('p', { class: 'warn' }, `The head could not be read: ${r.error.message}`));
    else if (!r?.top) body.push(h('p', { class: 'todo' }, 'No head within the last 8 slots: the head publisher is behind or not running.'));
    else {
      const which = r.top.blockNumber === null ? `The head of slot ${count(r.top.attestedSlot)}` : [`Block ${count(r.top.blockNumber)} (`, timeOf(slotTime(r.top.attestedSlot)), ')'];
      body.push(h('p', { class: 'guess' },
        which, `, signed by ${r.top.participants} of 512 sync committee members in slot ${count(r.top.slot)}: not finalized, a reorg can still replace these blocks.`));
      if (r.headers.length) {
        body.push(table(['Block', 'Hash', 'Time', 'Gas used', 'Base fee', 'Fee recipient'],
          r.headers.map((x) => h('tr', { class: 'unfinal' },
            h('td', {}, blockLink(x.number)), h('td', {}, h('code', {}, short(x.hash))), h('td', {}, timeOf(x.timestamp)),
            h('td', {}, count(x.gasUsed)), h('td', {}, x.baseFeePerGas === null ? '—' : gwei(x.baseFeePerGas)), h('td', {}, addrCell(x.beneficiary)))),
        ));
        const gap = r.top.blockNumber === null || r.finalized === null ? null : r.top.blockNumber - r.finalized;
        // `finalized` null (blocks1 lags): said below the table instead.
        if (r.finalized !== null) {
          if (!r.reaches && gap !== null && r.headers.length < gap) body.push(h('p', { class: 'todo' }, `The newest ${r.headers.length} of the ${count(gap)} blocks above the newest finalized block shown below.`));
          else if (!r.reaches) body.push(h('p', { class: 'warn' }, 'These do not link down to the newest finalized block shown below: a reorg, or a record not published yet.'));
        }
      }
    }
    // No finalized blocks1 block to link down to (blocks1 lags the light client): said
    // whether or not the walk found blocks.
    if (r && !r.error && r.top && r.finalized === null) {
      body.push(h('p', { class: 'todo' }, `Linked by parent hash from the signed head only: blocks1 has no finalized block the light client can verify yet (below).`));
    }
    clear(el);
    el.append(...body);
  };
  setTimeout(() => {
    fill();
    // Until the section is left for a new one (away from the home page it reads nothing;
    // a redraw that keeps it keeps its timer).
    const timer = setInterval(() => {
      if (headEl !== el) return clearInterval(timer);
      if (el.isConnected && !document.hidden) fill();
    }, SLOT_MS);
  }, 0);
  headEl = el;
  return el;
}

// Grey bars where a table's rows will be, while they are read.
function skeletonTable(columns, rows) {
  return h('table', { class: 'skeleton', 'aria-hidden': 'true' }, h('tbody', {},
    Array.from({ length: rows }, () => h('tr', {}, Array.from({ length: columns }, () => h('td', {}, h('span', { class: 'bar' })))))));
}

const shownKey = (t) => `${t.epoch}:${t.state.finalizedSlot}:${t.refreshError?.message ?? ''}`;

// A table whose rows become cards of labelled values on a phone (labelCells, style.css).
function table(head, rows) {
  return labelCells(h('table', { class: 'cards' }, h('thead', {}, h('tr', {}, head.map((x) => h('th', {}, x)))), h('tbody', {}, rows)));
}

// A whole hash or address, with a button that copies it: on a phone it wraps over lines
// and is hard to select. No button where the browser offers no clipboard (an insecure origin).
function copyable(text, shown = h('code', {}, text), name = short(text, 4)) {
  if (!navigator.clipboard?.writeText) return shown;
  let timer;
  let saying;
  // Named by the value's ends (`name`, as it is shown when shortened; the default assumes
  // a `0x` value), not the whole of it, which a screen reader spells out character by character.
  const b = h('button', { type: 'button', class: 'copy', 'aria-label': `Copy ${name}` }, 'Copy');
  // The button's label names the value, so a screen reader hears the outcome from here.
  const said = h('span', { class: 'sr-only', 'aria-live': 'polite' });
  b.addEventListener('click', async () => {
    let out;
    try {
      await navigator.clipboard.writeText(text);
      out = 'Copied';
    } catch {
      out = 'Not copied';
    }
    // Emptied first and filled 100 ms later, so a second click within the 1.5 s is
    // announced again (Chrome with NVDA or JAWS skips a message refilled at once).
    b.textContent = out;
    said.textContent = '';
    clearTimeout(saying);
    saying = setTimeout(() => { said.textContent = out; }, 100);
    clearTimeout(timer);
    timer = setTimeout(() => { b.textContent = 'Copy'; said.textContent = ''; }, 1500);
  });
  return h('span', { class: 'copyable' }, shown, b, said);
}

function fields(pairs) {
  return h('dl', {}, pairs.filter(Boolean).flatMap(([k, v]) => [h('dt', {}, k), h('dd', {}, v)]));
}

let rowChecks = null; // the shown page's checks: `{mine, running, head, due}` (`verifyRows`)
const rowObservers = new Set(); // the address page's IntersectionObservers (`verifyRows`)
const HEAD_CHECKS = 3; // the most of the 4 that the list of blocks not final yet may take

/**
 * Checks the address page's rows against their blocks, at most 4 at a time, in page order,
 * each once it scrolls into view (the owner's request, 2026-12-07: a row never looked at
 * costs no block read). Without IntersectionObserver every row is checked. A page's lists
 * (blocks not final yet, then the rest) share the 4, of which the first takes 3 at most:
 * its blocks are reached header by header, and the rest does not wait for them.
 */
function verifyRows(address, rows, mine, newest = false) {
  // `mine`: the render that draws these rows (`render`'s `seq`); `newest`: the list of blocks not final yet.
  if (mine !== renderSeq) return; // the page was left while its rows were read
  if (rowChecks?.mine !== mine) rowChecks = { mine, running: 0, head: 0, due: [] };
  const pool = rowChecks;
  const { due } = pool; // rows in view, not checked yet, in page order
  const done = new Set();
  const check = async (x) => {
    try {
      const v = await askx('verifyEntry', { address, entry: x.e });
      const { ok, text } = verdict(v);
      x.status.replaceChildren(ok ? text : h('span', { class: 'warn' }, text));
      x.time.replaceChildren(timeOf(v.timestamp));
      if (v.txHash) {
        x.item.replaceChildren(h('a', { href: href({ page: 'tx', hash: v.txHash, hint: { block: x.e.block, index: x.e.slot - 1 } }) }, h('code', {}, short(v.txHash))));
      }
    } catch (e) {
      return void x.status.replaceChildren(h('span', { class: 'warn' }, `not checked: ${e.message}`));
    }
    // Then what its transaction moved for the address, from its block's receipts, read
    // right after the check, in its slot: the block the check read (header and body) is
    // still in the worker's block cache, so only its receipts are read, once.
    if (x.e.slot > 0 && x.amount && x.tr.isConnected) {
      x.amount.replaceChildren(h('span', { class: 'spin', 'aria-hidden': 'true' }));
      try {
        x.amount.replaceChildren(movementText(await askx('movement', { address, entry: x.e })));
      } catch (e) {
        x.amount.replaceChildren(h('span', { class: 'muted' }, `not read: ${e.message}`));
      }
    }
  };
  const pump = () => {
    while (pool.running < 4) {
      const next = due.findIndex((x) => !x.newest || pool.head < HEAD_CHECKS);
      if (next < 0) return;
      const [x] = due.splice(next, 1);
      if (!x.tr.isConnected) continue; // the page was left
      const head = x.newest ? 1 : 0;
      pool.running++;
      pool.head += head;
      check(x).finally(() => {
        pool.running--;
        pool.head -= head;
        pump();
      });
    }
  };
  const want = (x) => {
    if (done.has(x)) return;
    done.add(x);
    x.status.replaceChildren(h('span', { class: 'spin', 'aria-hidden': 'true' }), 'checking…');
    x.newest = newest;
    due.push(x);
    due.sort((a, b) => (a.tr.compareDocumentPosition(b.tr) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1));
    pump();
  };
  // Started once the page is drawn (its rows are in the document by then).
  setTimeout(() => {
    // A render superseded meanwhile (a newer navigation), or one that failed after this
    // call, drew none of these rows. `render` let go of the last observer when it drew
    // (before this timeout: `pages.address` awaits nothing after calling this).
    if (mine !== renderSeq || !rows.length || !rows[0].tr.isConnected) return;
    if (typeof IntersectionObserver !== 'function') return rows.forEach(want);
    const byTr = new Map(rows.map((x) => [x.tr, x]));
    const seen = new IntersectionObserver((entries) => {
      for (const en of entries) {
        if (!en.isIntersecting) continue;
        seen.unobserve(en.target);
        want(byTr.get(en.target));
      }
      // Every row wanted: nothing more to watch. (A page left: `render` lets go of it.)
      if (done.size === rows.length) {
        seen.disconnect();
        rowObservers.delete(seen);
      }
    }, { rootMargin: '200px 0px' }); // a little ahead of the scroll
    for (const x of rows) seen.observe(x.tr);
    rowObservers.add(seen);
  }, 0);
}

const pages = {
  async home() {
    const t = await trusted();
    app.shown = shownKey(t);
    const out = [h('h1', {}, 'Newest blocks'), ...lightClientLine(t)];
    let r;
    try {
      r = await askx('recent', { count: 10 });
    } catch (e) {
      // The light client's block stays on the page when the block list cannot be read.
      if (e.name === 'NoDataset') return [...out, h('p', { class: 'todo' }, e.message)];
      // While blocks1 does not reach the light client yet (how far it has got), or a read
      // failed: checked again on the next minute's tick (a shown key no block matches).
      app.shown = null;
      // While blocks1 lags the light client the head is read all the same (`headBlocks`):
      // drawn above the reason the finalized blocks are missing.
      if (e.lags && app.config.owners.head) out.push(headSection(), h('h2', {}, 'Finalized'));
      return [...out, h('p', { class: 'warn' }, e.message), ...progressText(e.progress, undefined, e.progress?.target != null && e.progress.target === t.state.blockNumber ? slotTime(t.state.finalizedSlot) : null).map((s) => h('p', { class: 'guess' }, s))];
    }
    if (app.config.owners.head) out.push(headSection());
    if (app.config.owners.head) out.push(h('h2', {}, 'Finalized'));
    if (r.behind && !r.ended) out.push(h('p', { class: 'warn' }, 'blocks1 is behind the light client: these are the newest blocks it has published.'));
    if (r.ended) out.push(h('p', { class: 'warn' }, "This explorer's window has ended: the last block is its final one."));
    out.push(table(['Block', 'Hash', 'Time', 'Gas used', 'Base fee', 'Fee recipient'],
      r.headers.map((x) => h('tr', {},
        h('td', {}, blockLink(x.number)), h('td', {}, h('code', {}, short(x.hash))), h('td', {}, timeOf(x.timestamp)),
        h('td', {}, count(x.gasUsed)), h('td', {}, x.baseFeePerGas === null ? '—' : gwei(x.baseFeePerGas)), h('td', {}, addrCell(x.beneficiary)))),
    ));
    return out;
  },

  async block(r) {
    const b = await askx('block', { number: r.number });
    const x = b.header;
    const nav = h('p', {},
      x.number > (b.firstBlock ?? 0) ? h('a', { href: href({ page: 'block', number: x.number - 1 }) }, '← previous') : "the window's first block", ' ',
      // `newest` is null when no head is held (a node change): next is offered.
      b.newest === null || x.number < b.newest ? h('a', { href: href({ page: 'block', number: x.number + 1 }) }, 'next →') : b.unfinal ? 'the head' : 'the newest verified block');
    return [
      h('h1', {}, `Block ${count(x.number)}`),
      b.unfinal ? h('p', { class: 'warn' }, `Head block, not finalized: signed by ${b.unfinal.participants} of 512 sync committee members.`) : null,
      nav,
      fields([
        ['Hash', copyable(x.hash)],
        ['Parent', copyable(x.parentHash, x.number > (b.firstBlock ?? 0) ? h('a', { href: href({ page: 'block', number: x.number - 1 }) }, h('code', {}, x.parentHash)) : undefined)],
        ['Time', [`${new Date(x.timestamp * 1000).toISOString()} (`, timeOf(x.timestamp, true), ')']],
        ['Fee recipient', addrLink(x.beneficiary)],
        ['Gas used', `${count(x.gasUsed)} of ${count(x.gasLimit)}`],
        x.baseFeePerGas !== null && ['Base fee', gwei(x.baseFeePerGas)],
        x.blobGasUsed !== null && ['Blob gas used', count(x.blobGasUsed)],
        ['Transactions', count(b.transactions.length)],
        ['Withdrawals', count(b.withdrawals.length)],
        ['State root', copyable(x.stateRoot)],
        ['Verified', b.unfinal
          ? h('span', { class: 'warn' }, `Not finalized: by its parent hashes down from ${b.unfinal.blockNumber === null ? `the head of slot ${count(b.unfinal.attestedSlot)}` : `block ${count(b.unfinal.blockNumber)}`} (`, timeOf(slotTime(b.unfinal.attestedSlot)), `), signed by ${b.unfinal.participants} of 512 sync committee members. A reorg can still replace it.`)
          : x.by === 'period' ? "through its period's record and the light client's historical summaries" : 'by its parent hashes down from the finalized block'],
      ]),
      h('h2', {}, 'Transactions'),
      b.transactions.length
        ? table(['#', 'Hash', 'From', 'To', 'Value', 'Status'],
          b.transactions.map((t) => h('tr', {},
            h('td', {}, String(t.index)),
            h('td', {}, h('a', { href: href({ page: 'tx', hash: t.hash, hint: { block: x.number, index: t.index } }) }, h('code', {}, short(t.hash)))),
            h('td', {}, addrCell(t.from)),
            h('td', {}, t.to ? addrCell(t.to) : ['created ', addrCell(t.contractAddress)]),
            h('td', {}, eth(t.value)),
            h('td', { class: t.status ? null : 'warn' }, t.status ? 'success' : 'failed'))))
        : h('p', {}, 'None.'),
    ];
  },

  async tx(r) {
    const a = await askx('tx', { hash: r.hash, hint: r.hint });
    const out = [h('h1', {}, 'Transaction'), h('p', {}, copyable(r.hash))];
    if (a.hintWrong) out.push(h('p', { class: 'warn' }, 'The link named a block and position that do not hold this transaction; it was looked up by its hash instead.'));
    if (a.unfinal) out.push(h('p', { class: 'warn' }, `In a head block, not finalized: signed by ${a.unfinal.participants} of 512 sync committee members. A reorg can still replace it.`));
    const window = a.window ? [`blocks ${count(a.window.firstBlock)} to ${count(a.window.lastBlock)}`, a.window.lastTimestamp === null ? '' : [', ', timeOf(a.window.lastTimestamp)]] : '';
    if (a.missing) {
      out.push(h('p', {}, `Not in this explorer's window (`, window, `). The index cannot prove a transaction is absent, and it lags the newest blocks by up to about 13 minutes. `, gapsLink('Why a miss is not proven')));
      return out;
    }
    const places = (cs) => cs.map((c) => `block ${count(c.block)}, position ${c.position}`).join('; ');
    if (a.unverified || a.outside) {
      if (a.unverified.length) {
        out.push(h('p', {}, `The index names it in a block newer than the light client has verified yet: ${places(a.unverified)}. Try again in a few minutes.`));
      }
      if (a.outside.length) {
        out.push(h('p', {}, `The index names it in a block below this explorer's window (`, window, `), which it cannot verify: ${places(a.outside)}.`));
      }
      return out;
    }
    const t = a.tx;
    const x = a.header;
    out.push(fields([
      ['Status', t.status ? 'success' : h('span', { class: 'warn' }, 'failed')],
      ['Block', [blockAt(x.number, x.timestamp), `, position ${t.index}`]],
      ['From', addrLink(t.from)],
      t.to ? ['To', addrLink(t.to)] : ['Created contract', addrLink(t.contractAddress)],
      ['Value', eth(t.value)],
      ['Nonce', String(t.nonce)],
      ['Type', String(t.type)],
      ['Gas used', `${count(t.gasUsed)} of ${count(t.gasLimit)}`],
      ['Gas price', gwei(t.effectiveGasPrice)],
      ['Fee', eth(BigInt(t.gasUsed) * BigInt(t.effectiveGasPrice))],
      t.input && t.input !== '0x' && ['Input', h('code', { class: 'data' }, t.input)],
    ]));
    if (t.authorizations?.length) {
      out.push(h('h2', {}, 'Authorizations (EIP-7702)'),
        table(['Authority', 'Delegates to', 'Nonce'], t.authorizations.map((u) => h('tr', {},
          h('td', {}, u.authority ? addrCell(u.authority) : 'invalid signature (skipped by the chain)'), h('td', {}, addrCell(u.address)), h('td', {}, String(u.nonce))))));
    }
    out.push(h('h2', {}, `Logs (${t.logs.length})`));
    for (const l of t.logs) {
      out.push(h('div', { class: 'log' },
        h('p', {}, `#${l.index} `, addrLink(l.address)),
        h('ol', { start: 0 }, l.topics.map((tp) => h('li', {}, h('code', {}, tp)))),
        l.data && l.data !== '0x' ? h('p', {}, h('code', { class: 'data' }, l.data)) : null));
    }
    return out;
  },

  async address(r, seq) {
    return [h('h1', {}, 'Address'), h('p', {}, copyable(r.address)), ...(await addressBody(r, seq))];
  },

  settings() {
    const freedom = isFreedom(window.swarm);
    const input = h('input', { type: 'url', placeholder: 'https://…', value: app.chosen ?? '', size: 40 });
    const msg = h('p', { class: 'warn' });
    const choose = guarded(async (text) => {
      const p = parseNodeUrl(text);
      if (p.error) return void (msg.textContent = p.error);
      const blocked = mixedContent(location.protocol, p.url);
      if (blocked) return void (msg.textContent = blocked);
      if (freedom && isLoopback(p.url)) return void (msg.textContent = `Freedom Browser's pages cannot reach a node on this machine${app.freedomOff ? '' : "; the explorer reads through Freedom's own node"}.`);
      await chooseExplicit(p.url);
    }, msg);
    return [
      h('h1', {}, 'Settings'),
      h('h2', {}, 'Data node'),
      h('p', {}, 'Reading from ', h('strong', {}, app.node?.name ?? '…'), ` (${app.node?.why ?? ''}).`),
      h('p', {}, 'Every chunk is verified here, so no node is trusted for data; the node does see which blocks, transactions and addresses you look up.'),
      h('form', { onsubmit: (e) => { e.preventDefault(); choose(input.value); } }, input, ' ', h('button', {}, 'Use this node')),
      freedom
        ? h('p', {}, app.freedomOff
          ? `In Freedom Browser a local node is not reachable from its pages. Not reading through Freedom's own node: ${app.freedomOff}.`
          : "In Freedom Browser the explorer reads through the browser's own node; a local node is not reachable from its pages.",
          app.freedomOff || app.node?.kind !== 'freedom' ? null
            : app.freedomConnected ? ' This site is connected in Freedom, so it reads on the larger budget.'
              : h('span', {}, ' ', connectButton()))
        : h('p', {}, h('button', { onclick: () => choose(LOCAL_NODE) }, `Use my local node (${LOCAL_NODE})`),
          ' Your browser may ask whether this page may reach your local network. The node needs ',
          h('code', {}, `--cors-allowed-origins=${location.origin}`), '.'),
      app.chosen ? h('p', {}, h('button', { onclick: once(async () => { app.chosen = null; await useNode(); app.resync.bump(); render(); }, msg) }, 'Back to the default node')) : null,
      msg,
      h('p', {}, 'A choice made here holds for this session.'),
      ...anchorSettings(),
      ...catalogSettings(),
      h('h2', {}, 'This release'),
      h('p', {}, releaseLine(), '. Name it when you report a problem.'),
      sharedOrigin(location)
        ? h('p', {}, 'This page shares its origin with other Swarm sites on its node, so it keeps nothing in the browser.')
        : app.persistent && navigator.storage?.persist
          ? h('p', {},
            'The light client keeps its state in this browser, so a returning visit reads only what is new. ',
            // Asked on a click only: Firefox answers persist() with a prompt.
            h('button', { onclick: guarded(async (e) => {
              const ok = await navigator.storage.persist();
              e.target.replaceWith(ok ? 'The browser will keep it.' : 'The browser did not agree to keep it; it may evict it when space runs short.');
            }) }, 'Ask the browser to keep it'))
          : null,
      ...fundingSettings(),
    ];
  },
  // What is not verified (docs/verification-gaps.md, the source; this is its shorter form).
  verification() {
    const part = (title, verified, gaps, fixes) => [
      h('h2', {}, title),
      verified && h('p', {}, h('strong', {}, 'Verified: '), verified),
      h('p', {}, h('strong', {}, 'Not verified:')),
      h('ul', {}, gaps.map((g) => h('li', {}, g))),
      fixes && h('p', { class: 'muted' }, 'Could be closed by: ', fixes),
    ];
    return [
      h('h1', {}, 'What this explorer verifies, and what it cannot'),
      h('p', {}, 'Every value shown as a fact (a header, a transaction, a receipt, a log, an account or a balance proven from state) is checked in this browser against a hash chain that ends at a sync committee signature the light client accepted. That makes the value right. It does not show that nothing was left out, that it is the newest, or that the code checking it is the code you meant to run. This page lists those gaps.'),
      ...part('Starting trust and availability', null, [
        'The release: the page code, the wasm verifier, the anchor checkpoint and the datasets\' owner keys come with it, named by the ENS contenthash. Through a public gateway (eth.limo), the gateway could serve other code; a local Bee node or Freedom Browser checks the content address.',
        'The clock: the device\'s clock picks the current slot and measures the anchor\'s age. A clock that is ahead only makes the light client wait or refuse; one that is behind shows older blocks and funding figures as the newest, and lets an anchor that much older pass as fresh.',
        'Availability: Swarm keeps data only while its postage is paid, and a publisher can stop or withhold its newest records. The explorer then shows less, never something wrong, and says the publisher is behind or finality has stalled.',
        'The upload progress: how far blocks1 is published, and when it gets to the light client\'s block, is the publisher\'s signed word, not checked against the chain, and marked as a guess.',
      ]),
      ...part('Light client (lc1)', 'the sync committee\'s BLS signatures, chained from the anchor.', [
        'Whether a newer record was withheld, or finality really stalled: both look like no new record.',
      ]),
      ...part('Head blocks', 'signed by the sync committee; the page shows how many of its 512 members signed.', [
        'Not final: a reorg can still replace a head block.',
      ]),
      ...part('Blocks (blocks1)', 'headers, bodies and receipts in full. Within a verified block nothing can be left out.', [
        'Blocks before Capella: the anchors for them are specified, not built. The explorer shows blocks only from where its data starts.',
        'Internal calls (traces) are not in the data.',
      ]),
      ...part('Transaction search (tx1)', 'a hit: its block and receipt are checked like any other.', [
        '"Not found": the index\'s publisher could leave a hash out, so a miss is not proven.',
        'Head blocks: the index reaches the finalized block; a transaction in a newer block is found only from a link that names its block.',
      ], 'a count check of each slice against its verified blocks, a second importer, a public commitment, or zero-knowledge validity proofs.'),
      ...part('Address history (addr1)', 'each listed entry\'s from, to, log emitter, authorization and block roles, against its transaction, receipt or header. Entries the explorer cannot check yet stay marked as the index\'s claim.', [
        'Log topic and word in data roles: not checked yet (the row says so). An entry with only these roles rests on the importer\'s word.',
        'Trace entries (internal calls): the importer\'s word, marked so.',
        'Completeness: an appearance the importer left out.',
        'A dropped role: a check confirms the roles an entry claims, not that it claims all of them. An entry left with none of its from, to and authorization roles is hidden from "Only transactions", though it still shows under "Every appearance".',
        'One view: different readers could be served different lists.',
        app.config.addrTip
          ? 'Blocks not final yet: listed apart, from an index the head\'s publisher writes. It leaves out internal calls, log emitters and words in data, and its rows are checked like the others, up to 256 blocks below the head.'
          : 'Head blocks: like tx1, the index reaches the finalized block.',
        'Nothing before the index\'s first block is claimed.',
      ], 'a Merkle path per bucket plus a daily on-chain commitment (one view for everyone), fraud proofs, zero-knowledge validity proofs (complete for every role but traces), or a second importer.'),
      ...part('State (state1)', 'an account, and an account\'s absence, against the block\'s state root.', [
        wholeStateInRelease()
          ? 'Not always current: a balance is as of the newest block whose account changes the publisher has stored, a few blocks behind the head while it keeps up, and otherwise as of the older base block. The page names the block; it cannot tell whether a newer one was held back.'
          : 'Not current: the balance is as of one fixed block, named on the page, which does not follow the chain.',
        ...(wholeStateInRelease() ? ['Token balances are as of the newest block too where the publisher stores contract storage with it, and otherwise as of the base block; ENS names are as of the base block, so a later record change does not show. Each names its block.'] : []),
        (app.config.state1Sources ?? []).some((b) => b.nibble === null) && (app.config.state1Sources ?? []).some((b) => b.nibble !== null)
          ? 'Coverage: every account at the base block on a node that holds the whole base; elsewhere the part, an address outside it said to be outside, not absent. Contract storage and code: at the base block, and at newer blocks where the publisher stores them, where the node holds them.'
          : (app.config.state1Sources ?? []).length && app.config.state1Sources.every((b) => b.nibble === null)
            ? 'Coverage: every account. Contract storage and code: at the base block, and at newer blocks where the publisher stores them, where the node holds them.'
            : 'Coverage: one sixteenth of the accounts at the base block; an address outside it is said to be outside, not absent. Storage and contract code are not published yet.',
      ]),
      // Only for a release that names its batches (`funding`): the mainnet config has none
      // since 2026-12-21, and the part comes back with the section.
      ...(!app.config.funding && !app.config.fundingError ? [] : part('Postage funding (settings)', 'the batches\' balances and the storage price, proven from Gnosis Chain (its light client and storage proofs, hourly).', [
        'Fill (how full a batch is): the publisher\'s Bee node\'s report, signed but not provable, since it is not on chain. Marked "reported, not proven".',
        'Which batches are listed: the release\'s and publisher\'s choice.',
        'The Gnosis light client accepts anchors up to about 64 days old instead of about 34 hours, trusting that old sync committees do not collude with the publisher.',
        'Funding read through an RPC you choose (your own or the release\'s public ones): not verified, and marked so.',
        'The publisher\'s node wallet balance, and your own in the wallet line: read through the wallet you connected, not verified and not marked.',
      ])),
      h('p', { class: 'muted' }, 'The full text, with the designs that would close these gaps, is docs/verification-gaps.md in the eth2swarm repository.'),
    ];
  },
  async name(r, seq) {
    const out = [h('h1', {}, 'ENS name'), h('p', {}, copyable(r.name, h('code', {}, r.name), r.name))];
    const refused = ensRefusal(app.config.chain, r.name);
    if (refused) return [...out, h('p', { class: 'muted' }, refused)];
    if (!app.config.owners.state1 || !wholeStateInRelease()) {
      return [...out, h('p', { class: 'muted' }, 'ENS names need the whole state with contract storage and code, which this release does not publish yet.')];
    }
    let p;
    try {
      p = await askx('ensProfile', { name: r.name });
    } catch (e) {
      return [...out, ensFailure(e, 'The name')];
    }
    const none = ensNoAnswer(p);
    if (none) return [...out, none];
    const a = p.address;
    const at = ['As of block ', blockAt(p.block, p.timestamp), ', the state1 base'];
    if (a.status === 'invalid') return [...out, h('p', { class: 'warn' }, `This explorer cannot look up this name: Myotis's resolver walk refuses it (${shownAsData(a.reason, 200)}).`)];
    if (a.status === 'offchain') return [...out, h('p', {}, ...offchainText(a, 'This name\'s address (and so its other records)'), ' (as of block ', blockAt(p.block, p.timestamp), ', the state1 base)')];
    // The name's records on top (the owner's request, 2026-12-18), then its address as the
    // address page shows it.
    const record = (x, show) => (x.status === 'done' ? show(x)
      : x.status === 'offchain' ? h('span', { class: 'muted' }, 'off-chain, not verified')
        : x.node ? h('span', { class: 'muted' }, `not read from this node: ${shownAsData(x.message, 200)}`)
          : x.outside ? h('span', { class: 'muted' }, 'not in the state data this explorer reads')
            : x.missing ? h('span', { class: 'muted' }, 'not readable from this node yet')
          : h('span', { class: 'warn' }, `not read: ${shownAsData(x.message ?? x.reason ?? x.status, 200)}`));
    const texts = p.texts.filter((t) => t.status !== 'done' || t.text !== null);
    out.push(fields([
      ['Address', a.address === null ? 'none (no resolver, or no address set)' : addrLink(a.address)],
      p.contenthash && ['Content hash', record(p.contenthash, (x) => (x.contenthash === null ? 'none' : contenthashCell(x.contenthash)))],
      ...texts.map((t) => [h('code', {}, t.key), record(t, (x) => shownAsData(x.text, 300))]),
    ]),
    h('p', {}, ...at, ', verified: the registry and the name\'s resolver, run in your browser over storage proved against that block\'s state root, give the records shown as values', texts.length < p.texts.length ? ` (text records not set are left out: ${p.texts.filter((t) => t.status === 'done' && t.text === null).map((t) => t.key).join(', ')})` : '', '. Not the current records.'));
    if (a.address === null) return out;
    out.push(h('h2', {}, 'Address ', h('a', { href: href({ page: 'address', address: a.address.toLowerCase(), roles: 'tx', before: null }) }, h('code', {}, a.address))));
    // The records stand whatever the address's list does: its failure is said below them.
    out.push(...(await addressBody({ page: 'address', address: a.address.toLowerCase(), roles: 'tx', before: null }, seq, { keep: true })));
    return out;
  },

  notfound(r) {
    return [h('h1', {}, 'Not found'), h('p', {}, r.error ?? 'No such page.'), h('p', {}, h('a', { href: '#/' }, 'Newest blocks'))];
  },
};

// The link prompts, or none if building them fails (never a page stuck half drawn).
function safePrompts(route) {
  try {
    return linkPrompts(route);
  } catch (e) {
    console.error(e);
    return [];
  }
}

// ---- Loading steps (loading.mjs) ----

function newSteps() {
  return steps({
    activity: () => app.activity,
    watch: (fn) => {
      app.watchers.add(fn);
      return () => app.watchers.delete(fn);
    },
  });
}

// What each reading page waits for after the light client: its own reads.
const PLAN = {
  home: () => ['Newest blocks', 'blocks1 headers, each linked by its parent hash down from the finalized block'],
  block: (r) => [`Block ${count(r.number)}`, "its header and body from blocks1, checked against the light client's block and the header's roots"],
  tx: (r) => ['Transaction', r.hint
    ? "its block and position from the link (tx1's index if they do not hold it); the block and its receipt are checked against the light client"
    : "tx1's index names its block; the block and its receipt are checked against the light client"],
  address: () => ['Appearances', "addr1's index, read at once; each row is then checked against its block"],
  name: () => ['ENS name', "the registry's and the name's resolver's code run in your browser, over their storage proved from state1 at its base block; then its address's appearances from addr1"],
};

// The light client's step: where the sync running started, once the worker says. A sync
// started before the step (by the start, or the head's refresh) counts too: the light
// client's answer waits for the sync of its epoch that is running.
function lightClientStep(loader) {
  const step = loader.add('Light client', 'checking the sync committee signatures up to the newest finalized block');
  let ran = false; // a sync ran while this step was up
  const say = () => {
    const s = app.synced;
    if (!app.syncing || !s) return;
    ran = true;
    step.detail(s.from === 'anchor' ? `from the anchor of period ${s.period}: its bootstrap, then the committee updates and the newest finality record`
      : s.from === 'saved' ? `resuming from the state kept in this browser${s.period === null ? '' : ` (period ${s.period})`}, up to the newest finality record`
        : 'bringing it forward to the newest finality record');
  };
  say();
  app.watchers.add(say);
  return { step, stop: () => app.watchers.delete(say), fresh: () => ran };
}

/**
 * Runs a reading page as steps in `loader`: the light client, then the page's own read.
 * Both start at once, as before these steps: concurrent callers share one sync, so nothing
 * is read twice, and a page the worker answers from memory does not wait for the light
 * client. The light client's step ends with its answer; its failure is the page's to
 * explain, so the page reads on. The page's reads made meanwhile count on the light
 * client's meter (the counts are approximate, worker.mjs `counted`).
 */
async function readSteps(loader, route, seq) {
  const lc = lightClientStep(loader);
  const [what, how] = PLAN[route.page](route);
  const page = loader.add(what, how);
  lc.step.start();
  const read = pages[route.page](route, seq);
  read.catch(() => {}); // awaited below; not an unhandled rejection meanwhile
  try {
    const t = await trusted();
    const s = t.state;
    const at = s.blockNumber === null ? 'in sync' : `block ${count(s.blockNumber)} (${when(slotTime(s.finalizedSlot))}) finalized`;
    if (t.refreshError) {
      // Usable, but older: said as the home page says it (`lightClientLine`).
      const why = explain(Object.assign(new Error(t.refreshError.message), { name: t.refreshError.name })).message;
      lc.step.detail(`could not refresh: ${why.replace(/\.?$/, '.')} This is the block verified an epoch or more ago.`);
      lc.step.done(`${at}, an earlier epoch's`);
    } else {
      if (!lc.fresh()) lc.step.detail('verified earlier in this epoch: nothing newer to check before the next finality record');
      lc.step.done(at);
    }
  } catch {
    lc.step.fail('not in sync');
  } finally {
    lc.stop();
  }
  page.start();
  const content = await read;
  page.done();
  return content;
}

let renderSeq = 0;
async function render() {
  const seq = ++renderSeq;
  const route = parseRoute(location.hash);
  let content;
  let prompts = [];
  // The steps of the start, carried on by the first page that reads; else a page's own.
  // (Taken once the start is over: a render before that draws nothing.)
  // While the start's error stands, its steps stay for every render that shows it.
  let loader = app.ready || app.error ? app.boot : null;
  let resyncSeen = 0; // the resync generation this render drew with
  if (loader && !app.error) app.boot = null;
  // A frozen list (an error's, kept) takes no new steps: a page that reads gets its own.
  if (loader?.frozen && !app.error) loader = null;
  try {
    if (app.error) throw app.error;
    if (!app.ready) return; // start() renders once the worker is up
    if (route.error) content = pages.notfound(route);
    else if (!PLAN[route.page]) content = await pages[route.page](route, seq);
    else {
      // A page that reads (the light client first) may take a while: after a moment the
      // link prompts and its loading steps are shown, unless this redraws the same page.
      // The start's steps are on the page already and carry on.
      // A render after the user's new anchor or node shows them too (issue 177): a generation,
      // not `drawn`, which a render that was still reading may set again meanwhile. Only a
      // reading page uses it, and clears it when it draws, unless a newer change came after
      // it read it.
      resyncSeen = app.resync.read();
      loader ??= !resyncSeen && app.drawn === location.hash ? null : newSteps();
      const show = () => {
        if (seq !== renderSeq || !loader) return;
        // The start's steps are up already: the link prompts go above them.
        if (loader.el.isConnected) return void view.prepend(...safePrompts(route));
        clear(view);
        // The page drawn is gone: going back to it while this reads shows its own steps.
        app.drawn = null;
        view.append(...safePrompts(route), loader.el);
      };
      const wait = setTimeout(show, 150);
      try {
        content = loader ? await readSteps(loader, route, seq) : await pages[route.page](route, seq);
      } finally {
        clearTimeout(wait);
      }
    }
    // Built after the wait, so they name the node in use now.
    prompts = safePrompts(route);
  } catch (e) {
    content = [h('h1', {}, e?.name === 'VerifyError' ? 'Verification failed' : 'Something went wrong'), h('p', { class: 'warn' }, String(e?.message ?? e)),
      h('p', { class: 'muted' }, `${releaseText(release)}. Name it when you report this.`)];
    // Steps that were shown stay below the message, ending at the one that failed.
    // A superseded render's list is marked too, but not drawn: the view is the newer page's.
    if (loader?.el.isConnected) {
      loader.failActive(e?.name === 'VerifyError' ? 'did not verify' : 'stopped');
      loader.el.classList.add('stopped');
      if (seq === renderSeq) content.push(loader.el);
    }
    // A link's `node=` is the way off a node that fails: its prompt stays.
    if (app.ready && !app.error) prompts = safePrompts(route);
  } finally {
    loader?.freeze();
  }
  if (seq !== renderSeq) return; // a newer navigation won
  // Every page drawn lets go of the last address page's row observer; an address page
  // with rows to check installs its own right after (`verifyRows`, from a timeout).
  for (const o of rowObservers) o.disconnect();
  rowObservers.clear();
  app.drawn = location.hash;
  app.resync.drew(resyncSeen);
  clear(view);
  const notice = app.notice && h('p', { class: 'warn' }, app.notice, ' ',
    h('button', { onclick: () => { app.notice = null; notice.remove(); } }, 'Dismiss'));
  view.append(...(notice ? [notice] : []), ...prompts, ...content.filter(Boolean));
}

function onSearch(e) {
  e.preventDefault();
  const input = e.target.querySelector('input');
  const r = classifySearch(input.value);
  const msg = document.getElementById('search-msg');
  if (r.error) {
    msg.textContent = r.error;
    return;
  }
  msg.textContent = '';
  location.hash = href(r);
}

async function start() {
  // index.html's fallback for a page kept from an earlier release added `e2s-reload`; the
  // page loaded, so the address goes back to what the user opened.
  // The browser's cache may still hold the earlier release's index.html under the address
  // the user opened: it is read again past that cache, so the next visit likely gets this
  // one (a proxy in between may still answer with its own copy).
  if (reloaded) {
    const u = new URL(location.href);
    u.searchParams.delete('e2s-reload');
    history.replaceState(null, '', u.href);
    fetch(u.pathname + u.search, { cache: 'reload' })
      .then((r) => r.ok || console.warn(`index.html read again: HTTP ${r.status}`))
      .catch((e) => console.warn('index.html read again:', e));
  }
  showRelease();
  setupFeedback();
  try {
    app.config = parseConfig(document.getElementById('e2s-config').textContent);
    app.shippedLc1 = app.config.owners.lc1;
  } catch (e) {
    app.error = e;
    render();
    return;
  }
  document.getElementById('search').addEventListener('submit', onSearch);
  window.addEventListener('hashchange', render);
  // The start's own steps, shown at once in place of index.html's line; the first page
  // that reads carries them on (`render`).
  const boot = newSteps();
  const nodeStep = boot.add('Data node', 'choosing the Swarm node to read from');
  app.nodeStep = nodeStep;
  const verifier = boot.add('Verifier', 'the wasm module that checks every chunk, and this browser\'s stores');
  app.boot = boot;
  clear(view);
  view.append(boot.el);
  nodeStep.start();
  try {
    app.workerUrl = new URL('./worker.mjs', import.meta.url);
    app.worker = new Worker(app.workerUrl, { type: 'module' });
    app.worker.addEventListener('message', onWorkerMessage);
    app.worker.addEventListener('error', onWorkerError);
    app.worker.addEventListener('messageerror', onWorkerError);
    if (isFreedom(window.swarm)) serveFreedom(app.worker, window.swarm);
    const node = await chooseNode();
    if (node.kind === 'freedom') {
      const said = await freedomConnected(window.swarm);
      app.freedomConnected = said === true;
      app.freedomUnknown = said === null;
    }
    nodeStep.done(node.kind === 'freedom' ? 'Freedom Browser' : node.url);
    verifier.start();
    const r = await call('init', { config: app.config, node: node.kind === 'freedom' ? { ...node, connected: app.freedomConnected } : node, shared: sharedOrigin(location) });
    app.chain = r.chain;
    app.config = { ...app.config, ...r.config };
    app.catalog = r.catalog;
    app.node = { ...node, name: r.node.name };
    verifier.done();
    app.persistent = r.persistent;
    // A checkpoint set in the settings and kept in this browser.
    const kept = rememberedAnchor();
    if (kept) {
      const gen = await setAnchor(kept, 'remembered');
      // A kept checkpoint gone past the bound, or whose bootstrap no longer matches, leaves
      // the store, as a returning visit's stored state too old does (the plan, *The light
      // client*); one whose bootstrap this node did not return stays kept, and this visit
      // goes on from the shipped anchor (keep.mjs, `checkKept`). Beside the first render.
      ask('trust', {}).then(() => null, (e) => e)
        .then((e) => checkKept(kept, gen, e, {
          setAnchor,
          newest: () => app.anchorGen,
          store: { remove: () => storage()?.removeItem(anchorKey()) },
          shipped: app.config.anchor,
        }))
        .then((r) => {
          if (!r.notice) return;
          app.notice = r.notice;
          // A new anchor after the start (the shipped one): its sync shows its steps, also
          // where the first render drew an error page.
          app.resync.bump();
          render();
        })
        .catch((e) => console.error(e));
    }
    app.ready = true;
    // One finality record per epoch (6.4 minutes): the worker reads at most that often. The
    // page is drawn again only when the block changed, so a prompt or a message stays put;
    // while blocks1 does not reach the light client, every minute, for its progress (a check
    // of about 16 header records; while it lags, the head itself is searched once per epoch,
    // chain.mjs, `#held`).
    setInterval(async () => {
      if (parseRoute(location.hash).page !== 'home' || document.visibilityState !== 'visible') return;
      const t = await trusted().catch(() => null);
      if (t && shownKey(t) !== app.shown) render();
    }, 60_000);
  } catch (e) {
    if (e?.name === 'ReleaseGone' && releaseGone()) return;
    // Past the one reload the page names the current release, so a file missing there means
    // the node does not serve it in full, not that it is gone.
    app.error = e?.name === 'ReleaseGone'
      ? new Error('The explorer could not load all of its files. Reload the page; if it stays, this release may be incomplete on the node that serves it.')
      : e;
  }
  renderFooter();
  render();
}

start();
