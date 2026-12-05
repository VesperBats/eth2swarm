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
  anchor: null, // an anchor accepted from a link for this session
  dismissed: new Set(), // `node=` / `anchor=` values the user declined this session
  budgetLeft: 0,
  budgetTimer: null,
  ready: false,
  error: null,
};

const view = document.getElementById('view');
const footer = document.getElementById('node');

function call(op, args) {
  return new Promise((resolve, reject) => {
    const id = app.nextCall++;
    app.calls.set(id, { resolve, reject });
    app.worker.postMessage({ type: 'call', id, op, args });
  });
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

// The node to read from: the first candidate that answers (only the page's own node is
// probed; an explicit choice, Freedom and the gateway are used as they are).
async function chooseNode() {
  const freedom = isFreedom(window.swarm);
  for (const c of nodeCandidates({ chosen: app.chosen, freedom, location })) {
    if (c.kind === 'freedom') return c;
    if (!c.probe) return c;
    try {
      const r = await fetch(`${c.url}/health`, { signal: AbortSignal.timeout(5000) });
      if (r.ok) return c;
    } catch {
      // not a Bee API: try the next one
    }
  }
  throw new Error('no data node');
}

async function useNode() {
  const c = await chooseNode();
  const { name } = await call('setNode', { node: c });
  app.node = { ...c, name };
  renderFooter();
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
  if (parsed && !app.dismissed.has(`node=${route.node}`) && parsed.url !== app.chosen && parsed.url !== app.node?.url) {
    if (parsed.error) {
      out.push(h('div', { class: 'prompt' }, `The link names a data node that is not usable: ${parsed.error}`));
    } else if (isFreedom(window.swarm) && isLoopback(parsed.url)) {
      out.push(h('div', { class: 'prompt' }, `The link names a node on this machine (${parsed.url}); Freedom Browser's pages cannot reach it, so the explorer keeps reading through Freedom's own node.`));
    } else {
      const blocked = mixedContent(location.protocol, parsed.url);
      out.push(
        h('div', { class: 'prompt' },
          h('p', {}, 'This link asks the explorer to read from ', h('code', {}, parsed.url), ' instead of ',
            h('code', {}, app.node?.name ?? '…'), '. That node would see every lookup of this session and could withhold records.'),
          blocked ? h('p', { class: 'warn' }, blocked) : null,
          h('button', { disabled: blocked ? true : null, onclick: guarded(async () => { app.chosen = parsed.url; await useNode(); render(); }) }, 'Use it for this session'),
          ' ',
          h('button', { onclick: () => { app.dismissed.add(`node=${route.node}`); render(); } }, 'Ignore'),
        ),
      );
    }
  }
  if (route.anchorError) out.push(h('div', { class: 'prompt' }, route.anchorError));
  else if (route.anchor && !app.dismissed.has(`anchor=${route.anchor.period}:${route.anchor.root}`) && app.anchor?.root !== route.anchor.root) {
    const a = route.anchor;
    out.push(
      h('div', { class: 'prompt' },
        h('p', {}, `This link names a checkpoint for period ${a.period}: `, h('code', {}, a.root), '. The explorer holds ',
          h('code', {}, `${app.config.anchor.period}:${app.config.anchor.root}`), '. Use it only if a source you trust gave you that root.'),
        h('button', { onclick: () => { app.anchor = a; render(); } }, 'Use it for this session'),
        ' ',
        h('button', { onclick: () => { app.dismissed.add(`anchor=${a.period}:${a.root}`); render(); } }, 'Ignore'),
      ),
    );
  }
  return out;
}

// ---- Pages ----

const pages = {
  async home() {
    const t = await call('clock');
    return [
      h('h1', {}, 'Newest blocks'),
      h('p', {}, `Chain ${app.chain.chainId}, slot ${t.slot}, epoch ${t.epoch}, period ${t.period} by this browser's clock.`),
      h('p', { class: 'todo' }, 'The light client and the block list come in the next parts of M8.'),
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
    const input = h('input', { type: 'url', placeholder: 'https://…', value: app.chosen ?? '', size: 40 });
    const msg = h('p', { class: 'warn' });
    const choose = guarded(async (text) => {
      const p = parseNodeUrl(text);
      if (p.error) return void (msg.textContent = p.error);
      const blocked = mixedContent(location.protocol, p.url);
      if (blocked) return void (msg.textContent = blocked);
      app.chosen = p.url;
      await useNode();
      render();
    }, msg);
    const freedom = isFreedom(window.swarm);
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
        : null,
    ];
  },
  notfound(r) {
    return [h('h1', {}, 'Not found'), h('p', {}, r.error ?? 'No such page.'), h('p', {}, h('a', { href: '#/' }, 'Newest blocks'))];
  },
};

let renderSeq = 0;
async function render() {
  const seq = ++renderSeq;
  const route = parseRoute(location.hash);
  let content;
  let prompts = [];
  try {
    if (app.error) throw app.error;
    if (!app.ready) return; // start() renders once the worker is up
    prompts = linkPrompts(route);
    if (route.error) content = pages.notfound(route);
    else content = await pages[route.page](route);
  } catch (e) {
    content = [h('h1', {}, 'Something went wrong'), h('p', { class: 'warn' }, String(e?.message ?? e))];
  }
  if (seq !== renderSeq) return; // a newer navigation won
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
  app.worker = new Worker(new URL('./worker.mjs', import.meta.url), { type: 'module' });
  app.worker.addEventListener('message', onWorkerMessage);
  if (isFreedom(window.swarm)) serveFreedom(app.worker, window.swarm);
  try {
    const node = await chooseNode();
    const r = await call('init', { config: app.config, node });
    app.chain = r.chain;
    app.node = { ...node, name: r.node.name };
    app.ready = true;
  } catch (e) {
    app.error = e;
  }
  renderFooter();
  render();
}

start();
