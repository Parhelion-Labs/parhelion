//! `getNetwork`: the passphrase clients sign with, and the protocol version.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getNetwork>
//!
//! The passphrase is the fork's own unless the fork was started with another one. Clients sign
//! with what this returns, so answering with the remote's passphrase would make every
//! transaction signed for the fork valid on the remote network too. There is no friendbot: the
//! field is left out, as the specification allows.

use serde::Serialize;
use serde_json::Value;

use super::to_result;
use crate::{Node, RpcError};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Network<'a> {
    passphrase: &'a str,
    protocol_version: u32,
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let fork = &node.fork;
    super::no_params(params)?;
    to_result(Network {
        passphrase: &fork.passphrase,
        protocol_version: fork.ledger_info().protocol_version,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn answers_in_the_official_shape_without_friendbot() {
        let network = Network {
            passphrase: "Parhelion Fork Network ; mainnet",
            protocol_version: 30,
        };
        assert_eq!(
            to_result(network).unwrap(),
            json!({
                "passphrase": "Parhelion Fork Network ; mainnet",
                "protocolVersion": 30,
            })
        );
    }
}
