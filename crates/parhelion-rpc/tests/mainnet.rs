//! The server on a real fork of mainnet. Ignored by default; run with
//! `cargo test -p parhelion-rpc -- --ignored`. Override the endpoint with
//! `PARHELION_MAINNET_RPC_URL`.

use std::collections::BTreeMap;
use std::str::FromStr;

use parhelion_engine::xdr::{
    ContractDataDurability, ContractExecutable, LedgerEntryData, LedgerKey, LedgerKeyContractData,
    Limits, ReadXdr, ScAddress, ScVal, WriteXdr,
};
use parhelion_engine::{Fork, ForkOptions, MAINNET_PASSPHRASE};
use parhelion_rpc::{spawn_fork, stellar_methods, Methods, Server, ServerOptions, DEFAULT_HOST};
use serde_json::{json, Value};

const DEFAULT_MAINNET_RPC_URL: &str = "https://mainnet.sorobanrpc.com";

const USDC_SAC: &str = "CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75";

fn mainnet_url() -> String {
    std::env::var("PARHELION_MAINNET_RPC_URL")
        .unwrap_or_else(|_| DEFAULT_MAINNET_RPC_URL.to_owned())
}

/// Starts a server on a fresh fork of mainnet and returns its URL.
async fn serve(methods: Methods<Fork>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let worker = spawn_fork(
        ForkOptions {
            rpc_url: mainnet_url(),
            pin_ledger: None,
            cache_dir: dir.path().to_path_buf(),
            passphrase: None,
        },
        methods,
    )
    .await
    .unwrap();
    let options = ServerOptions {
        host: DEFAULT_HOST,
        port: 0,
    };
    let server = Server::bind(options, worker).await.unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    tokio::spawn(server.run(std::future::pending()));
    url
}

/// The `result` of `method` called with no params at `url`.
async fn call(url: &str, method: &str) -> Value {
    call_with(url, method, Value::Null).await
}

async fn call_with(url: &str, method: &str, params: Value) -> Value {
    let body: Value = reqwest::Client::new()
        .post(url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(body.get("error").is_none(), "{method}: {body}");
    body["result"].clone()
}

/// Each field of a result with its JSON type, to compare shapes rather than values.
fn shape(result: &Value) -> BTreeMap<String, &'static str> {
    result
        .as_object()
        .expect("an object result")
        .iter()
        .map(|(key, value)| {
            let kind = match value {
                Value::Null => "null",
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            };
            (key.clone(), kind)
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn serves_calls_from_a_fork_created_on_the_worker_thread() {
    let mut methods = Methods::<Fork>::new();
    methods.register("protocolVersion", |fork, _| {
        Ok(json!(fork.ledger_info.protocol_version))
    });
    let url = serve(methods).await;

    let protocol = call(&url, "protocolVersion").await.as_u64().unwrap();

    assert!(protocol >= 30, "{protocol}");
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn the_read_methods_answer_with_the_same_fields_as_mainnet_rpc() {
    let fork = serve(stellar_methods()).await;
    let mainnet = mainnet_url();

    for method in [
        "getHealth",
        "getNetwork",
        "getVersionInfo",
        "getLatestLedger",
    ] {
        let ours = call(&fork, method).await;
        let theirs = call(&mainnet, method).await;
        assert_eq!(shape(&ours), shape(&theirs), "{method}");
    }
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn the_fork_reports_its_own_passphrase_and_its_own_ledger() {
    let fork = serve(stellar_methods()).await;
    let mainnet = call(&mainnet_url(), "getNetwork").await;

    let network = call(&fork, "getNetwork").await;
    assert_eq!(network["passphrase"], "Parhelion Fork Network ; mainnet");
    assert_ne!(network["passphrase"], MAINNET_PASSPHRASE);
    assert_eq!(network["protocolVersion"], mainnet["protocolVersion"]);

    let health = call(&fork, "getHealth").await;
    let latest = call(&fork, "getLatestLedger").await;
    assert_eq!(health["status"], "healthy");
    assert_eq!(health["latestLedger"], latest["sequence"]);
    assert_eq!(health["oldestLedger"], latest["sequence"], "a fresh fork");
    assert_eq!(health["ledgerRetentionWindow"], 1);

    let version = call(&fork, "getVersionInfo").await;
    assert!(version["version"]
        .as_str()
        .unwrap()
        .starts_with("parhelion "));
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn get_ledger_entries_serves_the_usdc_instance_as_mainnet_does() {
    let fork = serve(stellar_methods()).await;
    let instance = LedgerKey::ContractData(LedgerKeyContractData {
        contract: ScAddress::from_str(USDC_SAC).unwrap(),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Persistent,
    });
    let instance = instance.to_xdr_base64(Limits::none()).unwrap();
    // The same contract's instance under a temporary durability does not exist.
    let missing = LedgerKey::ContractData(LedgerKeyContractData {
        contract: ScAddress::from_str(USDC_SAC).unwrap(),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Temporary,
    });
    let missing = missing.to_xdr_base64(Limits::none()).unwrap();
    let params = json!({ "keys": [missing, instance] });

    let ours = call_with(&fork, "getLedgerEntries", params.clone()).await;
    let theirs = call_with(&mainnet_url(), "getLedgerEntries", params).await;

    assert_eq!(ours["entries"], theirs["entries"]);
    assert_eq!(ours["entries"].as_array().unwrap().len(), 1);
    let entry = &ours["entries"][0];
    assert_eq!(entry["key"], instance);
    let data =
        LedgerEntryData::from_xdr_base64(entry["xdr"].as_str().unwrap(), Limits::none()).unwrap();
    let LedgerEntryData::ContractData(data) = data else {
        panic!("expected contract data, got {data:?}");
    };
    let ScVal::ContractInstance(instance) = data.val else {
        panic!("expected a contract instance, got {:?}", data.val);
    };
    assert_eq!(instance.executable, ContractExecutable::StellarAsset);
    assert!(entry["liveUntilLedgerSeq"].as_u64().unwrap() > 0);

    let latest = call(&fork, "getLatestLedger").await;
    assert_eq!(ours["latestLedger"], latest["sequence"]);
}
