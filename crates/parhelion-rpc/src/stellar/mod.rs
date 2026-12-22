//! The Stellar RPC methods, one file each, answered from the fork.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods>

mod get_health;
mod get_latest_ledger;
mod get_network;
mod get_version_info;

use parhelion_engine::Fork;
use serde::Serialize;
use serde_json::Value;

use crate::{Methods, RpcError};

/// Every Stellar RPC method the fork answers.
pub fn stellar_methods() -> Methods<Fork> {
    let mut methods = Methods::new();
    methods
        .register("getHealth", get_health::handle)
        .register("getNetwork", get_network::handle)
        .register("getVersionInfo", get_version_info::handle)
        .register("getLatestLedger", get_latest_ledger::handle);
    methods
}

/// A method's result as JSON.
fn to_result(value: impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(RpcError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_the_read_methods() {
        assert_eq!(
            stellar_methods().names(),
            [
                "getHealth",
                "getLatestLedger",
                "getNetwork",
                "getVersionInfo"
            ]
        );
    }
}
