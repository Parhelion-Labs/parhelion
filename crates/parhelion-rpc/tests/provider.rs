//! A failing RPC provider, seen through the server: a call that needs a key the fork has not
//! loaded gets one JSON-RPC error naming the provider and the way out, not an internal error or
//! a failed simulation.

mod common;

use std::str::FromStr;

use parhelion_engine::xdr::{
    ContractDataDurability, LedgerKey, LedgerKeyContractData, ScAddress, ScVal,
};
use parhelion_rpc::PROVIDER_ERROR;
use serde_json::{json, Value};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::{account, b64, call_with, post, recorded_behind, restore, ttl_operation, USDC_ISSUER};

/// A contract instance the recorded ledger does not hold.
fn unrecorded_instance() -> LedgerKey {
    LedgerKey::ContractData(LedgerKeyContractData {
        contract: ScAddress::from_str("CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO")
            .unwrap(),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Persistent,
    })
}

async fn rate_limited_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    server
}

fn expected_message(provider: &MockServer) -> String {
    format!(
        "the RPC provider {} is limiting requests (HTTP 429). Wait and retry, or use another \
         provider: pass --rpc-url <URL> or set PARHELION_MAINNET_RPC_URL",
        provider.uri()
    )
}

fn assert_provider_error(response: &Value, provider: &MockServer) {
    assert!(response.get("result").is_none(), "{response}");
    assert_eq!(response["error"]["code"], PROVIDER_ERROR, "{response}");
    assert_eq!(response["error"]["message"], expected_message(provider));
}

#[tokio::test]
async fn get_ledger_entries_names_a_rate_limited_provider() {
    let provider = rate_limited_provider().await;
    let (_dir, url) = recorded_behind(&provider.uri()).await;

    // What the fork holds is still served.
    let issuer = b64(&account(USDC_ISSUER));
    let result = call_with(&url, "getLedgerEntries", json!({"keys": [issuer]})).await;
    assert_eq!(result["entries"].as_array().unwrap().len(), 1);

    let unrecorded = b64(&unrecorded_instance());
    let response = post(&url, "getLedgerEntries", json!({"keys": [unrecorded]})).await;
    assert_provider_error(&response, &provider);
}

#[tokio::test]
async fn simulate_transaction_names_a_rate_limited_provider() {
    let provider = rate_limited_provider().await;
    let (_dir, url) = recorded_behind(&provider.uri()).await;

    let transaction = ttl_operation(restore(), vec![], vec![unrecorded_instance()]);
    let response = post(
        &url,
        "simulateTransaction",
        json!({"transaction": transaction}),
    )
    .await;
    assert_provider_error(&response, &provider);
}
