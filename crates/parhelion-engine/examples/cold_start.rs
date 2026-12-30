//! Measures the cold start of a simulation: for each call below, a fresh fork of mainnet with
//! nothing cached, then the first simulation of the call. Prints the wall time, the calls to
//! the remote RPC and the ledger keys they fetched, and the median time to connect a fork.
//!
//! Each call is measured twice: as a new transaction, where the host asks for one key at a
//! time, and with its footprint prefetched in one call first, as `sendTransaction` does and as
//! `simulateTransaction` does when the transaction already carries its footprint.
//!
//! Run with `cargo run --release -p parhelion-engine --example cold_start`. Override the
//! endpoint with `PARHELION_MAINNET_RPC_URL`, the number of rounds (default 3) with
//! `COLD_START_ROUNDS`. Times are the median of the rounds.

use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parhelion_engine::xdr::{AccountId, HostFunction, LedgerFootprint, LedgerKey, ScVal, ScVec};
use parhelion_engine::{invoke_contract, Fork, ForkOptions, MAINNET_PASSPHRASE};

const DEFAULT_MAINNET_RPC_URL: &str = "https://mainnet.sorobanrpc.com";
/// An account that need not exist: none of the calls requires authorization.
const SOURCE: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

const XLM_SAC: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";
const USDC_SAC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
const USDC_ISSUER: &str = "GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN";
/// Blend v2.1 lending pool, the one in the v2.1 backstop's reward zone.
const BLEND_POOL: &str = "CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO";
/// Soroswap XLM/USDC pair, as the Soroswap factory's `get_pair` returns it.
const SOROSWAP_PAIR: &str = "CAM7DY53G63XA4AJRS24Z6VFYAFSSF76C3RZ45BE5YU3FQS5255OOABP";
/// Soroswap router; it reads the factory and then the pair.
const SOROSWAP_ROUTER: &str = "CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH";

static REMOTE_CALLS: AtomicUsize = AtomicUsize::new(0);
static REMOTE_KEYS: AtomicUsize = AtomicUsize::new(0);

fn count(keys: &[LedgerKey]) {
    REMOTE_CALLS.fetch_add(1, Ordering::Relaxed);
    REMOTE_KEYS.fetch_add(keys.len(), Ordering::Relaxed);
}

fn reset_count() {
    REMOTE_CALLS.store(0, Ordering::Relaxed);
    REMOTE_KEYS.store(0, Ordering::Relaxed);
}

struct Case {
    name: &'static str,
    contract: &'static str,
    function: &'static str,
    args: fn() -> Vec<ScVal>,
}

fn address(id: &str) -> ScVal {
    ScVal::Address(id.parse().unwrap())
}

const CASES: &[Case] = &[
    Case {
        name: "USDC balance",
        contract: USDC_SAC,
        function: "balance",
        args: || vec![address(USDC_ISSUER)],
    },
    Case {
        name: "Blend pool get_reserve(USDC)",
        contract: BLEND_POOL,
        function: "get_reserve",
        args: || vec![address(USDC_SAC)],
    },
    Case {
        name: "Soroswap pair get_reserves",
        contract: SOROSWAP_PAIR,
        function: "get_reserves",
        args: Vec::new,
    },
    Case {
        name: "Soroswap router quote XLM to USDC",
        contract: SOROSWAP_ROUTER,
        function: "router_get_amounts_out",
        args: || {
            let path = vec![address(XLM_SAC), address(USDC_SAC)];
            vec![
                ScVal::from(100_000_000i128),
                ScVal::Vec(Some(ScVec(path.try_into().unwrap()))),
            ]
        },
    },
];

/// One cold simulation.
struct Run {
    elapsed: Duration,
    calls: usize,
    keys: usize,
}

async fn fresh_fork(rpc_url: &str) -> Fork {
    Fork::connect(&ForkOptions {
        rpc_url: rpc_url.to_owned(),
        pin_ledger: None,
        cache_dir: std::env::temp_dir(),
        // The router derives the pair's address, which depends on the network passphrase.
        // Nothing is signed here, so mainnet's is safe to use.
        passphrase: Some(MAINNET_PASSPHRASE.to_owned()),
        block_time: None,
        dev_accounts: false,
        on_fetch: Some(count),
    })
    .await
    .expect("connect to the remote RPC")
}

/// [`try_cold_run`], again on a new fork when the call fails: entries are fetched after the
/// ledger header, so one that mainnet changed meanwhile can be newer than the fork's clock, and
/// a contract that measures time since its last update then traps.
async fn cold_run(
    rpc_url: &str,
    case: &Case,
    footprint: Option<&LedgerFootprint>,
) -> (Run, LedgerFootprint, Duration) {
    let mut attempt = 1;
    loop {
        match try_cold_run(rpc_url, case, footprint).await {
            Ok(run) => return run,
            Err(error) if attempt < 3 => {
                eprintln!("{}: {error}; retrying on a new fork", case.name);
                attempt += 1;
            }
            Err(error) => panic!("{}: {error}", case.name),
        }
    }
}

/// Simulates `case` on a fresh fork, after prefetching `footprint` if given; also returns the
/// footprint the simulation found and how long connecting the fork took.
async fn try_cold_run(
    rpc_url: &str,
    case: &Case,
    footprint: Option<&LedgerFootprint>,
) -> Result<(Run, LedgerFootprint, Duration), String> {
    let start = Instant::now();
    let fork = fresh_fork(rpc_url).await;
    let connect = start.elapsed();
    let host_function: HostFunction =
        invoke_contract(case.contract.parse().unwrap(), case.function, (case.args)()).unwrap();
    let source: AccountId = SOURCE.parse().unwrap();

    reset_count();
    let start = Instant::now();
    if let Some(footprint) = footprint {
        fork.store.prefetch_footprint(footprint).unwrap();
    }
    let simulation = fork.simulate(host_function, &source).unwrap();
    let elapsed = start.elapsed();
    if let Err(error) = simulation.return_value() {
        return Err(error.to_string());
    }
    let run = Run {
        elapsed,
        calls: REMOTE_CALLS.load(Ordering::Relaxed),
        keys: REMOTE_KEYS.load(Ordering::Relaxed),
    };
    Ok((run, simulation.footprint().unwrap().clone(), connect))
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// The median time of `runs`, and their calls and keys, which must agree across rounds.
fn summary(runs: &[Run]) -> String {
    let (calls, keys) = (runs[0].calls, runs[0].keys);
    let steady = runs
        .iter()
        .all(|run| (run.calls, run.keys) == (calls, keys));
    format!(
        "{:>5} ms | {calls:>5}{} | {keys:>4}",
        median(runs.iter().map(|run| run.elapsed).collect()).as_millis(),
        if steady { " " } else { "*" }
    )
}

#[tokio::main]
async fn main() -> ExitCode {
    let rpc_url = std::env::var("PARHELION_MAINNET_RPC_URL")
        .unwrap_or_else(|_| DEFAULT_MAINNET_RPC_URL.to_owned());
    let rounds: usize = std::env::var("COLD_START_ROUNDS")
        .ok()
        .and_then(|rounds| rounds.parse().ok())
        .filter(|rounds| *rounds > 0)
        .unwrap_or(3);

    let fork = fresh_fork(&rpc_url).await;
    println!(
        "Remote {rpc_url}, ledger {}. Median of {rounds} rounds.",
        fork.fork_point.sequence
    );
    println!();
    println!("| Call | Cold: time | calls | keys | Footprint prefetched: time | calls | keys |");
    println!("|---|---:|---:|---:|---:|---:|---:|");

    let mut connects = Vec::new();
    for case in CASES {
        let mut cold = Vec::new();
        let mut prefetched = Vec::new();
        for _ in 0..rounds {
            let (run, footprint, connect) = cold_run(&rpc_url, case, None).await;
            cold.push(run);
            connects.push(connect);
            let (run, _, connect) = cold_run(&rpc_url, case, Some(&footprint)).await;
            prefetched.push(run);
            connects.push(connect);
        }
        println!(
            "| {} | {} | {} |",
            case.name,
            summary(&cold),
            summary(&prefetched)
        );
    }
    println!();
    println!(
        "Connecting a fork (ledger header and network configuration): median {} ms of {}.",
        median(connects.clone()).as_millis(),
        connects.len()
    );
    println!("Time and remote calls are for the first simulation only, connecting excluded.");
    println!("* the count differed between rounds; the first round's is shown.");
    ExitCode::SUCCESS
}
