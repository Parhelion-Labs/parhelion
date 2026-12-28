//! Tests against a live mainnet RPC. Ignored by default; run with
//! `cargo test -p parhelion-engine -- --ignored`. Override the endpoint with
//! `PARHELION_MAINNET_RPC_URL`.

use std::path::Path;
use std::str::FromStr;

use ed25519_dalek::{Signer, SigningKey};
use parhelion_engine::xdr::{
    AccountEntry, AccountId, ContractDataDurability, DecoratedSignature, ExtendFootprintTtlOp,
    ExtensionPoint, Hash, Int128Parts, InvokeHostFunctionOp, LedgerEntry, LedgerEntryData,
    LedgerEntryExt, LedgerKey, LedgerKeyAccount, LedgerKeyContractData, Limits, Memo, MuxedAccount,
    Operation, OperationBody, Preconditions, PublicKey, ScAddress, ScVal, SequenceNumber,
    SignatureHint, SorobanTransactionData, Transaction, TransactionEnvelope, TransactionExt,
    TransactionMeta, TransactionSignaturePayload, TransactionSignaturePayloadTaggedTransaction,
    TransactionV1Envelope, Uint256, WriteXdr,
};
use parhelion_engine::{invoke_contract, Fork, ForkOptions, Outcome, MAINNET_PASSPHRASE};
use sha2::{Digest, Sha256};

const DEFAULT_MAINNET_RPC_URL: &str = "https://mainnet.sorobanrpc.com";

/// Stellar Asset Contract of Circle's USDC on mainnet.
const USDC_SAC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";

/// Stellar Asset Contract of the native asset, XLM, on mainnet.
const XLM_SAC: &str = "CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA";

/// Circle's USDC issuer, an account holding XLM on mainnet.
const USDC_ISSUER: &str = "GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN";

/// An account that does not need to exist: the calls below require no authorization.
const SOURCE: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

/// SHA-256 of "Public Global Stellar Network ; September 2015".
const MAINNET_NETWORK_ID: [u8; 32] = [
    0x7a, 0xc3, 0x39, 0x97, 0x54, 0x4e, 0x31, 0x75, 0xd2, 0x66, 0xbd, 0x02, 0x24, 0x39, 0xb2, 0x2c,
    0xdb, 0x16, 0x50, 0x8c, 0x01, 0x16, 0x3f, 0x26, 0xe5, 0xcb, 0x2a, 0x3e, 0x10, 0x45, 0xa9, 0x79,
];

fn mainnet_url() -> String {
    std::env::var("PARHELION_MAINNET_RPC_URL")
        .unwrap_or_else(|_| DEFAULT_MAINNET_RPC_URL.to_owned())
}

fn options(pin_ledger: Option<u32>, cache_dir: &Path) -> ForkOptions {
    ForkOptions {
        rpc_url: mainnet_url(),
        pin_ledger,
        cache_dir: cache_dir.to_path_buf(),
        passphrase: None,
        block_time: None,
        dev_accounts: false,
        on_fetch: None,
    }
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn network_config_is_built_from_live_mainnet_entries() {
    let dir = tempfile::tempdir().unwrap();

    let fork = Fork::connect(&options(None, dir.path())).await.unwrap();

    let info = fork.ledger_info();
    assert!(info.protocol_version >= 29, "{}", info.protocol_version);
    assert!(info.sequence_number > 0);
    assert!(info.timestamp > 0);
    assert_eq!(fork.passphrase, "Parhelion Fork Network ; mainnet");
    assert_eq!(
        info.network_id,
        <[u8; 32]>::from(Sha256::digest(&fork.passphrase))
    );
    assert_ne!(info.network_id, MAINNET_NETWORK_ID);
    assert_eq!(fork.fork_point.sequence, info.sequence_number);
    assert_eq!(fork.fork_point.close_time, info.timestamp);
    assert!(info.min_persistent_entry_ttl > 0);
    assert!(info.max_entry_ttl > info.min_persistent_entry_ttl);
    let config = &fork.network_config;
    assert!(config.tx_max_instructions > 0);
    assert!(config.fee_configuration.fee_per_instruction_increment > 0);
    assert!(config.rent_fee_configuration.fee_per_rent_1kb > 0);
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn the_mainnet_passphrase_is_used_only_when_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let options = ForkOptions {
        passphrase: Some(MAINNET_PASSPHRASE.into()),
        ..options(None, dir.path())
    };

    let fork = Fork::connect(&options).await.unwrap();

    assert_eq!(fork.passphrase, MAINNET_PASSPHRASE);
    assert_eq!(fork.ledger_info().network_id, MAINNET_NETWORK_ID);
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn a_pinned_fork_needs_no_network_on_the_second_run() {
    let dir = tempfile::tempdir().unwrap();
    let first = Fork::connect(&options(Some(1), dir.path())).await.unwrap();
    assert_eq!(first.ledger_info().sequence_number, 1);

    let offline = ForkOptions {
        rpc_url: "http://127.0.0.1:9".into(),
        ..options(Some(1), dir.path())
    };
    let second = Fork::connect(&offline).await.unwrap();

    assert_eq!(second.ledger_info(), first.ledger_info());
    assert_eq!(second.network_config, first.network_config);
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn simulates_a_mainnet_contract_call() {
    let dir = tempfile::tempdir().unwrap();
    let fork = Fork::connect(&options(None, dir.path())).await.unwrap();
    let usdc = ScAddress::from_str(USDC_SAC).unwrap();
    let source = AccountId::from_str(SOURCE).unwrap();
    let instance = LedgerKey::ContractData(LedgerKeyContractData {
        contract: usdc.clone(),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Persistent,
    });
    let decimals = || invoke_contract(usdc.clone(), "decimals", vec![]).unwrap();

    let simulation = fork.simulate(decimals(), &source).unwrap();

    assert_eq!(simulation.return_value().unwrap(), &ScVal::U32(7));
    let footprint = simulation.footprint().unwrap();
    assert!(footprint.read_only.contains(&instance), "{footprint:?}");
    assert!(footprint.read_write.is_empty(), "{footprint:?}");
    assert!(simulation.resources().unwrap().instructions > 0);
    assert!(simulation.min_resource_fee().unwrap() > 0);
    assert!(simulation.fetched_keys.contains(&instance));

    // Everything is cached now.
    let again = fork.simulate(decimals(), &source).unwrap();
    assert_eq!(again.return_value().unwrap(), &ScVal::U32(7));
    assert!(again.fetched_keys.is_empty(), "{:?}", again.fetched_keys);
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn executes_a_mainnet_xlm_transfer_locally() {
    let dir = tempfile::tempdir().unwrap();
    let fork = Fork::connect(&options(None, dir.path())).await.unwrap();
    let xlm = ScAddress::from_str(XLM_SAC).unwrap();
    let from = AccountId::from_str(USDC_ISSUER).unwrap();
    // To a contract: the SAC keeps its balance in a contract data entry the transfer creates.
    let to = ScVal::Address(ScAddress::from_str(USDC_SAC).unwrap());
    let balance = |fork: &Fork| {
        let call = invoke_contract(xlm.clone(), "balance", vec![to.clone()]).unwrap();
        match fork.simulate(call, &from).unwrap().return_value().unwrap() {
            ScVal::I128(Int128Parts { hi: 0, lo }) => *lo,
            other => panic!("{other:?}"),
        }
    };
    let before = balance(&fork);
    let transfer = invoke_contract(
        xlm.clone(),
        "transfer",
        vec![
            ScVal::Address(ScAddress::Account(from.clone())),
            to.clone(),
            ScVal::I128(Int128Parts { hi: 0, lo: 1234 }),
        ],
    )
    .unwrap();
    let simulation = fork.simulate(transfer.clone(), &from).unwrap();

    let execution = fork
        .execute(
            &transfer,
            simulation.transaction_data().unwrap(),
            &simulation.result.auth,
            &from,
            [0; 32],
        )
        .unwrap();

    assert!(execution.result.is_ok(), "{execution:?}");
    // The simulation loaded the whole footprint.
    assert!(fork.store.take_fetched().is_empty());
    assert_eq!(balance(&fork), before + 1234);
}

/// An account only the fork knows, funded with 100 XLM at sequence number 1, and its key.
fn local_account(fork: &Fork) -> (SigningKey, AccountId) {
    let key = SigningKey::from_bytes(&[7; 32]);
    let source = AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(
        key.verifying_key().to_bytes(),
    )));
    let account = LedgerEntry {
        last_modified_ledger_seq: 0,
        data: LedgerEntryData::Account(AccountEntry {
            account_id: source.clone(),
            balance: 1_000_000_000,
            seq_num: SequenceNumber(1),
            num_sub_entries: 0,
            inflation_dest: None,
            flags: 0,
            home_domain: Default::default(),
            thresholds: [1, 0, 0, 0].into(),
            signers: Default::default(),
            ext: Default::default(),
        }),
        ext: LedgerEntryExt::V0,
    };
    let account_key = LedgerKey::Account(LedgerKeyAccount {
        account_id: source.clone(),
    });
    fork.store.write_local(account_key, Some((account, None)));
    (key, source)
}

/// `body` from `key`'s account at sequence number `seq`, paying the resource fee of `data`
/// plus the base fee, signed for the fork.
fn signed(
    fork: &Fork,
    key: &SigningKey,
    seq: i64,
    body: OperationBody,
    data: SorobanTransactionData,
) -> TransactionEnvelope {
    let public = key.verifying_key().to_bytes();
    let transaction = Transaction {
        source_account: MuxedAccount::Ed25519(Uint256(public)),
        fee: u32::try_from(data.resource_fee).unwrap() + 100,
        seq_num: SequenceNumber(seq),
        cond: Preconditions::None,
        memo: Memo::None,
        operations: vec![Operation {
            source_account: None,
            body,
        }]
        .try_into()
        .unwrap(),
        ext: TransactionExt::V1(data),
    };
    let payload = TransactionSignaturePayload {
        network_id: Hash(fork.ledger_info().network_id),
        tagged_transaction: TransactionSignaturePayloadTaggedTransaction::Tx(transaction.clone()),
    };
    let hash = Sha256::digest(payload.to_xdr(Limits::none()).unwrap());
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx: transaction,
        signatures: vec![DecoratedSignature {
            hint: SignatureHint(public[28..].try_into().unwrap()),
            signature: key.sign(&hash).to_bytes().to_vec().try_into().unwrap(),
        }]
        .try_into()
        .unwrap(),
    })
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn applies_a_signed_xlm_transfer_from_a_local_account() {
    let dir = tempfile::tempdir().unwrap();
    let fork = Fork::connect(&options(None, dir.path())).await.unwrap();
    let (key, source) = local_account(&fork);
    let transfer = invoke_contract(
        ScAddress::from_str(XLM_SAC).unwrap(),
        "transfer",
        vec![
            ScVal::Address(ScAddress::Account(source.clone())),
            ScVal::Address(ScAddress::from_str(USDC_SAC).unwrap()),
            ScVal::I128(Int128Parts { hi: 0, lo: 1234 }),
        ],
    )
    .unwrap();
    let simulation = fork.simulate(transfer.clone(), &source).unwrap();
    let body = OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
        host_function: transfer,
        auth: simulation.result.auth.clone().try_into().unwrap(),
    });
    let data = simulation.transaction_data().unwrap().clone();
    let envelope = signed(&fork, &key, 2, body, data);
    let ledger = fork.clock.now().sequence;

    let Outcome::Applied(applied) = fork.submit(&envelope).unwrap() else {
        panic!("rejected");
    };

    assert!(applied.succeeded(), "{:?}", applied.result);
    assert_eq!(applied.ledger.sequence, ledger + 1);
    let TransactionMeta::V4(meta) = &applied.meta else {
        panic!("{:?}", applied.meta);
    };
    assert_eq!(meta.operations[0].events.len(), 1, "the transfer event");
    // The same transaction again reuses its sequence number.
    let Outcome::Rejected(again) = fork.submit(&envelope).unwrap() else {
        panic!("applied twice");
    };
    assert_eq!(
        again.result,
        parhelion_engine::xdr::TransactionResultResult::TxBadSeq
    );
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn extends_the_ttl_of_a_mainnet_contract_instance() {
    let dir = tempfile::tempdir().unwrap();
    let fork = Fork::connect(&options(None, dir.path())).await.unwrap();
    let (key, _) = local_account(&fork);
    let instance = LedgerKey::ContractData(LedgerKeyContractData {
        contract: ScAddress::from_str(XLM_SAC).unwrap(),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Persistent,
    });
    let extend_to = fork.ledger_info().max_entry_ttl - 1;
    let simulation = fork
        .simulate_extend_ttl(std::slice::from_ref(&instance), extend_to)
        .unwrap();
    assert_eq!(
        simulation
            .transaction_data
            .resources
            .footprint
            .read_only
            .len(),
        1
    );
    let body = OperationBody::ExtendFootprintTtl(ExtendFootprintTtlOp {
        ext: ExtensionPoint::V0,
        extend_to,
    });
    let envelope = signed(&fork, &key, 2, body, simulation.transaction_data);

    let Outcome::Applied(applied) = fork.submit(&envelope).unwrap() else {
        panic!("rejected");
    };

    assert!(applied.succeeded(), "{:?}", applied.result);
    let (_, live_until) = fork.store.entries(&[instance]).unwrap().remove(0).unwrap();
    assert_eq!(live_until, Some(applied.ledger.sequence + extend_to));
}
