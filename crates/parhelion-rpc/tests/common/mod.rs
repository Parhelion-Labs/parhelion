//! Helpers shared by the server tests and the transcript example: starting a server on a fork,
//! calling it, and the sample requests, all built around mainnet's USDC contract.

// Each test target uses only some of these.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::str::FromStr;

use parhelion_engine::xdr::{
    AccountId, ContractDataDurability, ExtendFootprintTtlOp, ExtensionPoint, InvokeHostFunctionOp,
    LedgerFootprint, LedgerKey, LedgerKeyAccount, LedgerKeyContractData, Limits, Memo,
    MuxedAccount, Operation, OperationBody, Preconditions, PublicKey, RestoreFootprintOp,
    ScAddress, ScVal, SequenceNumber, SorobanResources, SorobanTransactionData,
    SorobanTransactionDataExt, Transaction, TransactionEnvelope, TransactionExt,
    TransactionV1Envelope, VecM, WriteXdr,
};
use parhelion_engine::{invoke_contract, Fork, ForkOptions};
use parhelion_rpc::{spawn_fork, stellar_methods, Methods, Server, ServerOptions, DEFAULT_HOST};
use serde_json::{json, Value};

pub const DEFAULT_MAINNET_RPC_URL: &str = "https://mainnet.sorobanrpc.com";

pub const USDC_SAC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";
pub const USDC_ISSUER: &str = "GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN";
/// An account no one holds the key of; simulation does not need the source to exist.
pub const SOURCE: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

pub fn mainnet_url() -> String {
    std::env::var("PARHELION_MAINNET_RPC_URL")
        .unwrap_or_else(|_| DEFAULT_MAINNET_RPC_URL.to_owned())
}

/// Starts a server with the Stellar methods on a fork made with `options`; returns its URL.
pub async fn serve(options: ForkOptions) -> String {
    serve_methods(options, stellar_methods()).await
}

pub async fn serve_methods(options: ForkOptions, methods: Methods<Fork>) -> String {
    let worker = spawn_fork(options, methods).await.unwrap();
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
