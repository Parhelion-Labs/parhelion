//! The server over real HTTP, with a stub state in place of the fork so no network is needed.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Duration;

use parhelion_engine::ForkOptions;
use parhelion_rpc::{
    params, spawn_fork, CallRecord, Error, Methods, Server, ServerOptions, Worker, DEFAULT_HOST,
    DEFAULT_PORT, WORKER_THREAD_NAME,
};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Stands in for the fork.
#[derive(Default)]
struct Stub {
    calls: u64,
}

#[derive(Deserialize)]
struct Double {
    n: i64,
}

fn methods() -> Methods<Stub> {
    let mut methods = Methods::<Stub>::new();
    methods
        .register("echo", |_, params| Ok(params.unwrap_or(Value::Null)))
        .register("count", |stub, _| {
            stub.calls += 1;
            Ok(json!(stub.calls))
        })
        .register("threadName", |_, _| {
            Ok(json!(std::thread::current().name()))
        })
        .register("slow", |_, _| {
            // Blocks like a simulation waiting on the remote.
            std::thread::sleep(Duration::from_millis(10));
            Ok(json!("done"))
        })
        .register("double", |_, raw| {
            let Double { n } = params(raw)?;
            Ok(json!(n * 2))
        })
        .register("panic", |_, _| panic!("boom"));
    methods
}

struct Running {
    url: String,
    stop: oneshot::Sender<()>,
    task: JoinHandle<parhelion_rpc::Result<()>>,
}

async fn start() -> Running {
    start_logging(None).await
}

async fn start_logging(log: Option<fn(&CallRecord)>) -> Running {
    let worker = Worker::spawn(|| Ok::<_, Infallible>(Stub::default()), methods())
        .await
        .unwrap();
    let options = ServerOptions {
        host: DEFAULT_HOST,
        port: 0,
    };
    let mut server = Server::bind(options, worker).await.unwrap();
    if let Some(log) = log {
        server = server.log_calls(log);
    }
    let addr: SocketAddr = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.run(async {
        let _ = stopped.await;
    }));
    Running {
        url: format!("http://{addr}/"),
        stop,
        task,
    }
}

async fn post(url: &str, body: &str) -> (StatusCode, Value) {
    let response = reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    let value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    };
    (status, value)
}

#[tokio::test]
async fn logs_every_call_it_runs() {
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn log(call: &CallRecord) {
        let outcome = match call.outcome {
            Ok(value) => format!("ok {value}"),
            Err(error) => format!("error {}", error.code),
        };
        LOG.lock()
            .unwrap()
            .push(format!("{} {outcome}", call.method));
    }
    let server = start_logging(Some(log)).await;

    post(
        &server.url,
        r#"[{"jsonrpc":"2.0","id":1,"method":"double","params":{"n":2}},
            {"jsonrpc":"2.0","method":"count"},
            {"jsonrpc":"2.0","id":2,"method":"nope"},
            {"id":3}]"#,
    )
    .await;

    // The notification is logged; the invalid request never reaches a method.
    assert_eq!(
        *LOG.lock().unwrap(),
        ["double ok 4", "count ok 1", "nope error -32601"]
    );
}

#[tokio::test]
async fn answers_a_call_with_its_result_and_id() {
    let server = start().await;

    let (status, body) = post(
        &server.url,
        r#"{"jsonrpc":"2.0","id":"a1","method":"echo","params":{"x":1}}"#,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"jsonrpc": "2.0", "id": "a1", "result": {"x": 1}})
    );
}

#[tokio::test]
async fn an_unknown_method_gets_method_not_found_with_the_request_id() {
    let server = start().await;

    let (status, body) = post(&server.url, r#"{"jsonrpc":"2.0","id":7,"method":"nope"}"#).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], json!(7));
    assert_eq!(body["error"]["code"], json!(-32601));
    assert!(body.get("result").is_none());
}

#[tokio::test]
async fn a_batch_of_two_gets_two_responses_in_order() {
    let server = start().await;

    let (_, body) = post(
        &server.url,
        r#"[{"jsonrpc":"2.0","id":1,"method":"echo","params":[5]},
            {"jsonrpc":"2.0","id":2,"method":"nope"}]"#,
    )
    .await;

    let responses = body.as_array().expect("an array");
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[0],
        json!({"jsonrpc": "2.0", "id": 1, "result": [5]})
    );
    assert_eq!(responses[1]["id"], json!(2));
    assert_eq!(responses[1]["error"]["code"], json!(-32601));
}

#[tokio::test]
async fn malformed_json_gets_a_parse_error() {
    let server = start().await;

    let (status, body) = post(&server.url, "{oops").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], Value::Null);
    assert_eq!(body["error"]["code"], json!(-32700));
}

#[tokio::test]
async fn invalid_requests_get_invalid_request() {
    let server = start().await;

    let (_, body) = post(&server.url, r#"{"jsonrpc":"1.0","id":4,"method":"echo"}"#).await;
    assert_eq!(body["id"], json!(4));
    assert_eq!(body["error"]["code"], json!(-32600));

    let (_, body) = post(&server.url, "[]").await;
    assert_eq!(
        body["error"]["code"],
        json!(-32600),
        "an empty batch is one error"
    );

    let (_, body) = post(&server.url, "[1]").await;
    assert_eq!(body[0]["error"]["code"], json!(-32600));
}

#[tokio::test]
async fn bad_params_get_invalid_params() {
    let server = start().await;

    let (_, body) = post(
        &server.url,
        r#"{"jsonrpc":"2.0","id":1,"method":"double","params":{"n":"two"}}"#,
    )
    .await;
    assert_eq!(body["error"]["code"], json!(-32602));

    let (_, body) = post(
        &server.url,
        r#"{"jsonrpc":"2.0","id":1,"method":"double","params":{"n":21}}"#,
    )
    .await;
    assert_eq!(body["result"], json!(42));
}

#[tokio::test]
async fn a_notification_runs_but_gets_no_response() {
    let server = start().await;

    let (status, body) = post(&server.url, r#"{"jsonrpc":"2.0","method":"count"}"#).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);

    let (_, body) = post(&server.url, r#"{"jsonrpc":"2.0","id":1,"method":"count"}"#).await;
    assert_eq!(body["result"], json!(2), "the notification ran first");
}

#[tokio::test]
async fn methods_run_on_the_worker_thread_not_on_the_http_runtime() {
    let server = start().await;

    let (_, body) = post(
        &server.url,
        r#"{"jsonrpc":"2.0","id":1,"method":"threadName"}"#,
    )
    .await;

    assert_eq!(body["result"], json!(WORKER_THREAD_NAME));
}

#[tokio::test]
async fn twenty_concurrent_requests_all_return() {
    let server = start().await;

    let requests = (0..20).map(|id| {
        let url = server.url.clone();
        tokio::spawn(async move {
            post(
                &url,
                &format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"slow"}}"#),
            )
            .await
        })
    });
    let mut ids = Vec::new();
    for request in requests {
        let (status, body) = tokio::time::timeout(Duration::from_secs(10), request)
            .await
            .expect("no request hangs")
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"], json!("done"));
        ids.push(body["id"].as_i64().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, (0..20).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_panicking_method_gets_an_internal_error_and_the_server_keeps_working() {
    let server = start().await;

    let (_, body) = post(&server.url, r#"{"jsonrpc":"2.0","id":1,"method":"panic"}"#).await;
    assert_eq!(body["error"]["code"], json!(-32603));
    assert!(body["error"]["message"].as_str().unwrap().contains("boom"));

    let (_, body) = post(&server.url, r#"{"jsonrpc":"2.0","id":2,"method":"echo"}"#).await;
    assert_eq!(body["result"], Value::Null);
    assert!(body.get("error").is_none());
}

#[tokio::test]
async fn a_cors_preflight_from_another_origin_is_allowed() {
    let server = start().await;

    let response = reqwest::Client::new()
        .request(Method::OPTIONS, &server.url)
        .header("origin", "http://localhost:3000")
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "content-type")
        .send()
        .await
        .unwrap();

    assert!(response.status().is_success(), "{}", response.status());
    let headers = response.headers();
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert!(headers["access-control-allow-methods"]
        .to_str()
        .unwrap()
        .contains("POST"));
    assert!(headers.contains_key("access-control-allow-headers"));
}

#[tokio::test]
async fn a_cross_origin_call_carries_the_cors_header() {
    let server = start().await;

    let response = reqwest::Client::new()
        .post(&server.url)
        .header("origin", "http://localhost:3000")
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"echo"}"#)
        .send()
        .await
        .unwrap();

    assert_eq!(response.headers()["access-control-allow-origin"], "*");
}

#[tokio::test]
async fn stops_when_shutdown_completes() {
    let server = start().await;
    let url = server.url.clone();

    server.stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.task)
        .await
        .expect("the server stops")
        .unwrap()
        .unwrap();

    assert!(reqwest::Client::new().post(&url).send().await.is_err());
}

#[tokio::test]
async fn a_failed_start_is_reported() {
    let result = Worker::spawn(
        || Err::<Stub, _>("remote unreachable"),
        Methods::<Stub>::new(),
    )
    .await;

    match result {
        Err(Error::Start(error)) => assert_eq!(error.to_string(), "remote unreachable"),
        Err(other) => panic!("expected a start error, got {other}"),
        Ok(_) => panic!("expected a start error"),
    }
}

#[tokio::test]
async fn a_fork_whose_remote_is_unreachable_fails_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let result = spawn_fork(
        ForkOptions {
            // Nothing listens on port 9 of loopback.
            rpc_url: "http://127.0.0.1:9".into(),
            pin_ledger: None,
            cache_dir: dir.path().to_path_buf(),
            passphrase: None,
            block_time: None,
            dev_accounts: false,
            on_fetch: None,
        },
        Methods::new(),
    )
    .await;

    assert!(matches!(result, Err(parhelion_rpc::Error::Start(_))));
}

#[test]
fn listens_on_loopback_port_8000_by_default() {
    assert_eq!(
        ServerOptions::default().addr(),
        SocketAddr::from(([127, 0, 0, 1], 8000))
    );
    assert_eq!(DEFAULT_PORT, 8000);
}
