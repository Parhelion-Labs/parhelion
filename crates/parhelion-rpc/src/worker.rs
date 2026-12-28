//! The worker: one thread that owns the fork and answers RPC calls one at a time.
//!
//! The fork cannot move between threads (it shares its store with the host through an `Rc`) and
//! the host blocks while the store fetches from the remote. So the fork is created on this thread
//! and never leaves it. HTTP handlers reach it through a channel: they send a call with a reply
//! channel and await the answer, which never blocks the runtime serving HTTP.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::thread;

use parhelion_engine::{Fork, ForkOptions};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::{BoxError, Error, Methods, Node, Result, RpcError};

/// Name of the worker thread, as it shows in panics and debuggers.
pub const WORKER_THREAD_NAME: &str = "parhelion-fork";

struct Call {
    method: String,
    params: Option<Value>,
    reply: oneshot::Sender<Result<Value, RpcError>>,
}

/// Handle to the worker thread. Cheap to clone. The thread stops once every handle is dropped
/// and the calls already queued are answered.
#[derive(Clone)]
pub struct Worker {
    calls: mpsc::UnboundedSender<Call>,
}

impl Worker {
    /// Starts the worker thread. `start` runs on that thread and creates the state the methods
    /// work on, so the state never has to cross threads. Returns once the state exists, or with
    /// [`Error::Start`] if `start` failed.
    pub async fn spawn<S, F, E>(start: F, methods: Methods<S>) -> Result<Self>
    where
        S: 'static,
        F: FnOnce() -> Result<S, E> + Send + 'static,
        E: Into<BoxError>,
    {
        let (calls, mut queue) = mpsc::unbounded_channel::<Call>();
        let (ready, started) = oneshot::channel::<Result<(), BoxError>>();

        thread::Builder::new()
            .name(WORKER_THREAD_NAME.into())
            .spawn(move || {
                let mut state = match start() {
                    Ok(state) => state,
                    Err(error) => {
                        let _ = ready.send(Err(error.into()));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));

                while let Some(call) = queue.blocking_recv() {
                    // A panicking method answers with an internal error instead of taking every
                    // later call down with the thread.
                    let answer = panic::catch_unwind(AssertUnwindSafe(|| {
                        methods.call(&mut state, &call.method, call.params)
                    }))
                    .unwrap_or_else(|payload| {
                        Err(RpcError::internal(format!(
                            "{} panicked: {}",
                            call.method,
                            panic_message(payload.as_ref())
                        )))
                    });
                    // The caller may have gone away; nothing to do then.
                    let _ = call.reply.send(answer);
                }
            })?;

        match started.await {
            Ok(Ok(())) => Ok(Self { calls }),
            Ok(Err(error)) => Err(Error::Start(error)),
            Err(_) => Err(Error::Start(
                "the worker thread stopped while starting".into(),
            )),
        }
    }

    /// Runs `method` on the worker and returns its answer. Waits for the calls queued before it.
    pub async fn call(&self, method: String, params: Option<Value>) -> Result<Value, RpcError> {
        let (reply, answer) = oneshot::channel();
        self.calls
            .send(Call {
                method,
                params,
                reply,
            })
            .map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }
}

fn stopped() -> RpcError {
    RpcError::internal("the fork worker has stopped")
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "unknown panic"
    }
}

/// Starts a worker serving `methods` on a fork connected with `options`.
///
/// Connecting is async, so the worker builds a small runtime of its own for it. That runtime
/// lives on the worker thread only: blocking on it never blocks the runtime serving HTTP.
pub async fn spawn_fork(options: ForkOptions, methods: Methods<Node>) -> Result<Worker> {
    Worker::spawn(
        move || -> Result<Node, BoxError> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            Ok(Node::new(runtime.block_on(Fork::connect(&options))?))
        },
        methods,
    )
    .await
}
