//! The ledger header and close meta the fork reports for its current ledger.
//!
//! A fork closes its own ledgers, so it has no header from the remote to hand out. Clients still
//! read one: `getLatestLedger` returns the header and the close meta as XDR, and the JavaScript
//! SDK refuses a response without them. So the fork builds them from what it knows: protocol,
//! sequence, close time and reserve. Hashes of things the fork does not keep (transaction sets,
//! the bucket list) are zero, and so are the coin totals.

use sha2::{Digest, Sha256};

use crate::xdr::{
    GeneralizedTransactionSet, Hash, LedgerCloseMeta, LedgerCloseMetaExt, LedgerCloseMetaV2,
    LedgerHeader, LedgerHeaderExt, LedgerHeaderHistoryEntry, LedgerHeaderHistoryEntryExt, Limits,
    StellarValue, StellarValueExt, TimePoint, TransactionSetV1, VecM, WriteXdr,
};
use crate::{Fork, LedgerInfo, Result};

/// Mainnet's base fee in stroops, as its ledger headers carry it.
pub const BASE_FEE: u32 = 100;
/// Mainnet's maximum transaction set size, as its ledger headers carry it.
pub const MAX_TX_SET_SIZE: u32 = 1000;

/// The header of the ledger `ledger` describes.
///
/// The close value uses the basic extension, the one every client version decodes.
pub fn header(ledger: &LedgerInfo) -> LedgerHeader {
    LedgerHeader {
        ledger_version: ledger.protocol_version,
        previous_ledger_hash: Hash([0; 32]),
        scp_value: StellarValue {
            tx_set_hash: Hash([0; 32]),
            close_time: TimePoint(ledger.timestamp),
            upgrades: VecM::default(),
            ext: StellarValueExt::Basic,
        },
        tx_set_result_hash: Hash([0; 32]),
        bucket_list_hash: Hash([0; 32]),
        ledger_seq: ledger.sequence_number,
        total_coins: 0,
        fee_pool: 0,
        inflation_seq: 0,
        id_pool: 0,
        base_fee: BASE_FEE,
        base_reserve: ledger.base_reserve,
        max_tx_set_size: MAX_TX_SET_SIZE,
        skip_list: [Hash([0; 32]), Hash([0; 32]), Hash([0; 32]), Hash([0; 32])],
        ext: LedgerHeaderExt::V0,
    }
}

/// A ledger's hash: the SHA-256 of its header's XDR, as on the network.
pub fn hash(header: &LedgerHeader) -> Result<Hash> {
    let xdr = header.to_xdr(Limits::none())?;
    Ok(Hash(Sha256::digest(xdr).into()))
}

/// The close meta of the ledger with `header`: the header and an empty transaction set.
///
/// Version 2, the version the network emits.
pub fn close_meta(header: LedgerHeader) -> Result<LedgerCloseMeta> {
    let hash = hash(&header)?;
    let previous_ledger_hash = header.previous_ledger_hash.clone();
    Ok(LedgerCloseMeta::V2(LedgerCloseMetaV2 {
        ext: LedgerCloseMetaExt::V0,
        ledger_header: LedgerHeaderHistoryEntry {
            hash,
            header,
            ext: LedgerHeaderHistoryEntryExt::V0,
        },
        tx_set: GeneralizedTransactionSet::V1(TransactionSetV1 {
            previous_ledger_hash,
            phases: VecM::default(),
        }),
        tx_processing: VecM::default(),
        upgrades_processing: VecM::default(),
        scp_info: VecM::default(),
        total_byte_size_of_live_soroban_state: 0,
        evicted_keys: VecM::default(),
    }))
}

impl Fork {
    /// The header of the fork's current ledger.
    pub fn ledger_header(&self) -> LedgerHeader {
        header(&self.ledger_info())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xdr::ReadXdr;

    fn ledger() -> LedgerInfo {
        LedgerInfo {
            protocol_version: 30,
            sequence_number: 66_000_000,
            timestamp: 1_797_900_000,
            base_reserve: 5_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn the_header_carries_the_ledger() {
        let header = header(&ledger());
        assert_eq!(header.ledger_version, 30);
        assert_eq!(header.ledger_seq, 66_000_000);
        assert_eq!(header.scp_value.close_time, TimePoint(1_797_900_000));
        assert_eq!(header.base_reserve, 5_000_000);
        assert_eq!(header.base_fee, BASE_FEE);
    }

    #[test]
    fn the_hash_is_the_sha256_of_the_header_xdr() {
        let header = header(&ledger());
        let xdr = header.to_xdr(Limits::none()).unwrap();
        assert_eq!(hash(&header).unwrap(), Hash(Sha256::digest(xdr).into()));
    }

    #[test]
    fn the_hash_changes_with_the_ledger() {
        let next = LedgerInfo {
            sequence_number: 66_000_001,
            ..ledger()
        };
        assert_ne!(
            hash(&header(&ledger())).unwrap(),
            hash(&header(&next)).unwrap()
        );
    }

    #[test]
    fn the_close_meta_round_trips_and_holds_the_header_and_its_hash() {
        let header = header(&ledger());
        let meta = close_meta(header.clone()).unwrap();

        let xdr = meta.to_xdr_base64(Limits::none()).unwrap();
        let LedgerCloseMeta::V2(decoded) =
            LedgerCloseMeta::from_xdr_base64(xdr, Limits::none()).unwrap()
        else {
            panic!("expected close meta version 2");
        };
        assert_eq!(decoded.ledger_header.header, header);
        assert_eq!(decoded.ledger_header.hash, hash(&header).unwrap());
        assert!(decoded.tx_processing.is_empty());
    }
}
