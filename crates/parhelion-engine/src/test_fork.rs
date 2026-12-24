//! A fork for unit tests: no remote, a small network configuration, and a way to deploy a
//! contract without a Wasm toolchain.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use parhelion_state::fetcher::{FetchError, FetchResult};
use parhelion_state::rpc::RemoteEntry;
use parhelion_state::store::{LayeredStore, RemoteSource};
use sha2::{Digest, Sha256};
use soroban_env_host_curr::fees::RentFeeConfiguration;
use soroban_env_host_curr::LedgerInfo;
use soroban_simulation_curr::NetworkConfig;

use crate::clock::LedgerClock;
use crate::xdr::{
    ContractCodeEntry, ContractCodeEntryExt, ContractCostParamEntry, ContractCostParams,
    ContractCostType, ContractDataDurability, ContractDataEntry, ContractExecutable, ContractId,
    ExtensionPoint, Hash, LedgerEntry, LedgerEntryData, LedgerEntryExt, LedgerKey, Limits,
    ScAddress, ScContractInstance, ScEnvMetaEntry, ScEnvMetaEntryInterfaceVersion, ScVal, WriteXdr,
};
use crate::{Fork, ForkPoint};

pub(crate) const LEDGER: u32 = 1000;
pub(crate) const CLOSE_TIME: u64 = 1_700_000_000;
const PROTOCOL: u32 = 30;

/// Every request the remote received, one list of keys per call.
pub(crate) type Requests = Arc<Mutex<Vec<Vec<LedgerKey>>>>;

#[derive(Default)]
struct Remote {
    fail: bool,
    entries: HashMap<LedgerKey, LedgerEntry>,
    requests: Requests,
}

impl RemoteSource for Remote {
    fn fetch(&self, keys: &[LedgerKey]) -> Vec<FetchResult> {
        self.requests.lock().unwrap().push(keys.to_vec());
        keys.iter()
            .map(|key| {
                if self.fail {
                    return Err(FetchError::Stopped);
                }
                Ok(self.entries.get(key).map(|entry| RemoteEntry {
                    key: key.clone(),
                    entry: entry.clone(),
                    live_until_ledger_seq: None,
                }))
            })
            .collect()
    }
}

fn network_config() -> NetworkConfig {
    let costs = || {
        let entry = ContractCostParamEntry {
            ext: ExtensionPoint::V0,
            const_term: 10,
            linear_term: 1,
        };
        ContractCostParams(
            vec![entry; ContractCostType::variants().len()]
                .try_into()
                .unwrap(),
        )
    };
    NetworkConfig {
        rent_fee_configuration: RentFeeConfiguration {
            fee_per_rent_1kb: 1000,
            fee_per_write_1kb: 1000,
            fee_per_write_entry: 100,
            persistent_rent_rate_denominator: 100,
            temporary_rent_rate_denominator: 1000,
        },
        tx_max_instructions: 100_000_000,
        tx_memory_limit: 40_000_000,
        cpu_cost_params: costs(),
        memory_cost_params: costs(),
        min_temp_entry_ttl: 16,
        min_persistent_entry_ttl: 4096,
        max_entry_ttl: 1_000_000,
        ..Default::default()
    }
}

/// A fork at `LEDGER` whose remote has nothing, or fails every fetch.
pub(crate) fn fork(fail: bool) -> Fork {
    with_remote(Remote {
        fail,
        ..Default::default()
    })
}

/// A fork whose remote holds `entries`, none of them with a TTL.
pub(crate) fn fork_with(entries: impl IntoIterator<Item = LedgerEntry>) -> (Fork, Requests) {
    let requests = Requests::default();
    let fork = with_remote(Remote {
        entries: entries
            .into_iter()
            .map(|entry| (entry.to_key(), entry))
            .collect(),
        requests: requests.clone(),
        ..Default::default()
    });
    (fork, requests)
}

fn with_remote(remote: Remote) -> Fork {
    let fork_point = ForkPoint {
        sequence: LEDGER,
        close_time: CLOSE_TIME,
    };
    Fork {
        store: Rc::new(LayeredStore::new(Box::new(remote))),
        clock: LedgerClock::new(fork_point, Duration::from_secs(5), None).unwrap(),
        network_config: network_config(),
        passphrase: "test".into(),
        fork_point,
        ledger: LedgerInfo {
            protocol_version: PROTOCOL,
            network_id: [0; 32],
            min_temp_entry_ttl: 16,
            min_persistent_entry_ttl: 4096,
            max_entry_ttl: 1_000_000,
            ..Default::default()
        },
    }
}

/// Deploys, in the fork's local state, a contract whose functions `now` and `sequence` return
/// `env.ledger().timestamp()` and `env.ledger().sequence()`.
pub(crate) fn deploy_ledger_contract(fork: &Fork) -> ScAddress {
    let wasm = ledger_wasm();
    let hash = Hash(Sha256::digest(&wasm).into());
    let live_until = Some(LEDGER + 10_000);
    let code = LedgerEntry {
        last_modified_ledger_seq: LEDGER,
        data: LedgerEntryData::ContractCode(ContractCodeEntry {
            ext: ContractCodeEntryExt::V0,
            hash: hash.clone(),
            code: wasm.try_into().unwrap(),
        }),
        ext: LedgerEntryExt::V0,
    };
    let contract = ScAddress::Contract(ContractId(Hash([9; 32])));
    let instance = LedgerEntry {
        last_modified_ledger_seq: LEDGER,
        data: LedgerEntryData::ContractData(ContractDataEntry {
            ext: ExtensionPoint::V0,
            contract: contract.clone(),
            key: ScVal::LedgerKeyContractInstance,
            durability: ContractDataDurability::Persistent,
            val: ScVal::ContractInstance(ScContractInstance {
                executable: ContractExecutable::Wasm(hash),
                storage: None,
            }),
        }),
        ext: LedgerEntryExt::V0,
    };
    for entry in [code, instance] {
        fork.store
            .write_local(entry.to_key(), Some((entry, live_until)));
    }
    contract
}

/// A Wasm module, written out by hand, exporting `now` and `sequence`, which return what the
/// host's `get_ledger_timestamp` (import `x.4`) and `get_ledger_sequence` (`x.3`) return.
fn ledger_wasm() -> Vec<u8> {
    fn section(id: u8, body: &[u8]) -> Vec<u8> {
        let mut section = vec![id, u8::try_from(body.len()).unwrap()];
        section.extend(body);
        section
    }
    let meta = ScEnvMetaEntry::ScEnvMetaKindInterfaceVersion(ScEnvMetaEntryInterfaceVersion {
        protocol: PROTOCOL,
        pre_release: 0,
    })
    .to_xdr(Limits::none())
    .unwrap();
    let mut custom = vec![17];
    custom.extend(b"contractenvmetav0");
    custom.extend(meta);

    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    // One type, () -> i64.
    wasm.extend(section(1, &[1, 0x60, 0, 1, 0x7e]));
    // Imports, functions 0 and 1 of that type: x.4 and x.3.
    wasm.extend(section(
        2,
        &[2, 1, b'x', 1, b'4', 0, 0, 1, b'x', 1, b'3', 0, 0],
    ));
    // Functions 2 and 3, of type 0.
    wasm.extend(section(3, &[2, 0, 0]));
    // Exported as "now" and "sequence".
    let mut exports = vec![2, 3];
    exports.extend(b"now");
    exports.extend([0, 2, 8]);
    exports.extend(b"sequence");
    exports.extend([0, 3]);
    wasm.extend(section(7, &exports));
    // Their bodies: no locals, call the import, end.
    wasm.extend(section(10, &[2, 4, 0, 0x10, 0, 0x0b, 4, 0, 0x10, 1, 0x0b]));
    wasm.extend(section(0, &custom));
    wasm
}
