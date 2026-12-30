//! The options every command that forks a network takes.

use std::path::PathBuf;

use anyhow::anyhow;
use clap::ValueEnum;
use parhelion_engine::{rpc_url_variable, MAINNET_PASSPHRASE, TESTNET_PASSPHRASE};

#[derive(clap::Args)]
pub struct ForkArgs {
    /// Network to fork.
    #[arg(long, default_value = "mainnet")]
    pub fork: Network,
    /// RPC of the forked network. Defaults to PARHELION_MAINNET_RPC_URL or
    /// PARHELION_TESTNET_RPC_URL if set, else to the public RPC of --fork.
    #[arg(long)]
    rpc_url: Option<String>,
    /// Freeze the state this and later runs see under ledger N (see the README).
    #[arg(long, value_name = "N")]
    pub pin_ledger: Option<u32>,
    /// Where pinned ledgers are cached.
    #[arg(long, default_value = ".parhelion/cache")]
    pub cache_dir: PathBuf,
}

impl ForkArgs {
    pub fn rpc_url(&self) -> String {
        self.rpc_url
            .clone()
            .or_else(|| {
                std::env::var(self.fork.rpc_url_variable())
                    .ok()
                    .filter(|url| !url.is_empty())
            })
            .unwrap_or_else(|| self.fork.rpc_url().to_owned())
    }
}

/// `error` in one line naming the provider and the way out, when the RPC provider of `network`
/// is to blame; `error` itself otherwise.
pub fn provider_error(error: parhelion_engine::Error, network: Network) -> anyhow::Error {
    let message = error
        .remote()
        .and_then(|remote| remote.provider_message(Some(network.rpc_url_variable())));
    match message {
        Some(message) => anyhow!(message),
        None => anyhow!(error),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Network {
    Mainnet,
    Testnet,
}

impl Network {
    fn rpc_url(self) -> &'static str {
        match self {
            Network::Mainnet => "https://mainnet.sorobanrpc.com",
            Network::Testnet => "https://soroban-testnet.stellar.org",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Network::Mainnet => "mainnet",
            Network::Testnet => "testnet",
        }
    }

    /// The environment variable naming another RPC provider for this network.
    pub fn rpc_url_variable(self) -> &'static str {
        rpc_url_variable(self.passphrase()).expect("mainnet and testnet both have one")
    }

    pub fn passphrase(self) -> &'static str {
        match self {
            Network::Mainnet => MAINNET_PASSPHRASE,
            Network::Testnet => TESTNET_PASSPHRASE,
        }
    }
}
