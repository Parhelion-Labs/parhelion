//! Each read method against the official API reference
//! (<https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods>): field names, JSON
//! types, base64 XDR that decodes to the documented type, and the shape of errors.
//!
//! The server runs on a fork pinned to a mainnet ledger recorded in `tests/fixtures/mainnet/`,
//! with no remote to reach, so these tests need no network. To record a newer ledger, run
//! `PARHELION_RECORD_FIXTURE=1 cargo test -p parhelion-rpc --test conformance -- --ignored`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use parhelion_engine::xdr::{
    DiagnosticEvent, LedgerCloseMeta, LedgerEntryData, LedgerEntryExt, LedgerHeader, LedgerKey,
    Limits, ReadXdr, ScVal, SorobanAuthorizationEntry, SorobanTransactionData,
};
use parhelion_engine::ForkOptions;
use serde_json::{json, Value};
use tempfile::TempDir;

use common::{
    account, b64, call, extend, mainnet_url, missing_key, post, restore, serve, ttl_operation,
    usdc_call, usdc_instance, USDC_ISSUER,
};

/// Nothing listens there, so a key missing from the fixture fails loudly.
const UNREACHABLE: &str = "http://127.0.0.1:9";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mainnet")
}

/// The recorded ledger: the fixture holds one directory, named by its sequence number.
fn fixture_ledger() -> u32 {
    let mut ledgers = fs::read_dir(fixture_dir())
        .expect("a recorded fixture")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().parse::<u32>());
    let ledger = ledgers.next().expect("one recorded ledger").unwrap();
    assert!(ledgers.next().is_none(), "more than one recorded ledger");
    ledger
}

/// A server on the recorded ledger. The fixture is copied so that no test writes to it.
async fn offline() -> (TempDir, String) {
    let ledger = fixture_ledger();
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join(ledger.to_string());
    fs::create_dir(&copy).unwrap();
    for file in fs::read_dir(fixture_dir().join(ledger.to_string())).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    let url = serve(ForkOptions {
        rpc_url: UNREACHABLE.into(),
        pin_ledger: Some(ledger),
        cache_dir: dir.path().to_path_buf(),
        passphrase: None,
    })
    .await;
    (dir, url)
}

#[derive(Debug, Clone, Copy)]
enum Type {
    String,
    Number,
    Integer,
    Array,
    Object,
    StringOrNull,
}

impl Type {
    fn matches(self, value: &Value) -> bool {
        match self {
            Type::String => value.is_string(),
            Type::Number => value.is_number(),
            Type::Integer => value.is_u64() || value.is_i64(),
            Type::Array => value.is_array(),
            Type::Object => value.is_object(),
            Type::StringOrNull => value.is_string() || value.is_null(),
        }
    }
}

const REQUIRED: bool = true;
const OPTIONAL: bool = false;

/// `value` is an object whose fields are all in `fields`, each of the listed type, with every
/// required one present.
fn check_object(context: &str, value: &Value, fields: &[(&str, Type, bool)]) {
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("{context}: not an object: {value}"));
    for (name, field) in object {
        let (_, kind, _) = fields
            .iter()
            .find(|(documented, ..)| documented == name)
            .unwrap_or_else(|| panic!("{context}: undocumented field {name}"));
        assert!(
            kind.matches(field),
            "{context}.{name}: expected {kind:?}, got {field}"
        );
    }
    for (name, _, required) in fields {
        assert!(
            !required || object.contains_key(*name),
            "{context}: missing {name}"
        );
    }
}

/// `value` is base64 XDR of a `T`.
fn xdr<T: ReadXdr>(context: &str, value: &Value) -> T {
    let base64 = value
        .as_str()
        .unwrap_or_else(|| panic!("{context}: not a string: {value}"));
    T::from_xdr_base64(base64, Limits::none()).unwrap_or_else(|error| {
        panic!(
            "{context}: not a base64 {}: {error}",
            std::any::type_name::<T>()
        )
    })
}

fn result(context: &str, body: &Value) -> Value {
    assert!(body.get("error").is_none(), "{context}: {body}");
    body["result"].clone()
}

/// A JSON-RPC error with `code`; returns its message.
fn error(context: &str, body: &Value, code: i64) -> String {
    assert!(body.get("result").is_none(), "{context}: {body}");
    check_object(
        context,
        &body["error"],
        &[
            ("code", Type::Integer, REQUIRED),
            ("message", Type::String, REQUIRED),
            ("data", Type::String, OPTIONAL),
        ],
    );
    assert_eq!(body["error"]["code"], code, "{context}: {body}");
    body["error"]["message"].as_str().unwrap().to_owned()
}

const INVALID_PARAMS: i64 = -32602;

/// Stellar RPC takes params by name only.
async fn positional_params_are_refused(url: &str, method: &str) {
    let body = post(url, method, json!([])).await;
    let message = error(method, &body, INVALID_PARAMS);
    assert_eq!(message, "invalid parameters");
}

fn unix_seconds(context: &str, value: &Value) -> u64 {
    value
        .as_str()
        .and_then(|seconds| seconds.parse().ok())
        .unwrap_or_else(|| panic!("{context}: not unix seconds as a string: {value}"))
}

async fn get_health(url: &str) {
    let health = result("getHealth", &post(url, "getHealth", Value::Null).await);
    check_object(
        "getHealth",
        &health,
        &[
            ("status", Type::String, REQUIRED),
            ("latestLedger", Type::Number, REQUIRED),
            ("latestLedgerCloseTime", Type::String, REQUIRED),
            ("oldestLedger", Type::Number, REQUIRED),
            ("oldestLedgerCloseTime", Type::String, REQUIRED),
            ("ledgerRetentionWindow", Type::Number, REQUIRED),
        ],
    );
    assert_eq!(health["status"], "healthy");
    unix_seconds("latestLedgerCloseTime", &health["latestLedgerCloseTime"]);
    unix_seconds("oldestLedgerCloseTime", &health["oldestLedgerCloseTime"]);
    positional_params_are_refused(url, "getHealth").await;
}

async fn get_network(url: &str) {
    let network = result("getNetwork", &post(url, "getNetwork", Value::Null).await);
    check_object(
        "getNetwork",
        &network,
        &[
            ("passphrase", Type::String, REQUIRED),
            ("protocolVersion", Type::Number, REQUIRED),
            ("friendbotUrl", Type::String, OPTIONAL),
        ],
    );
    positional_params_are_refused(url, "getNetwork").await;
}

async fn get_version_info(url: &str) {
    let version = result(
        "getVersionInfo",
        &post(url, "getVersionInfo", Value::Null).await,
    );
    check_object(
        "getVersionInfo",
        &version,
        &[
            ("version", Type::String, REQUIRED),
            ("commitHash", Type::String, REQUIRED),
            ("buildTimestamp", Type::String, REQUIRED),
            ("captiveCoreVersion", Type::String, REQUIRED),
            ("protocolVersion", Type::Integer, REQUIRED),
        ],
    );
    positional_params_are_refused(url, "getVersionInfo").await;
}

async fn get_latest_ledger(url: &str) {
    let latest = result(
        "getLatestLedger",
        &post(url, "getLatestLedger", Value::Null).await,
    );
    check_object(
        "getLatestLedger",
        &latest,
        &[
            ("id", Type::String, REQUIRED),
            ("protocolVersion", Type::Number, REQUIRED),
            ("sequence", Type::Number, REQUIRED),
            ("closeTime", Type::String, REQUIRED),
            ("headerXdr", Type::String, REQUIRED),
            ("metadataXdr", Type::String, REQUIRED),
        ],
    );
    let id = latest["id"].as_str().unwrap();
    assert!(
        id.len() == 64 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
        "id: not a hex hash: {id}"
    );
    let header: LedgerHeader = xdr("headerXdr", &latest["headerXdr"]);
    assert_eq!(latest["sequence"], header.ledger_seq);
    assert_eq!(latest["protocolVersion"], header.ledger_version);
    assert_eq!(
        unix_seconds("closeTime", &latest["closeTime"]),
        header.scp_value.close_time.0
    );
    let LedgerCloseMeta::V2(meta) = xdr("metadataXdr", &latest["metadataXdr"]) else {
        panic!("metadataXdr: expected LedgerCloseMeta v2");
    };
    assert_eq!(meta.ledger_header.header, header);
    positional_params_are_refused(url, "getLatestLedger").await;
}

async fn get_ledger_entries(url: &str) {
    let keys = [usdc_instance(), missing_key(), account(USDC_ISSUER)];
    let params = json!({ "keys": keys.iter().map(b64).collect::<Vec<_>>() });
    let entries = result(
        "getLedgerEntries",
        &post(url, "getLedgerEntries", params).await,
    );
    check_object(
        "getLedgerEntries",
        &entries,
        &[
            ("latestLedger", Type::Number, REQUIRED),
            ("entries", Type::Array, OPTIONAL),
        ],
    );
    let entries = entries["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "the missing key has no entry");
    for entry in entries {
        check_object(
            "getLedgerEntries.entries[]",
            entry,
            &[
                ("key", Type::String, REQUIRED),
                ("xdr", Type::String, REQUIRED),
                ("lastModifiedLedgerSeq", Type::Number, REQUIRED),
                ("liveUntilLedgerSeq", Type::Number, OPTIONAL),
                // Sent by Stellar RPC, though the reference does not list it.
                ("extXdr", Type::String, OPTIONAL),
            ],
        );
        let key: LedgerKey = xdr("key", &entry["key"]);
        let data: LedgerEntryData = xdr("xdr", &entry["xdr"]);
        xdr::<LedgerEntryExt>("extXdr", &entry["extXdr"]);
        assert_eq!(data.discriminant(), key.discriminant());
        // Only Soroban entries have a TTL.
        assert_eq!(
            entry.get("liveUntilLedgerSeq").is_some(),
            matches!(key, LedgerKey::ContractData(_))
        );
    }

    let bad_key = post(url, "getLedgerEntries", json!({ "keys": ["AAAA"] })).await;
    let message = error("getLedgerEntries", &bad_key, INVALID_PARAMS);
    assert_eq!(message, "cannot unmarshal key value AAAA at index 0");
    // Stellar RPC reports this as an internal error; it is the request that is wrong.
    let no_keys = post(url, "getLedgerEntries", json!({ "keys": [] })).await;
    assert!(no_keys.get("error").is_some(), "{no_keys}");
    positional_params_are_refused(url, "getLedgerEntries").await;
}

const SIMULATION: &[(&str, Type, bool)] = &[
    ("latestLedger", Type::Number, REQUIRED),
    ("minResourceFee", Type::String, OPTIONAL),
    ("results", Type::Array, OPTIONAL),
    ("transactionData", Type::String, OPTIONAL),
    ("events", Type::Array, OPTIONAL),
    ("restorePreamble", Type::Object, OPTIONAL),
    ("stateChanges", Type::Array, OPTIONAL),
    ("error", Type::String, OPTIONAL),
];

/// Checks a simulation result against the reference, decoding every XDR field.
fn check_simulation(context: &str, simulation: &Value) {
    check_object(context, simulation, SIMULATION);
    if let Some(data) = simulation.get("transactionData") {
        let data: SorobanTransactionData = xdr("transactionData", data);
        let fee = simulation["minResourceFee"].as_str().unwrap();
        assert_eq!(fee.parse::<i64>().unwrap(), data.resource_fee);
    }
    for result in simulation["results"].as_array().into_iter().flatten() {
        check_object(
            "results[]",
            result,
            &[
                ("xdr", Type::String, REQUIRED),
                ("auth", Type::Array, REQUIRED),
            ],
        );
        xdr::<ScVal>("results[].xdr", &result["xdr"]);
        for auth in result["auth"].as_array().unwrap() {
            xdr::<SorobanAuthorizationEntry>("results[].auth[]", auth);
        }
    }
    for event in simulation["events"].as_array().into_iter().flatten() {
        xdr::<DiagnosticEvent>("events[]", event);
    }
    for change in simulation["stateChanges"].as_array().into_iter().flatten() {
        check_object(
            "stateChanges[]",
            change,
            &[
                ("type", Type::String, REQUIRED),
                ("key", Type::String, REQUIRED),
                ("before", Type::StringOrNull, REQUIRED),
                ("after", Type::StringOrNull, REQUIRED),
            ],
        );
        assert!(["created", "updated", "deleted"].contains(&change["type"].as_str().unwrap()));
    }
    // A preamble needs an archived entry, which the fixture does not have; its shape is covered
    // by the method's unit tests.
    assert!(simulation.get("restorePreamble").is_none());
}

async fn simulate(url: &str, transaction: String) -> Value {
    let params = json!({ "transaction": transaction });
    let simulation = result(
        "simulateTransaction",
        &post(url, "simulateTransaction", params).await,
    );
    check_simulation("simulateTransaction", &simulation);
    simulation
}

async fn simulate_transaction(url: &str) {
    let success = simulate(url, usdc_call("decimals")).await;
    assert!(success.get("error").is_none(), "{success}");
    assert_eq!(
        xdr::<ScVal>("xdr", &success["results"][0]["xdr"]),
        ScVal::U32(7)
    );

    let failure = simulate(url, usdc_call("no_such_function")).await;
    assert!(failure["error"]
        .as_str()
        .unwrap()
        .starts_with("HostError: "));
    for absent in ["results", "transactionData", "minResourceFee"] {
        assert!(failure.get(absent).is_none(), "{absent} in {failure}");
    }

    let extend = ttl_operation(extend(2_000_000), vec![usdc_instance()], vec![]);
    let restore = ttl_operation(restore(), vec![], vec![usdc_instance()]);
    for ttl in [simulate(url, extend).await, simulate(url, restore).await] {
        assert!(ttl.get("transactionData").is_some(), "{ttl}");
        assert!(ttl.get("results").is_none(), "{ttl}");
    }

    // Even a transaction that cannot be read is a result, not a JSON-RPC error.
    let unreadable = simulate(url, "AAAA".into()).await;
    assert_eq!(unreadable["error"], "Could not unmarshal transaction");
    positional_params_are_refused(url, "simulateTransaction").await;
}

#[tokio::test]
async fn get_health_conforms() {
    let (_fixture, url) = offline().await;
    get_health(&url).await;
}

#[tokio::test]
async fn get_network_conforms() {
    let (_fixture, url) = offline().await;
    get_network(&url).await;
}

#[tokio::test]
async fn get_version_info_conforms() {
    let (_fixture, url) = offline().await;
    get_version_info(&url).await;
}

#[tokio::test]
async fn get_latest_ledger_conforms() {
    let (_fixture, url) = offline().await;
    get_latest_ledger(&url).await;
}

#[tokio::test]
async fn get_ledger_entries_conforms() {
    let (_fixture, url) = offline().await;
    get_ledger_entries(&url).await;
}

#[tokio::test]
async fn simulate_transaction_conforms() {
    let (_fixture, url) = offline().await;
    simulate_transaction(&url).await;
}

/// The checks themselves, against Stellar RPC on mainnet.
#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn the_checks_hold_for_mainnet_rpc() {
    let url = mainnet_url();
    get_health(&url).await;
    get_network(&url).await;
    get_version_info(&url).await;
    get_latest_ledger(&url).await;
    get_ledger_entries(&url).await;
    simulate_transaction(&url).await;
}

/// Replaces the fixture with mainnet's latest ledger and every entry the checks read.
#[tokio::test]
#[ignore = "rewrites the fixture from mainnet when PARHELION_RECORD_FIXTURE is set"]
async fn record_the_fixture() {
    if std::env::var_os("PARHELION_RECORD_FIXTURE").is_none() {
        eprintln!("PARHELION_RECORD_FIXTURE is not set; the fixture is left as it is");
        return;
    }
    let latest = call(&mainnet_url(), "getLatestLedger").await;
    let ledger = latest["sequence"].as_u64().unwrap() as u32;
    let _ = fs::remove_dir_all(fixture_dir());
    let url = serve(ForkOptions {
        rpc_url: mainnet_url(),
        pin_ledger: Some(ledger),
        cache_dir: fixture_dir(),
        passphrase: None,
    })
    .await;

    get_health(&url).await;
    get_network(&url).await;
    get_version_info(&url).await;
    get_latest_ledger(&url).await;
    get_ledger_entries(&url).await;
    simulate_transaction(&url).await;
}
