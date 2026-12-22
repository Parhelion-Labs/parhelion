//! The JSON-RPC server with a stub in place of the fork, for trying the transport by hand:
//!
//! ```sh
//! cargo run -p parhelion-rpc --example stub_server
//! curl -s localhost:8000 -H 'content-type: application/json' \
//!   -d '{"jsonrpc":"2.0","id":1,"method":"echo","params":{"hello":"world"}}'
//! ```
//!
//! It answers `echo` (returns its params) and `count` (how many calls it has served). Every
//! other method gets `-32601`. Stop it with Ctrl-C.

use std::convert::Infallible;

use parhelion_rpc::{shutdown_signal, Methods, Server, ServerOptions, Worker};
use serde_json::{json, Value};

#[tokio::main]
async fn main() -> parhelion_rpc::Result<()> {
    let mut methods = Methods::<u64>::new();
    methods
        .register("echo", |_, params| Ok(params.unwrap_or(Value::Null)))
        .register("count", |calls, _| {
            *calls += 1;
            Ok(json!(*calls))
        });

    let worker = Worker::spawn(|| Ok::<_, Infallible>(0), methods).await?;
    let server = Server::bind(ServerOptions::default(), worker).await?;
    println!("listening on http://{}", server.local_addr()?);
    server.run(shutdown_signal()).await?;
    println!("stopped");
    Ok(())
}
