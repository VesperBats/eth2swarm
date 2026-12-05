// The page's main thread (docs/explorer-app-plan.md, *Code layout in the browser*):
// routing, rendering, the settings panel, the data-node choice and, in Freedom Browser,
// the `window.swarm` transport the worker's reads go through. It shows only what the
// worker verified.

import { parseConfig } from './config.mjs';
import { parseRoute, href, classifySearch } from './routes.mjs';
import { nodeCandidates, parseNodeUrl, mixedContent, sharedOrigin, isLoopback, LOCAL_NODE } from './node.mjs';
import { isFreedom, serveFreedom } from './freedom.mjs';
import { h, clear } from './dom.mjs';

const app = {
  config: null,
  worker: null,
  calls: new Map(),
  nextCall: 1,
  chain: null,
  node: null, // {kind, url?, why, name}
  chosen: null, // a node chosen for this session (settings, or an accepted `node=`)
  freedomOff: false, // Freedom's node refused reads (Identity & Wallet off, node stopped)
  fallback: null, // the one switch away from Freedom's node, shared by concurrent pages
  nodeSeq: 0, // the newest node switch: an older one that ends later is not applied
  anchor: null, // an anchor accepted from a link for this session
  dismissed: new Set(), // `node=` / `anchor=` values the user declined this session
  persistent: false,
  shown: null, // shownKey of the light client's answer on the home page
  drawn: null, // the route the view shows (a redraw of it keeps it up while it reads)
  budgetLeft: 0,
  budgetTimer: null,
  ready: false,
  error: null,
};

const view = document.getElementById('view');
const footer = document.getElementById('node');

function call(op, args) {
  return new Promise((resolve, reject) => {
    if (app.error) return reject(app.error);
    const id = app.nextCall++;
    app.calls.set(id, { resolve, reject });
    app.worker.postMessage({ type: 'call', id, op, args });
  });
}

// Before `init` answered, an error means the worker did not load (a module missing or
// served with the wrong type, no module workers): every call fails, and the page says
// why. Later it is an uncaught exception in the worker, which stays usable: logged only.
function onWorkerError(event) {
  event.preventDefault?.();
  if (app.ready) {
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
 * its node stopped), the app moves to the next data node once and says so in the footer.
 */
async function ask(op, args) {
  try {
    return await call(op, args);
  } catch (e) {
    if (e.name !== 'Unavailable' || app.node?.kind !== 'freedom') throw e;
    app.fallback ??= (async () => {
      app.freedomOff = true;
      if (await useNode()) {
        app.node.why += "; Freedom's node is not available (Settings → Advanced → Enable Identity & Wallet reads through it)";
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
    else c.reject(Object.assign(new Error(m.error.message), { name: m.error.name }));
  } else if (m?.type === 'event' && m.name === 'budget') {
    app.budgetLeft = m.msLeft;
    clearTimeout(app.budgetTimer);
    app.budgetTimer = setTimeout(() => {
      app.budgetLeft = 0;
      renderFooter();
    }, m.msLeft);
    renderFooter();
  }
}

// The node to read from: the first candidate that answers. The page's own node is probed
// here; an explicit choice was probed when it was made (`chooseExplicit`); Freedom and the
// gateway are used as they are, Freedom until it refuses (`ask`).
async function chooseNode() {
  const freedom = isFreedom(window.swarm) && !app.freedomOff;
  for (const c of nodeCandidates({ chosen: app.chosen, freedom, location })) {
    if (c.kind === 'freedom') return c;
    if (!c.probe || (await answers(c.url))) return c;
  }
  throw new Error('no data node');
}

/** Switches to the node `chooseNode` picks; false if a later switch won meanwhile. */
async function useNode() {
  const seq = ++app.nodeSeq;
  const c = await chooseNode();
  if (seq !== app.nodeSeq) return false;
  const { name } = await call('setNode', { node: c });
  if (seq !== app.nodeSeq) return false;
  app.node = { ...c, name };
  // A spent Freedom window is no longer this page's concern on another node.
  app.budgetLeft = 0;
  clearTimeout(app.budgetTimer);
  renderFooter();
  return true;
}

/** Switches to a node the user chose (settings, or a link they accepted), once it answers. */
async function chooseExplicit(url) {
  if (!(await answers(url))) {
    throw new Error(`${url} does not answer as a Bee API (GET /health). A node of your own needs --cors-allowed-origins=${location.origin}.`);
  }
  app.chosen = url;
  await useNode();
  render();
}

// An action from a button or form: a failure is shown in `where` (or the view), never lost.
function guarded(fn, where) {
  return async (...args) => {
    try {
      await fn(...args);
    } catch (e) {
      const msg = `That did not work: ${e?.message ?? e}`;
      if (where) where.textContent = msg;
      else view.prepend(h('p', { class: 'warn' }, msg));
    }
  };
}

function renderFooter() {
  clear(footer);
  if (!app.node) {
    footer.append('Connecting…');
    return;
  }
  footer.append('Data from ', h('strong', {}, app.node.name), ` (${app.node.why}). Every value shown is verified in this browser.`);
  if (app.budgetLeft > 0) {
    footer.append(h('div', { class: 'warn' }, `Freedom's read budget for this minute is spent: reads continue in ${Math.ceil(app.budgetLeft / 1000)} s.`));
  }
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
      out.push(h('div', { class: 'prompt' }, `The link names a node on this machine (${parsed.url}); Freedom Browser's pages cannot reach it, so the explorer keeps reading through Freedom's own node.`));
    } else {
      const blocked = mixedContent(location.protocol, parsed.url);
      out.push(
        h('div', { class: 'prompt' },
          h('p', {}, 'This link asks the explorer to read from ', h('code', {}, parsed.url), ' instead of ',
            h('code', {}, app.node?.name ?? '…'), '. That node would see every lookup of this session and could withhold records.'),
          blocked ? h('p', { class: 'warn' }, blocked) : null,
          h('button', { disabled: blocked ? true : null, onclick: guarded(() => chooseExplicit(parsed.url)) }, 'Use it for this session'),
          ' ',
          h('button', { onclick: () => { app.dismissed.add(`node=${route.node}`); render(); } }, 'Ignore'),
        ),
      );
    }
  }
  // The anchor in use: one accepted this session, else the shipped one.
  const held = app.anchor ?? app.config.anchor;
  const same = (a) => a.period === held.period && a.root === held.root;
  if (route.anchorError) out.push(h('div', { class: 'prompt' }, route.anchorError));
  else if (route.anchor && !app.dismissed.has(`anchor=${route.anchor.period}:${route.anchor.root}`) && !same(route.anchor)) {
    const a = route.anchor;
    out.push(
      h('div', { class: 'prompt' },
        h('p', {}, `This link names a checkpoint for period ${a.period}: `, h('code', {}, a.root), '. The explorer holds ',
          h('code', {}, `${held.period}:${held.root}`), '. Use it only if a source you trust gave you that root.'),
        h('button', { onclick: guarded(async () => { await call('setAnchor', { anchor: a }); app.anchor = a; render(); }) }, 'Use it for this session'),
        ' ',
        h('button', { onclick: () => { app.dismissed.add(`anchor=${a.period}:${a.root}`); render(); } }, 'Ignore'),
      ),
    );
  }
  return out;
}

// ---- Pages ----

/** "3 min ago" for a unix time. */
function age(unix) {
  const s = Math.max(0, Math.round(Date.now() / 1000 - unix));
  if (s < 90) return `${s} s ago`;
  if (s < 5400) return `${Math.round(s / 60)} min ago`;
  if (s < 172800) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} days ago`;
}

/** The light client's newest finalized block (through `ask`, so a refusing Freedom node is left once). */
async function trusted() {
  try {
    return await ask('trust');
  } catch (e) {
    throw explain(e);
  }
}

// What the page says for the light client's refusals.
function explain(e) {
  if (e.name === 'NotPublished') return new Error('This release names no lc1 owner yet, so there is no light client to start: the datasets are not published.');
  if (e.name === 'Stale') return new Error(`${e.message}. Open a link with anchor=<period>:<root> from a source you trust, or a newer release of the explorer.`);
  if (e.name === 'Missing') return new Error(`A light-client record is not on Swarm (yet): ${e.message}.`);
  return e;
}

// What the home page shows: drawn again only when it changes.
const shownKey = (t) => `${t.epoch}:${t.state.finalizedSlot}:${t.refreshError?.message ?? ''}`;

const pages = {
  async home() {
    const t = await trusted();
    app.shown = shownKey(t);
    const s = t.state;
    const at = app.chain.genesisTime + s.finalizedSlot * app.chain.secondsPerSlot;
    return [
      h('h1', {}, 'Newest blocks'),
      h('p', {}, 'Newest finalized block: ',
        // A Gloas light-client header carries the execution block's hash, not its number.
        s.blockNumber === null
          ? 'number not in this (Gloas) light-client header'
          : h('a', { href: href({ page: 'block', number: s.blockNumber }) }, `${s.blockNumber}`),
        ', ', h('code', {}, s.blockHash), `, slot ${s.finalizedSlot}, ${age(at)}.`),
      t.refreshError
        ? h('p', { class: 'warn' }, `Could not refresh: ${explain(Object.assign(new Error(t.refreshError.message), { name: t.refreshError.name })).message} `,
          `This is the block verified an epoch or more ago; the explorer tries again ${t.refreshError.name === 'Stale' ? 'in the next epoch' : 'within a minute'}.`)
        : null,
      t.behind
        ? h('p', { class: 'warn' }, 'No finality record of the last 8 epochs verified: the publisher is behind, or finality has stalled. This is the newest block the light client could verify.')
        : null,
      h('p', { class: 'muted' }, t.from === 'saved' ? 'Light client resumed from the state kept in this browser.' : `Light client synced from the anchor of period ${(app.anchor ?? app.config.anchor).period}.`),
      h('p', { class: 'todo' }, 'The block list comes with the blocks1 reader.'),
    ];
  },
  block(r) {
    return [h('h1', {}, `Block ${r.number}`), h('p', { class: 'todo' }, 'The block page comes with the blocks1 reader.')];
  },
  tx(r) {
    return [
      h('h1', {}, 'Transaction'),
      h('p', {}, h('code', {}, r.hash)),
      r.hint ? h('p', {}, 'In ', h('a', { href: href({ page: 'block', number: r.hint.block }) }, `block ${r.hint.block}`), `, position ${r.hint.index} (to be checked).`) : null,
      h('p', { class: 'todo' }, 'The transaction page comes with the blocks1 and tx1 readers.'),
    ];
  },
  address(r) {
    return [h('h1', {}, 'Address'), h('p', {}, h('code', {}, r.address)), h('p', { class: 'todo' }, 'The address page comes with the addr1 reader.')];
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
      if (freedom && isLoopback(p.url)) return void (msg.textContent = "Freedom Browser's pages cannot reach a node on this machine; the explorer reads through Freedom's own node.");
      await chooseExplicit(p.url);
    }, msg);
    return [
      h('h1', {}, 'Settings'),
      h('h2', {}, 'Data node'),
      h('p', {}, 'Reading from ', h('strong', {}, app.node?.name ?? '…'), ` (${app.node?.why ?? ''}).`),
      h('p', {}, 'Every chunk is verified here, so no node is trusted for data; the node does see which blocks, transactions and addresses you look up.'),
      h('form', { onsubmit: (e) => { e.preventDefault(); choose(input.value); } }, input, ' ', h('button', {}, 'Use this node')),
      freedom
        ? h('p', {}, "In Freedom Browser the explorer reads through the browser's own node; a local node is not reachable from its pages.")
        : h('p', {}, h('button', { onclick: () => choose(LOCAL_NODE) }, `Use my local node (${LOCAL_NODE})`),
          ' Your browser may ask whether this page may reach your local network. The node needs ',
          h('code', {}, `--cors-allowed-origins=${location.origin}`), '.'),
      app.chosen ? h('p', {}, h('button', { onclick: guarded(async () => { app.chosen = null; await useNode(); render(); }, msg) }, 'Back to the default node')) : null,
      msg,
      h('p', {}, 'A choice made here holds for this session.'),
      h('h2', {}, 'Trust anchor'),
      h('p', {}, `Period ${(app.anchor ?? app.config.anchor).period}, root `, h('code', {}, (app.anchor ?? app.config.anchor).root),
        app.anchor ? ' (from a link, this session only).' : ' (shipped with this release).'),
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
    ];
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

let renderSeq = 0;
async function render() {
  const seq = ++renderSeq;
  const route = parseRoute(location.hash);
  let content;
  let prompts = [];
  try {
    if (app.error) throw app.error;
    if (!app.ready) return; // start() renders once the worker is up
    if (route.error) content = pages.notfound(route);
    else {
      // A page that reads (the light client first) may take a while: after a moment the
      // link prompts and a line saying so are shown, unless this redraws the same page.
      const wait = app.drawn === location.hash ? null : setTimeout(() => {
        if (seq !== renderSeq) return;
        clear(view);
        view.append(...safePrompts(route), h('p', { class: 'muted' }, 'Reading and verifying…'));
      }, 150);
      try {
        content = await pages[route.page](route);
      } finally {
        clearTimeout(wait);
      }
    }
    // Built after the wait, so they name the node in use now.
    prompts = safePrompts(route);
  } catch (e) {
    content = [h('h1', {}, 'Something went wrong'), h('p', { class: 'warn' }, String(e?.message ?? e))];
    // A link's `node=` is the way off a node that fails: its prompt stays.
    if (app.ready && !app.error) prompts = safePrompts(route);
  }
  if (seq !== renderSeq) return; // a newer navigation won
  app.drawn = location.hash;
  clear(view);
  view.append(...prompts, ...content.filter(Boolean));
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
  try {
    app.config = parseConfig(document.getElementById('e2s-config').textContent);
  } catch (e) {
    app.error = e;
    render();
    return;
  }
  document.getElementById('search').addEventListener('submit', onSearch);
  window.addEventListener('hashchange', render);
  try {
    app.worker = new Worker(new URL('./worker.mjs', import.meta.url), { type: 'module' });
    app.worker.addEventListener('message', onWorkerMessage);
    app.worker.addEventListener('error', onWorkerError);
    app.worker.addEventListener('messageerror', onWorkerError);
    if (isFreedom(window.swarm)) serveFreedom(app.worker, window.swarm);
    const node = await chooseNode();
    const r = await call('init', { config: app.config, node, shared: sharedOrigin(location) });
    app.chain = r.chain;
    app.node = { ...node, name: r.node.name };
    app.persistent = r.persistent;
    app.ready = true;
    // One finality record per epoch (6.4 minutes): the worker reads at most that often. The
    // page is drawn again only when the block changed, so a prompt or a message stays put.
    setInterval(async () => {
      if (parseRoute(location.hash).page !== 'home' || document.visibilityState !== 'visible') return;
      const t = await trusted().catch(() => null);
      if (t && shownKey(t) !== app.shown) render();
    }, 60_000);
  } catch (e) {
    app.error = e;
  }
  renderFooter();
  render();
}

start();
