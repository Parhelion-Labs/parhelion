//! The options every command that forks a network takes.

use std::path::PathBuf;

use clap::ValueEnum;
use parhelion_engine::{MAINNET_PASSPHRASE, TESTNET_PASSPHRASE};

#[derive(clap::Args)]
pub struct ForkArgs {
    /// Network to fork.
    #[arg(long, default_value = "mainnet")]
    pub fork: Network,
    /// RPC of the forked network; overrides the default of --fork.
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
            .unwrap_or_else(|| self.fork.rpc_url().to_owned())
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

    pub fn passphrase(self) -> &'static str {
        match self {
            Network::Mainnet => MAINNET_PASSPHRASE,
            Network::Testnet => TESTNET_PASSPHRASE,
        }
    }
}
