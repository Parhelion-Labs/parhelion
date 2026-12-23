//! The Stellar RPC methods, one file each, answered from the fork.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods>

mod get_health;
mod get_latest_ledger;
mod get_ledger_entries;
mod get_network;
mod get_version_info;
mod simulate_transaction;

use parhelion_engine::xdr::{Limits, ReadXdr};
use parhelion_engine::Fork;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Methods, RpcError};

/// Every Stellar RPC method the fork answers.
pub fn stellar_methods() -> Methods<Fork> {
    let mut methods = Methods::new();
    methods
        .register("getHealth", get_health::handle)
        .register("getNetwork", get_network::handle)
        .register("getVersionInfo", get_version_info::handle)
        .register("getLatestLedger", get_latest_ledger::handle)
        .register("getLedgerEntries", get_ledger_entries::handle)
        .register("simulateTransaction", simulate_transaction::handle);
    methods
}

/// stellar-core's limit. Decoding is recursive: without a limit, one deeply nested value
/// overflows the worker's stack and aborts the server.
const XDR_DEPTH_LIMIT: u32 = 500;

fn decode_xdr<T: ReadXdr>(base64: &str) -> Result<T, parhelion_engine::xdr::Error> {
    let limits = Limits {
        depth: XDR_DEPTH_LIMIT,
        len: base64.len(),
    };
    T::from_xdr_base64(base64, limits)
}

/// Checks the params of a method that takes none: unknown names are ignored, positional params
/// are refused, as on Stellar RPC.
fn no_params(params: Option<Value>) -> Result<(), RpcError> {
    #[derive(Deserialize)]
    struct NoParams {}
    crate::params::<NoParams>(params).map(|_| ())
}

/// A method's result as JSON.
fn to_result(value: impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(RpcError::internal)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_method_without_params_ignores_names_and_refuses_positions() {
        assert!(no_params(None).is_ok());
        assert!(no_params(Some(json!({"unknown": 1}))).is_ok());
        assert_eq!(no_params(Some(json!([]))).unwrap_err().code, -32602);
    }

    #[test]
    fn registers_the_read_methods() {
        assert_eq!(
            stellar_methods().names(),
            [
                "getHealth",
                "getLatestLedger",
                "getLedgerEntries",
                "getNetwork",
                "getVersionInfo",
                "simulateTransaction"
            ]
        );
    }
}
