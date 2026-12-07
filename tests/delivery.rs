//! The delivery budget end to end, through the binary: a result over the budget comes back as its
//! summary with `delivery` facts, the complete result is kept, and `result` pages it back exactly,
//! through the MCP server and through the CLI, each answer held to the budget.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const BUDGET: usize = 6_000;

/// A repository with 40 units of two exports each: about 29 KB of `analyze` JSON.
fn repo(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ra-delivery-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for i in 0..40 {
        let dir = root.join("src").join(format!("m{i}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.ts"),
            format!(
                "export function f{i}(s: string): string {{\n  return s.slice(1) + \"{i}\";\n}}\n\
                 export function g{i}(n: number): number {{\n  return n * {i};\n}}\n"
            ),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"synth","version":"1.0.0","type":"module"}"#,
    )
    .unwrap();
    root
}

/// The CLI with its user cache in `home`, so kept results stay in the test's folder on every OS.
fn cli(home: &Path) -> Command {
    let mut cmd = common::cli();
    cmd.env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("LOCALAPPDATA", home.join("cache"))
        .env("RUST_ANYTHING_RESULT_BUDGET_BYTES", BUDGET.to_string());
    cmd
}

fn compact(value: &Value) -> usize {
    serde_json::to_string(value).unwrap().len()
}

fn json_of(cmd: &mut Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Every answer of the MCP server to `calls`, in order, after `initialize`.
fn mcp(home: &Path, calls: &[Value]) -> Vec<Value> {
    let mut child = cli(home)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":0,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"test","version":"0"}}}}}}"#
    )
    .unwrap();
    for (i, call) in calls.iter().enumerate() {
        let request =
            json!({ "jsonrpc": "2.0", "id": i + 1, "method": "tools/call", "params": call });
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let answers: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["id"].as_u64().is_some_and(|id| id > 0))
        .collect();
    let mut sorted = answers;
    sorted.sort_by_key(|m| m["id"].as_u64());
    sorted
}

#[test]
fn an_oversized_mcp_result_is_summarized_and_paged_back_exactly() {
    let root = repo("mcp");
    let home = root.join("home");
    let answers = mcp(
        &home,
        &[
            json!({ "name": "analyze", "arguments": { "root": root } }),
            json!({ "name": "analyze", "arguments": { "root": root, "detail": "complete" } }),
        ],
    );
    let summary = &answers[0]["result"];
    let complete = &answers[1]["result"]["structuredContent"];
    assert_eq!(summary["isError"], false, "{summary}");
    let s = &summary["structuredContent"];
    assert_eq!(s["schema"], "rust-anything/analyze-summary@1");
    // The budget holds for what the model reads: the text block is the compact JSON.
    let text = summary["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, serde_json::to_string(s).unwrap());
    assert!(text.len() <= BUDGET, "{} bytes", text.len());
    assert!(compact(complete) > BUDGET);
    assert_eq!(complete["schema"], "rust-anything/analyze@1");
    let delivery = &s["delivery"];
    assert_eq!(delivery["complete_bytes"], compact(complete));
    assert_eq!(delivery["budget_bytes"], BUDGET);
    // Every unit row points at its own unit in the complete report.
    for row in s["units"].as_array().unwrap() {
        let at = row["at"].as_str().unwrap();
        assert_eq!(complete.pointer(at).unwrap()["id"], row["id"], "{at}");
    }
    // `next` is the call that pages what was left out; following it to the end gives every unit.
    let mut call = delivery["next"]["arguments"].clone();
    assert_eq!(delivery["next"]["tool"], "result");
    let mut units = Vec::new();
    for _ in 0..40 {
        let page = &mcp(
            &home,
            &[json!({ "name": "result", "arguments": call.clone() })],
        )[0];
        let page = &page["result"];
        assert_eq!(page["isError"], false, "{page}");
        let content = &page["structuredContent"];
        assert!(compact(content) <= BUDGET, "{} bytes", compact(content));
        units.extend(
            content["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["value"].clone()),
        );
        match content["next_offset"].as_u64() {
            Some(next) => call["offset"] = json!(next),
            None => break,
        }
    }
    assert_eq!(&Value::Array(units), &complete["units"]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_cli_keeps_complete_by_default_and_follows_the_budget_on_auto() {
    let root = repo("cli");
    let home = root.join("home");
    // Scripts reading `--json` see the complete report, as before.
    let complete = json_of(cli(&home).args(["analyze", "--json"]).arg(&root));
    assert_eq!(complete["schema"], "rust-anything/analyze@1");
    assert!(compact(&complete) > BUDGET);
    let auto = json_of(
        cli(&home)
            .args(["analyze", "--json", "--detail", "auto"])
            .arg(&root),
    );
    assert_eq!(auto["schema"], "rust-anything/analyze-summary@1");
    assert!(compact(&auto) <= BUDGET, "{} bytes", compact(&auto));
    let id = auto["delivery"]["result_id"].as_str().unwrap();
    // The CLI's `result` reads what the summary kept, filtered by a field.
    let unit = complete["units"][7]["id"].as_str().unwrap().to_string();
    let found = json_of(cli(&home).args([
        "result",
        id,
        "--pointer",
        "/units",
        "--match",
        &format!("id={unit}"),
    ]));
    assert_eq!(found["total"], 1);
    assert_eq!(found["items"][0]["value"], complete["units"][7]);
    // `--detail` describes JSON output; the Markdown plan has no budget.
    let refused = cli(&home)
        .args(["analyze", "--detail", "summary"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn obligations_summaries_list_each_family_and_result_filters_one() {
    let root = repo("obligations");
    let home = root.join("home");
    let complete = json_of(cli(&home).args(["obligations", "--json"]).arg(&root));
    let summary = json_of(
        cli(&home)
            .args(["obligations", "--json", "--detail", "summary"])
            .arg(&root),
    );
    assert_eq!(summary["schema"], "rust-anything/obligations-summary@1");
    // The families and their counts survive whole.
    assert_eq!(summary["families"].as_array().unwrap().len(), 6);
    let id = summary["delivery"]["result_id"].as_str().unwrap();
    let exports = json_of(cli(&home).args([
        "result",
        id,
        "--pointer",
        "/obligations",
        "--match",
        "family=export",
        "--limit",
        "3",
    ]));
    assert_eq!(exports["total"], 80);
    assert_eq!(exports["listed"], 3);
    assert_eq!(exports["next_offset"], 3);
    assert_eq!(exports["items"][2]["value"], complete["obligations"][2]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_result_that_is_gone_names_the_way_back() {
    let home = std::env::temp_dir().join(format!("ra-delivery-gone-{}", std::process::id()));
    let answers = mcp(
        &home,
        &[json!({ "name": "result", "arguments": { "id": "c".repeat(64) } })],
    );
    let result = &answers[0]["result"];
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["code"], "result_not_kept");
    assert!(
        result["structuredContent"]["next"]
            .as_str()
            .unwrap()
            .contains("detail")
    );
    let _ = std::fs::remove_dir_all(home);
}
