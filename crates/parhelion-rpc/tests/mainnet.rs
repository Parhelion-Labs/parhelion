//! The server on a real fork of mainnet. Ignored by default; run with
//! `cargo test -p parhelion-rpc -- --ignored`. Override the endpoint with
//! `PARHELION_MAINNET_RPC_URL`.

mod common;

use parhelion_engine::xdr::{
    ContractExecutable, LedgerEntryData, Limits, ReadXdr, ScVal, SorobanTransactionData,
};
use parhelion_engine::{ForkOptions, MAINNET_PASSPHRASE};
use parhelion_rpc::{Methods, Node};
use serde_json::json;

use common::{
    add_holder, b64, call, call_with, extend, holder_transfer, mainnet_url, missing_key, restore,
    serve_seeded, shape, ttl_operation, usdc_call, usdc_instance,
};

fn fork_options() -> ForkOptions {
    ForkOptions {
        rpc_url: mainnet_url(),
        pin_ledger: None,
        // Only a pinned fork writes to disk.
        cache_dir: std::env::temp_dir(),
        passphrase: None,
        block_time: None,
        dev_accounts: false,
        on_fetch: None,
    }
}

/// A server on a fresh fork of mainnet.
async fn serve() -> String {
    common::serve(fork_options()).await
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn serves_calls_from_a_fork_created_on_the_worker_thread() {
    let mut methods = Methods::<Node>::new();
    methods.register("protocolVersion", |node, _| {
        Ok(json!(node.fork.ledger_info().protocol_version))
    });
    let url = common::serve_methods(fork_options(), methods).await;

    let protocol = call(&url, "protocolVersion").await.as_u64().unwrap();

    assert!(protocol >= 30, "{protocol}");
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn the_read_methods_answer_with_the_same_fields_as_mainnet_rpc() {
    let fork = serve().await;
    let mainnet = mainnet_url();

    for method in [
        "getHealth",
        "getNetwork",
        "getVersionInfo",
        "getLatestLedger",
    ] {
        let ours = call(&fork, method).await;
        let mut theirs = shape(&call(&mainnet, method).await);
        // Fields Stellar RPC 30.1 added to getVersionInfo, which the reference does not list.
        for field in ["methods", "limits", "retention"] {
            theirs.remove(field);
        }
        assert_eq!(shape(&ours), theirs, "{method}");
    }
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn the_fork_reports_its_own_passphrase_and_its_own_ledger() {
    let fork = serve().await;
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
    let fork = serve().await;
    let instance = b64(&usdc_instance());
    let missing = b64(&missing_key());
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

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn simulate_transaction_agrees_with_mainnet_on_a_usdc_call() {
    let fork = serve().await;
    let params = json!({ "transaction": usdc_call("decimals") });

    let ours = call_with(&fork, "simulateTransaction", params.clone()).await;
    let theirs = call_with(&mainnet_url(), "simulateTransaction", params).await;

    assert!(ours.get("error").is_none(), "{ours}");
    for field in ["transactionData", "minResourceFee", "results"] {
        assert_eq!(ours[field], theirs[field], "{field}");
    }
    assert_eq!(shape(&ours), shape(&theirs));
    assert!(ours.get("restorePreamble").is_none());
    let latest = call(&fork, "getLatestLedger").await;
    assert_eq!(ours["latestLedger"], latest["sequence"]);
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn a_failing_simulation_is_a_result_with_an_error() {
    let fork = serve().await;
    let params = json!({ "transaction": usdc_call("no_such_function") });

    let ours = call_with(&fork, "simulateTransaction", params.clone()).await;
    let theirs = call_with(&mainnet_url(), "simulateTransaction", params).await;

    assert_eq!(ours["error"], theirs["error"]);
    assert!(ours["error"].as_str().unwrap().starts_with("HostError: "));
    assert!(!ours["events"].as_array().unwrap().is_empty());
    assert!(ours.get("results").is_none());
    assert!(ours["latestLedger"].as_u64().unwrap() > 0);
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn extending_the_usdc_instance_agrees_with_mainnet() {
    let fork = serve().await;
    let instance = b64(&usdc_instance());
    let entries = call_with(&fork, "getLedgerEntries", json!({ "keys": [instance] })).await;
    let ledger = entries["latestLedger"].as_u64().unwrap() as u32;
    let live_until = entries["entries"][0]["liveUntilLedgerSeq"]
        .as_u64()
        .unwrap() as u32;
    // Past the current TTL, or the simulation leaves the entry out.
    let extend_to = live_until - ledger + 10_000;
    let params = |extend_to| json!({ "transaction": ttl_operation(extend(extend_to), vec![usdc_instance()], vec![]) });

    let theirs = call_with(&mainnet_url(), "simulateTransaction", params(extend_to)).await;
    // The rent depends on the ledger the entry is extended to, and mainnet may have moved on.
    let ahead = theirs["latestLedger"].as_u64().unwrap() as u32 - ledger;
    let ours = call_with(&fork, "simulateTransaction", params(extend_to + ahead)).await;

    assert!(ours.get("error").is_none(), "{ours}");
    for field in ["transactionData", "minResourceFee"] {
        assert_eq!(ours[field], theirs[field], "{field}");
    }
    assert_eq!(shape(&ours), shape(&theirs));
    assert!(ours.get("restorePreamble").is_none());
    let data = SorobanTransactionData::from_xdr_base64(
        ours["transactionData"].as_str().unwrap(),
        Limits::none(),
    )
    .unwrap();
    assert_eq!(
        data.resources.footprint.read_only.to_vec(),
        vec![usdc_instance()]
    );
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn restoring_a_live_entry_agrees_with_mainnet() {
    let fork = serve().await;
    let params = json!({ "transaction": ttl_operation(restore(), vec![], vec![usdc_instance()]) });

    let ours = call_with(&fork, "simulateTransaction", params.clone()).await;
    let theirs = call_with(&mainnet_url(), "simulateTransaction", params).await;

    assert!(ours.get("error").is_none(), "{ours}");
    for field in ["transactionData", "minResourceFee"] {
        assert_eq!(ours[field], theirs[field], "{field}");
    }
    assert_eq!(shape(&ours), shape(&theirs));
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn a_transaction_sent_to_a_mainnet_fork_is_pending_then_successful() {
    let url = serve_seeded(fork_options(), add_holder).await;
    let envelope = holder_transfer(&url, 250, 2).await;

    let sent = call_with(&url, "sendTransaction", json!({"transaction": envelope})).await;

    assert_eq!(sent["status"], "PENDING", "{sent}");
    let receipt = call_with(&url, "getTransaction", json!({"hash": sent["hash"]})).await;
    assert_eq!(receipt["status"], "SUCCESS", "{receipt}");
    assert_eq!(
        receipt["ledger"],
        sent["latestLedger"].as_u64().unwrap() + 1
    );
}
