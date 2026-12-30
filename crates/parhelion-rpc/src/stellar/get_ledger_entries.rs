//! `getLedgerEntries`, answered from the fork's three-layer store.
//! Limits and error messages follow Stellar RPC's.
//!
//! Spec: <https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getLedgerEntries>

use parhelion_engine::rpc_url_variable;
use parhelion_engine::xdr::{LedgerKey, Limits, WriteXdr};
use parhelion_state::fetcher::FetchError;
use parhelion_state::store::{Entry, LayeredStore, RemoteSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{decode_xdr, to_result};
use crate::{Node, RpcError};

pub const MAX_KEYS: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    xdr_format: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LedgerEntries {
    entries: Vec<LedgerEntryResult>,
    latest_ledger: u32,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LedgerEntryResult {
    key: String,
    /// `LedgerEntryData`, not a full `LedgerEntry`.
    xdr: String,
    last_modified_ledger_seq: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_until_ledger_seq: Option<u32>,
    ext_xdr: String,
}

/// `url_variable` names the environment variable to suggest when the RPC provider fails.
fn get_ledger_entries<R: RemoteSource>(
    store: &LayeredStore<R>,
    latest_ledger: u32,
    params: Params,
    url_variable: Option<&str>,
) -> Result<LedgerEntries, RpcError> {
    match params.xdr_format.as_deref() {
        None | Some("base64") => {}
        Some("json") => {
            return Err(RpcError::invalid_params(
                "xdrFormat json is not supported yet; use base64",
            ))
        }
        Some(other) => {
            return Err(RpcError::invalid_params(format!(
                "expected 'base64' or 'json' for optional 'xdrFormat', got {other}"
            )))
        }
    }
    if params.keys.is_empty() {
        return Err(RpcError::invalid_params("no keys specified in request"));
    }
    if params.keys.len() > MAX_KEYS {
        return Err(RpcError::invalid_params(format!(
            "key count ({}) exceeds maximum supported ({MAX_KEYS})",
            params.keys.len()
        )));
    }
    let keys = params
        .keys
        .iter()
        .enumerate()
        .map(|(index, key)| decode_key(index, key))
        .collect::<Result<Vec<_>, _>>()?;

    let entries = store.entries(&keys).map_err(|error| match &error {
        FetchError::Remote(remote) => remote
            .provider_message(url_variable)
            .map_or_else(|| RpcError::internal(&error), RpcError::provider),
        _ => RpcError::internal(error),
    })?;

    let entries = keys
        .into_iter()
        .zip(entries)
        .filter_map(|(key, entry)| entry.map(|entry| result(key, entry)))
        .collect::<Result<_, _>>()
        .map_err(RpcError::internal)?;
    Ok(LedgerEntries {
        entries,
        latest_ledger,
    })
}

fn decode_key(index: usize, key: &str) -> Result<LedgerKey, RpcError> {
    let decoded: LedgerKey = decode_xdr(key).map_err(|_| {
        RpcError::invalid_params(format!("cannot unmarshal key value {key} at index {index}"))
    })?;
    if let LedgerKey::Ttl(_) = decoded {
        return Err(RpcError::invalid_params(
            "ledger ttl entries cannot be queried directly",
        ));
    }
    Ok(decoded)
}

fn result(
    key: LedgerKey,
    (entry, live_until_ledger_seq): Entry,
) -> Result<LedgerEntryResult, parhelion_engine::xdr::Error> {
    Ok(LedgerEntryResult {
        key: key.to_xdr_base64(Limits::none())?,
        xdr: entry.data.to_xdr_base64(Limits::none())?,
        last_modified_ledger_seq: entry.last_modified_ledger_seq,
        live_until_ledger_seq,
        ext_xdr: entry.ext.to_xdr_base64(Limits::none())?,
    })
}

pub(super) fn handle(node: &mut Node, params: Option<Value>) -> Result<Value, RpcError> {
    let fork = &node.fork;
    let params = crate::params::<Params>(params)?;
    to_result(get_ledger_entries(
        &fork.store,
        fork.clock.now().sequence,
        params,
        rpc_url_variable(&fork.passphrase),
    )?)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use parhelion_engine::xdr::{
        AccountEntry, AccountId, ContractDataDurability, ContractDataEntry, ContractId,
        ExtensionPoint, Hash, LedgerEntry, LedgerEntryData, LedgerEntryExt, LedgerKeyAccount,
        LedgerKeyContractData, LedgerKeyTtl, PublicKey, ReadXdr, ScAddress, ScVal, Uint256,
    };
    use parhelion_state::fetcher::{FetchError, FetchResult};
    use parhelion_state::rpc::RemoteEntry;
    use serde_json::json;

    use super::*;
    use crate::jsonrpc::{INTERNAL_ERROR, INVALID_PARAMS};

    const LATEST: u32 = 1000;

    #[derive(Default)]
    struct FakeRemote {
        entries: HashMap<LedgerKey, Entry>,
        fail: bool,
        requests: Mutex<Vec<Vec<LedgerKey>>>,
    }

    impl RemoteSource for FakeRemote {
        fn fetch(&self, keys: &[LedgerKey]) -> Vec<FetchResult> {
            self.requests.lock().unwrap().push(keys.to_vec());
            keys.iter()
                .map(|key| {
                    if self.fail {
                        return Err(FetchError::Stopped);
                    }
                    Ok(self
                        .entries
                        .get(key)
                        .map(|(entry, live_until)| RemoteEntry {
                            key: key.clone(),
                            entry: entry.clone(),
                            live_until_ledger_seq: *live_until,
                        }))
                })
                .collect()
        }
    }

    fn remote(entries: impl IntoIterator<Item = (LedgerKey, Entry)>) -> FakeRemote {
        FakeRemote {
            entries: entries.into_iter().collect(),
            ..Default::default()
        }
    }

    fn calls(remote: &FakeRemote) -> usize {
        remote.requests.lock().unwrap().len()
    }

    fn account_id(byte: u8) -> AccountId {
        AccountId(PublicKey::PublicKeyTypeEd25519(Uint256([byte; 32])))
    }

    fn account_key(byte: u8) -> LedgerKey {
        LedgerKey::Account(LedgerKeyAccount {
            account_id: account_id(byte),
        })
    }

    fn account(byte: u8, balance: i64) -> Entry {
        let entry = LedgerEntry {
            last_modified_ledger_seq: 90,
            data: LedgerEntryData::Account(AccountEntry {
                account_id: account_id(byte),
                balance,
                seq_num: 1.into(),
                num_sub_entries: 0,
                inflation_dest: None,
                flags: 0,
                home_domain: Default::default(),
                thresholds: [1, 0, 0, 0].into(),
                signers: Default::default(),
                ext: Default::default(),
            }),
            ext: LedgerEntryExt::V0,
        };
        (entry, None)
    }

    fn data_key(contract: u8) -> LedgerKey {
        LedgerKey::ContractData(LedgerKeyContractData {
            contract: ScAddress::Contract(ContractId(Hash([contract; 32]))),
            key: ScVal::U32(1),
            durability: ContractDataDurability::Persistent,
        })
    }

    fn data(contract: u8, live_until: u32) -> Entry {
        let entry = LedgerEntry {
            last_modified_ledger_seq: 80,
            data: LedgerEntryData::ContractData(ContractDataEntry {
                ext: ExtensionPoint::V0,
                contract: ScAddress::Contract(ContractId(Hash([contract; 32]))),
                key: ScVal::U32(1),
                durability: ContractDataDurability::Persistent,
                val: ScVal::U32(42),
            }),
            ext: LedgerEntryExt::V0,
        };
        (entry, Some(live_until))
    }

    fn b64(value: &impl WriteXdr) -> String {
        value.to_xdr_base64(Limits::none()).unwrap()
    }

    fn request(keys: &[LedgerKey]) -> Params {
        Params {
            keys: keys.iter().map(b64).collect(),
            xdr_format: None,
        }
    }

    fn call<R: RemoteSource>(
        store: &LayeredStore<R>,
        params: Value,
    ) -> Result<LedgerEntries, RpcError> {
        get_ledger_entries(store, LATEST, crate::params(Some(params))?, None)
    }

    fn keys_of(result: &LedgerEntries) -> Vec<LedgerKey> {
        result
            .entries
            .iter()
            .map(|entry| LedgerKey::from_xdr_base64(&entry.key, Limits::none()).unwrap())
            .collect()
    }

    fn key_of((entry, _): &Entry) -> LedgerKey {
        match &entry.data {
            LedgerEntryData::Account(account) => LedgerKey::Account(LedgerKeyAccount {
                account_id: account.account_id.clone(),
            }),
            LedgerEntryData::ContractData(data) => LedgerKey::ContractData(LedgerKeyContractData {
                contract: data.contract.clone(),
                key: data.key.clone(),
                durability: data.durability,
            }),
            other => panic!("no key for {other:?}"),
        }
    }

    #[test]
    fn answers_in_the_official_shape() {
        let remote = remote([account(1, 7), data(2, 5000)].map(|e| (key_of(&e), e)));
        let store = LayeredStore::new(&remote);

        let result = get_ledger_entries(
            &store,
            LATEST,
            request(&[account_key(1), data_key(2)]),
            None,
        );

        let (account_entry, _) = account(1, 7);
        let (data_entry, _) = data(2, 5000);
        assert_eq!(
            to_result(result.unwrap()).unwrap(),
            json!({
                "entries": [
                    {
                        "key": b64(&account_key(1)),
                        "xdr": b64(&account_entry.data),
                        "lastModifiedLedgerSeq": 90,
                        "extXdr": b64(&LedgerEntryExt::V0),
                    },
                    {
                        "key": b64(&data_key(2)),
                        "xdr": b64(&data_entry.data),
                        "lastModifiedLedgerSeq": 80,
                        "liveUntilLedgerSeq": 5000,
                        "extXdr": b64(&LedgerEntryExt::V0),
                    },
                ],
                "latestLedger": LATEST,
            })
        );
    }

    #[test]
    fn five_uncached_keys_take_one_remote_call() {
        let remote = remote((1..=5).map(|byte| (account_key(byte), account(byte, 1))));
        let store = LayeredStore::new(&remote);
        let keys: Vec<_> = (1..=5).map(account_key).collect();

        let result = get_ledger_entries(&store, LATEST, request(&keys), None).unwrap();

        assert_eq!(keys_of(&result), keys);
        assert_eq!(calls(&remote), 1);
    }

    #[test]
    fn a_second_request_is_answered_from_the_cache() {
        let remote = remote([(account_key(1), account(1, 1))]);
        let store = LayeredStore::new(&remote);
        let keys = [account_key(1), account_key(2)];
        get_ledger_entries(&store, LATEST, request(&keys), None).unwrap();

        let result = get_ledger_entries(&store, LATEST, request(&keys), None).unwrap();

        assert_eq!(keys_of(&result), [account_key(1)]);
        assert_eq!(calls(&remote), 1);
    }

    #[test]
    fn a_local_write_shadows_the_remote_without_a_remote_call() {
        let remote = remote([(account_key(1), account(1, 1))]);
        let store = LayeredStore::new(&remote);
        store.write_local(account_key(1), Some(account(1, 999)));

        let result = get_ledger_entries(&store, LATEST, request(&[account_key(1)]), None).unwrap();

        let (local, _) = account(1, 999);
        assert_eq!(result.entries[0].xdr, b64(&local.data));
        assert_eq!(calls(&remote), 0);
    }

    #[test]
    fn a_local_deletion_is_left_out_without_a_remote_call() {
        let remote = remote([(account_key(1), account(1, 1))]);
        let store = LayeredStore::new(&remote);
        store.write_local(account_key(1), None);

        let result = get_ledger_entries(&store, LATEST, request(&[account_key(1)]), None).unwrap();

        assert!(result.entries.is_empty());
        assert_eq!(calls(&remote), 0);
    }

    #[test]
    fn a_missing_key_is_left_out_without_an_error() {
        let remote = remote([(account_key(1), account(1, 1))]);
        let store = LayeredStore::new(&remote);

        let result = get_ledger_entries(
            &store,
            LATEST,
            request(&[account_key(9), account_key(1)]),
            None,
        )
        .unwrap();

        assert_eq!(keys_of(&result), [account_key(1)]);
        assert_eq!(result.latest_ledger, LATEST);
    }

    #[test]
    fn an_archived_entry_keeps_live_until_zero() {
        let remote = remote([(data_key(1), data(1, 0))]);
        let store = LayeredStore::new(&remote);

        let result = get_ledger_entries(&store, LATEST, request(&[data_key(1)]), None).unwrap();

        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].live_until_ledger_seq, Some(0));
        let value = to_result(result).unwrap();
        assert_eq!(value["entries"][0]["liveUntilLedgerSeq"], 0);
    }

    #[test]
    fn no_keys_are_refused_without_a_remote_call() {
        let remote = remote([]);
        for params in [json!({"keys": []}), json!({})] {
            let error = call(&LayeredStore::new(&remote), params).unwrap_err();
            assert_eq!(error.code, INVALID_PARAMS);
            assert_eq!(error.message, "no keys specified in request");
        }
        assert_eq!(calls(&remote), 0);
    }

    #[test]
    fn invalid_base64_names_the_key_and_its_index() {
        let remote = remote([]);
        let good = b64(&account_key(1));

        let error = call(
            &LayeredStore::new(&remote),
            json!({"keys": [good, "not base64!"]}),
        )
        .unwrap_err();

        assert_eq!(error.code, INVALID_PARAMS);
        assert!(
            error
                .message
                .contains("cannot unmarshal key value not base64! at index 1"),
            "{}",
            error.message
        );
        assert_eq!(calls(&remote), 0);
    }

    #[test]
    fn base64_that_is_not_a_ledger_key_is_invalid() {
        let remote = remote([]);
        let error = call(&LayeredStore::new(&remote), json!({"keys": ["AAAAAQ=="]})).unwrap_err();
        assert_eq!(error.code, INVALID_PARAMS);
        assert!(error.message.contains("AAAAAQ=="), "{}", error.message);
    }

    #[test]
    fn a_deeply_nested_key_is_refused_without_overflowing_the_stack() {
        use base64::Engine;

        // Raw XDR: building this key as a Rust value would itself overflow the stack.
        let mut xdr = vec![0, 0, 0, 6, 0, 0, 0, 1];
        xdr.extend([1; 32]);
        for _ in 0..100_000 {
            xdr.extend([0, 0, 0, 16, 0, 0, 0, 1, 0, 0, 0, 1]);
        }
        xdr.extend([0, 0, 0, 1, 0, 0, 0, 1]);
        let key = base64::engine::general_purpose::STANDARD.encode(xdr);
        let remote = remote([]);

        let error = call(&LayeredStore::new(&remote), json!({ "keys": [key] })).unwrap_err();

        assert_eq!(error.code, INVALID_PARAMS);
        assert!(error.message.contains("at index 0"), "{}", error.message);
    }

    #[test]
    fn a_ttl_key_is_refused() {
        let ttl = LedgerKey::Ttl(LedgerKeyTtl {
            key_hash: Hash([1; 32]),
        });
        let remote = remote([]);
        let error = get_ledger_entries(&LayeredStore::new(&remote), LATEST, request(&[ttl]), None)
            .unwrap_err();
        assert_eq!(error.code, INVALID_PARAMS);
        assert!(error
            .message
            .contains("ledger ttl entries cannot be queried directly"));
    }

    #[test]
    fn more_than_200_keys_are_refused() {
        let keys: Vec<_> = (0..=MAX_KEYS).map(|_| account_key(1)).collect();
        let remote = remote([]);
        let error = get_ledger_entries(&LayeredStore::new(&remote), LATEST, request(&keys), None)
            .unwrap_err();
        assert_eq!(error.code, INVALID_PARAMS);
        assert!(error
            .message
            .contains("key count (201) exceeds maximum supported (200)"));
        assert_eq!(calls(&remote), 0);
    }

    #[test]
    fn exactly_200_keys_are_accepted() {
        let keys: Vec<_> = (0..MAX_KEYS).map(|_| account_key(1)).collect();
        let remote = remote([]);
        assert!(
            get_ledger_entries(&LayeredStore::new(&remote), LATEST, request(&keys), None).is_ok()
        );
    }

    #[test]
    fn xdr_format_base64_is_accepted_and_json_is_refused() {
        let remote = remote([]);
        let store = LayeredStore::new(&remote);
        let key = account_key(1).to_xdr_base64(Limits::none()).unwrap();
        assert!(call(&store, json!({"keys": [key], "xdrFormat": "base64"})).is_ok());
        for format in ["json", "yaml"] {
            let error = call(&store, json!({"keys": [key], "xdrFormat": format})).unwrap_err();
            assert_eq!(error.code, INVALID_PARAMS, "{format}");
        }
    }

    #[test]
    fn a_failing_remote_is_an_internal_error() {
        let remote = FakeRemote {
            fail: true,
            ..Default::default()
        };
        let error = get_ledger_entries(
            &LayeredStore::new(&remote),
            LATEST,
            request(&[account_key(1)]),
            None,
        )
        .unwrap_err();
        assert_eq!(error.code, INTERNAL_ERROR);
    }
}
