//! Funded accounts a fork can start with, so a developer can sign a transaction right away.
//!
//! A fresh keypair has no account on the forked network, so the fork cannot find it and nothing
//! signed by it gets through. These accounts are written to the fork's local state with an XLM
//! balance instead. Their keys come from a fixed seed, so they are the same on every run and can
//! be hard-coded in tests. That also makes them public: they must never hold real funds.

use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};

use crate::xdr::{
    AccountEntry, AccountEntryExt, AccountId, LedgerEntry, LedgerEntryData, LedgerEntryExt,
    PublicKey, SequenceNumber, Uint256,
};
use crate::Fork;

pub const DEV_ACCOUNT_COUNT: usize = 10;

/// 10,000 XLM, in stroops.
pub const DEV_ACCOUNT_BALANCE: i64 = 10_000 * 10_000_000;

pub struct DevAccount {
    key: SigningKey,
}

impl DevAccount {
    /// The dev account number `index`. Its secret key is the SHA-256 of
    /// `parhelion dev account <index>`.
    pub fn new(index: usize) -> Self {
        let seed = Sha256::digest(format!("parhelion dev account {index}"));
        Self {
            key: SigningKey::from_bytes(&seed.into()),
        }
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.key
    }

    pub fn account_id(&self) -> AccountId {
        AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(
            self.key.verifying_key().to_bytes(),
        )))
    }

    /// The public key, `G...`.
    pub fn public_key(&self) -> String {
        self.account_id().to_string()
    }

    /// The secret key, `S...`, as wallets and the stellar CLI import it.
    pub fn secret_key(&self) -> String {
        let key = stellar_strkey::ed25519::PrivateKey(self.key.to_bytes());
        format!("{}", key.as_unredacted())
    }
}

/// Every dev account, in order.
pub fn dev_accounts() -> Vec<DevAccount> {
    (0..DEV_ACCOUNT_COUNT).map(DevAccount::new).collect()
}

impl Fork {
    /// Writes every dev account to the fork's local state with [`DEV_ACCOUNT_BALANCE`]. The
    /// remote is never asked about them.
    pub fn add_dev_accounts(&self) {
        let ledger = self.fork_point.sequence;
        for account in dev_accounts() {
            let entry = LedgerEntry {
                last_modified_ledger_seq: ledger,
                data: LedgerEntryData::Account(AccountEntry {
                    account_id: account.account_id(),
                    balance: DEV_ACCOUNT_BALANCE,
                    // What the network gives an account created in this ledger.
                    seq_num: SequenceNumber(i64::from(ledger) << 32),
                    num_sub_entries: 0,
                    inflation_dest: None,
                    flags: 0,
                    home_domain: Default::default(),
                    thresholds: [1, 0, 0, 0].into(),
                    signers: Default::default(),
                    ext: AccountEntryExt::V0,
                }),
                ext: LedgerEntryExt::V0,
            };
            self.store.write_local(entry.to_key(), Some((entry, None)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::test_fork::{self, LEDGER};
    use crate::xdr::{LedgerKey, LedgerKeyAccount};

    #[test]
    fn the_keys_are_fixed() {
        // Hard-coded so a change to the derivation, which would break every user's scripts, fails.
        let first = DevAccount::new(0);
        assert_eq!(
            first.public_key(),
            "GCW2XD3DMRVHEHZKMFRW7QF3XUNPIDMR6EAD4N5IU5Q4QBC6KDJ7ZQ6I"
        );
        assert_eq!(
            first.secret_key(),
            "SATMJZDRBEXU64QLC5XLU56MF3E7UBTORAE5VGKN6HJIAEMIJIPUTZ2O"
        );
        let last = DevAccount::new(DEV_ACCOUNT_COUNT - 1);
        assert_eq!(
            last.public_key(),
            "GDKJMI44C34OJB7IFO7Q7Y3KOJWXO7ZJ5FPTRFCGKPW63KWCFJXGTGQN"
        );
        let keys: HashSet<_> = dev_accounts().iter().map(DevAccount::secret_key).collect();
        assert_eq!(keys.len(), DEV_ACCOUNT_COUNT);
    }

    #[test]
    fn the_secret_key_signs_for_the_public_key() {
        let account = DevAccount::new(3);
        let secret: stellar_strkey::ed25519::PrivateKey = account.secret_key().parse().unwrap();
        let key = SigningKey::from_bytes(&secret.0);
        assert_eq!(key.verifying_key(), account.signing_key().verifying_key());
    }

    #[test]
    fn every_dev_account_is_funded_on_the_fork() {
        let (fork, requests) = test_fork::fork_with([]);
        fork.add_dev_accounts();

        let keys: Vec<_> = dev_accounts()
            .iter()
            .map(|account| {
                LedgerKey::Account(LedgerKeyAccount {
                    account_id: account.account_id(),
                })
            })
            .collect();
        for entry in fork.store.entries(&keys).unwrap() {
            let Some((entry, None)) = entry else {
                panic!("missing account or unexpected TTL: {entry:?}");
            };
            let LedgerEntryData::Account(account) = entry.data else {
                panic!("not an account: {:?}", entry.data);
            };
            assert_eq!(account.balance, DEV_ACCOUNT_BALANCE);
            assert_eq!(account.seq_num.0, i64::from(LEDGER) << 32);
        }
        assert!(requests.lock().unwrap().is_empty());
    }
}
