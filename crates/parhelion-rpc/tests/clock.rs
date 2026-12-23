//! The read methods report the fork's ledger clock, on the recorded mainnet ledger, offline.

mod common;

use std::time::Duration;

use parhelion_engine::xdr::{LedgerHeader, Limits, ReadXdr};
use serde_json::{json, Value};

use common::{b64, call, call_with, fixture_ledger, offline, usdc_call, usdc_instance};

async fn sequence(url: &str) -> u64 {
    call(url, "getLatestLedger").await["sequence"]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn without_a_block_time_the_ledger_stays_put() {
    let (_fixture, url) = offline(None).await;

    let before = sequence(&url).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(before, u64::from(fixture_ledger()));
    assert_eq!(sequence(&url).await, before);
}

#[tokio::test]
async fn with_a_block_time_every_method_reports_the_moving_ledger() {
    let (_fixture, url) = offline(Some(Duration::from_millis(100))).await;
    let start = u64::from(fixture_ledger());

    tokio::time::sleep(Duration::from_millis(350)).await;
    let latest = call(&url, "getLatestLedger").await;
    let now = latest["sequence"].as_u64().unwrap();

    assert!(now >= start + 3, "{now}");
    let header =
        LedgerHeader::from_xdr_base64(latest["headerXdr"].as_str().unwrap(), Limits::none())
            .unwrap();
    assert_eq!(u64::from(header.ledger_seq), now);
    assert_eq!(
        latest["closeTime"].as_str().unwrap(),
        header.scp_value.close_time.0.to_string()
    );

    // Later calls see the same ledger or a later one, never an earlier one.
    let health = call(&url, "getHealth").await;
    assert!(health["latestLedger"].as_u64().unwrap() >= now);
    assert_eq!(health["oldestLedger"].as_u64().unwrap(), start);
    let entries = json!({ "keys": [b64(&usdc_instance())] });
    let entries = call_with(&url, "getLedgerEntries", entries).await;
    assert!(entries["latestLedger"].as_u64().unwrap() >= now);
    let simulation = json!({ "transaction": usdc_call("decimals") });
    let simulation: Value = call_with(&url, "simulateTransaction", simulation).await;
    assert!(simulation.get("error").is_none(), "{simulation}");
    assert!(simulation["latestLedger"].as_u64().unwrap() >= now);
}
