//! `known-failures.txt`: a port under way passes `gate` on the cases it lists as failing, a listed
//! case that starts passing fails the gate until its line goes, and every gate adds its counts to
//! `.rust-anything/progress.jsonl`. Builds a real napi port (`node` and cargo).

mod common;

use std::path::{Path, PathBuf};

use rust_anything::bridge::{self, Kind};
use rust_anything::gate::{GateOptions, GateOutcome};
use rust_anything::harness::{self, DiffOptions, RecordOptions};
use rust_anything::known_failures::{self, Update};

fn bridged(name: &str, source: &str, port: &str) -> (PathBuf, PathBuf) {
    let repo = std::env::temp_dir().join(format!("rust-anything-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        format!(r#"{{ "name": "{name}", "private": true, "type": "module" }}"#),
    )
    .unwrap();
    std::fs::write(repo.join("src/calc.ts"), source).unwrap();
    let dir = repo.join("rust/unit");
    bridge::bridge(&bridge::Options {
        root: &repo,
        unit: "src/calc.ts",
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        name: Some(format!("{name}-rs")),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    std::fs::write(dir.join("src/port.rs"), port).unwrap();
    bridge::refresh(&dir).unwrap();
    (repo, dir)
}

fn check<'a>(g: &'a GateOutcome, name: &str) -> Option<&'a rust_anything::gate::Check> {
    g.checks.iter().find(|c| c.name == name)
}

fn diff(dir: &Path, update: Update) -> (harness::DiffOutcome, known_failures::Progress) {
    let (d, p, _) = known_failures::diff_updating(
        &DiffOptions {
            crate_dir: dir,
            module: None,
            ignore_key_order: false,
            float_tolerance: None,
            node_args: &[],
        },
        update,
        &[],
    )
    .unwrap();
    (d, p)
}

#[test]
fn known_failures_let_a_port_pass_on_what_is_done_and_ratchet_when_it_improves() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "known-failures",
        "export function sum3(a: number, b: number, c: number): number {\n  return a + b + c\n}\n",
        "pub fn sum3(a: f64, b: f64, c: f64) -> Result<f64, String> {\n    if a < 0.0 {\n        return Ok(0.0);\n    }\n    Ok(a + b + c)\n}\n",
    );
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 20,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
        sandbox: false,
    })
    .unwrap();
    harness::build(&dir).unwrap();
    let gate = |held_out_cases: usize, accept_known_failures: Option<usize>| {
        rust_anything::gate::gate_with(
            &dir,
            &[],
            &GateOptions {
                held_out_cases,
                accept_known_failures,
                ..GateOptions::default()
            },
        )
        .unwrap()
    };

    // Without a list the port fails as before.
    let (before, p) = diff(&dir, Update::Read);
    assert!(before.failed > 0, "a negative first argument must fail");
    assert_eq!((p.known_failing, p.listed), (0, 0));
    assert!(!gate(0, None).passed);

    // Listing the failures turns them into known failures.
    let (written, p) = diff(&dir, Update::Write);
    assert_eq!(written.failed, 0);
    assert_eq!(p.known_failing, before.failed);
    assert!(p.listed > 0 && p.listed <= before.failed);
    assert!(
        written
            .mismatches
            .iter()
            .all(|m| m["known_failure"] == true)
    );
    let unaccepted = gate(5, None);
    let c = check(&unaccepted, "known failures").unwrap();
    assert!(!unaccepted.passed && !c.passed, "{unaccepted:?}");
    assert!(
        c.detail.contains("no tests baseline")
            && c.detail.contains("fresh clone or CI")
            && c.detail
                .contains(&format!("--accept-known-failures {}", p.listed)),
        "{c:?}"
    );

    // A fresh clone passes only after the exact number of entries is accepted.
    let g = gate(5, Some(p.listed));
    assert!(g.passed, "{}", rust_anything::gate::text(&g));
    let held_out = check(&g, "held-out").unwrap();
    assert!(held_out.detail.starts_with("skipped: "), "{held_out:?}");
    assert!(check(&g, "known failures").unwrap().passed);
    let p = g.progress.clone().unwrap();
    assert_eq!(
        (p.passing + p.known_failing + p.failing, p.failing),
        (p.total, 0)
    );
    let text = rust_anything::gate::text(&g);
    assert!(
        text.contains("known failures in known-failures.txt"),
        "{text}"
    );
    assert!(text.contains("\nprogress: passing "), "{text}");

    // The port is fixed: every listed case now passes, and the gate says which lines to delete.
    std::fs::write(
        dir.join("src/port.rs"),
        "pub fn sum3(a: f64, b: f64, c: f64) -> Result<f64, String> {\n    Ok(a + b + c)\n}\n",
    )
    .unwrap();
    harness::build(&dir).unwrap();
    let g = gate(0, None);
    assert!(!g.passed);
    let c = check(&g, "known failures").unwrap();
    assert!(
        !c.passed && c.detail.contains("no longer fails") && c.detail.contains("delete this line"),
        "{c:?}"
    );
    assert!(c.detail.starts_with("known-failures.txt:"), "{c:?}");

    // Pruning deletes those lines, and the gate passes with no known failures left.
    let (_, p) = diff(&dir, Update::Prune);
    assert_eq!((p.listed, p.known_failing), (0, 0));
    assert!(known_failures::read(&dir).unwrap().is_empty());
    let g = gate(0, None);
    assert!(g.passed, "{}", rust_anything::gate::text(&g));
    assert!(check(&g, "known failures").is_none());

    // Each gate added its counts to the history.
    let runs = known_failures::history(&dir);
    assert_eq!(runs.len(), 5, "{runs:?}");
    assert!(!runs[0].passed && runs[0].failing > 0);
    assert!(!runs[1].passed, "the unaccepted fresh-clone list must fail");
    assert!(runs[2].passed && runs[2].known_failing > 0);
    assert_eq!(runs[4].passing, runs[4].total);
    let shown = known_failures::history_text(&known_failures::history_report(&dir));
    assert!(shown.contains("5 gate runs"), "{shown}");
    std::fs::remove_dir_all(repo).unwrap();
}

#[test]
fn only_unlisted_failures_appear_in_regression_groups() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "known-regressions",
        "export function isEven(n: number): boolean {\n  return n % 2 === 0\n}\n\nexport function isPositive(n: number): boolean {\n  return n > 0\n}\n",
        "pub fn is_even(n: f64) -> Result<bool, String> {\n    let _ = &n;\n    Ok(false)\n}\n\npub fn is_positive(n: f64) -> Result<bool, String> {\n    let _ = &n;\n    Ok(false)\n}\n",
    );
    let inputs = repo.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\": \"isEven\", \"args\": [2]}\n\
         {\"fn\": \"isEven\", \"args\": [4]}\n\
         {\"fn\": \"isEven\", \"args\": [3]}\n\
         {\"fn\": \"isPositive\", \"args\": [1]}\n",
    )
    .unwrap();
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 0,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
        sandbox: false,
    })
    .unwrap();
    harness::build(&dir).unwrap();

    let (before, _) = diff(&dir, Update::Read);
    assert_eq!(
        (before.failed, before.total),
        (3, 4),
        "{:?}",
        before.mismatches
    );
    let positive = before
        .groups
        .iter()
        .find(|g| g.function.as_deref() == Some("isPositive"))
        .unwrap()
        .id
        .clone();

    let (written, p) = diff(&dir, Update::Write);
    assert_eq!(p.known_failing, 3);
    assert!(written.groups.is_empty(), "{:?}", written.groups);

    let list = dir.join(known_failures::FILE);
    let text = std::fs::read_to_string(&list).unwrap();
    let kept: String = text
        .lines()
        .filter(|l| !l.ends_with("# isEven(4)"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(kept.lines().count() + 1, text.lines().count(), "{text}");
    std::fs::write(&list, kept).unwrap();

    let (after, p) = diff(&dir, Update::Read);
    assert_eq!((after.failed, p.known_failing), (1, 2));
    assert_eq!(after.groups.len(), 1, "{:?}", after.groups);
    let g = &after.groups[0];
    assert_eq!(
        (g.example["fn"].as_str(), &g.example["args"], g.cases),
        (Some("isEven"), &serde_json::json!([4]), 1)
    );

    let (_, examples) = harness::group_examples(&after, &positive, 5).unwrap();
    assert_eq!(examples.len(), 1, "{examples:?}");
    assert_eq!(
        (
            examples[0]["fn"].as_str(),
            &examples[0]["args"],
            &examples[0]["known_failure"]
        ),
        (
            Some("isPositive"),
            &serde_json::json!([1]),
            &serde_json::Value::Bool(true)
        )
    );
    std::fs::remove_dir_all(repo).unwrap();
}

#[test]
fn redaction_hides_fixed_case_arguments_and_keeps_known_failure_marks() {
    use serde_json::{Value, json};

    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "known-failures-redact",
        "export function echo(value: string): string { return value }\n",
        "pub fn echo(value: String) -> Result<String, String> { Ok(value) }\n",
    );
    let _cleanup = common::Scratch(repo.clone());
    let inputs = repo.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\":\"echo\",\"args\":[\"private-fixed-case\"]}\n\
         {\"fn\":\"echo\",\"args\":[\"private-failing-case\"]}\n",
    )
    .unwrap();
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 0,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
        sandbox: false,
    })
    .unwrap();
    // The stand-in lets the test change one result without rebuilding a native port.
    common::mark_built(&dir);
    std::fs::write(dir.join("index.cjs"), "exports.echo = () => 'wrong'\n").unwrap();
    let (_, progress) = diff(&dir, Update::Write);
    assert_eq!(progress.known_failing, 2);
    let saved = std::fs::read_to_string(dir.join(known_failures::FILE)).unwrap();
    let fixed_id = known_failures::read(&dir)
        .unwrap()
        .into_iter()
        .find(|e| e.written.contains("private-fixed-case"))
        .unwrap()
        .id();
    std::fs::write(
        dir.join("index.cjs"),
        "exports.echo = value => value === 'private-fixed-case' ? value : 'wrong'\n",
    )
    .unwrap();

    let run = |redact: bool, json: bool| {
        let mut cmd = common::cli();
        cmd.arg("diff").arg(&dir);
        if redact {
            cmd.arg("--redact");
        }
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let unredacted: Value = serde_json::from_str(&run(false, true)).unwrap();
    assert!(
        unredacted["progress"]["fixed"][0]["entry"]
            .as_str()
            .unwrap()
            .contains("private-fixed-case")
    );

    let assert_redacted = |report: &Value| {
        let text = report.to_string();
        for secret in ["private-fixed-case", "private-failing-case"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(report["progress"]["fixed"][0]["entry"], fixed_id);
        assert_eq!(report["progress"]["known_failing"], 1);
        assert_eq!(report["mismatches"][0]["known_failure"], true);
    };
    let redacted: Value = serde_json::from_str(&run(true, true)).unwrap();
    assert_redacted(&redacted);

    let text = run(true, false);
    assert!(!text.contains("private-fixed-case"), "{text}");
    assert!(!text.contains("private-failing-case"), "{text}");
    assert!(text.contains("(known failure) echo (case "), "{text}");

    let response = rust_anything::mcp::handle(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "diff", "arguments": { "crate": dir, "redact": true } }
    }))
    .unwrap();
    assert_redacted(&response["result"]["structuredContent"]);
    assert_eq!(
        std::fs::read_to_string(dir.join(known_failures::FILE)).unwrap(),
        saved,
        "redaction must not rewrite the list"
    );
}
