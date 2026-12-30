//! `parhelion start` as a user runs it, offline: the ledger is pinned to the mainnet ledger the
//! RPC conformance tests recorded, and the RPC URL points nowhere, so any remote call would fail.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use parhelion_engine::xdr::{
    ContractDataDurability, LedgerEntryData, LedgerKey, LedgerKeyAccount, LedgerKeyContractData,
    Limits, ReadXdr, ScVal, WriteXdr,
};
use parhelion_engine::{DevAccount, DEV_ACCOUNT_BALANCE, MAINNET_PASSPHRASE};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const UNREACHABLE: &str = "http://127.0.0.1:9";

/// A running `parhelion start`, stopped on drop.
struct Node {
    child: Child,
    /// Every line printed so far.
    output: Arc<Mutex<Vec<String>>>,
    url: String,
    _cache: TempDir,
}

impl Node {
    fn start(extra: &[&str]) -> Self {
        Self::start_behind(UNREACHABLE, extra)
    }

    /// On the recorded ledger, with `rpc_url` as the remote for anything it lacks.
    fn start_behind(rpc_url: &str, extra: &[&str]) -> Self {
        let (cache, ledger) = recorded_ledger();
        let mut child = Command::new(env!("CARGO_BIN_EXE_parhelion"))
            .args(["start", "--port", "0", "--verbose", "--rpc-url", rpc_url])
            .args(["--pin-ledger", &ledger.to_string()])
            .arg("--cache-dir")
            .arg(cache.path())
            .args(extra)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();

        let output = Arc::new(Mutex::new(Vec::new()));
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let sink = output.clone();
        thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });

        let mut node = Self {
            child,
            output,
            url: String::new(),
            _cache: cache,
        };
        node.wait_for("Listening");
        node.url = node
            .lines()
            .iter()
            .find_map(|line| line.strip_prefix("RPC URL"))
            .expect("the banner names the RPC URL")
            .trim()
            .to_owned();
        node
    }

    fn lines(&self) -> Vec<String> {
        self.output.lock().unwrap().clone()
    }

    fn wait_for(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.lines().iter().any(|line| line.contains(text)) {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!(
                    "parhelion exited with {status}:\n{}",
                    self.lines().join("\n")
                );
            }
            assert!(
                Instant::now() < deadline,
                "no {text:?} in\n{}",
                self.lines().join("\n")
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The dev account lines of the banner.
    fn accounts(&self) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|line| line.starts_with("  ("))
            .collect()
    }

    /// The whole JSON-RPC response.
    async fn post(&self, method: &str, params: Value) -> Value {
        reqwest::Client::new()
            .post(&self.url)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        let response = self.post(method, params).await;
        response
            .get("result")
            .unwrap_or_else(|| panic!("{method}: {response}"))
            .clone()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A copy of the recorded ledger in a fresh cache directory, and its sequence number.
fn recorded_ledger() -> (TempDir, u32) {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../parhelion-rpc/tests/fixtures/mainnet");
    let recorded = fs::read_dir(&fixture).unwrap().next().unwrap().unwrap();
    let ledger: u32 = recorded.file_name().to_str().unwrap().parse().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let copy = cache.path().join(ledger.to_string());
    fs::create_dir(&copy).unwrap();
    for file in fs::read_dir(recorded.path()).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    (cache, ledger)
}

#[tokio::test]
async fn serves_the_pinned_fork_with_funded_dev_accounts_and_no_remote_call() {
    let node = Node::start(&[]);

    assert!(node.url.starts_with("http://127.0.0.1:"), "{}", node.url);
    let health = node.call("getHealth", json!({})).await;
    assert_eq!(health["status"], "healthy");

    let account = DevAccount::new(0);
    let key = LedgerKey::Account(LedgerKeyAccount {
        account_id: account.account_id(),
    });
    let result = node
        .call(
            "getLedgerEntries",
            json!({"keys": [key.to_xdr_base64(Limits::none()).unwrap()]}),
        )
        .await;
    let data = LedgerEntryData::from_xdr_base64(
        result["entries"][0]["xdr"].as_str().unwrap(),
        Limits::none(),
    )
    .unwrap();
    let LedgerEntryData::Account(entry) = data else {
        panic!("not an account: {data:?}");
    };
    assert_eq!(entry.balance, DEV_ACCOUNT_BALANCE);

    let lines = node.lines();
    assert!(lines[0].starts_with("Parhelion "), "{lines:?}");
    assert!(
        lines.iter().any(|line| line.starts_with("getHealth")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("getLedgerEntries")),
        "{lines:?}"
    );
    // --verbose lists every remote call; the pinned ledger on disk leaves none to make.
    assert!(
        !lines.iter().any(|line| line.contains("fetch")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn two_runs_print_the_same_dev_account_keys() {
    let first = Node::start(&[]).accounts();
    let second = Node::start(&[]).accounts();
    assert_eq!(first.len(), 10);
    assert_eq!(first, second);
    assert!(first[0].contains(&DevAccount::new(0).secret_key()));
}

#[tokio::test]
async fn the_fork_signs_with_its_own_passphrase_unless_told_otherwise() {
    let own = Node::start(&[]);
    let network = own.call("getNetwork", json!({})).await;
    assert_eq!(network["passphrase"], "Parhelion Fork Network ; mainnet");
    assert!(!own.lines().iter().any(|line| line.contains("WARNING")));

    let real = Node::start(&["--passphrase", "mainnet"]);
    let network = real.call("getNetwork", json!({})).await;
    assert_eq!(network["passphrase"], MAINNET_PASSPHRASE);
    assert!(real
        .lines()
        .iter()
        .any(|line| line.starts_with("WARNING: this fork signs with mainnet's real passphrase")));
}

#[test]
fn an_unreachable_provider_is_named_with_the_way_out() {
    let output = Command::new(env!("CARGO_BIN_EXE_parhelion"))
        .args(["start", "--port", "0", "--rpc-url", UNREACHABLE])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("RPC provider {UNREACHABLE}")) && stderr.contains("--rpc-url"),
        "{stderr}"
    );
}

async fn rate_limited_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    server
}

/// `parhelion start` with `args`, expected to fail; what it printed to stderr.
fn failed_start(args: &[&str], env: &[(&str, &str)]) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_parhelion"))
        .args(["start", "--port", "0"])
        .args(args)
        .envs(env.iter().copied())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("parhelion start kept running instead of failing");
        }
        thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[tokio::test]
async fn a_rate_limited_provider_reads_the_same_at_startup_and_over_rpc() {
    let provider = rate_limited_provider().await;
    let expected = format!(
        "the RPC provider {} is limiting requests (HTTP 429). Wait and retry, or use another \
         provider: pass --rpc-url <URL> or set PARHELION_MAINNET_RPC_URL",
        provider.uri()
    );

    let stderr = failed_start(&["--rpc-url", &provider.uri()], &[]);
    assert_eq!(stderr.trim(), format!("Error: {expected}"));

    // A pinned node starts from disk; only a key it lacks reaches the provider.
    let node = Node::start_behind(&provider.uri(), &[]);
    // A Blend pool: not in the recorded ledger.
    let lacking = LedgerKey::ContractData(LedgerKeyContractData {
        contract: "CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO"
            .parse()
            .unwrap(),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Persistent,
    })
    .to_xdr_base64(Limits::none())
    .unwrap();
    let response = node
        .post("getLedgerEntries", json!({"keys": [lacking]}))
        .await;
    assert_eq!(
        response["error"]["code"],
        parhelion_rpc::PROVIDER_ERROR,
        "{response}"
    );
    assert_eq!(response["error"]["message"], expected.as_str());
}

#[tokio::test]
async fn the_provider_variable_replaces_the_default_provider() {
    let provider = rate_limited_provider().await;
    let stderr = failed_start(&[], &[("PARHELION_MAINNET_RPC_URL", &provider.uri())]);
    assert!(
        stderr.contains(&format!("the RPC provider {} ", provider.uri())),
        "{stderr}"
    );
}
