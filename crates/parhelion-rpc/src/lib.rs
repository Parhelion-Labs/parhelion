//! Stellar RPC server for a Parhelion fork.
//!
//! JSON-RPC 2.0 over HTTP `POST /`, the transport every Stellar tool already speaks.
//!
//! The fork lives on one dedicated thread, the [`Worker`], inside a [`Node`] that also keeps the
//! receipts of the transactions sent to it. The Soroban host is single threaded
//! (the fork shares its store with the host through an `Rc`) and it blocks while the store
//! fetches entries from the remote. Running it inside an HTTP handler would stall or deadlock the
//! runtime that serves requests. So handlers never touch the fork: they send each call to the
//! worker and await its answer. The worker handles calls one at a time, in arrival order, which
//! also gives writes a clear order.
//!
//! Each RPC method is a [`Handler`] registered in a [`Methods`] table. [`stellar_methods`] is the
//! table of the Stellar RPC methods the fork answers.

mod jsonrpc;
mod methods;
mod node;
mod server;
mod stellar;
mod worker;

pub use jsonrpc::{RpcError, PROVIDER_ERROR};
pub use methods::{params, Handler, Methods};
pub use node::Node;
pub use server::{shutdown_signal, CallRecord, Server, ServerOptions, DEFAULT_HOST, DEFAULT_PORT};
pub use stellar::stellar_methods;
pub use worker::{spawn_fork, Worker, WORKER_THREAD_NAME};

/// Any error, boxed so it can cross threads.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Errors of this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The state the worker serves could not be created, for example because the remote RPC is
    /// unreachable.
    #[error("could not start the fork: {0}")]
    Start(#[source] BoxError),
    /// The worker thread could not be spawned, or the server could not bind or serve.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
