//! What the worker owns: the fork, and a receipt for each transaction applied to it.

use std::collections::HashMap;

use parhelion_engine::xdr::TransactionEnvelope;
use parhelion_engine::{Applied, Fork};

pub struct Node {
    pub fork: Fork,
    /// By transaction hash. Kept for the life of the process only.
    pub(crate) receipts: HashMap<[u8; 32], Receipt>,
}

impl Node {
    pub fn new(fork: Fork) -> Self {
        Self {
            fork,
            receipts: HashMap::new(),
        }
    }
}

/// A transaction the fork applied, as `getTransaction` reports it.
pub(crate) struct Receipt {
    pub envelope: TransactionEnvelope,
    pub applied: Applied,
}
