//! Simulation of an `InvokeHostFunction` operation, the way `simulateTransaction` does it.
//!
//! Mirrors stellar-rpc's preflight (v30): recording mode with non-root authorization disabled,
//! the default resource adjustments, and the store handed to the host as is. Since protocol 23
//! the host restores archived entries inside the invocation itself and reports them in the
//! transaction data, so no separate restore preamble is produced here.

use std::rc::Rc;

use soroban_env_host_curr::e2e_invoke::RecordingInvocationAuthMode;
use soroban_env_host_curr::storage::SnapshotSource;
use soroban_env_host_curr::HostError;
use soroban_simulation_curr::simulation::{
    simulate_invoke_host_function_op, InvokeHostFunctionSimulationResult,
    SimulationAdjustmentConfig,
};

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

        self.store.take_fetched();
        self.store.take_error();
        let snapshot: Rc<dyn SnapshotSource> = self.store.clone();
        let result = simulate_invoke_host_function_op(
            snapshot,
            &self.network_config,
            &adjustment,
            &self.ledger_info,
            host_function,
            auth_mode,
            source_account,
            [0; 32],
            true,
        );
        // The host sees a failed fetch only as a storage error; report the cause instead.
        if let Some(error) = self.store.take_error() {
            return Err(Error::Fetch(error));
        }
        Ok(Simulation {
            result: result.map_err(Error::Simulation)?,
            fetched_keys: self.store.take_fetched(),
        })
    }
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
