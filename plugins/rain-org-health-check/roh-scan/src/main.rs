//! roh-scan — scan a GitHub org's repos for rainix/soldeer modernization-debt signals.
//! Signal detection lives in signals.rs (pure, tested); this file is the gh/network
//! orchestration and output rendering (text report + optional JSON).
//!
//!
//! The command line is parsed in `cli.rs` and documented by `roh-scan --help`,
//! which is the reference material — not a comment here that drifts from it.

// `json!` nests one macro expansion per key; the health.json documents are
// wide enough to exceed the default 128-deep limit.
#![recursion_limit = "512"]

mod addrnames;
mod audit;
mod blobs;
mod cli;
mod commentloc;
mod consumers;
mod declared;
mod declared_check;
mod declared_json;
mod declared_live;
mod declared_source;
mod deployhealth;
mod expected;
mod graph;
mod listing;
mod migrations;
mod mutation;
mod owners;
mod privileged;
mod protofire;
mod rbac;
mod rpc;
mod signals;
mod untested;
mod vaultdiscovery;
mod verification;
use audit::{audit_sort_key, parse_last_audit, parse_runs_jsonl, LastAudit};
use protofire::{
    anchor_ref, changed_source_files, classify_anchor, classify_external_audit,
    counts_as_source_drift, days_between, is_stale, newest_pdf_index, source_drift, AuditAnchor,
    AuditPdf, CompareFile,
};
use signals::{detect_signals, RepoInputs};

use serde_json::json;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Current UTC time as an ISO-8601 `YYYY-MM-DDTHH:MM:SSZ` string (via `date -u`,
/// matching the format `health.json` already stamps). "" if `date` is unavailable.
fn now_iso() -> String {
    Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn gh_stdout(args: &[&str]) -> Option<String> {
    let out = Command::new("gh").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The three distinguishable results of a `gh api` fetch. Keeping `NotFound`
/// (a genuine 404) separate from `Failed` (rate-limit/network/spawn error after
/// retries) is the crux of issue #52: an errored fetch must never masquerade as
/// an empty resource and become a false coverage claim.
///
/// This is also why the outcome is typed rather than an `Option<String>`:
/// `gh api …/contents/<path>` prints its 404 body to STDOUT, so an existence
/// check that tests the output for emptiness reports every file as PRESENT.
/// The exit status is the only thing that distinguishes them, and every fetch
/// here goes through a seam that checks it.
#[derive(Debug, Clone, PartialEq)]
enum FetchOutcome {
    Found(String),
    NotFound,
    Failed,
}

/// The fetch seam. The real impl (`GhCli`) shells out to `gh`; tests inject a
/// scripted double so the audit path is exercised without network or subprocesses.
trait GhApi: Sync {
    fn api_jq(&self, args: &[&str]) -> FetchOutcome;
}

/// How a single failed (`non-zero exit`) `gh` invocation should be treated. A
/// `HTTP 404` in stderr (`gh: Not Found (HTTP 404)`) is a genuine absence; every
/// other failure (secondary-rate-limit 403/429, network, spawn error) is retried.
#[derive(Debug, PartialEq)]
enum GhFailure {
    NotFound,
    Retryable,
}

/// Classify a failed `gh` invocation from its stderr.
///
/// An EMPTY repository is the second genuine absence, and it does not arrive as
/// a 404. `git/trees` answers `409 Git Repository is empty.` for a repo that has
/// been created but never pushed to, and the org listings contain several. Read
/// as retryable that is wrong twice over: four backed-off attempts are spent on
/// a permanent condition, and the repo then lands in `Failed` — so the
/// `consumers` sweep reported three empty repos as "could not list files",
/// printed INCOMPLETE and exited 1 over an answer that was in fact complete.
/// Making a complete answer read as incomplete corrodes the exit status exactly
/// as much as the reverse.
///
/// Matched on the status AND the message: 409 is a general conflict code, and
/// only the empty-repository conflict is a settled absence.
fn classify_gh_failure(stderr: &str) -> GhFailure {
    let empty_repo = stderr.contains("HTTP 409") && stderr.contains("Git Repository is empty");
    if stderr.contains("HTTP 404") || empty_repo {
        GhFailure::NotFound
    } else {
        GhFailure::Retryable
    }
}

/// The outcome of ONE fetch attempt, before the retry decision folds it into a
/// final `FetchOutcome`.
enum Attempt {
    Found(String),
    NotFound,
    Retryable,
}

/// Bounded-retry driver: run up to `max_attempts` attempts, retrying only a
/// `Retryable` result; return on the first `Found`/`NotFound`, and once retries
/// are exhausted a still-`Retryable` outcome becomes `Failed`. Pure — the closure
/// owns any sleeping/spawning, so tests drive it (and assert the attempt count)
/// without either.
fn retry_fetch(max_attempts: u32, mut attempt: impl FnMut(u32) -> Attempt) -> FetchOutcome {
    for i in 0..max_attempts {
        match attempt(i) {
            Attempt::Found(s) => return FetchOutcome::Found(s),
            Attempt::NotFound => return FetchOutcome::NotFound,
            Attempt::Retryable => continue,
        }
    }
    FetchOutcome::Failed
}

/// Real `gh` fetcher. `Command::output()` captures BOTH streams so a failure's
/// stderr can be classified. 12 concurrent `gh` subprocesses trip GitHub's
/// secondary rate limit (a 403 — issue #52), so a retryable failure backs off and
/// retries up to `max_attempts` before surfacing `Failed`.
struct GhCli {
    max_attempts: u32,
    backoff: std::time::Duration,
}

impl GhCli {
    fn new() -> Self {
        GhCli {
            max_attempts: 4,
            backoff: std::time::Duration::from_millis(500),
        }
    }
}

impl GhApi for GhCli {
    fn api_jq(&self, args: &[&str]) -> FetchOutcome {
        retry_fetch(self.max_attempts, |i| {
            if i > 0 {
                std::thread::sleep(self.backoff * i);
            }
            match Command::new("gh").args(args).output() {
                Ok(o) if o.status.success() => {
                    Attempt::Found(String::from_utf8_lossy(&o.stdout).into_owned())
                }
                Ok(o) => match classify_gh_failure(&String::from_utf8_lossy(&o.stderr)) {
                    GhFailure::NotFound => Attempt::NotFound,
                    GhFailure::Retryable => Attempt::Retryable,
                },
                // A spawn error (gh missing/OS pressure) is transient — retry it.
                Err(_) => Attempt::Retryable,
            }
        })
    }
}

/// Decode a `contents` API response's base64 body ("" on any failure — 404, non-file).
fn gh_file(org: &str, repo: &str, path: &str) -> String {
    let Some(raw) = gh_stdout(&[
        "api",
        &format!("repos/{org}/{repo}/contents/{path}"),
        "--jq",
        ".content",
    ]) else {
        return String::new();
    };
    decode_contents_body(&raw)
}

/// Decode the base64 `content` field of a `contents` API response ("" if it is not base64).
fn decode_contents_body(raw: &str) -> String {
    use base64::Engine;
    let b64: String = raw.split_whitespace().collect(); // gh returns base64 with newlines
    match base64::engine::general_purpose::STANDARD.decode(b64) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

/// Keyless public Base RPC endpoints (each verified live, chainId 0x2105). A
/// burst of calls throttles any single one, so `curl_json` spreads load across
/// the whole set and falls through on failure rather than hammering one — the
/// single-RPC version is what left the ERC-165 probes rate-limited to `unknown`.
const BASE_RPCS: &[&str] = &[
    "https://mainnet.base.org",
    "https://base-rpc.publicnode.com",
    "https://base.drpc.org",
    "https://1rpc.io/base",
    "https://base-mainnet.public.blastapi.io",
];

/// Keyless public Ethereum mainnet endpoints (chainId 0x1). Ethereum carries
/// its own production deployment at addresses that differ from Base's, so a
/// read answered by the wrong chain's endpoint reports a live contract as not
/// deployed — a silent downgrade, not an error. Hence the chain travels with
/// the session rather than being implied by the caller.
/// `eth.llamarpc.com` (HTTP 521) and `eth.merkle.io` (429 under a burst) were
/// dropped rather than left in as endpoints that fail the whole chain's read.
const ETHEREUM_RPCS: &[&str] = &[
    "https://ethereum-rpc.publicnode.com",
    "https://eth.drpc.org",
    "https://1rpc.io/eth",
    "https://rpc.mevblocker.io",
];

/// Keyless public HyperEVM endpoints (chainId 0x3e7 = 999). Each verified live:
/// `eth_chainId` answers 999 and `owner()` on a production receipt vault
/// answers the chain's token-owner Safe. `rpc.hyperlend.finance` was dropped —
/// it answered 429 on a single probe.
const HYPEREVM_RPCS: &[&str] = &[
    "https://rpc.hyperliquid.xyz/evm",
    "https://rpc.hypurrscan.io",
    "https://hyperliquid.drpc.org",
];

/// Keyless public Robinhood Chain endpoints (chainId 0x1237 = 4663). The
/// official endpoint is rate-limited by its own documentation, which is why a
/// second is listed to fall through to. `robinhood.rpc.hypersync.xyz` was
/// dropped — it requires a key (HTTP 401).
const ROBINHOOD_RPCS: &[&str] = &[
    "https://rpc.mainnet.chain.robinhood.com",
    "https://rpc.nodeflare.app/robinhood/public",
];

/// Keyless public BNB Smart Chain endpoints (chainId 0x38 = 56). All five
/// verified live on `eth_chainId` and on a production `owner()` read.
const BSC_RPCS: &[&str] = &[
    "https://bsc-dataseed.bnbchain.org",
    "https://bsc-rpc.publicnode.com",
    "https://1rpc.io/bnb",
    "https://bsc.drpc.org",
    "https://bsc-dataseed1.binance.org",
];

/// 0G mainnet's public endpoint (chainId 0x4115 = 16661).
const ZEROG_RPCS: &[&str] = &["https://evmrpc.0g.ai"];

/// The chains the scan reads production state from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Chain {
    Base,
    Ethereum,
    HyperEvm,
    Robinhood,
    Bsc,
    ZeroG,
}

impl Chain {
    const ALL: [Chain; 6] = [
        Chain::Base,
        Chain::Ethereum,
        Chain::HyperEvm,
        Chain::Robinhood,
        Chain::Bsc,
        Chain::ZeroG,
    ];

    fn rpcs(self) -> &'static [&'static str] {
        match self {
            Chain::Base => BASE_RPCS,
            Chain::Ethereum => ETHEREUM_RPCS,
            Chain::HyperEvm => HYPEREVM_RPCS,
            Chain::Robinhood => ROBINHOOD_RPCS,
            Chain::Bsc => BSC_RPCS,
            Chain::ZeroG => ZEROG_RPCS,
        }
    }

    /// The host reported alongside a verdict, so a reader can tell which chain
    /// (and which endpoint set) answered.
    fn rpc_host(self) -> &'static str {
        match self {
            Chain::Base => "mainnet.base.org",
            Chain::Ethereum => "ethereum-rpc.publicnode.com",
            Chain::HyperEvm => "rpc.hyperliquid.xyz/evm",
            Chain::Robinhood => "rpc.mainnet.chain.robinhood.com",
            Chain::Bsc => "bsc-dataseed.bnbchain.org",
            Chain::ZeroG => "evmrpc.0g.ai",
        }
    }

    /// The chain a network NAME read out of the deploy repo's pins refers to.
    /// `None` for a chain the deploy repo pins but this scanner has no endpoint
    /// set for — a new chain therefore reports as unread rather than as absent,
    /// and adding it here is the only thing needed to start reading it.
    fn from_network(network: &str) -> Option<Chain> {
        Chain::ALL
            .into_iter()
            .find(|chain| chain.network() == network)
    }

    fn network(self) -> &'static str {
        match self {
            Chain::Base => "base",
            Chain::Ethereum => "ethereum",
            // The names are the lowercased constant suffixes the deploy repo
            // uses (`STOX_TOKEN_OWNER_SAFE_HYPEREVM` -> `hyperevm`), so these
            // must match `parse_chain_pins`' derivation, not a prettier label.
            Chain::HyperEvm => "hyperevm",
            Chain::Robinhood => "robinhood",
            Chain::Bsc => "bsc",
            Chain::ZeroG => "zerog",
        }
    }
}

/// One entity's RPC context: which chain to ask, and where in that chain's set
/// to start asking.
#[derive(Clone, Copy)]
struct Session {
    chain: Chain,
    cursor: usize,
}

/// Rotates the endpoint each new session starts at, so different verdicts spread
/// across the RPC set instead of all hammering the first one.
static RPC_CURSOR: AtomicUsize = AtomicUsize::new(0);

/// One value per chain, or one unavailable entry for a set that failed to
/// parse or a chain this scanner has no RPC for.
fn per_chain<T>(
    chains: &Result<Vec<T>, expected::ExpectedError>,
    network: impl Fn(&T) -> &str,
    f: impl Fn(&T, Chain) -> serde_json::Value,
) -> Vec<serde_json::Value> {
    match chains {
        Err(e) => vec![deployhealth::beacons_unavailable(
            None,
            None,
            &e.to_string(),
        )],
        Ok(chains) => chains
            .iter()
            .map(|c| match Chain::from_network(network(c)) {
                Some(chain) => f(c, chain),
                None => deployhealth::beacons_unavailable(
                    Some(network(c)),
                    None,
                    "this scanner has no RPC endpoints for this chain",
                ),
            })
            .collect(),
    }
}

/// A per-entity starting endpoint. All the calls that make up ONE verdict — a
/// beacon's `owner()` + `implementation()`, a contract's two ERC-165 probes, the
/// Safe's `getOwners()` + `getThreshold()` — share a `session` so they hit the
/// SAME rpc and can't disagree with themselves (a flaky endpoint answering one
/// probe but not the other is what produced bogus "nonconformant" verdicts).
/// Each new session rotates the start, spreading load across the set.
fn rpc_session(chain: Chain) -> Session {
    Session {
        chain,
        cursor: RPC_CURSOR.fetch_add(1, Ordering::Relaxed),
    }
}

/// POST `payload` to one endpoint. `None` when curl fails (transport or HTTP
/// error); a JSON-RPC error is HTTP 200, so it returns as a body.
fn curl_post(rpc: &str, payload: &str) -> Option<Vec<u8>> {
    let o = Command::new("curl")
        .args([
            "-fsS",
            "-m",
            "25",
            "-X",
            "POST",
            rpc,
            "-H",
            "content-type: application/json",
            "-d",
            payload,
        ])
        .output()
        .ok()?;
    o.status.success().then_some(o.stdout)
}

/// The first body `post` gets for `payload`, trying `rpcs` from `cursor` and
/// falling through on transport failure. `None` only if every endpoint fails.
fn first_body<F: Fn(&str, &str) -> Option<Vec<u8>>>(
    rpcs: &[&str],
    cursor: usize,
    payload: &str,
    post: &F,
) -> Option<Vec<u8>> {
    (0..rpcs.len()).find_map(|i| post(rpcs[(cursor + i) % rpcs.len()], payload))
}

/// POST a JSON-RPC `payload` to the session's chain, trying its endpoints from
/// the session's cursor. A revert is HTTP 200 with an `error` body, so it
/// returns from the first endpoint reached.
fn curl_json(session: Session, payload: &str) -> Option<Vec<u8>> {
    first_body(session.chain.rpcs(), session.cursor, payload, &curl_post)
}

/// POST a JSON `body` to one `url`; `None` on any transport or HTTP failure.
fn post_json(url: &str, body: &str) -> Option<Vec<u8>> {
    let o = Command::new("curl")
        .args([
            "-fsS",
            "-m",
            "25",
            "--retry",
            "2",
            "-X",
            "POST",
            url,
            "-H",
            "content-type: application/json",
            "-d",
            body,
        ])
        .output()
        .ok()?;
    o.status.success().then_some(o.stdout)
}

/// Build the `eth_call` JSON-RPC payload for `to` with `data` (0x-hex calldata).
fn eth_call_payload(to: &str, data: &str) -> String {
    eth_call_payload_at(to, data, "latest")
}

fn eth_call_payload_at(to: &str, data: &str, tag: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_call","params":[{{"to":"{to}","data":"{data}"}},"{tag}"]}}"#
    )
}

/// GET `url`; `None` on any transport or HTTP failure.
fn curl_get(url: &str) -> Option<Vec<u8>> {
    let o = Command::new("curl")
        .args(["-fsS", "-m", "25", "--retry", "2", url])
        .output()
        .ok()?;
    o.status.success().then_some(o.stdout)
}

fn eth_chain_id(session: Session) -> Option<u64> {
    let body = curl_json(
        session,
        r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#,
    )?;
    rpc::decode_quantity(&rpc::result_hex(&body)?)
}

fn eth_block_number(session: Session) -> Option<u64> {
    let body = curl_json(
        session,
        r#"{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}"#,
    )?;
    rpc::decode_quantity(&rpc::result_hex(&body)?)
}

/// A read-only `eth_call` on Base within `session` — the `result` hex, or `None`
/// on failure. The scan must survive an RPC hiccup, so callers degrade gracefully.
fn eth_call(session: Session, to: &str, data: &str) -> Option<String> {
    curl_json(session, &eth_call_payload(to, data)).and_then(|b| rpc::result_hex(&b))
}

/// How many calls go in one JSON-RPC batch.
///
/// Every endpoint here is a free public node, and those cap batch size — some
/// reject an oversized batch with a single error object rather than an array.
/// That failure is total and silent: the whole batch reads as unanswered, so a
/// section built on one batch per chain would show nothing on exactly the
/// endpoints it runs against. Chunked, an unlucky chunk costs its own slots.
///
/// 10, because `mainnet.base.org` caps a batch at exactly 10 and refuses an
/// 11th with HTTP **200** carrying a single error object. `eth_call_batch`
/// fails over on such a refusal, but every refused chunk costs a round trip
/// per endpoint tried. Measured against all nine configured endpoints; it is
/// `BASE_RPCS[0]`, so roughly one scan in five began there.
///
/// Re-measured when HyperEVM, Robinhood Chain and BSC were added: each
/// first-choice endpoint accepts 10 and 20 and refuses 50 —
/// `rpc.hyperliquid.xyz` with `-32010 batch request was too large`,
/// `bsc-dataseed.bnbchain.org` with `-32005`, and the Robinhood endpoint with
/// HTTP 429 by 100. So 10 remains the floor across every chain, and the
/// constant stays global rather than becoming per-chain.
const ETH_CALL_BATCH_CHUNK: usize = 10;

/// Many `eth_call`s to one chain in JSON-RPC batches, answered in request
/// order.
///
/// Every RPC here costs a `curl` subprocess, sequentially, with a 25s timeout
/// and a retry across each of the chain's endpoints. So a per-address loop over
/// a set this size is hundreds of processes and a rate limit waiting to happen,
/// which would degrade every other section of the page rather than just this
/// one.
///
/// Ids are the request index, and `batch_result_hex` maps them back by id, so a
/// node that reorders its answers cannot attribute one address's result to
/// another.
///
/// A chunk an endpoint refuses (HTTP 200 with a non-array body: a rate limit,
/// a batch cap, no batch support) goes to the next endpoint; a chunk every
/// endpoint refuses is read call by call.
/// @param session The chain session; all calls share its starting endpoint.
/// @param calls The `(to, data)` pairs.
/// @return One slot per call, in the order given.
fn eth_call_batch(session: Session, calls: &[(String, String)]) -> Vec<Option<String>> {
    eth_call_batch_via(session.chain.rpcs(), session.cursor, calls, &curl_post)
}

/// `eth_call_batch` over an injected `post`, so the failover is testable
/// without a network.
fn eth_call_batch_via<F: Fn(&str, &str) -> Option<Vec<u8>>>(
    rpcs: &[&str],
    cursor: usize,
    calls: &[(String, String)],
    post: &F,
) -> Vec<Option<String>> {
    eth_call_batch_at_via(rpcs, cursor, calls, "latest", post)
}

fn eth_call_batch_at(
    session: Session,
    calls: &[(String, String)],
    tag: &str,
) -> Vec<Option<String>> {
    eth_call_batch_at_via(session.chain.rpcs(), session.cursor, calls, tag, &curl_post)
}

fn eth_call_batch_at_via<F: Fn(&str, &str) -> Option<Vec<u8>>>(
    rpcs: &[&str],
    cursor: usize,
    calls: &[(String, String)],
    tag: &str,
    post: &F,
) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = Vec::with_capacity(calls.len());
    for chunk in calls.chunks(ETH_CALL_BATCH_CHUNK) {
        let mut slots: Vec<rpc::BatchSlot> = vec![rpc::BatchSlot::Unanswered; chunk.len()];
        let open = |s: &rpc::BatchSlot| {
            matches!(s, rpc::BatchSlot::RateLimited | rpc::BatchSlot::Unanswered)
        };
        for i in 0..rpcs.len() {
            let missing: Vec<usize> = (0..chunk.len()).filter(|&j| open(&slots[j])).collect();
            if missing.is_empty() {
                break;
            }
            let body = missing
                .iter()
                .enumerate()
                .map(|(id, &j)| {
                    let (to, data) = &chunk[j];
                    format!(
                        r#"{{"jsonrpc":"2.0","id":{id},"method":"eth_call","params":[{{"to":"{to}","data":"{data}"}},"{tag}"]}}"#
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            // A batch can rate limit some ids and answer the rest, so only those go to the next endpoint.
            if let Some(answers) = post(rpcs[(cursor + i) % rpcs.len()], &format!("[{body}]"))
                .and_then(|b| rpc::batch_result_hex(&b, missing.len()))
            {
                for (j, a) in missing.into_iter().zip(answers) {
                    slots[j] = a;
                }
            }
        }
        out.extend(slots.into_iter().zip(chunk).map(|(slot, (to, data))| {
            match slot {
                rpc::BatchSlot::Result(h) => Some(h),
                rpc::BatchSlot::Failed => None,
                rpc::BatchSlot::RateLimited | rpc::BatchSlot::Unanswered => {
                    first_body(rpcs, cursor, &eth_call_payload_at(to, data, tag), post)
                        .and_then(|b| rpc::result_hex(&b))
                }
            }
        }));
    }
    out
}

/// `eth_getCode` for an address (within `session`) → the runtime bytecode hex
/// (`0x…`, or `0x` when there is no code), or `None` on failure.
fn eth_get_code(session: Session, address: &str) -> Option<String> {
    let payload = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getCode","params":["{address}","latest"]}}"#
    );
    curl_json(session, &payload).and_then(|b| rpc::result_hex(&b))
}

/// ERC-1967 `bytes32(uint256(keccak256("eip1967.proxy.beacon")) - 1)`.
const ERC1967_BEACON_SLOT: &str =
    "0xa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50";

/// `eth_getStorageAt` for `slot` (within `session`) → the 32-byte word hex, or
/// `None` on failure.
fn eth_get_storage_at(session: Session, address: &str, slot: &str) -> Option<String> {
    let payload = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getStorageAt","params":["{address}","{slot}","latest"]}}"#
    );
    curl_json(session, &payload).and_then(|b| rpc::result_hex(&b))
}

/// Live runtime codehash of `address`: `Some(None)` when it has no code,
/// `None` on RPC failure.
fn live_codehash(session: Session, address: &str) -> Option<Option<String>> {
    eth_get_code(session, address).map(|code| {
        let hex = code.strip_prefix("0x").unwrap_or(&code);
        hex.chars()
            .any(|c| c != '0')
            .then(|| rpc::keccak256_hex(&code))
            .flatten()
    })
}

/// Safe `SENTINEL_MODULES`: the module list's head and end marker.
const SAFE_SENTINEL: &str = "0x0000000000000000000000000000000000000001";
const SAFE_SINGLETON_SLOT: &str =
    "0x0000000000000000000000000000000000000000000000000000000000000000";
/// `keccak256("guard_manager.guard.address")`.
const SAFE_GUARD_SLOT: &str = "0x4a204f620c8c5ccdca3fd54d003badd85ba500436a431f0cbda4f558c93c34c8";
/// `keccak256("fallback_manager.handler.address")`.
const SAFE_FALLBACK_HANDLER_SLOT: &str =
    "0x6c9a6c4a39284e37ed1cf53d337577d14212a4870fb976a4366c693b939918d5";

/// Every enabled module of `safe`, paged from the sentinel; `None` on any
/// failed read or a list longer than ten pages.
fn safe_modules(session: Session, safe: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut start = SAFE_SENTINEL.to_string();
    for _ in 0..10 {
        let data = rpc::get_modules_paginated_calldata(&start, 100)?;
        let (page, next) =
            eth_call(session, safe, &data).and_then(|h| rpc::decode_modules_page(&h))?;
        out.extend(page);
        if next.eq_ignore_ascii_case(SAFE_SENTINEL) {
            return Some(out);
        }
        start = next;
    }
    None
}

/// Live readback of `safe`'s every `expected-state.json` fact.
fn live_safe(session: Session, safe: &str) -> owners::LiveSafe {
    let codehash =
        |a: &str| live_codehash(session, a).map(|h| h.unwrap_or_else(|| "none".to_string()));
    let slot =
        |key: &str| eth_get_storage_at(session, safe, key).and_then(|h| rpc::decode_address(&h));
    let singleton = slot(SAFE_SINGLETON_SLOT);
    let singleton_codehash = singleton.as_deref().and_then(codehash);
    let fallback_handler = slot(SAFE_FALLBACK_HANDLER_SLOT);
    let fallback_handler_codehash = fallback_handler.as_deref().and_then(codehash);
    owners::LiveSafe {
        owners: eth_call(session, safe, &rpc::get_owners_calldata())
            .and_then(|h| rpc::decode_owners(&h)),
        threshold: eth_call(session, safe, &rpc::get_threshold_calldata())
            .and_then(|h| rpc::decode_uint(&h)),
        proxy_codehash: codehash(safe),
        singleton,
        singleton_codehash,
        version: eth_call(session, safe, &rpc::version_calldata())
            .and_then(|h| rpc::decode_string(&h)),
        modules: safe_modules(session, safe),
        guard: slot(SAFE_GUARD_SLOT),
        fallback_handler,
        fallback_handler_codehash,
    }
}

/// Whether `address` has deployed runtime code on Base (within `session`):
/// `Some(true)` if `eth_getCode` returns non-empty bytecode, `Some(false)` for
/// `0x` (an EOA / nothing there), `None` on RPC failure.
fn code_deployed(session: Session, address: &str) -> Option<bool> {
    eth_get_code(session, address).map(|code| {
        let hex = code.strip_prefix("0x").unwrap_or(&code);
        hex.chars().any(|c| c != '0')
    })
}

/// `supportsInterface(<id>)` within `session` → the classified bool. An on-chain
/// revert (the contract doesn't implement the function) is distinguished from an
/// RPC failure so ERC-165 absence stays stable rather than flickering to
/// `unknown` — reverts come back HTTP 200 with an `error` body, read by
/// `classify_bool`.
fn supports_interface(session: Session, address: &str, interface_id: [u8; 4]) -> rpc::CallClass {
    let data = rpc::supports_interface_calldata(interface_id);
    match curl_json(session, &eth_call_payload(address, &data)) {
        Some(body) => rpc::classify_bool(&body),
        None => rpc::CallClass::Unknown,
    }
}

fn fetch_inputs(org: &str, repo: &str) -> RepoInputs {
    // workflows: list, then concat every *.yml/*.yaml body. The package-release
    // workflow's body is ALSO kept apart from the concatenation: once rainix#335
    // drops the manifest's release metadata, its `soldeer-package:` input is the
    // canonical home of the package name (`signals::resolve_package_name`).
    let mut workflows = String::new();
    let mut release_workflow: Option<String> = None;
    if let Some(names) = gh_stdout(&[
        "api",
        &format!("repos/{org}/{repo}/contents/.github/workflows"),
        "--jq",
        ".[].name",
    ]) {
        for name in names.lines() {
            let name = name.trim();
            if name.ends_with(".yml") || name.ends_with(".yaml") {
                let body = gh_file(org, repo, &format!(".github/workflows/{name}"));
                if name == "package-release.yaml" || name == "package-release.yml" {
                    // The listing named the file, so from here on an unreadable
                    // body is Some("") — package UNKNOWN — never "no release
                    // workflow", which would read as "publishes nothing".
                    release_workflow = Some(body.clone());
                }
                workflows.push('\n');
                workflows.push_str(&body);
            }
        }
    }
    let foundry = gh_file(org, repo, "foundry.toml");

    // These two go through the TYPED fetch rather than `gh_file`, which returns
    // "" for an absent file and a failed one alike. `stale-foundry-lock` fires
    // on the absence of a `.gitmodules` entry, so that conflation would turn a
    // rate-limited fetch into a finding against a repo whose submodules are all
    // present.
    let gh = GhCli::new();
    let read = |path: &str| match gh_raw_file(&gh, org, repo, path) {
        FetchOutcome::Found(c) => signals::RepoFile::Present(c),
        FetchOutcome::NotFound => signals::RepoFile::Absent,
        FetchOutcome::Failed => signals::RepoFile::Unreadable,
    };

    let mut inputs = RepoInputs {
        workflows,
        foundry,
        release_workflow,
        soldeer_published: None,
        soldeer_version: None,
        foundry_lock: read("foundry.lock"),
        gitmodules: read(".gitmodules"),
    };
    // One soldeer registry lookup, only when a package name resolved. It answers
    // both questions the scan has about the package: whether it is published at
    // all (a signal), and the newest revision that exists (the ceiling the graph
    // judges a dependant's pin against). Derived together from the one query so
    // the two can never disagree.
    let package = inputs.package();
    let revision = package.name().and_then(soldeer_latest_revision);
    inputs.soldeer_published = revision.as_ref().map(|r| r.is_some());
    inputs.soldeer_version = revision.flatten();
    inputs
}

/// Read the audit skill's run stamp and return the whole-repo audit if present.
/// Prefers the append-only `.audit/runs.jsonl` (the last whole-repo line); falls
/// back to the single-object `.audit/last-run.json` for repos still on the earlier
/// format. `None` when the repo has never had a whole-repo audit (no stamp, empty,
/// or only a PR-/path-scoped one — see the `scope` gate in `audit`).
/// Open `audit`-labelled issue counts, keyed `org/repo` — the audit skill files
/// each finding as an issue labelled `audit`, so this is the outstanding-findings
/// backlog per repo, alongside WHEN the repo was last audited.
///
/// One search per ORG rather than a listing per repo (~40 calls → 3). The second
/// return is the set of orgs whose search actually succeeded: a repo in a
/// succeeded org with no hits genuinely has ZERO open findings, whereas a repo in
/// a FAILED org is unknown — reporting that as zero would claim a clean audit
/// backlog the scan never saw (the false-`never` trap of issue #52).
fn fetch_open_audit_issues(
    orgs: &[String],
) -> (
    std::collections::BTreeMap<String, usize>,
    std::collections::BTreeSet<String>,
) {
    let mut counts = std::collections::BTreeMap::new();
    let mut ok_orgs = std::collections::BTreeSet::new();
    for org in orgs {
        let Some(raw) = gh_stdout(&[
            "search",
            "issues",
            "--owner",
            org,
            "--label",
            "audit",
            "--state",
            "open",
            "--limit",
            "1000",
            "--json",
            "repository",
        ]) else {
            eprintln!("::warning::open audit issue search failed for {org}; counts left unknown");
            continue;
        };
        let Ok(serde_json::Value::Array(hits)) = serde_json::from_str::<serde_json::Value>(&raw)
        else {
            eprintln!("::warning::open audit issue search for {org} was not a JSON array");
            continue;
        };
        ok_orgs.insert(org.clone());
        for hit in hits {
            if let Some(name) = hit["repository"]["name"].as_str() {
                *counts.entry(format!("{org}/{name}")).or_insert(0usize) += 1;
            }
        }
    }
    (counts, ok_orgs)
}

/// The open-audit-issue count for one repo: `Some(n)` when its org was searched
/// successfully (absent ⇒ a genuine 0), `None` when that search failed.
fn open_audit_issues(
    counts: &std::collections::BTreeMap<String, usize>,
    ok_orgs: &std::collections::BTreeSet<String>,
    org: &str,
    repo: &str,
) -> Option<usize> {
    ok_orgs
        .contains(org)
        .then(|| counts.get(&format!("{org}/{repo}")).copied().unwrap_or(0))
}

/// Fetch a set of blobs from one repo, batching them into GraphQL queries.
///
/// A want absent from the returned map is unknown — the path did not exist at
/// that ref, the object was not a text blob, GitHub truncated it, or the query
/// itself failed. Callers charge unknowns to code, so no failure here can read
/// as "unchanged".
fn gh_blobs<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    wants: &[blobs::Want],
) -> std::collections::BTreeMap<blobs::Want, String> {
    let mut out = std::collections::BTreeMap::new();
    for chunk in wants.chunks(blobs::BATCH) {
        let query = blobs::blob_query(org, repo, chunk);
        let FetchOutcome::Found(raw) =
            gh.api_jq(&["api", "graphql", "-f", &format!("query={query}")])
        else {
            eprintln!(
                "::warning::blob batch failed for {org}/{repo} ({} files); \
                 their drift is charged to code and reported unclassified",
                chunk.len()
            );
            continue;
        };
        let (fetched, errors) = blobs::parse_blob_response(&raw, chunk);
        // A rate-limited or unpermitted query answers HTTP 200 with an errors
        // array, so `gh` succeeds and the blobs simply go missing. Without this
        // the drift just reads unclassified with nothing saying why.
        for e in &errors {
            eprintln!("::warning::blob batch for {org}/{repo} returned a GraphQL error: {e}");
        }
        out.extend(fetched);
    }
    out
}

/// Fetch both versions of every changed non-test Solidity file in a compare, so
/// the drift can be split into code vs comment by lexing.
///
/// A file that the compare says was ADDED has no base version, and one that was
/// REMOVED has no head version; those are passed as an empty string rather than
/// `None`, because absence there is a fact, not a failed lookup. Only a genuine
/// fetch failure yields `None`, which the split charges to code.
fn fetch_source_versions<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    base: &str,
    head: &str,
    files: &[(String, String, u64, u64)],
) -> Vec<protofire::SourceVersions> {
    let sources: Vec<_> = files
        .iter()
        .filter(|(path, _, _, _)| protofire::counts_as_source_drift(path))
        .collect();

    // One want per version we actually have to read, so an added file costs no
    // base lookup and a removed file costs no head lookup.
    let mut wants: Vec<blobs::Want> = Vec::new();
    for (path, status, _, _) in &sources {
        if *status != "added" {
            wants.push((base.to_string(), path.clone()));
        }
        if *status != "removed" {
            wants.push((head.to_string(), path.clone()));
        }
    }
    wants.sort();
    wants.dedup();
    let fetched = gh_blobs(gh, org, repo, &wants);

    sources
        .into_iter()
        .map(
            |(path, status, additions, deletions)| protofire::SourceVersions {
                path: path.clone(),
                base: if status == "added" {
                    Some(String::new())
                } else {
                    fetched.get(&(base.to_string(), path.clone())).cloned()
                },
                head: if status == "removed" {
                    Some(String::new())
                } else {
                    fetched.get(&(head.to_string(), path.clone())).cloned()
                },
                additions: *additions,
                deletions: *deletions,
            },
        )
        .collect()
}

/// The newest adversarial-mutation run recorded for a repo, from the skill's
/// `audit/mutation-test-scans.json`. Absent/malformed ⇒ `None` (never run, as far
/// as this scan can tell) rather than a fabricated entry.
fn fetch_last_mutation(org: &str, repo: &str) -> Option<mutation::LastMutation> {
    let src = gh_file(org, repo, "audit/mutation-test-scans.json");
    if src.trim().is_empty() {
        return None;
    }
    mutation::parse_mutation_scans(&src)
}

fn fetch_last_audit<F: GhApi>(gh: &F, org: &str, repo: &str) -> Option<LastAudit> {
    // Parse with no HEAD first: a scoped/malformed/absent stamp returns None here,
    // so the extra `commits/HEAD` API call is skipped in those cases (org scale).
    let runs = gh_file(org, repo, ".audit/runs.jsonl");
    let mut audit = if runs.trim().is_empty() {
        None
    } else {
        parse_runs_jsonl(&runs, None)
    };
    // Transition fallback: only if runs.jsonl yielded nothing, try the earlier
    // single-object stamp. (Removable once every audited repo is on runs.jsonl.)
    if audit.is_none() {
        let legacy = gh_file(org, repo, ".audit/last-run.json");
        if !legacy.trim().is_empty() {
            audit = parse_last_audit(&legacy, None);
        }
    }
    let mut audit = audit?;
    // Confirmed a whole-repo stamp — now resolve HEAD to flag staleness. Staleness
    // is whether first-party SOURCE changed since `auditedCommit`, EXCLUDING
    // `.audit/`: the run's own stamp commit advances HEAD while touching only
    // `.audit/`, so a bare `HEAD != auditedCommit` check would mark every fresh
    // audit stale. Compare the trees and ignore `.audit/`-only changes.
    let head = gh_stdout(&[
        "api",
        &format!("repos/{org}/{repo}/commits/HEAD"),
        "--jq",
        ".sha",
    ]);
    audit.stale = match head.as_deref().map(str::trim) {
        None => None,
        Some(h) if h == audit.audited_commit => Some(false),
        // Classify each changed file by lexing both versions: a NatSpec-only edit
        // must not mark a fresh audit stale, which a filename-only check cannot
        // tell apart from a real code change.
        Some(h) => gh_stdout(&[
            "api",
            &format!("repos/{org}/{repo}/compare/{}...{h}", audit.audited_commit),
        ])
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| {
            let (listed, compare_truncated) = audit::parse_compare_files(&v);
            // Non-source paths keep the old filename-only meaning (any change
            // outside `.audit/` counts); Solidity gets the comment-aware verdict.
            let versions = fetch_source_versions(gh, org, repo, &audit.audited_commit, h, &listed);
            let classified: Vec<(String, Option<commentloc::LineDrift>)> = listed
                .iter()
                .map(|(path, _, _, _)| {
                    let drift = versions.iter().find(|v| &v.path == path).and_then(|v| {
                        match (&v.base, &v.head) {
                            (Some(b), Some(hd)) => commentloc::file_drift(b, hd),
                            _ => None,
                        }
                    });
                    (path.clone(), drift)
                })
                .collect();
            audit::stale_verdict(compare_truncated, &classified)
        }),
    };
    Some(audit)
}

/// One repo's assembled EXTERNAL (Protofire) audit situation. See `protofire.rs`
/// for the pure logic; this is the orchestrated result folded into `health.json`.
struct ProtofireResult {
    has_pdf: bool,
    external_audit: protofire::ExternalAudit,
    pdfs: Vec<AuditPdf>,
    audited_ref: Option<String>,
    anchor_kind: Option<&'static str>,
    tag_convention_absent: bool,
    audited_date: String,
    latest_tag: Option<String>,
    latest_tag_iso: Option<String>,
    /// `None` when the scan could establish neither drift nor tag recency.
    is_stale: Option<bool>,
    source_loc: Option<u64>,
    source_loc_added: Option<u64>,
    source_loc_removed: Option<u64>,
    files_changed: Option<u64>,
    commits_since: Option<u64>,
    source_drift_truncated: bool,
    /// Comment-vs-code split of the source drift. `None` when the patches were
    /// unavailable (truncated/omitted), in which case the drift is unclassified.
    comment_loc_added: Option<u64>,
    comment_loc_removed: Option<u64>,
    code_loc_added: Option<u64>,
    code_loc_removed: Option<u64>,
    /// False when some churn could not be classified and was charged to code.
    drift_fully_classified: bool,
    compare_url: Option<String>,
    /// Index into `pdfs` of the ONE PDF the anchor/drift are computed against (the
    /// newest under audit/protofire/); the panel shows only this one, not all (#62).
    reference_pdf_index: Option<usize>,
}

/// Outcome of listing a repo directory via the contents API: the parsed
/// `(type, path, name)` rows, a genuine 404 (`NotFound`), or a fetch failure
/// (`Failed`). `Failed` must NOT be read as an empty directory.
enum ContentsListing {
    Found(Vec<(String, String, String)>),
    NotFound,
    Failed,
}

/// List a repo directory via the contents API → typed listing. A 404 maps to
/// `NotFound` (the directory doesn't exist); a rate-limit/network error maps to
/// `Failed` so the caller can tell "genuinely absent" from "couldn't fetch".
fn gh_contents_entries<F: GhApi>(gh: &F, org: &str, repo: &str, path: &str) -> ContentsListing {
    let out = match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/contents/{path}"),
        "--jq",
        ".[]|[.type,.path,.name]|@tsv",
    ]) {
        FetchOutcome::Found(s) => s,
        FetchOutcome::NotFound => return ContentsListing::NotFound,
        FetchOutcome::Failed => return ContentsListing::Failed,
    };
    ContentsListing::Found(
        out.lines()
            .filter_map(|l| {
                let mut it = l.split('\t');
                Some((
                    it.next()?.to_string(),
                    it.next()?.to_string(),
                    it.next()?.to_string(),
                ))
            })
            .collect(),
    )
}

/// Walk the `audit/protofire/` dir (contents API, bounded depth) collecting every
/// `.pdf` blob as (filename, path). Formal Protofire audits sit flat directly in
/// `audit/protofire/`; the shallow depth cap tolerates an accidental extra level
/// while keeping a pathological tree from fanning out. Scoping to this dir
/// (rather than all of `audit/`) is deliberate: a non-Protofire report elsewhere
/// under `audit/` must NOT be counted as a Protofire audit. Unlike the whole-repo
/// trees API, the contents API never silently truncates on large repos.
///
/// Returns `true` iff listing THIS `dir` FAILED (a fetch error — as opposed to a
/// 404 / genuinely-empty dir). A failure while recursing into a SUBDIR is
/// tolerated (it does not set the flag): only the caller's inspection of the
/// top-level `audit/protofire` return decides the `unknown` state, so a flaky
/// nested listing can't poison a repo that has PDFs sitting at the top level.
fn collect_audit_pdfs<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    dir: &str,
    depth: u8,
    acc: &mut Vec<(String, String)>,
) -> bool {
    if depth == 0 {
        return false;
    }
    let entries = match gh_contents_entries(gh, org, repo, dir) {
        ContentsListing::Found(entries) => entries,
        ContentsListing::NotFound => return false,
        ContentsListing::Failed => return true,
    };
    for (ty, path, name) in entries {
        if ty == "file" {
            if name.to_ascii_lowercase().ends_with(".pdf") {
                acc.push((name, path));
            }
        } else if ty == "dir" {
            // Tolerate a subdir listing failure — it must not flip the whole repo
            // to `unknown` when the top-level listing succeeded.
            let _ = collect_audit_pdfs(gh, org, repo, &path, depth - 1, acc);
        }
    }
    false
}

/// Does `sha` name a real commit in the repo? The resolution half of anchor
/// classification: `gh api repos/{o}/{r}/commits/{sha}` echoes the commit's SHA on
/// success and 404s on an unknown ref. It runs through the shared `GhApi` seam so it
/// shares the retry/backoff of the rest of the audit path; a hex-looking filename
/// token that isn't a real commit (`NotFound`) — or a fetch that `Failed` after
/// retries — falls back to unanchored rather than erroring.
fn commit_exists<F: GhApi>(gh: &F, org: &str, repo: &str, sha: &str) -> bool {
    match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/commits/{sha}"),
        "--jq",
        ".sha",
    ]) {
        FetchOutcome::Found(s) => !s.trim().is_empty(),
        FetchOutcome::NotFound | FetchOutcome::Failed => false,
    }
}

/// Committer date (ISO-8601 UTC) of a git ref — a commit SHA **or** a tag name —
/// via `gh api repos/{o}/{r}/commits/{ref}` (the endpoint resolves a tag ref to
/// its commit). This is the AUDITED state's real date, used to order one audit
/// PDF against another (see `AuditPdf::audit_date_iso`). Runs through the shared
/// `GhApi` seam so it inherits the audit path's retry/backoff. `None` when the ref
/// does not resolve (`NotFound`) or the fetch `Failed` after retries — the caller
/// then falls back to the PDF's own file-commit date.
fn commit_date<F: GhApi>(gh: &F, org: &str, repo: &str, git_ref: &str) -> Option<String> {
    match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/commits/{git_ref}"),
        "--jq",
        ".commit.committer.date",
    ]) {
        FetchOutcome::Found(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        FetchOutcome::Found(_) | FetchOutcome::NotFound | FetchOutcome::Failed => None,
    }
}

/// Commit date + sha of the commit that last touched (added) a path.
fn pdf_commit<F: GhApi>(gh: &F, org: &str, repo: &str, path: &str) -> (String, String) {
    let out = match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/commits?path={path}&per_page=1"),
        "--jq",
        "[.[0].commit.committer.date // \"\", .[0].sha // \"\"]|@tsv",
    ]) {
        FetchOutcome::Found(s) => s,
        FetchOutcome::NotFound | FetchOutcome::Failed => String::new(),
    };
    let mut it = out.trim_end_matches('\n').split('\t');
    (
        it.next().unwrap_or("").to_string(),
        it.next().unwrap_or("").to_string(),
    )
}

/// One GraphQL call → (default_branch, latest_tag, latest_tag_iso). "Latest" is
/// the tag whose commit date is newest (`TAG_COMMIT_DATE` DESC): the REST tags
/// list is NOT date-ordered, and resolving every tag's date would be O(tags) REST
/// calls (some repos carry 100+ tags). Empty tag fields ⇒ the repo has no tags.
fn repo_default_and_latest_tag<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
) -> (String, Option<String>, Option<String>) {
    const Q: &str = "query($o:String!,$n:String!){repository(owner:$o,name:$n){defaultBranchRef{name} refs(refPrefix:\"refs/tags/\",orderBy:{field:TAG_COMMIT_DATE,direction:DESC},first:1){nodes{name target{__typename ... on Commit{committedDate} ... on Tag{target{... on Commit{committedDate}}}}}}}}";
    const JQ: &str = ".data.repository | [(.defaultBranchRef.name // \"\"), (.refs.nodes[0].name // \"\"), (.refs.nodes[0].target.committedDate // .refs.nodes[0].target.target.committedDate // \"\")] | @tsv";
    let out = match gh.api_jq(&[
        "api",
        "graphql",
        "-f",
        &format!("query={Q}"),
        "-f",
        &format!("o={org}"),
        "-f",
        &format!("n={repo}"),
        "--jq",
        JQ,
    ]) {
        FetchOutcome::Found(s) => s,
        FetchOutcome::NotFound | FetchOutcome::Failed => String::new(),
    };
    let mut it = out.trim_end_matches('\n').split('\t');
    let branch = it.next().unwrap_or("").to_string();
    let tag = it.next().unwrap_or("").to_string();
    let iso = it.next().unwrap_or("").to_string();
    let branch = if branch.is_empty() {
        "main".to_string()
    } else {
        branch
    };
    let (tag, iso) = if tag.is_empty() {
        (None, None)
    } else {
        (Some(tag), (!iso.is_empty()).then_some(iso))
    };
    (branch, tag, iso)
}

/// `compare/{base}...{head}` → (base commit date, changed files, total commits,
/// files_truncated). Clone-free drift: GitHub returns per-file additions/deletions.
/// The files list is a single page (GitHub caps it at 300); `truncated` flags the
/// rare raindex-scale diff where the source-LOC total becomes a lower bound.
fn fetch_compare<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    base: &str,
    head: &str,
) -> Option<(String, Vec<CompareFile>, u64, bool)> {
    let raw = match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/compare/{base}...{head}"),
    ]) {
        FetchOutcome::Found(s) => s,
        FetchOutcome::NotFound | FetchOutcome::Failed => return None,
    };
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let base_date = v["base_commit"]["commit"]["committer"]["date"]
        .as_str()?
        .to_string();
    let total = v["total_commits"].as_u64().unwrap_or(0);
    let files: Vec<CompareFile> = v["files"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|f| CompareFile {
                    filename: f["filename"].as_str().unwrap_or("").to_string(),
                    additions: f["additions"].as_u64().unwrap_or(0),
                    deletions: f["deletions"].as_u64().unwrap_or(0),
                    status: f["status"].as_str().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let truncated = files.len() >= audit::COMPARE_FILE_CAP;
    Some((base_date, files, total, truncated))
}

/// Every `(path, blob_sha)` blob in a repo's recursive git tree at `sha`. `None`
/// on a failed/absent fetch OR when GitHub truncated the tree (`.truncated`, the
/// 100k-entry cap): a truncated tree can't yield a reliable diff, so the caller
/// must treat drift as indeterminate rather than silently undercount.
fn fetch_tree_blobs<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    sha: &str,
) -> Option<Vec<(String, String)>> {
    let raw = match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/git/trees/{sha}?recursive=1"),
    ]) {
        FetchOutcome::Found(s) => s,
        FetchOutcome::NotFound | FetchOutcome::Failed => return None,
    };
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if v["truncated"].as_bool().unwrap_or(false) {
        return None;
    }
    let blobs = v["tree"]
        .as_array()?
        .iter()
        .filter(|e| e["type"].as_str() == Some("blob"))
        .filter_map(|e| {
            Some((
                e["path"].as_str()?.to_string(),
                e["sha"].as_str()?.to_string(),
            ))
        })
        .collect();
    Some(blobs)
}

/// Non-test `.sol` files changed `base…head` with their status, via two recursive
/// tree reads. `None` when either tree is unavailable or truncated.
fn changed_sol_files<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    base: &str,
    head: &str,
) -> Option<Vec<(String, String)>> {
    let base_tree = fetch_tree_blobs(gh, org, repo, base)?;
    let head_tree = fetch_tree_blobs(gh, org, repo, head)?;
    Some(changed_source_files(&base_tree, &head_tree))
}

/// Sum non-test Solidity LOC under a directory tree (skips `.git`). The pure
/// counting half of `count_source_loc`, so it is testable against a fixture dir
/// without cloning. Uses the SAME non-test-`.sol` predicate as the drift columns.
fn sum_sol_loc(root: &std::path::Path) -> u64 {
    fn walk(dir: &std::path::Path, root: &std::path::Path, acc: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            // file_type() does NOT follow symlinks (unlike Path::is_dir); skip links
            // so a symlink cycle can't overflow the stack and a link can't read or
            // traverse outside the clone.
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) != Some(".git") {
                    walk(&path, root, acc);
                }
            } else if ft.is_file() {
                if let Some(rel) = path.strip_prefix(root).ok().and_then(|p| p.to_str()) {
                    if counts_as_source_drift(rel) {
                        if let Ok(content) = std::fs::read_to_string(&path) {
                            *acc += content.lines().count() as u64;
                        }
                    }
                }
            }
        }
    }
    let mut loc = 0;
    walk(root, root, &mut loc);
    loc
}

/// Shallow-clone `org/repo` and run `f` on the checkout, always cleaning up the
/// scratch dir. `None` on a failed clone (private/missing/network) — everything
/// the closure would have measured is then unknown, not zero. The clone-based
/// facts (#37 source LOC, the #54 untested-external check) share ONE clone per
/// repo through this seam. Unlike the rest of the scan this is NOT clone-free;
/// clones stay `--depth 1 --single-branch --no-tags` and submodule-free (so
/// `lib/` dependencies are never present, let alone measured).
fn with_shallow_clone<T>(
    org: &str,
    repo: &str,
    f: impl FnOnce(&std::path::Path) -> T,
) -> Option<T> {
    let dir = std::env::temp_dir().join(format!(
        "rohclone-{}-{}",
        repo.replace(['/', '.'], "-"),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let url = format!("https://github.com/{org}/{repo}");
    // Bound the clone via `timeout` so one stalled network connection can't block a
    // scan worker indefinitely (a non-zero exit — including the 124 timeout — is
    // treated as a failed clone, i.e. unknown).
    let ok = Command::new("timeout")
        .args([
            "120",
            "git",
            "clone",
            "--depth",
            "1",
            "--single-branch",
            "--no-tags",
            "--quiet",
            &url,
        ])
        .arg(&dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let out = ok.then(|| f(&dir));
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// Every `.sol` file in a checkout as `(repo-relative path, content)`, for the
/// untested-external-surface check. A dumb reader: routing (source vs test vs
/// vendored) is `untested`'s pure predicates, so it stays unit-testable. Skips
/// `.git` and symlinks for the same reasons `sum_sol_loc` does; a file that
/// cannot be read as UTF-8 text is omitted here and therefore contributes no
/// enumeration and no coverage — never a parse-failure masquerade.
fn collect_sol_files(root: &std::path::Path) -> Vec<(String, String)> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, acc: &mut Vec<(String, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) != Some(".git") {
                    walk(&path, root, acc);
                }
            } else if ft.is_file() {
                if let Some(rel) = path.strip_prefix(root).ok().and_then(|p| p.to_str()) {
                    if rel.to_ascii_lowercase().ends_with(".sol") {
                        if let Ok(content) = std::fs::read_to_string(&path) {
                            acc.push((rel.to_string(), content));
                        }
                    }
                }
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

/// A `ProtofireResult` for a repo with no usable PDF, carrying only the coverage
/// `state`. `never` (genuinely absent) and `unknown` (fetch failed) share this
/// shape; the caller decides which by whether the top-level listing FAILED.
fn empty_protofire(state: protofire::ExternalAudit) -> ProtofireResult {
    ProtofireResult {
        has_pdf: false,
        external_audit: state,
        pdfs: Vec::new(),
        reference_pdf_index: None,
        audited_ref: None,
        anchor_kind: None,
        tag_convention_absent: false,
        audited_date: String::new(),
        latest_tag: None,
        latest_tag_iso: None,
        is_stale: None,
        comment_loc_added: None,
        comment_loc_removed: None,
        code_loc_added: None,
        code_loc_removed: None,
        drift_fully_classified: false,
        source_loc: None,
        source_loc_added: None,
        source_loc_removed: None,
        files_changed: None,
        commits_since: None,
        source_drift_truncated: false,
        compare_url: None,
    }
}

/// Assemble a repo's EXTERNAL (Protofire) audit situation: enumerate
/// `audit/protofire/` PDFs, pick the newest as the reference, parse its tag (or
/// fall back to its commit), find the newest tag, and quantify source-LOC drift
/// base…HEAD — all clone-free. A genuinely-empty listing ⇒ `never` (the coverage
/// gap); a FAILED listing ⇒ `unknown` (never a false `never` — issue #52).
fn fetch_protofire_audit<F: GhApi>(gh: &F, org: &str, repo: &str) -> ProtofireResult {
    let mut pdf_paths: Vec<(String, String)> = Vec::new();
    let failed = collect_audit_pdfs(gh, org, repo, "audit/protofire", 2, &mut pdf_paths);
    if pdf_paths.is_empty() {
        // A failed top-level listing is coverage-indeterminate (`unknown`), NOT a
        // confirmed gap (`never`). No fetch error may become a coverage claim.
        return empty_protofire(if failed {
            protofire::ExternalAudit::Unknown
        } else {
            protofire::ExternalAudit::Never
        });
    }
    // Resolve each PDF's commit date + sha, then order by path for stable output.
    let mut pdfs: Vec<AuditPdf> = pdf_paths
        .into_iter()
        .map(|(filename, path)| {
            let (iso, sha) = pdf_commit(gh, org, repo, &path);
            // Recency by the AUDITED commit/tag date (the audit's real date),
            // resolved from the filename's anchor ref. Falls back to the PDF's own
            // file-commit date when the name encodes no resolvable anchor — so a
            // bulk move that ties every PDF's file-commit date still orders them by
            // which audit is newer (see `newest_pdf_index`).
            let audit_date_iso = anchor_ref(&filename)
                .and_then(|r| commit_date(gh, org, repo, &r))
                .unwrap_or_else(|| iso.clone());
            AuditPdf {
                filename,
                path,
                last_commit_iso: iso,
                commit_sha: sha,
                audit_date_iso,
            }
        })
        .collect();
    pdfs.sort_by(|a, b| a.path.cmp(&b.path));
    let newest = newest_pdf_index(&pdfs).expect("non-empty");
    // Index of the one PDF the anchor/drift reference (the newest); panel shows only it (#62).
    let reference_pdf_index = Some(newest);

    // Classify the audited anchor the newest PDF's filename encodes: a `vX.Y.Z`
    // tag, a hex commit token that RESOLVES to a real commit, or neither. The
    // resolver is the I/O half — `commit_exists` guards a hex-looking token that
    // isn't actually a commit, so it falls back to unanchored (not an error).
    let anchor = classify_anchor(&pdfs[newest].filename, |sha| {
        commit_exists(gh, org, repo, sha)
    });
    let audited_ref = anchor.drift_base_ref().map(str::to_string);
    let anchor_kind = Some(anchor.kind());
    // Kept for the panel/consumers: true whenever the filename encodes no vX.Y.Z
    // tag — a commit-anchored PDF is still "tag convention absent" (no tag), it is
    // just anchored to a commit instead.
    let tag_convention_absent = !matches!(anchor, AuditAnchor::Tag(_));

    let (default_branch, latest_tag, latest_tag_iso) = repo_default_and_latest_tag(gh, org, repo);

    // Drift base: the audited anchor (tag or resolved commit) when the filename
    // encodes one, else the newest PDF's own commit (the unanchored fallback).
    let base = audited_ref
        .clone()
        .unwrap_or_else(|| pdfs[newest].commit_sha.clone());
    let cmp = if base.is_empty() {
        None
    } else {
        fetch_compare(gh, org, repo, &base, &default_branch)
    };

    let (
        audited_date,
        source_loc,
        source_loc_added,
        source_loc_removed,
        files_changed,
        commits_since,
        source_drift_truncated,
        // Comment-vs-code split of the same drift, when the patches were available.
        line_split,
    ) = match &cmp {
        // Compare truncated at GitHub's 300-file cap, which can't be paginated: the
        // tree blob-sha diff gives the changed `.sol` set, and a line diff of both
        // versions of each file gives exact +/−. Truncated when a tree or blob read fails.
        Some((base_date, _files, total, trunc)) if *trunc => {
            match changed_sol_files(gh, org, repo, &base, &default_branch) {
                None => (
                    base_date.clone(),
                    None,
                    None,
                    None,
                    None,
                    Some(*total),
                    true,
                    None,
                ),
                Some(changed) => {
                    let n = changed.len() as u64;
                    let versions = fetch_source_versions(
                        gh,
                        org,
                        repo,
                        &base,
                        &default_branch,
                        &changed
                            .into_iter()
                            .map(|(path, status)| (path, status, 0, 0))
                            .collect::<Vec<_>>(),
                    );
                    match protofire::line_diffed(versions) {
                        Some((added, removed, versions)) => (
                            base_date.clone(),
                            Some(added + removed),
                            Some(added),
                            Some(removed),
                            Some(n),
                            Some(*total),
                            false,
                            Some(protofire::source_drift_split(&versions)),
                        ),
                        None => (
                            base_date.clone(),
                            None,
                            None,
                            None,
                            Some(n),
                            Some(*total),
                            true,
                            None,
                        ),
                    }
                }
            }
        }
        Some((base_date, files, total, _)) => {
            let (added, removed, n) = source_drift(files);
            // Lexing both versions of each changed .sol is what makes the
            // comment/code split possible; a diff hunk cannot answer it.
            let versions = fetch_source_versions(
                gh,
                org,
                repo,
                &base,
                &default_branch,
                &files
                    .iter()
                    .map(|f| {
                        (
                            f.filename.clone(),
                            f.status.clone(),
                            f.additions,
                            f.deletions,
                        )
                    })
                    .collect::<Vec<_>>(),
            );
            let split = protofire::source_drift_split(&versions);
            // Keep +/− separate; the combined `source_loc` is derived as the sum for
            // sorting, the staleness check, and JSON back-compat.
            (
                base_date.clone(),
                Some(added + removed),
                Some(added),
                Some(removed),
                Some(n),
                Some(*total),
                false,
                Some(split),
            )
        }
        // Compare unavailable → date the audit by the PDF's own commit, drift unknown.
        None => (
            pdfs[newest].last_commit_iso.clone(),
            None,
            None,
            None,
            None,
            None,
            false,
            None,
        ),
    };

    let has_tags = latest_tag.is_some();
    // None when the latest tag's date is unknown. A failed tag lookup is not
    // evidence that no newer tag exists, so it must not collapse to `false` —
    // paired with unmeasurable drift that is what reported a broken scan clean.
    // None when the tag date is unreadable; see protofire::newer_tag_exists.
    let newer_tag_exists = protofire::newer_tag_exists(latest_tag_iso.as_deref(), &audited_date);
    // Did the audited Solidity actually change? Prefer the line drift; when a
    // truncated compare leaves lines unknown, the tree-derived changed-file count
    // still answers it. Both unknown -> None, and is_stale falls back to tag
    // recency rather than treating unmeasured as zero.
    // Comment and whitespace churn is not source change: an audit covers the
    // contracts that are there, and rewording NatSpec changes none of them. So
    // prefer the CODE-only verdict; fall back to total LOC, then changed-file
    // count, only where the lines could not be classified (truncated/absent
    // patch) — unmeasured must never read as unchanged.
    let source_changed = line_split
        .as_ref()
        .map(|(d, _)| d.code_changed())
        .or(source_loc.map(|drift| drift > 0))
        .or(files_changed.map(|files| files > 0));
    let external_audit = classify_external_audit(true, has_tags, newer_tag_exists, source_changed);
    let stale = is_stale(newer_tag_exists, source_changed);

    // The GitHub compare-view URL for the audited drift (base…default branch);
    // None when either ref is empty, so the panel links only when it resolves.
    let compare_url = protofire::compare_url(org, repo, &base, &default_branch);

    ProtofireResult {
        has_pdf: true,
        external_audit,
        pdfs,
        reference_pdf_index,
        audited_ref,
        anchor_kind,
        tag_convention_absent,
        audited_date,
        latest_tag,
        latest_tag_iso,
        is_stale: stale,
        source_loc,
        source_loc_added,
        source_loc_removed,
        files_changed,
        commits_since,
        source_drift_truncated,
        comment_loc_added: line_split.as_ref().map(|(d, _)| d.comment_added),
        comment_loc_removed: line_split.as_ref().map(|(d, _)| d.comment_removed),
        code_loc_added: line_split.as_ref().map(|(d, _)| d.code_added),
        code_loc_removed: line_split.as_ref().map(|(d, _)| d.code_removed),
        drift_fully_classified: line_split.as_ref().map(|(_, ok)| *ok).unwrap_or(false),
        compare_url,
    }
}

/// One repo's scan result: modernization signals, last whole-repo audit (if any),
/// and the external (Protofire) audit situation.
struct RepoResult {
    name: String,
    /// The GitHub org this repo belongs to — carried per-repo so a multi-org scan
    /// builds correct links and can attribute each node to its org.
    org: String,
    signals: Vec<&'static str>,
    last_audit: Option<LastAudit>,
    last_mutation: Option<mutation::LastMutation>,
    protofire: ProtofireResult,
    has_foundry: bool,
    /// FULL non-test `.sol` LOC (#37), counted for never-audited Solidity repos;
    /// `None` for audited/non-Solidity repos (audited repos use drift instead).
    full_source_loc: Option<u64>,
    /// The untested-external-surface check (claude-audit-skills#54), run for
    /// every Foundry repo from the shared shallow clone. `None` = the clone
    /// failed (or not a Foundry repo): UNKNOWN, which the report must keep
    /// apart from "analyzed and clean".
    untested: Option<untested::RepoUntested>,
    /// This repo's soldeer package name (`signals::resolve_package_name`: the
    /// manifest's release-metadata table, or the release workflow's
    /// `soldeer-package:` input once rainix#335 drops that table) — what
    /// consumers name it by, so it is the audit graph's join key (#71).
    package: Option<String>,
    /// False when the repo evidently publishes a package — it has a
    /// package-release workflow — whose name could not be read: UNKNOWN, kept
    /// apart from "publishes nothing" exactly as `deps_known` keeps unknown
    /// deps apart from zero deps. `package == None` with this true is a real
    /// non-publisher.
    package_known: bool,
    /// The newest revision of this repo's package published to the soldeer
    /// registry — the newest version a consumer can pin, and so what a dependant's
    /// pin is judged stale against (#79). `None` when unpublished or unknown, which
    /// flags nobody: there is no ceiling to be behind.
    version: Option<String>,
    /// This repo's IMMEDIATE dependencies (#71, #79): the `[dependencies]`
    /// entries its own code imports, each with its pinned version. Soldeer
    /// manifests declare the full transitive closure, so the rest are
    /// closure-only entries that draw no edge.
    deps: Vec<graph::Dep>,
    /// False when the dependency set is UNKNOWN, not absent: `foundry.toml`
    /// would not parse, or deps are declared but the repo's tree could not be
    /// read to tell direct entries from closure-only ones.
    deps_known: bool,
}

/// Whether a repo belongs in the Protofire external-audit report. A Protofire
/// audit is a Solidity audit, so the report only concerns Foundry/Solidity
/// projects (proxied by a `foundry.toml`) plus anything already carrying a PDF; a
/// repo with neither (docs, subgraph, tooling, `.github`) is not a coverage gap
/// and must not inflate the never-audited count (issue #54).
fn in_protofire_report(has_pdf: bool, has_foundry: bool) -> bool {
    has_pdf || has_foundry
}

/// A plain GET body; `None` on any transport or HTTP failure.
fn curl_text(url: &str) -> Option<String> {
    let out = Command::new("curl")
        .args(["-fsSL", "-m", "60", url])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Nasdaq's two symbol directories merged; `None` unless both read whole, as a
/// ticker absent from one file may be in the other.
fn fetch_nasdaq() -> Option<std::collections::HashMap<String, String>> {
    let mut all = listing::parse_nasdaq(&curl_text(listing::NASDAQ_LISTED_URL)?)?;
    all.extend(listing::parse_nasdaq(&curl_text(
        listing::NASDAQ_OTHER_URL,
    )?)?);
    Some(all)
}

/// The `wanted` ISINs GLEIF maps to an LEI, streamed out of its single-entry zip.
/// `None` when the download or unpack fails.
fn fetch_gleif(
    wanted: &std::collections::HashSet<String>,
) -> Option<std::collections::HashSet<String>> {
    let mut child = Command::new("bash")
        .args([
            "-c",
            &format!(
                "set -o pipefail; curl -fsSL -m 600 '{}' | gzip -dc",
                listing::GLEIF_ISIN_LEI_URL
            ),
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let found = listing::gleif_present(std::io::BufReader::new(child.stdout.take()?), wanted);
    if !child.wait().ok()?.success() {
        return None;
    }
    found
}

/// The newest revision the soldeer registry holds for `pkg`.
///
/// `Some(Some(v))` — published, `v` is the newest revision.
/// `Some(None)` — the registry answered and the package has no revisions.
/// `None` — the query failed. Unknown, which is NOT the same as unpublished, and
/// the two must not collapse: an unpublished package is a real finding, a failed
/// lookup is an absence of information.
fn soldeer_latest_revision(pkg: &str) -> Option<Option<String>> {
    // `limit=1` returns the newest revision, which is the only one the scan needs:
    // the newest version a consumer could pin.
    let url =
        format!("https://api.soldeer.xyz/api/v1/revision?project_name={pkg}&offset=0&limit=1");
    let out = Command::new("curl")
        .args(["-fsSL", "-m", "25", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    latest_revision_from_response(&out.stdout)
}

/// The newest revision in a soldeer `/revision` response body, split out from the
/// fetch so the parse is a pure function of the bytes and testable without network.
///
/// Same tri-state as its caller: `Some(Some(v))` published, `Some(None)` answered
/// with no revisions, `None` unreadable — an unreadable answer is not an empty one.
fn latest_revision_from_response(body: &[u8]) -> Option<Option<String>> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let data = v.get("data")?.as_array()?;
    Some(
        data.first()
            .and_then(|rev| rev.get("version"))
            .and_then(|version| version.as_str())
            .map(str::to_string),
    )
}

/// How a repo's drawable dependency set resolved — a typed discriminant, so the
/// two ways of being unknown stay apart from each other and from "known, none".
#[derive(Debug, PartialEq)]
enum DepsResolution {
    /// The manifest parsed and immediacy is decided: these entries (possibly
    /// none) are what the repo's own code imports.
    Known(Vec<graph::Dep>),
    /// `foundry.toml` would not parse — dependencies unknown, not absent.
    ManifestUnparseable,
    /// The manifest declares dependencies but the repo's tree could not be
    /// read, so none of them can be told direct from closure-only. Carries the
    /// declared count for the operator log.
    TreeUnreadable { declared: usize },
}

/// The graph node's dependency set from a repo's manifest and the import
/// prefixes its own code was seen to use (`None` = the tree was unreadable).
/// Split from the scan loop so each arm is a testable fact rather than
/// worker-thread glue.
fn resolve_node_deps(
    foundry: &str,
    imports: Option<&std::collections::BTreeSet<String>>,
) -> DepsResolution {
    match graph::foundry_dependencies(foundry) {
        Err(_) => DepsResolution::ManifestUnparseable,
        Ok(declared) => match graph::immediate_deps(&declared, imports) {
            Some(direct) => DepsResolution::Known(direct),
            None => DepsResolution::TreeUnreadable {
                declared: declared.len(),
            },
        },
    }
}

/// Resolve where the dashboard JSON is written. A bare run POPULATES `site/health.json` (the scan
/// never print-and-discards by default); `JSON_OUT` overrides the default; `--json <path>` overrides both.
fn resolve_json_out(json_out_env: Option<String>, json_flag: Option<String>) -> String {
    json_flag
        .or(json_out_env)
        .unwrap_or_else(|| "site/health.json".into())
}

/// Fan `work` out over `repos` across up to `par` worker threads (work-stealing
/// via a shared cursor) and return a result for EVERY repo. Each result is
/// produced by `work` and carries its own repo identity, so completeness and the
/// result SET are independent of `par` — `par=1` and `par=N` yield the same set.
fn scan_repos<I, T, F>(items: Vec<I>, par: usize, work: F) -> Vec<T>
where
    I: Send + Sync,
    F: Fn(&I) -> T + Sync,
    T: Send,
{
    let total = items.len();
    if total == 0 {
        return Vec::new();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<T>> = Mutex::new(Vec::new());
    let nworkers = par.clamp(1, total);
    std::thread::scope(|s| {
        for _ in 0..nworkers {
            s.spawn(|| loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let out = work(&items[idx]);
                results.lock().unwrap().push(out);
            });
        }
    });
    results.into_inner().unwrap()
}

/// Whether a named repo could be confirmed to exist. `Unverified` is NOT
/// `Missing`: a rate-limited or offline check knows nothing, and turning that
/// into "no such repo" would abort a legitimate scan (the mirror image of #52 —
/// an errored fetch must never become a confident verdict, in either direction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoCheck {
    Exists,
    Missing,
    Unverified,
}

fn classify_repo_check(outcome: &FetchOutcome) -> RepoCheck {
    match outcome {
        FetchOutcome::Found(_) => RepoCheck::Exists,
        FetchOutcome::NotFound => RepoCheck::Missing,
        FetchOutcome::Failed => RepoCheck::Unverified,
    }
}

/// Partition explicitly-named repos into (missing, unverified). Pure: the
/// caller supplies the existence check, so the decision is testable without gh.
///
/// A named repo that does not exist used to be scanned anyway and reported as
/// "no findings" — a typo produced a clean bill of health. Missing repos are
/// therefore fatal to the caller; unverified ones are only a warning.
fn partition_named_repos<F>(repos: &[(String, String)], check: F) -> (Vec<String>, Vec<String>)
where
    F: Fn(&str, &str) -> RepoCheck,
{
    let mut missing = Vec::new();
    let mut unverified = Vec::new();
    for (org, repo) in repos {
        match check(org, repo) {
            RepoCheck::Exists => {}
            RepoCheck::Missing => missing.push(format!("{org}/{repo}")),
            RepoCheck::Unverified => unverified.push(format!("{org}/{repo}")),
        }
    }
    (missing, unverified)
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse_args(&argv) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("roh-scan: {e}\n");
            eprint!("{}", cli::usage());
            std::process::exit(2);
        }
    };
    match command {
        cli::Command::Help => print!("{}", cli::usage()),
        cli::Command::Scan { json, repos } => run_scan(json, repos),
        cli::Command::Consumers(a) => std::process::exit(run_consumers(&a)),
    }
}

// ===================== consumers mode =====================

/// Which orgs the `consumers` sweep covers: `--orgs` wins, then `ORGS`, then
/// `ORG`, then every rain org. Pure, so the precedence is testable without env.
///
/// The final fallback is deliberately NOT `rainlanguage`: a reverse-dependency
/// answer scoped to one org is wrong rather than partial, and says nothing
/// about the orgs it never looked at.
fn consumer_orgs(
    flag: Option<&[String]>,
    orgs_env: Option<String>,
    org_env: Option<String>,
) -> Vec<String> {
    let split =
        |s: &str| -> Vec<String> { s.split_whitespace().map(str::to_string).collect::<Vec<_>>() };
    if let Some(v) = flag.filter(|v| !v.is_empty()) {
        return v.to_vec();
    }
    if let Some(v) = orgs_env.map(|s| split(&s)).filter(|v| !v.is_empty()) {
        return v;
    }
    if let Some(o) = org_env.filter(|s| !s.trim().is_empty()) {
        return vec![o.trim().to_string()];
    }
    cli::RAIN_ORGS.iter().map(|s| s.to_string()).collect()
}

/// A repo's whole file listing, or why it is unknown. `Truncated` is carried
/// rather than silently accepted: the trees API caps very large repos, and a
/// capped listing may omit the very manifest that makes the repo a consumer.
enum TreeListing {
    Found { paths: Vec<String>, truncated: bool },
    NotFound,
    Failed,
}

/// Every blob path in a repo's default branch, via ONE recursive trees call.
/// Manifests are found at any depth this way, so a monorepo that keeps its
/// Solidity under `contracts/` is not silently skipped.
fn gh_tree_paths<F: GhApi>(gh: &F, org: &str, repo: &str) -> TreeListing {
    // The first output line is `.truncated`; the rest are blob paths.
    let out = match gh.api_jq(&[
        "api",
        &format!("repos/{org}/{repo}/git/trees/HEAD?recursive=1"),
        "--jq",
        r#".truncated, (.tree[]|select(.type=="blob")|.path)"#,
    ]) {
        FetchOutcome::Found(s) => s,
        // No default branch / no such repo: genuinely nothing to read.
        FetchOutcome::NotFound => return TreeListing::NotFound,
        FetchOutcome::Failed => return TreeListing::Failed,
    };
    let mut lines = out.lines();
    let truncated = lines.next().is_some_and(|l| l.trim() == "true");
    TreeListing::Found {
        paths: lines.map(str::to_string).collect(),
        truncated,
    }
}

/// One file's raw content. `Accept: application/vnd.github.raw` skips the
/// base64 envelope; the outcome is typed because a 404 body is printed to
/// STDOUT by `gh` — an existence check that tests output emptiness reports every
/// file as present. Only the exit status distinguishes them.
fn gh_raw_file<F: GhApi>(gh: &F, org: &str, repo: &str, path: &str) -> FetchOutcome {
    gh.api_jq(&[
        "api",
        "-H",
        "Accept: application/vnd.github.raw",
        &format!("repos/{org}/{repo}/contents/{path}"),
    ])
}

/// One repo's answer to the query.
struct ConsumerRepo {
    org: String,
    repo: String,
    matched: consumers::RepoMatch,
    /// Why this repo's answer is incomplete, if it is. Non-empty means the repo
    /// may be a consumer this run could not see — never reported as a clean
    /// non-consumer.
    unreadable: Vec<String>,
    /// Per-symbol usage, once the sources have been read. `None` when no symbol
    /// was asked for, or when the clone failed (which lands in `unreadable`).
    symbols: Option<Vec<consumers::SymbolUsage>>,
}

impl ConsumerRepo {
    fn full_name(&self) -> String {
        format!("{}/{}", self.org, self.repo)
    }
}

/// Read one repo's manifests and match them against the query.
fn consumer_repo_match<F: GhApi>(
    gh: &F,
    org: &str,
    repo: &str,
    package: &str,
) -> (consumers::RepoMatch, Vec<String>) {
    let mut unreadable: Vec<String> = Vec::new();
    let paths = match gh_tree_paths(gh, org, repo) {
        TreeListing::Found { paths, truncated } => {
            if truncated {
                unreadable.push("file listing truncated by the trees API".into());
            }
            paths
        }
        // An empty repo genuinely declares nothing.
        TreeListing::NotFound => Vec::new(),
        TreeListing::Failed => {
            unreadable.push("could not list files".into());
            Vec::new()
        }
    };
    let manifests: Vec<(
        String,
        consumers::ManifestKind,
        Result<consumers::ManifestFacts, consumers::ManifestError>,
    )> = paths
        .iter()
        .filter_map(|p| consumers::ManifestKind::from_path(p).map(|k| (p.clone(), k)))
        .filter(|(p, _)| !consumers::is_vendored_manifest(p))
        .map(|(p, kind)| {
            let parsed = match gh_raw_file(gh, org, repo, &p) {
                FetchOutcome::Found(c) => consumers::parse_manifest(kind, &c),
                // Listed in the tree but absent from the contents API, or a
                // failed fetch: either way its dependencies are UNKNOWN.
                FetchOutcome::NotFound => Err(consumers::ManifestError(
                    "listed in the tree but the contents API returned 404".into(),
                )),
                FetchOutcome::Failed => Err(consumers::ManifestError("could not fetch".into())),
            };
            (p, kind, parsed)
        })
        .collect();
    (consumers::match_repo(package, &manifests), unreadable)
}

/// The `consumers` mode. Returns the process exit code: 1 when any repo could
/// not be fully read (the answer is incomplete), else 0.
fn run_consumers(args: &cli::ConsumersArgs) -> i32 {
    let orgs = consumer_orgs(
        args.orgs.as_deref(),
        std::env::var("ORGS").ok(),
        std::env::var("ORG").ok(),
    );
    let par: usize = std::env::var("PAR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(12);

    // An org whose listing failed is not an org with no repos. Answering the
    // question over a silently-shortened repo set is the failure mode this mode
    // exists to replace, so it is fatal.
    let mut repo_pairs: Vec<(String, String)> = Vec::new();
    for org in &orgs {
        let Some(names) = gh_stdout(&[
            "repo",
            "list",
            org,
            "--no-archived",
            "--limit",
            "500",
            "--json",
            "name,isFork",
            "-q",
            ".[]|select(.isFork==false)|.name",
        ]) else {
            eprintln!("roh-scan: could not list repos in org `{org}`");
            eprintln!(
                "roh-scan: refusing to answer a cross-org question over an incomplete repo set"
            );
            return 1;
        };
        for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
            repo_pairs.push((org.clone(), name.to_string()));
        }
    }
    repo_pairs.sort();
    let scanned = repo_pairs.len();
    eprintln!(
        "Reading manifests in {scanned} repos across {} org(s): {} (parallel={par})...",
        orgs.len(),
        orgs.join(", ")
    );

    let gh = GhCli::new();
    let mut results: Vec<ConsumerRepo> = scan_repos(repo_pairs, par, |(org, repo)| {
        let (matched, unreadable) = consumer_repo_match(&gh, org, repo, &args.package);
        ConsumerRepo {
            org: org.clone(),
            repo: repo.clone(),
            matched,
            unreadable,
            symbols: None,
        }
    });
    // A manifest that would not parse (or could not be fetched) leaves this
    // repo's dependencies unknown, which is an incomplete answer for the whole
    // run — folded in here so there is ONE definition of "unreadable".
    for r in &mut results {
        for (path, why) in &r.matched.errors {
            r.unreadable.push(format!("{path}: {why}"));
        }
    }
    results.sort_by_key(|a| a.full_name());

    // The source layer, for the repos that matter: only a repo that declares the
    // package can be a consumer of its symbols, and cloning 200 unrelated repos
    // to grep them would cost minutes for nothing.
    if !args.symbols.is_empty() {
        let targets: Vec<(String, String)> = results
            .iter()
            .filter(|r| r.matched.role.is_some())
            .map(|r| (r.org.clone(), r.repo.clone()))
            .collect();
        eprintln!(
            "Reading Solidity sources in {} repo(s) for {}...",
            targets.len(),
            args.symbols.join(", ")
        );
        let scanned_symbols: Vec<(String, Option<Vec<consumers::SymbolUsage>>)> =
            scan_repos(targets, par, |(org, repo)| {
                let usage = with_shallow_clone(org, repo, |dir| {
                    let files = collect_sol_files(dir);
                    args.symbols
                        .iter()
                        .map(|s| consumers::symbol_usage(&files, s))
                        .collect::<Vec<_>>()
                });
                (format!("{org}/{repo}"), usage)
            });
        let by_name: std::collections::HashMap<String, Option<Vec<consumers::SymbolUsage>>> =
            scanned_symbols.into_iter().collect();
        for r in &mut results {
            let Some(entry) = by_name.get(&r.full_name()) else {
                continue;
            };
            match entry {
                Some(u) => r.symbols = Some(u.clone()),
                // A failed clone is not "references nothing".
                None => r.unreadable.push("could not clone the sources".into()),
            }
        }
    }

    let report = render_consumers(args, &orgs, scanned, &results);
    print!("{report}");

    if let Some(path) = &args.json {
        write_consumers_json(path, args, &orgs, scanned, &results);
    }

    let unreadable = results.iter().filter(|r| !r.unreadable.is_empty()).count();
    i32::from(unreadable > 0)
}

/// The text report. Split out from the driver so its shape is a function of the
/// results rather than of the network.
fn render_consumers(
    args: &cli::ConsumersArgs,
    orgs: &[String],
    scanned: usize,
    results: &[ConsumerRepo],
) -> String {
    use std::fmt::Write;
    let mut o = String::new();
    let producers: Vec<&ConsumerRepo> = results
        .iter()
        .filter(|r| r.matched.role == Some(consumers::Role::Producer))
        .collect();
    let consumers_list: Vec<&ConsumerRepo> = results
        .iter()
        .filter(|r| r.matched.role == Some(consumers::Role::Consumer))
        .collect();
    let unreadable: Vec<&ConsumerRepo> = results
        .iter()
        .filter(|r| !r.unreadable.is_empty())
        .collect();

    let _ = writeln!(
        o,
        "\n================ consumers of `{}` ================",
        args.package
    );
    let _ = writeln!(o, "orgs:  {}", orgs.join(" "));
    let _ = writeln!(
        o,
        "repos: {scanned} listed, {} fully read, {} unreadable",
        scanned - unreadable.len(),
        unreadable.len()
    );

    for p in &producers {
        let _ = writeln!(o, "\nproducer: {} (declares [package].name)", p.full_name());
    }
    if producers.is_empty() {
        let _ = writeln!(
            o,
            "\nproducer: none found in the scanned orgs — `{}` may be third-party, \
             renamed, or published from a repo outside them",
            args.package
        );
    }

    let _ = writeln!(o, "\nconsumers ({})", consumers_list.len());
    if consumers_list.is_empty() {
        let _ = writeln!(o, "  (none)");
    }
    for c in &consumers_list {
        let versions = if c.matched.versions.is_empty() {
            // Every hit pinned by rev/submodule rather than a version.
            "(no version)".to_string()
        } else {
            c.matched.versions.join(",")
        };
        let mut shapes: Vec<&str> = c.matched.hits.iter().map(|h| h.kind.file_name()).collect();
        shapes.dedup();
        let _ = writeln!(
            o,
            "  {:<38} {:<12} {}",
            c.full_name(),
            versions,
            shapes.join(" ")
        );
    }
    // Disagreement between a repo's own manifests is drift worth naming: a
    // remappings.txt still pointing at a version foundry.toml no longer pins.
    for c in consumers_list
        .iter()
        .filter(|c| c.matched.versions.len() > 1)
    {
        let _ = writeln!(
            o,
            "  ! {} pins {} in different manifests",
            c.full_name(),
            c.matched.versions.join(" and ")
        );
    }

    for (i, symbol) in args.symbols.iter().enumerate() {
        let _ = writeln!(o, "\nsymbol `{symbol}` in each consumer's own Solidity");
        let mut referencing = 0usize;
        for c in results.iter().filter(|r| r.matched.role.is_some()) {
            let role = match c.matched.role {
                Some(consumers::Role::Producer) => "(producer)",
                _ => "",
            };
            let Some(usage) = c.symbols.as_ref().and_then(|u| u.get(i)) else {
                let _ = writeln!(
                    o,
                    "  {:<38} unknown — sources not read {role}",
                    c.full_name()
                );
                continue;
            };
            if usage.own_refs == 0 {
                let vendored = if usage.vendored_files > 0 {
                    format!(" (vendored copy only: {} file(s))", usage.vendored_files)
                } else {
                    String::new()
                };
                let _ = writeln!(o, "  {:<38} -{vendored} {role}", c.full_name());
                continue;
            }
            if c.matched.role == Some(consumers::Role::Consumer) {
                referencing += 1;
            }
            let where_ = if usage.own_test_files == usage.own_files.len() {
                "tests only"
            } else if usage.own_test_files > 0 {
                "src+test"
            } else {
                "src"
            };
            let _ = writeln!(
                o,
                "  {:<38} {:>4} refs in {} file(s), {where_} {role}",
                c.full_name(),
                usage.own_refs,
                usage.own_files.len()
            );
        }
        let _ = writeln!(
            o,
            "  → referenced by {referencing} / {} consumers",
            consumers_list.len()
        );
    }

    if !unreadable.is_empty() {
        let _ = writeln!(o, "\nINCOMPLETE — these repos could not be fully read:");
        for r in &unreadable {
            for why in &r.unreadable {
                let _ = writeln!(o, "  {:<38} {why}", r.full_name());
            }
        }
        let _ = writeln!(
            o,
            "  A repo listed here may be a consumer this run could not see. \
             Exit status is 1 so this answer is not taken as complete."
        );
    }
    o
}

/// The same result as JSON, for a caller that wants to diff or join it.
fn write_consumers_json(
    path: &str,
    args: &cli::ConsumersArgs,
    orgs: &[String],
    scanned: usize,
    results: &[ConsumerRepo],
) {
    let repo_json = |r: &ConsumerRepo| {
        json!({
            "repo": r.full_name(),
            "role": match r.matched.role {
                Some(consumers::Role::Producer) => "producer",
                Some(consumers::Role::Consumer) => "consumer",
                None => "none",
            },
            "versions": r.matched.versions,
            "declarations": r.matched.hits.iter().map(|h| json!({
                "manifest": h.manifest,
                "shape": h.kind.file_name(),
                "declaredAs": h.declared_as,
                "version": h.version,
                "rev": h.rev,
            })).collect::<Vec<_>>(),
            "symbols": r.symbols.as_ref().map(|us| us.iter().map(|u| json!({
                "symbol": u.symbol,
                "ownRefs": u.own_refs,
                "ownFiles": u.own_files,
                "ownTestFiles": u.own_test_files,
                "vendoredFiles": u.vendored_files,
            })).collect::<Vec<_>>()),
            "unreadable": r.unreadable,
        })
    };
    let doc = json!({
        "generatedAt": now_iso(),
        "package": args.package,
        "symbols": args.symbols,
        "orgs": orgs,
        "reposListed": scanned,
        "complete": results.iter().all(|r| r.unreadable.is_empty()),
        "repos": results
            .iter()
            .filter(|r| r.matched.role.is_some() || !r.unreadable.is_empty())
            .map(repo_json)
            .collect::<Vec<_>>(),
    });
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(path, serde_json::to_string_pretty(&doc).unwrap()) {
        Ok(()) => eprintln!("wrote {path}"),
        Err(e) => eprintln!("roh-scan: could not write {path}: {e}"),
    }
}

fn run_scan(json_flag: Option<String>, repos_arg: Vec<String>) {
    // POPULATE by default: a bare run writes site/health.json (never print-and-discard);
    // JSON_OUT overrides the default; --json <path> overrides both.
    let json_out = resolve_json_out(std::env::var("JSON_OUT").ok(), json_flag);
    // Multi-org: ORGS is a space-separated list; ORG stays as the single-org
    // fallback. All orgs merge into one scan so the graph joins cross-org edges
    // by package name — a consumer in one org standing on a dependency published
    // in another shows up as inherited ground (#79-followup: S01-Issuer/cyclo).
    let orgs: Vec<String> = std::env::var("ORGS")
        .ok()
        .map(|s| s.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![std::env::var("ORG").unwrap_or_else(|_| "rainlanguage".into())]);
    let par: usize = std::env::var("PAR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(12);

    // A partial scan cannot produce a trustworthy graph: deps resolve to repos
    // across the SCANNED set, so an unscanned dependency is indistinguishable
    // from a third-party package and gets dropped — the graph would then report
    // falsely clear ground. Captured before `repos_arg` is consumed.
    let partial_scan = !repos_arg.is_empty();

    // Each item is (org, repo): the org is carried per-repo so cross-org scans
    // build the right GitHub links and headers, and repo-name collisions across
    // orgs (e.g. DefiLlama forks) stay distinct.
    let repo_pairs: Vec<(String, String)> = if !repos_arg.is_empty() {
        let o = orgs[0].clone();
        repos_arg.into_iter().map(|r| (o.clone(), r)).collect()
    } else {
        let mut v: Vec<(String, String)> = Vec::new();
        for org in &orgs {
            let names = gh_stdout(&[
                "repo",
                "list",
                org,
                "--no-archived",
                "--limit",
                "300",
                "--json",
                "name,isFork",
                "-q",
                ".[]|select(.isFork==false)|.name",
            ])
            .unwrap_or_default();
            for name in names.lines() {
                v.push((org.clone(), name.to_string()));
            }
        }
        v.sort();
        v
    };
    let total = repo_pairs.len();

    // One shared `gh` fetcher borrowed by every worker (`GhApi: Sync`). It retries
    // the secondary-rate-limit failure that `par` concurrent subprocesses provoke,
    // so a transient error surfaces as `unknown`, never a false `never`.
    let gh = GhCli::new();

    // Explicitly-named repos are confirmed to exist BEFORE scanning. A typo'd or
    // renamed repo used to be scanned anyway and reported "no findings", i.e. a
    // clean bill of health for something that is not there.
    if partial_scan {
        let (missing, unverified) = partition_named_repos(&repo_pairs, |org, repo| {
            classify_repo_check(&gh.api_jq(&[
                "api",
                &format!("repos/{org}/{repo}"),
                "--jq",
                ".name",
            ]))
        });
        for r in &unverified {
            eprintln!("roh-scan: warning: could not verify {r} exists (network/rate limit)");
        }
        if !missing.is_empty() {
            eprintln!("roh-scan: no such repo: {}", missing.join(", "));
            eprintln!("roh-scan: refusing to report a scan of repos that do not exist");
            std::process::exit(2);
        }
    }

    eprintln!(
        "Scanning {total} repos across {} org(s): {} (parallel={par})...",
        orgs.len(),
        orgs.join(", ")
    );
    let declared_files = declared_source::discover(&gh, &repo_pairs, par);
    let registries = declared_live::config_registries(&gh_file(
        rbac::REGISTRY_ORG,
        rbac::REGISTRY_REPO,
        "subgraph/networks.json",
    ));
    let declared_state =
        declared_json::document(&declared_live::check_files(declared_files, &registries));
    let mut results: Vec<RepoResult> = scan_repos(repo_pairs, par, |(org, repo)| {
        let repo = repo.as_str();
        let inputs = fetch_inputs(org, repo);
        // A repo counts toward the Protofire (Solidity-audit) report only if it is a
        // Foundry/Solidity project — proxied by a foundry.toml, which fetch_inputs
        // already retrieves, so this gate adds no extra request (#54).
        let has_foundry = !inputs.foundry.trim().is_empty();
        let mut signals = detect_signals(&inputs);
        let last_audit = fetch_last_audit(&gh, org, repo);
        let last_mutation = fetch_last_mutation(org, repo);
        let protofire = fetch_protofire_audit(&gh, org, repo);
        // ONE shallow clone per Foundry repo feeds both clone-based facts:
        // #37: a never-audited Solidity repo's FULL non-test .sol LOC quantifies
        // the coverage gap; audited repos use their drift instead. Only CONFIRMED
        // never-audited repos get a LOC count. `!has_pdf` also matches `unknown`
        // (the audit fetch FAILED), and an errored lookup must not be presented
        // as a confirmed coverage gap with a source-LOC magnitude (cf #52).
        // #54 (claude-audit-skills): the untested-external-surface check, for
        // EVERY Foundry repo. A failed clone leaves both `None` — unknown.
        // The SAME clone walk also yields the import-path prefixes the repo's
        // own code uses (`graph::imported_prefixes`), which tell a directly-
        // imported `[dependencies]` entry from a soldeer-closure-only one —
        // zero extra fetches. A failed clone leaves them `None`: unknown.
        let count_loc = has_foundry && protofire.external_audit == protofire::ExternalAudit::Never;
        let (full_source_loc, untested, imports) = if has_foundry {
            match with_shallow_clone(org, repo, |dir| {
                let files = collect_sol_files(dir);
                (
                    count_loc.then(|| sum_sol_loc(dir)),
                    untested::analyze(&files),
                    graph::imported_prefixes(&files),
                )
            }) {
                Some((loc, report, imports)) => (loc, Some(report), Some(imports)),
                None => (None, None, None),
            }
        } else {
            (None, None, None)
        };
        // The findings-table flag rides next to the workflow signals so the
        // dashboard chips, the summary counts, and the skill's issue-filing
        // marker convention all pick it up without a second mechanism.
        if let Some(s) = untested::signal(untested.as_ref()) {
            signals.push(s);
        }
        // The graph draws IMMEDIATE dependencies: the declared entries the
        // repo's own code imports. Two ways to be unknown, both flagged and
        // never collapsed into "none": a manifest that will not parse, and a
        // manifest declaring dependencies whose repo tree could not be read —
        // keeping (or dropping) the whole closure silently would misstate who
        // stands on what.
        let (deps, deps_known) = match resolve_node_deps(&inputs.foundry, imports.as_ref()) {
            DepsResolution::Known(direct) => (direct, true),
            DepsResolution::ManifestUnparseable => (Vec::new(), false),
            DepsResolution::TreeUnreadable { declared } => {
                eprintln!(
                    "::warning::{org}/{repo}: tree unreadable; its {declared} declared \
                     dependencies cannot be told direct from closure-only — deps unknown"
                );
                (Vec::new(), false)
            }
        };
        // The graph's join key, resolved from the manifest's release-metadata
        // table or — once rainix#335 drops that table — from the release
        // workflow's `soldeer-package:` input. `Unknown` (a release workflow
        // whose name could not be read) is kept apart from "publishes nothing".
        let package = inputs.package();
        RepoResult {
            name: repo.to_string(),
            org: org.clone(),
            package: package.name().map(str::to_string),
            package_known: package.known(),
            // The published revision, NOT `[package].version` from HEAD: that field
            // is the next, unreleased version under the org's release lifecycle, so
            // judging pins against it marks every consumer stale for not pinning a
            // version that does not exist (#86).
            version: inputs.soldeer_version.clone(),
            deps,
            deps_known,
            signals,
            last_audit,
            last_mutation,
            protofire,
            has_foundry,
            full_source_loc,
            untested,
        }
    });
    // findings view (owned) so we can re-sort `results` for audit recency afterwards
    let mut findings: Vec<(String, String, Vec<&'static str>)> = results
        .iter()
        .filter(|r| !r.signals.is_empty())
        .map(|r| (r.name.clone(), r.org.clone(), r.signals.clone()))
        .collect();
    findings.sort_by(|a, b| (b.2.len(), &a.0).cmp(&(a.2.len(), &b.0)));

    // text report
    println!("\n================ rain org health: per-repo findings ================");
    if findings.is_empty() {
        println!("  (no findings — all clean)");
    } else {
        for (repo, _org, sigs) in &findings {
            println!("  {:<30} {}", repo, sigs.join(" "));
        }
    }
    println!("\n================ org-wide summary (repos affected) =================");
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (_, _, sigs) in &findings {
        for s in sigs {
            *counts.entry(s).or_insert(0) += 1;
        }
    }
    let mut summary: Vec<(&str, usize)> = counts.into_iter().collect();
    summary.sort_by(|a, b| (b.1, a.0).cmp(&(a.1, b.0)));
    for (sig, n) in &summary {
        println!("  {n:>3}  {sig}");
    }
    println!("\nrepos with findings: {} / {}", findings.len(), total);

    // audit recency: last WHOLE-REPO audit per repo (never-audited + stalest first)
    results.sort_by_key(|r| audit_sort_key(r.last_audit.as_ref(), &r.name));
    let audited = results.iter().filter(|r| r.last_audit.is_some()).count();
    println!("\n================ audit recency (last whole-repo audit) ============");
    for r in &results {
        match &r.last_audit {
            None => println!("  {:<30} never audited", r.name),
            Some(a) => {
                let ver = if a.skill_version.is_empty() {
                    String::new()
                } else {
                    format!("  v{}", a.skill_version)
                };
                let mark = if a.stale == Some(true) {
                    "  (stale: HEAD moved since)"
                } else {
                    ""
                };
                println!("  {:<30} {}{}{}", r.name, a.audited_at, ver, mark);
            }
        }
    }
    println!("\nwhole-repo audited: {audited} / {total}");

    // external (Protofire) audit coverage + drift: never-audited is the headline gap;
    // audited repos list their drift since the audited tag/PDF. Order: never-audited
    // first (the gap), then audited stale-first, then by source-LOC drift, then name.
    let now = now_iso();
    // Protofire coverage is a Solidity question: a repo that is not a Foundry/Solidity
    // project (no foundry.toml) and carries no PDF is excluded from the report entirely
    // — not listed and not counted as a coverage gap (#54).
    let mut pf_view: Vec<&RepoResult> = results
        .iter()
        .filter(|r| in_protofire_report(r.protofire.has_pdf, r.has_foundry))
        .collect();
    let protofire_total = pf_view.len();
    let externally_audited = pf_view.iter().filter(|r| r.protofire.has_pdf).count();
    pf_view.sort_by(|a, b| {
        let (pa, pb) = (&a.protofire, &b.protofire);
        (
            pa.has_pdf,
            std::cmp::Reverse(protofire::staleness_rank(pa.is_stale)),
            std::cmp::Reverse(pa.source_loc.unwrap_or(0)),
            &a.name,
        )
            .cmp(&(
                pb.has_pdf,
                std::cmp::Reverse(protofire::staleness_rank(pb.is_stale)),
                std::cmp::Reverse(pb.source_loc.unwrap_or(0)),
                &b.name,
            ))
    });
    println!("\n============ external audit coverage (Protofire PDFs under audit/protofire/) ====");
    println!("  externally audited:       {externally_audited} / {protofire_total}");
    println!(
        "  NEVER externally audited: {} / {protofire_total}  (the coverage gap)",
        protofire_total - externally_audited
    );
    for r in &pf_view {
        let p = &r.protofire;
        if !p.has_pdf {
            continue;
        }
        let refd = p.audited_ref.as_deref().unwrap_or("(unanchored)");
        // tag → [tag-anchored], commit → [commit-anchored], neither → [unanchored]
        // (never the malformed [unanchored-anchored]).
        let anchor_label = match p.anchor_kind {
            Some("unanchored") | None => "[unanchored]".to_string(),
            Some(kind) => format!("[{kind}-anchored]"),
        };
        let latest = p.latest_tag.as_deref().unwrap_or("(no tags)");
        let drift = match (
            p.source_loc_added,
            p.source_loc_removed,
            p.files_changed,
            p.commits_since,
        ) {
            (Some(added), Some(removed), Some(files), Some(commits)) => {
                let days = days_between(&p.audited_date, &now).unwrap_or(-1);
                let trunc = if p.source_drift_truncated { "+" } else { "" };
                format!(
                    "+{added}{trunc} / -{removed}{trunc} src LOC / {files} files / {commits} commits · {days}d"
                )
            }
            _ => "drift unavailable".to_string(),
        };
        println!(
            "  {:<28} {:<8} audited {refd} {anchor_label} → latest {latest} · {drift}",
            r.name,
            p.external_audit.as_str()
        );
    }

    // Untested external surface (claude-audit-skills#54): every Foundry repo's
    // concrete-contract external/public functions with NO test reference. The
    // listing ENUMERATES the flagged functions — a sampled finding cannot be
    // triaged. Repos whose clone failed are named as unknown, kept apart from
    // "analyzed and clean" (#52).
    let mut ue_view: Vec<&RepoResult> = results.iter().filter(|r| r.has_foundry).collect();
    ue_view.sort_by(|a, b| {
        let n = |r: &RepoResult| r.untested.as_ref().map_or(0, |u| u.untested.len());
        (std::cmp::Reverse(n(a)), &a.name).cmp(&(std::cmp::Reverse(n(b)), &b.name))
    });
    let ue_analyzed = ue_view.iter().filter(|r| r.untested.is_some()).count();
    let ue_flagged = ue_view
        .iter()
        .filter(|r| r.untested.as_ref().is_some_and(|u| !u.untested.is_empty()))
        .count();
    println!("\n============ untested external surface (public/external fns no test names) ======");
    println!(
        "  analyzed: {ue_analyzed} / {} Foundry repos ({} unknown — clone failed)",
        ue_view.len(),
        ue_view.len() - ue_analyzed
    );
    println!("  repos with untested externals: {ue_flagged} / {ue_analyzed}");
    for r in &ue_view {
        match &r.untested {
            None => println!("  {:<28} unknown (clone failed)", r.name),
            Some(u) if u.untested.is_empty() => {}
            Some(u) => {
                let unparsed = if u.sources_unparsed > 0 {
                    format!(" · {} source file(s) unparsed", u.sources_unparsed)
                } else {
                    String::new()
                };
                println!(
                    "  {:<28} {} untested / {} external·public · {} test files{unparsed}",
                    r.name,
                    u.untested.len(),
                    u.external_count,
                    u.test_files
                );
                for f in &u.untested {
                    println!("      {}.{}  ({})", f.contract, f.function, f.file);
                }
            }
        }
    }

    // JSON output — always written (populate by default)
    {
        let path = json_out;
        // roh-scan is the producer of SCAN data only. It does NOT compute pipeline/FSM state and
        // does NOT call pr-review-report: the dashboard's FSM panel fetches issue-pr-cron's own
        // `human-queue.json` artifact at runtime (see .claude/rules/data-flow.md — the dashboard is
        // a consumer, not a producer, of data). Do not re-add a `humanQueue` block to health.json
        // here.
        //
        // `protofireAudits` is scan-cadence data (same producer/cadence as the rest of health.json),
        // so it belongs IN health.json — the dashboard already fetches it, no new artifact/fetch.
        // The audit skill's own backlog: open `audit`-labelled issues per repo,
        // reported next to WHEN the repo was last audited so a stamp isn't read as
        // "done" while its findings are still open. One search per org.
        let (audit_issue_counts, audit_issue_orgs) = fetch_open_audit_issues(&orgs);

        // #71: the first-party dependency DAG, for the whole org rather than one
        // entrypoint's slice, so the dashboard can answer blast radius for any
        // node. Nodes carry the audit verdict so the graph shows WHERE the sand
        // is; edges are consumer -> dependency.
        let graph_nodes: Vec<graph::Node> = results
            .iter()
            .map(|r| graph::Node {
                repo: r.name.clone(),
                package: r.package.clone(),
                package_known: r.package_known,
                version: r.version.clone(),
                deps: r.deps.clone(),
                deps_known: r.deps_known,
                audit: r.protofire.external_audit,
            })
            .collect();
        // Every Solidity repo is a node, including one with no first-party edge
        // either way. An isolated repo is not noise: unaudited with nothing
        // beneath it, it is an audit with ZERO blockers — the cheapest work on
        // the board, and dropping it would hide it. Non-Solidity repos are not
        // audit targets and stay out.
        let solidity: std::collections::BTreeSet<&str> = results
            .iter()
            .filter(|r| r.has_foundry)
            .map(|r| r.name.as_str())
            .collect();

        // A graph that looks complete and is not is worse than no graph, so each
        // way of being untrustworthy omits it and says why.
        let audit_graph = if partial_scan {
            eprintln!(
                "auditGraph omitted: a partial scan drops edges to unscanned repos, which would report falsely clear ground"
            );
            serde_json::Value::Null
        } else {
            match (
                graph::graph_edges(&graph_nodes),
                graph::blockers(&graph_nodes),
            ) {
                (Ok(edges), Ok(blockers)) => json!({
                    "nodes": graph_nodes.iter().zip(results.iter()).filter(|(n, _)| solidity.contains(n.repo.as_str())).map(|(n, r)| json!({
                        "repo": n.repo,
                        "org": r.org,
                        "package": n.package,
                        "packageKnown": n.package_known,
                        "audit": n.audit.as_str(),
                        "depsKnown": n.deps_known,
                        // When the audit skill last ran whole-repo here, and how
                        // many of its findings are still open — so the graph shows
                        // recency and outstanding work, not just a verdict.
                        "lastAudit": r.last_audit.as_ref().map_or(serde_json::Value::Null, |a| json!({
                            "auditedAt": a.audited_at,
                            "auditedCommit": a.audited_commit,
                            "skillVersion": a.skill_version,
                            "stale": a.stale,
                        })),
                        "openAuditIssues": open_audit_issues(&audit_issue_counts, &audit_issue_orgs, &r.org, &n.repo),
                        // Newest adversarial-mutation run for this repo (commit + when).
                        "lastMutation": r.last_mutation.as_ref().map_or(serde_json::Value::Null, |m| json!({
                            "timestamp": m.timestamp,
                            "commit": m.commit,
                            "skillVersion": m.skill_version,
                            "scope": m.scope,
                        })),
                        "blockedBy": blockers.get(&n.repo).cloned().unwrap_or_default(),
                        // The dependencies this repo pins below their current
                        // version — what an audit should move to latest (#79).
                        "staleDeps": edges.iter()
                            .filter(|e| e.from == n.repo && e.stale)
                            .map(|e| json!({"repo": e.to, "pinned": e.pinned, "latest": e.latest}))
                            .collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                    "edges": edges.iter().map(|e| json!({
                        "from": e.from,
                        "to": e.to,
                        "stale": e.stale,
                        "pinned": e.pinned,
                        "latest": e.latest,
                    })).collect::<Vec<_>>(),
                }),
                // Two repos publishing one package makes every edge for it point
                // at whichever landed last.
                (Err(d), _) | (_, Err(d)) => {
                    eprintln!(
                        "::error::auditGraph omitted: package {:?} is published by {} — every edge for it would target an arbitrary one",
                        d.package,
                        d.repos.join(" and ")
                    );
                    serde_json::Value::Null
                }
            }
        };

        // st0x.deploy's owner / privileged-address constants (#88), for the
        // Deployments page's "known owners" view. A one-off targeted read — the
        // pins live in a handful of libraries in one repo, not per-repo — so it is
        // fetched here rather than in the per-repo scan. `null` if unreachable.
        // The deploy libraries both the owners view and the role-grant view read
        // from, fetched once. `deployment_grants` below consumes the same four.
        let (deploy_org, deploy_repo) = ("S01-Issuer", "st0x.deploy");
        let safe = gh_file(deploy_org, deploy_repo, "src/lib/LibSafeInvariants.sol");
        let auth = gh_file(
            deploy_org,
            deploy_repo,
            "src/lib/LibAuthoriserInvariants.sol",
        );
        let v4 = gh_file(deploy_org, deploy_repo, "src/generated/LibProdDeployV4.sol");
        // Fetched once for every section that reads it. `gh_file` is a `gh`
        // subprocess with no cache and this file is ~126KB, so a fetch per
        // section is a quarter of a megabyte of identical transfer.
        let governed_tok_lib = gh_file(deploy_org, deploy_repo, "src/lib/LibTokenInvariants.sol");
        let privileged_body = gh_file(
            deploy_org,
            deploy_repo,
            privileged::PRIVILEGED_ADDRESSES_PATH,
        );
        let privileged = privileged::parse(&privileged_body);
        // The facts st0x.deploy emits per chain in `expected-state.json`, checked live here.
        let expected_body = gh_file(deploy_org, deploy_repo, expected::EXPECTED_STATE_PATH);
        let expected_state = expected::parse(&expected_body);
        let expected_v2 = expected::parse_v2(&expected_body);
        let base_vaults: &[String] = privileged
            .as_ref()
            .ok()
            .and_then(|cs| cs.iter().find(|c| c.network == owners::REFERENCE_NETWORK))
            .map(|c| c.receipt_vaults.as_slice())
            .unwrap_or_default();
        // The per-chain governance timelock, which the admin-holder slot of
        // `expectedGrants` resolves to. Read from the repo for the same reason
        // every other pin is: the chain list grows.
        let timelock = gh_file(deploy_org, deploy_repo, "src/lib/LibTimelockInvariants.sol");
        let overrides = gh_file(
            deploy_org,
            deploy_repo,
            "src/lib/LibProdDeployV2BaseOverrides.sol",
        );
        let deploy_sources = owners::OwnerSources {
            safe_lib: &safe,
            auth_lib: &auth,
            v4_lib: &v4,
            overrides: &overrides,
        };

        let deployment_owners = {
            let (org, repo) = (deploy_org, deploy_repo);
            // Which authoriser clone is LIVE, read from a production receipt
            // vault rather than asserted from a constant. The two Base clones
            // trade places during the V4 migration, so a hardcoded
            // active/pending pair silently contradicts the token rows further
            // down this same page, which read `authorizer()` per token.
            let live_authoriser = {
                base_vaults
                    .first()
                    .and_then(|vault| {
                        eth_call(rpc_session(Chain::Base), vault, &rpc::authorizer_calldata())
                    })
                    .and_then(|hex| rpc::decode_address(&hex))
            };
            owners::build_owners(
                org,
                repo,
                &deploy_sources,
                expected_state.as_deref(),
                live_authoriser.as_deref(),
            )
        };

        // Who holds the ACTION roles (#143). The Safe above is the cold key that
        // can upgrade; these are the hot keys that move value daily, and the page
        // carried the first without the second.
        //
        // Every `(role, grantee)` pair comes out of the deploy repo's own
        // `expectedGrants()` map — the same map the on-chain assertions iterate —
        // and each is then asked of the chain with `hasRole`. Nothing about a
        // grantee is typed here, so a key added to that map appears on the page
        // by itself. That is the entire point: the hazard being reported on is a
        // hot key nobody remembered to write down.
        // Derived once and shared by the two sections below. `gh_file` is a `gh`
        // subprocess with no cache, and `LibTokenInvariants.sol` is ~126KB, so
        // fetching it per section is real transfer for an identical answer. The
        // chains are shared for the same reason, and because two sections
        // reading the same pins cannot then disagree about which chains exist.
        let mut chains = owners::parse_chain_pins(&v4, &safe, &timelock);
        for c in chains.iter_mut() {
            c.rpc_host = Chain::from_network(&c.network).map(|ch| ch.rpc_host().to_string());
        }

        let orchestrator_lib = gh_file(deploy_org, deploy_repo, owners::ORCHESTRATOR_GRANTS_PATH);
        // Role names the deploy repo spells out, keyed by id. Shared by the grant
        // maps (which write `DEFAULT_ADMIN_ROLE` as `bytes32(0)`) and the RBAC tab.
        let role_names = {
            let orchestrator =
                gh_file(deploy_org, deploy_repo, "src/concrete/ST0xOrchestrator.sol");
            let authorizer = gh_file(
                deploy_org,
                deploy_repo,
                "src/concrete/authorize/StoxOffchainAssetReceiptVaultAuthorizerV1.sol",
            );
            let access_control = rbac::openzeppelin_access_control_path(&gh_file(
                deploy_org,
                deploy_repo,
                "foundry.toml",
            ))
            .map(|path| gh_file("OpenZeppelin", "openzeppelin-contracts", &path))
            .unwrap_or_default();
            rbac::role_names(&[
                &auth,
                &timelock,
                &orchestrator,
                &authorizer,
                &access_control,
            ])
        };

        // One session per chain, so every `hasRole` for a chain hits the same
        // endpoint and the map cannot be answered by two nodes disagreeing.
        let grant_sessions: Vec<(String, Session)> = chains
            .iter()
            .filter_map(|c| {
                Chain::from_network(&c.network).map(|ch| (c.network.clone(), rpc_session(ch)))
            })
            .collect();
        let check_grant = |network: &str, target: &str, role: [u8; 32], grantee: &str| {
            let Some((_, session)) = grant_sessions.iter().find(|(n, _)| n == network) else {
                return owners::GrantOnChain::Unknown;
            };
            // An address that will not parse is not asked about as address(0)
            // — that would come back `false` and read as a revoked grant.
            let Some(data) = rpc::has_role_calldata(role, grantee) else {
                return owners::GrantOnChain::Unknown;
            };
            match curl_json(*session, &eth_call_payload(target, &data)) {
                Some(body) => match rpc::classify_bool(&body) {
                    rpc::CallClass::True => owners::GrantOnChain::Granted,
                    rpc::CallClass::False => owners::GrantOnChain::NotGranted,
                    // A revert is not a `false`: a contract that does not answer
                    // `hasRole` at all has told us nothing about the grant, and
                    // saying "not granted" would invent an answer.
                    _ => owners::GrantOnChain::Unknown,
                },
                None => owners::GrantOnChain::Unknown,
            }
        };
        let deployment_grants = owners::build_grants(
            deploy_org,
            deploy_repo,
            &deploy_sources,
            &owners::GrantSpec::authoriser(&auth, &role_names),
            &chains,
            &check_grant,
        )
        .unwrap_or(serde_json::Value::Null);
        let deployment_orchestrator_grants = owners::build_grants(
            deploy_org,
            deploy_repo,
            &deploy_sources,
            &owners::GrantSpec::orchestrator(&orchestrator_lib, &deploy_sources, &role_names),
            &chains,
            &check_grant,
        )
        .unwrap_or(serde_json::Value::Null);

        // Where the deploy repo's RBAC subgraph is published per network, and
        // the role names its sources spell out. The role history itself is read
        // by the page when it loads; see `rbac`'s module doc.
        let subgraph_workflow = gh_file(
            deploy_org,
            deploy_repo,
            ".github/workflows/deploy-subgraph.yaml",
        );
        let subgraph = rbac::parse_deploy_workflow(&subgraph_workflow);
        let subgraph_networks_src = gh_file(deploy_org, deploy_repo, "subgraph/networks.json");
        let subgraph_networks = rbac::parse_networks(&subgraph_networks_src);
        let deployment_rbac = {
            let mut doc = rbac::build_rbac(
                deploy_org,
                deploy_repo,
                subgraph.as_ref(),
                subgraph_networks.as_deref(),
                &role_names,
            );
            doc["configRegistries"] =
                serde_json::Value::Object(rbac::config_registries(&subgraph_networks_src));
            // Who each address on the tab is: every `address` constant in the
            // deploy repo's libraries, per chain. Every `.sol` the two
            // directories list is read, so a new library or pin is named
            // without a change here. Bodies this scan already fetched are
            // reused rather than fetched again.
            let fetched: [(&str, &str); 7] = [
                (owners::ORCHESTRATOR_GRANTS_PATH, &orchestrator_lib),
                ("src/lib/LibSafeInvariants.sol", &safe),
                (owners::AUTHORISER_GRANTS_PATH, &auth),
                ("src/generated/LibProdDeployV4.sol", &v4),
                ("src/lib/LibTokenInvariants.sol", &governed_tok_lib),
                ("src/lib/LibTimelockInvariants.sol", &timelock),
                ("src/lib/LibProdDeployV2BaseOverrides.sol", &overrides),
            ];
            let mut sources: Vec<(String, String)> = Vec::new();
            let mut listed_all = true;
            for dir in ["src/lib", "src/generated"] {
                let Some(listing) = gh_stdout(&[
                    "api",
                    &format!("repos/{deploy_org}/{deploy_repo}/contents/{dir}"),
                    "--jq",
                    ".[] | select(.type == \"file\") | .name",
                ]) else {
                    listed_all = false;
                    continue;
                };
                for name in listing.lines().map(str::trim) {
                    if !name.ends_with(".sol") {
                        continue;
                    }
                    let path = format!("{dir}/{name}");
                    let body = match fetched.iter().find(|(p, _)| *p == path) {
                        Some((_, b)) => b.to_string(),
                        None => gh_file(deploy_org, deploy_repo, &path),
                    };
                    sources.push((path, body));
                }
            }
            let chain_names: Vec<String> = chains.iter().map(|c| c.network.clone()).collect();
            if listed_all && !chain_names.is_empty() {
                let (mut map, unread) = addrnames::build_address_names(&sources, &chain_names);
                addrnames::add_privileged(&mut map, &privileged_body, &chain_names);
                doc["addressNames"] = map;
                doc["addressNamesUnread"] = serde_json::Value::from(unread);
            }
            doc
        };

        let deployment_registry = rbac::build_registry(&deployment_rbac, gh_file);

        let migrations_src = gh_file(deploy_org, deploy_repo, migrations::PATH);
        let renamed_on = |c: &expected::ExpectedChain, s: Session| match &c.rename_migration {
            // No rename pending, so every pin is the pre-rename value.
            None => Ok(Some(false)),
            Some(id) => migrations::renamed(&migrations_src, &c.network, id, &|calls| {
                eth_call_batch(s, calls)
            }),
        };
        let deployment_migrations = migrations::build(
            deploy_org,
            deploy_repo,
            &migrations_src,
            &|network| Chain::from_network(network).map(|ch| ch.rpc_host().to_string()),
            &|net, records| match Chain::from_network(&net.name) {
                Some(chain) => migrations::read_applied(net, records, &|calls| {
                    eth_call_batch(rpc_session(chain), calls)
                }),
                None => vec![None; records.len()],
            },
            &|net, lines| {
                let unread = (None, vec![None; lines.len()]);
                let Some(chain) = Chain::from_network(&net.name) else {
                    return unread;
                };
                let session = rpc_session(chain);
                let Some(block) = eth_block_number(session) else {
                    return unread;
                };
                let tag = rpc::block_tag(block);
                (
                    Some(block),
                    migrations::read_heads(net, lines, &|calls| {
                        eth_call_batch_at(session, calls, &tag)
                    }),
                )
            },
        );

        // Ownership of the governed vaults, which the governance migration
        // moves one `transferOwnership` at a time. Nothing else here reads a
        // vault's `owner()` — only production beacons are owner-checked — so a
        // migration that moved sixty-odd vaults would otherwise leave this page
        // showing the pre-migration owner with nothing marking it stale.
        let deployment_vault_owners = {
            // One session per chain, as the grant map does, so every `owner()`
            // for a chain is answered by the same node.
            let read = |network: &str, vs: &[String]| {
                let Some(chain) = Chain::from_network(network) else {
                    return vec![owners::VaultRead::default(); vs.len()];
                };
                let calls: Vec<(String, String)> = vs
                    .iter()
                    .flat_map(|v| {
                        [
                            (v.clone(), rpc::owner_calldata()),
                            (v.clone(), rpc::is_certification_expired_calldata()),
                        ]
                    })
                    .collect();
                let answers = eth_call_batch(rpc_session(chain), &calls);
                answers
                    .chunks(2)
                    .map(|pair| owners::VaultRead {
                        owner: pair[0].as_deref().and_then(rpc::decode_address),
                        certification_expired: pair
                            .get(1)
                            .and_then(|h| h.as_deref())
                            .and_then(rpc::decode_bool),
                    })
                    .collect()
            };
            let discover = |chain: &str| {
                let url = vaultdiscovery::endpoint(
                    subgraph.as_ref(),
                    subgraph_networks.as_deref(),
                    chain,
                )?;
                vaultdiscovery::discover(&|body| post_json(&url, body))
            };
            owners::build_vault_owners(privileged.as_deref(), &discover, &read)
        };

        // On-chain health of the pinned 0.1.1 suite on Base (#84): for each
        // generated pointer file, confirm the contract is deployed at its pinned
        // address and the live code matches BOTH the RUNTIME_CODE bytes and the
        // BYTECODE_HASH keccak. Best-effort — a failed eth_getCode marks that one
        // contract `unknown` rather than failing the scan.
        let deployment_health = {
            let (org, repo, version) = ("S01-Issuer", "st0x.deploy", "0.1.1");
            let dir = format!("src/generated/{}", version.replace('.', "_"));
            match gh_contents_entries(&gh, org, repo, &dir) {
                ContentsListing::Found(entries) => {
                    let contracts: Vec<_> = entries
                        .iter()
                        // Both spellings. A release frozen before the generator
                        // dropped the `.pointers` infix carries it; one frozen
                        // after does not. Matching only the old spelling makes
                        // a renamed record read as a tag with no contracts in
                        // it, which is the same green as a healthy one.
                        .filter(|(t, _, name)| t == "file" && name.ends_with(".sol"))
                        .map(|(_, path, name)| {
                            let src = gh_file(org, repo, path);
                            let cname = name
                                .strip_suffix(".pointers.sol")
                                .or_else(|| name.strip_suffix(".sol"))
                                .unwrap_or(name);
                            let addr = owners::parse_address_constant(&src, "DEPLOYED_ADDRESS");
                            let runtime = deployhealth::parse_hex_constant(&src, "RUNTIME_CODE");
                            let hash = deployhealth::parse_bytes32_constant(&src, "BYTECODE_HASH");
                            // One RPC session per contract, so getCode + both ERC-165
                            // probes hit the same endpoint and can't disagree.
                            let s = rpc_session(Chain::Base);
                            let onchain = addr.as_deref().and_then(|a| eth_get_code(s, a));
                            // ERC-165 conformance: supportsInterface(0x01ffc9a7) must
                            // be true and supportsInterface(0xffffffff) false, both on
                            // Base. Absent (both revert) is fine for e.g. a beacon.
                            let erc165 = match addr.as_deref() {
                                Some(a) => deployhealth::erc165_status(
                                    supports_interface(s, a, [0x01, 0xff, 0xc9, 0xa7]),
                                    supports_interface(s, a, [0xff, 0xff, 0xff, 0xff]),
                                ),
                                None => "unknown",
                            };
                            deployhealth::contract_health(
                                cname, addr, runtime, hash, onchain, erc165,
                            )
                        })
                        .collect();
                    deployhealth::build_health(
                        org,
                        repo,
                        version,
                        "base",
                        Chain::Base.rpc_host(),
                        contracts,
                    )
                    .unwrap_or(serde_json::Value::Null)
                }
                _ => serde_json::Value::Null,
            }
        };

        // Every production beacon on every chain `expected-state.json` lists,
        // read live and checked against the implementation and owner st0x.deploy
        // emits for it. A chain that cannot be read is reported unavailable
        // rather than dropped: a dropped chain renders as no section at all, which
        // reads as "no production beacons" instead of "this broke".
        let beacon_sets: Vec<serde_json::Value> = {
            let (org, repo) = (deploy_org, deploy_repo);
            let v1 = gh_file(org, repo, "src/lib/LibProdDeployV1.sol");
            // Labels only: the deploy EOA as `legacy`, Base's pre-Zoltu impls as `V1`.
            let legacy_owner = owners::parse_address_constant(&v1, "BEACON_INITIAL_OWNER");
            let base_v1_impls = [
                "STOX_RECEIPT_IMPLEMENTATION",
                "STOX_RECEIPT_VAULT_IMPLEMENTATION",
                "STOX_WRAPPED_TOKEN_VAULT_IMPLEMENTATION",
            ]
            .map(|c| owners::parse_address_constant(&v1, c));
            per_chain(
                &expected_state,
                |c| c.network.as_str(),
                |c, chain| {
                    let renamed = renamed_on(c, rpc_session(chain));
                    let beacons: Vec<_> = c
                        .beacons
                        .iter()
                        .enumerate()
                        .map(|(i, b)| {
                            let addr = Some(b.address.clone());
                            // One session per beacon so owner() + implementation()
                            // hit the same RPC and can't disagree.
                            let s = rpc_session(chain);
                            let live_owner = addr
                                .as_deref()
                                .and_then(|a| eth_call(s, a, &rpc::owner_calldata()))
                                .and_then(|hex| rpc::decode_address(&hex));
                            let live_impl = addr
                                .as_deref()
                                .and_then(|a| eth_call(s, a, &rpc::implementation_calldata()))
                                .and_then(|hex| rpc::decode_address(&hex));
                            let v1_impl = (c.network == owners::REFERENCE_NETWORK)
                                .then(|| base_v1_impls.get(i).cloned().flatten())
                                .flatten();
                            deployhealth::beacon_health(
                                b.name,
                                addr,
                                &deployhealth::BeaconOwners {
                                    expected: &b.owner,
                                    safe: Some(&c.safe.address),
                                    legacy: legacy_owner.as_deref(),
                                },
                                renamed.as_ref().map(|r| b.expected_implementation(*r)),
                                v1_impl.as_deref(),
                                live_owner,
                                live_impl,
                            )
                        })
                        .collect();
                    deployhealth::build_beacons(
                        org,
                        repo,
                        &c.network,
                        chain.rpc_host(),
                        Some(&c.safe.address),
                        beacons,
                    )
                    .unwrap_or_else(|| {
                        deployhealth::beacons_unavailable(
                            Some(&c.network),
                            Some(chain.rpc_host()),
                            "expected-state.json lists no beacons for this chain",
                        )
                    })
                },
            )
        };

        // Every infra fact `expected-state.json` pins per chain, read live.
        let infra_sets: Vec<serde_json::Value> = per_chain(
            &expected_state,
            |c| c.network.as_str(),
            |c, chain| {
                let s = rpc_session(chain);
                let has_code = |a: &str| code_deployed(s, a).map(|b| b.to_string());
                let codehash =
                    |a: &str| live_codehash(s, a).map(|h| h.unwrap_or_else(|| "none".to_string()));
                let call_addr = |a: &str, data: String| {
                    eth_call(s, a, &data).and_then(|h| rpc::decode_address(&h))
                };
                let tl = &c.timelock.code.address;
                let o = &c.orchestrator;
                let live = deployhealth::InfraLive {
                    beacon_set_deployer_has_code: has_code(&c.beacon_set_deployer),
                    beacon_codehashes: c.beacons.iter().map(|b| codehash(&b.address)).collect(),
                    timelock_codehash: codehash(tl),
                    timelock_min_delay: eth_call(s, tl, &rpc::min_delay_calldata())
                        .and_then(|h| rpc::decode_uint(&h))
                        .map(|d| d.to_string()),
                    orchestrator_set_deployer_has_code: has_code(&o.set_deployer),
                    orchestrator_beacon_codehash: codehash(&o.beacon),
                    orchestrator_beacon_implementation: call_addr(
                        &o.beacon,
                        rpc::implementation_calldata(),
                    ),
                    orchestrator_beacon_owner: call_addr(&o.beacon, rpc::owner_calldata()),
                    orchestrator_instance_beacon: eth_get_storage_at(
                        s,
                        &o.instance,
                        ERC1967_BEACON_SLOT,
                    )
                    .and_then(|h| rpc::decode_address(&h)),
                    authoriser_codehash: codehash(&c.authoriser.address),
                    eu_authoriser_codehash: codehash(&c.eu_authoriser.address),
                    beacon_binding_values: c
                        .beacon_bindings
                        .iter()
                        .map(|b| {
                            rpc::get_v5_calldata(&b.authority, &b.name)
                                .and_then(|data| {
                                    curl_json(s, &eth_call_payload(&b.registry, &data))
                                })
                                .and_then(|body| rpc::get_v5_reply_value(&body))
                        })
                        .collect(),
                };
                deployhealth::build_infra(
                    deploy_org,
                    deploy_repo,
                    &c.network,
                    chain.rpc_host(),
                    deployhealth::infra_rows(c, live),
                )
            },
        );

        // Every Zoltu suite and every token leg `expected-state.json` pins per
        // chain, read live.
        let code_token_sets: Vec<serde_json::Value> = per_chain(
            &expected_state,
            |c| c.network.as_str(),
            |c, chain| {
                let s = rpc_session(chain);
                let codehash =
                    |a: &str| live_codehash(s, a).map(|h| h.unwrap_or_else(|| "none".to_string()));
                let call_addr = |a: &str, data: String| {
                    eth_call(s, a, &data).and_then(|h| rpc::decode_address(&h))
                };
                let call_str = |a: &str, data: String| {
                    eth_call(s, a, &data).and_then(|h| rpc::decode_string(&h))
                };
                let decimals = |a: &str| {
                    eth_call(s, a, &rpc::decimals_calldata()).and_then(|h| rpc::decode_u8(&h))
                };
                let beacon_slot = |a: &str| {
                    eth_get_storage_at(s, a, ERC1967_BEACON_SLOT)
                        .and_then(|h| rpc::decode_address(&h))
                };
                let renamed = renamed_on(c, s);
                let mut rows: Vec<serde_json::Value> = c
                    .zoltu
                    .iter()
                    .map(|z| deployhealth::zoltu_row(z, codehash(&z.code.address)))
                    .collect();
                let token_live = |l: deployhealth::Legs| {
                    let rv = l.receipt_vault;
                    let rc = l.receipt;
                    let wv = l.wrapped_token_vault;
                    deployhealth::TokenLive {
                        receipt_vault_name: call_str(rv, rpc::name_calldata()),
                        receipt_vault_symbol: call_str(rv, rpc::symbol_calldata()),
                        receipt_vault_decimals: decimals(rv),
                        receipt_vault_receipt: call_addr(rv, rpc::receipt_calldata()),
                        receipt_vault_owner: call_addr(rv, rpc::owner_calldata()),
                        receipt_vault_authoriser: call_addr(rv, rpc::authorizer_calldata()),
                        receipt_vault_beacon: beacon_slot(rv),
                        receipt_vault_codehash: codehash(rv),
                        receipt_manager: call_addr(rc, rpc::manager_calldata()),
                        receipt_beacon: beacon_slot(rc),
                        receipt_codehash: codehash(rc),
                        wrapped_token_vault_name: call_str(wv, rpc::name_calldata()),
                        wrapped_token_vault_symbol: call_str(wv, rpc::symbol_calldata()),
                        wrapped_token_vault_decimals: decimals(wv),
                        wrapped_token_vault_asset: call_addr(wv, rpc::asset_calldata()),
                        wrapped_token_vault_beacon: beacon_slot(wv),
                        wrapped_token_vault_codehash: codehash(wv),
                    }
                };
                for t in &c.tokens {
                    let live = token_live(t.into());
                    rows.extend(deployhealth::token_rows(t, renamed.as_ref().copied(), live));
                }
                if let Some(q) = &c.qsep {
                    rows.extend(deployhealth::qsep_rows(q, &token_live(q.into())));
                }
                deployhealth::build_infra(
                    deploy_org,
                    deploy_repo,
                    &c.network,
                    chain.rpc_host(),
                    rows,
                )
            },
        );

        // Every v2 deployment and beacon `expected-state.json` pins per chain, read live.
        let v2_sets: Vec<serde_json::Value> = per_chain(
            &expected_v2,
            |c| c.network.as_str(),
            |c, chain| {
                let s = rpc_session(chain);
                let codehash =
                    |a: &str| live_codehash(s, a).map(|h| h.unwrap_or_else(|| "none".to_string()));
                let call_addr = |a: &str, data: String| {
                    eth_call(s, a, &data).and_then(|h| rpc::decode_address(&h))
                };
                let rows = deployhealth::v2_rows(
                    c,
                    c.deployments
                        .iter()
                        .map(|z| codehash(&z.code.address))
                        .collect(),
                    c.beacons
                        .iter()
                        .map(|b| deployhealth::V2BeaconLive {
                            implementation: call_addr(&b.address, rpc::implementation_calldata()),
                            owner: call_addr(&b.address, rpc::owner_calldata()),
                        })
                        .collect(),
                );
                deployhealth::build_infra(
                    deploy_org,
                    deploy_repo,
                    &c.network,
                    chain.rpc_host(),
                    rows,
                )
            },
        );

        // Explorer source verification of every contract the infra, Zoltu +
        // tokens and v2 sections report, per chain.
        let verification_sets: Vec<serde_json::Value> = {
            let foundry = gh_file(deploy_org, deploy_repo, "foundry.toml");
            let docs: Vec<&serde_json::Value> = infra_sets
                .iter()
                .chain(&code_token_sets)
                .chain(&v2_sets)
                .filter(|d| d["unavailable"] != true)
                .collect();
            let mut networks: Vec<String> = Vec::new();
            for n in docs.iter().filter_map(|d| d["network"].as_str()) {
                if !networks.iter().any(|x| x == n) {
                    networks.push(n.to_string());
                }
            }
            networks
                .iter()
                .map(|network| {
                    let api = if foundry.is_empty() {
                        Err(format!(
                            "{deploy_org}/{deploy_repo}'s foundry.toml could not be read"
                        ))
                    } else {
                        verification::explorer(&foundry, network, |v| std::env::var(v).ok())
                    }
                    .and_then(|e| {
                        let live_id = || {
                            Chain::from_network(network).and_then(|c| eth_chain_id(rpc_session(c)))
                        };
                        verification::api_url(&e, live_id).map(|api| (api, e.key))
                    });
                    match api {
                        Err(reason) => verification::unavailable(network, &reason),
                        Ok((api, key)) => {
                            let rows = verification::contracts(&docs, network)
                                .iter()
                                .map(|(a, cs)| {
                                    let body = curl_get(&verification::source_url(
                                        &api,
                                        a,
                                        key.as_deref(),
                                    ));
                                    verification::row(a, cs, body.as_deref())
                                })
                                .collect();
                            verification::build(
                                deploy_org,
                                deploy_repo,
                                network,
                                &verification::explorer_host(&api),
                                rows,
                            )
                        }
                    }
                })
                .collect()
        };

        // Every Safe fact `expected-state.json` pins per chain, read live.
        let safe_sets: Vec<serde_json::Value> = per_chain(
            &expected_state,
            |c| c.network.as_str(),
            |c, chain| {
                let live = live_safe(rpc_session(chain), &c.safe.address);
                let mut doc = owners::safe_facts(&c.safe, &live);
                doc["network"] = json!(c.network);
                doc["rpcHost"] = json!(chain.rpc_host());
                doc
            },
        );

        let registry_sets = deployhealth::registry_reconcile(&expected_state, |path| {
            gh_file(
                deployhealth::REGISTRY_ORG,
                deployhealth::REGISTRY_REPO,
                path,
            )
        });

        let listing_sets: Vec<serde_json::Value> = match &expected_state {
            Err(e) => vec![json!({
                "expectedState": expected::EXPECTED_STATE_PATH,
                "unavailable": true,
                "reason": e.to_string(),
            })],
            Ok(chains) => {
                let nasdaq = fetch_nasdaq();
                let wanted: std::collections::HashSet<String> = chains
                    .iter()
                    .flat_map(|c| &c.tokens)
                    .filter_map(|t| t.asset_id.clone())
                    .collect();
                // No declared ISIN leaves every GLEIF row unavailable, so skip the download.
                let gleif = if wanted.is_empty() {
                    None
                } else {
                    fetch_gleif(&wanted)
                };
                chains
                    .iter()
                    .map(|c| {
                        let sources = listing::Sources {
                            registry: listing::parse_registry(&gh_file(
                                deployhealth::REGISTRY_ORG,
                                deployhealth::REGISTRY_REPO,
                                &deployhealth::registry_list_path(&c.network),
                            )),
                            nasdaq: nasdaq.clone(),
                            gleif: gleif.clone(),
                        };
                        let rows: Vec<serde_json::Value> = c
                            .tokens
                            .iter()
                            .flat_map(|t| {
                                listing::token_rows(
                                    &listing::Declared {
                                        symbol: &t.symbol,
                                        wrapped_token_vault: &t.wrapped_token_vault,
                                        asset_id: t.asset_id.as_deref(),
                                        listing_ticker: t.listing_ticker.as_deref(),
                                        listing_name: t.listing_name.as_deref(),
                                        region: t.region.as_deref(),
                                    },
                                    &sources,
                                )
                            })
                            .collect();
                        json!({ "network": c.network, "rows": rows })
                    })
                    .collect()
            }
        };

        let doc = json!({
            "generatedAt": now,
            "auditGraph": audit_graph,
            "deploymentOwners": deployment_owners,
            "deploymentGrants": deployment_grants,
            "deploymentOrchestratorGrants": deployment_orchestrator_grants,
            "deploymentVaultOwners": deployment_vault_owners,
            "deploymentRbac": deployment_rbac,
            "deploymentRegistry": deployment_registry,
            "deploymentMigrations": deployment_migrations,
            "deploymentHealth": deployment_health,
            "deploymentBeacons": beacon_sets,
            "deploymentInfra": infra_sets,
            "deploymentV2": v2_sets,
            "deploymentCodeTokens": code_token_sets,
            "deploymentVerification": verification_sets,
            "deploymentSafes": safe_sets,
            "deploymentTokens": registry_sets,
            "deploymentListings": listing_sets,
            "declaredState": declared_state,
            // Every org scanned. `org` stays as a joined display string so any
            // reader that has not moved to `orgs` still shows something sensible.
            "orgs": orgs,
            "org": orgs.join(", "),
            "totalRepos": total,
            "reposWithFindings": findings.len(),
            "reposWholeRepoAudited": audited,
            "reposNeverAudited": total - audited,
            "reposExternallyAudited": externally_audited,
            "reposNeverExternallyAudited": protofire_total - externally_audited,
            "summary": summary.iter().map(|(s, n)| (s.to_string(), serde_json::Value::from(*n))).collect::<serde_json::Map<String, serde_json::Value>>(),
            "repos": findings.iter().map(|(r, org, sigs)| json!({"name": r, "org": org, "signals": sigs})).collect::<Vec<_>>(),
            "audits": results.iter().map(|r| {
                // Open findings from the audit skill, alongside the run stamp: a
                // repo can be freshly audited AND still carry open findings.
                let open = open_audit_issues(&audit_issue_counts, &audit_issue_orgs, &r.org, &r.name);
                // The newest adversarial-mutation run: when, and at which commit.
                let mutation = r.last_mutation.as_ref().map_or(serde_json::Value::Null, |m| json!({
                    "timestamp": m.timestamp,
                    "commit": m.commit,
                    "skillVersion": m.skill_version,
                    "scope": m.scope,
                }));
                match &r.last_audit {
                    None => json!({ "name": r.name, "org": r.org, "lastAudit": serde_json::Value::Null, "openAuditIssues": open, "lastMutation": mutation }),
                    Some(a) => json!({ "name": r.name, "org": r.org, "openAuditIssues": open, "lastMutation": mutation, "lastAudit": {
                        "auditedAt": a.audited_at,
                        "auditedCommit": a.audited_commit,
                        "skillVersion": a.skill_version,
                        "stale": a.stale,
                    }}),
                }
            }).collect::<Vec<_>>(),
            "protofireAudits": pf_view.iter().map(|r| {
                let p = &r.protofire;
                let days = if p.audited_date.is_empty() {
                    serde_json::Value::Null
                } else {
                    days_between(&p.audited_date, &now).map_or(serde_json::Value::Null, serde_json::Value::from)
                };
                json!({
                    "name": r.name,
                    "org": r.org,
                    "hasProtofireAudit": p.has_pdf,
                    "externalAudit": p.external_audit.as_str(),
                    "auditPdfs": p.pdfs.iter().map(|pdf| json!({
                        "filename": pdf.filename,
                        "path": pdf.path,
                        "lastCommitIso": pdf.last_commit_iso,
                        "auditDateIso": pdf.audit_date_iso,
                    })).collect::<Vec<_>>(),
                    "referencePdfIndex": p.reference_pdf_index,
                    "auditedRef": p.audited_ref,
                    "anchorKind": p.anchor_kind,
                    "tagConventionAbsent": p.tag_convention_absent,
                    "auditedDate": if p.audited_date.is_empty() { serde_json::Value::Null } else { serde_json::Value::from(p.audited_date.clone()) },
                    "latestTag": p.latest_tag,
                    "latestTagIso": p.latest_tag_iso,
                    "isStale": match (p.has_pdf, p.is_stale) { (true, Some(b)) => serde_json::Value::from(b), _ => serde_json::Value::Null },
                    "sourceLocChangedSinceAudit": p.source_loc,
                    "fullSourceLoc": r.full_source_loc,
                    "sourceLocAddedSinceAudit": p.source_loc_added,
                    "sourceLocRemovedSinceAudit": p.source_loc_removed,
                    "filesChangedSinceAudit": p.files_changed,
                    "commitsSinceAudit": p.commits_since,
                    "sourceDriftTruncated": p.source_drift_truncated,
                    // Comment churn counted apart from code: a NatSpec-only edit
                    // shows here and leaves the audit CURRENT.
                    "commentLocAddedSinceAudit": p.comment_loc_added,
                    "commentLocRemovedSinceAudit": p.comment_loc_removed,
                    "codeLocAddedSinceAudit": p.code_loc_added,
                    "codeLocRemovedSinceAudit": p.code_loc_removed,
                    "driftFullyClassified": p.drift_fully_classified,
                    "compareUrl": p.compare_url,
                    "daysSinceAudit": days,
                })
            }).collect::<Vec<_>>(),
            // The untested-external-surface check (claude-audit-skills#54), one
            // entry per Foundry repo. `state` keeps a failed clone (`unknown`)
            // apart from a confirmed verdict (`analyzed`); the counts are null
            // on unknown so nothing reads as a zero the scan never measured.
            "untestedExternals": ue_view.iter().map(|r| match &r.untested {
                None => json!({
                    "name": r.name,
                    "org": r.org,
                    "state": "unknown",
                    "externalFunctions": serde_json::Value::Null,
                    "testFiles": serde_json::Value::Null,
                    "sourcesUnparsed": serde_json::Value::Null,
                    "untested": serde_json::Value::Null,
                }),
                Some(u) => json!({
                    "name": r.name,
                    "org": r.org,
                    "state": "analyzed",
                    "externalFunctions": u.external_count,
                    "testFiles": u.test_files,
                    "sourcesUnparsed": u.sources_unparsed,
                    "untested": u.untested.iter().map(|f| json!({
                        "contract": f.contract,
                        "function": f.function,
                        "file": f.file,
                    })).collect::<Vec<_>>(),
                }),
            }).collect::<Vec<_>>(),
        });
        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).is_ok() {
            eprintln!("wrote {path} ({} repos with findings)", findings.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    // ---- per_chain ----

    /// An unreadable expected-state is one unavailable entry carrying its error.
    #[test]
    fn per_chain_reports_an_unreadable_expected_state_with_its_error() {
        let err: Result<Vec<String>, _> = Err(expected::ExpectedError::NoChains);
        let got = per_chain(&err, |c| c.as_str(), |_, _| json!("read"));
        assert_eq!(
            got,
            [json!({
                "network": null,
                "rpcHost": null,
                "unavailable": true,
                "reason": "expected-state.json lists no chains",
            })]
        );
    }

    /// A chain this scanner has no RPC endpoints for is reported by name, in order, never dropped.
    #[test]
    fn per_chain_reports_a_chain_without_rpc_endpoints_by_name() {
        let chains: Result<Vec<String>, expected::ExpectedError> =
            Ok(vec!["base".into(), "nochain".into(), "ethereum".into()]);
        let got = per_chain(&chains, |c| c.as_str(), |c, _| json!({ "read": c }));
        assert_eq!(
            got,
            [
                json!({ "read": "base" }),
                json!({
                    "network": "nochain",
                    "rpcHost": null,
                    "unavailable": true,
                    "reason": "this scanner has no RPC endpoints for this chain",
                }),
                json!({ "read": "ethereum" }),
            ]
        );
    }

    // ---- batch failover ----

    const REFUSED: &[u8] =
        br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32005,"message":"rate limited"}}"#;

    fn calls(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("0x{i:040x}"), "0x8da5cb5b".to_string()))
            .collect()
    }

    /// Answers a single call with its own `to`, so a slot's answer proves which
    /// call it came from.
    fn single_answer(payload: &str) -> Option<Vec<u8>> {
        let to = payload.split(r#""to":""#).nth(1)?.split('"').next()?;
        Some(format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{to}"}}"#).into_bytes())
    }

    #[test]
    fn a_batch_every_endpoint_refuses_is_read_call_by_call() {
        let calls = calls(ETH_CALL_BATCH_CHUNK + 3);
        let post = |_: &str, payload: &str| {
            if payload.starts_with('[') {
                Some(REFUSED.to_vec())
            } else {
                single_answer(payload)
            }
        };
        let got = eth_call_batch_via(&["a", "b"], 0, &calls, &post);
        let want: Vec<Option<String>> = calls.iter().map(|(to, _)| Some(to.clone())).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn a_batch_one_endpoint_refuses_goes_to_the_next() {
        let calls = calls(2);
        let singles = std::cell::Cell::new(0);
        let post = |rpc: &str, payload: &str| {
            if !payload.starts_with('[') {
                singles.set(singles.get() + 1);
                return None;
            }
            if rpc == "refuses" {
                return Some(REFUSED.to_vec());
            }
            Some(
                br#"[{"jsonrpc":"2.0","id":1,"result":"0xbb"},{"jsonrpc":"2.0","id":0,"result":"0xaa"}]"#
                    .to_vec(),
            )
        };
        let got = eth_call_batch_via(&["refuses", "answers"], 0, &calls, &post);
        assert_eq!(
            got,
            vec![Some("0xaa".to_string()), Some("0xbb".to_string())]
        );
        assert_eq!(singles.get(), 0);
    }

    #[test]
    fn a_batch_slot_answered_with_an_error_is_asked_of_the_next_endpoint() {
        let calls = calls(3);
        let post = |rpc: &str, payload: &str| {
            if !payload.starts_with('[') {
                return None;
            }
            if rpc == "partial" {
                return Some(
                    br#"[{"jsonrpc":"2.0","id":0,"result":"0xaa"},{"jsonrpc":"2.0","id":1,"error":{"code":-32007,"message":"25/second request limit reached"}},{"jsonrpc":"2.0","id":2,"result":"0xcc"}]"#
                        .to_vec(),
                );
            }
            let v: serde_json::Value = serde_json::from_str(payload).unwrap();
            let asked = v.as_array().unwrap();
            assert_eq!(asked.len(), 1, "only the unanswered slot is re-asked");
            assert_eq!(asked[0]["params"][0]["to"], calls[1].0.as_str());
            Some(br#"[{"jsonrpc":"2.0","id":0,"result":"0xbb"}]"#.to_vec())
        };
        let got = eth_call_batch_via(&["partial", "answers"], 0, &calls, &post);
        assert_eq!(
            got,
            vec![
                Some("0xaa".to_string()),
                Some("0xbb".to_string()),
                Some("0xcc".to_string())
            ]
        );
    }

    #[test]
    fn a_batch_slot_no_endpoint_answers_is_read_singly() {
        let calls = calls(2);
        let post = |_: &str, payload: &str| {
            if !payload.starts_with('[') {
                return single_answer(payload);
            }
            let v: serde_json::Value = serde_json::from_str(payload).unwrap();
            let items: Vec<serde_json::Value> = v
                .as_array()
                .unwrap()
                .iter()
                .map(|q| {
                    if q["params"][0]["to"] == calls[0].0.as_str() {
                        serde_json::json!({"jsonrpc":"2.0","id":q["id"],"result":"0xaa"})
                    } else {
                        serde_json::json!({"jsonrpc":"2.0","id":q["id"],"error":{"code":-32007,"message":"25/second request limit reached"}})
                    }
                })
                .collect();
            Some(serde_json::to_vec(&items).unwrap())
        };
        let got = eth_call_batch_via(&["a", "b"], 0, &calls, &post);
        assert_eq!(
            got,
            vec![Some("0xaa".to_string()), Some(calls[1].0.clone())]
        );
    }

    /// Every post as `(endpoint, the calls' to, batched)`.
    type Posts = std::cell::RefCell<Vec<(String, Vec<String>, bool)>>;

    /// Records every post and answers a batched call with the error `code(endpoint, to)`
    /// names, else with its own `to`.
    fn recorded<'a>(
        posts: &'a Posts,
        code: impl Fn(&str, &str) -> Option<i64> + 'a,
    ) -> impl Fn(&str, &str) -> Option<Vec<u8>> + 'a {
        move |rpc: &str, payload: &str| {
            let v: serde_json::Value = serde_json::from_str(payload).unwrap();
            let to = |q: &serde_json::Value| q["params"][0]["to"].as_str().unwrap().to_string();
            let Some(asked) = v.as_array() else {
                posts
                    .borrow_mut()
                    .push((rpc.to_string(), vec![to(&v)], false));
                return single_answer(payload);
            };
            let tos: Vec<String> = asked.iter().map(to).collect();
            posts
                .borrow_mut()
                .push((rpc.to_string(), tos.clone(), true));
            let items: Vec<serde_json::Value> = asked
                .iter()
                .zip(&tos)
                .map(|(q, to)| match code(rpc, to) {
                    Some(c) => {
                        json!({"jsonrpc":"2.0","id":q["id"],"error":{"code":c,"message":"error"}})
                    }
                    None => json!({"jsonrpc":"2.0","id":q["id"],"result":to}),
                })
                .collect();
            Some(serde_json::to_vec(&items).unwrap())
        }
    }

    #[test]
    fn a_reverted_batch_slot_is_not_asked_again() {
        let calls = calls(2);
        let (reverts, limited) = (calls[0].0.clone(), calls[1].0.clone());
        for revert in [3, -32000] {
            let posts = Posts::default();
            let post = recorded(&posts, |_, to| {
                if to == reverts {
                    Some(revert)
                } else {
                    Some(-32005)
                }
            });
            let got = eth_call_batch_via(&["a", "b"], 0, &calls, &post);
            assert_eq!(got, vec![None, Some(limited.clone())], "{revert}");
            assert_eq!(
                posts.take(),
                vec![
                    (
                        "a".to_string(),
                        vec![reverts.clone(), limited.clone()],
                        true
                    ),
                    ("b".to_string(), vec![limited.clone()], true),
                    ("a".to_string(), vec![limited.clone()], false),
                ],
                "{revert}"
            );
        }
    }

    #[test]
    fn a_rate_limited_batch_slot_is_asked_of_the_next_endpoint() {
        let calls = calls(2);
        let (answered, limited) = (calls[0].0.clone(), calls[1].0.clone());
        for limit in [-32005, -32007] {
            let posts = Posts::default();
            let post = recorded(&posts, |rpc, to| {
                (rpc == "a" && to == limited).then_some(limit)
            });
            let got = eth_call_batch_via(&["a", "b"], 0, &calls, &post);
            assert_eq!(
                got,
                vec![Some(answered.clone()), Some(limited.clone())],
                "{limit}"
            );
            assert_eq!(
                posts.take(),
                vec![
                    (
                        "a".to_string(),
                        vec![answered.clone(), limited.clone()],
                        true
                    ),
                    ("b".to_string(), vec![limited.clone()], true),
                ],
                "{limit}"
            );
        }
    }

    #[test]
    fn a_rate_limited_batch_slot_no_endpoint_answers_is_asked_singly() {
        let calls = calls(2);
        let (answered, limited) = (calls[0].0.clone(), calls[1].0.clone());
        for limit in [-32005, -32007] {
            let posts = Posts::default();
            let post = recorded(&posts, |_, to| (to == limited).then_some(limit));
            let got = eth_call_batch_via(&["a", "b"], 0, &calls, &post);
            assert_eq!(
                got,
                vec![Some(answered.clone()), Some(limited.clone())],
                "{limit}"
            );
            assert_eq!(
                posts.take(),
                vec![
                    (
                        "a".to_string(),
                        vec![answered.clone(), limited.clone()],
                        true
                    ),
                    ("b".to_string(), vec![limited.clone()], true),
                    ("a".to_string(), vec![limited.clone()], false),
                ],
                "{limit}"
            );
        }
    }

    #[test]
    fn a_batch_at_a_block_asks_every_call_at_that_block_batched_or_single() {
        let calls = calls(ETH_CALL_BATCH_CHUNK + 1);
        let sent = std::cell::RefCell::new(Vec::new());
        let post = |_: &str, payload: &str| {
            sent.borrow_mut().push(payload.to_string());
            if payload.starts_with('[') {
                Some(REFUSED.to_vec())
            } else {
                single_answer(payload)
            }
        };
        let got = eth_call_batch_at_via(&["a"], 0, &calls, "0x2a", &post);
        let want: Vec<Option<String>> = calls.iter().map(|(to, _)| Some(to.clone())).collect();
        assert_eq!(got, want);
        let sent = sent.borrow();
        assert_eq!(
            sent.iter().filter(|p| !p.starts_with('[')).count(),
            calls.len()
        );
        assert_every_call_asked_at(&sent, "0x2a");
    }

    #[test]
    fn a_batch_asks_every_call_at_the_latest_block_batched_or_single() {
        let calls = calls(ETH_CALL_BATCH_CHUNK + 1);
        let sent = std::cell::RefCell::new(Vec::new());
        let post = |_: &str, payload: &str| {
            sent.borrow_mut().push(payload.to_string());
            if payload.starts_with('[') {
                Some(REFUSED.to_vec())
            } else {
                single_answer(payload)
            }
        };
        let got = eth_call_batch_via(&["a"], 0, &calls, &post);
        let want: Vec<Option<String>> = calls.iter().map(|(to, _)| Some(to.clone())).collect();
        assert_eq!(got, want);
        let sent = sent.borrow();
        assert_eq!(
            sent.iter().filter(|p| !p.starts_with('[')).count(),
            calls.len()
        );
        assert_every_call_asked_at(&sent, "latest");
    }

    #[test]
    fn a_single_call_is_asked_at_the_latest_block() {
        let p = eth_call_payload("0xab", "0x8da5cb5b");
        let v: serde_json::Value = serde_json::from_str(&p).unwrap();
        assert_eq!(
            v["params"][0],
            serde_json::json!({"to": "0xab", "data": "0x8da5cb5b"})
        );
        assert_every_call_asked_at(&[p], "latest");
    }

    fn assert_every_call_asked_at(sent: &[String], tag: &str) {
        for p in sent {
            let v: serde_json::Value = serde_json::from_str(p).unwrap();
            let asks: Vec<serde_json::Value> = match v {
                serde_json::Value::Array(a) => a,
                one => vec![one],
            };
            for a in asks {
                assert_eq!(a["method"], "eth_call", "{p}");
                assert_eq!(a["params"][1], tag, "{p}");
            }
        }
    }

    // ---- chain endpoint coverage ----

    /// Every network the deploy repo pins must resolve to a chain, or the page
    /// reports a live deployment as unread. HyperEVM, Robinhood and BSC read
    /// `unknown` for every probe until these arms existed — 177 vault rows and
    /// three whole grant maps.
    #[test]
    fn every_pinned_network_resolves_to_a_chain() {
        for n in ["base", "ethereum", "hyperevm", "robinhood", "bsc"] {
            assert!(
                Chain::from_network(n).is_some(),
                "no endpoint set for pinned network {n}"
            );
        }
    }

    /// The names are the deploy repo's lowercased constant suffixes. A prettier
    /// label here silently stops matching `parse_chain_pins`, which is the
    /// failure this asserts against rather than describes.
    #[test]
    fn an_unpinned_or_misspelled_network_resolves_to_nothing() {
        for n in [
            "hyper-evm",
            "HyperEVM",
            "bnb",
            "robinhood-chain",
            "polygon",
            "",
        ] {
            assert!(
                Chain::from_network(n).is_none(),
                "{n} should not resolve to a chain"
            );
        }
    }

    /// Each chain must carry its OWN endpoints and host. Sharing a set would
    /// read one chain's addresses against another's node, which answers "not
    /// deployed" for live contracts — a silent downgrade, not an error.
    #[test]
    fn each_chain_has_its_own_non_empty_endpoint_set() {
        let chains = [
            Chain::Base,
            Chain::Ethereum,
            Chain::HyperEvm,
            Chain::Robinhood,
            Chain::Bsc,
            Chain::ZeroG,
        ];
        let mut hosts = std::collections::HashSet::new();
        let mut firsts = std::collections::HashSet::new();
        for c in chains {
            assert!(!c.rpcs().is_empty(), "{c:?} has no endpoints");
            assert!(
                c.rpcs().iter().all(|u| u.starts_with("https://")),
                "{c:?} has a non-https endpoint"
            );
            assert!(hosts.insert(c.rpc_host()), "{c:?} reuses another host");
            assert!(firsts.insert(c.rpcs()[0]), "{c:?} reuses another endpoint");
            // Ties the variant to its OWN set. Uniqueness alone does not:
            // swapping two chains' endpoint arrays keeps every set non-empty,
            // https and distinct, so the scan would read one chain's addresses
            // against another chain's node — which answers "not deployed" for
            // live contracts, a silent downgrade rather than an error. The host
            // is the reported provenance, so it must name the endpoint actually
            // tried first.
            assert_eq!(
                c.rpcs()[0],
                format!("https://{}", c.rpc_host()),
                "{c:?}'s reported host is not its first endpoint"
            );
        }
    }

    // ---- named-repo validation ----

    /// The three fetch outcomes must stay three: a 404 is a real absence, a
    /// failed fetch knows nothing. Collapsing them either aborts a legitimate
    /// scan on a rate limit, or scans a repo that does not exist and calls it
    /// clean — the defect this check exists for.
    #[test]
    fn a_failed_existence_check_is_unverified_not_missing() {
        assert_eq!(
            classify_repo_check(&FetchOutcome::Found("rain.dia".into())),
            RepoCheck::Exists
        );
        assert_eq!(
            classify_repo_check(&FetchOutcome::NotFound),
            RepoCheck::Missing
        );
        assert_eq!(
            classify_repo_check(&FetchOutcome::Failed),
            RepoCheck::Unverified
        );
    }

    #[test]
    fn named_repos_partition_into_missing_and_unverified() {
        let named = vec![
            ("rainlanguage".to_string(), "rain.dia".to_string()),
            ("rainlanguage".to_string(), "rain.nope".to_string()),
            ("rainlanguage".to_string(), "rain.flaky".to_string()),
        ];
        let (missing, unverified) = partition_named_repos(&named, |_org, repo| match repo {
            "rain.nope" => RepoCheck::Missing,
            "rain.flaky" => RepoCheck::Unverified,
            _ => RepoCheck::Exists,
        });
        assert_eq!(missing, vec!["rainlanguage/rain.nope".to_string()]);
        assert_eq!(unverified, vec!["rainlanguage/rain.flaky".to_string()]);
    }

    /// The reported bug: `roh-scan --help` used to scan a repo called `--help`
    /// and print "no findings, 0/1 repos". `--help` never reaches the repo list
    /// now, and were any nonexistent name to reach it, the scan aborts instead
    /// of reporting it clean.
    #[test]
    fn a_nonexistent_named_repo_is_fatal_never_a_clean_result() {
        let named = vec![("rainlanguage".to_string(), "--help".to_string())];
        let (missing, _) = partition_named_repos(&named, |_, _| RepoCheck::Missing);
        assert_eq!(
            missing,
            vec!["rainlanguage/--help".to_string()],
            "an unknown repo name must be reported, not scanned"
        );
    }

    #[test]
    fn every_repo_existing_partitions_to_nothing() {
        let named = vec![("rainlanguage".to_string(), "rain.dia".to_string())];
        let (missing, unverified) = partition_named_repos(&named, |_, _| RepoCheck::Exists);
        assert!(missing.is_empty() && unverified.is_empty());
    }

    // ---- consumers mode: org resolution ----

    /// The final fallback must span every rain org. Defaulting to `rainlanguage`
    /// alone answers a cross-org question wrongly and silently — S01-Issuer's
    /// st0x.deploy is a real consumer of rainlanguage packages.
    #[test]
    fn consumer_orgs_falls_back_to_every_rain_org_not_just_rainlanguage() {
        let got = consumer_orgs(None, None, None);
        assert_eq!(got.len(), cli::RAIN_ORGS.len());
        assert!(got.contains(&"S01-Issuer".to_string()));
        assert!(got.contains(&"rainlanguage".to_string()));
    }

    #[test]
    fn consumer_orgs_precedence_is_flag_then_orgs_then_org() {
        let flag = vec!["only-this".to_string()];
        assert_eq!(
            consumer_orgs(Some(&flag), Some("a b".into()), Some("c".into())),
            vec!["only-this".to_string()]
        );
        assert_eq!(
            consumer_orgs(None, Some("a b".into()), Some("c".into())),
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            consumer_orgs(None, None, Some("c".into())),
            vec!["c".to_string()]
        );
        // an empty/blank env var is not a selection, so the default still applies
        assert_eq!(
            consumer_orgs(None, Some("   ".into()), None).len(),
            cli::RAIN_ORGS.len()
        );
    }

    // ---- consumers mode: reading one repo's manifests ----

    /// The jq-processed shape `gh_tree_paths` reads: `.truncated` on the first
    /// line, then one blob path per line.
    fn tree_paths(paths: &[&str], truncated: bool) -> FetchOutcome {
        let mut out = format!("{truncated}\n");
        for p in paths {
            out.push_str(p);
            out.push('\n');
        }
        FetchOutcome::Found(out)
    }

    fn file(content: &str) -> FetchOutcome {
        FetchOutcome::Found(content.to_string())
    }

    /// The failure that motivated this mode, end to end: rainlanguage/rainlang
    /// has NO foundry.lock. A foundry.lock-shaped sweep finds no file, reads
    /// that as "no dependencies" and drops a real consumer — wrong answer, exit
    /// 0, no error. Every other shape it does have must find it.
    #[test]
    fn a_consumer_with_no_foundry_lock_is_still_found() {
        let gh = FakeGh::new(vec![
            (
                "git/trees",
                tree_paths(
                    &["foundry.toml", "soldeer.lock", "remappings.txt", "src/A.sol"],
                    false,
                ),
            ),
            (
                "contents/foundry.toml",
                file("[package]\nname = \"rainlang\"\n\n[dependencies]\n\"rain-solmem\" = \"0.1.3\"\n"),
            ),
            (
                "contents/soldeer.lock",
                file("[[dependencies]]\nname = \"rain-solmem\"\nversion = \"0.1.3\"\n"),
            ),
            (
                "contents/remappings.txt",
                file("rain-solmem-0.1.3/=dependencies/rain-solmem-0.1.3/\n"),
            ),
        ]);
        let (matched, unreadable) =
            consumer_repo_match(&gh, "rainlanguage", "rainlang", "rain-solmem");
        assert_eq!(matched.role, Some(consumers::Role::Consumer));
        assert_eq!(matched.versions, vec!["0.1.3".to_string()]);
        assert_eq!(
            matched.hits.len(),
            3,
            "all three shapes it DOES have report the dependency: {:?}",
            matched.hits
        );
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(
            gh.count("contents/foundry.toml"),
            1,
            "only manifests are fetched, once each"
        );
    }

    /// A vendored copy of the library carries the library's own foundry.toml.
    /// Reading it would make every consumer look like a second PRODUCER of the
    /// package.
    #[test]
    fn a_vendored_manifest_never_makes_a_consumer_look_like_the_producer() {
        let gh = FakeGh::new(vec![
            (
                "git/trees",
                tree_paths(
                    &[
                        "foundry.toml",
                        "dependencies/rain-solmem-0.1.3/foundry.toml",
                        "lib/forge-std/foundry.toml",
                    ],
                    false,
                ),
            ),
            (
                "contents/dependencies/rain-solmem-0.1.3/foundry.toml",
                file("[package]\nname = \"rain-solmem\"\n"),
            ),
            (
                "contents/foundry.toml",
                file("[package]\nname = \"raindex\"\n\n[dependencies]\n\"rain-solmem\" = \"0.1.3\"\n"),
            ),
        ]);
        let (matched, _) = consumer_repo_match(&gh, "rainlanguage", "raindex", "rain-solmem");
        assert_eq!(matched.role, Some(consumers::Role::Consumer));
        assert_eq!(
            gh.count("contents/dependencies/rain-solmem-0.1.3/foundry.toml"),
            0,
            "the vendored manifest was not even fetched"
        );
    }

    /// A repo whose listing FAILED is unknown, not a clean non-consumer. This is
    /// the #52 rule applied to the reverse lookup: the whole point of the mode
    /// is that a missed consumer must never pass as an answer.
    #[test]
    fn a_repo_that_cannot_be_listed_is_unreadable_never_a_clean_non_consumer() {
        let gh = FakeGh::new(vec![("git/trees", FetchOutcome::Failed)]);
        let (matched, unreadable) =
            consumer_repo_match(&gh, "rainlanguage", "flaky", "rain-solmem");
        assert_eq!(matched.role, None);
        assert_eq!(unreadable, vec!["could not list files".to_string()]);
    }

    /// The trees API caps very large repos. A capped listing may omit the very
    /// manifest that makes the repo a consumer, so it is reported, not accepted.
    #[test]
    fn a_truncated_file_listing_is_reported_as_incomplete() {
        let gh = FakeGh::new(vec![("git/trees", tree_paths(&["README.md"], true))]);
        let (_, unreadable) = consumer_repo_match(&gh, "rainlanguage", "huge", "rain-solmem");
        assert_eq!(
            unreadable,
            vec!["file listing truncated by the trees API".to_string()]
        );
    }

    /// An empty repo genuinely declares nothing. That is an ANSWER, and must not
    /// be conflated with a failure.
    ///
    /// It reaches here as `NotFound` because `classify_gh_failure` settles the
    /// `409 Git Repository is empty.` the trees API really answers with — this
    /// test's premise used to be that the API 404s, which it does not, so the
    /// case passed here while failing on every live run.
    #[test]
    fn an_empty_repo_is_a_clean_non_consumer_not_an_error() {
        let gh = FakeGh::new(vec![("git/trees", FetchOutcome::NotFound)]);
        let (matched, unreadable) =
            consumer_repo_match(&gh, "rainlanguage", "empty", "rain-solmem");
        assert_eq!(matched.role, None);
        assert!(unreadable.is_empty());
    }

    /// A manifest listed in the tree but unfetchable leaves the repo's
    /// dependencies unknown — it is carried out as an error, not skipped.
    #[test]
    fn an_unfetchable_manifest_makes_the_repo_unreadable() {
        let gh = FakeGh::new(vec![
            ("git/trees", tree_paths(&["foundry.toml"], false)),
            ("contents/foundry.toml", FetchOutcome::Failed),
        ]);
        let (matched, _) = consumer_repo_match(&gh, "rainlanguage", "x", "rain-solmem");
        assert_eq!(matched.role, None, "no evidence was readable…");
        assert_eq!(
            matched.errors.len(),
            1,
            "…and that is recorded, not ignored"
        );
    }

    // ---- consumers mode: the report ----

    fn consumer_repo(
        org: &str,
        repo: &str,
        matched: consumers::RepoMatch,
        unreadable: Vec<String>,
        symbols: Option<Vec<consumers::SymbolUsage>>,
    ) -> ConsumerRepo {
        ConsumerRepo {
            org: org.into(),
            repo: repo.into(),
            matched,
            unreadable,
            symbols,
        }
    }

    fn a_match(
        role: consumers::Role,
        versions: &[&str],
        kind: consumers::ManifestKind,
    ) -> consumers::RepoMatch {
        consumers::RepoMatch {
            role: Some(role),
            hits: vec![consumers::Hit {
                manifest: kind.file_name().to_string(),
                kind,
                declared_as: "rain-solmem".into(),
                version: versions.first().map(|v| (*v).to_string()),
                rev: None,
            }],
            versions: versions.iter().map(|v| (*v).to_string()).collect(),
            errors: Vec::new(),
        }
    }

    /// An incomplete run says so IN the report and in the exit status. A quiet
    /// short answer is the exact failure this mode replaces.
    #[test]
    fn the_report_and_exit_status_both_announce_an_incomplete_run() {
        let args = cli::ConsumersArgs {
            package: "rain-solmem".into(),
            symbols: vec![],
            orgs: None,
            json: None,
        };
        let results = vec![
            consumer_repo(
                "rainlanguage",
                "raindex",
                a_match(
                    consumers::Role::Consumer,
                    &["0.1.3"],
                    consumers::ManifestKind::FoundryToml,
                ),
                vec![],
                None,
            ),
            consumer_repo(
                "rainlanguage",
                "flaky",
                consumers::RepoMatch::default(),
                vec!["could not list files".into()],
                None,
            ),
        ];
        let out = render_consumers(&args, &["rainlanguage".to_string()], 2, &results);
        assert!(out.contains("INCOMPLETE"), "{out}");
        assert!(out.contains("rainlanguage/flaky"), "{out}");
        assert!(
            out.contains("2 listed, 1 fully read, 1 unreadable"),
            "{out}"
        );
        assert!(out.contains("consumers (1)"), "{out}");
    }

    /// The producer is reported as the producer, never counted as one of its own
    /// consumers — and its own definition of the symbol is not a consumer's use.
    #[test]
    fn the_report_separates_the_producer_from_the_consumers() {
        let args = cli::ConsumersArgs {
            package: "rain-solmem".into(),
            symbols: vec!["unsafeList".into()],
            orgs: None,
            json: None,
        };
        let usage = |refs: usize, files: &[&str], test_files: usize, vendored: usize| {
            Some(vec![consumers::SymbolUsage {
                symbol: "unsafeList".into(),
                own_refs: refs,
                own_files: files.iter().map(|f| (*f).to_string()).collect(),
                own_test_files: test_files,
                vendored_files: vendored,
            }])
        };
        let results = vec![
            consumer_repo(
                "rainlanguage",
                "rain.solmem",
                a_match(
                    consumers::Role::Producer,
                    &[],
                    consumers::ManifestKind::FoundryToml,
                ),
                vec![],
                usage(9, &["src/lib/LibUint256Array.sol"], 0, 0),
            ),
            consumer_repo(
                "rainlanguage",
                "raindex",
                a_match(
                    consumers::Role::Consumer,
                    &["0.1.3"],
                    consumers::ManifestKind::SoldeerLock,
                ),
                vec![],
                usage(4, &["src/A.sol", "test/A.t.sol"], 1, 2),
            ),
            consumer_repo(
                "rainlanguage",
                "rain.dia",
                a_match(
                    consumers::Role::Consumer,
                    &["0.1.3"],
                    consumers::ManifestKind::SoldeerLock,
                ),
                vec![],
                usage(0, &[], 0, 1),
            ),
        ];
        let out = render_consumers(&args, &["rainlanguage".to_string()], 3, &results);
        assert!(out.contains("producer: rainlanguage/rain.solmem"), "{out}");
        assert!(out.contains("consumers (2)"), "{out}");
        assert!(
            out.contains("referenced by 1 / 2 consumers"),
            "the producer's own definition is not a consumer reference:\n{out}"
        );
        assert!(
            out.contains("vendored copy only: 1 file(s)"),
            "a vendored-only hit is shown as such, not as a reference:\n{out}"
        );
    }

    /// Two manifests pinning different versions is drift, and the report names
    /// it rather than picking a winner.
    #[test]
    fn the_report_names_a_repo_whose_manifests_disagree_about_the_version() {
        let args = cli::ConsumersArgs {
            package: "rain-solmem".into(),
            symbols: vec![],
            orgs: None,
            json: None,
        };
        let mut m = a_match(
            consumers::Role::Consumer,
            &["0.1.2"],
            consumers::ManifestKind::FoundryToml,
        );
        m.versions = vec!["0.1.2".into(), "0.1.3".into()];
        let results = vec![consumer_repo("rainlanguage", "drifty", m, vec![], None)];
        let out = render_consumers(&args, &["rainlanguage".to_string()], 1, &results);
        assert!(
            out.contains("pins 0.1.2 and 0.1.3 in different manifests"),
            "{out}"
        );
    }

    /// The graph's staleness ceiling is the newest PUBLISHED revision, so the parse
    /// must distinguish published / unpublished / unreadable. Collapsing the last
    /// two would let a registry hiccup read as "no releases" and silently clear
    /// every consumer beneath that package (#86).
    #[test]
    fn latest_revision_reads_published_unpublished_and_unreadable_apart() {
        // published: the newest revision, which `limit=1` puts first
        assert_eq!(
            latest_revision_from_response(br#"{"data":[{"version":"0.1.3"}]}"#),
            Some(Some("0.1.3".to_string()))
        );
        // answered, but the package has never been published
        assert_eq!(
            latest_revision_from_response(br#"{"data":[]}"#),
            Some(None),
            "an empty data array is a real answer: no revisions"
        );
        // unreadable answers are unknown, NOT "no revisions"
        assert_eq!(
            latest_revision_from_response(b"not json at all"),
            None,
            "malformed json is unknown, never an empty registry"
        );
        assert_eq!(
            latest_revision_from_response(br#"{"error":"boom"}"#),
            None,
            "a response with no data array is unknown"
        );
        // a revision row without a version is not a version we can judge against
        assert_eq!(
            latest_revision_from_response(br#"{"data":[{"nope":1}]}"#),
            Some(None)
        );
    }

    /// A scripted `GhApi` for network-free tests. The first route whose needle is
    /// a substring of the joined args decides the returned `FetchOutcome`; an
    /// unmatched request defaults to `NotFound`. Per-needle call counts prove
    /// which endpoints were hit (and that no phantom retry happened at this seam —
    /// retry lives in `GhCli`, which this double bypasses). Never sleeps or spawns.
    struct FakeGh {
        routes: Vec<(&'static str, FetchOutcome)>,
        calls: Mutex<HashMap<String, usize>>,
    }

    impl FakeGh {
        fn new(routes: Vec<(&'static str, FetchOutcome)>) -> Self {
            FakeGh {
                routes,
                calls: Mutex::new(HashMap::new()),
            }
        }
        fn count(&self, needle: &str) -> usize {
            *self.calls.lock().unwrap().get(needle).unwrap_or(&0)
        }
    }

    impl GhApi for FakeGh {
        fn api_jq(&self, args: &[&str]) -> FetchOutcome {
            let joined = args.join(" ");
            for (needle, outcome) in &self.routes {
                if joined.contains(needle) {
                    *self
                        .calls
                        .lock()
                        .unwrap()
                        .entry((*needle).to_string())
                        .or_insert(0) += 1;
                    return outcome.clone();
                }
            }
            FetchOutcome::NotFound
        }
    }

    /// A `contents` listing row (`type\tpath\tname`) for one flat `.pdf`.
    fn pdf_row(name: &str) -> FetchOutcome {
        FetchOutcome::Found(format!("file\taudit/protofire/{name}\t{name}"))
    }

    /// A recursive `git/trees` response carrying the given `(path, sha)` blobs and
    /// truncation flag, as the scanner's tree fetch receives it.
    fn tree_json(blobs: &[(&str, &str)], truncated: bool) -> FetchOutcome {
        let tree: Vec<serde_json::Value> = blobs
            .iter()
            .map(|(p, s)| json!({"path": p, "type": "blob", "sha": s}))
            .collect();
        FetchOutcome::Found(json!({"truncated": truncated, "tree": tree}).to_string())
    }

    // ---- tree-diff drift fallback: changed_sol_files / fetch_tree_blobs ----

    #[test]
    fn changed_sol_files_diffs_trees_accurately() {
        // Mod.sol modified, New.sol added, Gone.sol removed → 3 changed non-test
        // .sol. Keep.sol is unchanged; the test-file and .rs churn are excluded.
        let base = tree_json(
            &[
                ("src/Keep.sol", "k"),
                ("src/Mod.sol", "m1"),
                ("src/Gone.sol", "g"),
                ("test/T.t.sol", "t1"),
                ("crates/x/src/lib.rs", "r1"),
            ],
            false,
        );
        let head = tree_json(
            &[
                ("src/Keep.sol", "k"),
                ("src/Mod.sol", "m2"),
                ("src/New.sol", "n"),
                ("test/T.t.sol", "t9"),
                ("crates/x/src/lib.rs", "r9"),
            ],
            false,
        );
        let gh = FakeGh::new(vec![("git/trees/base", base), ("git/trees/head", head)]);
        assert_eq!(
            changed_sol_files(&gh, "o", "r", "base", "head").map(|f| f.len()),
            Some(3)
        );
    }

    #[test]
    fn changed_sol_files_is_none_when_a_tree_is_truncated_or_failed() {
        // A truncated tree can't give a reliable diff → None (never a false 0).
        let gh = FakeGh::new(vec![
            ("git/trees/base", tree_json(&[("src/A.sol", "a")], true)),
            ("git/trees/head", tree_json(&[("src/A.sol", "b")], false)),
        ]);
        assert_eq!(changed_sol_files(&gh, "o", "r", "base", "head"), None);
        // A failed fetch is likewise indeterminate, not zero.
        let gh2 = FakeGh::new(vec![("git/trees/base", FetchOutcome::Failed)]);
        assert_eq!(changed_sol_files(&gh2, "o", "r", "base", "head"), None);
    }

    // ---- truncated compare: drift from tree diff + blob line diff ----

    const MOD_BASE: &str = "pragma solidity ^0.8.25;\ncontract Mod {\n    uint256 a = 1;\n}\n";
    const MOD_HEAD: &str =
        "pragma solidity ^0.8.25;\ncontract Mod {\n    uint256 a = 2;\n    uint256 b = 3;\n}\n";
    const NEW_HEAD: &str = "pragma solidity ^0.8.25;\ncontract New {}\n";
    const GONE_BASE: &str = "pragma solidity ^0.8.25;\ncontract Gone {}\n";

    /// Aliases follow the scanner's sorted want order; `None` answers null.
    fn blob_response(blobs: &[(&str, &str, Option<&str>)]) -> FetchOutcome {
        let mut sorted = blobs.to_vec();
        sorted.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let mut repo = serde_json::Map::new();
        let mut errors = Vec::new();
        for (i, (git_ref, path, body)) in sorted.iter().enumerate() {
            match body {
                Some(text) => {
                    repo.insert(format!("b{i}"), json!({"text": text, "isTruncated": false}));
                }
                None => {
                    repo.insert(format!("b{i}"), serde_json::Value::Null);
                    errors.push(json!({"message": format!("could not resolve {git_ref}:{path}")}));
                }
            }
        }
        let mut body = json!({"data": {"repository": repo}});
        if !errors.is_empty() {
            body["errors"] = serde_json::Value::from(errors);
        }
        FetchOutcome::Found(body.to_string())
    }

    /// Compare counts are huge so using them instead of the line diff shows.
    fn truncated_compare_gh(blobs: FetchOutcome) -> FakeGh {
        let files: Vec<serde_json::Value> = (0..audit::COMPARE_FILE_CAP)
            .map(|i| {
                json!({
                    "filename": format!("src/F{i}.sol"),
                    "status": "modified",
                    "additions": 1000,
                    "deletions": 1000,
                })
            })
            .collect();
        let compare = json!({
            "base_commit": {"commit": {"committer": {"date": "2026-01-01T00:00:00Z"}}},
            "total_commits": 42,
            "files": files,
        });
        let base_tree = tree_json(
            &[
                ("src/Keep.sol", "k"),
                ("src/Mod.sol", "m1"),
                ("src/Gone.sol", "g"),
                ("test/T.t.sol", "t1"),
            ],
            false,
        );
        let head_tree = tree_json(
            &[
                ("src/Keep.sol", "k"),
                ("src/Mod.sol", "m2"),
                ("src/New.sol", "n"),
                ("test/T.t.sol", "t2"),
            ],
            false,
        );
        FakeGh::new(vec![
            (
                "contents/audit/protofire",
                pdf_row("rain.example.v1.2.3.jun-2026.pdf"),
            ),
            (
                "commits/v1.2.3",
                FetchOutcome::Found("2026-01-01T00:00:00Z".into()),
            ),
            (
                "defaultBranchRef",
                FetchOutcome::Found("main\tv1.2.4\t2026-06-01T00:00:00Z".into()),
            ),
            (
                "compare/v1.2.3...main",
                FetchOutcome::Found(compare.to_string()),
            ),
            ("git/trees/v1.2.3", base_tree),
            ("git/trees/main", head_tree),
            ("object(expression", blobs),
        ])
    }

    #[test]
    fn truncated_compare_gives_exact_loc_from_the_blob_line_diff() {
        let gh = truncated_compare_gh(blob_response(&[
            ("v1.2.3", "src/Mod.sol", Some(MOD_BASE)),
            ("main", "src/Mod.sol", Some(MOD_HEAD)),
            ("main", "src/New.sol", Some(NEW_HEAD)),
            ("v1.2.3", "src/Gone.sol", Some(GONE_BASE)),
        ]));
        let r = fetch_protofire_audit(&gh, "rainlanguage", "example");
        // Mod.sol: `a = 1` -> `a = 2` plus `b = 3` is +2 -1; New.sol is +2;
        // Gone.sol is -2.
        assert_eq!(r.source_loc_added, Some(4));
        assert_eq!(r.source_loc_removed, Some(3));
        assert_eq!(r.source_loc, Some(7));
        assert_eq!(r.files_changed, Some(3));
        assert_eq!(r.commits_since, Some(42));
        assert!(!r.source_drift_truncated);
        assert_eq!(gh.count("object(expression"), 1);
    }

    #[test]
    fn truncated_compare_with_a_failed_blob_leaves_loc_unknown_and_flags_truncated() {
        let gh = truncated_compare_gh(blob_response(&[
            ("v1.2.3", "src/Mod.sol", Some(MOD_BASE)),
            ("main", "src/Mod.sol", None),
            ("main", "src/New.sol", Some(NEW_HEAD)),
            ("v1.2.3", "src/Gone.sol", Some(GONE_BASE)),
        ]));
        let r = fetch_protofire_audit(&gh, "rainlanguage", "example");
        assert_eq!(r.source_loc_added, None);
        assert_eq!(r.source_loc_removed, None);
        assert_eq!(r.source_loc, None);
        assert_eq!(r.files_changed, Some(3));
        assert_eq!(r.commits_since, Some(42));
        assert!(r.source_drift_truncated);
        assert_eq!(gh.count("object(expression"), 1);
    }

    // ---- Protofire-report membership gate (#54) ----
    #[test]
    fn protofire_report_includes_solidity_projects_and_audited_repos_only() {
        // An audited repo (has a PDF) is always in the report, even without a foundry.toml.
        assert!(in_protofire_report(true, false));
        // A Foundry/Solidity project with no audit is the coverage gap → included.
        assert!(in_protofire_report(false, true));
        assert!(in_protofire_report(true, true));
        // No PDF and no foundry.toml (docs/subgraph/tooling/.github) → excluded, not a gap.
        assert!(!in_protofire_report(false, false));
    }

    // ---- unaudited source LOC counting (#37) ----
    #[test]
    fn sum_sol_loc_counts_non_test_solidity_lines_only() {
        let dir = std::env::temp_dir().join(format!("rohloc-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("test")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src/A.sol"), "line1\nline2\nline3\n").unwrap(); // 3 non-test .sol
        std::fs::write(dir.join("deploy/D.sol"), "").ok(); // ensure parent exists next
        std::fs::create_dir_all(dir.join("deploy")).unwrap();
        std::fs::write(dir.join("deploy/D.sol"), "a\nb\n").unwrap(); // 2 non-test .sol (deploy/)
        std::fs::write(dir.join("test/B.t.sol"), "x\ny\nz\nw\n").unwrap(); // .t.sol → excluded
        std::fs::write(dir.join("test/Helper.sol"), "p\nq\n").unwrap(); // under test/ → excluded
        std::fs::write(dir.join("README.md"), "not\nsol\n").unwrap(); // non-source → excluded
        std::fs::write(dir.join(".git/config"), "junk\njunk\n").unwrap(); // .git → skipped
                                                                          // A symlink to a real .sol must NOT be followed (else A.sol is counted twice);
                                                                          // the total staying 5 proves symlinks are skipped, not traversed.
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("src/A.sol"), dir.join("src/link.sol")).unwrap();
        let loc = sum_sol_loc(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            loc, 5,
            "3 (src/A.sol) + 2 (deploy/D.sol); tests, README, .git, and the symlink excluded"
        );
    }

    // ---- clone walk for the untested-external check: collect_sol_files ----
    #[test]
    fn collect_sol_files_reads_every_sol_with_relative_paths_sorted() {
        let dir = std::env::temp_dir().join(format!("rohsol-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("test")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src/B.sol"), "contract B {}").unwrap();
        std::fs::write(dir.join("src/A.sol"), "contract A {}").unwrap();
        std::fs::write(dir.join("test/A.t.sol"), "contract AT {}").unwrap();
        std::fs::write(dir.join("README.md"), "not sol").unwrap();
        std::fs::write(dir.join(".git/junk.sol"), "not repo content").unwrap();
        // A symlinked .sol must not be followed: the same file would otherwise be
        // read twice (and a link could escape the clone).
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("src/A.sol"), dir.join("src/Link.sol")).unwrap();
        let got = collect_sol_files(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        let paths: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            vec!["src/A.sol", "src/B.sol", "test/A.t.sol"],
            "every real .sol, relative, sorted; .git, non-sol and the symlink excluded"
        );
        assert_eq!(got[0].1, "contract A {}", "content travels with the path");
    }

    // ---- external-call coverage: fetch_protofire_audit / collect_audit_pdfs ----

    #[test]
    fn found_pdf_classifies_as_audited_not_never_or_unknown() {
        // A audit/protofire listing carrying a .pdf → the repo is audited. No tags
        // are scripted, so the taxonomy lands on `na` (has PDF, nothing to compare)
        // — the point is it is NEITHER `never` NOR `unknown`.
        let gh = FakeGh::new(vec![(
            "contents/audit/protofire",
            pdf_row("rain.example.v1.2.3.jun-2026.pdf"),
        )]);
        let r = fetch_protofire_audit(&gh, "rainlanguage", "example");
        assert!(
            r.has_pdf,
            "a listed .pdf means the repo has a Protofire audit"
        );
        assert_eq!(r.external_audit, protofire::ExternalAudit::Na);
        assert_ne!(r.external_audit, protofire::ExternalAudit::Never);
        assert_ne!(r.external_audit, protofire::ExternalAudit::Unknown);
    }

    #[test]
    fn not_found_listing_is_never_audited() {
        // A genuine 404 on the top-level listing → genuinely absent → `never`.
        let gh = FakeGh::new(vec![("contents/audit/protofire", FetchOutcome::NotFound)]);
        let r = fetch_protofire_audit(&gh, "rainlanguage", "example");
        assert!(!r.has_pdf);
        assert_eq!(r.external_audit, protofire::ExternalAudit::Never);
    }

    #[test]
    fn failed_listing_is_unknown_never_a_false_never() {
        // THE #52 FIX: a FAILED top-level listing (rate-limit/network after retries)
        // must classify as `unknown`, never the false coverage claim `never`. This
        // assertion fails against the pre-fix code, which returned `never` here.
        let gh = FakeGh::new(vec![("contents/audit/protofire", FetchOutcome::Failed)]);
        let r = fetch_protofire_audit(&gh, "rainlanguage", "example");
        assert!(!r.has_pdf);
        assert_eq!(r.external_audit, protofire::ExternalAudit::Unknown);
        assert_ne!(
            r.external_audit,
            protofire::ExternalAudit::Never,
            "a failed fetch must NEVER be reported as never-audited"
        );
        // The listing was fetched exactly once at this seam (retry lives in GhCli).
        assert_eq!(gh.count("contents/audit/protofire"), 1);
    }

    // ---- audit-date reference selection (commit_date + newest-by-audit) ----

    #[test]
    fn commit_date_resolves_ref_else_none() {
        let gh = FakeGh::new(vec![(
            "commits/deadbee",
            FetchOutcome::Found("2026-02-07T15:29:43Z".into()),
        )]);
        // A resolvable ref → its committer date.
        assert_eq!(
            commit_date(&gh, "o", "r", "deadbee").as_deref(),
            Some("2026-02-07T15:29:43Z")
        );
        // An unresolvable ref (NotFound at this seam) → None, so the caller falls
        // back to the PDF's own file-commit date.
        assert_eq!(commit_date(&gh, "o", "r", "0000000"), None);
    }

    #[test]
    fn reference_pdf_is_newest_audit_not_newest_file_commit() {
        // Two audited PDFs. The JAN one has the NEWER file-commit date but the
        // OLDER audited-commit date; the FEB one is the reverse. The reference must
        // be the newest AUDIT (feb), proving selection keys on the audited commit
        // date — not the PDF's own file-commit date, which a batch move collapses.
        // (Pre-fix, this picks the jan PDF by its newer file date and FAILS.)
        let listing = FetchOutcome::Found(format!(
            "file\taudit/protofire/{a}\t{a}\nfile\taudit/protofire/{b}\t{b}",
            a = "repo.aaaaaa1.jan-2026.pdf",
            b = "repo.bbbbbb2.feb-2026.pdf",
        ));
        let gh = FakeGh::new(vec![
            ("contents/audit/protofire", listing),
            // pdf_commit (file dates): jan file is NEWER than feb file.
            (
                "commits?path=audit/protofire/repo.aaaaaa1",
                FetchOutcome::Found("2026-08-01T00:00:00Z\tfileshaA".into()),
            ),
            (
                "commits?path=audit/protofire/repo.bbbbbb2",
                FetchOutcome::Found("2026-07-01T00:00:00Z\tfileshaB".into()),
            ),
            // Anchor (audited-commit) dates: feb is NEWER than jan. This route also
            // answers commit_exists for the chosen anchor (non-empty ⇒ exists).
            (
                "commits/aaaaaa1",
                FetchOutcome::Found("2026-01-27T00:00:00Z".into()),
            ),
            (
                "commits/bbbbbb2",
                FetchOutcome::Found("2026-02-07T00:00:00Z".into()),
            ),
            ("graphql", FetchOutcome::Found("main\t\t".into())),
        ]);
        let r = fetch_protofire_audit(&gh, "rainlanguage", "example");
        // Sorted by path, jan is index 0 and feb index 1; the reference is feb.
        assert_eq!(
            r.reference_pdf_index,
            Some(1),
            "reference is the newest AUDIT"
        );
        assert_eq!(
            r.audited_ref.as_deref(),
            Some("bbbbbb2"),
            "drift anchors to the feb audit's commit"
        );
        assert!(r.pdfs[1].filename.contains("feb-2026"));
    }

    /// A body larger than the two pipe buffers a `base64 -d` child sits between:
    /// writing all of stdin before reading any stdout deadlocked the whole scan.
    #[test]
    fn decode_contents_body_returns_for_a_body_larger_than_the_pipe_buffers() {
        use base64::Engine;
        let source = "pragma solidity ^0.8.25;\n".repeat(8192);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&source);
        let wrapped: String = encoded
            .as_bytes()
            .chunks(60)
            .map(|line| format!("{}\n", std::str::from_utf8(line).unwrap()))
            .collect();
        assert_eq!(decode_contents_body(&wrapped), source);
    }

    #[test]
    fn decode_contents_body_is_empty_for_a_body_that_is_not_base64() {
        assert_eq!(decode_contents_body("not base64!"), "");
    }

    // ---- retry: pure classifier + bounded-retry driver (no sleeping) ----

    #[test]
    fn gh_failure_classifies_404_as_notfound_else_retryable() {
        assert_eq!(
            classify_gh_failure("gh: Not Found (HTTP 404)"),
            GhFailure::NotFound
        );
        assert_eq!(
            classify_gh_failure("HTTP 403: API rate limit exceeded (secondary)"),
            GhFailure::Retryable
        );
        assert_eq!(classify_gh_failure(""), GhFailure::Retryable);
    }

    /// The stderr `gh` actually prints for an empty repo, verbatim from a live
    /// run against `rainlanguage/rain.classic.interpreter`. Classified as
    /// retryable it burned four backed-off attempts and then reported the repo
    /// as unreadable, which made the `consumers` sweep print INCOMPLETE and exit
    /// 1 over a complete answer.
    #[test]
    fn an_empty_repository_is_a_settled_absence_not_a_retryable_failure() {
        assert_eq!(
            classify_gh_failure("gh: Git Repository is empty. (HTTP 409)"),
            GhFailure::NotFound
        );
        // …but 409 alone is not: only the empty-repository conflict is settled.
        assert_eq!(
            classify_gh_failure("gh: merge conflict (HTTP 409)"),
            GhFailure::Retryable
        );
    }

    #[test]
    fn retry_fetch_retries_then_succeeds_with_exact_count() {
        // Retryable for the first 2 attempts, then Found → the driver returns Found
        // and the attempt count proves it retried exactly twice (3 attempts total).
        let mut calls = 0u32;
        let out = retry_fetch(4, |_| {
            calls += 1;
            if calls < 3 {
                Attempt::Retryable
            } else {
                Attempt::Found("ok".into())
            }
        });
        assert_eq!(out, FetchOutcome::Found("ok".into()));
        assert_eq!(calls, 3, "two retries then a success");
    }

    #[test]
    fn retry_fetch_exhausts_to_failed() {
        // Always Retryable → after `max_attempts` the outcome is `Failed`, and it
        // tried exactly `max_attempts` times (no more, no fewer).
        let mut calls = 0u32;
        let out = retry_fetch(4, |_| {
            calls += 1;
            Attempt::Retryable
        });
        assert_eq!(out, FetchOutcome::Failed);
        assert_eq!(calls, 4);
    }

    #[test]
    fn retry_fetch_notfound_short_circuits() {
        // A 404 is authoritative — the driver returns immediately without retrying.
        let mut calls = 0u32;
        let out = retry_fetch(4, |_| {
            calls += 1;
            Attempt::NotFound
        });
        assert_eq!(out, FetchOutcome::NotFound);
        assert_eq!(calls, 1, "NotFound must not be retried");
    }

    // ---- concurrency: scan_repos ----

    fn repo_set(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn sorted(mut v: Vec<(String, &'static str)>) -> Vec<(String, &'static str)> {
        v.sort();
        v
    }

    #[test]
    fn scan_repos_returns_every_repo_at_any_parallelism() {
        let repos = repo_set(&["a", "b", "c", "d", "e"]);
        let expected = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
            "e".to_string(),
        ];
        // par=1, par==len, and par>len must all cover every repo exactly once.
        for par in [1usize, repos.len(), repos.len() + 3] {
            let out = scan_repos(repos.clone(), par, |r| (r.to_string(), "ok"));
            let mut names: Vec<String> = out.into_iter().map(|(n, _)| n).collect();
            names.sort();
            assert_eq!(names, expected, "par={par} must cover every repo");
        }
    }

    #[test]
    fn scan_repos_result_set_is_par_independent() {
        let repos = repo_set(&["alpha", "beta", "gamma", "delta"]);
        let baseline = sorted(scan_repos(repos.clone(), 1, |r| (r.to_string(), "state")));
        for par in [2usize, 4, 50] {
            let got = sorted(scan_repos(repos.clone(), par, |r| (r.to_string(), "state")));
            assert_eq!(got, baseline, "par={par} must yield the same result set");
        }
    }

    #[test]
    fn scan_repos_isolates_per_repo_results_across_threads() {
        // One repo yields `unknown`, the rest `current`. No thread may cross-
        // contaminate: exactly the one repo is `unknown`, every other is `current`.
        let repos = repo_set(&["r0", "r1", "r2", "r3", "r4", "r5"]);
        let out = scan_repos(repos.clone(), 4, |r| {
            let state = if r == "r3" {
                protofire::ExternalAudit::Unknown
            } else {
                protofire::ExternalAudit::Current
            };
            (r.to_string(), state)
        });
        assert_eq!(out.len(), repos.len(), "every repo produced a result");
        for (name, state) in &out {
            if name == "r3" {
                assert_eq!(
                    *state,
                    protofire::ExternalAudit::Unknown,
                    "only r3 is unknown"
                );
            } else {
                assert_eq!(
                    *state,
                    protofire::ExternalAudit::Current,
                    "{name} must stay current"
                );
            }
        }
        let unknowns = out
            .iter()
            .filter(|(_, s)| *s == protofire::ExternalAudit::Unknown)
            .count();
        assert_eq!(unknowns, 1, "exactly one repo is unknown — no leakage");
    }

    #[test]
    fn scan_repos_empty_input_is_empty() {
        let out: Vec<(String, &'static str)> =
            scan_repos(Vec::<String>::new(), 4, |r: &String| (r.to_string(), "x"));
        assert!(out.is_empty());
    }

    #[test]
    fn default_populates_site_health_json() {
        // A bare run (no JSON_OUT, no --json) POPULATES site/health.json — never print-and-discard.
        assert_eq!(resolve_json_out(None, None), "site/health.json");
    }

    #[test]
    fn json_out_env_overrides_default() {
        assert_eq!(resolve_json_out(Some("env.json".into()), None), "env.json");
    }

    #[test]
    fn json_flag_overrides_env_and_default() {
        assert_eq!(
            resolve_json_out(Some("env.json".into()), Some("flag.json".into())),
            "flag.json"
        );
        assert_eq!(
            resolve_json_out(None, Some("flag.json".into())),
            "flag.json"
        );
    }

    // ---- graph-node dependency resolution: resolve_node_deps ----

    /// The three resolutions stay distinct: a parsed manifest with a readable
    /// tree yields the imported subset; an unparseable manifest and an
    /// unreadable tree are each UNKNOWN, never an empty "none".
    #[test]
    fn resolve_node_deps_keeps_the_three_states_apart() {
        let foundry = "[dependencies]\n\"rain-solmem\" = \"0.1.3\"\nrainlang = \"0.1.5\"\n";
        let imports: std::collections::BTreeSet<String> =
            std::iter::once("rain-solmem-0.1.3".to_string()).collect();
        // readable tree → only the imported entry survives
        match resolve_node_deps(foundry, Some(&imports)) {
            DepsResolution::Known(deps) => {
                let names: Vec<&str> = deps.iter().map(|d| d.package.as_str()).collect();
                assert_eq!(
                    names,
                    vec!["rain-solmem"],
                    "closure-only rainlang is dropped"
                );
            }
            other => panic!("readable tree must resolve Known, got {other:?}"),
        }
        // unreadable tree with declared deps → unknown, carrying the count
        assert_eq!(
            resolve_node_deps(foundry, None),
            DepsResolution::TreeUnreadable { declared: 2 },
            "declared deps with no readable tree are unknown, not kept or dropped"
        );
        // unparseable manifest → its own unknown, tree or no tree
        assert_eq!(
            resolve_node_deps("not toml {{{", Some(&imports)),
            DepsResolution::ManifestUnparseable
        );
        // no declared deps needs no tree to stay known
        assert_eq!(
            resolve_node_deps("[profile.default]\nsolc = \"0.8.25\"\n", None),
            DepsResolution::Known(Vec::new()),
            "declaring nothing is a real answer even with an unreadable tree"
        );
    }
}
