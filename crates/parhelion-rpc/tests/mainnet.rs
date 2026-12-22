//! The server on a real fork of mainnet. Ignored by default; run with
//! `cargo test -p parhelion-rpc -- --ignored`. Override the endpoint with
//! `PARHELION_MAINNET_RPC_URL`.

use parhelion_engine::{Fork, ForkOptions};
use parhelion_rpc::{spawn_fork, Methods, Server, ServerOptions, DEFAULT_HOST};
use serde_json::{json, Value};

const DEFAULT_MAINNET_RPC_URL: &str = "https://mainnet.sorobanrpc.com";

fn mainnet_url() -> String {
    std::env::var("PARHELION_MAINNET_RPC_URL")
        .unwrap_or_else(|_| DEFAULT_MAINNET_RPC_URL.to_owned())
}

#[tokio::test]
#[ignore = "needs network access to a mainnet RPC"]
async fn serves_calls_from_a_fork_created_on_the_worker_thread() {
    let dir = tempfile::tempdir().unwrap();
    let mut methods = Methods::<Fork>::new();
    methods.register("protocolVersion", |fork, _| {
        Ok(json!(fork.ledger_info.protocol_version))
    });
    let worker = spawn_fork(
        ForkOptions {
            rpc_url: mainnet_url(),
            pin_ledger: None,
            cache_dir: dir.path().to_path_buf(),
        },
        methods,
    )
    .await
    .unwrap();
    let options = ServerOptions {
        host: DEFAULT_HOST,
        port: 0,
    };
    let server = Server::bind(options, worker).await.unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    tokio::spawn(server.run(std::future::pending()));

    let body: Value = reqwest::Client::new()
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"protocolVersion"}"#)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let protocol = body["result"].as_u64().expect("a protocol version");
    assert!(protocol >= 30, "{protocol}");
}
