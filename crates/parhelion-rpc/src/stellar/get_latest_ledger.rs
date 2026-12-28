//! `getLatestLedger`: the fork's current ledger.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getLatestLedger>
//!
//! Answered from the fork's own ledger, never from the remote: the fork starts at the remote's
//! ledger and then closes its own. The header and close meta are built locally (see
//! `parhelion_engine::ledger`). They must be there and decode: the JavaScript SDK rejects a
//! response without them. `id` is the ledger hash, the SHA-256 of the header.

use parhelion_engine::xdr::{Limits, WriteXdr};
use parhelion_engine::{ledger, LedgerInfo};
use serde::Serialize;
use serde_json::Value;

use super::to_result;
use crate::{Node, RpcError};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LatestLedger {
    /// Hex.
    id: String,
    protocol_version: u32,
    sequence: u32,
    /// Unix seconds, as a string.
    close_time: String,
    /// Base64 `LedgerHeader`.
    header_xdr: String,
    /// Base64 `LedgerCloseMeta`.
    metadata_xdr: String,
}

fn latest_ledger(current: &LedgerInfo) -> Result<LatestLedger, parhelion_engine::Error> {
    let header = ledger::header(current);
    let id = ledger::hash(&header)?;
    let header_xdr = header.to_xdr_base64(Limits::none())?;
    let metadata_xdr = ledger::close_meta(header)?.to_xdr_base64(Limits::none())?;
    Ok(LatestLedger {
        id: hex::encode(id.0),
        protocol_version: current.protocol_version,
        sequence: current.sequence_number,
        close_time: current.timestamp.to_string(),
        header_xdr,
        metadata_xdr,
    })
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let fork = &node.fork;
    super::no_params(params)?;
    let latest = latest_ledger(&fork.ledger_info()).map_err(RpcError::internal)?;
    to_result(latest)
}

#[cfg(test)]
mod tests {
    use parhelion_engine::xdr::{LedgerCloseMeta, LedgerHeader, ReadXdr, TimePoint};

    use super::*;

    fn current() -> LedgerInfo {
        LedgerInfo {
            protocol_version: 30,
            sequence_number: 66_000_000,
            timestamp: 1_797_900_000,
            base_reserve: 5_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn answers_in_the_official_shape() {
        let value = to_result(latest_ledger(&current()).unwrap()).unwrap();

        let object = value.as_object().unwrap();
        let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "closeTime",
                "headerXdr",
                "id",
                "metadataXdr",
                "protocolVersion",
                "sequence"
            ]
        );
        assert_eq!(value["sequence"], 66_000_000);
        assert_eq!(value["protocolVersion"], 30);
        assert_eq!(value["closeTime"], "1797900000");
    }

    #[test]
    fn the_xdr_fields_decode_and_agree_with_the_rest() {
        let latest = latest_ledger(&current()).unwrap();

        let header = LedgerHeader::from_xdr_base64(&latest.header_xdr, Limits::none()).unwrap();
        assert_eq!(header.ledger_seq, 66_000_000);
        assert_eq!(header.scp_value.close_time, TimePoint(1_797_900_000));
        assert_eq!(latest.id, hex::encode(ledger::hash(&header).unwrap().0));

        let LedgerCloseMeta::V2(meta) =
            LedgerCloseMeta::from_xdr_base64(&latest.metadata_xdr, Limits::none()).unwrap()
        else {
            panic!("expected close meta version 2");
        };
        assert_eq!(meta.ledger_header.header, header);
    }

    #[test]
    fn the_id_is_64_hex_digits() {
        let id = latest_ledger(&current()).unwrap().id;
        assert_eq!(id.len(), 64);
        assert!(id
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }
}
