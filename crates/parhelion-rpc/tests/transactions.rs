//! `sendTransaction` and `getTransaction` driven the way a client drives them: simulate, sign,
//! send, then poll. The fork is the recorded mainnet ledger, with a local account holding USDC.

mod common;

use std::str::FromStr;

use parhelion_engine::invoke_contract;
use parhelion_engine::xdr::{
    AccountId, Asset, Int128Parts, InvokeHostFunctionOp, LedgerEntryData, Limits, OperationBody,
    PaymentOp, ReadXdr, ScAddress, ScVal, TransactionMeta, TransactionResult,
    TransactionResultResult,
};
use serde_json::{json, Value};

use common::{
    b64, call, call_with, holder, holder_transaction, holder_transfer, holder_usdc,
    offline_with_holder, post, sign, unsigned, HOLDER_USDC, USDC_ISSUER, USDC_SAC,
};

async fn send(url: &str, envelope: &str) -> Value {
    call_with(url, "sendTransaction", json!({"transaction": envelope})).await
}

async fn get(url: &str, hash: &Value) -> Value {
    call_with(url, "getTransaction", json!({"hash": hash})).await
}

async fn latest_ledger(url: &str) -> u64 {
    call(url, "getLatestLedger").await["sequence"]
        .as_u64()
        .unwrap()
}

/// The holder's USDC balance, from `getLedgerEntries`.
async fn usdc_entry(url: &str) -> i64 {
    let entries = call_with(
        url,
        "getLedgerEntries",
        json!({"keys": [b64(&holder_usdc())]}),
    )
    .await;
    let data = LedgerEntryData::from_xdr_base64(
        entries["entries"][0]["xdr"].as_str().unwrap(),
        Limits::none(),
    )
    .unwrap();
    let LedgerEntryData::Trustline(trustline) = data else {
        panic!("{data:?}");
    };
    trustline.balance
}

/// The holder's USDC balance, from a simulation of the contract's `balance`.
async fn usdc_balance(url: &str) -> i64 {
    let address = ScVal::Address(ScAddress::Account(holder()));
    let call = OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
        host_function: invoke_contract(
            ScAddress::from_str(USDC_SAC).unwrap(),
            "balance",
            vec![address],
        )
        .unwrap(),
        auth: Default::default(),
    });
    let transaction = unsigned(holder_transaction(call, 2));
    let simulation = call_with(
        url,
        "simulateTransaction",
        json!({"transaction": transaction}),
    )
    .await;
    let value: ScVal = decode(&simulation["results"][0]["xdr"]);
    let ScVal::I128(Int128Parts { hi: 0, lo }) = value else {
        panic!("{value:?}");
    };
    lo as i64
}

/// The fields of a result, sorted.
fn fields(result: &Value) -> Vec<&str> {
    let mut fields: Vec<_> = result
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    fields
}

fn decode<T: ReadXdr>(value: &Value) -> T {
    T::from_xdr_base64(value.as_str().unwrap(), Limits::none()).unwrap()
}

#[tokio::test]
async fn a_sent_transaction_is_pending_then_successful() {
    let (_fixture, url) = offline_with_holder().await;
    let envelope = holder_transfer(&url, 250, 2).await;
    let before = latest_ledger(&url).await;

    let sent = send(&url, &envelope).await;

    assert_eq!(sent["status"], "PENDING", "{sent}");
    assert_eq!(sent["hash"].as_str().unwrap().len(), 64);
    assert_eq!(sent["latestLedger"], before, "the ledger it arrived in");
    assert!(sent.get("errorResultXdr").is_none());
    let receipt = get(&url, &sent["hash"]).await;
    assert_eq!(receipt["status"], "SUCCESS", "{receipt}");
    // The fields mainnet RPC answers a Soroban transaction with, plus the diagnostic events a
    // server with them enabled adds.
    assert_eq!(
        fields(&receipt),
        [
            "applicationOrder",
            "createdAt",
            "diagnosticEventsXdr",
            "envelopeXdr",
            "events",
            "feeBump",
            "latestLedger",
            "latestLedgerCloseTime",
            "ledger",
            "oldestLedger",
            "oldestLedgerCloseTime",
            "resultMetaXdr",
            "resultXdr",
            "status",
            "txHash"
        ]
    );
    assert_eq!(receipt["ledger"], before + 1);
    assert_eq!(receipt["txHash"], sent["hash"]);
    assert_eq!(receipt["envelopeXdr"], envelope);
    let result: TransactionResult = decode(&receipt["resultXdr"]);
    assert!(matches!(
        result.result,
        TransactionResultResult::TxSuccess(_)
    ));
    let TransactionMeta::V4(meta) = decode(&receipt["resultMetaXdr"]) else {
        panic!("not meta v4");
    };
    assert_eq!(meta.operations.len(), 1);
    assert_eq!(
        receipt["events"]["contractEventsXdr"][0]
            .as_array()
            .unwrap()
            .len(),
        1,
        "the transfer event"
    );
    assert_eq!(latest_ledger(&url).await, before + 1);
}

#[tokio::test]
async fn the_new_balance_shows_in_get_ledger_entries_and_a_new_simulation() {
    let (_fixture, url) = offline_with_holder().await;
    assert_eq!(usdc_balance(&url).await, HOLDER_USDC);

    let sent = send(&url, &holder_transfer(&url, 250, 2).await).await;

    assert_eq!(get(&url, &sent["hash"]).await["status"], "SUCCESS");
    assert_eq!(usdc_entry(&url).await, HOLDER_USDC - 250);
    assert_eq!(usdc_balance(&url).await, HOLDER_USDC - 250);
}

#[tokio::test]
async fn a_failing_call_is_failed_and_changes_no_contract_state() {
    let (_fixture, url) = offline_with_holder().await;
    // Both simulated now; once the first is applied the holder no longer has enough for the
    // second.
    let first = holder_transfer(&url, HOLDER_USDC * 3 / 5, 2).await;
    let second = holder_transfer(&url, HOLDER_USDC * 3 / 5, 3).await;
    send(&url, &first).await;
    let before = latest_ledger(&url).await;

    let sent = send(&url, &second).await;

    assert_eq!(sent["status"], "PENDING", "only the receipt tells");
    let receipt = get(&url, &sent["hash"]).await;
    assert_eq!(receipt["status"], "FAILED", "{receipt}");
    assert_eq!(receipt["ledger"], before + 1);
    let result: TransactionResult = decode(&receipt["resultXdr"]);
    assert!(matches!(
        result.result,
        TransactionResultResult::TxFailed(_)
    ));
    assert_eq!(usdc_entry(&url).await, HOLDER_USDC - HOLDER_USDC * 3 / 5);
}

#[tokio::test]
async fn an_unknown_hash_is_not_found() {
    let (_fixture, url) = offline_with_holder().await;

    let receipt = get(&url, &json!("ab".repeat(32))).await;

    assert_eq!(receipt["status"], "NOT_FOUND");
    assert_eq!(receipt["txHash"], "ab".repeat(32));
    // What mainnet RPC answers for an unknown hash.
    assert_eq!(
        fields(&receipt),
        [
            "applicationOrder",
            "createdAt",
            "events",
            "feeBump",
            "latestLedger",
            "latestLedgerCloseTime",
            "ledger",
            "oldestLedger",
            "oldestLedgerCloseTime",
            "status",
            "txHash"
        ]
    );
    assert_eq!(receipt["events"], json!({}));
    assert_eq!(receipt["createdAt"], "0");
}

#[tokio::test]
async fn sending_the_same_transaction_twice_is_a_duplicate() {
    let (_fixture, url) = offline_with_holder().await;
    let envelope = holder_transfer(&url, 250, 2).await;
    let first = send(&url, &envelope).await;
    let ledger = latest_ledger(&url).await;

    let again = send(&url, &envelope).await;

    assert_eq!(again["status"], "DUPLICATE");
    assert_eq!(again["hash"], first["hash"]);
    assert_eq!(latest_ledger(&url).await, ledger);
    assert_eq!(usdc_entry(&url).await, HOLDER_USDC - 250);
}

#[tokio::test]
async fn an_invalid_transaction_is_an_error_with_its_result_and_no_receipt() {
    let (_fixture, url) = offline_with_holder().await;
    let envelope = holder_transfer(&url, 250, 3).await;
    let ledger = latest_ledger(&url).await;

    let sent = send(&url, &envelope).await;

    assert_eq!(sent["status"], "ERROR", "{sent}");
    let result: TransactionResult = decode(&sent["errorResultXdr"]);
    assert_eq!(result.result, TransactionResultResult::TxBadSeq);
    assert_eq!(get(&url, &sent["hash"]).await["status"], "NOT_FOUND");
    assert_eq!(latest_ledger(&url).await, ledger);
}

#[tokio::test]
async fn a_classic_operation_is_refused_as_out_of_scope() {
    let (_fixture, url) = offline_with_holder().await;
    let payment = OperationBody::Payment(PaymentOp {
        destination: AccountId::from_str(USDC_ISSUER).unwrap().into(),
        asset: Asset::Native,
        amount: 1,
    });
    let envelope = sign(&url, holder_transaction(payment, 2)).await;

    let body = post(&url, "sendTransaction", json!({"transaction": envelope})).await;

    assert_eq!(body["error"]["code"], -32602, "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("classic operations are out of scope"),
        "{message}"
    );
}
