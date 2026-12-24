//! Execution of a Soroban invocation, the way a validator applies it.
//!
//! Simulation lets the host discover the entries a call touches. Execution runs the host in
//! enforcing mode instead: the transaction declares its footprint, every entry of it is loaded
//! before the host starts, and touching anything outside it fails the call. What the call
//! changed is then written to the fork's local layer only, so the cache of remote data is never
//! modified.

use soroban_env_host_curr::budget::Budget;
use soroban_env_host_curr::e2e_invoke::{
    entry_size_for_rent, invoke_host_function, InvokeHostFunctionResult, TtlLedgerEntryMeta,
};
use soroban_env_host_curr::HostError;

use crate::xdr::{
    AccountId, ContractDataDurability, ContractEvent, DiagnosticEvent, HostFunction, LedgerEntry,
    LedgerKey, Limits, ReadXdr, ScVal, SorobanAuthorizationEntry, SorobanTransactionData,
    SorobanTransactionDataExt, WriteXdr,
};
use crate::{Error, Fork, Result};

/// What one execution produced. A failed call changed nothing.
#[derive(Debug)]
pub struct Execution {
    pub result: std::result::Result<ScVal, Failure>,
    /// Events the contracts emitted; empty when the call failed.
    pub contract_events: Vec<ContractEvent>,
    /// Emitted whether the call succeeded or not.
    pub diagnostic_events: Vec<DiagnosticEvent>,
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// The host trapped, ran out of budget, the contract returned an error, or the call touched
    /// an entry outside its footprint.
    #[error("{0}")]
    Host(HostError),
    /// A footprint entry is archived and the transaction does not restore it.
    #[error("the footprint entry {0:?} is archived and the transaction does not restore it")]
    EntryArchived(Box<LedgerKey>),
}

impl Fork {
    /// Runs `host_function` with the resources and footprint of `transaction_data`, checking
    /// `auth` as a validator would, and applies what it changed to the local layer.
    ///
    /// `prng_seed` seeds the contracts' random numbers; a validator derives it from the
    /// transaction hash.
    pub fn execute(
        &self,
        host_function: &HostFunction,
        transaction_data: &SorobanTransactionData,
        auth: &[SorobanAuthorizationEntry],
        source_account: &AccountId,
        prng_seed: [u8; 32],
    ) -> Result<Execution> {
        let ledger_info = self.ledger_info();
        let resources = &transaction_data.resources;
        let footprint = &resources.footprint;
        let keys: Vec<LedgerKey> = footprint
            .read_only
            .iter()
            .chain(footprint.read_write.iter())
            .cloned()
            .collect();
        self.store.take_fetched();
        let entries = self.store.entries(&keys)?;

        let restored = match &transaction_data.ext {
            SorobanTransactionDataExt::V1(ext) => ext.archived_soroban_entries.to_vec(),
            SorobanTransactionDataExt::V0 => Vec::new(),
        };
        let read_only = footprint.read_only.len();
        let budget = Budget::try_from_configs(
            resources.instructions.into(),
            self.network_config.tx_memory_limit.into(),
            self.network_config.cpu_cost_params.clone(),
            self.network_config.memory_cost_params.clone(),
        )
        .map_err(host_error)?;

        let mut encoded = Vec::with_capacity(keys.len());
        for (index, (key, entry)) in keys.iter().zip(&entries).enumerate() {
            let restoring = index >= read_only
                && restored.contains(&u32::try_from(index - read_only).unwrap_or(u32::MAX));
            let Some((entry, live_until)) = entry else {
                encoded.push((None, None));
                continue;
            };
            let live_until = match (durability(key), *live_until) {
                (None, _) => None,
                (Some(_), Some(live_until)) if live_until >= ledger_info.sequence_number => {
                    Some(live_until)
                }
                (Some(ContractDataDurability::Temporary), _) => {
                    // An expired temporary entry no longer exists.
                    encoded.push((None, None));
                    continue;
                }
                (Some(ContractDataDurability::Persistent), _) if restoring => {
                    // The host treats a restored entry as new, live for the minimum TTL.
                    ledger_info.min_live_until_ledger_checked(ContractDataDurability::Persistent)
                }
                (Some(ContractDataDurability::Persistent), _) => {
                    return Ok(Execution {
                        result: Err(Failure::EntryArchived(Box::new(key.clone()))),
                        contract_events: Vec::new(),
                        diagnostic_events: Vec::new(),
                    });
                }
            };
            let bytes = entry.to_xdr(Limits::none())?;
            let ttl = match live_until {
                Some(live_until_ledger) => Some(TtlLedgerEntryMeta {
                    live_until_ledger,
                    entry_size_for_rent: entry_size_for_rent(
                        &budget,
                        entry,
                        u32::try_from(bytes.len()).unwrap_or(u32::MAX),
                    )
                    .map_err(host_error)?,
                }),
                None => None,
            };
            encoded.push((Some(bytes), ttl));
        }

        let mut diagnostic_events = Vec::new();
        let invoked = invoke_host_function(
            &budget,
            true,
            host_function.to_xdr(Limits::none())?,
            resources.to_xdr(Limits::none())?,
            &restored,
            source_account.to_xdr(Limits::none())?,
            auth.iter()
                .map(|entry| entry.to_xdr(Limits::none()))
                .collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter(),
            ledger_info.clone(),
            encoded.into_iter(),
            prng_seed.to_vec(),
            &mut diagnostic_events,
            None,
            None,
        );
        let fetched = self.store.take_fetched();
        if !fetched.is_empty() {
            // Every entry was loaded before the host started, so this is a bug upstream.
            eprintln!("error: execution fetched {fetched:?} from the remote");
        }

        let InvokeHostFunctionResult {
            encoded_invoke_result,
            ledger_changes,
            encoded_contract_events,
        } = match invoked {
            Ok(invoked) => invoked,
            Err(error) => {
                return Ok(Execution {
                    result: Err(Failure::Host(error)),
                    contract_events: Vec::new(),
                    diagnostic_events,
                })
            }
        };
        let value = match encoded_invoke_result {
            Ok(value) => ScVal::from_xdr(value, Limits::none())?,
            Err(error) => {
                return Ok(Execution {
                    result: Err(Failure::Host(error)),
                    contract_events: Vec::new(),
                    diagnostic_events,
                })
            }
        };

        // Everything is decoded before anything is written, so a bad change writes nothing.
        let contract_events = encoded_contract_events
            .iter()
            .map(|event| ContractEvent::from_xdr(event, Limits::none()))
            .collect::<std::result::Result<_, _>>()?;
        let old = |key: &LedgerKey| {
            keys.iter()
                .position(|k| k == key)
                .and_then(|index| entries[index].as_ref())
        };
        let mut writes = Vec::new();
        for change in ledger_changes {
            let key = LedgerKey::from_xdr(&change.encoded_key, Limits::none())?;
            let live_until = change.ttl_change.map(|ttl| ttl.new_live_until_ledger);
            if change.read_only {
                // Only the TTL of a read-only entry can change.
                if let (Some((entry, old_live_until)), Some(live_until)) = (old(&key), live_until) {
                    if Some(live_until) != *old_live_until {
                        writes.push((key, Some((entry.clone(), Some(live_until)))));
                    }
                }
                continue;
            }
            let new = match change.encoded_new_value {
                Some(bytes) => {
                    let mut entry = LedgerEntry::from_xdr(bytes, Limits::none())?;
                    let old = old(&key);
                    if old == Some(&(entry.clone(), live_until)) {
                        continue;
                    }
                    if old.map(|(old, _)| old) != Some(&entry) {
                        entry.last_modified_ledger_seq = ledger_info.sequence_number;
                    }
                    Some((entry, live_until))
                }
                None if old(&key).is_none() => continue,
                None => None,
            };
            writes.push((key, new));
        }
        for (key, entry) in writes {
            self.store.write_local(key, entry);
        }

        Ok(Execution {
            result: Ok(value),
            contract_events,
            diagnostic_events,
        })
    }
}

/// `None` for entries without a TTL.
fn durability(key: &LedgerKey) -> Option<ContractDataDurability> {
    match key {
        LedgerKey::ContractData(data) => Some(data.durability),
        LedgerKey::ContractCode(_) => Some(ContractDataDurability::Persistent),
        _ => None,
    }
}

fn host_error(error: HostError) -> Error {
    Error::Execution(error.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_contract;
    use crate::test_fork::{deploy_ledger_contract, fork, fork_with, Requests, LEDGER};
    use crate::xdr::{
        AccountEntry, Asset, ContractExecutable, ContractIdPreimage, CreateContractArgs,
        Int128Parts, LedgerEntryData, LedgerEntryExt, LedgerKeyAccount, LedgerKeyContractData,
        PublicKey, ScAddress, ScErrorCode, ScErrorType, Uint256,
    };

    const ALICE: u8 = 1;
    const BOB: u8 = 2;
    const BALANCE: i64 = 1_000_000_000;

    fn account_id(byte: u8) -> AccountId {
        AccountId(PublicKey::PublicKeyTypeEd25519(Uint256([byte; 32])))
    }

    fn account(byte: u8) -> LedgerEntry {
        LedgerEntry {
            last_modified_ledger_seq: 1,
            data: LedgerEntryData::Account(AccountEntry {
                account_id: account_id(byte),
                balance: BALANCE,
                seq_num: 1.into(),
                num_sub_entries: 0,
                inflation_dest: None,
                flags: 0,
                home_domain: Default::default(),
                thresholds: [1, 0, 0, 0].into(),
                signers: Default::default(),
                ext: Default::default(),
            }),
            ext: LedgerEntryExt::V0,
        }
    }

    fn account_key(byte: u8) -> LedgerKey {
        LedgerKey::Account(LedgerKeyAccount {
            account_id: account_id(byte),
        })
    }

    fn balance(fork: &Fork, byte: u8) -> i64 {
        match fork.store.entries(&[account_key(byte)]).unwrap().remove(0) {
            Some((
                LedgerEntry {
                    data: LedgerEntryData::Account(account),
                    ..
                },
                _,
            )) => account.balance,
            other => panic!("{other:?}"),
        }
    }

    /// Simulates `host_function` from Alice, then executes what the simulation prepared.
    fn simulate_and_execute(fork: &Fork, host_function: HostFunction) -> Execution {
        let simulation = fork
            .simulate(host_function.clone(), &account_id(ALICE))
            .unwrap();
        let data = simulation
            .transaction_data()
            .expect("a successful simulation")
            .clone();
        fork.execute(
            &host_function,
            &data,
            &simulation.result.auth,
            &account_id(ALICE),
            [0; 32],
        )
        .unwrap()
    }

    /// The native asset contract, deployed on a fork whose remote holds Alice and Bob.
    fn native_asset() -> (Fork, Requests, ScAddress) {
        let (fork, requests) = fork_with([account(ALICE), account(BOB)]);
        let deploy = HostFunction::CreateContract(CreateContractArgs {
            contract_id_preimage: ContractIdPreimage::Asset(Asset::Native),
            executable: ContractExecutable::StellarAsset,
        });
        let ScVal::Address(contract) = simulate_and_execute(&fork, deploy).result.unwrap() else {
            panic!("no contract address");
        };
        (fork, requests, contract)
    }

    fn transfer(contract: &ScAddress, amount: i64) -> HostFunction {
        let address = |byte| ScVal::Address(ScAddress::Account(account_id(byte)));
        let amount = ScVal::I128(Int128Parts {
            hi: if amount < 0 { -1 } else { 0 },
            lo: amount as u64,
        });
        invoke_contract(
            contract.clone(),
            "transfer",
            vec![address(ALICE), address(BOB), amount],
        )
        .unwrap()
    }

    fn requests(requests: &Requests) -> Vec<Vec<LedgerKey>> {
        requests.lock().unwrap().clone()
    }

    #[test]
    fn a_native_transfer_moves_the_balances() {
        let (fork, _, contract) = native_asset();

        let execution = simulate_and_execute(&fork, transfer(&contract, 250));

        assert!(execution.result.is_ok(), "{execution:?}");
        assert_eq!(balance(&fork, ALICE), BALANCE - 250);
        assert_eq!(balance(&fork, BOB), BALANCE + 250);
        assert_eq!(execution.contract_events.len(), 1, "the transfer event");
        let entry = fork.store.entries(&[account_key(BOB)]).unwrap().remove(0);
        assert_eq!(entry.unwrap().0.last_modified_ledger_seq, LEDGER);
    }

    #[test]
    fn execution_makes_no_remote_call_once_the_footprint_is_known() {
        let (fork, remote, contract) = native_asset();
        let host_function = transfer(&contract, 1);
        let simulation = fork
            .simulate(host_function.clone(), &account_id(ALICE))
            .unwrap();
        let before = requests(&remote).len();

        let execution = fork
            .execute(
                &host_function,
                simulation.transaction_data().unwrap(),
                &simulation.result.auth,
                &account_id(ALICE),
                [0; 32],
            )
            .unwrap();

        assert!(execution.result.is_ok(), "{execution:?}");
        assert_eq!(requests(&remote).len(), before);
    }

    #[test]
    fn an_unknown_footprint_is_loaded_in_one_remote_call() {
        let (fork, _, contract) = native_asset();
        let host_function = transfer(&contract, 1);
        let simulation = fork
            .simulate(host_function.clone(), &account_id(ALICE))
            .unwrap();
        let data = simulation.transaction_data().unwrap();

        // Another fork with the same contract, whose store has seen none of the accounts.
        let (other, remote) = fork_with([account(ALICE), account(BOB)]);
        for key in data.resources.footprint.read_only.iter() {
            let entry = fork
                .store
                .entries(std::slice::from_ref(key))
                .unwrap()
                .remove(0);
            other.store.write_local(key.clone(), entry);
        }
        let execution = other
            .execute(
                &host_function,
                data,
                &simulation.result.auth,
                &account_id(ALICE),
                [0; 32],
            )
            .unwrap();

        assert!(execution.result.is_ok(), "{execution:?}");
        let requests = requests(&remote);
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(requests[0].contains(&account_key(ALICE)));
        assert!(requests[0].contains(&account_key(BOB)));
        assert_eq!(balance(&other, BOB), BALANCE + 1);
    }

    #[test]
    fn a_failed_call_changes_nothing() {
        let (fork, _, contract) = native_asset();
        // More than half of Alice's balance: the second time, she no longer has it.
        let host_function = transfer(&contract, BALANCE * 3 / 5);
        let simulation = fork
            .simulate(host_function.clone(), &account_id(ALICE))
            .unwrap();
        let execute = || {
            fork.execute(
                &host_function,
                simulation.transaction_data().unwrap(),
                &simulation.result.auth,
                &account_id(ALICE),
                [0; 32],
            )
            .unwrap()
        };
        assert!(execute().result.is_ok());
        let keys: Vec<LedgerKey> = simulation.footprint().unwrap().read_write.to_vec();
        let before = fork.store.entries(&keys).unwrap();

        let execution = execute();

        let Err(Failure::Host(error)) = &execution.result else {
            panic!("{execution:?}");
        };
        assert!(error.error.is_type(ScErrorType::Contract), "{error:?}");
        assert!(execution.contract_events.is_empty());
        assert_eq!(fork.store.entries(&keys).unwrap(), before);
    }

    #[test]
    fn a_key_missing_from_the_footprint_fails_without_a_fetch() {
        let (fork, remote, contract) = native_asset();
        let host_function = transfer(&contract, 1);
        let simulation = fork
            .simulate(host_function.clone(), &account_id(ALICE))
            .unwrap();
        let mut data = simulation.transaction_data().unwrap().clone();
        let bob = account_key(BOB);
        let read_write: Vec<LedgerKey> = data
            .resources
            .footprint
            .read_write
            .iter()
            .filter(|key| **key != bob)
            .cloned()
            .collect();
        data.resources.footprint.read_write = read_write.try_into().unwrap();
        let before = requests(&remote).len();

        let execution = fork
            .execute(
                &host_function,
                &data,
                &simulation.result.auth,
                &account_id(ALICE),
                [0; 32],
            )
            .unwrap();

        let Err(Failure::Host(error)) = &execution.result else {
            panic!("{execution:?}");
        };
        assert!(error.error.is_type(ScErrorType::Storage), "{error:?}");
        assert!(error.error.is_code(ScErrorCode::ExceededLimit), "{error:?}");
        assert_eq!(requests(&remote).len(), before);
        assert_eq!(balance(&fork, ALICE), BALANCE);
    }

    /// A contract whose instance is archived; returns the call and the instance key.
    fn archived_contract(fork: &Fork) -> (HostFunction, LedgerKey) {
        let contract = deploy_ledger_contract(fork);
        let key = LedgerKey::ContractData(LedgerKeyContractData {
            contract: contract.clone(),
            key: ScVal::LedgerKeyContractInstance,
            durability: ContractDataDurability::Persistent,
        });
        let (entry, _) = fork
            .store
            .entries(std::slice::from_ref(&key))
            .unwrap()
            .remove(0)
            .unwrap();
        fork.store
            .write_local(key.clone(), Some((entry, Some(LEDGER - 1))));
        (invoke_contract(contract, "now", vec![]).unwrap(), key)
    }

    #[test]
    fn an_archived_entry_the_transaction_restores_is_live_again() {
        let fork = fork(false);
        let (call, instance) = archived_contract(&fork);

        let execution = simulate_and_execute(&fork, call);

        assert!(execution.result.is_ok(), "{execution:?}");
        let (_, live_until) = fork.store.entries(&[instance]).unwrap().remove(0).unwrap();
        let min = fork.network_config.min_persistent_entry_ttl;
        assert!(live_until.unwrap() >= LEDGER + min - 1, "{live_until:?}");
    }

    #[test]
    fn an_archived_entry_the_transaction_does_not_restore_fails_the_call() {
        let fork = fork(false);
        let (call, instance) = archived_contract(&fork);
        let simulation = fork.simulate(call.clone(), &account_id(ALICE)).unwrap();
        let mut data = simulation.transaction_data().unwrap().clone();
        assert!(matches!(data.ext, SorobanTransactionDataExt::V1(_)));
        data.ext = SorobanTransactionDataExt::V0;

        let execution = fork
            .execute(&call, &data, &[], &account_id(ALICE), [0; 32])
            .unwrap();

        let Err(Failure::EntryArchived(key)) = execution.result else {
            panic!("{execution:?}");
        };
        assert_eq!(*key, instance);
    }
}
