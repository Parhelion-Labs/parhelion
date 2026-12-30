//! Writes `docs/rpc-transcript.md`: one sample call per read method, and a few malformed ones,
//! sent to a fresh fork of mainnet and to mainnet's Stellar RPC, with every field that differs
//! and why. A difference without a reason below fails the run, and nothing is written.
//!
//! Run with `cargo run -p parhelion-rpc --example rpc_transcript`. Override the endpoint with
//! `PARHELION_MAINNET_RPC_URL`.

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

use parhelion_engine::ForkOptions;
use serde_json::{json, Value};

use common::{account, b64, mainnet_url, missing_key, usdc_call, usdc_instance, USDC_ISSUER};

const REFERENCE: &str = "https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods";

const MOVED_ON: &str = "The fork stays at the ledger it was forked from; mainnet moves on.";
const OWN_HEADER: &str = "The fork builds its own header for its ledger: no transaction set, \
                          no link to the previous ledger's hash.";
const OTHER_SOFTWARE: &str = "Different software: Parhelion runs soroban-env-host in process, \
                              without stellar-core.";
const NOT_IN_REFERENCE: &str = "Added by Stellar RPC 30.1 and not yet in the API reference; the \
                                fork does not serve it.";

/// Every field allowed to differ from mainnet, as (sample, field, reason).
const INTENDED: &[(&str, &str, &str)] = &[
    ("getHealth", "latestLedger", MOVED_ON),
    ("getHealth", "latestLedgerCloseTime", MOVED_ON),
    (
        "getHealth",
        "oldestLedger",
        "A fork has no history before the ledger it was forked from.",
    ),
    (
        "getHealth",
        "oldestLedgerCloseTime",
        "A fork has no history before the ledger it was forked from.",
    ),
    (
        "getHealth",
        "ledgerRetentionWindow",
        "A fork has no history before the ledger it was forked from.",
    ),
    (
        "getNetwork",
        "passphrase",
        "The fork has its own passphrase, so a transaction signed for it is not valid on mainnet.",
    ),
    ("getVersionInfo", "version", OTHER_SOFTWARE),
    ("getVersionInfo", "commitHash", OTHER_SOFTWARE),
    ("getVersionInfo", "buildTimestamp", OTHER_SOFTWARE),
    ("getVersionInfo", "captiveCoreVersion", OTHER_SOFTWARE),
    ("getVersionInfo", "methods", NOT_IN_REFERENCE),
    ("getVersionInfo", "limits", NOT_IN_REFERENCE),
    ("getVersionInfo", "retention", NOT_IN_REFERENCE),
    ("getLatestLedger", "id", OWN_HEADER),
    ("getLatestLedger", "headerXdr", OWN_HEADER),
    ("getLatestLedger", "metadataXdr", OWN_HEADER),
    ("getLatestLedger", "sequence", MOVED_ON),
    ("getLatestLedger", "closeTime", MOVED_ON),
    ("getLedgerEntries", "latestLedger", MOVED_ON),
    ("simulateTransaction", "latestLedger", MOVED_ON),
    (
        "positional params",
        "data",
        "The details come from each server's own JSON decoder.",
    ),
    (
        "no keys",
        "code",
        "Stellar RPC reports an internal error from its database; the fork reports the request \
         as invalid.",
    ),
    (
        "no keys",
        "message",
        "Stellar RPC reports an internal error from its database; the fork reports the request \
         as invalid.",
    ),
    (
        "unreadable transaction",
        "latestLedger",
        "Stellar RPC sends 0 when it fails before reading the ledger; the fork always knows its \
         ledger.",
    ),
    (
        "invalid JSON",
        "body",
        "Parhelion answers with a JSON-RPC 2.0 parse error (-32700); Stellar RPC's JSON-RPC \
         library answers in plain text.",
    ),
];

struct Sample {
    /// Also the method name, for a sample of a method's normal use.
    name: &'static str,
    /// The method the sample calls, if the body names one.
    method: &'static str,
    /// The raw HTTP body.
    request: String,
}

fn request(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string()
}

fn samples() -> Vec<Sample> {
    let keys = [usdc_instance(), missing_key(), account(USDC_ISSUER)];
    let keys: Vec<String> = keys.iter().map(b64).collect();
    let sample = |name, method, params| Sample {
        name,
        method,
        request: request(method, params),
    };
    vec![
        sample("getHealth", "getHealth", Value::Null),
        sample("getNetwork", "getNetwork", Value::Null),
        sample("getVersionInfo", "getVersionInfo", Value::Null),
        sample("getLatestLedger", "getLatestLedger", Value::Null),
        sample(
            "getLedgerEntries",
            "getLedgerEntries",
            json!({ "keys": keys }),
        ),
        sample(
            "simulateTransaction",
            "simulateTransaction",
            json!({ "transaction": usdc_call("decimals") }),
        ),
        sample("positional params", "getHealth", json!([])),
        sample(
            "unknown key",
            "getLedgerEntries",
            json!({ "keys": ["AAAA"] }),
        ),
        sample("no keys", "getLedgerEntries", json!({ "keys": [] })),
        sample(
            "unreadable transaction",
            "simulateTransaction",
            json!({ "transaction": "AAAA" }),
        ),
        sample("unknown method", "getEverything", Value::Null),
        Sample {
            name: "invalid JSON",
            method: "",
            request: "{oops".into(),
        },
    ]
}

/// The method, linked to its reference page when it is one of the read methods.
fn method_link(method: &str) -> String {
    const READ_METHODS: &[&str] = &[
        "getHealth",
        "getNetwork",
        "getVersionInfo",
        "getLatestLedger",
        "getLedgerEntries",
        "simulateTransaction",
    ];
    match method {
        "" => "none".into(),
        method if READ_METHODS.contains(&method) => format!("[`{method}`]({REFERENCE}/{method})"),
        method => format!("`{method}`"),
    }
}

/// What the sample is for, as the transcript explains it.
fn describe(name: &str) -> &'static str {
    match name {
        "getHealth" => "Health of the node.",
        "getNetwork" => "The network the node serves.",
        "getVersionInfo" => "The software answering.",
        "getLatestLedger" => "The ledger the node is at.",
        "getLedgerEntries" => {
            "The USDC contract's instance, a key that does not exist (the same instance as a \
             temporary entry), and the USDC issuer's account."
        }
        "simulateTransaction" => "A call to the USDC contract's `decimals`.",
        "positional params" => "Params given as an array: Stellar RPC takes them by name only.",
        "unknown key" => "A key that is not base64 XDR of a `LedgerKey`.",
        "no keys" => "An empty list of keys.",
        "unreadable transaction" => {
            "A transaction that does not decode: a result with `error`, not a JSON-RPC error."
        }
        "unknown method" => "A method neither server has.",
        "invalid JSON" => "A body that is not JSON.",
        _ => "",
    }
}

async fn send(url: &str, body: &str) -> String {
    reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .body(body.to_owned())
        .send()
        .await
        .expect("an answer")
        .text()
        .await
        .expect("a body")
}

/// The part of a response to compare field by field: its result or its error object. Two
/// responses that are not both JSON-RPC are compared whole, as `body`.
fn comparable(ours: &str, theirs: &str) -> (Value, Value) {
    fn part(body: &str) -> Option<Value> {
        let json = serde_json::from_str::<Value>(body).ok()?;
        match (json.get("result"), json.get("error")) {
            (Some(result), _) if result.is_object() => Some(result.clone()),
            (_, Some(error)) => Some(error.clone()),
            _ => None,
        }
    }
    match (part(ours), part(theirs)) {
        (Some(ours), Some(theirs)) => (ours, theirs),
        _ => (json!({ "body": ours }), json!({ "body": theirs })),
    }
}

/// Fields that are equal, and fields that differ, between two objects.
fn compare(ours: &Value, theirs: &Value) -> (Vec<String>, Vec<String>) {
    let fields: BTreeSet<&String> = ours
        .as_object()
        .into_iter()
        .chain(theirs.as_object())
        .flat_map(|object| object.keys())
        .collect();
    fields
        .into_iter()
        .map(|field| (field.clone(), ours.get(field) == theirs.get(field)))
        .fold(
            (vec![], vec![]),
            |(mut same, mut different), (field, equal)| {
                if equal {
                    same.push(field);
                } else {
                    different.push(field);
                }
                (same, different)
            },
        )
}

fn reason(sample: &str, field: &str) -> Option<&'static str> {
    INTENDED
        .iter()
        .find(|(s, f, _)| *s == sample && *f == field)
        .map(|(_, _, reason)| *reason)
}

/// `body` pretty-printed, with long strings shortened to keep the page readable.
fn display(body: &str) -> (String, &'static str) {
    fn shorten(value: &mut Value) {
        match value {
            Value::String(text) if text.len() > 120 => {
                *text = format!(
                    "{}… ({} characters)",
                    text.chars().take(60).collect::<String>(),
                    text.len()
                );
            }
            Value::Array(items) => items.iter_mut().for_each(shorten),
            Value::Object(fields) => fields.values_mut().for_each(shorten),
            _ => {}
        }
    }
    match serde_json::from_str::<Value>(body) {
        Ok(mut json) => {
            shorten(&mut json);
            (serde_json::to_string_pretty(&json).unwrap(), "json")
        }
        Err(_) => (body.trim_end().to_owned(), "text"),
    }
}

fn block(out: &mut String, body: &str) {
    let (text, language) = display(body);
    writeln!(out, "```{language}\n{text}\n```\n").unwrap();
}

fn code_list(fields: &[String]) -> String {
    if fields.is_empty() {
        return "none".into();
    }
    fields
        .iter()
        .map(|field| format!("`{field}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[tokio::main]
async fn main() -> ExitCode {
    let mainnet = mainnet_url();
    let fork = common::serve(ForkOptions {
        rpc_url: mainnet.clone(),
        pin_ledger: None,
        cache_dir: std::env::temp_dir(),
        passphrase: None,
        block_time: None,
        dev_accounts: false,
        on_fetch: None,
    })
    .await;
    let ledger = common::call(&fork, "getLatestLedger").await["sequence"].clone();

    let mut sections = String::new();
    let mut summary = String::new();
    let mut differences = String::new();
    let mut unexplained = Vec::new();
    for sample in samples() {
        let ours = send(&fork, &sample.request).await;
        let theirs = send(&mainnet, &sample.request).await;
        let (ours_part, theirs_part) = comparable(&ours, &theirs);
        let (same, different) = compare(&ours_part, &theirs_part);

        let anchor = sample.name.to_lowercase().replace(' ', "-");
        writeln!(
            summary,
            "| [{}](#{anchor}) | {} | {} | {} |",
            sample.name,
            method_link(sample.method),
            code_list(&same),
            code_list(&different)
        )
        .unwrap();

        writeln!(
            sections,
            "### {}\n\n{}\n",
            sample.name,
            describe(sample.name)
        )
        .unwrap();
        sections.push_str("Request:\n\n");
        block(&mut sections, &sample.request);
        sections.push_str("Parhelion:\n\n");
        block(&mut sections, &ours);
        sections.push_str("<details><summary>Mainnet</summary>\n\n");
        block(&mut sections, &theirs);
        sections.push_str("</details>\n\n");
        writeln!(sections, "Same as mainnet: {}.\n", code_list(&same)).unwrap();
        if different.is_empty() {
            sections.push_str("No field differs.\n");
        }
        for field in &different {
            match reason(sample.name, field) {
                Some(why) => {
                    writeln!(sections, "- `{field}` differs. {why}").unwrap();
                    writeln!(differences, "| {} | `{field}` | {why} |", sample.name).unwrap();
                }
                None => unexplained.push(format!("{}: {field}", sample.name)),
            }
        }
        sections.push('\n');
    }

    if !unexplained.is_empty() {
        eprintln!("Differences from mainnet without a reason; nothing written:");
        for difference in unexplained {
            eprintln!("  {difference}");
        }
        return ExitCode::FAILURE;
    }

    let mut page = String::new();
    writeln!(
        page,
        "# Stellar RPC transcript\n\n\
         Generated by `cargo run -p parhelion-rpc --example rpc_transcript`. Do not edit by hand.\n\n\
         Parhelion runs Soroban and the Stellar Asset Contract only: classic operations are not \
         run.\n\n\
         Each request was sent to Parhelion, serving a fork of mainnet started for this run at \
         ledger {ledger}, then the same request to mainnet's Stellar RPC at <{mainnet}>. Each \
         section shows the request, both responses and every field that differs, with the \
         reason. The run fails if a field differs for a reason not listed.\n\n\
         Fields are compared in the `result`, or in the `error` of an error response. Long base64 \
         values are shortened on this page; the comparison uses them whole.\n"
    )
    .unwrap();
    page.push_str(
        "## Summary\n\n| Sample | Method | Same as mainnet | Different |\n|---|---|---|---|\n",
    );
    page.push_str(&summary);
    page.push_str("\n## Samples\n\n");
    page.push_str(&sections);
    page.push_str("## Differences from Stellar RPC\n\n| Sample | Field | Why |\n|---|---|---|\n");
    page.push_str(&differences);

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/rpc-transcript.md");
    std::fs::write(&path, page).expect("docs/rpc-transcript.md written");
    println!("wrote docs/rpc-transcript.md");
    ExitCode::SUCCESS
}
