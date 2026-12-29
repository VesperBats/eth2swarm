mod accumulator;
mod addr;
mod bad_blocks;
mod blocks1;
mod bzz_copy;
mod catalog;
mod chain;
mod checkpoints;
mod client;
mod control1;
mod devnet;
mod explorer_check;
mod follow;
mod head;
mod import;
mod inspect;
mod layout;
mod lc1;
mod node_view;
mod rolling;
mod sink;
mod site_publish;
mod sort;
mod stamps;
mod state1;
mod stop;
mod swarm;
mod tx;
mod wasp;

use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use alloy::transports::http::reqwest::Url;
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use swarm::bee::Bee;

/// ethswarm — import Ethereum blocks into Ethereum Swarm.
#[derive(Parser)]
#[command(name = "ethswarm", version, about)]
struct Cli {
    /// JSON-RPC endpoint of the execution client.
    /// Defaults to $ETH2SWARM_RPC, then the zbox mainnet node
    /// (use http://localhost:8545 for the bee-factory Anvil).
    #[arg(
        long,
        global = true,
        env = "ETH2SWARM_RPC",
        default_value = "http://zbox.tail2ab6c8.ts.net:8561"
    )]
    rpc: Url,

    /// A node for the receipts of blocks before Byzantium (mainnet block 4,370,000), such as
    /// geth: those receipts hold the state root after their transaction, which Erigon 3 does
    /// not serve, so their root cannot be checked against the header from its answer.
    /// Everything else still comes from --rpc, and these receipts are checked like any other.
    #[arg(long, global = true, env = "ETH2SWARM_RECEIPTS_RPC")]
    receipts_rpc: Option<Url>,

    /// Bee API endpoint (bee-factory: worker 1 holds the postage batch).
    #[arg(
        long,
        global = true,
        env = "ETH2SWARM_BEE",
        default_value = "http://localhost:1635"
    )]
    bee: Url,

    /// A token sent as `Authorization: Bearer <token>` to the Bee API: what a Wasp node started
    /// with `--write-token` asks of uploads (docs/wasp.md). It goes to whatever node --bee names.
    /// A blank one is ignored with a warning.
    #[arg(
        long,
        global = true,
        env = "ETH2SWARM_BEE_TOKEN",
        hide_env_values = true
    )]
    bee_token: Option<String>,

    /// Seconds one JSON-RPC request may take before it fails as a transport error (retried
    /// where the command retries one): a node that accepts a request and never answers would
    /// otherwise hold the run for good. Raise it for a node whose slowest answers (a large
    /// account range, a heavy block's traces) take longer. checkpoint-table keeps its own 120 s.
    #[arg(
        long,
        global = true,
        env = "ETH2SWARM_RPC_TIMEOUT",
        default_value_t = chain::RPC_TIMEOUT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    rpc_timeout: u64,

    #[command(subcommand)]
    command: Command,
}

/// Where a client finds data on Swarm.
/// How uploads are stamped (`addr-import`, `addr-upload`; see `docs/address-index.md`,
/// "Lifetime").
#[derive(clap::Args, Debug, Clone)]
struct Stamping {
    /// Postage batch ID for the permanent records: heads, the origin, top-level slices, and
    /// everything without --lower-batch. Required unless the Bee node is bee-factory (its
    /// GET /wallet reports chain 1337), where it defaults to the batch of the earlier uploads
    /// of the directory (addr-upload), else the node's first usable immutable batch; required
    /// with --lower-batch everywhere.
    #[arg(long)]
    batch: Option<B256>,
    /// A batch for the lower slices, which die once the head has passed them (repeatable).
    /// Each lower slice goes to the one that expires soonest after the slice is dead plus
    /// --grace-days, or to --batch if none lives that long. Batches are never bought or
    /// topped up.
    #[arg(long = "lower-batch")]
    lower_batches: Vec<B256>,
    /// Days a lower batch must outlive a slice (default 7): for clients holding an older
    /// head, a deferred merge still being built (whose expansion stays in use meanwhile), the
    /// importer being stopped, and for an export the time between two uploads.
    #[arg(long)]
    grace_days: Option<u64>,
    /// Seconds per block of the chain (default 12, mainnet's slot time): how long a unit, and
    /// so a lower slice's lifetime, lasts.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    slot_secs: Option<u64>,
}

#[derive(clap::Args)]
struct Source {
    /// Address of the SOC owner (the importer's key).
    #[arg(long, env = "ETH2SWARM_OWNER")]
    owner: Address,
    /// Chain ID used in the SOC identifiers (1 = Ethereum mainnet; 1337 = bee-factory Anvil).
    #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
    chain_id: u64,
    /// Pinned trust anchor. If omitted, the owner's published anchor is used (trusts the
    /// publisher instead of verifying independently).
    #[arg(long, env = "ETH2SWARM_ANCHOR")]
    anchor: Option<B256>,
}

/// `follow`'s rolling batches (docs/rolling-batches.md).
#[derive(clap::Args, Debug)]
struct RollingArgs {
    /// Rolling batches: their depth (17 to 20). Bought by the follower through --bee,
    /// paid from the node's wallet, immutable, within the owner's approval
    /// (.claude/agent/postage.md, rule 3). Their ledger: rolling-lc1.json in --state.
    #[arg(long, requires_all = ["lc1_postage_every_epoch", "rolling_label", "rolling_days"])]
    rolling_depth: Option<u8>,
    /// Rolling batches: lifetime at purchase, in days (at most 14); named, like the depth
    /// and the label, as the owner approved it.
    #[arg(long, requires = "rolling_depth")]
    rolling_days: Option<f64>,
    /// Rolling batches: the label naming the job; each purchase adds ` #<n>`.
    #[arg(long, requires = "rolling_depth")]
    rolling_label: Option<String>,
    /// Rolling batches: a new one is bought when the current one lives fewer days.
    #[arg(long, default_value_t = 1.0, requires = "rolling_depth")]
    rolling_renew_days: f64,
    /// Rolling batches: … or when its fullest bucket is this full.
    #[arg(long, default_value_t = 0.75, requires = "rolling_depth")]
    rolling_renew_fill: f64,
    /// Rolling batches: optional cap in xBZZ for 24 hours (none: the wallet is the budget).
    #[arg(long, requires = "rolling_depth")]
    rolling_max_day: Option<String>,
    /// Rolling batches: optional cap in xBZZ for the calendar month (UTC).
    #[arg(long, requires = "rolling_depth")]
    rolling_max_month: Option<String>,
    /// Rolling batches: never two purchases closer than this, in hours (at least 6, the rule).
    #[arg(long, default_value_t = 6.0, requires = "rolling_depth")]
    rolling_min_gap_hours: f64,
    /// Rolling batches: seconds per block of the chain --bee buys on (5: Gnosis Chain; 1 on
    /// bee-factory). Not the followed chain's --slot-secs.
    #[arg(long, default_value_t = swarm::postage::GNOSIS_BLOCK_SECS, requires = "rolling_depth")]
    rolling_block_secs: u64,
    /// Rolling batches: xBZZ the node wallet keeps after a purchase.
    #[arg(long, default_value = "0", requires = "rolling_depth")]
    rolling_floor: String,
}

#[derive(Subcommand)]
enum StateGetCommand {
    /// An account's nonce, balance, storage root and code hash, or its absence.
    Account {
        /// The account's address.
        address: Address,
        /// Address of the SOC owner (the publisher's key).
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Address,
        /// Chain ID used in the SOC identifiers.
        #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
        chain_id: u64,
    },
}

#[derive(Subcommand)]
enum StampsCommand {
    /// The postage batch an export needs: every chunk its upload stamps, counted per bucket
    /// (a chunk address's first 16 bits), the smallest depth that holds the fullest bucket
    /// with room to spare, and with `--days` the cost at the node's current price and the
    /// command to buy it. With lower slices in the export, also the permanent batch's and a
    /// lower batch's share.
    Plan {
        /// The export directory.
        dir: std::path::PathBuf,
        /// Price a lifetime of this many days (reads the price from the Bee node).
        #[arg(long)]
        days: Option<u64>,
        /// The highest share of its capacity the fullest bucket may take (0 to 1): room for
        /// what an index adds later, and a plan that is not exact to the chunk.
        #[arg(long, default_value_t = 0.5)]
        max_fill: f64,
        /// Seconds per block of the chain the postage contract is on (Gnosis Chain: 5).
        #[arg(long, default_value_t = stamps::DEFAULT_BLOCK_SECS,
              value_parser = clap::value_parser!(u64).range(1..))]
        block_secs: u64,
        /// The label for the buy command (owner, chain and first block of the index).
        #[arg(long)]
        label: Option<String>,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Dump the accounts of BLOCK from a stopped geth (`geth snapshot dump`) into a compact
    /// file in key order, for state1's base (docs/state1.md, *Publishing*). Resumes a dump
    /// of the same block that stopped. geth must not be running on DATADIR.
    State1Dump {
        /// The geth binary that runs on DATADIR.
        #[arg(long, default_value = "geth")]
        geth: std::path::PathBuf,
        /// geth's data directory.
        #[arg(long)]
        datadir: std::path::PathBuf,
        /// The block to dump: the base block, within the 128 blocks geth keeps state for.
        #[arg(long)]
        block: u64,
        /// The dump file; its progress goes to <out>.state.json.
        #[arg(long)]
        out: std::path::PathBuf,
        /// The block's state root, from a verified header: checked against geth's.
        #[arg(long)]
        state_root: Option<B256>,
    },
    /// Dump the full state of BLOCK (accounts, storage, code) from an Erigon archive node at
    /// --rpc, with no node stopped, in paged requests only (docs/state1.md, *Publishing*):
    /// the account dump file for state1-build, and storage and code beside it in WORK.
    /// Resumes a dump of the same block; a step ends after --hours, and the next run goes on.
    State1DumpErigon {
        /// The block to dump: any block the archive node holds, with block + 1 after it.
        #[arg(long)]
        block: u64,
        /// The work directory: storage.bin, code.bin and the dump's progress.
        #[arg(long)]
        work: std::path::PathBuf,
        /// The account dump file (`state1-dump`'s format); its state goes to <out>.state.json.
        #[arg(long)]
        out: std::path::PathBuf,
        /// The longest a run lists before it stops at a checkpoint, at most 8 (7.5 by default: a
        /// run stops between units, so the default leaves the unit in progress room). Once every
        /// account is listed, the next run sorts them.
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
    },
    /// Bring the follower's storage tries to block --to (docs/state1-versions.md, *The
    /// follower, as built*): load Erigon's storage dump in --erigon-work into the database --db,
    /// replay every block after it to --to from the Erigon node at --rpc (one trace and the
    /// system contracts' slots per block, nothing unbounded), then check every storage root
    /// against the account dump --check of block --to. Each step resumes from what the
    /// database records; a run stops after --hours, and the next run goes on.
    State1Storage {
        /// The storage database (redb).
        #[arg(long)]
        db: std::path::PathBuf,
        /// `state1-dump-erigon`'s work directory: its storage.bin and state.json.
        #[arg(long)]
        erigon_work: std::path::PathBuf,
        /// The block to bring the storage to.
        #[arg(long)]
        to: u64,
        /// An account dump of block --to, to check every storage root against.
        #[arg(long)]
        check: std::path::PathBuf,
        /// The state root of block --to (the dump's).
        #[arg(long)]
        state_root: B256,
        /// The database's cache, in MiB.
        #[arg(long, default_value_t = 4096)]
        cache_mib: usize,
        /// The longest a run goes on before it stops at a checkpoint, at most 8 (7.5 by default,
        /// room for the unit in progress). A run that
        /// begins at the replay's end, without a database repair, runs the root check (about an
        /// hour) whatever this says.
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
        /// In the check, wipe the storage of accounts the dump does not have, or has bare
        /// (no nonce, no code, no storage): at most 16, and only when they are the only
        /// difference. The repair of contracts the replay kept although they were gone at
        /// their block's end.
        #[arg(long)]
        wipe_absent: bool,
    },
    /// Write the storage slices (docs/state1-storage.md) of the blocks from the base to the
    /// block of a follower that has published accounts only, so that `state1-follow
    /// --storage-slices` can publish storage from there on. Works on its own copy of the
    /// storage database at the base block. Resumable: a run stops after --hours, and the next
    /// one goes on; a run with a higher --to goes on from the last.
    State1StorageBackfill {
        /// The copy of the storage database (`state1-storage`'s), at the base block: it is
        /// brought to block --to.
        #[arg(long)]
        db: std::path::PathBuf,
        /// The directory of the slices' state, for `state1-follow --storage-slices`.
        #[arg(long)]
        slices: std::path::PathBuf,
        /// The base block.
        #[arg(long)]
        base: u64,
        /// The block to bring the slices to: a final one, at the end the follower's.
        #[arg(long)]
        to: u64,
        /// Erigon's RPC, for the block traces (our own node).
        #[arg(long)]
        erigon: Url,
        /// The database's cache, in MiB.
        #[arg(long, default_value_t = 4096)]
        cache_mib: usize,
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// The directory the records are exported to.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Blocks traced at once: few, on a node that live followers read too.
        #[arg(long, default_value_t = 4)]
        ahead: usize,
        /// Hours a run works before it stops (at most 8).
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
        /// Take the slices' chunk counts by the search that costs the fewest records
        /// (docs/state1-versions.md, *SliceRecord*), from the first block on that no earlier
        /// run can have sent a slice for. Recorded in the directory: later runs keep it, with
        /// or without the flag. Without it, the search before that one. Readers read both.
        /// Not on a directory a follower of an older build published storage from.
        #[arg(long)]
        cheapest_chunk_counts: bool,
        /// Leave records out of the slices that the state before them holds, whatever changed
        /// above them (docs/state1-versions.md, *Below the cut*); from which block on, and for
        /// which directories, as with --cheapest-chunk-counts. `state1-follow` needs its own. Readers read both.
        #[arg(long)]
        reuse_held_nodes: bool,
        /// Make the slices again by the switches of the follower whose working directory
        /// (`state1-follow --work`) this is, after its slices directory was lost: the same
        /// bytes under the same identifiers. Into a new directory; give it to every run.
        #[arg(long, value_name = "WORK_DIR",
              conflicts_with_all = ["cheapest_chunk_counts", "reuse_held_nodes"])]
        switches_of: Option<std::path::PathBuf>,
    },
    /// Measure the storage tries of a copy of the follower's storage database for
    /// docs/state1-storage.md (*Measurements*): slots per contract, which are small at each
    /// threshold, companion fill, large contracts' cuts and record counts. Changes no data
    /// (opening the database writes only its table definitions); writes JSON to stdout.
    State1StorageStats {
        /// The storage database (a copy: the follower holds the live one).
        #[arg(long)]
        db: std::path::PathBuf,
        /// The largest contracts listed.
        #[arg(long, default_value_t = 1000)]
        top: usize,
        /// The database's cache, in MiB.
        #[arg(long, default_value_t = 4096)]
        cache_mib: usize,
        /// Count the storage base's records instead (docs/state1-storage.md, as written:
        /// companions, paths, buckets, splits), from the base builder's own traversal.
        /// A measurement in one run (no checkpoints, a few hours on mainnet), not a job:
        /// `state1-storage-stage` is the resumable one.
        #[arg(long)]
        records: bool,
    },
    /// Stage the code records of a state1 base (docs/state1-storage.md, *Code*) into the
    /// base's staging directory: from Erigon's dump's code.bin, and the code deployed after
    /// it up to the base block from --rpc (our Erigon). Resumable: a run stops after --hours,
    /// and the next run goes on.
    State1CodeStage {
        /// Erigon's dump's work directory (`state1-dump-erigon`: state.json, code.bin).
        #[arg(long)]
        erigon_work: std::path::PathBuf,
        /// The base's account dump.
        #[arg(long)]
        dump: std::path::PathBuf,
        /// The base's staging directory.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Chain ID used in the SOC identifiers.
        #[arg(long, default_value_t = 1)]
        chain: u64,
        /// Hours a run works before it stops (at most 8; 7.5 by default, room for the unit in
        /// progress).
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
    },
    /// Stage the storage records of a state1 base (docs/state1-storage.md) from the storage
    /// database at the base block into the base's staging directory (`storage.bin`).
    /// Resumable: a run stops after --hours, and the next run goes on.
    State1StorageStage {
        /// The storage database (a copy at the base block: the follower holds the live one).
        #[arg(long)]
        db: std::path::PathBuf,
        /// The base's staging directory.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Chain ID used in the SOC identifiers.
        #[arg(long, default_value_t = 1)]
        chain: u64,
        /// The base block.
        #[arg(long)]
        block: u64,
        /// The database's cache, in MiB.
        #[arg(long, default_value_t = 4096)]
        cache_mib: usize,
        /// Hours a run works before it stops (at most 8; 7.5 by default, room for the unit in
        /// progress).
        #[arg(long, default_value_t = 7.5)]
        hours: f64,
    },
    /// Dump the accounts of BLOCK of a dev chain (bee-factory's Anvil, chain 1337 or 31337)
    /// from --rpc, for a test base: eth_getProof of every address in --addresses, the dump
    /// rooted in the block's verified header. The build checks that they were all of the
    /// trie. Mainnet takes `state1-dump-erigon`.
    State1DumpDev {
        /// A file of addresses, one per line (`anvil_dumpState`'s accounts).
        #[arg(long)]
        addresses: std::path::PathBuf,
        /// The block to dump.
        #[arg(long)]
        block: u64,
        /// The dump file (new); its state goes to <out>.state.json.
        #[arg(long)]
        out: std::path::PathBuf,
    },
    /// Build state1's base from a complete dump into a staging directory, and check that its
    /// records rebuild the state root before staging the path records, crown, head and
    /// origin. Resumes a build that stopped. Nothing is uploaded.
    State1Build {
        /// The dump file (`state1-dump`).
        #[arg(long)]
        dump: std::path::PathBuf,
        /// The staging directory.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Chain ID used in the SOC identifiers.
        #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
        chain_id: u64,
        /// The base block: the block the dump is of.
        #[arg(long)]
        block: u64,
        /// The base block's hash, from a verified header: the head record's identifier.
        #[arg(long)]
        block_hash: B256,
        /// The base block's state root, from a verified header: the dump must be of it, and
        /// the records must rebuild it.
        #[arg(long)]
        state_root: B256,
        /// The flat cut (one bucket for the whole trie), for small chains such as
        /// bee-factory's Anvil; the default is the mainnet cut.
        #[arg(long)]
        flat: bool,
    },
    /// Copy a part of a staged mainnet-cut state1 base into a new staging directory: the
    /// records of the keys whose first nibble is --nibble (one sixteenth), with the crown,
    /// head and origin, for a node that cannot hold the whole base (docs/state1.md, *A part
    /// of the base*). `state1-upload` takes the part like a whole base.
    State1Select {
        /// The staging directory of the done build.
        from: std::path::PathBuf,
        /// The new staging directory.
        #[arg(long)]
        out: std::path::PathBuf,
        /// The keys' first nibble, 0 to f.
        #[arg(long, value_parser = parse_nibble)]
        nibble: u8,
    },
    /// Upload a staged state1 base (`state1-build`) to --bee, the origin last
    /// (docs/state1.md, *Publishing*). Checks first that the base block's header from --rpc has the
    /// base's hash and state root, and that the batch takes the whole base; before the
    /// origin, that every record can be fetched back. Resumes an upload that stopped.
    State1Upload {
        /// The staging directory.
        dir: std::path::PathBuf,
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Postage batch ID (immutable): one batch for the whole base. Required unless the
        /// Bee node is bee-factory (its GET /wallet reports chain 1337), where it defaults to
        /// the batch of the earlier run, else the node's first usable immutable batch.
        #[arg(long)]
        batch: Option<B256>,
        /// Records uploaded, and fetched back, in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
    },
    /// Upload the staged storage and code records of a state1 base (`state1-storage-stage`,
    /// `state1-code-stage`) to --bee, beside the account base `state1-upload` published from
    /// the same staging directory, with its owner and batch (docs/state1-storage.md): the
    /// code's chunks, the code records, the storage records, then a check that every one can
    /// be fetched back. Checks first that the batch takes them all. Resumes an upload that
    /// stopped.
    State1UploadStorage {
        /// The staging directory, where the account base's upload is done.
        dir: std::path::PathBuf,
        /// Private key of the SOC owner: the account base's.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Postage batch ID: the account base's (its upload.json), named here as approved.
        #[arg(long)]
        batch: B256,
        /// Objects uploaded, and fetched back, in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
        /// Upload although the code staging left out code longer than EIP-170 allows
        /// (`too_long` in code-build.json): readers of those accounts get no code.
        #[arg(long)]
        allow_too_long: bool,
    },
    /// Follow the chain with state1 versions (docs/state1-versions.md, *As built*): keeps a
    /// working copy of the account trie at the finalized block in --work, and for every
    /// block publishes its slices, crown and version, keyed by its state root, with merges
    /// at finality. Runs until stopped (Ctrl-C or SIGTERM), and resumes from --work. A new
    /// --work is filled from a done base build (--base) and the dump it was built from (--dump).
    State1Follow {
        /// The working directory.
        #[arg(long)]
        work: std::path::PathBuf,
        /// A done `state1-build` directory, to start a new working copy from.
        #[arg(long, requires = "dump")]
        base: Option<std::path::PathBuf>,
        /// The dump the base was built from.
        #[arg(long, requires = "base")]
        dump: Option<std::path::PathBuf>,
        /// Erigon's RPC, for the block traces (our own node).
        #[arg(long)]
        erigon: Url,
        /// Geth's RPC, for headers and finality (our own node).
        #[arg(long)]
        geth: Url,
        /// The storage tries (`state1-storage`'s database), at the working copy's block.
        #[arg(long)]
        storage: std::path::PathBuf,
        /// Publish contract storage and code too: the directory `state1-storage-backfill`
        /// brought to the working copy's block, with the database it worked on as --storage.
        #[arg(long)]
        storage_slices: Option<std::path::PathBuf>,
        /// Pack the small codes into the slices from the first block above the working copy
        /// on (docs/state1-storage.md, *Small codes*), for good: a later run goes on so
        /// without it. Only after the steps there: a released reader that knows kinds 48 and
        /// 49, and the catalog, if one is published.
        #[arg(long, requires = "storage_slices")]
        pack_small_codes: bool,
        /// The storage database's cache, in MiB.
        #[arg(long, default_value_t = 4096)]
        cache_mib: usize,
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Postage batch (immutable) for every record, on --bee. Never defaulted. The
        /// follower stamps nothing on a lower batch: all its records are permanent, and a
        /// full batch stops it.
        #[arg(long, required_unless_present = "out")]
        batch: Option<B256>,
        /// Export the records to this directory instead of a Bee node.
        #[arg(long, conflicts_with = "batch")]
        out: Option<std::path::PathBuf>,
        /// Records uploaded in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
        /// Take the slices' chunk counts by the search that costs the fewest records
        /// (docs/state1-versions.md, *SliceRecord*), from the first block on that no earlier
        /// run can have sent a slice for. Recorded in the directory: later runs keep it, with
        /// or without the flag. Without it, the search before that one. Readers read both.
        /// After an older build, run without it first, until the blocks that build published
        /// are final; see there, *Changing the search*.
        #[arg(long)]
        cheapest_chunk_counts: bool,
        /// Leave records out of the slices that the state before them holds, whatever changed
        /// above them (docs/state1-versions.md, *Below the cut*); from which block on, and for
        /// which directories, as with --cheapest-chunk-counts. Readers read both.
        #[arg(long)]
        reuse_held_nodes: bool,
        /// Records a second sent of a large merge, which runs beside the head: below what the
        /// node (or, with --out, the uploader) takes, so that new blocks do not wait behind
        /// them. 0: as fast as they are made, as always while the head has to wait for the
        /// merge.
        #[arg(long, default_value_t = 100)]
        merge_rate: u32,
    },
    /// Read an account from a published state1 base, proved against the state root of the
    /// base block's header (from --rpc, verified against the hash the origin names).
    StateGet {
        #[command(subcommand)]
        what: StateGetCommand,
    },
    /// The hash of every 1024th block from genesis up to a finalized block (Myotis's
    /// checkpoint table, its docs/ideas/deep-block-verification.md): every header is hashed
    /// here and linked by parentHash down to the genesis hash; the node's hashes are never
    /// used. Writes <out> (32 bytes per entry, entry i = block i·1024) and <out>.json. A full
    /// build resumes from <out>.work after a stop; --extend continues an existing table from
    /// its last entry up to a new top.
    CheckpointTable {
        /// The table file to write.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Extend this existing table (with its <table>.json) instead of walking from genesis:
        /// the walk starts at its last entry, which it must reproduce, passes through its
        /// recorded top, and goes up to the new top; its entries are kept and the new ones
        /// appended. --out must be another file; the old pair is never changed. For weeks of
        /// blocks (it keeps them in memory and does not resume): a full build resumes.
        #[arg(long, conflicts_with = "genesis_hash")]
        extend: Option<std::path::PathBuf>,
        /// The table's new top: the block a full build walks down from, or an extension walks
        /// up to (default: the node's finalized block).
        #[arg(long, requires = "top_hash")]
        top: Option<u64>,
        /// The top block's hash, from a source you trust (a beacon-attested finalized block).
        #[arg(long, requires = "top")]
        top_hash: Option<B256>,
        /// The network's genesis hash (default: mainnet's, on chain 1).
        #[arg(long)]
        genesis_hash: Option<B256>,
        /// Chunks of 1024 headers fetched in parallel.
        #[arg(long, default_value_t = 4)]
        concurrency: usize,
        /// Before anything is written, compare about 200 entries, the last one and the top
        /// block with this node (another client than --rpc). Pins the top in place of
        /// --top-hash; a run with neither is refused, and a mismatch writes nothing.
        #[arg(long)]
        cross_check: Option<Url>,
    },
    /// Show the connected chain and its current head.
    Tip,
    /// Print a summary of a single block.
    Block {
        /// Block number.
        number: u64,
    },
    /// Publish the newest blocks before they are final (docs/explorer-live.md, *Head
    /// blocks*): each optimistic update the beacon node serves as `lc1:optimistic:<slot>`,
    /// after a `blocks1:tip:<hash>` record for every block from it down to the finalized
    /// one. Streams to Bee until Ctrl-C or SIGTERM; resumes from --state.
    Head {
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Directory for the state file (head.json).
        #[arg(long)]
        state: std::path::PathBuf,
        /// A beacon node's REST API with the light-client routes.
        #[arg(long, env = "ETH2SWARM_BEACON")]
        beacon: Url,
        /// The batch to stamp with. Required unless the node is bee-factory.
        #[arg(long)]
        batch: Option<B256>,
        /// Milliseconds between two asks for the newest optimistic update.
        #[arg(long, default_value_t = 2000)]
        poll_ms: u64,
        /// Chunks uploaded in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
        /// Stop putting once the batch's fullest bucket is this full (a share, 0 to 1), as
        /// `follow --max-fill`.
        #[arg(long, default_value_t = 0.9, value_parser = share)]
        max_fill: f64,
        /// How tip records' body and receipts files are stored (docs/blocks1.md,
        /// "Compression"), from this run on; kept in --state. Without it, the state's (none
        /// for a new one, readable by every reader; zstd needs readers that know records of
        /// kind 29).
        #[arg(long, value_enum)]
        blocks1_codec: Option<blocks1::pack::Compression>,
        /// Also publish addr1's tip index of each block (docs/address-index.md, "Tip index
        /// (unfinalized blocks)"), on the same batch.
        #[arg(long)]
        addr_tip: bool,
    },
    /// Publish the explorer's datasets block by block (docs/explorer-follower-plan.md):
    /// every finalized block from --from on, streamed to Bee, or with --out written to one
    /// export per dataset for a later upload. Resumes from --state.
    Follow {
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Directory for the follower's state file and each dataset's work directory.
        #[arg(long)]
        state: std::path::PathBuf,
        /// Datasets to publish, comma-separated (blocks1, tx1, addr1, state1, lc1). Fixed for
        /// the window: a later run names the same ones, except that lc1 may go on alone when
        /// the others have no saved record left to publish (it then reads no execution
        /// blocks; that the others reached the window's end is not checked).
        #[arg(long, value_delimiter = ',', required = true)]
        datasets: Vec<String>,
        /// Start a new window at this block (first run only).
        #[arg(long)]
        from: Option<u64>,
        /// Stop after this block. Without it, follow the finalized chain until Ctrl-C or
        /// SIGTERM.
        #[arg(long)]
        to: Option<u64>,
        /// End the window for good after --to: blocks1 publishes its last period's record and
        /// its end record, and takes no block after that under this key. If --to is not the
        /// last block of a beacon period, or blocks1 has published past it already, nothing
        /// ends and the run fails once the other datasets have finished.
        #[arg(long, requires = "to")]
        end: bool,
        /// Write each dataset to <OUT>/<dataset> instead of uploading (no Bee node needed);
        /// `addr-upload` sends each directory later.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// A dataset's permanent batch, as <dataset>=<batch id> (repeatable, one per
        /// dataset). Required for every dataset unless the node is bee-factory.
        #[arg(long = "batch")]
        batches: Vec<follow::DatasetBatch>,
        /// A dataset's batch for records that die, as <dataset>=<batch id> (repeatable).
        #[arg(long = "lower-batch")]
        lower_batches: Vec<follow::DatasetBatch>,
        /// Days a lower batch must outlive the records it stamps.
        #[arg(long, default_value_t = addr::stamps::GRACE_DAYS)]
        grace_days: u64,
        /// Seconds per block of the chain, for lifetimes.
        #[arg(long, default_value_t = addr::stamps::SLOT_SECS)]
        slot_secs: u64,
        /// Blocks fetched ahead, and chunks uploaded, in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
        /// addr1: also read `trace_block` for its TRACE role (fixed for the window).
        #[arg(long)]
        traces: bool,
        /// Stop cleanly once a batch's fullest bucket is this full (a share, 0 to 1): an
        /// immutable batch refuses the chunk that overflows a bucket, mid-block. A bucket
        /// also keeps at least 16 chunks free (at most half of it, for a small batch).
        #[arg(long, default_value_t = 0.9)]
        max_fill: f64,
        /// A beacon node's REST API (e.g. http://localhost:5052), for the datasets that read
        /// the consensus layer: blocks1's period proofs and lc1.
        #[arg(long, env = "ETH2SWARM_BEACON")]
        beacon: Option<Url>,
        /// lc1, first run: the root of a finalized epoch-boundary block the light-client
        /// store starts from; updates are published from its period on (docs/lc1.md).
        #[arg(long)]
        lc1_anchor: Option<B256>,
        /// lc1: publish no summaries records, for a beacon node without Lodestar's
        /// historical_summaries endpoint (Erigon's Caplin on Gnosis Chain); bootstrap records
        /// still go out. Fixed for the window (docs/lc1-postage.md).
        #[arg(long)]
        lc1_no_summaries: bool,
        /// lc1 on Gnosis Chain: a postage batch whose PostageStamp balance an hourly postage
        /// record proves (repeatable). --rpc must answer eth_getProof at its head and
        /// debug_getRawHeader (docs/lc1-postage.md).
        #[arg(long = "lc1-postage")]
        lc1_postage: Vec<B256>,
        /// lc1 on Gnosis Chain: a JSON file naming the batches the postage records prove,
        /// each with its dataset, read again every minute, so a new or replaced batch needs
        /// no restart (docs/lc1-postage.md, *Batch lists*). With each interval's postage
        /// record a batch-list record says which batches it proves; the explorer shows that
        /// list. --lc1-postage batches the file does not name are proven besides, unlisted.
        #[arg(long)]
        lc1_postage_list: Option<std::path::PathBuf>,
        /// lc1: epochs between postage records (default: an hour, 45 on Gnosis Chain). May
        /// change between runs: a record is named by the first epoch of its interval, and the
        /// app's release names the interval it expects.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        lc1_postage_interval: Option<u64>,
        /// lc1: also a short-lived postage record every epoch, keyed by that epoch, on
        /// rolling batches the follower buys itself (--rolling-depth; docs/lc1-postage.md,
        /// *Every epoch*, and docs/rolling-batches.md). A top-up then shows once Gnosis
        /// Chain finalizes it.
        #[arg(long, requires = "rolling_depth")]
        lc1_postage_every_epoch: bool,
        /// lc1: with each interval's postage record, a fill record: how full each
        /// --lc1-postage batch is, as --bee reports it (its fullest bucket;
        /// docs/lc1-postage.md, *Fill records*). The publisher's word, not a proof.
        #[arg(long)]
        lc1_postage_fill: bool,
        /// Rolling batches (docs/rolling-batches.md).
        #[command(flatten)]
        rolling: Box<RollingArgs>,
        /// blocks1: how body and receipts files are stored (docs/blocks1.md, "Compression"),
        /// from the next block on; kept in --state. Without it, the state's (none for a new
        /// dataset, readable by every reader; zstd needs readers that know records of kind
        /// 28).
        #[arg(long, value_enum)]
        blocks1_codec: Option<blocks1::pack::Compression>,
    },
    /// Publish the address index to Swarm (docs/address-index.md): a backfill on the first
    /// run, then one slice and one head update per finalized unit, resuming from --state.
    AddrImport {
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Directory for the importer's state file.
        #[arg(long)]
        state: std::path::PathBuf,
        /// Import up to this many units (default: every finalized unit).
        #[arg(long)]
        units: Option<u64>,
        /// Keep importing newly finalized units until stopped. Without it, a run returns once
        /// the target is published and the merges it started are built.
        #[arg(long)]
        follow: bool,
        /// Start a new index (first run, no state yet). Refused if the key already has one (for
        /// an export, --out, that is checked by addr-upload before it sends anything).
        #[arg(long)]
        init: bool,
        /// With --init: the index covers the 64-block unit of this block and everything after
        /// it, instead of the whole chain. Lookups report the blocks before it as not covered.
        /// The start is fixed for the life of the index (an earlier start needs another key).
        #[arg(long)]
        from_block: Option<u64>,
        /// Also read `trace_block` (see `appearances`).
        #[arg(long)]
        traces: bool,
        /// Read TRACE from an archive node's frame index instead: a directory of A1TR files
        /// written by tools/erigon-trace-export, exact under the TRACE rule (every frame at
        /// entry). Each file must be for this chain, and each block's hash and transaction
        /// count must match the block fetched from --rpc. The files must cover every block
        /// from the index's start to --units without a gap (checked before anything is
        /// fetched), and stay: merges read imported blocks again. Not with --follow.
        #[arg(long, conflicts_with_all = ["traces", "follow"])]
        trace_index: Option<std::path::PathBuf>,
        #[command(flatten)]
        stamping: Stamping,
        /// Write everything to this directory instead of uploading it (no Bee node needed);
        /// `addr-upload` pushes it through a Bee node later. Every run of the index then
        /// passes the same directory. Keep it apart from --state.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Merges of this level and above are built in the background.
        #[arg(long, default_value_t = 6)]
        defer_level: u8,
        /// Highest slice level built (default: every level, up to the top level 16). Memory is
        /// bounded by --sort-memory-mb at any level (a busy address's spill file is written
        /// page by page, and above 1 MiB uploaded chunk by chunk; an export started before
        /// layout 3 writes it whole and refuses one above 256 MB); a lower cap bounds the time
        /// and the temporary disk one slice takes, and refuses the run once a slice would hold
        /// more: a backfill from genesis at once, an index that follows the chain when its
        /// merges reach the cap.
        #[arg(long, default_value_t = addr::layout::L_MAX)]
        max_level: u8,
        /// Directory for the sort runs of the slice being built (default: --state); they go in
        /// an `ethswarm-sort` directory of their own there. About 45 bytes per appearance of
        /// the largest slice, removed once it is built.
        #[arg(long)]
        sort_dir: Option<std::path::PathBuf>,
        /// Memory for one sort buffer, in MiB. A background merge and the newest unit can each
        /// hold one.
        #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u64).range(1..=1 << 20))]
        sort_memory_mb: u64,
        /// Minutes between checkpoints of a backfill slice while its blocks are fetched: a run
        /// after a failure continues the slice's fetch from the last one instead of from its
        /// start (a top-level slice takes hours). They cover the fetch only: a stop during the
        /// slice's build (with `--bee`, its uploads too) starts the slice over, so use `--out`
        /// for a long backfill. 0: none written (one left by an earlier run is still
        /// continued); at most a week.
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(0..=10_080))]
        checkpoint_minutes: u64,
        /// Blocks fetched, and chunks uploaded, in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
    },
    /// Dev chains only: send traffic that exercises every kind of appearance (ETH transfers,
    /// a contract, `Transfer` logs, a busy address that spills, an EIP-7702 authorization).
    DevnetActivity {
        /// Key that sends the transactions (a funded dev account).
        #[arg(long)]
        key: PrivateKeySigner,
        /// Key that signs the EIP-7702 authorization (another dev account).
        #[arg(long)]
        authority_key: PrivateKeySigner,
        /// The address that receives every transfer.
        #[arg(long)]
        busy: Address,
        /// Number of `Transfer` calls.
        #[arg(long, default_value_t = 120)]
        transfers: usize,
        /// Allow this chain ID besides the dev chains 1337 and 31337 (the command refuses
        /// any other chain).
        #[arg(long)]
        allow_chain_id: Option<u64>,
    },
    /// Upload an address-index export (`addr-import --out`) through the Bee node, in the
    /// order the importer wrote it, checking every file and SOC first. Resumes where the last
    /// upload of the directory stopped.
    AddrUpload {
        /// The export directory.
        dir: std::path::PathBuf,
        #[command(flatten)]
        stamping: Stamping,
        /// Records uploaded in parallel (between two heads).
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
        /// Upload everything again, ignoring the progress of earlier uploads.
        #[arg(long)]
        from_start: bool,
        /// Skip the check that the batches can take the upload. The check counts each chunk
        /// once per batch, but a chunk that a stopped upload already sent is counted again:
        /// for a batch within a few chunks of full it can refuse what Bee would take.
        #[arg(long)]
        no_capacity_check: bool,
    },
    /// The Bee node's postage batches: depth, the fill of the fullest bucket against its
    /// capacity, the immutable flag and the remaining lifetime (docs/address-index.md,
    /// "Lifetime").
    /// With `--export` and `--state`, which batches each of those indexes recorded. `stamps plan`
    /// sizes and prices a new batch for an export. Nothing is bought, topped up or diluted:
    /// that is the owner's action.
    #[command(args_conflicts_with_subcommands = true)]
    Stamps {
        #[command(subcommand)]
        plan: Option<StampsCommand>,
        /// An export directory (`addr-import --out`) to name the batches of: the ones its
        /// uploads recorded (repeatable).
        #[arg(long = "export")]
        exports: Vec<std::path::PathBuf>,
        /// An importer state directory (`addr-import --state`) of an index uploaded straight
        /// to Bee, to name the batches of (repeatable).
        #[arg(long = "state")]
        states: Vec<std::path::PathBuf>,
    },
    /// Look an address up in the published address index (newest first).
    AddrLookup {
        address: Address,
        /// Address of the SOC owner (the importer's key).
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Address,
        /// Chain ID used in the SOC identifiers.
        #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
        chain_id: u64,
        /// Read the head announcing this many units (default: the newest one found, aiming
        /// at the finalized block of --rpc).
        #[arg(long)]
        units: Option<u64>,
        /// Incremental sync: only what is new after this many units.
        #[arg(long, value_parser = clap::value_parser!(u64).range(0..=addr::layout::MAX_UNITS))]
        since: Option<u64>,
        /// Entries to print (all are counted).
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Compare with the address's appearances detected directly from --rpc over the same
        /// blocks (with traces if the index has them); exits with an error on any difference,
        /// or if --rpc serves another chain.
        #[arg(long)]
        against_chain: bool,
        /// With --against-chain on an index with TRACE: take TRACE from this frame index (A1TR
        /// files) instead of `trace_block`, which misses the target of a failed internal
        /// creation.
        #[arg(long, requires = "against_chain")]
        trace_index: Option<std::path::PathBuf>,
        /// With --against-chain: blocks fetched from --rpc in parallel (nuc's archive node:
        /// at most 4 beside other load).
        #[arg(long, default_value_t = 16, requires = "against_chain")]
        concurrency: usize,
    },
    /// Walk a publisher's light-client records (lc1, docs/lc1.md) the way the explorer app
    /// will: from a trusted anchor through the period updates to the newest finality record,
    /// then the newest historical summaries and their bootstrap, verifying every signature
    /// and branch.
    Lc1Check {
        /// Address of the SOC owner (the publisher's key).
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Address,
        /// The trusted anchor, `<period>:<block root>`: the block of a `summaries:<period>`
        /// record, as an app release ships it.
        #[arg(long, value_parser = parse_lc1_anchor)]
        anchor: (u64, B256),
        /// A beacon node, read for the chain's parameters only (forks, genesis, slot times).
        /// Its records it cannot forge, but it is trusted for the clock: a wrong genesis
        /// time or slot length moves which finality records count as current.
        #[arg(long, env = "ETH2SWARM_BEACON")]
        beacon: Url,
        /// The publisher writes no summaries records (`follow --lc1-no-summaries`): check
        /// the bootstrap record of the finalized header's period instead.
        #[arg(long)]
        no_summaries: bool,
        /// Also read the newest postage record (docs/lc1-postage.md) and check that it proves
        /// this batch (repeatable).
        #[arg(long)]
        postage: Vec<B256>,
        /// Also read the newest batch-list record (`follow --lc1-postage-list`,
        /// docs/lc1-postage.md, *Batch lists*), print it, and check that the postage record
        /// of its interval proves every batch it lists.
        #[arg(long)]
        postage_list: bool,
        /// Epochs between postage records, as the publisher's --lc1-postage-interval
        /// (default: an hour).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        postage_interval: Option<u64>,
    },
    /// Write lc1 period updates before a publisher's anchor (docs/lc1.md, *Backfill before
    /// the anchor*): verified as one chain from the trusted --anchor block to the committee
    /// of the publisher's trusted --trust block, from a staging directory (filled from
    /// --beacon). A dry run unless --upload; a record already there is skipped when it is
    /// identical and stops the run when it is not. Nothing at or after --trust's period is
    /// written.
    Lc1Backfill {
        /// Private key of the SOC owner (the publisher's key). Required with --upload; a dry
        /// run takes --owner instead.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: Option<PrivateKeySigner>,
        /// Address of the SOC owner, for a dry run without the key.
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Option<Address>,
        /// Execution chain ID of the records' identifiers (1: mainnet, 100: Gnosis Chain).
        #[arg(long, default_value_t = 1)]
        chain_id: u64,
        /// The staging directory: updates/<period>.ssz and bootstrap/<root>.ssz.
        #[arg(long)]
        stage: std::path::PathBuf,
        /// A beacon node to fetch what the staging directory lacks from (16 periods per
        /// request, a second apart). Not trusted: everything is verified.
        #[arg(long)]
        beacon: Option<Url>,
        /// The block the chain is verified from, `<period>:<block root>`: an epoch-boundary
        /// block whose root is trusted (proven, for example, against the publisher's
        /// summaries record).
        #[arg(long, value_parser = parse_lc1_anchor)]
        anchor: (u64, B256),
        /// The publisher's trusted block, `<period>:<block root>`: its writer's own anchor
        /// (`--lc1-anchor`), never a later block, whose records from its period on are the
        /// publisher's. The chain must reach its committee, and nothing from its period on is
        /// written. A record in the range that is there but was not written from --stage
        /// refuses an --upload (see --adopt-present). Checked only as far as the Bee node
        /// reaches the publisher's records.
        #[arg(long, value_parser = parse_lc1_anchor)]
        trust: (u64, B256),
        /// First period written (default: the anchor's).
        #[arg(long)]
        from: Option<u64>,
        /// Last period written (default: the one before --trust's).
        #[arg(long)]
        to: Option<u64>,
        /// Only fetch and verify; do not ask the Bee node.
        #[arg(long, conflicts_with = "upload")]
        verify_only: bool,
        /// Write the records. Without it, a dry run: nothing is stamped or written.
        #[arg(long)]
        upload: bool,
        /// The permanent batch the records go to. Required with --upload unless the node is
        /// bee-factory; with a dry run, checks that its buckets hold the new chunks.
        #[arg(long)]
        batch: Option<B256>,
        /// With --upload: take records in the range that are already there, identical, but
        /// were not written from --stage (another writer's, or a lost stage's) as written
        /// from here, instead of refusing. Only once checked that --trust is the publisher's
        /// own anchor.
        #[arg(long, requires = "upload")]
        adopt_present: bool,
        /// Refuse once a bucket of the batch would be this full (a share, 0 to 1).
        #[arg(long, default_value_t = 0.9, value_parser = share)]
        max_fill: f64,
    },
    /// Read a published explorer window back the way a client does and verify it: lc1 from
    /// the anchor, blocks1's end and every --every-th block (header, body, receipts), and
    /// transactions of those blocks looked up in tx1 by hash (addr1: `addr-verify`).
    ExplorerCheck {
        /// Address of the SOC owner (the follower's key).
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Address,
        /// lc1's trusted anchor, `<period>:<block root>`.
        #[arg(long, value_parser = parse_lc1_anchor)]
        anchor: (u64, B256),
        /// A beacon node, for the chain's parameters (as `lc1-check`).
        #[arg(long, env = "ETH2SWARM_BEACON")]
        beacon: Url,
        /// Read lc1 as of this Unix time instead of now: a window whose publisher has
        /// stopped has no finality record near the clock.
        #[arg(long)]
        at: Option<u64>,
        /// Check every this many blocks of the window (and its first and last).
        #[arg(long, default_value_t = 64)]
        every: u64,
        /// Transactions of each checked block looked up in tx1.
        #[arg(long, default_value_t = 4)]
        txs_per_block: usize,
    },
    /// Read the published address index back and check what one head makes a client read:
    /// every slice's buckets against its descriptor, every file against its reference, and
    /// every slice's last block against the chain (--rpc).
    AddrVerify {
        /// Address of the SOC owner (the importer's key).
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Address,
        /// Chain ID used in the SOC identifiers.
        #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
        chain_id: u64,
        /// The head announcing this many units (default: the origin's).
        #[arg(long)]
        units: Option<u64>,
    },
    /// Measure the address index with the real encoder: build every slice of levels
    /// 0..=LEVEL in the level-LEVEL window around each `--at` block and print the sizes per
    /// level as a Markdown table (nothing is uploaded).
    AddrStats {
        /// Window level (0 = one unit of 64 blocks, 8 = 16,384 blocks).
        #[arg(long, default_value_t = 5)]
        level: u8,
        /// A block in each window to measure (repeatable).
        #[arg(long = "at", required = true)]
        at: Vec<u64>,
        /// Also read `trace_block` (see `appearances`).
        #[arg(long)]
        traces: bool,
        /// Blocks fetched in parallel.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
    },
    /// Build one address-index slice in memory and print its sizes (nothing is uploaded).
    AddrSlice {
        /// Slice level (0 = one unit of 64 blocks).
        level: u8,
        /// Slice index at that level.
        index: u32,
        /// Also read `trace_block` (see `appearances`).
        #[arg(long)]
        traces: bool,
    },
    /// Build one slice of the transaction-hash index (docs/tx-index.md) from the node's
    /// blocks, read every transaction back from it, and report its sizes. Nothing is uploaded.
    /// For samples: the read-back holds every transaction and the built slice in memory,
    /// about 60 bytes per transaction (a level-9 slice at the tip, about 9 M transactions,
    /// takes about 540 MB), whatever --sort-memory-mb says.
    TxSlice {
        /// Slice level (0 = one unit of 64 blocks).
        level: u8,
        /// Slice index at that level.
        index: u32,
        /// First unit of the index the slice belongs to (0: from genesis); a slice the start
        /// falls into holds its blocks from there on.
        #[arg(long, default_value_t = 0)]
        first_unit: u64,
        /// Blocks fetched at once.
        #[arg(long, default_value_t = 8)]
        concurrency: usize,
        /// The builder's sort buffer; a slice with more transactions sorts through runs on
        /// disk (the read-back check is held in memory regardless).
        #[arg(long, default_value_t = 128, value_parser = clap::value_parser!(u64).range(1..=1 << 20))]
        sort_memory_mb: u64,
        /// Where sort runs go.
        #[arg(long, default_value_os_t = std::env::temp_dir())]
        sort_dir: std::path::PathBuf,
    },
    /// Compare an archive node's frame index (A1TR files from tools/erigon-trace-export) with
    /// `trace_block` over a block range, one block at a time: the TRACE appearances each gives.
    /// An appearance only `trace_block` has is an error; one only the index has is listed as
    /// a candidate failed internal creation, whose target `trace_block` does not name (the
    /// TRACE rule counts it). Every block's hash and transaction count are checked too.
    TraceCompare {
        /// The directory of A1TR files.
        #[arg(long)]
        trace_index: std::path::PathBuf,
        /// First block.
        #[arg(long)]
        from: u64,
        /// Last block.
        #[arg(long)]
        to: u64,
    },
    /// List the address appearances in a block (docs/address-index.md, detection rules).
    Appearances {
        /// Block number.
        number: u64,
        /// Also read `trace_block` (Erigon, Reth, Anvil; not geth): the addresses of every call
        /// frame, creations, self-destructs and rewards (no words from trace data).
        #[arg(long)]
        traces: bool,
    },
    /// RLP header sizes over a block range, grouped by fork shape (header field count).
    HeaderStats {
        #[arg(long, default_value_t = 0)]
        from: u64,
        /// Last block (inclusive). Defaults to the tip.
        #[arg(long)]
        to: Option<u64>,
        /// Sample every n-th block.
        #[arg(long, default_value_t = 1)]
        step: u64,
    },
    /// Import blocks 0..epochs*epoch_size into Swarm as SOCs plus an accumulator.
    Import {
        /// Private key of the SOC owner.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: PrivateKeySigner,
        /// Blocks per epoch (power of two; Portal/era1 use 8192).
        #[arg(long, default_value_t = 64)]
        epoch_size: u32,
        /// Number of epochs to import, starting at block 0.
        #[arg(long, default_value_t = 4)]
        epochs: u32,
        /// Postage batch ID (immutable). Required unless the Bee node is bee-factory (its
        /// GET /wallet reports chain 1337), where it defaults to the node's first usable
        /// immutable batch.
        #[arg(long)]
        batch: Option<B256>,
    },
    /// Fetch a block from Swarm and verify header and body against the trust anchor.
    Get {
        number: u64,
        #[command(flatten)]
        source: Source,
    },
    /// Fetch an epoch's header file from Swarm and verify all its headers.
    VerifyEpoch {
        epoch: u64,
        #[command(flatten)]
        source: Source,
    },
    /// Wasp: a fake Bee node for tests at scale. It serves the part of Bee's HTTP API that
    /// these tools use (chunks, SOCs, bytes, postage batches, wallet and status), stores the
    /// chunks in plain files that hold hundreds of millions of them, and simulates the batches
    /// for free. Responses can be delayed or failed at random. See docs/wasp.md.
    Wasp(wasp::Options),
    /// Copy a website from another node to --bee, chunk by chunk, so that --bee serves it
    /// under the same reference (`/bzz/<reference>/`): a Mantaray manifest and its files
    /// (with their erasure-coding parities, where the source has them), or a feed manifest
    /// and every update of its feed, after their content (an older release with a chunk on
    /// neither node is skipped and listed; with --newest-only, every older release). Chunks --bee has are not read from the source again:
    /// run it again to resume, or to pick up a new feed update.
    /// --bee must be Wasp (docs/wasp.md, "Websites"), and --batch an immutable batch there.
    BzzCopy {
        /// The node to copy from.
        #[arg(long)]
        from: Url,
        /// The postage batch on --bee to stamp the copies with.
        #[arg(long)]
        batch: B256,
        /// The manifest (or feed manifest) reference.
        reference: B256,
        /// For a feed, copy the newest release's content only (the updates all the same): for
        /// a feed whose older releases are not wanted, or one of whose content keeps failing.
        /// A release skipped so is not copied by a later run either.
        #[arg(long)]
        newest_only: bool,
    },
    /// The control index (docs/control-index.md): which contracts an address can act on:
    /// Safes it owns with others, proxies it is the admin of, contracts whose `owner()` it is.
    Control {
        #[command(subcommand)]
        command: control1::cli::Command,
    },
    /// The catalog feed: where the datasets are and what each covers, for any app
    /// (docs/catalog-feed.md). Builds, checks, publishes and reads it.
    Catalog {
        #[command(subcommand)]
        command: catalog::Command,
    },
    /// Writes a small blocks1 catalogue whose blocks fail verification, one per check the
    /// explorer makes, under test keys of its own, to a test node only (Wasp, bee-factory), and
    /// reads every case back (docs/bad-blocks.md).
    BadBlocks(bad_blocks::Args),
    /// Uploads a website (a directory) chunk by chunk with a manifest built here, so that Wasp,
    /// which takes no /bzz uploads, and Bee alike serve it under the same reference, and with
    /// --key and --feed-topic points that sequence feed at it (docs/wasp.md, "Publishing a
    /// site"). Names starting with `.` are left out. A rerun is a resume: no feed update is
    /// written when the newest already names the site.
    SitePublish {
        /// The site's directory.
        dir: std::path::PathBuf,
        /// The postage batch (immutable) on --bee. Required unless --dry-run.
        #[arg(long, required_unless_present = "dry_run")]
        batch: Option<B256>,
        /// The index document, a file of the site.
        #[arg(long, default_value = "index.html")]
        index_document: String,
        /// The error document, a file of the site.
        #[arg(long)]
        error_document: Option<String>,
        /// The feed's topic, as a string (bee-js's Topic.fromString). Needs --key.
        #[arg(long, requires = "key")]
        feed_topic: Option<String>,
        /// Private key of the feed's owner; used only with --feed-topic.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: Option<PrivateKeySigner>,
        /// Print the references only; nothing is sent to a node.
        #[arg(long)]
        dry_run: bool,
    },
    /// Local web UI to inspect SOCs, blocks, epochs, raw references and the address index on
    /// Swarm nodes, and a node's wallet, chequebook and postage batches (read only).
    Serve {
        /// Address to listen on. The UI has no authentication: anything else than loopback
        /// lets whoever reaches the address read the configured nodes through it, their
        /// balances included.
        /// `0.0.0.0:8090` listens on every address.
        #[arg(long, default_value = "127.0.0.1:8090")]
        listen: std::net::SocketAddr,
        /// Listen on this machine's Tailscale IPv4 address instead (the port from --listen),
        /// not on the LAN or loopback addresses, and accept its MagicDNS name as Host. On
        /// Linux a host on the same LAN can still route to that address unless a host firewall
        /// drops it: the bind alone does not make the UI tailnet-only.
        #[arg(long)]
        tailscale: bool,
        /// Further hosts the UI is opened by (repeatable), as `name`, `name:port`, `ip` or
        /// `ip:port`: a DNS name of this machine, a port forward (`localhost:9000` for
        /// `ssh -L 9000:…`), a proxy (`name:443`). The port defaults to the listen port. The
        /// address listened on needs no entry, nor does any IP address on the listen port when
        /// listening on every address; unknown names are refused (DNS rebinding).
        #[arg(long = "allow-host")]
        allow_hosts: Vec<String>,
        /// Nodes to read from, as `name=url` (repeatable). Defaults to antd on :1733 and the
        /// bee-factory nodes.
        #[arg(long = "node", value_parser = inspect::parse_node)]
        nodes: Vec<inspect::Node>,
        /// Default SOC owner shown in the UI.
        #[arg(long, env = "ETH2SWARM_OWNER")]
        owner: Option<Address>,
        /// Default chain ID shown in the UI.
        #[arg(long, env = "ETH2SWARM_CHAIN_ID", default_value_t = 1)]
        chain_id: u64,
        /// Default pinned trust anchor shown in the UI.
        #[arg(long, env = "ETH2SWARM_ANCHOR")]
        anchor: Option<B256>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Logs go to stderr: stdout carries the commands' output (e.g. addr-stats' Markdown).
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let rpc_timeout = std::time::Duration::from_secs(cli.rpc_timeout);
    chain::set_rpc_timeout(rpc_timeout);
    let provider = chain::http_provider(cli.rpc.clone(), rpc_timeout)?;
    if let Some(url) = &cli.receipts_rpc {
        addr::fetch::set_receipts_rpc(url.clone())?;
    }
    let bee = Bee::new(cli.bee.clone())?.with_token(cli.bee_token.as_deref())?;

    match cli.command {
        Command::State1Dump {
            geth,
            datadir,
            block,
            out,
            state_root,
        } => {
            let s = state1::dump::run(&geth, &datadir, block, &out, state_root)?;
            println!(
                "dumped {} accounts of block {block} (state root {})",
                s.accounts,
                s.root.map_or("unknown".to_string(), |r| r.to_string())
            );
        }
        Command::State1StorageStats {
            db,
            top,
            cache_mib,
            records,
        } => {
            anyhow::ensure!(db.exists(), "no storage database at {}", db.display());
            let store = state1::storage::Store::open_quick_repair(&db, cache_mib << 20)?;
            let started = std::time::Instant::now();
            if records {
                let mut c = state1::storage_base::Counts::default();
                let mut seen = 0u32;
                c.next_bucket = state1::storage_base::base_objects(
                    &store,
                    0,
                    state1::storage_base::ACCOUNT_BUCKETS,
                    || {
                        seen += 1;
                        if seen.is_multiple_of(1 << 18) {
                            eprintln!("{seen} buckets, {:.0} s", started.elapsed().as_secs_f64());
                        }
                        true
                    },
                    &mut |o| {
                        c.add(&o);
                        Ok(())
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&c)?);
                return Ok(());
            }
            let stats = state1::storage_stats::measure(&store, top, |n| {
                eprintln!("{n} contracts, {:.0} s", started.elapsed().as_secs_f64())
            })?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
        }
        Command::State1CodeStage {
            erigon_work,
            dump,
            out,
            chain,
            hours,
        } => {
            anyhow::ensure!(hours > 0.0 && hours <= 8.0, "--hours is at most 8");
            let e: state1::erigon::ErigonState = serde_json::from_slice(
                &std::fs::read(erigon_work.join("state.json"))
                    .context("the Erigon dump's state")?,
            )?;
            anyhow::ensure!(
                e.done,
                "the Erigon dump in {} is not done",
                erigon_work.display()
            );
            let d = state1::dump::DumpState::load(&dump)?
                .with_context(|| format!("{} has no state file", dump.display()))?;
            let spec = state1::code_stage::CodeSpec {
                chain,
                block: d.block,
                state_root: d.root.context("the dump has no state root")?,
                erigon_block: e.block,
                erigon_code_len: e.code_len,
            };
            let s = state1::code_stage::stage(
                &provider.clone().erased(),
                &erigon_work.join("code.bin"),
                &dump,
                &out,
                spec,
                hours,
            )
            .await?;
            if s.done {
                println!(
                    "code of block {} staged in {}: {} records, {} chunks, {} too long{}",
                    d.block,
                    out.display(),
                    s.records,
                    s.chunks,
                    s.too_long.len(),
                    if s.too_long.is_empty() {
                        ""
                    } else {
                        " (see code-build.json)"
                    }
                );
            } else {
                println!("stopped staging the code; run again to go on");
            }
        }
        Command::State1StorageStage {
            db,
            out,
            chain,
            block,
            cache_mib,
            hours,
        } => {
            anyhow::ensure!(hours > 0.0 && hours <= 8.0, "--hours is at most 8");
            anyhow::ensure!(db.exists(), "no storage database at {}", db.display());
            // Quick repair: a stop that is not this command's own (a kill, a reboot) costs a
            // quick repair at the next open, not a full one. A full repair (a database last
            // written without it) is a step of its own, so no step is a repair and 8 hours.
            let store = state1::storage::Store::open_quick_repair(&db, cache_mib << 20)?;
            if store.repaired() {
                println!("stopped after the database repair; run again to go on");
                return Ok(());
            }
            anyhow::ensure!(
                store.meta("checked")? == Some(block),
                "the storage in {} has not passed state1-storage's root check at block {block}",
                db.display()
            );
            let s = state1::storage_stage::stage(&store, &out, chain, block, hours)?;
            if s.done {
                println!(
                    "storage of block {block} staged in {}: {}",
                    out.display(),
                    serde_json::to_string(&s.counts)?
                );
            } else {
                println!(
                    "stopped staging the storage at account bucket {}; run again to go on",
                    s.counts.next_bucket
                );
            }
        }
        Command::State1StorageBackfill {
            db,
            slices,
            base,
            to,
            erigon,
            cache_mib,
            key,
            out,
            ahead,
            hours,
            cheapest_chunk_counts,
            reuse_held_nodes,
            switches_of,
        } => {
            anyhow::ensure!(hours > 0.0 && hours <= 8.0, "--hours is at most 8");
            let chain = 1;
            std::fs::create_dir_all(&slices)?;
            anyhow::ensure!(db.exists(), "no storage database at {}", db.display());
            let erigon = chain::http_provider(erigon, rpc_timeout)?.erased();
            // One run per directory and database (redb locks its own file, the slices theirs).
            let store = state1::storage::Store::open_quick_repair(&db, cache_mib << 20)?;
            // A full repair is a step of its own, as in state1-storage-stage.
            if store.repaired() {
                println!("stopped after the database repair; run again to go on");
                return Ok(());
            }
            let start = std::time::Instant::now();
            // A block that is reorganized away would stay in the only copy of the database.
            if store.block()?.is_none_or(|n| n < to) {
                let mut tries = 10;
                // After a reboot Erigon may not answer, or name no final block, for a while.
                let last = loop {
                    let answer = erigon.get_block(alloy::eips::BlockId::finalized()).await;
                    let why = match answer {
                        Ok(Some(b)) => break b.header.number,
                        Ok(None) => anyhow::anyhow!("it names none"),
                        Err(e) => e.into(),
                    };
                    tries -= 1;
                    if tries == 0 {
                        return Err(why.context("asking Erigon for its last final block"));
                    }
                    println!("no final block from Erigon yet ({why:#}); asking again in a minute");
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                };
                state1::storage_backfill::check_final(to, last)?;
            }
            let mut side = state1::storage_slices::StorageSlices::open(&slices, chain, base)?;
            side.check_not_handed()?;
            if let Some(work) = switches_of {
                side.make_like(state1::follow::storage_past(&work)?)?;
            }
            if cheapest_chunk_counts {
                side.take_cheapest_counts()?;
            }
            if reuse_held_nodes {
                side.reuse_held_nodes()?;
            }
            let meta = addr::export::ExportMeta::for_dataset("state1", chain, key.address());
            let resume = std::fs::read_to_string(slices.join("export.len"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                // Stopped before the first save: nothing of the export counts yet.
                .or_else(|| addr::export::unsaved(&out.join("state1")).then_some(0));
            let log = addr::export::ExportLog::open(&out.join("state1"), &meta, resume)?;
            let sink = sink::Sink::dir(log, key.clone());
            let rt = tokio::runtime::Handle::current();
            let done = tokio::task::spawn_blocking(move || {
                let mut o = state1::follow_run::SinkOut::new(rt.clone(), sink, &slices);
                let done = state1::storage_backfill::run(
                    &rt,
                    &store,
                    &mut side,
                    erigon,
                    (chain, base),
                    to,
                    hours - start.elapsed().as_secs_f64() / 3600.0,
                    ahead,
                    &mut o,
                )?;
                println!(
                    "storage slices up to block {}: {:?}; {} records written in this run",
                    side.merged().0,
                    side.stored(),
                    o.sent
                );
                Ok::<_, anyhow::Error>(done)
            })
            .await??;
            if !done {
                println!("stopped after {hours} hours; run again to go on");
            }
        }
        Command::State1Storage {
            db,
            erigon_work,
            to,
            check,
            state_root,
            cache_mib,
            hours,
            wipe_absent,
        } => {
            anyhow::ensure!(hours > 0.0 && hours <= 8.0, "--hours is at most 8");
            let state: state1::erigon::ErigonState = serde_json::from_slice(
                &std::fs::read(erigon_work.join("state.json"))
                    .context("the Erigon dump's state")?,
            )?;
            anyhow::ensure!(
                state.done,
                "the Erigon dump in {} is not done",
                erigon_work.display()
            );
            // The step's clock starts before the open: a full repair (hours on a large
            // database) is part of the step's 8 hours.
            let start = std::time::Instant::now();
            let left = |start: std::time::Instant| hours - start.elapsed().as_secs_f64() / 3600.0;
            // --wipe-absent acts in the check only: a run that does not reach it says so.
            let not_applied = |why: &str| {
                if wipe_absent {
                    println!("--wipe-absent: not applied, {why}");
                }
            };
            let before = "this run ends before the check";
            let store = state1::storage::Store::open_quick_repair(&db, cache_mib << 20)?;
            // Its replay does not keep the forms, which storage slices are cut by. A finished
            // run started again changes nothing.
            let finished = store.block()? == Some(to) && store.meta("checked")? == Some(to);
            anyhow::ensure!(
                finished || store.meta("forms")?.is_none(),
                "{} lists the contracts' forms (state1-storage-backfill or state1-follow \
                 works on it): only those two can move it on",
                db.display()
            );
            // At the replay's end already, without a repair first: this run is the check's.
            let check_run = store.block()? == Some(to) && !store.repaired();
            // Only after a repair: it saves the allocator state, so the next open is quick
            // and the next step makes progress.
            if store.repaired() && left(start) <= 0.0 {
                not_applied(before);
                println!("stopped after the database repair; run again to go on");
                return Ok(());
            }
            if !state1::storage_replay::load(
                &store,
                &erigon_work.join("storage.bin"),
                state.storage_len,
                (state.block, state.block_hash),
                left(start),
            )? {
                not_applied(before);
                println!("stopped loading the storage dump; run again to go on");
                return Ok(());
            }
            let (contracts, slots, subs) = store.counts()?;
            eprintln!(
                "storage of block {} loaded: {contracts} contracts, {slots} slots, {subs} cached subtrees",
                state.block
            );
            let erigon = provider.clone().erased();
            if !state1::storage_replay::replay(&store, erigon, to, left(start)).await? {
                not_applied(before);
                println!(
                    "stopped the replay at block {}; run again to go on",
                    store.block()?.unwrap_or(0)
                );
                return Ok(());
            }
            anyhow::ensure!(
                store.block()? == Some(to),
                "the storage in {} is at block {:?}, not {to}",
                db.display(),
                store.block()?
            );
            if store.meta("checked")? == Some(to) {
                not_applied("the storage is checked already");
                println!(
                    "the storage of block {to} in {} is checked already",
                    db.display()
                );
                return Ok(());
            }
            // The check is one pass over every root and the dump: about an hour; it is
            // left to the next run when this one loaded, replayed or repaired and has less
            // left. A run that began at the replay's end runs it, whatever --hours says (a
            // step that deferred it would defer it on every run): such a step is the check's.
            if !check_run && left(start) < 1.5f64.min(hours) {
                not_applied(before);
                println!("stopped before the root check; run again to go on");
                return Ok(());
            }
            let n = state1::storage_replay::check(&store, &check, state_root, wipe_absent)?;
            store.commit(&Default::default(), &[("checked", to)])?;
            println!(
                "the storage of block {to} is in {}: {n} contracts, every root checked",
                db.display()
            );
        }
        Command::State1DumpErigon {
            block,
            work,
            out,
            hours,
        } => {
            let s = state1::erigon::run(&provider, block, &work, &out, hours).await?;
            println!(
                "{} the dump of block {block}: {} accounts, {} with storage ({} of them without code) with {} slots, {} codes{}",
                if s.done { "finished" } else { "stopped" },
                s.accounts,
                s.contracts,
                s.codeless_with_storage,
                s.slots,
                s.codes,
                match (s.done, s.next) {
                    (true, _) => String::new(),
                    (false, Some(a)) => format!("; run again to go on from {a}"),
                    (false, None) => "; run again to sort them".to_string(),
                }
            );
        }
        Command::State1DumpDev {
            addresses,
            block,
            out,
        } => {
            let text = std::fs::read_to_string(&addresses)
                .with_context(|| format!("reading {}", addresses.display()))?;
            let list = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| l.parse().with_context(|| format!("address {l}")))
                .collect::<Result<Vec<Address>>>()?;
            let s = state1::dump::from_rpc(&provider, &list, block, &out).await?;
            println!(
                "dumped {} accounts of block {block} (state root {})",
                s.accounts,
                s.root.map_or("unknown".to_string(), |r| r.to_string())
            );
        }
        Command::State1Upload {
            dir,
            key,
            batch,
            concurrency,
        } => {
            let s = state1::upload::upload(&provider, &bee, &dir, key, batch, concurrency).await?;
            println!(
                "state1 base of block {} uploaded under owner {} with batch {}: {} records, {} \
                 fetched back",
                s.spec.block, s.owner, s.batch, s.stored, s.checked
            );
        }
        Command::State1UploadStorage {
            dir,
            key,
            batch,
            concurrency,
            allow_too_long,
        } => {
            let s = state1::upload_storage::upload_storage(
                &bee,
                &dir,
                key,
                batch,
                concurrency,
                allow_too_long,
            )
            .await?;
            println!(
                "state1 storage and code uploaded under owner {} with batch {}: {} objects, {} \
                 fetched back",
                s.owner, s.batch, s.stored, s.checked
            );
        }
        Command::StateGet {
            what:
                StateGetCommand::Account {
                    address,
                    owner,
                    chain_id,
                },
        } => {
            let r = state1::get::account(&provider, &bee, owner, chain_id, address).await?;
            println!(
                "state1 base of block {} ({}), state root {}",
                r.origin.block, r.origin.block_hash, r.state_root
            );
            match r.account {
                Some(a) => println!(
                    "account {address}: nonce {}, balance {} wei, storage root {}, code hash {}",
                    a.nonce, a.balance, a.storage_root, a.code_hash
                ),
                None => println!("account {address}: absent (proved)"),
            }
        }
        Command::State1Build {
            dump,
            out,
            chain_id,
            block,
            block_hash,
            state_root,
            flat,
        } => {
            let spec = state1::base::BaseSpec {
                chain: chain_id,
                block,
                block_hash,
                state_root,
                mainnet_cut: !flat,
            };
            let s = state1::base::build(&dump, &out, &spec)?;
            println!(
                "state1 base of block {block} staged in {}: {} accounts, {} bucket and node records, {} split buckets; root {state_root} checked",
                out.display(),
                s.accounts,
                s.records,
                s.splits
            );
        }
        Command::State1Follow {
            work,
            base,
            dump,
            erigon,
            geth,
            storage,
            storage_slices,
            pack_small_codes,
            cache_mib,
            key,
            batch,
            out,
            concurrency,
            cheapest_chunk_counts,
            reuse_held_nodes,
            merge_rate,
        } => {
            // One follower per working copy: two would write its files from diverging states.
            // The lock lives to the end of this arm, the whole run.
            let (_lock, copy) =
                state1::disk::Disk::open_locked(&work, base.as_deref(), dump.as_deref())?;
            let chain = copy.state.chain;
            let sink = match (&out, batch) {
                (Some(dir), _) => {
                    let meta =
                        addr::export::ExportMeta::for_dataset("state1", chain, key.address());
                    let resume = std::fs::read_to_string(work.join("export.len"))
                        .ok()
                        .and_then(|s| s.trim().parse().ok());
                    let log = addr::export::ExportLog::open(&dir.join("state1"), &meta, resume)?;
                    sink::Sink::dir(log, key.clone())
                }
                (None, Some(batch)) => {
                    let stamps = addr::stamps::Stamps::open(
                        bee.clone(),
                        batch,
                        vec![],
                        addr::stamps::GRACE_DAYS,
                        addr::stamps::SLOT_SECS,
                    )
                    .await?;
                    sink::Sink::bee(
                        bee.clone(),
                        std::sync::Arc::new(stamps),
                        key.clone(),
                        concurrency,
                    )
                }
                (None, None) => anyhow::bail!("--batch or --out"),
            };
            let trace = chain::http_provider(erigon, rpc_timeout)?.erased();
            let proof = chain::http_provider(geth, rpc_timeout)?.erased();
            let rt = tokio::runtime::Handle::current();
            // Without quick repair (`Store::open_quick_repair`): with a durable commit per
            // block it would write the allocator state of the whole file each block. A crash
            // then costs a full repair on the next start (hours at 180 GB); which of the two
            // the follower takes is the owner's decision (PR 155).
            let store = state1::storage::Store::open(&storage, cache_mib << 20)?;
            // Checked at the copy's base: the follower moves the storage on from there
            // itself, and a check at another block says nothing of this one.
            let base = state1::follow::WorkCopy::base(&copy);
            anyhow::ensure!(
                store.meta("checked")? == Some(base),
                "the storage in {} has not passed state1-storage's root check at block {base}",
                storage.display()
            );
            let (copy_n, copy_hash) = state1::follow::WorkCopy::block(&copy);
            match store.at()? {
                Some((n, h)) if n == copy_n && h == copy_hash => {}
                // Finalized in the storage, not yet in the copy: the follower finalizes it again.
                Some((n, _)) if n == copy_n + 1 => {}
                other => anyhow::bail!(
                    "the storage in {} is at {other:?}, the working copy at block {copy_n} ({copy_hash})",
                    storage.display()
                ),
            }
            // Its forms and diffs would not follow the blocks, and storage could not be
            // published again without a new backfill.
            anyhow::ensure!(
                storage_slices.is_some() || store.meta("forms")?.is_none(),
                "the storage in {} lists the contracts' forms, as state1-storage-backfill \
                 leaves it: --storage-slices is missing (to follow accounts only, take a copy \
                 without them)",
                storage.display()
            );
            let tries = match storage_slices {
                Some(_) => state1::storage_tries::Tries::with_slices(store)?,
                None => state1::storage_tries::Tries::new(store),
            };
            let slices = storage_slices
                .map(|dir| state1::storage_slices::StorageSlices::open(&dir, chain, base))
                .transpose()?;
            let src = state1::rpc_source::RpcSource::new(rt.clone(), trace, proof, chain, tries)?;
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            {
                // Ctrl-C or SIGTERM (systemd's stop): a kill would cost a full repair of the
                // storage database at the next start.
                let mut signals = stop::StopSignals::new()
                    .context("installing the Ctrl-C and SIGTERM handlers")?;
                let stop = stop.clone();
                tokio::spawn(async move {
                    if !signals.next().await {
                        return;
                    }
                    // The flag first: a log write that fails (a pipe whose reader the same
                    // SIGTERM ended) must not keep the step from seeing it.
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    // Later signals are taken and ignored: stopping mid-step costs a full
                    // repair of the storage database, so only SIGKILL does that.
                    tracing::info!(
                        "state1 follow: stopping after the current step (later signals are \
                         ignored; SIGKILL stops at once, and the next start then repairs the \
                         storage database)"
                    );
                });
            }
            let switches = state1::follow_run::Switches {
                pack_codes: pack_small_codes,
                cheapest_counts: cheapest_chunk_counts,
                reuse_held_nodes,
            };
            tokio::task::spawn_blocking(move || {
                let mut o = state1::follow_run::SinkOut::new(rt, sink, &work);
                state1::follow_run::run(
                    &work, copy, slices, src, &mut o, switches, merge_rate, stop,
                )
            })
            .await??;
        }
        Command::State1Select { from, out, nibble } => {
            let (s, sel) = state1::select::select(&from, &out, nibble)?;
            println!(
                "state1 part of nibble {nibble:x} of the base of block {} staged in {}: {} \
                 buckets, {} node records, {} path records",
                s.spec.block,
                out.display(),
                sel.buckets,
                sel.nodes,
                sel.paths
            );
        }
        Command::CheckpointTable {
            out,
            extend: Some(from),
            top,
            top_hash,
            concurrency,
            cross_check,
            ..
        } => {
            let meta = checkpoints::extend(&checkpoints::ExtendOptions {
                rpc: cli.rpc.to_string(),
                from,
                out,
                top,
                top_hash,
                concurrency,
                cross_check: cross_check.as_ref().map(|u| u.to_string()),
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&meta)?);
        }
        Command::CheckpointTable {
            out,
            extend: None,
            top,
            top_hash,
            genesis_hash,
            concurrency,
            cross_check,
        } => {
            let meta = checkpoints::build(&checkpoints::Options {
                rpc: cli.rpc.to_string(),
                out: out.clone(),
                top,
                top_hash,
                genesis: genesis_hash,
                concurrency,
                cross_check: cross_check.as_ref().map(|u| u.to_string()),
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&meta)?);
        }
        Command::Tip => {
            let chain_id = provider.get_chain_id().await.context("querying chain id")?;
            let block = provider
                .get_block_by_number(alloy::eips::BlockNumberOrTag::Latest)
                .await
                .context("querying latest block")?
                .context("chain returned no latest block")?;
            println!("RPC:        {}", cli.rpc);
            println!("Chain ID:   {chain_id}");
            println!("Tip:        #{}", block.header.number);
            println!("Block hash: {}", block.header.hash);
            println!("Timestamp:  {}", block.header.timestamp);
        }
        Command::Block { number } => {
            let block = provider
                .get_block_by_number(number.into())
                .await
                .with_context(|| format!("querying block {number}"))?
                .with_context(|| format!("block {number} not found"))?;
            println!("RPC:        {}", cli.rpc);
            println!("Number:     #{}", block.header.number);
            println!("Hash:       {}", block.header.hash);
            println!("Parent:     {}", block.header.parent_hash);
            println!("Timestamp:  {}", block.header.timestamp);
            println!("Txs:        {}", block.transactions.len());
            println!("Gas used:   {}", block.header.gas_used);
        }
        Command::Head {
            key,
            state,
            beacon,
            batch,
            poll_ms,
            concurrency,
            max_fill,
            blocks1_codec,
            addr_tip,
        } => {
            let args = head::HeadArgs {
                state,
                beacon: beacon.to_string(),
                batch,
                poll: std::time::Duration::from_millis(poll_ms.max(200)),
                concurrency,
                max_fill,
                grace_days: addr::stamps::GRACE_DAYS,
                slot_secs: addr::stamps::SLOT_SECS,
                codec: blocks1_codec,
                addr_tip,
            };
            head::cli(&provider, &bee, &key, args).await?;
        }
        Command::Follow {
            key,
            state,
            datasets,
            from,
            to,
            out,
            batches,
            lower_batches,
            grace_days,
            slot_secs,
            concurrency,
            traces,
            max_fill,
            beacon,
            end,
            lc1_anchor,
            lc1_no_summaries,
            lc1_postage,
            lc1_postage_list,
            lc1_postage_interval,
            lc1_postage_every_epoch,
            lc1_postage_fill,
            rolling,
            blocks1_codec,
        } => {
            let RollingArgs {
                rolling_depth,
                rolling_days,
                rolling_label,
                rolling_renew_days,
                rolling_renew_fill,
                rolling_max_day,
                rolling_max_month,
                rolling_floor,
                rolling_min_gap_hours,
                rolling_block_secs,
            } = *rolling;
            let rolling = match rolling_depth {
                None => None,
                Some(depth) => {
                    let settings = rolling::Settings {
                        depth,
                        days: rolling_days.context("--rolling-days")?,
                        label: rolling_label.unwrap_or_default(),
                        per_day: rolling_max_day
                            .as_deref()
                            .map(rolling::parse_bzz)
                            .transpose()?,
                        per_month: rolling_max_month
                            .as_deref()
                            .map(rolling::parse_bzz)
                            .transpose()?,
                        floor: rolling::parse_bzz(&rolling_floor)?,
                        renew_days: rolling_renew_days,
                        renew_fill: rolling_renew_fill,
                        block_secs: rolling_block_secs,
                        min_gap_hours: rolling_min_gap_hours,
                    };
                    settings.check()?;
                    Some(settings)
                }
            };
            ensure!(
                datasets.iter().any(|d| d == "lc1")
                    || (lc1_anchor.is_none()
                        && !lc1_no_summaries
                        && lc1_postage.is_empty()
                        && lc1_postage_list.is_none()),
                "--lc1-anchor, --lc1-no-summaries, --lc1-postage and --lc1-postage-list are for \
                 the lc1 dataset, which --datasets does not name"
            );
            // What `requires = "lc1_postage"` said before --lc1-postage-list: these need
            // postage records, from either.
            ensure!(
                !lc1_postage.is_empty()
                    || lc1_postage_list.is_some()
                    || (lc1_postage_interval.is_none()
                        && !lc1_postage_every_epoch
                        && !lc1_postage_fill),
                "--lc1-postage-interval, --lc1-postage-every-epoch and --lc1-postage-fill need \
                 --lc1-postage or --lc1-postage-list"
            );
            ensure!(
                datasets.iter().any(|d| d == "blocks1") || blocks1_codec.is_none(),
                "--blocks1-codec is for the blocks1 dataset, which --datasets does not name"
            );
            let args = follow::FollowArgs {
                datasets,
                state_dir: state,
                init_from: from,
                to,
                end,
                out,
                batches,
                lower_batches,
                grace_days,
                slot_secs,
                concurrency,
                traces,
                max_fill,
                beacon,
                lc1_anchor,
                lc1_options: lc1::dataset::Options {
                    no_summaries: lc1_no_summaries,
                    postage: lc1_postage,
                    postage_list: lc1_postage_list,
                    postage_interval: lc1_postage_interval,
                    postage_every_epoch: lc1_postage_every_epoch,
                    postage_fill: lc1_postage_fill,
                },
                rolling,
                blocks1_codec,
            };
            let s = follow::cli(&provider, &bee, &key, args).await?;
            println!(
                "Follower of owner {} on chain {}: blocks {}..={}",
                s.owner,
                s.chain_id,
                s.from,
                s.last.map_or("(none yet)".into(), |(n, _)| n.to_string())
            );
            for (name, d) in &s.datasets {
                if !d.batches.is_empty() {
                    println!("  {name} batches: {:?}", d.batches);
                }
            }
        }
        Command::AddrImport {
            key,
            state,
            units,
            follow,
            init,
            from_block,
            traces,
            trace_index,
            stamping,
            out,
            defer_level,
            max_level,
            concurrency,
            sort_dir,
            sort_memory_mb,
            checkpoint_minutes,
        } => {
            let opts = addr::import::ImportOptions {
                state_dir: state,
                units,
                follow,
                init,
                from_block,
                traces,
                trace_index,
                batch: stamping.batch,
                lower_batches: stamping.lower_batches,
                grace_days: stamping.grace_days,
                slot_secs: stamping.slot_secs,
                out,
                defer_level,
                max_level,
                concurrency,
                sort_dir,
                sort_buffer: usize::try_from(sort_memory_mb << 20)?,
                checkpoint_every: (checkpoint_minutes > 0)
                    .then(|| std::time::Duration::from_secs(checkpoint_minutes * 60)),
            };
            let s = addr::import::run(&provider, &bee, &key, opts).await?;
            println!(
                "Address index of owner {} on chain {}: {} units, head update {}",
                s.owner, s.chain_id, s.units, s.head_index
            );
            print_batches(&s.batches, s.fell_back, "slices and heads", "lower slices");
        }
        Command::DevnetActivity {
            key,
            authority_key,
            busy,
            transfers,
            allow_chain_id,
        } => {
            let a = devnet::run(
                cli.rpc.clone(),
                key,
                authority_key,
                busy,
                transfers,
                allow_chain_id,
            )
            .await?;
            println!(
                "Activity in blocks {}..={}: {} transactions, emitter {}, busy {}, authority {}, \
                 failed creation {}",
                a.first_block,
                a.last_block,
                a.transactions,
                a.emitter,
                a.busy,
                a.authority.map_or("none".to_string(), |x| x.to_string()),
                a.failed_creation
            );
        }
        Command::Stamps {
            plan: None,
            exports,
            states,
        } => stamps::list(&bee, &exports, &states).await?,
        Command::Stamps {
            plan:
                Some(StampsCommand::Plan {
                    dir,
                    days,
                    max_fill,
                    block_secs,
                    label,
                }),
            ..
        } => {
            stamps::plan(
                &bee,
                &dir,
                &stamps::PlanOptions {
                    days,
                    max_fill,
                    block_secs,
                    label,
                },
            )
            .await?
        }
        Command::AddrUpload {
            dir,
            stamping,
            concurrency,
            from_start,
            no_capacity_check,
        } => {
            let batches = addr::export::Batches {
                permanent: stamping.batch,
                lower: stamping.lower_batches,
                grace_days: stamping.grace_days.unwrap_or(addr::stamps::GRACE_DAYS),
                slot_secs: stamping.slot_secs.unwrap_or(addr::stamps::SLOT_SECS),
                skip_capacity_check: no_capacity_check,
            };
            let s = addr::export::upload(&bee, batches, &dir, concurrency, from_start).await?;
            println!(
                "Uploaded the export of owner {} on chain {}: {} files, {} chunks of large \
                 files, {} SOCs, {} heads ({} of {} bytes)",
                s.owner, s.chain_id, s.files, s.chunks, s.socs, s.heads, s.offset, s.committed
            );
            print_batches(
                &s.batches,
                s.fell_back,
                "records",
                "records of lower slices",
            );
        }
        Command::AddrLookup {
            address,
            owner,
            chain_id,
            units,
            since,
            limit,
            against_chain,
            trace_index,
            concurrency,
        } => {
            addr_lookup(
                &provider,
                &bee,
                (address, owner, chain_id),
                units,
                since,
                limit,
                against_chain.then_some((trace_index.as_deref(), concurrency)),
            )
            .await?;
        }
        Command::Lc1Check {
            owner,
            anchor,
            beacon,
            no_summaries,
            postage,
            postage_list,
            postage_interval,
        } => {
            ensure!(
                !postage.is_empty() || postage_list || postage_interval.is_none(),
                "--postage-interval needs --postage or --postage-list"
            );
            let spec = lc1::source::BeaconApi::new(beacon.as_str())?
                .chain_spec()
                .await?;
            let reader = lc1::read::Reader {
                bee: bee.clone(),
                owner,
                chain_id: spec.chain_id,
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let now_slot = spec.slot_at(now).context("the chain has not started")?;
            let options = lc1::read::CheckOptions {
                summaries: !no_summaries,
                postage,
                postage_list,
                postage_interval,
            };
            let walk =
                lc1::read::check_with(&reader, &spec, anchor, now_slot, &options, &mut |line| {
                    println!("{line}")
                })
                .await?;
            // Without summaries no closed period is checked: said so, not "0".
            let closed = if no_summaries {
                "no summaries checked".to_string()
            } else {
                format!("{} closed periods", walk.closed_periods)
            };
            println!(
                "lc1 of {owner} on chain {} verified: {} period updates, finalized slot {} \
                 (block {}), {closed}",
                spec.chain_id, walk.updates, walk.finalized_slot, walk.finalized_root,
            );
        }
        Command::Lc1Backfill {
            key,
            owner,
            chain_id,
            stage,
            beacon,
            anchor,
            trust,
            from,
            to,
            verify_only,
            upload,
            batch,
            adopt_present,
            max_fill,
        } => {
            let spec = lc1::source::ChainSpec::known(chain_id)
                .with_context(|| format!("no lc1 parameters for chain {chain_id}"))?;
            // A --key and an --owner that disagree are refused at once; an owner is needed
            // only past --verify-only.
            if let (Some(k), Some(o)) = (&key, owner) {
                ensure!(
                    k.address() == o,
                    "--owner {o} is not the key's address {}",
                    k.address()
                );
            }
            let owner = key.as_ref().map(|k| k.address()).or(owner);
            let plan = lc1::backfill::Plan::new(anchor, trust, from, to)?;
            let stage = lc1::backfill::Stage::new(&stage);
            // A run that writes into the staging directory holds it (a fetch, an upload).
            let _lock = if beacon.is_some() || upload {
                Some(stage.lock()?)
            } else {
                None
            };
            if let Some(beacon) = &beacon {
                let api = lc1::source::BeaconApi::new(beacon.as_str())?;
                let node = api.chain_spec().await?;
                ensure!(
                    node.chain_id == chain_id,
                    "the beacon node is of chain {}, not {chain_id}",
                    node.chain_id
                );
                let n = stage.fill(&spec, &api, &plan).await?;
                println!("fetched {n} files");
            }
            let records = lc1::backfill::verify(&spec, &stage, &plan)?;
            println!(
                "verified: periods {} to {} from the anchor {} reach the committee of the \
                 trusted block {} (period {}); {} records for periods {} to {}",
                plan.anchor.0,
                plan.trust.0 - 1,
                plan.anchor.1,
                plan.trust.1,
                plan.trust.0,
                records.len(),
                plan.from,
                plan.to
            );
            if verify_only {
                return Ok(());
            }
            let owner = owner.context("name the SOC owner: --key, or --owner for a dry run")?;
            let target_batch;
            let sink;
            let target = if upload {
                let key = key.context("--upload needs --key")?;
                let permanent = match batch {
                    Some(b) => b,
                    None => {
                        bee.default_batch("lc1-backfill --upload needs --batch")
                            .await?
                    }
                };
                let stamps = addr::stamps::Stamps::open(
                    bee.clone(),
                    permanent,
                    vec![],
                    0,
                    addr::stamps::SLOT_SECS,
                )
                .await?;
                sink = sink::Sink::bee_with_fill_limit(
                    bee.clone(),
                    std::sync::Arc::new(stamps),
                    key,
                    4,
                    max_fill,
                );
                target_batch = permanent;
                lc1::backfill::Target::Upload {
                    sink: &sink,
                    batch: target_batch,
                    adopt_present,
                }
            } else {
                lc1::backfill::Target::DryRun { batch }
            };
            let s = lc1::backfill::write(&bee, &stage, &owner, &records, target, max_fill).await?;
            let fill = match s.fullest_bucket {
                Some((n, cap)) => format!(", fullest bucket afterwards at most {n} of {cap}"),
                None => String::new(),
            };
            println!(
                "{} records: {} already there (identical; {} not written from --stage{}), {} to \
                 write in {} chunks{fill}; {}",
                s.records,
                s.present,
                s.foreign.len(),
                if s.foreign.is_empty() {
                    String::new()
                } else {
                    format!(
                        ": {}, {}",
                        s.foreign.join(", "),
                        if upload {
                            "adopted (--adopt-present)"
                        } else {
                            "an --upload refuses them"
                        }
                    )
                },
                s.records - s.present,
                s.chunks_to_write,
                if upload {
                    format!("{} written", s.written)
                } else {
                    "dry run, nothing written (--upload writes)".to_string()
                }
            );
        }
        Command::ExplorerCheck {
            owner,
            anchor,
            beacon,
            at,
            every,
            txs_per_block,
        } => {
            let args = explorer_check::Args {
                owner,
                anchor,
                beacon,
                at,
                every,
                txs_per_block,
            };
            let s = explorer_check::run(&bee, args, &mut |line| println!("{line}")).await?;
            println!(
                "Explorer window of {owner} verified: blocks1 {}..={} ({} blocks checked, {} by \
                 period record, {} by walk; {} transactions, {} receipts), tx1 {} lookups over \
                 {} slices ({} checked blocks outside its units)",
                s.first_block,
                s.last_block,
                s.blocks,
                s.by_period,
                s.by_walk,
                s.transactions,
                s.receipts,
                s.tx_lookups,
                s.tx_slices,
                s.tx_uncovered
            );
        }
        Command::AddrVerify {
            owner,
            chain_id,
            units,
        } => {
            let reader = addr::verify::IndexReader {
                bee: bee.clone(),
                owner,
                chain_id,
            };
            let r = addr::verify::verify_published(&reader, units).await?;
            addr::verify::check_chain(&provider, &r).await?;
            for ((level, index), root, _) in &r.slices {
                println!("  slice ({level}, {index}): buckets root {root}");
            }
            println!(
                "Verified head for {} units from block {} (pending {:?}): {} slices, {} \
                 buckets, {} files, {} addresses, {} appearances",
                r.units,
                r.first_unit * addr::layout::UNIT_BLOCKS,
                r.pending,
                r.slices.len(),
                r.buckets,
                r.files,
                r.addresses,
                r.appearances
            );
        }
        Command::AddrStats {
            level,
            at,
            traces,
            concurrency,
        } => {
            addr_stats(&provider, level, &at, traces, concurrency).await?;
        }
        Command::AddrSlice {
            level,
            index,
            traces,
        } => {
            addr_slice(&provider, level, index, traces).await?;
        }
        Command::TxSlice {
            level,
            index,
            first_unit,
            concurrency,
            sort_memory_mb,
            sort_dir,
        } => {
            tx_slice(
                &provider,
                (level, index),
                first_unit,
                concurrency,
                usize::try_from(sort_memory_mb << 20)?,
                &sort_dir,
            )
            .await?;
        }
        Command::TraceCompare {
            trace_index,
            from,
            to,
        } => {
            let s = trace_compare(&provider, &trace_index, from, to).await?;
            println!(
                "Blocks {from}..={to}: {} TRACE appearances from trace_block, {} from the index; \
                 {} only in the index (candidate failed internal creations)",
                s.rpc, s.index, s.index_only
            );
        }
        Command::Appearances { number, traces } => {
            let data = addr::fetch::fetch_block_data(&provider, number, traces).await?;
            let apps = addr::detect::detect(&data);
            for a in &apps {
                println!(
                    "{:>5}  {}  {}",
                    a.slot,
                    a.address,
                    addr::detect::role::names(a.roles)
                );
            }
            let addresses: std::collections::BTreeSet<_> = apps.iter().map(|a| a.address).collect();
            println!(
                "Block #{number}: {} txs, {} appearances, {} addresses{}",
                data.txs.len(),
                apps.len(),
                addresses.len(),
                if traces { " (with traces)" } else { "" }
            );
        }
        Command::HeaderStats { from, to, step } => {
            header_stats(&provider, from, to, step).await?;
        }
        Command::Import {
            key,
            epoch_size,
            epochs,
            batch,
        } => {
            let opts = import::ImportOptions {
                epoch_size,
                num_epochs: epochs,
                batch,
            };
            import::run(&provider, &bee, &key, opts).await?;
        }
        Command::Get { number, source } => {
            let (client, anchor) = client_for(&bee, &source).await?;
            let b = client.get_block(number, anchor).await?;
            println!("Verified #{} {}", b.header.number, b.hash);
            println!("  header RLP:   {} bytes", b.header_rlp_len);
            println!("  SOC payload:  {} bytes", b.soc_payload_len);
            println!("  txs:          {}", b.body.transactions.len());
            println!("  ommers:       {}", b.body.ommers.len());
            println!(
                "  withdrawals:  {}",
                b.body.withdrawals.as_ref().map_or(0, |w| w.len())
            );
        }
        Command::VerifyEpoch { epoch, source } => {
            let (client, anchor) = client_for(&bee, &source).await?;
            let headers = client.verify_epoch(epoch, anchor).await?;
            println!(
                "Verified epoch {epoch}: {} headers #{}..=#{}",
                headers.len(),
                headers.first().map_or(0, |h| h.number),
                headers.last().map_or(0, |h| h.number)
            );
        }
        Command::Wasp(opts) => wasp::run(opts).await?,
        Command::Control { command } => {
            control1::cli::run(&bee, provider.erased(), command).await?
        }
        Command::Catalog { command } => catalog::run(&bee, command).await?,
        Command::BadBlocks(args) => bad_blocks::run(&bee, args).await?,
        Command::SitePublish {
            dir,
            batch,
            index_document,
            error_document,
            feed_topic,
            key,
            dry_run,
        } => {
            let site = site_publish::build(&dir, &index_document, error_document.as_deref())?;
            println!(
                "site {} ({} files, {} chunks)",
                site.reference,
                site.files,
                site.chunks.len()
            );
            if key.is_some() && feed_topic.is_none() {
                eprintln!(
                    "warning: a key (--key or ETH2SWARM_KEY) but no --feed-topic: no feed is written"
                );
            }
            let feed = key.as_ref().zip(feed_topic.as_deref());
            if dry_run {
                if let Some((key, topic)) = feed {
                    let f = site_publish::feed_of(key, topic);
                    let (manifest, _) = site_publish::feed_manifest(&f)?;
                    println!(
                        "feed manifest {manifest} (owner {}, topic {topic})",
                        f.owner
                    );
                }
            } else {
                let batch = batch.context("--batch is required")?;
                let r = site_publish::publish(&bee, batch, &site, feed).await?;
                println!("uploaded {} chunks", r.chunks);
                if let Some((manifest, index, written)) = r.feed {
                    println!(
                        "feed manifest {manifest}: update {index} {}",
                        if written {
                            "written"
                        } else {
                            "already names the site"
                        }
                    );
                }
            }
        }
        Command::BzzCopy {
            from,
            batch,
            reference,
            newest_only,
        } => {
            let from = Bee::new(from)?;
            let r = bzz_copy::run(from, bee.clone(), batch, reference, newest_only).await?;
            match r.feed {
                Some((index, content)) => println!(
                    "copied {} chunks; feed at update {index}, content {content}",
                    r.copied
                ),
                None => println!("copied {} chunks", r.copied),
            }
            if !r.releases_skipped.is_empty() {
                println!(
                    "the content of feed updates {:?} was not (fully) copied (see the warnings); a later run does not retry it",
                    r.releases_skipped
                );
            }
            if r.parities_missing > 0 {
                println!(
                    "{} parity chunks were on neither node, or damaged on the target and not on the source",
                    r.parities_missing
                );
            }
        }
        Command::Serve {
            listen,
            tailscale,
            allow_hosts,
            nodes,
            owner,
            chain_id,
            anchor,
        } => {
            let nodes = if nodes.is_empty() {
                [
                    "antd=http://localhost:1733",
                    "queen=http://localhost:1633",
                    "worker1=http://localhost:1635",
                    "worker2=http://localhost:1637",
                    "worker3=http://localhost:1639",
                    "worker4=http://localhost:1641",
                ]
                .iter()
                .map(|s| inspect::parse_node(s).map_err(anyhow::Error::msg))
                .collect::<Result<_>>()?
            } else {
                nodes
            };
            let defaults = inspect::Defaults {
                owner,
                chain_id,
                anchor,
            };
            let mut listen = listen;
            let mut allow_hosts = allow_hosts;
            if tailscale {
                let (ip, name) = inspect::tailscale_identity()?;
                listen.set_ip(ip);
                allow_hosts.extend(name);
            }
            inspect::serve(listen, &allow_hosts, nodes, defaults).await?;
        }
    }
    Ok(())
}

async fn client_for<'a>(bee: &'a Bee, source: &Source) -> Result<(client::Client<'a>, B256)> {
    let client = client::Client {
        bee,
        owner: source.owner,
        chain_id: source.chain_id,
    };
    let anchor = match source.anchor {
        Some(a) => a,
        None => {
            let rec = client.published_anchor().await?;
            tracing::warn!(anchor = %rec.anchor, "no --anchor pinned; trusting the owner's published anchor");
            rec.anchor
        }
    };
    Ok((client, anchor))
}

async fn header_stats(
    provider: &impl Provider,
    from: u64,
    to: Option<u64>,
    step: u64,
) -> Result<()> {
    use std::collections::BTreeMap;
    ensure!(step > 0, "--step must be positive");
    let to = match to {
        Some(t) => t,
        None => provider.get_block_number().await?,
    };
    // field count → (count, min, max, sum, first block, last block)
    let mut groups: BTreeMap<usize, (u64, usize, usize, usize, u64, u64)> = BTreeMap::new();
    for n in (from..=to).step_by(step as usize) {
        let block = provider
            .get_block_by_number(n.into())
            .await?
            .with_context(|| format!("block {n} not found"))?;
        let header = block.header.inner;
        let len = alloy::rlp::encode(&header).len();
        let g =
            groups
                .entry(chain::header_field_count(&header))
                .or_insert((0, usize::MAX, 0, 0, n, n));
        g.0 += 1;
        g.1 = g.1.min(len);
        g.2 = g.2.max(len);
        g.3 += len;
        g.5 = n;
    }
    println!("fields  blocks          sampled   min   avg   max  per 4096-byte chunk");
    for (fields, (count, min, max, sum, first, last)) in groups {
        let avg = sum as f64 / count as f64;
        println!(
            "{fields:>6}  #{first}..#{last}  {count:>8} {min:>5} {avg:>5.0} {max:>5}  {}",
            4096 / max
        );
    }
    Ok(())
}

/// `addr-slice`: detect and build one slice, report its sizes.
async fn addr_slice<P>(provider: &P, level: u8, index: u32, traces: bool) -> Result<()>
where
    P: Provider + Clone + 'static,
{
    use addr::layout::{L_MAX, first_block, last_block};
    use swarm::file::file_chunks;

    ensure!(level <= L_MAX, "slice level {level} above {L_MAX}");
    let (first, last) = (first_block(level, index), last_block(level, index));
    let built = addr::fetch::fetch_slice(
        provider,
        (level, index),
        &addr::fetch::Traces::rpc(traces),
        16,
    )
    .await?;
    let r = &built.record;
    let file_bytes: usize = built.files.iter().map(|(_, f)| f.len()).sum();
    let chunks: usize = built.files.iter().map(|(_, f)| file_chunks(f.len())).sum();
    let bucket_bytes: usize = built.buckets.iter().map(Vec::len).sum();
    println!("Slice ({level}, {index}): blocks {first}..={last}");
    println!("  appearances: {}", r.appearances);
    println!("  addresses:   {}", r.addresses);
    println!(
        "  buckets:     {} ({} paged), {} bytes, largest {} bytes",
        r.bucket_count,
        built.paged,
        bucket_bytes,
        built.buckets.iter().map(Vec::len).max().unwrap_or(0)
    );
    println!(
        "  files:       {} (spill and pages; {} spilled addresses), {} bytes, {} chunks",
        built.files.len(),
        built.spilled,
        file_bytes,
        chunks
    );
    println!(
        "  bytes per appearance: {:.2}",
        (bucket_bytes + file_bytes) as f64 / r.appearances.max(1) as f64
    );
    println!("  buckets root: {}", r.buckets_root);
    Ok(())
}

/// `tx-slice`: build one tx1 slice from the node's blocks, check that every transaction is
/// found in it, report its sizes.
async fn tx_slice<P>(
    provider: &P,
    slice: addr::slice::SliceId,
    first_unit: u64,
    concurrency: usize,
    buffer_bytes: usize,
    sort_dir: &std::path::Path,
) -> Result<()>
where
    P: Provider + Clone + 'static,
{
    use addr::layout::{held_first_block, last_block};
    use swarm::file::file_chunks;
    use tx::build::{Output, TxSliceBuilder};

    let (level, index) = slice;
    let mut b = TxSliceBuilder::new(slice, first_unit, sort_dir, buffer_bytes)?;
    let (first, last) = (
        held_first_block(level, index, first_unit),
        last_block(level, index),
    );
    let (mut txs, mut last_hash) = (Vec::new(), B256::ZERO);
    tx::fetch::fetch_block_txs(provider, first..=last, concurrency, |blk| {
        for (position, t) in blk.txs.iter().enumerate() {
            b.push(t, blk.number, u32::try_from(position)?)?;
            txs.push((*t, blk.number, position as u32));
        }
        last_hash = blk.hash;
        Ok(())
    })
    .await?;
    let (mut buckets, mut files) = (Vec::new(), Vec::new());
    let built = b.finish(last_hash, None, &mut |out| {
        match out {
            Output::File(r, f) => files.push((r, f)),
            Output::Bucket(k, p) => {
                ensure!(k as usize == buckets.len(), "bucket {k} out of order");
                buckets.push(p)
            }
        }
        Ok(())
    })?;
    let r = &built.record;
    ensure!(
        tx::layout::TxSliceRecord::decode(&r.encode())? == *r,
        "the slice descriptor does not decode to itself"
    );
    for (t, block, position) in &txs {
        let hits = tx::lookup::find(r, &buckets, &files, t)?;
        ensure!(
            hits.contains(&(*block, *position)),
            "transaction {t} (block {block}, position {position}) not found in the slice"
        );
    }
    let bucket_bytes: usize = buckets.iter().map(Vec::len).sum();
    let file_bytes: usize = files.iter().map(|(_, f)| f.len()).sum();
    let chunks = 1
        + buckets.len()
        + files
            .iter()
            .map(|(_, f)| file_chunks(f.len()))
            .sum::<usize>();
    println!(
        "tx1 slice ({level}, {index}): blocks {first}..={last}, all {} transactions found",
        r.transactions
    );
    println!(
        "  buckets:     {} ({} paged), {} bytes, largest {} bytes",
        r.bucket_count,
        built.paged,
        bucket_bytes,
        buckets.iter().map(Vec::len).max().unwrap_or(0)
    );
    println!("  pages files: {}, {} bytes", files.len(), file_bytes);
    println!(
        "  chunks:      {chunks} ({:.2} per block, {:.2} bytes per transaction)",
        chunks as f64 / (last + 1 - first) as f64,
        (bucket_bytes + file_bytes) as f64 / r.transactions.max(1) as f64
    );
    println!("  buckets root: {}", r.buckets_root);
    Ok(())
}

/// `addr-stats`: one Markdown table per window.
async fn addr_stats<P>(
    provider: &P,
    level: u8,
    at: &[u64],
    traces: bool,
    concurrency: usize,
) -> Result<()>
where
    P: Provider + Clone + 'static,
{
    use addr::detect::role;
    use addr::layout::{UNIT_BLOCKS, first_block, last_block};

    // A window is held in memory with all its appearances: a level-8 window at the tip is
    // ~31 M appearances (about 1.2 GB; docs/address-index.md, *Measurements*), and building
    // a slice holds a map per address on top, so a few GB at peak. Larger slices are built by merging, in the importer.
    const MAX_WINDOW_LEVEL: u8 = 8;
    ensure!(
        level <= MAX_WINDOW_LEVEL,
        "window level {level} above {MAX_WINDOW_LEVEL} (the window is held in memory)"
    );
    let roles = role::mask(traces);
    let tip = provider
        .get_block_number()
        .await
        .context("querying the chain tip")?;
    let mut windows: Vec<u32> = at
        .iter()
        .map(|b| u32::try_from((b / UNIT_BLOCKS) >> level))
        .collect::<Result<_, _>>()?;
    windows.sort_unstable();
    windows.dedup();
    // Every window must be complete before the first one is fetched.
    for &index in &windows {
        let last = last_block(level, index);
        ensure!(
            last <= tip,
            "window {}..={last} is not complete yet (the chain is at {tip})",
            first_block(level, index)
        );
    }
    // Progress on stderr every 30 s: the window's and the whole run's (stdout is the tables).
    let per_window = last_block(level, 0) - first_block(level, 0) + 1;
    let count = windows.len();
    let now = std::time::Instant::now;
    let mut run = addr::stats::Progress::new(per_window * count as u64, now());
    for (k, index) in windows.into_iter().enumerate() {
        let (first, last) = (first_block(level, index), last_block(level, index));
        eprintln!("window {}/{count}: fetching blocks {first}..={last}", k + 1);
        let mut window = addr::stats::Progress::new(per_window, now());
        let mut apps = Vec::new();
        let mut txs = 0u64;
        addr::fetch::fetch_appearances(
            provider,
            first..=last,
            &addr::fetch::Traces::rpc(traces),
            concurrency,
            |b| {
                apps.extend(b.appearances);
                txs += b.txs as u64;
                let t = now();
                run.count();
                if let Some(line) = window.block(t) {
                    eprintln!("  window {}/{count}: {line}", k + 1);
                    // The run's line goes with the window's, on the same 30 s.
                    eprintln!("  whole run: {}", run.line(t));
                }
                Ok(())
            },
        )
        .await?;
        eprintln!(
            "window {}/{count} done; whole run: {}",
            k + 1,
            run.line(now())
        );
        let w = addr::stats::window_stats((level, index), &apps, txs, roles)?;
        println!("{}", addr::stats::render(&w));
    }
    Ok(())
}

/// `addr-lookup`: newest entries of an address, optionally checked against the chain.
async fn addr_lookup<P>(
    provider: &P,
    bee: &Bee,
    (address, owner, chain_id): (Address, Address, u64),
    units: Option<u64>,
    since: Option<u64>,
    limit: usize,
    // Compare with the chain (with this frame index for TRACE if given, and this many blocks
    // fetched at a time).
    against_chain: Option<(Option<&std::path::Path>, usize)>,
) -> Result<()>
where
    P: Provider + Clone + 'static,
{
    use addr::detect::role;

    let reader = addr::verify::IndexReader {
        bee: bee.clone(),
        owner,
        chain_id,
    };
    let head = match units {
        Some(u) => reader.head_at(&reader.origin().await?, u).await?,
        None => {
            let finalized = provider
                .get_block_by_number(alloy::eips::BlockNumberOrTag::Finalized)
                .await?
                .context("the node reports no finalized block")?
                .header
                .number;
            let (head, miss) = addr::lookup::latest_head(&reader, finalized).await?;
            if let Some(reason) = miss {
                eprintln!(
                    "note: using the newest readable head ({} units), not the one for block \
                     {finalized}: {reason}. Usually the importer has not published it yet; \
                     Bee answers a missing and an unretrievable chunk alike.",
                    head.units
                );
            }
            head
        }
    };
    let found = addr::lookup::lookup(&reader, address, &head, since).await?;
    for e in found.entries.iter().take(limit) {
        println!("{:>10}  {:>5}  {}", e.block, e.slot, role::names(e.roles));
    }
    println!(
        "{address}: {} appearances in the index in blocks {}..={} ({} units{}; {} slices, {} \
         files read)",
        found.entries.len(),
        found.first_block,
        head.last_block(),
        head.units,
        since.map_or(String::new(), |m| format!(", new since unit {m}")),
        found.slices,
        found.files
    );
    if head.first_unit > 0 {
        println!(
            "The index starts at block {}: blocks before it are not covered.",
            head.first_block()
        );
    }
    if let Some((trace_index, concurrency)) = against_chain {
        let c = addr::lookup::against_chain(
            provider,
            address,
            &found,
            &head,
            chain_id,
            trace_index,
            concurrency,
        )
        .await?;
        ensure!(
            c.not_on_chain.is_empty() && c.missing.is_empty(),
            "index and chain differ for {address}: {} entries not on the chain {:?}, {} \
             appearances missing {:?}",
            c.not_on_chain.len(),
            c.not_on_chain.iter().take(5).collect::<Vec<_>>(),
            c.missing.len(),
            c.missing.iter().take(5).collect::<Vec<_>>()
        );
        println!("Matches the chain: every entry is on it, none is missing.");
    }
    Ok(())
}

/// The batches a run stamped with, and how many lower-slice items fell back to the permanent
/// batch.
fn print_batches(
    batches: &std::collections::BTreeMap<B256, u64>,
    fell_back: u64,
    what: &str,
    lower: &str,
) {
    for (b, n) in batches {
        println!("  batch {b}: {n} {what}");
    }
    if fell_back > 0 {
        println!(
            "  {fell_back} {lower} went to the permanent batch: no --lower-batch lived long enough"
        );
    }
}

/// What [`trace_compare`] counted.
struct TraceComparison {
    rpc: u64,
    index: u64,
    index_only: u64,
}

/// The TRACE appearances of every block in `from..=to` from `trace_block` and from the frame
/// index in `dir`, compared (see `Command::TraceCompare`).
async fn trace_compare<P: Provider>(
    provider: &P,
    dir: &std::path::Path,
    from: u64,
    to: u64,
) -> Result<TraceComparison> {
    use addr::detect::{detect, detect_with_frames, role};
    ensure!(from <= to, "--from {from} is after --to {to}");
    let chain_id = provider.get_chain_id().await.context("querying chain id")?;
    let index = addr::trace_index::TraceIndex::open(dir, chain_id)?;
    for n in [from, to] {
        ensure!(
            index.ranges().iter().any(|r| r.contains(&n)),
            "the index does not cover block {n} (it covers {:?})",
            index.ranges()
        );
    }
    let trace =
        |apps: Vec<addr::detect::Appearance>| -> std::collections::BTreeSet<(u32, Address)> {
            apps.into_iter()
                .filter(|a| a.roles & role::TRACE != 0)
                .map(|a| (a.slot, a.address))
                .collect()
        };
    let mut s = TraceComparison {
        rpc: 0,
        index: 0,
        index_only: 0,
    };
    let mut missing = Vec::new();
    for n in from..=to {
        let data = addr::fetch::fetch_block_data(provider, n, true).await?;
        let entry = index.block(n)?;
        ensure!(
            entry.hash == data.hash && entry.tx_count as usize == data.txs.len(),
            "block {n}: the index has hash {} and {} transactions, the node {} and {}",
            entry.hash,
            entry.tx_count,
            data.hash,
            data.txs.len()
        );
        let rpc = trace(detect(&data));
        let plain = addr::detect::BlockData {
            traces: None,
            ..data
        };
        let idx = trace(detect_with_frames(&plain, Some(&entry.frames)));
        for (slot, a) in rpc.difference(&idx) {
            missing.push(format!("block {n} tx {} {a}", slot - 1));
        }
        for (slot, a) in idx.difference(&rpc) {
            println!("only in the index: block {n} tx {} {a}", slot - 1);
            s.index_only += 1;
        }
        s.rpc += rpc.len() as u64;
        s.index += idx.len() as u64;
    }
    ensure!(
        missing.is_empty(),
        "{} TRACE appearances from trace_block are missing in the index: {}",
        missing.len(),
        missing.join("; ")
    );
    Ok(s)
}

/// `<period>:<block root>`, the anchor of `lc1-check`.
fn parse_lc1_anchor(s: &str) -> Result<(u64, B256)> {
    let (period, root) = s
        .split_once(':')
        .context("expected <period>:<block root>")?;
    Ok((period.parse()?, root.parse()?))
}

/// A share, 0 to 1 (`--max-fill`).
fn share(s: &str) -> Result<f64, String> {
    let v: f64 = s.parse().map_err(|e| format!("{e}"))?;
    if (0.0..=1.0).contains(&v) {
        Ok(v)
    } else {
        Err(format!("{v} is not a share from 0 to 1"))
    }
}

/// A nibble, 0 to 15, as a hex digit.
fn parse_nibble(s: &str) -> Result<u8, String> {
    match s.strip_prefix("0x").unwrap_or(s).as_bytes() {
        [c] if c.is_ascii_hexdigit() => Ok((*c as char).to_digit(16).unwrap() as u8),
        _ => Err(format!("{s} is not a nibble (one hex digit, 0 to f)")),
    }
}
