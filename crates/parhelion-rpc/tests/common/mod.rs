//! Helpers shared by the server tests and the transcript example: starting a server on a fork,
//! calling it, and the sample requests, all built around mainnet's USDC contract.

// Each test target uses only some of these.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use parhelion_engine::xdr::{
    AccountEntry, AccountId, AlphaNum4, AssetCode4, ContractDataDurability, DecoratedSignature,
    ExtendFootprintTtlOp, ExtensionPoint, Hash, Int128Parts, InvokeHostFunctionOp, LedgerEntry,
    LedgerEntryData, LedgerEntryExt, LedgerFootprint, LedgerKey, LedgerKeyAccount,
    LedgerKeyContractData, LedgerKeyTrustLine, Limits, Memo, MuxedAccount, Operation,
    OperationBody, Preconditions, PublicKey, ReadXdr, RestoreFootprintOp, ScAddress, ScVal,
    SequenceNumber, SignatureHint, SorobanAuthorizationEntry, SorobanResources,
    SorobanTransactionData, SorobanTransactionDataExt, Transaction, TransactionEnvelope,
    TransactionExt, TransactionSignaturePayload, TransactionSignaturePayloadTaggedTransaction,
    TransactionV1Envelope, TrustLineAsset, TrustLineEntry, TrustLineEntryExt, TrustLineFlags,
    Uint256, VecM, WriteXdr,
};
use parhelion_engine::{invoke_contract, Fork, ForkOptions};
use parhelion_rpc::{
    spawn_fork, stellar_methods, BoxError, Methods, Node, Server, ServerOptions, Worker,
    DEFAULT_HOST,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

pub const DEFAULT_MAINNET_RPC_URL: &str = "https://mainnet.sorobanrpc.com";

pub const USDC_SAC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
pub const USDC_ISSUER: &str = "GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN";
/// An account no one holds the key of; simulation does not need the source to exist.
pub const SOURCE: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

/// Nothing listens there, so a key missing from the fixture fails loudly.
const UNREACHABLE: &str = "http://127.0.0.1:9";

pub fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mainnet")
}

/// The recorded ledger: the fixture holds one directory, named by its sequence number.
pub fn fixture_ledger() -> u32 {
    let mut ledgers = fs::read_dir(fixture_dir())
        .expect("a recorded fixture")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().parse::<u32>());
    let ledger = ledgers.next().expect("one recorded ledger").unwrap();
    assert!(ledgers.next().is_none(), "more than one recorded ledger");
    ledger
}

/// A server on the recorded ledger, with no remote to reach. The fixture is copied so that no
/// test writes to it.
pub async fn offline(block_time: Option<Duration>) -> (TempDir, String) {
    let (dir, options) = offline_options(block_time);
    let url = serve(options).await;
    (dir, url)
}

/// A server on the recorded ledger whose remote is `rpc_url`, for keys the fixture lacks.
pub async fn recorded_behind(rpc_url: &str) -> (TempDir, String) {
    let (dir, mut options) = offline_options(None);
    options.rpc_url = rpc_url.to_owned();
    let url = serve(options).await;
    (dir, url)
}

/// [`offline`], with the holder's account and USDC added to the fork.
pub async fn offline_with_holder() -> (TempDir, String) {
    let (dir, options) = offline_options(None);
    let url = serve_seeded(options, add_holder).await;
    (dir, url)
}

fn offline_options(block_time: Option<Duration>) -> (TempDir, ForkOptions) {
    let ledger = fixture_ledger();
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join(ledger.to_string());
    fs::create_dir(&copy).unwrap();
    for file in fs::read_dir(fixture_dir().join(ledger.to_string())).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    let options = ForkOptions {
        rpc_url: UNREACHABLE.into(),
        pin_ledger: Some(ledger),
        cache_dir: dir.path().to_path_buf(),
        passphrase: None,
        block_time,
        dev_accounts: false,
        on_fetch: None,
    };
    (dir, options)
}

pub fn mainnet_url() -> String {
    std::env::var("PARHELION_MAINNET_RPC_URL")
        .unwrap_or_else(|_| DEFAULT_MAINNET_RPC_URL.to_owned())
}

/// Starts a server with the Stellar methods on a fork made with `options`; returns its URL.
pub async fn serve(options: ForkOptions) -> String {
    serve_methods(options, stellar_methods()).await
}

pub async fn serve_methods(options: ForkOptions, methods: Methods<Node>) -> String {
    serve_worker(spawn_fork(options, methods).await.unwrap()).await
}

/// Like [`serve`], with `seed` writing local entries to the fork before the server starts.
pub async fn serve_seeded(options: ForkOptions, seed: fn(&Fork)) -> String {
    let worker = Worker::spawn(
        move || -> Result<Node, BoxError> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let fork = runtime.block_on(Fork::connect(&options))?;
            seed(&fork);
            Ok(Node::new(fork))
        },
        stellar_methods(),
    )
    .await
    .unwrap();
    serve_worker(worker).await
}

async fn serve_worker(worker: Worker) -> String {
    let options = ServerOptions {
        host: DEFAULT_HOST,
        port: 0,
    };
    let server = Server::bind(options, worker).await.unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    tokio::spawn(server.run(std::future::pending()));
    url
}

/// The whole JSON-RPC response to `method` with `params` at `url`.
pub async fn post(url: &str, method: &str, params: Value) -> Value {
    reqwest::Client::new()
        .post(url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// The `result` of `method` called with no params at `url`.
pub async fn call(url: &str, method: &str) -> Value {
    call_with(url, method, Value::Null).await
}

pub async fn call_with(url: &str, method: &str, params: Value) -> Value {
    let body = post(url, method, params).await;
    assert!(body.get("error").is_none(), "{method}: {body}");
    body["result"].clone()
}

/// Each field of a result with its JSON type, to compare shapes rather than values.
pub fn shape(result: &Value) -> BTreeMap<String, &'static str> {
    result
        .as_object()
        .expect("an object result")
        .iter()
        .map(|(key, value)| (key.clone(), json_type(value)))
        .collect()
}

pub fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub fn usdc_instance() -> LedgerKey {
    usdc_instance_as(ContractDataDurability::Persistent)
}

/// The USDC instance's key with temporary durability: an entry that does not exist.
pub fn missing_key() -> LedgerKey {
    usdc_instance_as(ContractDataDurability::Temporary)
}

fn usdc_instance_as(durability: ContractDataDurability) -> LedgerKey {
    LedgerKey::ContractData(LedgerKeyContractData {
        contract: ScAddress::from_str(USDC_SAC).unwrap(),
        key: ScVal::LedgerKeyContractInstance,
        durability,
    })
}

pub fn account(address: &str) -> LedgerKey {
    LedgerKey::Account(LedgerKeyAccount {
        account_id: AccountId::from_str(address).unwrap(),
    })
}

pub fn b64(key: &LedgerKey) -> String {
    key.to_xdr_base64(Limits::none()).unwrap()
}

/// A base64 envelope calling `function` of the USDC contract from `SOURCE`.
pub fn usdc_call(function: &str) -> String {
    let host_function =
        invoke_contract(ScAddress::from_str(USDC_SAC).unwrap(), function, vec![]).unwrap();
    let body = OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
        host_function,
        auth: VecM::default(),
    });
    envelope(body, TransactionExt::V0)
}

pub fn extend(extend_to: u32) -> OperationBody {
    OperationBody::ExtendFootprintTtl(ExtendFootprintTtlOp {
        ext: ExtensionPoint::V0,
        extend_to,
    })
}

pub fn restore() -> OperationBody {
    OperationBody::RestoreFootprint(RestoreFootprintOp {
        ext: ExtensionPoint::V0,
    })
}

/// A base64 envelope with `body` and a footprint of `read_only` and `read_write`.
pub fn ttl_operation(
    body: OperationBody,
    read_only: Vec<LedgerKey>,
    read_write: Vec<LedgerKey>,
) -> String {
    let data = SorobanTransactionData {
        ext: SorobanTransactionDataExt::V0,
        resources: SorobanResources {
            footprint: LedgerFootprint {
                read_only: read_only.try_into().unwrap(),
                read_write: read_write.try_into().unwrap(),
            },
            instructions: 0,
            disk_read_bytes: 0,
            write_bytes: 0,
        },
        resource_fee: 0,
    };
    envelope(body, TransactionExt::V1(data))
}

fn envelope(body: OperationBody, ext: TransactionExt) -> String {
    let PublicKey::PublicKeyTypeEd25519(source) = AccountId::from_str(SOURCE).unwrap().0;
    let tx = Transaction {
        source_account: MuxedAccount::Ed25519(source),
        fee: 100,
        seq_num: SequenceNumber(1),
        cond: Preconditions::None,
        memo: Memo::None,
        operations: vec![Operation {
            source_account: None,
            body,
        }]
        .try_into()
        .unwrap(),
        ext,
    };
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx,
        signatures: VecM::default(),
    })
    .to_xdr_base64(Limits::none())
    .unwrap()
}

/// USDC the holder starts with, in stroops.
pub const HOLDER_USDC: i64 = 1_000_000_000;

/// The holder: an account only the fork knows, whose key the tests hold.
pub fn holder_key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

pub fn holder() -> AccountId {
    AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(
        holder_key().verifying_key().to_bytes(),
    )))
}

pub fn holder_usdc() -> LedgerKey {
    LedgerKey::Trustline(LedgerKeyTrustLine {
        account_id: holder(),
        asset: usdc(),
    })
}

fn usdc() -> TrustLineAsset {
    TrustLineAsset::CreditAlphanum4(AlphaNum4 {
        asset_code: AssetCode4(*b"USDC"),
        issuer: AccountId::from_str(USDC_ISSUER).unwrap(),
    })
}

/// Writes the holder to `fork`: 100 XLM at sequence number 1, and an authorized trustline with
/// `HOLDER_USDC`.
pub fn add_holder(fork: &Fork) {
    let entry = |data| LedgerEntry {
        last_modified_ledger_seq: 0,
        data,
        ext: LedgerEntryExt::V0,
    };
    let account = entry(LedgerEntryData::Account(AccountEntry {
        account_id: holder(),
        balance: 1_000_000_000,
        seq_num: SequenceNumber(1),
        num_sub_entries: 1,
        inflation_dest: None,
        flags: 0,
        home_domain: Default::default(),
        thresholds: [1, 0, 0, 0].into(),
        signers: Default::default(),
        ext: Default::default(),
    }));
    let trustline = entry(LedgerEntryData::Trustline(TrustLineEntry {
        account_id: holder(),
        asset: usdc(),
        balance: HOLDER_USDC,
        limit: i64::MAX,
        flags: TrustLineFlags::AuthorizedFlag as u32,
        ext: TrustLineEntryExt::V0,
    }));
    fork.store
        .write_local(account.to_key(), Some((account, None)));
    fork.store
        .write_local(holder_usdc(), Some((trustline, None)));
}

/// The holder's call of `function` on the USDC contract, simulated, assembled and signed at
/// sequence number `seq`, the way a client does it. Returns the base64 envelope.
pub async fn holder_call(url: &str, function: &str, args: Vec<ScVal>, seq: i64) -> String {
    let host_function =
        invoke_contract(ScAddress::from_str(USDC_SAC).unwrap(), function, args).unwrap();
    let mut transaction = holder_transaction(
        OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function: host_function.clone(),
            auth: VecM::default(),
        }),
        seq,
    );
    let simulation = call_with(
        url,
        "simulateTransaction",
        json!({"transaction": unsigned(transaction.clone())}),
    )
    .await;
    assert!(simulation.get("error").is_none(), "{simulation}");
    let data = SorobanTransactionData::from_xdr_base64(
        simulation["transactionData"].as_str().unwrap(),
        Limits::none(),
    )
    .unwrap();
    let auth = simulation["results"][0]["auth"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            SorobanAuthorizationEntry::from_xdr_base64(entry.as_str().unwrap(), Limits::none())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let resource_fee: u32 = simulation["minResourceFee"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    transaction.fee += resource_fee;
    transaction.operations = vec![Operation {
        source_account: None,
        body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function,
            auth: auth.try_into().unwrap(),
        }),
    }]
    .try_into()
    .unwrap();
    transaction.ext = TransactionExt::V1(data);
    sign(url, transaction).await
}

/// The holder's transfer of `amount` USDC back to the issuer.
pub async fn holder_transfer(url: &str, amount: i64, seq: i64) -> String {
    let address = |id: AccountId| ScVal::Address(ScAddress::Account(id));
    let args = vec![
        address(holder()),
        address(AccountId::from_str(USDC_ISSUER).unwrap()),
        ScVal::I128(Int128Parts {
            hi: 0,
            lo: amount as u64,
        }),
    ];
    holder_call(url, "transfer", args, seq).await
}

pub fn holder_transaction(body: OperationBody, seq: i64) -> Transaction {
    Transaction {
        source_account: MuxedAccount::Ed25519(Uint256(holder_key().verifying_key().to_bytes())),
        fee: 100,
        seq_num: SequenceNumber(seq),
        cond: Preconditions::None,
        memo: Memo::None,
        operations: vec![Operation {
            source_account: None,
            body,
        }]
        .try_into()
        .unwrap(),
        ext: TransactionExt::V0,
    }
}

/// `transaction` in a base64 envelope without signatures, as simulation takes it.
pub fn unsigned(transaction: Transaction) -> String {
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx: transaction,
        signatures: VecM::default(),
    })
    .to_xdr_base64(Limits::none())
    .unwrap()
}

/// `transaction` signed by the holder for the network the server at `url` reports.
pub async fn sign(url: &str, transaction: Transaction) -> String {
    let network = call(url, "getNetwork").await;
    let passphrase = network["passphrase"].as_str().unwrap();
    let payload = TransactionSignaturePayload {
        network_id: Hash(Sha256::digest(passphrase).into()),
        tagged_transaction: TransactionSignaturePayloadTaggedTransaction::Tx(transaction.clone()),
    };
    let hash = Sha256::digest(payload.to_xdr(Limits::none()).unwrap());
    let key = holder_key();
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx: transaction,
        signatures: vec![DecoratedSignature {
            hint: SignatureHint(key.verifying_key().to_bytes()[28..].try_into().unwrap()),
            signature: key.sign(&hash).to_bytes().to_vec().try_into().unwrap(),
        }]
        .try_into()
        .unwrap(),
    })
    .to_xdr_base64(Limits::none())
    .unwrap()
}
