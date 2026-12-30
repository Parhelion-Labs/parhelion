//! `sendTransaction`: submits a transaction to the fork.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/sendTransaction>
//!
//! The fork applies a valid transaction at once, in a ledger of its own, but answers `PENDING`
//! all the same: on the network the transaction waits for a ledger, and clients are written to
//! poll `getTransaction` for the outcome. Answering with the outcome here would be a difference
//! from mainnet that client code never sees until it breaks. For the same reason `latestLedger`
//! is the ledger the transaction arrived in, not the one it closed.

use parhelion_engine::xdr::{Limits, TransactionEnvelope, WriteXdr};
use parhelion_engine::Outcome;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{check_xdr_format, decode_xdr, engine_error, to_result};
use crate::node::Receipt;
use crate::{Node, RpcError};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    transaction: String,
    #[serde(default)]
    xdr_format: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    /// Base64 `TransactionResult`, when the status is `ERROR`.
    #[serde(skip_serializing_if = "Option::is_none")]
    error_result_xdr: Option<String>,
    status: Status,
    /// Hex.
    hash: String,
    latest_ledger: u32,
    /// Unix seconds, as a string.
    latest_ledger_close_time: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Status {
    Pending,
    Duplicate,
    Error,
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let params = crate::params::<Params>(params)?;
    check_xdr_format(params.xdr_format.as_deref())?;
    let envelope: TransactionEnvelope =
        decode_xdr(&params.transaction).map_err(|error| RpcError {
            data: Some(Value::String(error.to_string())),
            ..RpcError::invalid_params("invalid_xdr")
        })?;
    let fork = &node.fork;
    let hash = fork
        .transaction_hash(&envelope)
        .map_err(|error| engine_error(fork, error))?;
    let received = fork.clock.now();
    let respond = |status, error_result_xdr| {
        to_result(Response {
            error_result_xdr,
            status,
            hash: hex::encode(hash),
            latest_ledger: received.sequence,
            latest_ledger_close_time: received.timestamp.to_string(),
        })
    };

    if node.receipts.contains_key(&hash) {
        return respond(Status::Duplicate, None);
    }
    match fork
        .submit(&envelope)
        .map_err(|error| engine_error(fork, error))?
    {
        Outcome::Rejected(result) => {
            let result = result
                .to_xdr_base64(Limits::none())
                .map_err(RpcError::internal)?;
            respond(Status::Error, Some(result))
        }
        Outcome::Applied(applied) => {
            node.receipts.insert(
                hash,
                Receipt {
                    envelope,
                    applied: *applied,
                },
            );
            respond(Status::Pending, None)
        }
    }
}
