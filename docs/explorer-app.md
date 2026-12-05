# The explorer web app (M8)

Status: **M8a part 1 built** (2026-12-05): the shell, hash routes, the worker with its
read queue, and the data-node choice. The pages show no chain data yet. The design is
[explorer-app-plan.md](explorer-app-plan.md); the wasm module it runs is
[wasm-verifier.md](wasm-verifier.md).

## Parts

Part PRs into `feature/explorer-week`:

1. **Shell and reads** (this): `explorer/index.html` with the trust config, hash routes,
   the page layout, the worker and its read queue, the HTTP and Freedom Browser
   transports, and the choice of data node.
2. **Trust anchor:** the worker syncs the light client from the anchor
   (`crates/wasm/js/lc1.mjs`), keeps its state in IndexedDB on an origin of its own,
   polls one finality record per epoch and shows the newest finalized block.
3. **Home, block and transaction pages** on M7b's blocks1 and tx1 readers.
4. **Address page and settings:** addr1 rows verified in the background, the saved node
   setting and the paste-a-checkpoint dialog.

Uploading the site and the ENS contenthash (M8c) come with M9.

## Files

| File | What |
|---|---|
| `explorer/index.html`, `style.css` | The page and the trust config (`<script id="e2s-config">`). |
| `explorer/src/main.mjs` | Main thread: routing, rendering, settings, the data-node choice, Freedom's `window.swarm` bridge. |
| `explorer/src/worker.mjs` | The worker: the wasm module, the read queue, every read. The page gets verified values only. |
| `explorer/src/routes.mjs` | Parses and builds hash routes, classifies the search box. |
| `explorer/src/node.mjs` | Which data node to try, in the plan's order; URL and mixed-content checks. |
| `explorer/src/queue.mjs` | The read queue: 16 in flight, answers capped while they stream, 64 MiB reserved at most, Freedom's per-minute budget. |
| `explorer/src/transport.mjs` | Sources over a Bee API (`/chunks`, `/bytes`) and over Freedom's read methods, both shaped as `lc1.mjs` reads. |
| `explorer/src/freedom.mjs` | Passes the worker's Freedom reads to the main thread, which alone has `window.swarm`. |
| `explorer/src/config.mjs` | Checks the trust config's shape. |
| `explorer/src/dom.mjs` | A DOM builder that only ever adds text as text. |
| `explorer/build.sh` | Assembles the site, with `crates/wasm/js` and the module, into one directory. |

No bundler and no npm packages: the site is the modules as written, loaded with relative
URLs, so every entry point of the plan (*Entry points*) loads them. Freedom's reads are
rebuilt into what `/chunks` and `/bytes` return (a SOC's `identifier ‖ signature ‖ span ‖
payload`), so the wasm module checks them exactly as it checks a Bee node's.

## Building and running

```bash
cargo build --locked -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
explorer/build.sh                       # into target/explorer
python3 -m http.server -d target/explorer 8080
node --test explorer/test/*.test.mjs    # the pure modules, no wasm needed
```

Open `http://localhost:8080/`. `file:` does not work: browsers refuse module workers
there. CI's *Wasm module* job runs the tests and the build script.
