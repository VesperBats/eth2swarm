// The page's main thread (docs/explorer-app-plan.md, *Code layout in the browser*):
// routing, rendering, the settings panel, the data-node choice and, in Freedom Browser,
// the `window.swarm` transport the worker's reads go through. It shows only what the
// worker verified, but for the upload progress of a page that waits, marked unverified.

import { parseConfig } from './config.mjs';
import { parseRoute, href, classifySearch } from './routes.mjs';
import { nodeCandidates, parseNodeUrl, mixedContent, sharedOrigin, isLoopback, LOCAL_NODE } from './node.mjs';
import { isFreedom, serveFreedom } from './freedom.mjs';
import { h, clear } from './dom.mjs';
import { age, count, eth, gwei, progressText, short } from './format.mjs';

const app = {
  config: null,
  worker: null,
  calls: new Map(),
  nextCall: 1,
  chain: null,
  node: null, // {kind, url?, why, name}
  chosen: null, // a node chosen for this session (settings, or an accepted `node=`)
  freedomOff: null, // why Freedom's node refused reads (Identity & Wallet off, node stopped, origin refused)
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
 * its node stopped; `4100`: this page's origin may not use it), the app moves to the next
 * data node once and says why in the footer.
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
    else c.reject(Object.assign(new Error(m.error.message), { name: m.error.name, progress: m.error.progress ?? null }));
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
  footer.append('Data from ', h('strong', {}, app.node.name), ` (${app.node.why}). Every value shown is verified in this browser, except the upload progress marked as a guess.`);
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
      out.push(h('div', { class: 'prompt' }, `The link names a node on this machine (${parsed.url}); Freedom Browser's pages cannot reach it${app.freedomOff ? '' : ", so the explorer keeps reading through Freedom's own node"}. `,
        h('button', { onclick: () => { app.dismissed.add(`node=${route.node}`); render(); } }, 'Ignore')));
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

/** Asks the worker (`ask`: a refusing Freedom node is left once); refusals explained for the page. */
async function askx(op, args) {
  try {
    return await ask(op, args);
  } catch (e) {
    throw explain(e);
  }
}

/** The light client's newest finalized block. */
const trusted = () => askx('trust');

// What the page says for the readers' refusals (docs/wasm-readers.md, *Errors*).
function explain(e) {
  const out = (msg) => Object.assign(new Error(msg), { name: e.name, progress: e.progress ?? null });
  if (e.name === 'NotPublished') return out('This release names no lc1 owner yet, so there is no light client to start: the datasets are not published.');
  if (e.name === 'Stale') return out(`${e.message}. Open a link with anchor=<period>:<root> from a source you trust, or a newer release of the explorer.`);
  if (e.name === 'Missing') return out(`Not published on Swarm (yet): ${e.message}. Try again later.`);
  if (e.name === 'OutOfWindow') return out(`Outside this explorer's window: ${e.message}.`);
  if (e.name === 'VerifyError') return out(`The data node served something that does not verify, so nothing is shown: ${e.message}.`);
  return e;
}

const addrLink = (a) => (a ? h('a', { href: href({ page: 'address', address: a.toLowerCase(), roles: 'tx', before: null }) }, h('code', {}, a)) : '—');
const blockLink = (n) => h('a', { href: href({ page: 'block', number: n }) }, count(n));

function lightClientLine(t) {
  const s = t.state;
  const at = app.chain.genesisTime + s.finalizedSlot * app.chain.secondsPerSlot;
  return [
    h('p', { class: 'muted' }, 'Finalized by the light client: ',
      // A Gloas light-client header carries the execution block's hash, not its number.
      s.blockNumber === null ? h('code', {}, short(s.blockHash)) : blockLink(s.blockNumber),
      `, ${age(at)}. `,
      t.from === 'saved' ? 'Resumed from the state kept in this browser.' : `Synced from the anchor of period ${(app.anchor ?? app.config.anchor).period}.`),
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
const shownKey = (t) => `${t.epoch}:${t.state.finalizedSlot}:${t.refreshError?.message ?? ''}`;

function table(head, rows) {
  return h('table', {}, h('thead', {}, h('tr', {}, head.map((x) => h('th', {}, x)))), h('tbody', {}, rows));
}

function fields(pairs) {
  return h('dl', {}, pairs.filter(Boolean).flatMap(([k, v]) => [h('dt', {}, k), h('dd', {}, v)]));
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
      if (e.progress || e.name === 'Missing') app.shown = null;
      return [...out, h('p', { class: 'warn' }, e.message), ...progressText(e.progress).map((s) => h('p', { class: 'guess' }, s))];
    }
    if (r.behind && !r.ended) out.push(h('p', { class: 'warn' }, 'blocks1 is behind the light client: these are the newest blocks it has published.'));
    if (r.ended) out.push(h('p', { class: 'warn' }, "This explorer's window has ended: the last block is its final one."));
    out.push(table(['Block', 'Hash', 'Age', 'Gas used', 'Base fee', 'Fee recipient'],
      r.headers.map((x) => h('tr', {},
        h('td', {}, blockLink(x.number)), h('td', {}, h('code', {}, short(x.hash))), h('td', {}, age(x.timestamp)),
        h('td', {}, count(x.gasUsed)), h('td', {}, x.baseFeePerGas === null ? '—' : gwei(x.baseFeePerGas)), h('td', {}, addrLink(x.beneficiary)))),
    ));
    return out;
  },

  async block(r) {
    const b = await askx('block', { number: r.number });
    const x = b.header;
    const nav = h('p', {},
      x.number > b.firstBlock ? h('a', { href: href({ page: 'block', number: x.number - 1 }) }, '← previous') : "the window's first block", ' ',
      // `newest` is null when no head is held (a node change): next is offered.
      b.newest === null || x.number < b.newest ? h('a', { href: href({ page: 'block', number: x.number + 1 }) }, 'next →') : 'the newest verified block');
    return [
      h('h1', {}, `Block ${count(x.number)}`),
      nav,
      fields([
        ['Hash', h('code', {}, x.hash)],
        ['Parent', x.number > b.firstBlock ? h('a', { href: href({ page: 'block', number: x.number - 1 }) }, h('code', {}, x.parentHash)) : h('code', {}, x.parentHash)],
        ['Time', `${new Date(x.timestamp * 1000).toISOString()} (${age(x.timestamp)})`],
        ['Fee recipient', addrLink(x.beneficiary)],
        ['Gas used', `${count(x.gasUsed)} of ${count(x.gasLimit)}`],
        x.baseFeePerGas !== null && ['Base fee', gwei(x.baseFeePerGas)],
        x.blobGasUsed !== null && ['Blob gas used', count(x.blobGasUsed)],
        ['Transactions', count(b.transactions.length)],
        ['Withdrawals', count(b.withdrawals.length)],
        ['State root', h('code', {}, x.stateRoot)],
        ['Verified', x.by === 'period' ? "through its period's record and the light client's historical summaries" : 'by its parent hashes down from the finalized block'],
      ]),
      h('h2', {}, 'Transactions'),
      b.transactions.length
        ? table(['#', 'Hash', 'From', 'To', 'Value', 'Status'],
          b.transactions.map((t) => h('tr', {},
            h('td', {}, String(t.index)),
            h('td', {}, h('a', { href: href({ page: 'tx', hash: t.hash, hint: { block: x.number, index: t.index } }) }, h('code', {}, short(t.hash)))),
            h('td', {}, addrLink(t.from)),
            h('td', {}, t.to ? addrLink(t.to) : ['created ', addrLink(t.contractAddress)]),
            h('td', {}, eth(t.value)),
            h('td', { class: t.status ? null : 'warn' }, t.status ? 'success' : 'failed'))))
        : h('p', {}, 'None.'),
    ];
  },

  async tx(r) {
    const a = await askx('tx', { hash: r.hash, hint: r.hint });
    const out = [h('h1', {}, 'Transaction'), h('p', {}, h('code', {}, r.hash))];
    if (a.hintWrong) out.push(h('p', { class: 'warn' }, 'The link named a block and position that do not hold this transaction; it was looked up by its hash instead.'));
    const window = a.window ? `blocks ${count(a.window.firstBlock)} to ${count(a.window.lastBlock)}` : '';
    if (a.missing) {
      out.push(h('p', {}, `Not in this explorer's window (${window}). The index cannot prove a transaction is absent, and it lags the newest blocks by up to about 13 minutes.`));
      return out;
    }
    const places = (cs) => cs.map((c) => `block ${count(c.block)}, position ${c.position}`).join('; ');
    if (a.unverified || a.outside) {
      if (a.unverified.length) {
        out.push(h('p', {}, `The index names it in a block newer than the light client has verified yet: ${places(a.unverified)}. Try again in a few minutes.`));
      }
      if (a.outside.length) {
        out.push(h('p', {}, `The index names it in a block below this explorer's window (${window}), which it cannot verify: ${places(a.outside)}.`));
      }
      return out;
    }
    const t = a.tx;
    const x = a.header;
    out.push(fields([
      ['Status', t.status ? 'success' : h('span', { class: 'warn' }, 'failed')],
      ['Block', [blockLink(x.number), `, position ${t.index}, ${age(x.timestamp)}`]],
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
          h('td', {}, u.authority ? addrLink(u.authority) : 'invalid signature (skipped by the chain)'), h('td', {}, addrLink(u.address)), h('td', {}, String(u.nonce))))));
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
          : "In Freedom Browser the explorer reads through the browser's own node; a local node is not reachable from its pages.")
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
    app.error = e;
  }
  renderFooter();
  render();
}

start();
