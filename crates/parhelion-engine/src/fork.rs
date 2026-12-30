//! A fork of a remote network: its entries behind the layered store, plus the ledger and network
//! configuration the host simulates with.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use parhelion_state::disk_cache::DiskCache;
use parhelion_state::fetcher::{FetchResult, Fetcher};
use parhelion_state::rpc::RpcClient;
use parhelion_state::store::{LayeredStore, RemoteSource};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use soroban_env_host_curr::LedgerInfo;
use soroban_simulation_curr::NetworkConfig;

use crate::clock::LedgerClock;
use crate::xdr::{
    ConfigSettingEntry, ConfigSettingId, LedgerEntry, LedgerEntryData, LedgerKey,
    LedgerKeyConfigSetting,
};
use crate::{Error, Result};

/// Mainnet's base reserve in stroops. It lives in the ledger header, not in any entry.
const BASE_RESERVE: u32 = 5_000_000;

/// Mainnet's target ledger close time, for a network whose configuration does not state one.
const DEFAULT_LEDGER_CLOSE: Duration = Duration::from_secs(5);

pub const MAINNET_PASSPHRASE: &str = "Public Global Stellar Network ; September 2015";
pub const TESTNET_PASSPHRASE: &str = "Test SDF Network ; September 2015";

/// The fork's own network passphrase for a remote network with passphrase `remote`.
///
/// A transaction's hash, and so its signature, covers the network passphrase. A fork that used
/// the remote's passphrase would make every transaction signed for it valid on the remote too,
/// one careless broadcast away from spending real funds. So a fork answers with a passphrase of
/// its own unless told otherwise. Contract IDs are unaffected: they come from the remote as data.
pub fn fork_passphrase(remote: &str) -> String {
    let network = match remote {
        MAINNET_PASSPHRASE => "mainnet",
        TESTNET_PASSPHRASE => "testnet",
        other => other,
    };
    format!("Parhelion Fork Network ; {network}")
}

/// The environment variable that names another RPC provider for a fork signing with
/// `passphrase`: the network's own or the fork's own for it. `None` for other networks.
pub fn rpc_url_variable(passphrase: &str) -> Option<&'static str> {
    [
        (MAINNET_PASSPHRASE, "PARHELION_MAINNET_RPC_URL"),
        (TESTNET_PASSPHRASE, "PARHELION_TESTNET_RPC_URL"),
    ]
    .into_iter()
    .find(|(network, _)| passphrase == *network || passphrase == fork_passphrase(network))
    .map(|(_, variable)| variable)
}

#[derive(Debug, Clone)]
pub struct ForkOptions {
    pub rpc_url: String,
    /// Freezes what runs see, see the README. `None` follows the remote's latest ledger.
    pub pin_ledger: Option<u32>,
    /// Where pinned ledgers are cached.
    pub cache_dir: PathBuf,
    /// The fork's network passphrase. `None` uses [`fork_passphrase`] of the remote's, so
    /// nothing signed for the fork is valid on the remote network.
    pub passphrase: Option<String>,
    /// `None`: a ledger closes only when the fork is told to. `Some(t)`: one also closes every `t`.
    pub block_time: Option<Duration>,
    /// Starts the fork with the funded [dev accounts](mod@crate::dev_accounts).
    pub dev_accounts: bool,
    /// Called with the keys of each call to the remote network, before it is made. Keys a pinned
    /// ledger serves from disk make no call.
    pub on_fetch: Option<fn(&[LedgerKey])>,
}

pub type Remote = Box<dyn RemoteSource + Send + Sync>;

pub struct Fork {
    /// Shared with the host, which takes its snapshot source as an `Rc`.
    pub store: Rc<LayeredStore<Remote>>,
    /// The fork's current ledger, moving forward from the fork point.
    pub clock: LedgerClock,
    pub network_config: NetworkConfig,
    /// The network passphrase clients sign with.
    pub passphrase: String,
    /// The remote ledger the fork started from, the oldest ledger it serves.
    pub fork_point: ForkPoint,
    /// Everything [`ledger_info`](Self::ledger_info) holds but the clock's sequence and time.
    pub(crate) ledger: LedgerInfo,
}

/// A ledger the fork knows by sequence number and close time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForkPoint {
    pub sequence: u32,
    /// Unix seconds.
    pub close_time: u64,
}

impl Fork {
    /// Connects to the remote and loads what every simulation needs: the ledger header and the
    /// network's `ConfigSetting` entries. A pinned fork reads both from disk after its first run.
    pub async fn connect(options: &ForkOptions) -> Result<Self> {
        let client = RpcClient::new(options.rpc_url.clone());
        let fetcher = Fetcher::spawn(options.rpc_url.clone())?;
        let fetcher: Remote = match options.on_fetch {
            Some(on_fetch) => Box::new(Reported {
                inner: fetcher,
                on_fetch,
            }),
            None => Box::new(fetcher),
        };
        let (remote, header): (Remote, LedgerHeader) = match options.pin_ledger {
            None => (fetcher, LedgerHeader::fetch(&client).await?),
            Some(ledger) => {
                let cache = DiskCache::open(&options.cache_dir, ledger, fetcher)?;
                let header = LedgerHeader::pinned(cache.dir(), ledger, &client).await?;
                (Box::new(cache), header)
            }
        };

        let store = LayeredStore::new(remote);
        store.prefetch(&config_setting_keys())?;
        let network_config =
            NetworkConfig::load_from_snapshot(&store).map_err(Error::NetworkConfig)?;

        let passphrase = options
            .passphrase
            .clone()
            .unwrap_or_else(|| fork_passphrase(&header.passphrase));
        let mut ledger_info = LedgerInfo {
            protocol_version: header.protocol_version,
            sequence_number: header.sequence,
            timestamp: header.close_time,
            network_id: Sha256::digest(passphrase.as_bytes()).into(),
            base_reserve: BASE_RESERVE,
            ..Default::default()
        };
        network_config.fill_config_fields_in_ledger_info(&mut ledger_info);

        let fork_point = ForkPoint {
            sequence: header.sequence,
            close_time: header.close_time,
        };
        let clock = LedgerClock::new(fork_point, ledger_close(&store)?, options.block_time)?;
        let fork = Self {
            store: Rc::new(store),
            clock,
            network_config,
            passphrase,
            fork_point,
            ledger: ledger_info,
        };
        if options.dev_accounts {
            fork.add_dev_accounts();
        }
        Ok(fork)
    }

    /// What the host runs with: the network's settings at the clock's current ledger. Its
    /// `network_id` is the hash of [`passphrase`](Self::passphrase).
    /// When the RPC provider is to blame for `error`, what to tell the user.
    pub fn provider_message(&self, error: &Error) -> Option<String> {
        error
            .remote()?
            .provider_message(rpc_url_variable(&self.passphrase))
    }

    pub fn ledger_info(&self) -> LedgerInfo {
        let now = self.clock.now();
        LedgerInfo {
            sequence_number: now.sequence,
            timestamp: now.timestamp,
            ..self.ledger.clone()
        }
    }
}

/// A remote that reports each call to [`ForkOptions::on_fetch`].
struct Reported<R> {
    inner: R,
    on_fetch: fn(&[LedgerKey]),
}

impl<R: RemoteSource> RemoteSource for Reported<R> {
    fn fetch(&self, keys: &[LedgerKey]) -> Vec<FetchResult> {
        (self.on_fetch)(keys);
        self.inner.fetch(keys)
    }
}

/// The network's target time between ledgers.
fn ledger_close(store: &LayeredStore<Remote>) -> Result<Duration> {
    let key = LedgerKey::ConfigSetting(LedgerKeyConfigSetting {
        config_setting_id: ConfigSettingId::ScpTiming,
    });
    let entry = store.entries(&[key])?.pop().flatten();
    Ok(match entry {
        Some((
            LedgerEntry {
                data: LedgerEntryData::ConfigSetting(ConfigSettingEntry::ScpTiming(timing)),
                ..
            },
            _,
        )) => Duration::from_millis(timing.ledger_target_close_time_milliseconds.into()),
        _ => DEFAULT_LEDGER_CLOSE,
    })
}

/// Every `ConfigSetting` key, so the network configuration loads in one remote call.
fn config_setting_keys() -> Vec<LedgerKey> {
    ConfigSettingId::VARIANTS
        .iter()
        .map(|&config_setting_id| {
            LedgerKey::ConfigSetting(LedgerKeyConfigSetting { config_setting_id })
        })
        .collect()
}

/// What the host needs to know about the ledger besides its entries.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerHeader {
    sequence: u32,
    /// Unix seconds.
    close_time: u64,
    protocol_version: u32,
    /// The remote's passphrase, not the fork's.
    passphrase: String,
}

impl LedgerHeader {
    const FILE: &'static str = "ledger.json";

    async fn fetch(client: &RpcClient) -> Result<Self> {
        // Independent, so one round trip instead of two.
        let (latest, network) = tokio::try_join!(client.get_latest_ledger(), client.get_network())?;
        Ok(Self {
            sequence: latest.sequence,
            close_time: latest.close_time,
            protocol_version: latest.protocol_version,
            passphrase: network.passphrase,
        })
    }

    /// The header of pinned `ledger`: read from `dir`, or fetched once and written there so later
    /// runs need no network at all.
    async fn pinned(dir: &Path, ledger: u32, client: &RpcClient) -> Result<Self> {
        let path = dir.join(Self::FILE);
        match fs::read(&path) {
            Ok(json) => return Ok(serde_json::from_slice(&json).map_err(io::Error::from)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let header = Self {
            sequence: ledger,
            ..Self::fetch(client).await?
        };
        fs::write(
            &path,
            serde_json::to_vec_pretty(&header).map_err(io::Error::from)?,
        )?;
        Ok(header)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::test_fork;

    #[test]
    fn names_the_provider_variable_of_mainnet_and_testnet_forks() {
        for (remote, variable) in [
            (MAINNET_PASSPHRASE, "PARHELION_MAINNET_RPC_URL"),
            (TESTNET_PASSPHRASE, "PARHELION_TESTNET_RPC_URL"),
        ] {
            assert_eq!(rpc_url_variable(remote), Some(variable));
            assert_eq!(rpc_url_variable(&fork_passphrase(remote)), Some(variable));
        }
        assert_eq!(rpc_url_variable("Standalone Network ; February 2017"), None);
    }

    #[test]
    fn a_reported_remote_reports_each_call_before_making_it() {
        static REPORTED: Mutex<Vec<Vec<LedgerKey>>> = Mutex::new(Vec::new());
        fn report(keys: &[LedgerKey]) {
            REPORTED.lock().unwrap().push(keys.to_vec());
        }
        struct Empty;
        impl RemoteSource for Empty {
            fn fetch(&self, keys: &[LedgerKey]) -> Vec<FetchResult> {
                keys.iter().map(|_| Ok(None)).collect()
            }
        }
        let remote = Reported {
            inner: Empty,
            on_fetch: report,
        };

        let keys = [test_fork::account_key(1), test_fork::account_key(2)];
        assert_eq!(remote.fetch(&keys).len(), 2);
        assert_eq!(*REPORTED.lock().unwrap(), [keys.to_vec()]);
    }

    #[test]
    fn the_fork_passphrase_names_the_forked_network() {
        assert_eq!(
            fork_passphrase(MAINNET_PASSPHRASE),
            "Parhelion Fork Network ; mainnet"
        );
        assert_eq!(
            fork_passphrase(TESTNET_PASSPHRASE),
            "Parhelion Fork Network ; testnet"
        );
        assert_eq!(
            fork_passphrase("Standalone Network ; February 2017"),
            "Parhelion Fork Network ; Standalone Network ; February 2017"
        );
    }

    #[test]
    fn the_fork_passphrase_never_equals_the_remote_one() {
        for remote in [MAINNET_PASSPHRASE, TESTNET_PASSPHRASE, "x"] {
            assert_ne!(fork_passphrase(remote), remote);
        }
    }
}
