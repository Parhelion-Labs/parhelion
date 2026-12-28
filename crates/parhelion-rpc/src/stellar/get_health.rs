//! `getHealth`: whether the node answers, and which ledgers it serves.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getHealth>

use parhelion_engine::{ForkPoint, LedgerInfo};
use serde::Serialize;
use serde_json::Value;

use super::to_result;
use crate::{Node, RpcError};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    status: &'static str,
    latest_ledger: u32,
    /// Unix seconds, as a string.
    latest_ledger_close_time: String,
    /// The ledger the fork started from: it serves nothing older.
    oldest_ledger: u32,
    oldest_ledger_close_time: String,
    /// Every ledger from the oldest to the latest: the fork keeps them all.
    ledger_retention_window: u32,
}

fn health(latest: &LedgerInfo, oldest: ForkPoint) -> Health {
    Health {
        status: "healthy",
        latest_ledger: latest.sequence_number,
        latest_ledger_close_time: latest.timestamp.to_string(),
        oldest_ledger: oldest.sequence,
        oldest_ledger_close_time: oldest.close_time.to_string(),
        ledger_retention_window: latest.sequence_number.saturating_sub(oldest.sequence) + 1,
    }
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let fork = &node.fork;
    super::no_params(params)?;
    to_result(health(&fork.ledger_info(), fork.fork_point))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn answers_in_the_official_shape() {
        let latest = LedgerInfo {
            sequence_number: 105,
            timestamp: 1_797_900_500,
            ..Default::default()
        };
        let oldest = ForkPoint {
            sequence: 100,
            close_time: 1_797_900_000,
        };

        assert_eq!(
            to_result(health(&latest, oldest)).unwrap(),
            json!({
                "status": "healthy",
                "latestLedger": 105,
                "latestLedgerCloseTime": "1797900500",
                "oldestLedger": 100,
                "oldestLedgerCloseTime": "1797900000",
                "ledgerRetentionWindow": 6,
            })
        );
    }

    #[test]
    fn a_fresh_fork_serves_one_ledger() {
        let latest = LedgerInfo {
            sequence_number: 100,
            timestamp: 7,
            ..Default::default()
        };
        let oldest = ForkPoint {
            sequence: 100,
            close_time: 7,
        };
        assert_eq!(health(&latest, oldest).ledger_retention_window, 1);
    }
}
