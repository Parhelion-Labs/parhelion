//! Simulation of Soroban operations, the way `simulateTransaction` does it.
//!
//! Mirrors stellar-rpc's preflight (v30). An invocation runs on the store as is: since protocol
//! 23 the host restores archived entries inside the invocation itself and reports them in the
//! transaction data, so it gets no restore preamble. `ExtendFootprintTtl` is the one operation
//! that still does: archived keys are treated as restored, and a `RestoreFootprint` covering
//! them is simulated as well.

use std::rc::Rc;

use soroban_env_host_curr::e2e_invoke::RecordingInvocationAuthMode;
use soroban_env_host_curr::storage::SnapshotSource;
use soroban_env_host_curr::HostError;
use soroban_simulation_curr::simulation::{
    simulate_extend_ttl_op, simulate_invoke_host_function_op, simulate_restore_op,
    InvokeHostFunctionSimulationResult, SimulationAdjustmentConfig,
};
use soroban_simulation_curr::AutoRestoringSnapshotSource;

use crate::xdr::{
    AccountId, HostFunction, InvokeContractArgs, LedgerFootprint, LedgerKey, ScAddress, ScSymbol,
    ScVal, SorobanAuthorizationEntry, SorobanResources, SorobanTransactionData,
};
use crate::{Error, Fork, Result};

/// `simulateTransaction`'s `authMode`.
#[derive(Debug, Clone, PartialEq)]
pub enum AuthMode {
    /// Check these entries, as execution would.
    Enforce(Vec<SorobanAuthorizationEntry>),
    /// Record the entries the call needs; only the source account may authorize non-root calls.
    Record,
    RecordAllowNonroot,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SimulateOptions {
    pub auth_mode: AuthMode,
    /// Added to the simulated instruction count, at least the default adjustment's.
    pub instruction_leeway: u64,
    /// Record `AddressV2` credentials instead of `Address`.
    pub use_upgraded_auth: bool,
}

impl Default for SimulateOptions {
    fn default() -> Self {
        Self {
            auth_mode: AuthMode::Record,
            instruction_leeway: 0,
            use_upgraded_auth: false,
        }
    }
}

/// What one simulation produced.
pub struct Simulation {
    /// Return value, authorization entries, events, transaction data and modified entries.
    pub result: InvokeHostFunctionSimulationResult,
    /// Keys the store fetched from the remote during this simulation, in fetch order.
    pub fetched_keys: Vec<LedgerKey>,
}

impl Simulation {
    pub fn return_value(&self) -> Result<&ScVal, &HostError> {
        self.result.invoke_result.as_ref()
    }

    /// `None` when the invocation failed.
    pub fn transaction_data(&self) -> Option<&SorobanTransactionData> {
        self.result.transaction_data.as_ref()
    }

    pub fn footprint(&self) -> Option<&LedgerFootprint> {
        self.resources().map(|resources| &resources.footprint)
    }

    pub fn resources(&self) -> Option<&SorobanResources> {
        self.transaction_data().map(|data| &data.resources)
    }

    pub fn min_resource_fee(&self) -> Option<i64> {
        self.transaction_data().map(|data| data.resource_fee)
    }
}

impl Fork {
    /// Simulates `host_function` submitted by `source_account` against the fork, recording auth.
    pub fn simulate(
        &self,
        host_function: HostFunction,
        source_account: &AccountId,
    ) -> Result<Simulation> {
        self.simulate_with(host_function, source_account, &SimulateOptions::default())
    }

    pub fn simulate_with(
        &self,
        host_function: HostFunction,
        source_account: &AccountId,
        options: &SimulateOptions,
    ) -> Result<Simulation> {
        let mut adjustment = SimulationAdjustmentConfig::default_adjustment();
        let leeway = u32::try_from(options.instruction_leeway)
            .map_err(|_| Error::Simulation(anyhow::anyhow!("instruction leeway is too large")))?;
        adjustment.instructions.additive_factor =
            adjustment.instructions.additive_factor.max(leeway);
        let auth_mode = match &options.auth_mode {
            AuthMode::Enforce(entries) => RecordingInvocationAuthMode::Enforcing(entries.clone()),
            AuthMode::Record => {
                RecordingInvocationAuthMode::recording(true, options.use_upgraded_auth)
            }
            AuthMode::RecordAllowNonroot => {
                RecordingInvocationAuthMode::recording(false, options.use_upgraded_auth)
            }
        };

        let snapshot: Rc<dyn SnapshotSource> = self.store.clone();
        let result = self.run(|| {
            simulate_invoke_host_function_op(
                snapshot,
                &self.network_config,
                &adjustment,
                &self.ledger_info,
                host_function,
                auth_mode,
                source_account,
                [0; 32],
                true,
            )
        })?;
        Ok(Simulation {
            result,
            fetched_keys: self.store.take_fetched(),
        })
    }

    /// Simulates an `ExtendFootprintTtl` of `keys` to `extend_to` ledgers from now.
    pub fn simulate_extend_ttl(
        &self,
        keys: &[LedgerKey],
        extend_to: u32,
    ) -> Result<ExtendTtlSimulation> {
        let keys = unique(keys);
        let adjustment = SimulationAdjustmentConfig::default_adjustment();
        self.run(|| {
            let _ = self.store.prefetch(&keys);
            // A new source each time, so keys restored here never reach the next simulation.
            let source = AutoRestoringSnapshotSource::new(self.store.clone(), &self.ledger_info)?;
            let extend = simulate_extend_ttl_op(
                &source,
                &self.network_config,
                &adjustment,
                &self.ledger_info,
                &keys,
                extend_to,
            )?;
            let restore = source.simulate_restore_keys_op(
                &self.network_config,
                &adjustment,
                &self.ledger_info,
            )?;
            Ok(ExtendTtlSimulation {
                transaction_data: extend.transaction_data,
                restore_preamble: restore.map(|restore| restore.transaction_data),
            })
        })
    }

    /// Simulates a `RestoreFootprint` of `keys`. Keys that are live are left out.
    pub fn simulate_restore(&self, keys: &[LedgerKey]) -> Result<SorobanTransactionData> {
        let keys = unique(keys);
        self.run(|| {
            let _ = self.store.prefetch(&keys);
            let restore = simulate_restore_op(
                self.store.as_ref(),
                &self.network_config,
                &SimulationAdjustmentConfig::default_adjustment(),
                &self.ledger_info,
                &keys,
            )?;
            Ok(restore.transaction_data)
        })
    }

    fn run<T>(&self, simulate: impl FnOnce() -> anyhow::Result<T>) -> Result<T> {
        self.store.take_fetched();
        self.store.take_error();
        let result = simulate();
        // A simulation sees a failed fetch only as a storage error; report the cause instead.
        if let Some(error) = self.store.take_error() {
            return Err(Error::Fetch(error));
        }
        result.map_err(Error::Simulation)
    }
}

/// What simulating an `ExtendFootprintTtl` produced.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtendTtlSimulation {
    pub transaction_data: SorobanTransactionData,
    /// The `RestoreFootprint` to submit first, when some of the keys are archived.
    pub restore_preamble: Option<SorobanTransactionData>,
}

/// Sorted and without repeats, as stellar-rpc passes footprint keys to these simulations.
fn unique(keys: &[LedgerKey]) -> Vec<LedgerKey> {
    let mut keys = keys.to_vec();
    keys.sort();
    keys.dedup();
    keys
}

/// The host function invoking `function` of `contract` with `args`.
pub fn invoke_contract(
    contract: ScAddress,
    function: &str,
    args: Vec<ScVal>,
) -> Result<HostFunction> {
    Ok(HostFunction::InvokeContract(InvokeContractArgs {
        contract_address: contract,
        function_name: ScSymbol(function.try_into()?),
        args: args.try_into()?,
    }))
}

#[cfg(test)]
mod tests {
    use parhelion_state::fetcher::{FetchError, FetchResult};
    use parhelion_state::store::{LayeredStore, RemoteSource};
    use soroban_env_host_curr::fees::RentFeeConfiguration;
    use soroban_env_host_curr::LedgerInfo;
    use soroban_simulation_curr::NetworkConfig;

    use super::*;
    use crate::xdr::{
        ContractCostParamEntry, ContractCostParams, ContractCostType, ContractDataDurability,
        ContractDataEntry, ContractId, ExtensionPoint, Hash, LedgerEntry, LedgerEntryData,
        LedgerEntryExt,
    };
    use crate::ForkPoint;

    const LEDGER: u32 = 1000;

    struct Remote {
        fail: bool,
    }

    impl RemoteSource for Remote {
        fn fetch(&self, keys: &[LedgerKey]) -> Vec<FetchResult> {
            keys.iter()
                .map(|_| {
                    if self.fail {
                        Err(FetchError::Stopped)
                    } else {
                        Ok(None)
                    }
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

    fn fork(fail: bool) -> Fork {
        Fork {
            store: Rc::new(LayeredStore::new(Box::new(Remote { fail }))),
            ledger_info: LedgerInfo {
                protocol_version: 30,
                sequence_number: LEDGER,
                timestamp: 0,
                network_id: [0; 32],
                base_reserve: 0,
                min_temp_entry_ttl: 16,
                min_persistent_entry_ttl: 4096,
                max_entry_ttl: 1_000_000,
            },
            network_config: network_config(),
            passphrase: "test".into(),
            fork_point: ForkPoint {
                sequence: LEDGER,
                close_time: 0,
            },
        }
    }

    /// A persistent entry stored locally with its TTL; returns its key.
    fn persistent(fork: &Fork, id: u32, live_until: u32) -> LedgerKey {
        let entry = LedgerEntry {
            last_modified_ledger_seq: 1,
            data: LedgerEntryData::ContractData(ContractDataEntry {
                ext: ExtensionPoint::V0,
                contract: ScAddress::Contract(ContractId(Hash([1; 32]))),
                key: ScVal::U32(id),
                durability: ContractDataDurability::Persistent,
                val: ScVal::U32(id),
            }),
            ext: LedgerEntryExt::V0,
        };
        let key = entry.to_key();
        fork.store
            .write_local(key.clone(), Some((entry, Some(live_until))));
        key
    }

    fn read_only(data: &SorobanTransactionData) -> Vec<LedgerKey> {
        data.resources.footprint.read_only.to_vec()
    }

    fn read_write(data: &SorobanTransactionData) -> Vec<LedgerKey> {
        data.resources.footprint.read_write.to_vec()
    }

    #[test]
    fn extending_a_live_key_needs_no_restore() {
        let fork = fork(false);
        let key = persistent(&fork, 1, LEDGER + 10);

        let simulation = fork
            .simulate_extend_ttl(&[key.clone(), key.clone()], 50_000)
            .unwrap();

        assert_eq!(read_only(&simulation.transaction_data), vec![key]);
        assert!(read_write(&simulation.transaction_data).is_empty());
        assert!(simulation.transaction_data.resource_fee > 0);
        assert_eq!(simulation.restore_preamble, None);
    }

    #[test]
    fn extending_an_archived_key_comes_with_a_restore_preamble() {
        let fork = fork(false);
        let live = persistent(&fork, 1, LEDGER + 10);
        let archived = persistent(&fork, 2, LEDGER - 1);

        let simulation = fork
            .simulate_extend_ttl(&[live.clone(), archived.clone()], 50_000)
            .unwrap();

        let mut both = vec![live, archived.clone()];
        both.sort();
        assert_eq!(read_only(&simulation.transaction_data), both);
        let preamble = simulation.restore_preamble.expect("a restore preamble");
        assert_eq!(read_write(&preamble), vec![archived]);
        assert!(read_only(&preamble).is_empty());
        assert!(preamble.resource_fee > 0);
    }

    #[test]
    fn a_restore_preamble_does_not_carry_over_to_the_next_simulation() {
        let fork = fork(false);
        let live = persistent(&fork, 1, LEDGER + 10);
        let archived = persistent(&fork, 2, LEDGER - 1);

        let first = fork.simulate_extend_ttl(&[archived], 50_000).unwrap();
        let second = fork.simulate_extend_ttl(&[live], 50_000).unwrap();

        assert!(first.restore_preamble.is_some());
        assert_eq!(second.restore_preamble, None);
    }

    #[test]
    fn restoring_writes_only_the_archived_keys() {
        let fork = fork(false);
        let live = persistent(&fork, 1, LEDGER + 10);
        let archived = persistent(&fork, 2, 0);

        let data = fork.simulate_restore(&[live, archived.clone()]).unwrap();

        assert_eq!(read_write(&data), vec![archived]);
        assert!(read_only(&data).is_empty());
        assert!(data.resource_fee > 0);
    }

    #[test]
    fn restoring_a_missing_key_is_a_simulation_error() {
        let fork = fork(false);
        let missing = persistent(&fork, 1, 0);
        fork.store.write_local(missing.clone(), None);

        let error = fork.simulate_restore(&[missing]).unwrap_err();

        assert!(matches!(error, Error::Simulation(_)), "{error}");
        assert!(
            error.to_string().contains("Missing entry to restore"),
            "{error}"
        );
    }

    #[test]
    fn a_failed_fetch_is_reported_as_such() {
        let fork = fork(true);
        let key = LedgerKey::ContractCode(crate::xdr::LedgerKeyContractCode {
            hash: Hash([3; 32]),
        });

        for error in [
            fork.simulate_extend_ttl(std::slice::from_ref(&key), 100)
                .unwrap_err(),
            fork.simulate_restore(&[key]).unwrap_err(),
        ] {
            assert!(
                matches!(error, Error::Fetch(FetchError::Stopped)),
                "{error}"
            );
        }
    }
}
