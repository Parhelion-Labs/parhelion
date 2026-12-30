//! `simulateTransaction` for `InvokeHostFunction`, `ExtendFootprintTtl` and `RestoreFootprint`.
//! Checks, their order and error messages follow Stellar RPC v30. A failed simulation is a result
//! with `error`, never a JSON-RPC error.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/simulateTransaction>

use parhelion_engine::xdr::{
    AccountId, FeeBumpTransactionInnerTx, InvokeHostFunctionOp, LedgerFootprint, LedgerKey, Limits,
    Memo, Operation, OperationBody, OperationType, PublicKey, SorobanTransactionData,
    TransactionEnvelope, TransactionExt, WriteXdr,
};
use parhelion_engine::{
    AuthMode, Error, Fork, InvokeHostFunctionSimulationResult, LedgerEntryDiff, SimulateOptions,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{decode_xdr, to_result};
use crate::{Node, RpcError};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    #[serde(default)]
    transaction: Option<String>,
    #[serde(default)]
    resource_config: Option<ResourceConfig>,
    #[serde(default)]
    auth_mode: Option<String>,
    #[serde(default)]
    xdr_format: Option<String>,
    #[serde(default)]
    use_upgraded_auth: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceConfig {
    #[serde(default)]
    instruction_leeway: u64,
}

#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transaction_data: Option<String>,
    /// Diagnostic events.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    events: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_resource_fee: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    results: Vec<HostFunctionResult>,
    /// Only for `ExtendFootprintTtl` over an archived key.
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_preamble: Option<RestorePreamble>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    state_changes: Vec<StateChange>,
    latest_ledger: u32,
}

/// The `RestoreFootprint` to submit before the transaction.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RestorePreamble {
    transaction_data: String,
    /// Always present, unlike the response's own.
    min_resource_fee: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct HostFunctionResult {
    auth: Vec<String>,
    /// The return value.
    xdr: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct StateChange {
    #[serde(rename = "type")]
    kind: &'static str,
    key: String,
    before: Option<String>,
    after: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Request {
    Invoke(Box<Invocation>),
    /// The footprint's read-only keys.
    ExtendTtl {
        keys: Vec<LedgerKey>,
        extend_to: u32,
    },
    /// The footprint's read-write keys.
    Restore {
        keys: Vec<LedgerKey>,
    },
}

#[derive(Debug, PartialEq)]
struct Invocation {
    op: InvokeHostFunctionOp,
    source: AccountId,
    footprint: Option<LedgerFootprint>,
    options: SimulateOptions,
}

/// The parts of an envelope simulation reads. A fee bump's come from its inner transaction.
struct Envelope {
    source: AccountId,
    memo: Memo,
    operations: Vec<Operation>,
    footprint: Option<LedgerFootprint>,
}

impl Envelope {
    fn decode(base64: &str) -> Option<Self> {
        let tx = match decode_xdr::<TransactionEnvelope>(base64).ok()? {
            TransactionEnvelope::TxV0(envelope) => {
                let tx = envelope.tx;
                return Some(Self {
                    source: AccountId(PublicKey::PublicKeyTypeEd25519(tx.source_account_ed25519)),
                    memo: tx.memo,
                    operations: tx.operations.into(),
                    footprint: None,
                });
            }
            TransactionEnvelope::Tx(envelope) => envelope.tx,
            TransactionEnvelope::TxFeeBump(envelope) => match envelope.tx.inner_tx {
                FeeBumpTransactionInnerTx::Tx(inner) => inner.tx,
            },
        };
        Some(Self {
            source: tx.source_account.account_id(),
            memo: tx.memo,
            operations: tx.operations.into(),
            footprint: match tx.ext {
                TransactionExt::V0 => None,
                TransactionExt::V1(data) => Some(data.resources.footprint),
            },
        })
    }
}

fn read_request(params: Params) -> Result<Request, String> {
    match params.xdr_format.as_deref() {
        None | Some("") | Some("base64") => {}
        Some("json") => return Err("xdrFormat json is not supported yet; use base64".into()),
        Some(other) => {
            return Err(format!(
                "expected 'base64' or 'json' for optional 'xdrFormat', got {other}"
            ))
        }
    }
    let envelope = params
        .transaction
        .as_deref()
        .and_then(Envelope::decode)
        .ok_or("Could not unmarshal transaction")?;
    let [op] = <[Operation; 1]>::try_from(envelope.operations)
        .map_err(|_| "Transaction contains more than one operation")?;
    if envelope.memo != Memo::None {
        return Err(
            "Transaction contains a memo. Soroban transactions do not support memos.".into(),
        );
    }
    let source = op
        .source_account
        .map_or(envelope.source, |source| source.account_id());
    let auth_mode = auth_mode(&op.body, params.auth_mode.as_deref())?;

    let needs_data = || {
        "To perform a SimulateTransaction for ExtendFootprintTtl or RestoreFootprint \
                operations, SorobanTransactionData must be provided"
            .to_owned()
    };
    let op = match op.body {
        OperationBody::InvokeHostFunction(op) => op,
        OperationBody::ExtendFootprintTtl(extend) => {
            let footprint = envelope.footprint.ok_or_else(needs_data)?;
            return Ok(Request::ExtendTtl {
                keys: footprint.read_only.into(),
                extend_to: extend.extend_to,
            });
        }
        OperationBody::RestoreFootprint(_) => {
            let footprint = envelope.footprint.ok_or_else(needs_data)?;
            return Ok(Request::Restore {
                keys: footprint.read_write.into(),
            });
        }
        other => {
            return Err(format!(
                "Transaction contains unsupported operation type: {}",
                go_name(other.discriminant())
            ))
        }
    };
    let auth_mode = match auth_mode {
        Mode::Enforce => AuthMode::Enforce(op.auth.to_vec()),
        Mode::Record => AuthMode::Record,
        Mode::RecordAllowNonroot => AuthMode::RecordAllowNonroot,
    };
    Ok(Request::Invoke(Box::new(Invocation {
        op,
        source,
        footprint: envelope.footprint,
        options: SimulateOptions {
            auth_mode,
            instruction_leeway: params
                .resource_config
                .map_or(0, |config| config.instruction_leeway),
            use_upgraded_auth: params.use_upgraded_auth,
        },
    })))
}

#[derive(Debug, PartialEq)]
enum Mode {
    Enforce,
    Record,
    RecordAllowNonroot,
}

/// The auth mode to simulate `body` with: the requested one, or, when none is, enforcing if the
/// operation carries auth entries and recording if not.
fn auth_mode(body: &OperationBody, requested: Option<&str>) -> Result<Mode, String> {
    let requested = match requested.unwrap_or("") {
        "" => None,
        "enforce" => Some(Mode::Enforce),
        "record" => Some(Mode::Record),
        "record_allow_nonroot" => Some(Mode::RecordAllowNonroot),
        _ => {
            return Err(
                "optional 'authMode' must be one of enforce,record,record_allow_nonroot \
                        when included"
                    .into(),
            )
        }
    };
    match body {
        OperationBody::InvokeHostFunction(op) => {
            let has_auth = !op.auth.is_empty();
            match requested {
                None if has_auth => Ok(Mode::Enforce),
                None => Ok(Mode::Record),
                Some(mode @ (Mode::Record | Mode::RecordAllowNonroot)) if has_auth => {
                    let name = if mode == Mode::Record {
                        "record"
                    } else {
                        "record_allow_nonroot"
                    };
                    Err(format!(
                        "cannot set authMode to '{name}' with an auth footprint"
                    ))
                }
                Some(mode) => Ok(mode),
            }
        }
        OperationBody::ExtendFootprintTtl(_) | OperationBody::RestoreFootprint(_) => {
            match requested {
                // Unused for these operations.
                None => Ok(Mode::Record),
                Some(_) => Err("cannot set authMode with non-InvokeHostFunction operations".into()),
            }
        }
        other => Err(format!(
            "transaction contains unsupported operation type: {}",
            go_name(other.discriminant())
        )),
    }
}

fn go_name(kind: OperationType) -> String {
    format!("OperationType{}", kind.name())
}

/// Why a simulation has no result.
enum Failure {
    /// The request or the simulation: reported in the response's `error`, as Stellar RPC does.
    InResponse(String),
    /// The RPC provider: the transaction is not to blame, so a JSON-RPC error.
    Provider(RpcError),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Failure::InResponse(error)
    }
}

fn simulate(fork: &Fork, request: Request) -> Result<Response, Failure> {
    let error = |error: Error| {
        if let Some(message) = fork.provider_message(&error) {
            return Failure::Provider(RpcError::provider(message));
        }
        Failure::InResponse(match error {
            Error::Fetch(error) => format!(
                "could not read the ledger state at ledger {}: {error}",
                fork.clock.now().sequence
            ),
            Error::Simulation(error) => format!("{error:#}"),
            other => other.to_string(),
        })
    };
    let response = match request {
        Request::Invoke(invocation) => {
            // Saves the host one remote call per key when the client already knows the footprint.
            if let Some(footprint) = &invocation.footprint {
                let _ = fork.store.prefetch_footprint(footprint);
            }
            let simulation = fork
                .simulate_with(
                    invocation.op.host_function,
                    &invocation.source,
                    &invocation.options,
                )
                .map_err(error)?;
            response(&simulation.result)
        }
        Request::ExtendTtl { keys, extend_to } => {
            let simulation = fork.simulate_extend_ttl(&keys, extend_to).map_err(error)?;
            ttl_response(
                &simulation.transaction_data,
                simulation.restore_preamble.as_ref(),
            )
        }
        Request::Restore { keys } => {
            let data = fork.simulate_restore(&keys).map_err(error)?;
            ttl_response(&data, None)
        }
    };
    response.map_err(|error| Failure::InResponse(error.to_string()))
}

/// The response to `ExtendFootprintTtl` or `RestoreFootprint`: no results, events or changes.
fn ttl_response(
    data: &SorobanTransactionData,
    restore_preamble: Option<&SorobanTransactionData>,
) -> Result<Response, parhelion_engine::xdr::Error> {
    let restore_preamble = restore_preamble
        .map(|preamble| {
            Ok::<_, parhelion_engine::xdr::Error>(RestorePreamble {
                transaction_data: b64(preamble)?,
                min_resource_fee: preamble.resource_fee.to_string(),
            })
        })
        .transpose()?;
    Ok(Response {
        transaction_data: Some(b64(data)?),
        min_resource_fee: min_resource_fee(data),
        restore_preamble,
        ..Default::default()
    })
}

/// Left out when zero, as Stellar RPC does.
fn min_resource_fee(data: &SorobanTransactionData) -> Option<String> {
    (data.resource_fee != 0).then(|| data.resource_fee.to_string())
}

fn response(
    result: &InvokeHostFunctionSimulationResult,
) -> Result<Response, parhelion_engine::xdr::Error> {
    let (error, results) = match &result.invoke_result {
        Ok(value) => {
            let auth = result.auth.iter().map(b64).collect::<Result<_, _>>()?;
            let xdr = b64(value)?;
            (None, vec![HostFunctionResult { auth, xdr }])
        }
        Err(error) => (Some(format!("HostError: {:?}", error.error)), vec![]),
    };
    let transaction_data = result.transaction_data.as_ref().map(b64).transpose()?;
    let min_resource_fee = result.transaction_data.as_ref().and_then(min_resource_fee);
    let events = result
        .diagnostic_events
        .iter()
        .map(b64)
        .collect::<Result<_, _>>()?;
    let state_changes = result
        .modified_entries
        .iter()
        .filter_map(|diff| state_change(diff).transpose())
        .collect::<Result<_, _>>()?;
    Ok(Response {
        error,
        transaction_data,
        events,
        min_resource_fee,
        results,
        state_changes,
        ..Default::default()
    })
}

/// `None` for a diff with neither side, which Stellar RPC skips.
fn state_change(
    diff: &LedgerEntryDiff,
) -> Result<Option<StateChange>, parhelion_engine::xdr::Error> {
    let (kind, entry) = match (&diff.state_before, &diff.state_after) {
        (Some(before), Some(_)) => ("updated", before),
        (Some(before), None) => ("deleted", before),
        (None, Some(after)) => ("created", after),
        (None, None) => return Ok(None),
    };
    Ok(Some(StateChange {
        kind,
        key: b64(&entry.to_key())?,
        before: diff.state_before.as_ref().map(b64).transpose()?,
        after: diff.state_after.as_ref().map(b64).transpose()?,
    }))
}

fn b64(value: &impl WriteXdr) -> Result<String, parhelion_engine::xdr::Error> {
    value.to_xdr_base64(Limits::none())
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let fork = &node.fork;
    let params = crate::params::<Params>(params)?;
    let response = read_request(params)
        .map_err(Failure::from)
        .and_then(|request| simulate(fork, request));
    let mut response = match response {
        Ok(response) => response,
        Err(Failure::Provider(error)) => return Err(error),
        Err(Failure::InResponse(error)) => Response {
            error: Some(error),
            ..Default::default()
        },
    };
    // Stellar RPC sends 0 when it fails before reading the ledger; the fork always knows it.
    response.latest_ledger = fork.clock.now().sequence;
    to_result(response)
}

#[cfg(test)]
mod tests {
    use parhelion_engine::xdr::{
        ContractDataDurability, ContractDataEntry, ContractEvent, ContractEventBody,
        ContractEventType, ContractEventV0, ContractId, DiagnosticEvent, ExtendFootprintTtlOp,
        ExtensionPoint, FeeBumpTransaction, FeeBumpTransactionEnvelope, FeeBumpTransactionExt,
        Hash, HostFunction, InvokeContractArgs, LedgerEntry, LedgerEntryData, LedgerEntryExt,
        LedgerKeyContractCode, MuxedAccount, MuxedAccountMed25519, PaymentOp, Preconditions,
        RestoreFootprintOp, ScAddress, ScErrorCode, ScErrorType, ScSymbol, ScVal, SequenceNumber,
        SorobanAuthorizationEntry, SorobanAuthorizedFunction, SorobanAuthorizedInvocation,
        SorobanCredentials, SorobanResources, SorobanTransactionData, SorobanTransactionDataExt,
        Transaction, TransactionV1Envelope, Uint256, VecM,
    };
    use parhelion_engine::HostError;
    use serde_json::json;

    use super::*;

    impl Request {
        fn invocation(self) -> Invocation {
            match self {
                Request::Invoke(invocation) => *invocation,
                other => panic!("not an invocation: {other:?}"),
            }
        }
    }

    fn account(byte: u8) -> AccountId {
        AccountId(PublicKey::PublicKeyTypeEd25519(Uint256([byte; 32])))
    }

    fn contract() -> ScAddress {
        ScAddress::Contract(ContractId(Hash([7; 32])))
    }

    fn host_function() -> HostFunction {
        HostFunction::InvokeContract(InvokeContractArgs {
            contract_address: contract(),
            function_name: ScSymbol("decimals".try_into().unwrap()),
            args: VecM::default(),
        })
    }

    fn auth_entry() -> SorobanAuthorizationEntry {
        SorobanAuthorizationEntry {
            credentials: SorobanCredentials::SourceAccount,
            root_invocation: SorobanAuthorizedInvocation {
                function: SorobanAuthorizedFunction::ContractFn(InvokeContractArgs {
                    contract_address: contract(),
                    function_name: ScSymbol("decimals".try_into().unwrap()),
                    args: VecM::default(),
                }),
                sub_invocations: VecM::default(),
            },
        }
    }

    fn invoke(auth: Vec<SorobanAuthorizationEntry>) -> OperationBody {
        OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function: host_function(),
            auth: auth.try_into().unwrap(),
        })
    }

    fn operation(body: OperationBody) -> Operation {
        Operation {
            source_account: None,
            body,
        }
    }

    fn footprint() -> LedgerFootprint {
        LedgerFootprint {
            read_only: VecM::default(),
            read_write: VecM::default(),
        }
    }

    fn soroban_data() -> SorobanTransactionData {
        SorobanTransactionData {
            ext: SorobanTransactionDataExt::V0,
            resources: SorobanResources {
                footprint: footprint(),
                instructions: 1,
                disk_read_bytes: 0,
                write_bytes: 0,
            },
            resource_fee: 100,
        }
    }

    fn transaction(operations: Vec<Operation>) -> Transaction {
        Transaction {
            source_account: MuxedAccount::Ed25519(Uint256([1; 32])),
            fee: 100,
            seq_num: SequenceNumber(1),
            cond: Preconditions::None,
            memo: Memo::None,
            operations: operations.try_into().unwrap(),
            ext: TransactionExt::V0,
        }
    }

    fn envelope(tx: Transaction) -> String {
        b64(&TransactionEnvelope::Tx(TransactionV1Envelope {
            tx,
            signatures: VecM::default(),
        }))
        .unwrap()
    }

    fn params(transaction: String) -> Params {
        Params {
            transaction: Some(transaction),
            ..Default::default()
        }
    }

    fn read(tx: Transaction) -> Result<Request, String> {
        read_request(params(envelope(tx)))
    }

    #[test]
    fn reads_an_invocation_with_recording_auth_by_default() {
        let request = read(transaction(vec![operation(invoke(vec![]))]))
            .unwrap()
            .invocation();

        assert_eq!(request.op.host_function, host_function());
        assert_eq!(request.source, account(1));
        assert_eq!(request.footprint, None);
        assert_eq!(request.options, SimulateOptions::default());
    }

    #[test]
    fn auth_entries_mean_enforcing_by_default() {
        let request = read(transaction(vec![operation(invoke(vec![auth_entry()]))]))
            .unwrap()
            .invocation();
        assert_eq!(
            request.options.auth_mode,
            AuthMode::Enforce(vec![auth_entry()])
        );
    }

    #[test]
    fn enforce_without_entries_and_record_allow_nonroot_are_honoured() {
        let tx = || envelope(transaction(vec![operation(invoke(vec![]))]));
        for (mode, expected) in [
            ("enforce", AuthMode::Enforce(vec![])),
            ("record", AuthMode::Record),
            ("record_allow_nonroot", AuthMode::RecordAllowNonroot),
        ] {
            let request = read_request(Params {
                auth_mode: Some(mode.into()),
                ..params(tx())
            })
            .unwrap()
            .invocation();
            assert_eq!(request.options.auth_mode, expected, "{mode}");
        }
    }

    #[test]
    fn recording_is_refused_when_the_operation_has_auth_entries() {
        let error = read_request(Params {
            auth_mode: Some("record".into()),
            ..params(envelope(transaction(vec![operation(invoke(vec![
                auth_entry(),
            ]))])))
        })
        .unwrap_err();
        assert_eq!(
            error,
            "cannot set authMode to 'record' with an auth footprint"
        );
    }

    #[test]
    fn an_unknown_auth_mode_is_refused() {
        let error = read_request(Params {
            auth_mode: Some("sometimes".into()),
            ..params(envelope(transaction(vec![operation(invoke(vec![]))])))
        })
        .unwrap_err();
        assert_eq!(
            error,
            "optional 'authMode' must be one of enforce,record,record_allow_nonroot when included"
        );
    }

    #[test]
    fn options_carry_the_leeway_and_the_upgraded_auth_flag() {
        let request = read_request(Params {
            resource_config: Some(ResourceConfig {
                instruction_leeway: 5000,
            }),
            use_upgraded_auth: true,
            ..params(envelope(transaction(vec![operation(invoke(vec![]))])))
        })
        .unwrap()
        .invocation();
        assert_eq!(request.options.instruction_leeway, 5000);
        assert!(request.options.use_upgraded_auth);
    }

    #[test]
    fn the_operation_source_wins_over_the_transaction_source_and_muxing_is_dropped() {
        let mut op = operation(invoke(vec![]));
        op.source_account = Some(MuxedAccount::MuxedEd25519(MuxedAccountMed25519 {
            id: 9,
            ed25519: Uint256([2; 32]),
        }));

        let request = read(transaction(vec![op])).unwrap().invocation();

        assert_eq!(request.source, account(2));
    }

    #[test]
    fn a_fee_bump_is_read_through_its_inner_transaction() {
        let mut inner = transaction(vec![operation(invoke(vec![]))]);
        inner.ext = TransactionExt::V1(soroban_data());
        let envelope = TransactionEnvelope::TxFeeBump(FeeBumpTransactionEnvelope {
            tx: FeeBumpTransaction {
                fee_source: MuxedAccount::Ed25519(Uint256([3; 32])),
                fee: 200,
                inner_tx: FeeBumpTransactionInnerTx::Tx(TransactionV1Envelope {
                    tx: inner,
                    signatures: VecM::default(),
                }),
                ext: FeeBumpTransactionExt::V0,
            },
            signatures: VecM::default(),
        });

        let request = read_request(params(b64(&envelope).unwrap()))
            .unwrap()
            .invocation();

        assert_eq!(request.source, account(1));
        assert_eq!(request.footprint, Some(footprint()));
    }

    #[test]
    fn invalid_or_missing_transactions_cannot_be_unmarshalled() {
        for params in [
            params("not base64".into()),
            params("AAAA".into()),
            Params::default(),
        ] {
            assert_eq!(
                read_request(params).unwrap_err(),
                "Could not unmarshal transaction"
            );
        }
    }

    #[test]
    fn exactly_one_operation_is_accepted() {
        for count in [0, 2] {
            let ops = (0..count).map(|_| operation(invoke(vec![]))).collect();
            assert_eq!(
                read(transaction(ops)).unwrap_err(),
                "Transaction contains more than one operation"
            );
        }
    }

    #[test]
    fn a_memo_is_refused() {
        let mut tx = transaction(vec![operation(invoke(vec![]))]);
        tx.memo = Memo::Id(1);
        assert_eq!(
            read(tx).unwrap_err(),
            "Transaction contains a memo. Soroban transactions do not support memos."
        );
    }

    #[test]
    fn a_classic_operation_is_refused_with_its_type() {
        let payment = OperationBody::Payment(PaymentOp {
            destination: MuxedAccount::Ed25519(Uint256([2; 32])),
            asset: parhelion_engine::xdr::Asset::Native,
            amount: 1,
        });
        assert_eq!(
            read(transaction(vec![operation(payment)])).unwrap_err(),
            "transaction contains unsupported operation type: OperationTypePayment"
        );
    }

    #[test]
    fn extend_needs_soroban_data() {
        let extend = || {
            operation(OperationBody::ExtendFootprintTtl(ExtendFootprintTtlOp {
                ext: ExtensionPoint::V0,
                extend_to: 100,
            }))
        };
        assert!(read(transaction(vec![extend()]))
            .unwrap_err()
            .contains("SorobanTransactionData must be provided"));

        let mut tx = transaction(vec![extend()]);
        tx.ext = TransactionExt::V1(soroban_data());
        let with_auth_mode = read_request(Params {
            auth_mode: Some("record".into()),
            ..params(envelope(tx))
        });
        assert_eq!(
            with_auth_mode.unwrap_err(),
            "cannot set authMode with non-InvokeHostFunction operations"
        );
    }

    fn ttl_transaction(body: OperationBody) -> Transaction {
        let mut data = soroban_data();
        data.resources.footprint = LedgerFootprint {
            read_only: vec![data_entry(1).to_key()].try_into().unwrap(),
            read_write: vec![code_key()].try_into().unwrap(),
        };
        let mut tx = transaction(vec![operation(body)]);
        tx.ext = TransactionExt::V1(data);
        tx
    }

    fn code_key() -> LedgerKey {
        LedgerKey::ContractCode(LedgerKeyContractCode {
            hash: Hash([9; 32]),
        })
    }

    #[test]
    fn extend_takes_the_read_only_keys_and_restore_the_read_write_ones() {
        let extend = OperationBody::ExtendFootprintTtl(ExtendFootprintTtlOp {
            ext: ExtensionPoint::V0,
            extend_to: 100,
        });
        let restore = OperationBody::RestoreFootprint(RestoreFootprintOp {
            ext: ExtensionPoint::V0,
        });

        assert_eq!(
            read(ttl_transaction(extend)).unwrap(),
            Request::ExtendTtl {
                keys: vec![data_entry(1).to_key()],
                extend_to: 100,
            }
        );
        assert_eq!(
            read(ttl_transaction(restore)).unwrap(),
            Request::Restore {
                keys: vec![code_key()],
            }
        );
    }

    #[test]
    fn a_ttl_response_has_transaction_data_and_maybe_a_restore_preamble() {
        let mut preamble = soroban_data();
        preamble.resource_fee = 0;

        let with = to_result(ttl_response(&soroban_data(), Some(&preamble)).unwrap()).unwrap();
        let without = to_result(ttl_response(&soroban_data(), None).unwrap()).unwrap();

        assert_eq!(
            with,
            json!({
                "transactionData": b64(&soroban_data()).unwrap(),
                "minResourceFee": "100",
                "restorePreamble": {
                    "transactionData": b64(&preamble).unwrap(),
                    "minResourceFee": "0",
                },
                "latestLedger": 0,
            })
        );
        assert_eq!(
            without,
            json!({
                "transactionData": b64(&soroban_data()).unwrap(),
                "minResourceFee": "100",
                "latestLedger": 0,
            })
        );
    }

    #[test]
    fn json_format_is_refused() {
        let error = read_request(Params {
            xdr_format: Some("json".into()),
            ..params(envelope(transaction(vec![operation(invoke(vec![]))])))
        })
        .unwrap_err();
        assert!(error.contains("json"), "{error}");
    }

    fn data_entry(value: u32) -> LedgerEntry {
        LedgerEntry {
            last_modified_ledger_seq: 1,
            data: LedgerEntryData::ContractData(ContractDataEntry {
                ext: ExtensionPoint::V0,
                contract: contract(),
                key: ScVal::U32(1),
                durability: ContractDataDurability::Persistent,
                val: ScVal::U32(value),
            }),
            ext: LedgerEntryExt::V0,
        }
    }

    fn event() -> DiagnosticEvent {
        DiagnosticEvent {
            in_successful_contract_call: true,
            event: ContractEvent {
                ext: ExtensionPoint::V0,
                contract_id: None,
                type_: ContractEventType::Diagnostic,
                body: ContractEventBody::V0(ContractEventV0 {
                    topics: VecM::default(),
                    data: ScVal::Void,
                }),
            },
        }
    }

    fn simulation(invoke_result: Result<ScVal, HostError>) -> InvokeHostFunctionSimulationResult {
        let ok = invoke_result.is_ok();
        InvokeHostFunctionSimulationResult {
            invoke_result,
            auth: if ok { vec![auth_entry()] } else { vec![] },
            contract_events: vec![],
            diagnostic_events: vec![event()],
            transaction_data: ok.then(soroban_data),
            simulated_instructions: 1,
            simulated_memory: 1,
            modified_entries: if ok {
                vec![
                    LedgerEntryDiff {
                        state_before: None,
                        state_after: Some(data_entry(1)),
                    },
                    LedgerEntryDiff {
                        state_before: Some(data_entry(1)),
                        state_after: Some(data_entry(2)),
                    },
                    LedgerEntryDiff {
                        state_before: Some(data_entry(2)),
                        state_after: None,
                    },
                    LedgerEntryDiff {
                        state_before: None,
                        state_after: None,
                    },
                ]
            } else {
                vec![]
            },
        }
    }

    #[test]
    fn a_success_has_every_field_of_the_official_schema() {
        let value = to_result(response(&simulation(Ok(ScVal::U32(7)))).unwrap()).unwrap();

        let key = b64(&data_entry(1).to_key()).unwrap();
        let entry = |value| json!(b64(&data_entry(value)).unwrap());
        assert_eq!(
            value,
            json!({
                "transactionData": b64(&soroban_data()).unwrap(),
                "events": [b64(&event()).unwrap()],
                "minResourceFee": "100",
                "results": [{
                    "auth": [b64(&auth_entry()).unwrap()],
                    "xdr": b64(&ScVal::U32(7)).unwrap(),
                }],
                "stateChanges": [
                    {"type": "created", "key": key, "before": null, "after": entry(1)},
                    {"type": "updated", "key": key, "before": entry(1), "after": entry(2)},
                    {"type": "deleted", "key": key, "before": entry(2), "after": null},
                ],
                "latestLedger": 0,
            })
        );
        assert!(value.get("restorePreamble").is_none());
    }

    #[test]
    fn a_failure_carries_the_host_error_and_the_events_but_no_results() {
        let error = HostError::from((ScErrorType::Storage, ScErrorCode::MissingValue));

        let value = to_result(response(&simulation(Err(error))).unwrap()).unwrap();

        assert_eq!(
            value,
            json!({
                "error": "HostError: Error(Storage, MissingValue)",
                "events": [b64(&event()).unwrap()],
                "latestLedger": 0,
            })
        );
    }
}
