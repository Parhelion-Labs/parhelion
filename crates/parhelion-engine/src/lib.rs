//! Simulation and execution of Soroban invocations against a Parhelion fork.

pub mod clock;
pub mod dev_accounts;
pub mod execute;
pub mod fork;
pub mod ledger;
pub mod simulate;
#[cfg(test)]
mod test_fork;
pub mod transaction;

pub use clock::{ClockError, Ledger, LedgerClock};
pub use dev_accounts::{dev_accounts, DevAccount, DEV_ACCOUNT_BALANCE, DEV_ACCOUNT_COUNT};
pub use execute::{EntryChange, Execution, Failure};
pub use fork::{
    fork_passphrase, rpc_url_variable, Fork, ForkOptions, ForkPoint, MAINNET_PASSPHRASE,
    TESTNET_PASSPHRASE,
};
pub use parhelion_state::xdr;
pub use simulate::{invoke_contract, AuthMode, ExtendTtlSimulation, SimulateOptions, Simulation};
pub use soroban_env_host_curr::{HostError, LedgerInfo};
pub use soroban_simulation_curr::simulation::{
    InvokeHostFunctionSimulationResult, LedgerEntryDiff,
};
pub use transaction::{Applied, Outcome};

/// Version of the Soroban host the fork runs contracts with.
pub const HOST_VERSION: &str = soroban_env_host_curr::VERSION.pkg;

/// Errors of this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Rpc(#[from] parhelion_state::rpc::Error),
    #[error(transparent)]
    Fetch(#[from] parhelion_state::fetcher::FetchError),
    /// The fetcher thread or the cache directory could not be set up.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error("XDR error: {0}")]
    Xdr(#[from] xdr::Error),
    /// The network's `ConfigSetting` entries are missing or inconsistent.
    #[error("network configuration: {0:#}")]
    NetworkConfig(#[source] anyhow::Error),
    /// The simulation itself could not run; a failing invocation is not an error here.
    #[error("simulation: {0:#}")]
    Simulation(#[source] anyhow::Error),
    /// The execution itself could not run; a failing invocation is not an error here.
    #[error("execution: {0:#}")]
    Execution(#[source] anyhow::Error),
    /// The network would accept this, but the fork cannot run it.
    #[error("{0}")]
    Unsupported(String),
}

impl Error {
    /// The remote network's RPC error, if the remote is to blame: unreachable, limiting
    /// requests, or answering with an error.
    pub fn remote(&self) -> Option<&parhelion_state::rpc::Error> {
        match self {
            Error::Rpc(error) => Some(error),
            Error::Fetch(parhelion_state::fetcher::FetchError::Remote(error)) => Some(error),
            _ => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
