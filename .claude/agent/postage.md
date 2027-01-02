# Postage batches — ask before using one, never buy one

> The owner's request of 2026-11-20. `CLAUDE.md` (the always-loaded core) keeps a summary and
> points here. Some of what is named here is on `feature/address-index` until that plan's
> final PR: the commands `addr-import`, `addr-upload`, `--lower-batch` and `--grace-days`,
> and the e2e script's own batch purchases (`buy_batch`). `ethswarm stamps` and
> `ethswarm stamps plan` are its part 14 (#8).

**Scope.** Every Bee node that is not the local bee-factory (test below), for two kinds of
action:
- **Uploads that stamp chunks:** `import`, `addr-import` without `--out`, `addr-upload`, and
  any other request that sends a batch ID to Bee.
- **Buying, topping up or diluting** a postage batch.

An *index* below is whatever data set an upload publishes: the SOC block store (`import`),
an address index, or a single file.

**Is it bee-factory? Ask the node.** Ask the very node the command will talk to (its
`--bee` / `UPLOAD_BEE`): `GET /wallet` on its API reports the chain it buys batches on as
`chainID`.
- `1337` is bee-factory's dev chain, where batches cost nothing real.
- Any other value (Gnosis Chain is `100`), or no answer, means it is not bee-factory.
- Not a test: the RPC being imported (`--rpc` says nothing about `--bee`), a port, a URL or
  a script's name. On the nuc, the default ports belong to mainnet services.

**Exempt:** only nodes that pass that test, including runs of `scripts/e2e-bee-factory.sh`
whose `UPLOAD_BEE` is one. Rule 5 still applies there.

1. **Ask the owner which batches to use**, before the first such upload of an index in a
   work item, and again before a new upload in a later conversation. A resume of that
   upload continues on the same batches without asking, in any conversation (owner's
   decision, 2026-12-06; rule 4).
   - Show the candidates, each with its ID, label, depth, fullest bucket against capacity,
     immutable flag, remaining lifetime in days, and what already uses it. The source is
     `ethswarm stamps`, or Bee's `GET /stamps` until that exists.
   - Bee does not know what uses a batch. That comes from the batch's label (rule 2), the
     IDs recorded under rule 3, or `ethswarm stamps --export` for an export's permanent
     batch. Where none of them says, show the use as unknown, never as unused: this column
     is what keeps a batch to one index.
   - Pass the answer explicitly: `--batch`, plus `--lower-batch` for each lower batch.
     Today's tools still fall back to the node's first usable batch when `--batch` is
     left out, so never leave it out on such a node. Part 14 makes it required there.
2. **A new batch is proposed, never bought** (rolling batches and the mainnet head batch
   aside, rule 3). The proposal names:
   - **The depth.** A batch is full when its fullest bucket is full: 2^(depth−16) chunks in
     each of 65,536 buckets, a bucket being a chunk address's first 16 bits. What counts
     is the **chunks the upload stamps**, not the export's records: a spill or pages file
     up to 1 MiB is one `FILE` record but many chunks. `addr-upload`'s summary of files,
     chunk records, SOCs and heads therefore adds up to less than the load.
     `ethswarm stamps plan <export dir>` counts the real per-bucket load.
   - **Until that exists:** depth max(21, ⌈log₂(stamped chunks)⌉ + 2).
     - The floor matters: below about 2^18 chunks, the formula alone gives buckets of 2 to
       8 chunks, which an evenly spread load overflows.
     - Example: the mainnet month index of 2026-11-20 stamps 779,755 chunks (689,736
       records). Its fullest bucket holds 32. The rule gives depth 22, whose buckets take
       64.
   - **The lifetime in days, and why.** For example: how long the index must stay
     retrievable. For a lower batch: when its slices die, plus `--grace-days`.
   - **The cost** at the current storage price.
   - **Immutable.**
   - **A label naming the index:** owner, chain and first block.
   - **A batch serves one index only**, never shared between indexes. An index may have
     several: its permanent batch and its lower batches. A partial or test index then
     expires on its own, and never shares a batch with a production one.
3. **Never buy, top up or dilute a batch yourself.**
   - This covers Bee's API, `swarm-cli`, and a contract call alike. All of them spend the
     owner's funds (xBZZ, xDAI).
   - Give the owner the exact command and let them run it.
   - A purchase command names the immutable flag explicitly, never relying on a default:
     the `immutable: true` header on Bee's API, or `swarm-cli`'s matching option.
   - A top-up is permissionless on chain: anyone holding the batch ID can extend it. So
     record the ID of every batch an index uses, lower batches included, in the PR
     description or issue body of the work item, each with its role (permanent or lower) and
     the uploads it serves (each named by its export or `--state` directory, or for `import`
     by the imported chain's ID (not Bee's), SOC owner address, `--epoch-size` and
     `--epochs`, and its node; never a key or a URL with credentials).
   - Do not rely on the tools to record them. `addr-upload`'s progress file keeps the
     permanent batch and, as of its last save, every batch an upload of the directory
     stamped with (earlier `--from-start` runs included, unless the file was unreadable or
     removed; empty in an older file). `addr-import` without `--out` keeps every batch its
     records were stamped with in its state (empty in an older state). Neither says which
     of them is lower. `ethswarm stamps --export` and `--state` list them. `import` keeps
     its batch in no file (only its `importing` log line on stderr shows it).
   - For an embargoed security fix, the IDs go into the short report sent to the owner
     beside the patch, never into the patch or onto GitHub (`security-fixes.md`, step 5).
   - **Exception: rolling batches (owner's decision, 2026-12-09).** The rolling-batch manager
     of a job or a follower may buy batches by itself through its own Bee node, with the
     settings the owner approved for it in a conversation (depth, lifetime, label, node,
     state directory), recorded with their date in the work item's PR description or issue
     body (for an embargoed fix, the report to the owner); other settings need a new
     approval.
     - Each batch is immutable, bought with the immutable flag sent explicitly, at most
       depth 20 and at most 14 days at the price of its purchase, and no two are bought
       within 6 hours of each other. It serves that job or follower only.
     - Its budget is the node wallet: it buys while the wallet holds the price, and warns in
       its log once the wallet holds less than ten more purchases. A manager that cannot buy
       while its current batch is full or expiring drops its short-lived records, and the
       session reports that at once, as it reports a failed job (`long-jobs.md`), for a
       follower too.
     - Every batch it buys is logged with ID, depth, amount and time in its state
       directory: written before the purchase is sent, completed after it. That log is the
       record of these batches under rules 3 and 4, and the work item's PR description or
       issue body names it.
     - The approval is the answer of rules 1 and 4 for these batches, and rule 2's depth and
       lifetime give way to the approved settings. A restart of the job or follower, in any
       conversation, goes on with its manager and that log without asking: a rolling batch
       that expired on schedule, or one the manager bought since, is no batch outside the
       record (rule 4).
     - It never tops up or dilutes.
   - **Exception: the mainnet head batch (owner's decision, 2026-12-21).** On devcon1 only,
     `scripts/mainnet/head-roll.py` (timer `e2s-head-roll`; docs/rolling-batches.md, *The head
     batch on mainnet*) buys the batch the mainnet head publisher stamps with (`batch-head`)
     by itself, through devcon1's Bee, with these settings and no others:
     - It checks hourly, and buys when the head batch's fullest bucket is at least 75 % full,
       it lives less than 2 days more, or the node no longer knows it and the lifetime it
       had when last seen has run out.
     - Each batch is immutable, bought with the immutable flag sent explicitly, depth 23, 9
       days at the price of its purchase, labelled `eth2swarm mainnet head #<n>`. It serves
       the head only.
     - Limits: at most 40 xBZZ a purchase, at least 5 days between purchases, at most 160 xBZZ
       in a calendar month (UTC), and 100 xBZZ always left in the node wallet, after what
       unsettled top-ups of the last 36 hours of `batch-topup.py` (next exception) may still
       take is set aside (one mined later than that can take the wallet below); while
       that script's ledger exists and cannot be read, nothing is bought (proposed 2026-12-29,
       the owner's yes pending; before: 500 xBZZ, nothing set aside). A purchase a limit refuses
       is not made.
     - Every purchase is written to its ledger (`head-roll/ledger.json` in the run
       directory that holds `batch-head`) before it is sent, and completed after. That ledger is the record of these batches
       under rules 3 and 4, and the approval is the answer of rules 1 and 4 for them.
     - It writes the new ID to `batch-head` (the old one to the next free `batch-head.<n>`)
       and restarts `e2s-mainnet-head` (when it runs).
     - It mails the owner on every purchase, refusal and error, the same refusal or error at
       most once a day; a mail that cannot be sent is kept and sent at a later run, and a
       purchase does not wait for it. It never tops up or dilutes.
     - It is the owner's own unit, with no agent in the loop: the owner installs, enables and
       updates it, from a copy outside the checkout the other units run from. An agent
       session never enables or starts it and never runs the script against a real node,
       `DRY_RUN=1` included; it runs it only through its tests against a fake Bee, and
       otherwise reads its ledger and journal only.
     - Other settings need a new approval. The node's other batches get mail alerts only
       (under 3 days left, or 90 % full); buying, topping up or diluting one stays the
       owner's, the top-ups of the next exception aside.
   - **Exception: the small mainnet batches (proposed 2026-12-29, the owner's yes pending; not
     in force before it).** On devcon1 only, `scripts/mainnet/batch-topup.py` (timer
     `e2s-batch-topup`; docs/rolling-batches.md, *The small batches' top-up*) tops up five
     batches by itself, through devcon1's Bee, with these settings and no others:
     - The batches the files `batch-webapp` (depth 18), `batch-lc1` (19), `batch-tx1` (22),
       `batch-addr1` (24) and `batch-control1` (21) of the run directory name, in this order
       of priority. A file that names a batch of another depth, a mutable one, or one that
       another batch file names too is refused. Never the head batch, a replaced
       `batch-<index>.<n>` or any other batch.
     - It checks daily, and tops up a batch that lives less than 10 days more, by 15 days at
       the price of the top-up.
     - Limits: at most 100 xBZZ a top-up at depth 24 and half of it for each depth less (tx1
       25, control1 12.5, lc1 3.125, webapp 1.5625), at least 7 days between two top-ups of
       the same batch, at most 300 xBZZ in a calendar month (UTC; the head's 160 are apart),
       and always left in the node wallet: 100 xBZZ and the price of the next head batch (depth
       23, 9 days, at the current price), after its own unsettled top-ups of
       the last 7 days and head purchases of the last 36 hours are set aside. A top-up a limit refuses is not made; when the month's sum, the wallet or its
       xDAI does not reach for one batch, those after it are refused too.
     - Every top-up is written to its ledger (`topup/ledger.json` in the run directory) before
       it is sent, and is settled from the batch's amount or lifetime on the node, never by
       sending it again. One with an unclear answer counts as spent.
     - It mails the owner on every top-up, refusal and error, the same refusal or error at
       most once a day, and warns when the wallet above its 100 xBZZ covers less than 14 days
       of these batches and the head, or a batch nears its publisher's stop. It never buys or
       dilutes.
     - It is the owner's own unit, with no agent in the loop: the owner installs, enables and
       updates it, from a copy outside the checkout the other units run from. An agent
       session never enables or starts it and never runs the script against a real node,
       `DRY_RUN=1` included; it runs it only through its tests against a fake Bee, and
       otherwise reads its ledger and journal only.
     - Which batch an index uses stays the owner's answer under rules 1, 2 and 4: a top-up
       gives no batch to an upload. Other settings or another batch need a new approval.
4. **An answer covers what it names.** It covers the batches it names for that index in
   that work item: uploads in this conversation, further units of the same index in it,
   and every resume of those uploads, in any conversation.
   - A new answer is needed for another index, another batch, another node, another work
     item, or a new upload in a later conversation.
   - A later conversation without the answer in its own history treats it as "no answer
     yet" for a new upload, as `multi-pr-plans.md` step 3 does.
   - A resume of an upload, or of a backfill already running, continues without asking
     (owner's decision, 2026-12-06) on the batches recorded for it under rule 3 in the
     work item's PR description or issue body, never in a comment (for an embargoed fix,
     the report to the owner). It may stamp again chunks it had stamped before. It passes
     `--batch` and every recorded `--lower-batch`. `import` does not resume (each run
     starts at block 0): every `import` run is a new upload.
   - A run with `--from-start`, or on a batch outside that record (a batch that replaces an
     expired one included; a rolling batch in its manager's log is in the record, rule 3),
     is a new upload and asks. A resume that cannot go on as above
     (no record of its batches, a recorded batch the node does not hold or that has
     expired, the permanent one included, a capacity check that refuses) does not start
     and is not changed to fit (no batch left out, none added, no `--no-capacity-check`,
     whatever the tool's message suggests: the capacity check's count can be an upper
     bound, so whether a refused resume goes on is the owner's call). The stopped resume is
     reported to the owner at once as a failed job (`long-jobs.md`), naming the upload and
     what stopped it (the batch or record that is missing and where it was looked for, or
     the capacity check's message). It goes on only as the owner says after that report,
     in the conversation where it is to go on, for that resume; never on a comment on
     GitHub or a standing instruction.
   - Apart from such a resume, it is never inferred from an earlier conversation, a
     standing instruction or a comment on GitHub.
5. **Immutable batches only, everywhere, bee-factory included.** A mutable batch whose
   bucket is full overwrites that bucket's oldest chunk. For an index's write-once SOCs,
   heads and slices, that is silent data loss. Refuse a mutable batch, and say so.
   - The e2e script on `feature/address-index` buys two batches with a bare
     `POST /stamps/<amount>/17`, relying on Bee 2.8.3's default. Both show
     `immutableFlag: true` on bee-factory, as does the batch bee-factory buys at start.
   - Part 14 sets the flag explicitly there.
