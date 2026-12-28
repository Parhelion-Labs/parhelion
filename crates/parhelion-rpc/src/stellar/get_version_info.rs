//! `getVersionInfo`: which server this is, for bug reports.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getVersionInfo>
//!
//! Clients require all five fields, `captiveCoreVersion` included. Parhelion runs no
//! stellar-core, so that field names the Soroban host it runs contracts with instead.

use parhelion_engine::HOST_VERSION;
use serde::Serialize;
use serde_json::Value;

use super::to_result;
use crate::{Node, RpcError};

/// The commit this crate was built from, recorded by the build script.
const COMMIT: &str = env!("PARHELION_COMMIT");
/// That commit's time, UTC, in the format Stellar RPC uses.
const COMMIT_TIME: &str = env!("PARHELION_COMMIT_TIME");

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionInfo {
    version: String,
    commit_hash: &'static str,
    build_timestamp: &'static str,
    captive_core_version: String,
    protocol_version: u32,
}

fn version_info(protocol_version: u32) -> VersionInfo {
    VersionInfo {
        version: format!("parhelion {}", env!("CARGO_PKG_VERSION")),
        commit_hash: COMMIT,
        build_timestamp: COMMIT_TIME,
        captive_core_version: format!("none: soroban-env-host {HOST_VERSION} runs in process"),
        protocol_version,
    }
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let fork = &node.fork;
    super::no_params(params)?;
    to_result(version_info(fork.ledger_info().protocol_version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_in_the_official_shape() {
        let value = to_result(version_info(30)).unwrap();

        let object = value.as_object().unwrap();
        let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "buildTimestamp",
                "captiveCoreVersion",
                "commitHash",
                "protocolVersion",
                "version"
            ]
        );
        for key in [
            "buildTimestamp",
            "captiveCoreVersion",
            "commitHash",
            "version",
        ] {
            assert!(object[key].is_string(), "{key}");
        }
        assert_eq!(value["protocolVersion"], 30);
    }

    #[test]
    fn identifies_parhelion_and_its_host() {
        let info = version_info(30);
        assert_eq!(
            info.version,
            format!("parhelion {}", env!("CARGO_PKG_VERSION"))
        );
        assert!(info.captive_core_version.contains(HOST_VERSION));
        assert!(!info.commit_hash.is_empty());
    }
}
