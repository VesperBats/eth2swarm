# Wasp: a fake Bee node

bee-factory cannot hold a full index of some 200 million chunks. Wasp (`ethswarm wasp`) is a
stand-in for a Bee node: it speaks the part of Bee 2.8.3's HTTP API that eth2swarm uses, with
Bee's status codes and error bodies, and keeps the chunks in plain files on disk. There is no
network, no chain and no erasure coding behind it: one process, one directory.

```bash
ethswarm wasp --data /srv/wasp                       # listens on 127.0.0.1:1833
ethswarm --bee http://127.0.0.1:1833 import ...      # or any other command
```

The default port, 1833, is outside Bee's (1633 and up) and the patched bee-factory's (1733 and
up): on the nuc the unpatched ports belong to the mainnet Bee, so a URL meant for Wasp should
never be one of theirs.

It is a test double. It checks what Bee checks on upload (chunk addresses, SOC signatures,
batches), so a client that works against it sends what Bee takes, but it cannot show that a
client works against Bee: the end-to-end test against bee-factory
(`scripts/e2e-bee-factory.sh`) stays the check for that. Wasp reuses eth2swarm's own BMT,
chunker and SOC code (`crates/verify`, re-exported by `src/swarm/`), which the browser's wasm
reader uses too, so a bug there would show on every side; it is bee-factory that tests those.

## Reads for everyone, writes for you

Wasp has no authentication of its own beyond these options. A Wasp reachable from outside takes
uploads and hands out batches to anyone, unless:

```bash
(umask 077; openssl rand -hex 32 > wasp.token)   # the uploader needs the same token
WASP_WRITE_TOKEN=$(cat wasp.token) \
  ethswarm wasp --data /srv/wasp --tailscale --read-listen 0.0.0.0:1834
ETH2SWARM_BEE_TOKEN=$(cat wasp.token) ethswarm --bee http://<tailnet name>:1833 addr-upload ...
```

- `--tailscale` binds the full API (`--listen`'s port, 1833) to this machine's Tailscale IPv4
  address only. It refuses a `--listen` address other than `127.0.0.1`, which it would replace.
- `--read-listen 0.0.0.0:1834` adds a listener on every address that serves only `GET`/`HEAD` on
  chunks, SOCs, bytes, `/bzz`, stamps and the status endpoints. A write path there answers `404`, another
  method on a read path `405`. It needs its own port when it covers `--listen`'s address, or Wasp refuses to start.
- `--write-token` (or `WASP_WRITE_TOKEN`) makes every request but a `GET` or `HEAD` on `--listen`
  carry `Authorization: Bearer <token>`, or get `401`. ethswarm sends it with `--bee-token` (or
  `ETH2SWARM_BEE_TOKEN`). Both ends drop surrounding whitespace. Wasp refuses a blank token at start; ethswarm warns and sends none. Plain HTTP: on the tailnet the transport is WireGuard; elsewhere put TLS
  in front.
- `--min-free-percent 10` (the default) refuses writes with `507` while less than 10 % of the data
  directory's file system is free (checked at most once a second), and also while the free space cannot be read ("cannot read
  the free disk space"). Reads go on. `0` turns it
  off.

Publishers cannot be told apart otherwise: only SOCs carry an owner; the content-addressed
chunks and files they point to are unsigned.

## What it serves

| Endpoint | As Bee | Notes |
|---|---|---|
| `POST /chunks` | yes | `span ‖ payload`; a body longer than one chunk is taken as a SOC in wire form, as Bee does |
| `GET`, `HEAD /chunks/{address}` | partly | a SOC comes back in wire form, `id ‖ sig ‖ span ‖ payload`; a missing chunk is `404 chunk not found`, where Bee 2.8.3 answers a `GET` with `500 read chunk failed` (below) |
| `POST /soc/{owner}/{id}?sig=` | yes | the signature must recover to the owner (`401 invalid chunk`) |
| `GET /soc/{owner}/{id}` | yes | the payload, with `Swarm-Soc-Signature`; a missing one is a `404` (Bee's answer for a missing SOC was not measured) |
| `POST /bytes` | partly | always the plain chunk tree: `Swarm-Redundancy-Level` is ignored (Bee erasure-codes unless it is 0), encryption is refused |
| `GET`, `HEAD /bytes/{reference}` | partly | the whole file, no `Range`; an erasure-coded one (as `bzz-copy` brings from Bee's `/bzz`) from its data chunks |
| `GET`, `HEAD /bzz/{reference}/{path}` | partly | Mantaray 0.2 manifests and sequence feeds (below); the whole file, no `Range`; no ENS names |
| `GET /stamps`, `/stamps/{id}`, `/stamps/{id}/buckets` | yes | |
| `POST /stamps/{amount}/{depth}?label=` | yes | free; `immutable` header (default true) |
| `PATCH /stamps/dilute/{id}/{depth}` | partly | free; `202`, the counts and the amount kept, the TTL divided by `2^(depth - old depth)`; a mutable batch is refused (below) |
| `GET /chainstate`, `/wallet`, `/health`, `/readiness`, `/node`, `/status` | yes | fixed values; `/wallet` reports `--chain-id`, `/readiness` is `503` during a stop |

**A missing chunk.** Bee 2.8.3 answers a `GET` for a chunk it does not have with `500 {"code":500,"message":"read chunk failed"}`, the
answer it also gives for one it failed to retrieve; Wasp, whose store is local, answers `404`. The reads
that tell a miss from a failure take both as a miss (`Bee::get_chunk_if_any` in `src/swarm/bee.rs`, the
explorer's `explorer/src/transport.mjs`), so a run against Wasp does not exercise the `500` path: the
tests that do serve Bee's answer themselves (`src/swarm/bee.rs`, `src/lc1/read.rs`).

Anything else answers `404 {"code":404,"message":"Not Found"}` and logs a warning
(`not served by wasp: …`), so a client that needs more shows up in the log. Not served: uploads to `bzz`, `/feeds`, tags, pins, stewardship, pss, ACT, top-ups, the chequebook
and the peers. `Swarm-Tag`, `Swarm-Pin` and `Swarm-Deferred-Upload` are accepted and ignored;
pre-signed stamps (`Swarm-Postage-Stamp`) are refused.

## Websites

`GET /bzz/{reference}/{path}` serves a website the way Bee 2.8.3 does, from chunks already in the
store (Wasp takes no `/bzz` uploads: `site-publish` below writes a site chunk by chunk;
`bzz-copy` can copy one from a Bee, which the project's Wasp no longer takes):

- The manifest is read as Mantaray 0.2 (Bee 2.x and bee-js), obfuscated or not; encrypted
  references are refused. A file is read from its data chunks, also when it is erasure-coded
  (a top byte `0x80 | level` in its intermediate chunks' spans, which Bee 2.8.3 writes for
  `/bzz` uploads by default): parities are never read or decoded, so a file with a missing data
  chunk is a `404`, where Bee would recover it. A store error is a `500`.
- An empty path serves the root's `website-index-document`. A path that is no file is tried as
  a directory holding it (`path/index.html`; asked for without its slash, a `308` to `path/`),
  then the `website-error-document` is served, with `200`; an empty path without an index
  document is a `404`, never the error document (all as Bee 2.8.3 does, checked on
  bee-factory, 2026-12-15); otherwise `404 address not found or incorrect`. `Content-Type` and the file name come
  from the manifest, the type from the name's extension when the manifest names none.
  `/bzz/{reference}` redirects (`308`) to `{reference}/`. Both redirects give a relative
  location (Bee's is absolute), which still works behind a proxy serving Wasp below a path
  prefix.
- A feed manifest (`swarm-feed-owner`, `swarm-feed-topic`, type `Sequence`) serves the content
  of its newest update, with `Swarm-Feed-Index` and `Swarm-Feed-Resolved-Version`,
  and, as Bee, `Access-Control-Expose-Headers` naming them (the CORS proxy before Wasp adds
  `Access-Control-Allow-Origin`). The newest is the last before the first missing index, found by doubling and halving (some 2·log₂ n
  lookups): updates are taken to have no gaps. A v1 update (`timestamp ‖ reference`, what
  bee-js's `uploadReference` writes) and a v2 one (the content's root chunk itself, an
  intermediate chunk too) are both read (a 40-byte payload is v1: a 40-byte chunk can be no manifest); the owner's signature is
  checked.

**Wasp gets nothing from a Bee.** The owner, 2026-12-17: "Wasp should not get anything from
the bee. Any feeding should come from its disks and in turn from a geth or Erigon." Read here
as: the webapp's releases, built from this repository's tagged commits, are written to Wasp
directly (*Staging webapp releases*), never copied from a Bee; `bzz-copy` below stays a
command, and the project's Wasp is not fed with it.

`ethswarm --bee <wasp> bzz-copy --from <bee> --batch <wasp batch> <reference>` copies a site
chunk by chunk from a Bee node, so that Wasp serves it under the same reference: the manifest,
its files (up to 256 MiB each; a larger one fails the copy) and the parities of both (those the
source has). For a feed manifest it copies every update Wasp lacks: first the newest update's
content (walked again on every run, so a run that stopped is completed by the next), then the
older releases' content, then the updates themselves, oldest first, after all content. Wasp
thus resolves the feed to the new newest release only once that is complete. While the updates
are stored (some uploads), its newest may for a moment be an older release whose content was
skipped (below), or with `--newest-only` each older one in turn; a run that ends inside that
loop (a failed upload, Wasp stopping, the process killed) leaves it so until the next run
completes. The feed manifest's own nodes are copied with their parities too.

An older release with a chunk on neither node (lost with an expired batch, or one Bee failed to
retrieve this time: Bee answers both alike) is skipped, as is content this tool cannot read: a
warning, the release listed at the end of the run, its update stored, and no later run tries it
again (issue 173). Anything else stops the run before any new update is stored, for the next run
to try again: a node that does not answer, another status, a chunk that does not hash to its
address, Wasp refusing or misstoring a chunk. An error that lasts keeps stopping it and shows in
every run's log; `--newest-only` then copies the newest release's content only (and every
update), which gets the feed past it (not past an older update the source cannot give); the
releases it skips are not copied by a later run either. `--batch` must be an immutable batch on
Wasp. A chunk Wasp holds but that no longer hashes to its address, or whose span and payload
disagree (damaged on its disk), is read from the source again. Bytes that do not hash are
replaced by the source's (which must hash), and count as a missing chunk when the source lacks
it (in an older release, which is then skipped, they stay on Wasp as they are); bytes that hash
but disagree with their span are replaced only by a copy that agrees, and kept otherwise, read
from the source again on every run. A repair is read back: a Wasp of another build that keeps
its damaged copy stops the run. The newest feed update Wasp holds is checked too: one that no
longer passes the owner's signature check is stored again from the source (before the newest
content is copied); a validly signed one that differs from the source's is kept. A parity is
checked by its hash alone and, damaged, copied again like a missing one.

Every chunk is read from Wasp when Wasp has it. Bee answers a chunk it lacks after some 2 s, with
a `500` it also gives for one it failed to retrieve. A feed update or a parity is asked three
times before it counts as missing, a content chunk five (with their back-offs: some 8 s and 15 s).
A run on a feed whose newest update Wasp has costs the source two lookups (that update, and the
next, which misses), and Wasp a walk of the newest content. A first copy of a feed at index n
costs some 2·log₂ n misses on the source, and a walk of every release. The explorer's webapp
feed (`docs/mainnet-run.md`, at index 8) took 28 s and 599 chunks from the nuc's Bee into
Wasp on zbox on 2026-12-15 (newest release only, before older releases were copied too), and
its 32 files were then byte for byte those Bee serves.

## Publishing a site

`ethswarm --bee <node> site-publish <dir> --batch <batch> [--feed-topic <topic> --key …]` uploads
a website without `/bzz`: it builds every file's chunk tree and a Mantaray 0.2 manifest itself
(`src/swarm/bzz/write.rs`), sends them through `POST /chunks`, and with `--feed-topic` and
`--key` (or `ETH2SWARM_KEY`) points that sequence feed at the site through `POST /soc`. It works
the same against Wasp and against Bee, and the site has the same reference on both:

- The manifest is Bee's and bee-js's layout with nothing random in it: a zero obfuscation key,
  forks in byte order, prefixes of at most 30 bytes, no erasure coding. Files are added in name
  order, each with `Content-Type` (by extension, the types of Go's `mime` package that Bee's tar
  upload uses; `application/octet-stream` for anything else) and `Filename`; `/` names the index
  document (`--index-document`, default `index.html`) and, with `--error-document`, the error
  document. Names starting with `.` are left out (`explorer/build.sh`'s marker). A feed manifest
  is written byte for byte as bee-js's `createFeedManifest` (the webapp's `8a720117…b251` is the
  test).
- The feed update is the next index after the newest the node holds, v1 (`timestamp ‖
  reference`, as bee-js's `uploadReference`), and is read back. A rerun uploads the chunks again
  (content-addressed, so nothing changes) and writes no update when the newest already names
  the site: a run that stopped is resumed by running it again.
- A feed is written only on a test stack, a node that reports chain 1337 (Wasp, bee-factory),
  and refused elsewhere before anything is uploaded. Bee answers a chunk it cannot reach as it
  answers a missing one, so through a Bee on a real network that cannot retrieve the newest
  update yet, a run would take the one before for the newest and write a second version of
  that index. On Wasp a missing update is missing (its store answers for itself), and
  bee-factory is a disposable stack. A site alone (no `--feed-topic`) goes to any node.
- `--batch` must be usable and immutable on the node. `--dry-run` prints the site's reference
  (and with `--feed-topic` and `--key`, the feed manifest's) without a node. `--key` (or
  `ETH2SWARM_KEY`) is used only with `--feed-topic`.

On Bee it stamps like any upload (`.claude/agent/postage.md`). `/bzz` uploads through Bee
erasure-code their files by default, so the same directory uploaded there gets another
reference than `site-publish` gives it.

### Staging webapp releases

`scripts/mainnet/publish-webapp.sh --target wasp` stages a webapp release on Wasp before it goes
to Swarm (owner's request, 2026-12-17, issue 206). It makes the same checks of the commit as a
release (a clean tree, a `webapp-v<x.y.z>` tag on GitHub on this commit, on GitHub's `main`),
builds the wasm modules, the app with `explorer/configs/mainnet.json` and the `ethswarm` CLI
from that commit, and runs `site-publish` against Wasp on the **staging feed**:

- **Its own key and topic.** The owner of the staging feed is a key of its own, never the
  production key (`~/eth2swarm-mainnet/key`), and its topic is `eth2swarm-webapp-staging`.
  Staging therefore never writes the production feed (`8a720117…b251`, topic
  `eth2swarm-webapp`): an update written there first would sit at an index that mainnet
<<<<<<< HEAD
  later writes differently. The production releases reach Wasp as a bundle built once
  (*Releases built once*), never by `bzz-copy`.
=======
  later writes differently. Since Wasp gets nothing from a Bee, the production releases reach
  Wasp no longer by `bzz-copy`: the owner chose on 2026-12-17 that a release is built once from
  the tag and the same chunks and the same signed feed update go to the mainnet Bee and to
  Wasp, which a following PR implements with tools of its own (not `site-publish`, which
  writes a feed on a test stack only). Until it is merged, the production feed on Wasp stays
  at the release it holds, while mainnet releases move on.
>>>>>>> claude/wasp-site-publish
- **Its files** are in `STAGING` (default `~/eth2swarm-staging`) on the host that publishes:
  `key` (the staging key, mode 600; not made yet: the owner makes it with
  `(umask 077; mkdir -p ~/eth2swarm-staging; set -C; echo "0x$(openssl rand -hex 32)" > ~/eth2swarm-staging/key)` on that
  host, netcup is the proposal), `batch-wasp` (an immutable batch on Wasp: by default Wasp's
  existing batch `0740444acde9ce458bc3172184d791369826ba0bf18c86d716fd7fbb790db431`, label
  `wasp`, depth 30; Wasp's simulated batches cost nothing, so staging needs none of its own),
  `site/` (the build)
  and `webapp-releases.log`. `BEE` defaults to Wasp on zbox,
  `https://zbox.tail2ab6c8.ts.net:1833`; a Wasp started with `--write-token` needs
  `ETH2SWARM_BEE_TOKEN` in the environment. The node must report chain 1337 in `GET /wallet`
  (Wasp's default): a Bee on a real chain is refused, so staging never stamps on a real batch.
- **Testing it:** the script prints the feed manifest; the staged release is
  `https://zbox.tail2ab6c8.ts.net:1833/bzz/<staging feed manifest>/` on the tailnet (a
  release's own reference works too). Through a read-only proxy in front of Wasp's read
  listener, such as the one at `netcup.jaeckel.com` (it served the production feed at Wasp's
  index 9 on 2026-12-17), the same path works if the proxy sends `/bzz` to this Wasp; anything
  else needs a `/bzz` route there, which is the owner's change to that Caddy.

The staged release and the mainnet one are built the same way from the same files, so the site
has the same reference in both (the feeds differ).

### Releases built once

A production release (`publish-webapp.sh` without `--target`, owner's choice of 2026-12-17)
goes to the mainnet Bee and to Wasp as the same bytes, built once, so Wasp gets nothing from a
Bee and both serve the same reference at the same feed index with the same timestamp:

- `ethswarm --bee <mainnet bee> site-bundle <dir> --out <bundle> --feed-topic eth2swarm-webapp
  [--feed-after <n>]` (key in `ETH2SWARM_KEY`) builds the site as `site-publish` does, the
  feed manifest, and one update signed now at the next index after the newest the Bee holds,
  into a new directory: `release.json`, `chunks.bin`, `feed-update.bin`. It uploads nothing.
  `--feed-after` is the newest index already used (`publish-webapp.sh`: the release log's
  last, and every earlier bundle's, uploaded or not): a Bee that sees less (it cannot retrieve
  the newest update yet and answers that as a missing one, or an earlier bundle never reached
  it) is refused, since the bundle would sign a second version of an index. The directory is
  made with `create_dir` and `release.json` (with the hash of `chunks.bin`) is written last; a
  directory without it is an unfinished build, removed and built again. A finished bundle is
  never written over: the same release is not built twice.
- `ethswarm --bee <node> site-upload <bundle> --batch <batch>` checks the bundle (every chunk
  hashes, the update is the owner's, at its index, naming the site), then asks the node at the
  update's index: the same update is not sent again, another one is refused, and so is a node
  that lacks the update before it (feeds are read as having no gaps; a bundle of that release,
  uploaded first, fills it). Then it sends every chunk and the update, and reads it back. A
  rerun is the resume. `--check` does the checks only: `publish-webapp.sh` checks the mainnet
  Bee and Wasp before the bundle goes to either. `--pin` pins the site and the feed manifest
  (on the mainnet Bee, as the tar upload's `swarm-pin` did; Wasp keeps everything anyway).

A Wasp whose copy of the production feed lacks the mainnet Bee's newest update (a release
published before this procedure and not copied) refuses the next bundle: that update can come
only from a bundle of its release, or Wasp starts the feed over, which is the owner's choice.

## Postage batches

A new store starts with one immutable batch (`--initial-batch-depth 30`, ten years; label
`wasp`), which `GET /stamps` lists like bee-factory's. More are bought with
`POST /stamps/{amount}/{depth}` for nothing.

- Chunks are counted per bucket as Bee counts them: once per batch and chunk, however often it
  is uploaded. An immutable batch whose bucket is full refuses the chunk with
  `402 batch is overissued`; a mutable one takes it (Bee would overwrite the bucket's oldest
  chunk; Wasp keeps it).
- Lifetimes run on a simulated chain: a block every `--block-secs` (1, as bee-factory's Anvil),
  a fixed `--price` (24,000 PLUR per chunk per block), `--minimum-validity-blocks` (17,280:
  Bee's 24 hours of 5 s blocks, which bee-factory also uses). A batch's TTL is
  `amount / price · block-secs` at purchase and runs down from there. An expired batch is gone
  from `/stamps` and refuses uploads; the chunks it stamped stay readable.
- `--usable-after-secs` makes a new batch wait before it is usable (Bee waits for confirmations).
- `PATCH /stamps/dilute/{id}/{depth}` deepens a batch as Bee's dilution does (the postage
  contract's `increaseDepth`): each bucket then holds `2^(depth - old depth)` times the chunks,
  the counts and the amount paid stay, and the value left is spread over them, so the TTL
  divides by the same factor. A depth not deeper than the batch's, or deeper than Wasp sells,
  is `400 invalid depth`; a batch not usable yet `400 batch not usable`; one whose diluted TTL
  would fall under the minimum validity `400 insufficient amount for 24h minimum validity`
  (Wasp's purchase answer; Bee's chain would refuse it); an unknown or expired batch
  `404 issuer does not exist`; a mutable batch `400` (the project refuses mutable batches).
  Like a purchase it is free and written to `state.json` at once; unlike one, `--error-rate`
  may fail it (nothing changes then, and a retry is safe on Wasp). Against Bee a `500` may come
  after its transaction was sent: a retry to the same depth then only reverts on chain (the
  contract takes a deeper depth only), so it costs gas but never dilutes twice. Wasp applies the new depth at once;
  Bee shows it in `/stamps` only once its chain listener has seen the `BatchDepthIncrease`
  event, some blocks after the `202`, so a client should not count on the new capacity
  straight away. The full state1 base needed it on 2026-12-17: its storage outgrew the
  account base's depth-26 batch, which its upload must share.
- `/wallet` reports chain 1337 by default, bee-factory's (owner's decision, 2026-12-10), so the
  tools' test for bee-factory (`GET /wallet` `chainID` 1337) passes and `--batch` may default as
  there; `scripts/e2e-bee-factory.sh` runs against it. `--chain-id` reports another chain. The
  postage rule (`.claude/agent/postage.md`) itself names only bee-factory; whether its text
  should name Wasp too is a rule change, the owner's to make.

## Delays and failures

`--delay-ms 200` delays every response by 200 ms, `--delay-ms 10..500` by a random time in that
range. `--error-rate 0.01` answers 1 % of the requests with `500 wasp: injected failure` before
handling them (nothing is stored), except purchases (`POST /stamps/{amount}/{depth}`), which are
delayed but never failed: the rolling batch manager counts a `500` to a purchase as possibly
paid and holds the next one back for hours (that path, a purchase left pending, has tests of its own in
`src/rolling.rs`). `--seed` makes both repeatable.

## The store

`--data` holds `LOCK`, `state.json` (the batches, and the simulated chain's genesis, price and
block time), `batches/` (each batch's bucket counts) and `chunks/`: 65,536 shards, one per
postage bucket (a chunk address's first 16 bits), in 256 directories. A shard is an append-only
data file of `len ‖ address ‖ chunk` records and an append-only index of 42-byte entries
(address, offset, batch). A lookup reads the shard's index; at 200 million chunks that is some
3,000 entries, about 130 KB. Nothing is held in memory per chunk, so RAM does not grow with the
store. The disk holds the chunks plus 78 bytes each (42 of index, 36 of record head): about
15.6 GB on top of the chunks at 200 million.

- A chunk uploaded again with the same data and batch writes nothing; with another batch only
  an index entry. A SOC uploaded again with other data gets a new record, and the newest
  wins. A content-addressed chunk keeps its record: other bytes with the same address (the
  payload with zeros added or cut off) only add the stamp. They replace it only when the stored
  bytes no longer hash to the address (damaged on disk), or when the stored chunk's span and
  payload disagree and theirs agree (not for a span with its top byte set: a redundancy level,
  or encrypted noise). Reads do not check the hash: damage is served until a good copy is
  uploaded again.
- Writes append the data before the index entry. Without `--sync` the OS decides when they
  reach the disk: a process crash loses nothing that was answered, a power loss may lose the
  last writes. A torn entry at the end of an index is ignored and cut off by the next write.
- The bucket counts live in memory and are saved on Ctrl-C or SIGTERM. From the signal on,
  writes and `/readiness` get `503`; the counts are saved once the writes still running have ended (at most a
  minute after the signal; past that, or at a second signal, Wasp exits with status 1 without
  saving them). Reads are not waited for: they end with the process. After a crash, a kill or such a stop,
  the next start counts them again from the indexes (it reads all of them once, and logs that
  it does).
- Throughput, one thread, 1 million 4 KiB chunks on an SSD (`WASP_BENCH_CHUNKS=1000000 cargo
  test --release wasp_store_bench -- --ignored --nocapture`, which writes 4.1 GB to the temp
  directory):
  about 69,000 writes and 121,000 reads a second. Lookups scan a shard's index, so they slow
  down as shards grow: at 200 million chunks expect a few tens of thousands a second, more
  over parallel requests. Not measured at that scale yet.
- Nothing is ever deleted: Wasp collects no garbage.
- One Wasp process per directory: it holds an exclusive lock on `LOCK` in it, and a second
  one refuses to start.
- `--price` and `--block-secs` are fixed for a store (they are in `state.json`): a start with
  others is refused, since they price every block since the store's genesis.

To start over, stop Wasp and remove the directory.
