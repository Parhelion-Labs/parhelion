//! `parhelion start`: serve a fork over Stellar RPC, with funded dev accounts to sign with.

use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use parhelion_engine::xdr::LedgerKey;
use parhelion_engine::{dev_accounts, DevAccount, ForkOptions, DEV_ACCOUNT_BALANCE};
use parhelion_rpc::{
    shutdown_signal, spawn_fork, stellar_methods, CallRecord, Server, ServerOptions, Worker,
    DEFAULT_HOST, DEFAULT_PORT,
};
use serde_json::Value;

use crate::fork::{ForkArgs, Network};
use crate::format;

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    fork: ForkArgs,
    /// Port to listen on; 0 picks a free one.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,
    /// Address to listen on. The default keeps the node reachable from this machine only.
    #[arg(long, default_value_t = DEFAULT_HOST)]
    host: IpAddr,
    /// Also close a ledger every interval, e.g. 5s or 500ms. By default a ledger closes only
    /// when a transaction is applied.
    #[arg(long, value_name = "INTERVAL", value_parser = parse_interval)]
    block_time: Option<Duration>,
    /// Sign with the forked network's real passphrase instead of the fork's own. Transactions
    /// signed for the fork are then valid on that network too.
    #[arg(long, value_name = "NETWORK")]
    passphrase: Option<Network>,
    /// Also list every ledger key fetched from the forked network.
    #[arg(long, short)]
    verbose: bool,
}

pub async fn run(args: Args) -> Result<ExitCode> {
    let rpc_url = args.fork.rpc_url();
    let passphrase = match args.passphrase {
        None => None,
        Some(network) if network == args.fork.fork => Some(network.passphrase().to_owned()),
        Some(network) => bail!(
            "--passphrase {} needs --fork {}: a fork can only take the passphrase of the \
             network it forks",
            network.name(),
            network.name()
        ),
    };
    let options = ForkOptions {
        rpc_url: rpc_url.clone(),
        pin_ledger: args.fork.pin_ledger,
        cache_dir: args.fork.cache_dir.clone(),
        passphrase,
        block_time: args.block_time,
        dev_accounts: true,
        on_fetch: args.verbose.then_some(print_fetch as fn(&[LedgerKey])),
    };

    let worker = spawn_fork(options, stellar_methods())
        .await
        .map_err(|error| start_error(error, &rpc_url))?;
    let network = call(&worker, "getNetwork").await?;
    let latest = call(&worker, "getLatestLedger").await?;

    let options = ServerOptions {
        host: args.host,
        port: args.port,
    };
    let server = Server::bind(options, worker).await.with_context(|| {
        format!(
            "could not listen on {}; pick another --port",
            options.addr()
        )
    })?;
    let addr = server.local_addr()?;

    print!(
        "{}",
        banner(&Banner {
            addr,
            passphrase: network["passphrase"].as_str().unwrap_or_default(),
            ledger: latest["sequence"].as_u64().unwrap_or_default(),
            protocol: latest["protocolVersion"].as_u64().unwrap_or_default(),
            network: args.fork.fork,
            rpc_url: &rpc_url,
            pinned: args.fork.pin_ledger.is_some(),
            block_time: args.block_time,
            real_passphrase: args.passphrase.is_some(),
            accounts: &dev_accounts(),
        })
    );
    server.log_calls(print_call).run(shutdown_signal()).await?;
    Ok(ExitCode::SUCCESS)
}

/// A startup failure. When the remote is to blame, says so in one line and what to do about it.
fn start_error(error: parhelion_rpc::Error, rpc_url: &str) -> anyhow::Error {
    let remote = match &error {
        parhelion_rpc::Error::Start(source) => source
            .downcast_ref::<parhelion_engine::Error>()
            .and_then(parhelion_engine::Error::remote),
        parhelion_rpc::Error::Io(_) => None,
    };
    let Some(remote) = remote else {
        return anyhow!(error);
    };
    if remote.is_rate_limited() {
        anyhow!(
            "the RPC provider {rpc_url} is limiting requests (HTTP 429). Wait and retry, or use \
             another provider with --rpc-url <URL>"
        )
    } else {
        anyhow!(
            "could not load the forked ledger from the RPC provider {rpc_url}: {}. Check the \
             URL, or use another provider with --rpc-url <URL>",
            root_cause(remote)
        )
    }
}

fn root_cause<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> &'a (dyn std::error::Error + 'static) {
    let mut cause = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause
}

/// Calls a method of the node directly, without going through HTTP.
async fn call(worker: &Worker, method: &str) -> Result<Value> {
    worker
        .call(method.to_owned(), None)
        .await
        .map_err(|error| anyhow!("{method}: {}", error.message))
}

struct Banner<'a> {
    addr: SocketAddr,
    passphrase: &'a str,
    ledger: u64,
    protocol: u64,
    network: Network,
    rpc_url: &'a str,
    pinned: bool,
    block_time: Option<Duration>,
    real_passphrase: bool,
    accounts: &'a [DevAccount],
}

fn banner(banner: &Banner) -> String {
    let url = format!("http://{}", banner.addr);
    let mut out = String::new();
    let mut line = |text: &str| {
        out.push_str(text);
        out.push('\n');
    };

    line(&format!(
        "Parhelion {}: a local fork of {}",
        env!("CARGO_PKG_VERSION"),
        banner.network.name()
    ));
    line("");
    line(&format!("RPC URL             {url}"));
    line(&format!("Network passphrase  {}", banner.passphrase));
    line(&format!(
        "Forked ledger       {} (protocol {}){} via {}",
        banner.ledger,
        banner.protocol,
        if banner.pinned { ", pinned," } else { "" },
        banner.rpc_url
    ));
    line(&format!(
        "Ledger clock        {}",
        match banner.block_time {
            None => "a ledger closes with each applied transaction".to_owned(),
            Some(interval) => format!("a ledger also closes every {interval:?}"),
        }
    ));
    if banner.real_passphrase {
        line("");
        line(&format!(
            "WARNING: this fork signs with {}'s real passphrase. A transaction signed for it is \
             also valid on {0}. Never sign with a key that holds real funds.",
            banner.network.name()
        ));
    }

    line("");
    line(&format!(
        "Dev accounts, {} XLM each",
        DEV_ACCOUNT_BALANCE / 10_000_000
    ));
    for (index, account) in banner.accounts.iter().enumerate() {
        line(&format!(
            "  ({index}) {}  {}",
            account.public_key(),
            account.secret_key()
        ));
    }
    line("These keys are public and the same for everyone. Never send real funds to them.");

    line("");
    line("Add the fork to the stellar CLI:");
    line(&format!(
        "  stellar network add parhelion --rpc-url {url} --network-passphrase \"{}\"",
        banner.passphrase
    ));
    line("");
    line("Listening. Ctrl-C stops the node; its state is not kept.");
    out
}

/// One line per call: the method, the status the result reports if any, and how long it took.
fn print_call(call: &CallRecord) {
    let mut line = format!("{:<22}", call.method);
    match call.outcome {
        Ok(result) => {
            if let Some(status) = result.get("status").and_then(Value::as_str) {
                let _ = write!(line, " {status:<10}");
            } else {
                line.push_str(&" ".repeat(11));
            }
        }
        Err(error) => {
            let _ = write!(line, " error {}: {}", error.code, error.message);
        }
    }
    let _ = write!(line, " {:.1?}", call.elapsed);
    println!("{line}");
}

fn print_fetch(keys: &[LedgerKey]) {
    for key in keys {
        println!("  fetch {}", format::ledger_key(key));
    }
}

/// `5s`, `500ms` or `1m`.
fn parse_interval(text: &str) -> Result<Duration, String> {
    let (number, unit) = text
        .find(|c: char| !c.is_ascii_digit())
        .map(|split| text.split_at(split))
        .ok_or_else(|| format!("{text:?} has no unit; write it like 5s or 500ms"))?;
    let number: u64 = number
        .parse()
        .map_err(|_| format!("{text:?} does not start with a whole number"))?;
    let interval = match unit {
        "ms" => Duration::from_millis(number),
        "s" => Duration::from_secs(number),
        "m" => Duration::from_secs(number.saturating_mul(60)),
        _ => return Err(format!("unknown unit {unit:?}; use ms, s or m")),
    };
    if interval.is_zero() {
        return Err("the interval must be longer than zero".into());
    }
    Ok(interval)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(real_passphrase: bool) -> String {
        banner(&Banner {
            addr: "127.0.0.1:8000".parse().unwrap(),
            passphrase: "Parhelion Fork Network ; mainnet",
            ledger: 66144211,
            protocol: 30,
            network: Network::Mainnet,
            rpc_url: "https://mainnet.sorobanrpc.com",
            pinned: false,
            block_time: None,
            real_passphrase,
            accounts: &dev_accounts(),
        })
    }

    #[test]
    fn the_banner_tells_how_to_connect_and_lists_the_dev_accounts() {
        let banner = sample(false);
        for expected in [
            "RPC URL             http://127.0.0.1:8000",
            "Network passphrase  Parhelion Fork Network ; mainnet",
            "Forked ledger       66144211 (protocol 30) via https://mainnet.sorobanrpc.com",
            "Dev accounts, 10000 XLM each",
            "  (0) GCW2XD3DMRVHEHZKMFRW7QF3XUNPIDMR6EAD4N5IU5Q4QBC6KDJ7ZQ6I  \
             SATMJZDRBEXU64QLC5XLU56MF3E7UBTORAE5VGKN6HJIAEMIJIPUTZ2O",
            "Never send real funds to them.",
            "  stellar network add parhelion --rpc-url http://127.0.0.1:8000 \
             --network-passphrase \"Parhelion Fork Network ; mainnet\"",
        ] {
            assert!(banner.contains(expected), "{expected:?} not in\n{banner}");
        }
        assert_eq!(banner.matches("  (").count(), 10);
        assert!(!banner.contains("WARNING"));
    }

    #[test]
    fn the_banner_warns_about_the_real_passphrase() {
        assert!(sample(true).contains(
            "WARNING: this fork signs with mainnet's real passphrase. A transaction signed for \
             it is also valid on mainnet."
        ));
    }

    #[test]
    fn parses_intervals() {
        assert_eq!(parse_interval("5s"), Ok(Duration::from_secs(5)));
        assert_eq!(parse_interval("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_interval("2m"), Ok(Duration::from_secs(120)));
        for bad in ["5", "s", "5h", "0s", "-1s", "1.5s"] {
            assert!(parse_interval(bad).is_err(), "{bad}");
        }
    }
}
