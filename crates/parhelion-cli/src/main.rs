mod args;
mod fork;
mod format;
mod simulate;
mod start;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// A local Stellar node that lazily forks mainnet.
#[derive(Parser)]
#[command(name = "parhelion", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start a local node that forks a network, with funded dev accounts.
    Start(start::Args),
    /// Simulate a contract call against a forked network.
    Simulate(simulate::Args),
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Command::Start(args) => start::run(args).await,
        Command::Simulate(args) => simulate::run(args).await,
    }
}
