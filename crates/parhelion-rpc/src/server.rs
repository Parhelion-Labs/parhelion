//! The HTTP side: `POST /` carries JSON-RPC 2.0, single requests or batches.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response as HttpResponse};
use axum::routing::post;
use axum::{Json, Router};
use tokio::net::TcpListener;
use tower_http::cors::{Any, CorsLayer};

use crate::jsonrpc::{self, Body, Parsed, Response};
use crate::{Result, Worker};

/// Loopback only: the fork is a local development tool and is never exposed by default.
pub const DEFAULT_HOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// The port a local Stellar RPC usually listens on.
pub const DEFAULT_PORT: u16 = 8000;

/// Where the server listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerOptions {
    pub host: IpAddr,
    /// `0` picks a free port; [`Server::local_addr`] tells which.
    pub port: u16,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST,
            port: DEFAULT_PORT,
        }
    }
}

impl ServerOptions {
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port)
    }
}

/// A bound server, ready to [`run`](Self::run).
pub struct Server {
    listener: TcpListener,
    worker: Worker,
}

impl Server {
    /// Binds the listening socket. Calls go to `worker`.
    pub async fn bind(options: ServerOptions, worker: Worker) -> Result<Self> {
        let listener = TcpListener::bind(options.addr()).await?;
        Ok(Self { listener, worker })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until `shutdown` completes, then stops accepting connections and finishes the
    /// requests in flight.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        axum::serve(self.listener, router(self.worker))
            .with_graceful_shutdown(shutdown)
            .await?;
        Ok(())
    }
}

/// Completes on Ctrl-C. If the signal handler cannot be installed it never completes, so the
/// server keeps running rather than stopping at once.
pub async fn shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn router(worker: Worker) -> Router {
    // Browser dapps are served from another origin (a dev server on localhost:3000, say), so the
    // browser asks permission first with a CORS preflight. Any origin is allowed: the server
    // only listens on loopback unless told otherwise.
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::POST])
        .allow_headers(Any);
    Router::new()
        .route("/", post(handle))
        .with_state(worker)
        .layer(cors)
}

/// JSON-RPC errors are answered with HTTP 200 and an `error` member, as the specification and
/// Stellar RPC do. A body made only of notifications gets no content.
async fn handle(State(worker): State<Worker>, body: Bytes) -> HttpResponse {
    match jsonrpc::parse(&body) {
        Body::Invalid(response) => Json(response).into_response(),
        Body::Single(call) => match answer(&worker, call).await {
            Some(response) => Json(response).into_response(),
            None => StatusCode::NO_CONTENT.into_response(),
        },
        Body::Batch(calls) => {
            let mut responses = Vec::with_capacity(calls.len());
            for call in calls {
                responses.extend(answer(&worker, call).await);
            }
            if responses.is_empty() {
                StatusCode::NO_CONTENT.into_response()
            } else {
                Json(responses).into_response()
            }
        }
    }
}

/// Runs a valid call on the worker. `None` for a notification, which is run but not answered.
async fn answer(worker: &Worker, call: Parsed) -> Option<Response> {
    let call = match call {
        Ok(call) => call,
        Err(invalid) => return Some(*invalid),
    };
    let outcome = worker.call(call.method, call.params).await;
    call.id.map(|id| Response::new(id, outcome))
}
