//! `getTransaction`: the outcome of a transaction sent to the fork.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getTransaction>
//!
//! Answered from the receipts `sendTransaction` stored. The fork's history starts at the ledger
//! it forked from, so that is the oldest ledger it reports. Every field the official server
//! always sends is sent here too, `NOT_FOUND` included, since clients may read any of them.

use parhelion_engine::xdr::{Limits, TransactionMeta, WriteXdr};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{check_xdr_format, to_result};
use crate::node::Receipt;
use crate::{Node, RpcError};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    hash: String,
    #[serde(default)]
    xdr_format: Option<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    latest_ledger: u32,
    /// Unix seconds, as a string, like the other times.
    latest_ledger_close_time: String,
    oldest_ledger: u32,
    oldest_ledger_close_time: String,
    status: &'static str,
    tx_hash: String,
    application_order: i32,
    fee_bump: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    envelope_xdr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_xdr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_meta_xdr: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    diagnostic_events_xdr: Vec<String>,
    events: Events,
    ledger: u32,
    created_at: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Events {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    transaction_events_xdr: Vec<String>,
    /// One list per operation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    contract_events_xdr: Vec<Vec<String>>,
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let params = crate::params::<Params>(params)?;
    check_xdr_format(params.xdr_format.as_deref())?;
    let hash = parse_hash(&params.hash)?;
    let latest = node.fork.clock.now();
    let oldest = node.fork.fork_point;
    let response = Response {
        latest_ledger: latest.sequence,
        latest_ledger_close_time: latest.timestamp.to_string(),
        oldest_ledger: oldest.sequence,
        oldest_ledger_close_time: oldest.close_time.to_string(),
        tx_hash: params.hash,
        ..Default::default()
    };
    let response = match node.receipts.get(&hash) {
        Some(receipt) => found(response, receipt).map_err(RpcError::internal)?,
        None => Response {
            status: "NOT_FOUND",
            created_at: "0".into(),
            ..response
        },
    };
    to_result(response)
}

/// The errors of the official server, word for word.
fn parse_hash(hash: &str) -> Result<[u8; 32], RpcError> {
    if hash.len() / 2 != 32 {
        return Err(RpcError::invalid_params(format!(
            "unexpected hash length ({})",
            hash.len()
        )));
    }
    let mut bytes = [0; 32];
    hex::decode_to_slice(hash, &mut bytes)
        .map_err(|error| RpcError::invalid_params(format!("incorrect hash: {error}")))?;
    Ok(bytes)
}

fn found(response: Response, receipt: &Receipt) -> Result<Response, parhelion_engine::xdr::Error> {
    let applied = &receipt.applied;
    let mut events = Events::default();
    let mut diagnostic_events = Vec::new();
    if let TransactionMeta::V4(meta) = &applied.meta {
        events.contract_events_xdr = meta
            .operations
            .iter()
            .map(|operation| operation.events.iter().map(base64).collect())
            .collect::<Result<_, _>>()?;
        events.transaction_events_xdr = meta.events.iter().map(base64).collect::<Result<_, _>>()?;
        diagnostic_events = meta
            .diagnostic_events
            .iter()
            .map(base64)
            .collect::<Result<_, _>>()?;
    }
    Ok(Response {
        status: if applied.succeeded() {
            "SUCCESS"
        } else {
            "FAILED"
        },
        // One transaction per ledger.
        application_order: 1,
        envelope_xdr: Some(base64(&receipt.envelope)?),
        result_xdr: Some(base64(&applied.result)?),
        result_meta_xdr: Some(base64(&applied.meta)?),
        diagnostic_events_xdr: diagnostic_events,
        events,
        ledger: applied.ledger.sequence,
        created_at: applied.ledger.timestamp.to_string(),
        ..response
    })
}

fn base64(value: &impl WriteXdr) -> Result<String, parhelion_engine::xdr::Error> {
    value.to_xdr_base64(Limits::none())
}
