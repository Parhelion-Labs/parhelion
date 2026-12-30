//! `parhelion simulate`: run one contract call against a forked network and show what it cost.

use std::process::ExitCode;

use anyhow::{Context, Result};
use parhelion_engine::xdr::{AccountId, ContractEventBody, LedgerKey, Limits, ScAddress, WriteXdr};
use parhelion_engine::{invoke_contract, Fork, ForkOptions, Simulation};

use crate::fork::{provider_error, ForkArgs};
use crate::{args, format};

/// An account that need not exist: fine for calls that require no authorization.
const DEFAULT_SOURCE: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

#[derive(clap::Args)]
pub struct Args {
    /// Contract to call (C...).
    #[arg(long)]
    contract: String,
    /// Function to call.
    #[arg(long = "fn")]
    function: String,
    /// Argument, repeatable, in call order.
    #[arg(long = "arg", value_name = "TYPE:VALUE", long_help = args::SYNTAX)]
    args: Vec<String>,
    #[command(flatten)]
    fork: ForkArgs,
    /// Source account of the transaction (G...).
    #[arg(long, default_value = DEFAULT_SOURCE)]
    source: String,
    /// Also list every ledger key fetched from the forked network.
    #[arg(long, short)]
    verbose: bool,
}

pub async fn run(args: Args) -> Result<ExitCode> {
    let contract: ScAddress = args.contract.parse().context("--contract")?;
    let source: AccountId = args.source.parse().context("--source")?;
    let call_args = args::parse_all(&args.args)?;
    let host_function = invoke_contract(contract, &args.function, call_args)?;
    let rpc_url = args.fork.rpc_url();

    let fork = Fork::connect(&ForkOptions {
        rpc_url: rpc_url.clone(),
        pin_ledger: args.fork.pin_ledger,
        cache_dir: args.fork.cache_dir,
        passphrase: None,
        block_time: None,
        dev_accounts: false,
        on_fetch: None,
    })
    .await
    .map_err(|error| provider_error(error, args.fork.fork))?;
    let ledger = fork.ledger_info();
    println!(
        "ledger {} (protocol {}) via {rpc_url}",
        ledger.sequence_number, ledger.protocol_version
    );

    let simulation = fork
        .simulate(host_function, &source)
        .map_err(|error| provider_error(error, args.fork.fork))?;
    if args.verbose {
        let source = match args.fork.pin_ledger {
            Some(ledger) => format!("the cache of ledger {ledger} or {rpc_url}"),
            None => rpc_url,
        };
        print_fetched(&simulation.fetched_keys, &source);
    }
    print_outcome(&simulation)
}

fn print_fetched(keys: &[LedgerKey], source: &str) {
    println!("fetched {} ledger keys from {source}:", keys.len());
    for key in keys {
        println!("  {}", format::ledger_key(key));
    }
}

fn print_outcome(simulation: &Simulation) -> Result<ExitCode> {
    match simulation.return_value() {
        Ok(value) => {
            println!("result: {}", format::scval(value));
            println!("result xdr: {}", value.to_xdr_base64(Limits::none())?);
        }
        Err(error) => {
            println!("call failed: {error}");
            for event in &simulation.result.diagnostic_events {
                let ContractEventBody::V0(body) = &event.event.body;
                println!(
                    "  {} {}",
                    body.topics
                        .iter()
                        .map(format::scval)
                        .collect::<Vec<_>>()
                        .join(" "),
                    format::scval(&body.data)
                );
            }
            return Ok(ExitCode::FAILURE);
        }
    }
    if let Some(data) = simulation.transaction_data() {
        let resources = &data.resources;
        println!("min resource fee: {} stroops", data.resource_fee);
        println!(
            "resources: {} instructions, {} bytes read, {} bytes written",
            resources.instructions, resources.disk_read_bytes, resources.write_bytes
        );
        println!(
            "footprint: {} read-only, {} read-write",
            resources.footprint.read_only.len(),
            resources.footprint.read_write.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}
