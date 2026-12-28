//! A whole transaction, the way stellar-core handles one around its Soroban operation.
//!
//! The host runs the operation and knows nothing of the transaction around it. On the network
//! the validator does the rest, and so does this module: it checks the envelope, the sequence
//! number, the fee and the signatures, charges the fee, bumps the sequence number, and records a
//! `TransactionResult` and `TransactionMeta` that clients decode.
//!
//! The fork keeps the network's rules with two simplifications: the declared fee is charged in
//! full, with no refund of unused resources, and only signatures by ed25519 keys and hash(x)
//! signers count.

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use parhelion_state::store::Entry;
use sha2::{Digest, Sha256};
use soroban_env_host_curr::xdr::{ScErrorCode, ScErrorType};

use crate::clock::Ledger;
use crate::execute::{EntryChange, Failure};
use crate::ledger::BASE_FEE;
use crate::xdr::{
    AccountEntry, AccountEntryExt, AccountEntryExtensionV1Ext, AccountEntryExtensionV2Ext,
    AccountId, DecoratedSignature, ExtensionPoint, Hash, InvokeHostFunctionResult,
    InvokeHostFunctionSuccessPreImage, LedgerEntry, LedgerEntryChange, LedgerEntryData,
    LedgerEntryExt, LedgerKey, LedgerKeyAccount, LedgerKeyTtl, Limits, Operation, OperationBody,
    OperationMetaV2, OperationResult, OperationResultTr, Preconditions, PublicKey, SignerKey,
    SorobanTransactionData, SorobanTransactionMetaExt, SorobanTransactionMetaV2, Transaction,
    TransactionEnvelope, TransactionExt, TransactionMeta, TransactionMetaV4, TransactionResult,
    TransactionResultExt, TransactionResultResult, TransactionSignaturePayload,
    TransactionSignaturePayloadTaggedTransaction, TtlEntry, WriteXdr,
};
use crate::{Error, Fork, Result};

/// What became of a submitted transaction.
#[derive(Debug)]
pub enum Outcome {
    /// Refused before reaching a ledger, with the result code a validator gives. Nothing changed:
    /// no fee, no sequence number, no new ledger.
    Rejected(TransactionResult),
    /// Included in a new ledger. The fee is charged and the sequence number bumped even if the
    /// operation failed.
    Applied(Box<Applied>),
}

#[derive(Debug)]
pub struct Applied {
    /// The ledger the transaction closed.
    pub ledger: Ledger,
    pub result: TransactionResult,
    pub meta: TransactionMeta,
}

impl Applied {
    pub fn succeeded(&self) -> bool {
        matches!(self.result.result, TransactionResultResult::TxSuccess(_))
    }
}

/// Signature weight an operation needs, as an index into an account's thresholds.
#[derive(Clone, Copy)]
enum Threshold {
    Low = 1,
    Medium = 2,
}

impl Fork {
    /// The hash clients look the transaction up by. It covers the fork's network ID, so the
    /// same transaction has another hash, and another valid signature, than on mainnet.
    pub fn transaction_hash(&self, envelope: &TransactionEnvelope) -> Result<[u8; 32]> {
        let tagged_transaction = match envelope {
            TransactionEnvelope::Tx(envelope) => {
                TransactionSignaturePayloadTaggedTransaction::Tx(envelope.tx.clone())
            }
            TransactionEnvelope::TxFeeBump(envelope) => {
                TransactionSignaturePayloadTaggedTransaction::TxFeeBump(envelope.tx.clone())
            }
            TransactionEnvelope::TxV0(_) => return Err(unsupported_v0()),
        };
        let payload = TransactionSignaturePayload {
            network_id: Hash(self.ledger.network_id),
            tagged_transaction,
        };
        Ok(Sha256::digest(payload.to_xdr(Limits::none())?).into())
    }

    /// Checks `envelope` as a validator would and, if it is valid, applies it in a new ledger.
    ///
    /// A classic operation, a fee bump or an unsupported precondition is an error rather than a
    /// rejection: the network would accept it, the fork cannot run it.
    pub fn submit(&self, envelope: &TransactionEnvelope) -> Result<Outcome> {
        let (transaction, signatures) = match envelope {
            TransactionEnvelope::Tx(envelope) => (&envelope.tx, envelope.signatures.as_slice()),
            TransactionEnvelope::TxFeeBump(_) => {
                return Err(Error::Unsupported(
                    "fee bump transactions are not supported; submit the inner transaction \
                     signed on its own"
                        .into(),
                ))
            }
            TransactionEnvelope::TxV0(_) => return Err(unsupported_v0()),
        };
        let hash = self.transaction_hash(envelope)?;
        let rejected = |result| Ok(Outcome::Rejected(transaction_result(transaction, result)));

        for operation in transaction.operations.iter() {
            check_supported(&operation.body)?;
        }
        let operation = match transaction.operations.as_slice() {
            [] => return rejected(TransactionResultResult::TxMissingOperation),
            [operation] => operation,
            _ => return rejected(TransactionResultResult::TxMalformed),
        };
        let TransactionExt::V1(data) = &transaction.ext else {
            return rejected(TransactionResultResult::TxMalformed);
        };
        if data.resource_fee < 0 {
            return rejected(TransactionResultResult::TxMalformed);
        }
        let now = self.clock.now();
        if let Some(result) = check_preconditions(&transaction.cond, now)? {
            return rejected(result);
        }
        if i64::from(transaction.fee) < data.resource_fee.saturating_add(BASE_FEE.into()) {
            return rejected(TransactionResultResult::TxInsufficientFee);
        }

        let source_id = transaction.source_account.clone().account_id();
        let Some(source) = self.account(&source_id)? else {
            return rejected(TransactionResultResult::TxNoAccount);
        };
        if transaction.seq_num.0 != source.seq_num.0.saturating_add(1) {
            return rejected(TransactionResultResult::TxBadSeq);
        }
        let mut signers = Signers::new(signatures, hash);
        if !signers.authorize(&source, Threshold::Low) {
            return rejected(TransactionResultResult::TxBadAuth);
        }
        let operation_source_id = operation
            .source_account
            .clone()
            .map_or(source_id.clone(), |account| account.account_id());
        let operation_source = if operation_source_id == source_id {
            source.clone()
        } else {
            match self.account(&operation_source_id)? {
                Some(account) => account,
                None => {
                    return rejected(TransactionResultResult::TxFailed(
                        vec![OperationResult::OpNoAccount].try_into()?,
                    ))
                }
            }
        };
        if !signers.authorize(&operation_source, threshold(&operation.body)) {
            return rejected(TransactionResultResult::TxFailed(
                vec![OperationResult::OpBadAuth].try_into()?,
            ));
        }
        if !signers.all_used() {
            return rejected(TransactionResultResult::TxBadAuthExtra);
        }
        let base_reserve = i64::from(self.ledger.base_reserve);
        if available_balance(&source, base_reserve) < i64::from(transaction.fee) {
            return rejected(TransactionResultResult::TxInsufficientBalance);
        }

        self.apply(
            transaction,
            operation,
            data,
            source,
            &operation_source_id,
            hash,
        )
    }

    fn apply(
        &self,
        transaction: &Transaction,
        operation: &Operation,
        data: &SorobanTransactionData,
        source: AccountEntry,
        operation_source: &AccountId,
        hash: [u8; 32],
    ) -> Result<Outcome> {
        let OperationBody::InvokeHostFunction(invoke) = &operation.body else {
            return Err(Error::Unsupported(format!(
                "applying {} is not supported yet",
                operation.body.name()
            )));
        };
        // Loaded before anything is written, so a remote failure leaves the fork untouched.
        self.store.prefetch_footprint(&data.resources.footprint)?;

        let key = account_key(&source.account_id);
        let original = self.store.entries(std::slice::from_ref(&key))?.remove(0);
        let Some((entry, _)) = &original else {
            return Err(Error::Execution(anyhow::anyhow!(
                "the source account vanished"
            )));
        };
        let ledger = self.clock.close_ledger()?;
        let mut charged = source.clone();
        charged.balance -= i64::from(transaction.fee);
        let mut bumped = charged.clone();
        bumped.seq_num = transaction.seq_num.clone();
        if let Some(v3) = extension_v3(&mut bumped) {
            v3.seq_ledger = ledger.sequence;
            v3.seq_time = ledger.timestamp.into();
        }
        let charged = with_account(entry, charged, ledger.sequence);
        let bumped = with_account(entry, bumped, ledger.sequence);
        self.store
            .write_local(key.clone(), Some((bumped.clone(), None)));

        let execution = match self.execute(
            &invoke.host_function,
            data,
            &invoke.auth,
            operation_source,
            hash,
        ) {
            Ok(execution) => execution,
            Err(error) => {
                self.store.write_local(key, original);
                return Err(error);
            }
        };

        let (operation_result, operations, return_value) = match &execution.result {
            Ok(value) => {
                let preimage = InvokeHostFunctionSuccessPreImage {
                    return_value: value.clone(),
                    events: execution.contract_events.clone().try_into()?,
                };
                let digest = Sha256::digest(preimage.to_xdr(Limits::none())?);
                let operation = OperationMetaV2 {
                    ext: ExtensionPoint::V0,
                    changes: meta_changes(&execution.changes, ledger.sequence)?.try_into()?,
                    events: execution.contract_events.clone().try_into()?,
                };
                (
                    InvokeHostFunctionResult::Success(Hash(digest.into())),
                    vec![operation],
                    Some(value.clone()),
                )
            }
            Err(failure) => (invoke_failure(failure), Vec::new(), None),
        };
        let results = vec![OperationResult::OpInner(
            OperationResultTr::InvokeHostFunction(operation_result),
        )]
        .try_into()?;
        let result = transaction_result(
            transaction,
            if execution.result.is_ok() {
                TransactionResultResult::TxSuccess(results)
            } else {
                TransactionResultResult::TxFailed(results)
            },
        );
        let meta = TransactionMeta::V4(TransactionMetaV4 {
            ext: ExtensionPoint::V0,
            tx_changes_before: vec![
                LedgerEntryChange::State(charged),
                LedgerEntryChange::Updated(bumped),
            ]
            .try_into()?,
            operations: operations.try_into()?,
            tx_changes_after: Default::default(),
            soroban_meta: Some(SorobanTransactionMetaV2 {
                ext: SorobanTransactionMetaExt::V0,
                return_value,
            }),
            events: Default::default(),
            diagnostic_events: execution.diagnostic_events.try_into()?,
        });
        Ok(Outcome::Applied(Box::new(Applied {
            ledger,
            result,
            meta,
        })))
    }

    fn account(&self, id: &AccountId) -> Result<Option<AccountEntry>> {
        let entry = self.store.entries(&[account_key(id)])?.remove(0);
        Ok(entry.and_then(|(entry, _)| match entry.data {
            LedgerEntryData::Account(account) => Some(account),
            _ => None,
        }))
    }
}

fn check_supported(body: &OperationBody) -> Result<()> {
    match body {
        OperationBody::InvokeHostFunction(_)
        | OperationBody::ExtendFootprintTtl(_)
        | OperationBody::RestoreFootprint(_) => Ok(()),
        other => Err(Error::Unsupported(format!(
            "{} is a classic operation, and classic operations are out of scope: Parhelion runs \
             Soroban transactions only, with one InvokeHostFunction, ExtendFootprintTtl or \
             RestoreFootprint operation",
            other.name()
        ))),
    }
}

fn threshold(body: &OperationBody) -> Threshold {
    match body {
        OperationBody::InvokeHostFunction(_) => Threshold::Medium,
        _ => Threshold::Low,
    }
}

/// Time bounds are checked against the current ledger's close time, ledger bounds against the
/// ledger the transaction would close.
fn check_preconditions(
    cond: &Preconditions,
    now: Ledger,
) -> Result<Option<TransactionResultResult>> {
    let (time, ledgers) = match cond {
        Preconditions::None => (None, None),
        Preconditions::Time(time) => (Some(time), None),
        Preconditions::V2(v2) => {
            if v2.min_seq_num.is_some()
                || v2.min_seq_age.0 != 0
                || v2.min_seq_ledger_gap != 0
                || !v2.extra_signers.is_empty()
            {
                return Err(Error::Unsupported(
                    "the minSeqNum, minSeqAge, minSeqLedgerGap and extraSigners preconditions \
                     are not supported"
                        .into(),
                ));
            }
            (v2.time_bounds.as_ref(), v2.ledger_bounds.as_ref())
        }
    };
    if let Some(time) = time {
        if time.min_time.0 > now.timestamp {
            return Ok(Some(TransactionResultResult::TxTooEarly));
        }
        if time.max_time.0 != 0 && time.max_time.0 < now.timestamp {
            return Ok(Some(TransactionResultResult::TxTooLate));
        }
    }
    if let Some(ledgers) = ledgers {
        let next = now.sequence.saturating_add(1);
        if ledgers.min_ledger > next {
            return Ok(Some(TransactionResultResult::TxTooEarly));
        }
        if ledgers.max_ledger != 0 && ledgers.max_ledger <= next {
            return Ok(Some(TransactionResultResult::TxTooLate));
        }
    }
    Ok(None)
}

/// The envelope's signatures, and which of them some signer has used.
struct Signers<'a> {
    signatures: &'a [DecoratedSignature],
    used: Vec<bool>,
    hash: [u8; 32],
}

impl<'a> Signers<'a> {
    fn new(signatures: &'a [DecoratedSignature], hash: [u8; 32]) -> Self {
        Self {
            signatures,
            used: vec![false; signatures.len()],
            hash,
        }
    }

    /// Whether the signatures carry enough of `account`'s signer weight for `threshold`.
    fn authorize(&mut self, account: &AccountEntry, threshold: Threshold) -> bool {
        let PublicKey::PublicKeyTypeEd25519(master) = &account.account_id.0;
        let thresholds = account.thresholds.0;
        let signers = std::iter::once((SignerKey::Ed25519(master.clone()), thresholds[0].into()))
            .chain(
                account
                    .signers
                    .iter()
                    .map(|signer| (signer.key.clone(), signer.weight)),
            )
            .filter(|(_, weight)| *weight > 0);
        let mut weight = 0u32;
        let mut signed = false;
        for (key, signer_weight) in signers {
            if let Some(index) = self.signed_by(&key) {
                self.used[index] = true;
                weight = weight.saturating_add(signer_weight);
                signed = true;
            }
        }
        signed && weight >= u32::from(thresholds[threshold as usize])
    }

    /// The first signature by `key`. The hint, the key's last four bytes, picks candidates.
    fn signed_by(&self, key: &SignerKey) -> Option<usize> {
        self.signatures.iter().position(|signature| {
            let given = signature.signature.as_slice();
            match key {
                SignerKey::Ed25519(key) => {
                    signature.hint.0 == key.0[28..]
                        && VerifyingKey::from_bytes(&key.0).is_ok_and(|key| {
                            Signature::from_slice(given)
                                .is_ok_and(|given| key.verify(&self.hash, &given).is_ok())
                        })
                }
                SignerKey::HashX(x) => {
                    signature.hint.0 == x.0[28..] && <[u8; 32]>::from(Sha256::digest(given)) == x.0
                }
                SignerKey::PreAuthTx(_) | SignerKey::Ed25519SignedPayload(_) => false,
            }
        })
    }

    fn all_used(&self) -> bool {
        self.used.iter().all(|used| *used)
    }
}

/// Balance above the reserve and the selling liabilities.
fn available_balance(account: &AccountEntry, base_reserve: i64) -> i64 {
    let (selling, sponsoring, sponsored) = match &account.ext {
        AccountEntryExt::V0 => (0, 0, 0),
        AccountEntryExt::V1(v1) => match &v1.ext {
            AccountEntryExtensionV1Ext::V0 => (v1.liabilities.selling, 0, 0),
            AccountEntryExtensionV1Ext::V2(v2) => (
                v1.liabilities.selling,
                i64::from(v2.num_sponsoring),
                i64::from(v2.num_sponsored),
            ),
        },
    };
    let entries = 2 + i64::from(account.num_sub_entries) + sponsoring - sponsored;
    account.balance - entries * base_reserve - selling
}

fn extension_v3(account: &mut AccountEntry) -> Option<&mut crate::xdr::AccountEntryExtensionV3> {
    let AccountEntryExt::V1(v1) = &mut account.ext else {
        return None;
    };
    let AccountEntryExtensionV1Ext::V2(v2) = &mut v1.ext else {
        return None;
    };
    match &mut v2.ext {
        AccountEntryExtensionV2Ext::V3(v3) => Some(v3),
        AccountEntryExtensionV2Ext::V0 => None,
    }
}

fn invoke_failure(failure: &Failure) -> InvokeHostFunctionResult {
    match failure {
        Failure::EntryArchived(_) => InvokeHostFunctionResult::EntryArchived,
        Failure::Host(error)
            if error.error.is_type(ScErrorType::Budget)
                && error.error.is_code(ScErrorCode::ExceededLimit) =>
        {
            InvokeHostFunctionResult::ResourceLimitExceeded
        }
        Failure::Host(_) => InvokeHostFunctionResult::Trapped,
    }
}

/// The declared fee is what a rejection reports and what an applied transaction is charged.
fn transaction_result(
    transaction: &Transaction,
    result: TransactionResultResult,
) -> TransactionResult {
    TransactionResult {
        fee_charged: transaction.fee.into(),
        result,
        ext: TransactionResultExt::V0,
    }
}

/// Meta for what the operation changed: the state before and the value after, with the TTL of
/// a Soroban entry as an entry of its own.
fn meta_changes(changes: &[EntryChange], ledger: u32) -> Result<Vec<LedgerEntryChange>> {
    let mut meta = Vec::new();
    for change in changes {
        let ttl_key = ttl_key(&change.key)?;
        // A state keeps the ledger it was last modified in; a new value gets the current one.
        let ttl_state = |(entry, live_until): &Entry| {
            live_until
                .map(|live_until| ttl_entry(&ttl_key, live_until, entry.last_modified_ledger_seq))
        };
        let ttl_new = |(_, live_until): &Entry| {
            live_until.map(|live_until| ttl_entry(&ttl_key, live_until, ledger))
        };
        let before = change.before.as_ref();
        let after = change.after.as_ref();
        if change.restored {
            if let Some(before) = before {
                meta.push(LedgerEntryChange::Restored(before.0.clone()));
                meta.extend(after.and_then(ttl_new).map(LedgerEntryChange::Restored));
            }
        }
        match (before, after) {
            (None, Some(after)) => {
                meta.push(LedgerEntryChange::Created(after.0.clone()));
                meta.extend(ttl_new(after).map(LedgerEntryChange::Created));
            }
            (Some(before), Some(after)) => {
                if before.0 != after.0 {
                    if !change.restored {
                        meta.push(LedgerEntryChange::State(before.0.clone()));
                    }
                    meta.push(LedgerEntryChange::Updated(after.0.clone()));
                }
                if before.1 != after.1 && !change.restored {
                    meta.extend(ttl_state(before).map(LedgerEntryChange::State));
                    meta.extend(ttl_new(after).map(LedgerEntryChange::Updated));
                }
            }
            (Some(before), None) => {
                if !change.restored {
                    meta.push(LedgerEntryChange::State(before.0.clone()));
                }
                meta.push(LedgerEntryChange::Removed(change.key.clone()));
                if let Some(state) = ttl_state(before) {
                    if !change.restored {
                        meta.push(LedgerEntryChange::State(state));
                    }
                    meta.push(LedgerEntryChange::Removed(LedgerKey::Ttl(LedgerKeyTtl {
                        key_hash: ttl_key.clone(),
                    })));
                }
            }
            (None, None) => {}
        }
    }
    Ok(meta)
}

/// A TTL entry is keyed by the hash of the entry it belongs to.
fn ttl_key(key: &LedgerKey) -> Result<Hash> {
    Ok(Hash(Sha256::digest(key.to_xdr(Limits::none())?).into()))
}

fn ttl_entry(key_hash: &Hash, live_until: u32, ledger: u32) -> LedgerEntry {
    LedgerEntry {
        last_modified_ledger_seq: ledger,
        data: LedgerEntryData::Ttl(TtlEntry {
            key_hash: key_hash.clone(),
            live_until_ledger_seq: live_until,
        }),
        ext: LedgerEntryExt::V0,
    }
}

fn account_key(id: &AccountId) -> LedgerKey {
    LedgerKey::Account(LedgerKeyAccount {
        account_id: id.clone(),
    })
}

fn with_account(entry: &LedgerEntry, account: AccountEntry, ledger: u32) -> LedgerEntry {
    LedgerEntry {
        last_modified_ledger_seq: ledger,
        data: LedgerEntryData::Account(account),
        ext: entry.ext.clone(),
    }
}

fn unsupported_v0() -> Error {
    Error::Unsupported(
        "version 0 transaction envelopes are not supported; Soroban transactions use version 1"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::Signer;

    use super::*;
    use crate::fork::MAINNET_PASSPHRASE;
    use crate::test_fork::{
        account_entry, account_id, balance, deploy_ledger_contract, native_asset, signing_key,
        transfer, ALICE, BALANCE, BOB, LEDGER,
    };
    use crate::xdr::{
        FeeBumpTransaction, FeeBumpTransactionEnvelope, FeeBumpTransactionExt,
        FeeBumpTransactionInnerTx, HostFunction, InvokeHostFunctionOp, Memo, MuxedAccount,
        PaymentOp, ReadXdr, ScAddress, ScVal, SequenceNumber, SignatureHint, TimeBounds, TimePoint,
        TransactionV1Envelope, Uint256,
    };

    /// Alice's transfer to Bob as a client builds it.
    fn transfer_transaction(fork: &Fork, contract: &ScAddress, amount: i64) -> Transaction {
        invoke_transaction(fork, transfer(contract, amount))
    }

    /// A call from Alice as a client builds it: simulated, at Alice's next sequence number, with
    /// the simulated resource fee plus the base fee.
    fn invoke_transaction(fork: &Fork, host_function: HostFunction) -> Transaction {
        let simulation = fork
            .simulate(host_function.clone(), &account_id(ALICE))
            .unwrap();
        let data = simulation.transaction_data().unwrap().clone();
        Transaction {
            source_account: MuxedAccount::from(account_id(ALICE)),
            fee: u32::try_from(data.resource_fee).unwrap() + BASE_FEE,
            seq_num: SequenceNumber(account_entry(fork, ALICE).seq_num.0 + 1),
            cond: Preconditions::None,
            memo: Memo::None,
            operations: vec![Operation {
                source_account: None,
                body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
                    host_function,
                    auth: simulation.result.auth.try_into().unwrap(),
                }),
            }]
            .try_into()
            .unwrap(),
            ext: TransactionExt::V1(data),
        }
    }

    /// `transaction` signed by the accounts `signers` for the network `network_id`.
    fn sign(transaction: Transaction, signers: &[u8], network_id: [u8; 32]) -> TransactionEnvelope {
        let payload = TransactionSignaturePayload {
            network_id: Hash(network_id),
            tagged_transaction: TransactionSignaturePayloadTaggedTransaction::Tx(
                transaction.clone(),
            ),
        };
        let hash: [u8; 32] = Sha256::digest(payload.to_xdr(Limits::none()).unwrap()).into();
        let signatures = signers
            .iter()
            .map(|signer| {
                let key = signing_key(*signer);
                DecoratedSignature {
                    hint: SignatureHint(key.verifying_key().to_bytes()[28..].try_into().unwrap()),
                    signature: key.sign(&hash).to_bytes().to_vec().try_into().unwrap(),
                }
            })
            .collect::<Vec<_>>();
        TransactionEnvelope::Tx(TransactionV1Envelope {
            tx: transaction,
            signatures: signatures.try_into().unwrap(),
        })
    }

    fn signed_by_alice(fork: &Fork, transaction: Transaction) -> TransactionEnvelope {
        sign(transaction, &[ALICE], fork.ledger.network_id)
    }

    fn applied(outcome: Outcome) -> Applied {
        match outcome {
            Outcome::Applied(applied) => *applied,
            Outcome::Rejected(result) => panic!("rejected: {result:?}"),
        }
    }

    /// Submits `envelope`, expects a rejection with `code`, and checks that nothing changed.
    fn assert_rejected(fork: &Fork, envelope: &TransactionEnvelope, code: TransactionResultResult) {
        let before = (account_entry(fork, ALICE), fork.clock.now());

        let Outcome::Rejected(result) = fork.submit(envelope).unwrap() else {
            panic!("applied");
        };

        assert_eq!(result.result, code);
        assert_eq!((account_entry(fork, ALICE), fork.clock.now()), before);
    }

    #[test]
    fn a_signed_transfer_is_applied_in_a_new_ledger() {
        let (fork, _, contract) = native_asset();
        let transaction = transfer_transaction(&fork, &contract, 250);
        let fee = i64::from(transaction.fee);

        let applied = applied(fork.submit(&signed_by_alice(&fork, transaction)).unwrap());

        assert!(applied.succeeded(), "{:?}", applied.result);
        assert_eq!(applied.result.fee_charged, fee);
        assert_eq!(applied.ledger.sequence, LEDGER + 1);
        assert_eq!(fork.clock.now(), applied.ledger);
        assert_eq!(balance(&fork, ALICE), BALANCE - 250 - fee);
        assert_eq!(balance(&fork, BOB), BALANCE + 250);
        assert_eq!(account_entry(&fork, ALICE).seq_num.0, 2);
        let TransactionMeta::V4(meta) = &applied.meta else {
            panic!("{:?}", applied.meta);
        };
        let soroban = meta.soroban_meta.as_ref().unwrap();
        assert_eq!(soroban.return_value, Some(ScVal::Void));
        assert_eq!(meta.operations.len(), 1);
        assert_eq!(meta.operations[0].events.len(), 1, "the transfer event");
        assert!(meta.operations[0]
            .changes
            .iter()
            .any(|change| matches!(change, LedgerEntryChange::Updated(_))));
    }

    #[test]
    fn the_call_runs_in_the_ledger_it_closes_and_its_value_is_in_the_meta() {
        let (fork, _, _) = native_asset();
        let contract = deploy_ledger_contract(&fork);
        let call = crate::invoke_contract(contract, "sequence", vec![]).unwrap();
        let transaction = invoke_transaction(&fork, call);

        let applied = applied(fork.submit(&signed_by_alice(&fork, transaction)).unwrap());

        let TransactionMeta::V4(meta) = &applied.meta else {
            panic!("{:?}", applied.meta);
        };
        let soroban = meta.soroban_meta.as_ref().unwrap();
        assert_eq!(soroban.return_value, Some(ScVal::U32(LEDGER + 1)));
        assert!(meta.operations[0].changes.is_empty());
    }

    #[test]
    fn the_result_and_meta_round_trip_through_xdr() {
        let (fork, _, contract) = native_asset();
        let transaction = transfer_transaction(&fork, &contract, 1);

        let applied = applied(fork.submit(&signed_by_alice(&fork, transaction)).unwrap());

        let result = applied.result.to_xdr(Limits::none()).unwrap();
        let meta = applied.meta.to_xdr(Limits::none()).unwrap();
        assert_eq!(
            TransactionResult::from_xdr(result, Limits::none()).unwrap(),
            applied.result
        );
        assert_eq!(
            TransactionMeta::from_xdr(meta, Limits::none()).unwrap(),
            applied.meta
        );
    }

    #[test]
    fn a_failed_operation_still_charges_the_fee_and_bumps_the_sequence_number() {
        let (fork, _, contract) = native_asset();
        // More than half of Alice's balance: the second time, she no longer has it.
        let first = transfer_transaction(&fork, &contract, BALANCE * 3 / 5);
        let mut second = first.clone();
        second.seq_num.0 += 1;
        assert!(applied(fork.submit(&signed_by_alice(&fork, first)).unwrap()).succeeded());
        let before = balance(&fork, ALICE);
        let fee = i64::from(second.fee);

        let applied = applied(fork.submit(&signed_by_alice(&fork, second)).unwrap());

        let TransactionResultResult::TxFailed(results) = &applied.result.result else {
            panic!("{:?}", applied.result);
        };
        assert_eq!(
            results.as_slice(),
            [OperationResult::OpInner(
                OperationResultTr::InvokeHostFunction(InvokeHostFunctionResult::Trapped)
            )]
        );
        assert_eq!(balance(&fork, ALICE), before - fee);
        assert_eq!(account_entry(&fork, ALICE).seq_num.0, 3);
        assert_eq!(applied.ledger.sequence, LEDGER + 2);
    }

    #[test]
    fn a_wrong_signature_is_rejected() {
        let (fork, _, contract) = native_asset();
        let transaction = transfer_transaction(&fork, &contract, 1);
        let by_bob = sign(transaction.clone(), &[BOB], fork.ledger.network_id);
        let TransactionEnvelope::Tx(mut tampered) = signed_by_alice(&fork, transaction) else {
            unreachable!();
        };
        let mut signatures = tampered.signatures.to_vec();
        let mut signature = signatures[0].signature.to_vec();
        signature[0] ^= 1;
        signatures[0].signature = signature.try_into().unwrap();
        tampered.signatures = signatures.try_into().unwrap();

        assert_rejected(&fork, &by_bob, TransactionResultResult::TxBadAuth);
        assert_rejected(
            &fork,
            &TransactionEnvelope::Tx(tampered),
            TransactionResultResult::TxBadAuth,
        );
    }

    #[test]
    fn a_transaction_signed_for_mainnet_is_rejected() {
        let (fork, _, contract) = native_asset();
        let transaction = transfer_transaction(&fork, &contract, 1);
        let mainnet = Sha256::digest(MAINNET_PASSPHRASE).into();

        assert_rejected(
            &fork,
            &sign(transaction, &[ALICE], mainnet),
            TransactionResultResult::TxBadAuth,
        );
    }

    #[test]
    fn an_extra_signature_is_rejected() {
        let (fork, _, contract) = native_asset();
        let transaction = transfer_transaction(&fork, &contract, 1);
        let envelope = sign(transaction, &[ALICE, BOB], fork.ledger.network_id);

        assert_rejected(&fork, &envelope, TransactionResultResult::TxBadAuthExtra);
    }

    #[test]
    fn a_wrong_sequence_number_is_rejected() {
        let (fork, _, contract) = native_asset();
        let mut transaction = transfer_transaction(&fork, &contract, 1);
        transaction.seq_num.0 += 1;

        assert_rejected(
            &fork,
            &signed_by_alice(&fork, transaction),
            TransactionResultResult::TxBadSeq,
        );
    }

    #[test]
    fn a_fee_below_the_resource_fee_is_rejected() {
        let (fork, _, contract) = native_asset();
        let mut transaction = transfer_transaction(&fork, &contract, 1);
        transaction.fee -= 1;

        assert_rejected(
            &fork,
            &signed_by_alice(&fork, transaction),
            TransactionResultResult::TxInsufficientFee,
        );
    }

    #[test]
    fn an_expired_transaction_is_rejected() {
        let (fork, _, contract) = native_asset();
        let mut transaction = transfer_transaction(&fork, &contract, 1);
        let now = fork.clock.now().timestamp;
        transaction.cond = Preconditions::Time(TimeBounds {
            min_time: TimePoint(0),
            max_time: TimePoint(now - 1),
        });

        assert_rejected(
            &fork,
            &signed_by_alice(&fork, transaction),
            TransactionResultResult::TxTooLate,
        );
    }

    #[test]
    fn an_unknown_source_account_is_rejected() {
        let (fork, _, contract) = native_asset();
        let mut transaction = transfer_transaction(&fork, &contract, 1);
        transaction.source_account = MuxedAccount::from(account_id(3));

        let Outcome::Rejected(result) = fork.submit(&sign(transaction, &[3], [0; 32])).unwrap()
        else {
            panic!("applied");
        };

        assert_eq!(result.result, TransactionResultResult::TxNoAccount);
    }

    #[test]
    fn a_classic_operation_is_refused_as_out_of_scope() {
        let (fork, _, contract) = native_asset();
        let mut transaction = transfer_transaction(&fork, &contract, 1);
        transaction.operations = vec![Operation {
            source_account: None,
            body: OperationBody::Payment(PaymentOp {
                destination: MuxedAccount::from(account_id(BOB)),
                asset: crate::xdr::Asset::Native,
                amount: 1,
            }),
        }]
        .try_into()
        .unwrap();

        let error = fork
            .submit(&signed_by_alice(&fork, transaction))
            .unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("Payment is a classic operation"),
            "{message}"
        );
        assert!(message.contains("out of scope"), "{message}");
        assert_eq!(account_entry(&fork, ALICE).seq_num.0, 1);
    }

    #[test]
    fn a_fee_bump_is_refused() {
        let (fork, _, contract) = native_asset();
        let transaction = transfer_transaction(&fork, &contract, 1);
        let TransactionEnvelope::Tx(inner) = signed_by_alice(&fork, transaction) else {
            unreachable!();
        };
        let envelope = TransactionEnvelope::TxFeeBump(FeeBumpTransactionEnvelope {
            tx: FeeBumpTransaction {
                fee_source: MuxedAccount::Ed25519(Uint256([BOB; 32])),
                fee: i64::from(inner.tx.fee) * 2,
                inner_tx: FeeBumpTransactionInnerTx::Tx(inner),
                ext: FeeBumpTransactionExt::V0,
            },
            signatures: Default::default(),
        });

        let error = fork.submit(&envelope).unwrap_err();

        assert!(error.to_string().contains("fee bump"), "{error}");
    }
}
