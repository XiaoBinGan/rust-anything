//! `fuzz` finds what the recording missed, and `record --pin-clock` makes clock and random
//! numbers recordable. Both build a real napi port, so they need `node` and cargo.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use rust_anything::bridge::{self, Kind};
use rust_anything::harness::{self, DiffOptions, RecordOptions};

const CLI: &str = env!("CARGO_BIN_EXE_rust-anything");

/// A TS repository with one file, bridged with napi into `<repo>/rust/unit`.
fn bridged(name: &str, file: &str, source: &str, port: &str) -> (PathBuf, PathBuf) {
    let repo = std::env::temp_dir().join(format!("rust-anything-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        format!(r#"{{ "name": "{name}", "private": true, "type": "module" }}"#),
    )
    .unwrap();
    std::fs::write(repo.join("src").join(file), source).unwrap();
    let dir = repo.join("rust/unit");
    bridge::bridge(&bridge::Options {
        root: &repo,
        unit: &format!("src/{file}"),
        kind: Some(Kind::Napi),
        out: Some(dir.clone()),
        // One package name per test: tests that share a name share a library in the build cache
        // while they run side by side, and one that plants a bug in `sum3` must not load the
        // `sum3` another test built correctly.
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

fn record(dir: &Path, count: usize) -> harness::RecordOutcome {
    harness::record(&RecordOptions {
        crate_dir: dir,
        count,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
        sandbox: false,
    })
    .unwrap()
}

fn diff(dir: &Path) -> harness::DiffOutcome {
    harness::diff(&DiffOptions {
        crate_dir: dir,
        module: None,
        ignore_key_order: false,
        float_tolerance: None,
        node_args: &[],
    })
    .unwrap()
}

/// What a failing test needs to say about the library it ran: CI could not show why a fuzz run
/// found nothing in a port that has a bug, so say which library was loaded, when it was built, and
/// who owns the shared build folder for this package name.
fn evidence(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut out = String::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "node") {
            let bytes = std::fs::read(&path).unwrap_or_default();
            let hash = Sha256::digest(&bytes);
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            out += &format!(
                "{}: {} bytes, sha256 {:x?}, modified {:?}\n",
                path.display(),
                bytes.len(),
                &hash[..6],
                modified
            );
        }
    }
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap_or_default();
    out += &format!(
        "port.rs has the planted branch: {}\n",
        port.contains("a > 1.0")
    );
    if let Ok(target) = rust_anything::cache::target_for(dir) {
        out += &format!(
            "target: {} (shared: {})\n",
            target.dir.display(),
            target.shared
        );
    }
    let owners = rust_anything::cache::shared_dir().join("owners.json");
    out += &format!(
        "owners.json: {}\n",
        std::fs::read_to_string(owners)
            .unwrap_or_default()
            .replace('\n', " ")
    );
    out
}

fn behavior(dir: &Path) -> bool {
    let gate = rust_anything::gate::gate(dir, &[]).unwrap();
    let check = gate
        .checks
        .iter()
        .find(|c| c.name == "behavior")
        .unwrap_or_else(|| panic!("no behavior check: {:?}", gate.checks));
    if !check.passed {
        // Say why: the checks around it show a stale build or a recording problem.
        eprintln!("behavior failed: {}\n{}", check.detail, evidence(dir));
        for c in &gate.checks {
            eprintln!(
                "  {} {}: {}",
                if c.passed { "pass" } else { "FAIL" },
                c.name,
                c.detail
            );
        }
    }
    check.passed
}

#[test]
fn fuzz_finds_a_mismatch_the_recording_missed_and_keep_makes_gate_fail() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "fuzz",
        "calc.ts",
        "export function sum3(a: number, b: number, c: number): number {\n  return a + b + c\n}\n",
        "pub fn sum3(a: f64, b: f64, c: f64) -> Result<f64, String> {\n    \
         if a > 1.0 && b > 1.0 && c > 1.0 {\n        Ok(a + b)\n    } else {\n        \
         Ok(a + b + c)\n    }\n}\n",
    );
    record(&dir, 2);
    harness::build(&dir).unwrap();
    let recorded = diff(&dir);
    assert_eq!(recorded.failed, 0, "{:?}", recorded.mismatches);
    assert!(behavior(&dir), "the recorded cases all match");
    let before = std::fs::read_to_string(dir.join(harness::CASES)).unwrap();

    let fuzz = |extra: &[&str]| {
        let out = Command::new(CLI)
            .args(["fuzz", "--seed", "7", "--cases", "100", "--json"])
            .args(extra)
            .arg(&dir)
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code(), report)
    };
    let (code, found) = fuzz(&[]);
    assert_eq!(code, Some(1), "{found}\n{}", evidence(&dir));
    assert_eq!(found["seed"], 7);
    let failed = found["failed"].as_u64().unwrap();
    assert!(failed > 0, "{found}");
    assert!(
        found["mismatches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["fn"] == "sum3"),
        "{found}"
    );
    assert_eq!(found["kept"], 0);
    assert_eq!(
        std::fs::read_to_string(dir.join(harness::CASES)).unwrap(),
        before,
        "fuzz without --keep leaves the recording as it was"
    );

    let (_, again) = fuzz(&[]);
    assert_eq!(again["failed"], found["failed"], "a seed replays");

    let (code, kept) = fuzz(&["--keep"]);
    assert_eq!(code, Some(1));
    assert_eq!(kept["kept"].as_u64().unwrap(), failed, "{kept}");
    let after = std::fs::read_to_string(dir.join(harness::CASES)).unwrap();
    assert!(after.starts_with(&before));
    assert_eq!(
        after.lines().count(),
        before.lines().count() + usize::try_from(failed).unwrap()
    );
    assert!(!behavior(&dir), "gate checks the kept cases");

    // Each gate appended its result to the repository's audit log.
    let log = rust_anything::audit::read(&repo).unwrap();
    let gates: Vec<_> = log.entries.iter().filter(|e| e.change == "gate").collect();
    assert_eq!(gates.len(), 2, "{:?}", log.entries);
    assert!(
        gates
            .iter()
            .all(|e| e.crate_dir.as_deref() == Some("rust/unit"))
    );
    let cases = |e: &rust_anything::audit::Entry| e.cases.map(|c| (c.matched, c.total));
    let (matched, total) = cases(gates[0]).unwrap();
    assert_eq!(matched, total, "{:?}", gates[0]);
    let (matched, total) = cases(gates[1]).unwrap();
    assert_eq!(
        total - matched,
        usize::try_from(failed).unwrap(),
        "{:?}",
        gates[1]
    );
    let result = gates[1].gate.as_ref().unwrap();
    assert!(!result.passed);
    assert!(result.failed.iter().any(|f| f == "behavior"), "{result:?}");
    assert!(result.checks_passed < result.checks);

    // The last gate is saved in the crate, stamped with the port version it ran on, with the
    // behavior check as numbers and no absolute repository path.
    let saved: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(rust_anything::state::LAST_GATE)).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["schema"], "rust-anything/gate@1");
    assert_eq!(saved["passed"], false);
    assert!(
        saved["failed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "behavior"),
        "{saved}"
    );
    assert_eq!(saved["port"], rust_anything::state::port_version(&dir));
    let total_now = saved["behavior"]["total"].as_u64().unwrap();
    assert_eq!(
        total_now - saved["behavior"]["matched"].as_u64().unwrap(),
        failed
    );
    let repo_path = repo.to_string_lossy().to_string();
    assert!(!saved.to_string().contains(&repo_path), "{saved}");

    // Also check the printed line once without --json.
    std::fs::write(dir.join(harness::CASES), &before).unwrap();
    let raw = Command::new(CLI)
        .args(["fuzz", "--seed", "7", "--cases", "100", "--keep"])
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(raw.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&raw.stdout);
    let case_noun = if failed == 1 { "case" } else { "cases" };
    assert!(
        stdout.contains(&format!("Kept {failed} {case_noun} in ")),
        "{stdout}"
    );

    std::fs::remove_dir_all(&repo).unwrap();
}

#[test]
fn a_fuzz_run_with_no_fresh_cases_says_so_instead_of_reading_like_a_pass() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "fuzz-nothing-fresh",
        "calc.ts",
        "export function add(a: number, b: number): number {\n  return a + b\n}\n",
        "pub fn add(a: f64, b: f64) -> Result<f64, String> {\n    Ok(a + b)\n}\n",
    );
    record(&dir, 2);
    harness::build(&dir).unwrap();
    let fuzz = |extra: &[&str]| {
        Command::new(CLI)
            .args(["fuzz", "--seed", "5", "--cases", "3"])
            .args(extra)
            .arg(&dir)
            .output()
            .unwrap()
    };
    // A first run finds fresh cases and saves them (`--keep=all`); the same seed and size again
    // generates the same cases, all of them already recorded, so it has nothing left to try.
    let first = fuzz(&["--keep=all"]);
    let first_out = String::from_utf8_lossy(&first.stdout);
    assert!(first_out.contains("fresh cases match"), "{first_out}");
    let text = fuzz(&[]);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert_eq!(text.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("No fresh cases"), "{stdout}");
    assert!(
        stdout.contains("larger --cases or another --seed"),
        "{stdout}"
    );
    assert!(!stdout.contains("0/0"), "{stdout}");
    // The JSON keeps its fields: no new case was generated, and nothing failed.
    let json: serde_json::Value = serde_json::from_slice(&fuzz(&["--json"]).stdout).unwrap();
    assert_eq!(json["cases"], 0, "{json}");
    assert_eq!(json["failed"], 0, "{json}");
    std::fs::remove_dir_all(&repo).unwrap();
}

#[test]
fn pinned_clock_and_random_numbers_are_recorded_and_matched_by_a_rust_port() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "pinned",
        "stamp.ts",
        "export function stamp(utc: boolean): string {\n  \
         const id = Math.floor(Math.random() * 1000000)\n  \
         return `${utc}@${Date.now()}/${new Date().getTime()}#${id}`\n}\n\n\
         export function roll(sides: number): number {\n  \
         return Math.floor(Math.random() * sides) + Math.floor(Math.random() * sides)\n}\n",
        "mod pinned;\n\n\
         pub fn stamp(utc: bool) -> Result<String, String> {\n    \
         let id = (pinned::random() * 1_000_000.0).floor();\n    \
         Ok(format!(\"{utc}@{}/{}#{id}\", pinned::now_ms(), pinned::now_ms()))\n}\n\n\
         pub fn roll(sides: f64) -> Result<f64, String> {\n    \
         let first = (pinned::random() * sides).floor();\n    \
         Ok(first + (pinned::random() * sides).floor())\n}\n",
    );
    let helper = rust_anything::pin::set(&dir, true).unwrap();
    assert_eq!(helper, Some(dir.join(rust_anything::pin::HELPER)));
    let first = record(&dir, 20);
    assert_eq!(first.pinned, Some(rust_anything::pin::Pin::default()));
    let cases = std::fs::read_to_string(dir.join(harness::CASES)).unwrap();
    assert!(cases.contains("@1700000000000/1700000000000#"), "{cases}");
    record(&dir, 20);
    assert_eq!(
        std::fs::read_to_string(dir.join(harness::CASES)).unwrap(),
        cases,
        "a pinned recording is the same every time"
    );

    harness::build(&dir).unwrap();
    let matched = diff(&dir);
    assert_eq!(matched.failed, 0, "{:?}", matched.mismatches);
    assert!(matched.total > 20);
    let fmt = Command::new("cargo")
        .arg("fmt")
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(fmt.success());
    let gate = rust_anything::gate::gate(&dir, &[]).unwrap();
    assert!(gate.passed, "{:?}", gate.checks);

    rust_anything::pin::set(&dir, false).unwrap();
    assert!(!dir.join(rust_anything::pin::FILE).exists());
    std::fs::remove_dir_all(&repo).unwrap();
}

#[test]
fn a_negative_or_nan_time_names_the_range_and_the_value() {
    // `--time -1` (with a space) used to be refused by clap as an unexpected argument, and the
    // other spellings got "`--time` takes seconds". The check runs before the crate is read.
    let dir = std::env::temp_dir().join(format!("rust-anything-fuzz-time-{}", std::process::id()));
    let dir_arg = dir.to_str().unwrap();
    for (args, value) in [
        (vec!["fuzz", dir_arg, "--time", "-1"], "-1"),
        (vec!["fuzz", dir_arg, "--time=-1"], "-1"),
        (vec!["fuzz", dir_arg, "--time", "NaN"], "NaN"),
    ] {
        let out = Command::new(CLI).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "`--time` must be 0 or more seconds (0 runs one round), not {value}"
            )),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn unsupported_bridge_names_the_language_and_the_bridge_in_words() {
    fn error_for(language: &str, kind: &str) -> String {
        let dir = std::env::temp_dir().join(format!(
            "pin-message-{}-{language}-{kind}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema": "1",
            "root": dir,
            "unit": "add",
            "language": language,
            "kind": kind,
            "crate_name": "add-rs",
            "exports": [],
        });
        std::fs::write(
            dir.join(rust_anything::bridge::MANIFEST),
            manifest.to_string(),
        )
        .unwrap();
        let err = rust_anything::pin::set(&dir, true).unwrap_err().to_string();
        let _ = std::fs::remove_dir_all(&dir);
        err
    }

    let wasm = error_for("ts", "wasm");
    assert!(
        wasm.contains("this crate is TypeScript/JavaScript with the wasm-bindgen bridge"),
        "{wasm}"
    );

    let ffi = error_for("go", "ffi");
    assert!(
        ffi.contains("this crate is Go with a JSON dispatcher bridge"),
        "{ffi}"
    );

    let c_abi = error_for("c", "c-abi");
    assert!(
        c_abi.contains("this crate is C with the C ABI bridge"),
        "{c_abi}"
    );
}

/// What a gate run says about one check.
fn check_of(gate: &rust_anything::gate::GateOutcome, name: &str) -> Option<bool> {
    gate.checks
        .iter()
        .find(|c| c.name == name)
        .map(|c| c.passed)
}

#[test]
fn gate_fails_closed_on_the_recording_known_diffs_and_a_port_that_runs_the_original() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged(
        "gate-closed",
        "calc.ts",
        "export function sum3(a: number, b: number, c: number): number {\n  return a + b + c\n}\n",
        "pub fn sum3(a: f64, b: f64, c: f64) -> Result<f64, String> {\n    Ok(a + b + c)\n}\n",
    );
    record(&dir, 5);
    harness::build(&dir).unwrap();
    let gate = |args: &rust_anything::gate::GateOptions| {
        rust_anything::gate::gate_with(&dir, &[], args).unwrap()
    };
    let none = rust_anything::gate::GateOptions::default();

    // A recording as `record` wrote it, and a port that computes: every new check passes.
    let first = gate(&none);
    for name in ["recording", "runtime", "literals", "panics", "behavior"] {
        assert_eq!(
            check_of(&first, name),
            Some(true),
            "{name}: {:?}",
            first.checks
        );
    }
    let text = rust_anything::gate::text(&first);
    assert!(text.starts_with("comparison: exact\n"), "{text}");

    // The fingerprint file is deleted: before, no `recording` row at all and "Gate passed".
    let saved = std::fs::read_to_string(dir.join("recorded-from.json")).unwrap();
    std::fs::remove_file(dir.join("recorded-from.json")).unwrap();
    let g = gate(&none);
    assert!(!g.passed);
    assert_eq!(check_of(&g, "recording"), Some(false), "{:?}", g.checks);
    std::fs::write(dir.join("recorded-from.json"), &saved).unwrap();
    assert!(gate(&none).passed, "restored, it passes again");

    // A known-diffs entry nobody has read fails until it is accepted by number, and the
    // comparison line then says it is there.
    std::fs::write(
        dir.join("known-diffs.jsonl"),
        "{\"fn\":\"sum3\",\"args\":[1,2,3],\"actual\":{\"ok\":7},\"reason\":\"rounding\"}\n",
    )
    .unwrap();
    let g = gate(&none);
    assert_eq!(
        check_of(&g, "accepted diffs"),
        Some(false),
        "{:?}",
        g.checks
    );
    assert!(!g.passed);
    assert!(rust_anything::gate::text(&g).contains("1 known difference in known-diffs.jsonl"));
    std::fs::remove_file(dir.join("known-diffs.jsonl")).unwrap();

    // A port that runs the original: the behavior check was green for it.
    let port = std::fs::read_to_string(dir.join("src/port.rs")).unwrap();
    std::fs::write(
        dir.join("src/port.rs"),
        format!(
            "{port}\nfn original() {{ let _ = std::process::Command::new(\"node\").arg(\"calc.js\").output(); }}\n"
        ),
    )
    .unwrap();
    let g = gate(&none);
    assert_eq!(check_of(&g, "runtime"), Some(false), "{:?}", g.checks);
    assert!(!g.passed);
    std::fs::remove_dir_all(repo).unwrap();
}

const PAYLOAD_TS: &str = r#"export function payloadDate(raw: string): string | null {
  try {
    const at = JSON.parse(Buffer.from(raw, "base64url").toString("utf8")).at;
    const ms = Date.parse(at);
    return Number.isFinite(ms) ? new Date(ms).toISOString() : null;
  } catch { return null; }
}
"#;

const ISO_ONLY_PORT: &str = r#"#![forbid(unsafe_code)]

fn b64url(s: &str) -> Option<Vec<u8>> {
    let a = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut acc, mut bits, mut out) = (0u32, 0u32, Vec::new());
    for c in s.bytes() {
        let v = a.iter().position(|&x| x == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn iso(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || *b.last()? != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let ms = if b[19] == b'.' { n(20..23)? } else { 0 };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    let t = days(y, mo, d) * 86_400_000 + ((h * 60 + mi) * 60 + se) * 1000 + ms;
    let dd = t.div_euclid(86_400_000);
    let r = t.rem_euclid(86_400_000);
    let z = dd + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let mon = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = yoe + era * 400 + i64::from(mon <= 2);
    Some(format!(
        "{yr:04}-{mon:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        r / 3_600_000,
        r / 60_000 % 60,
        r / 1000 % 60,
        r % 1000
    ))
}

pub fn payload_date(raw: String) -> Result<Option<String>, String> {
    let Some(bytes) = b64url(&raw) else { return Ok(None) };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Ok(None) };
    Ok(v.get("at").and_then(|a| a.as_str()).and_then(iso))
}
"#;

fn inner_at(raw: &serde_json::Value) -> Option<String> {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut acc, mut bits, mut bytes) = (0u32, 0u32, Vec::new());
    for c in raw.as_str()?.bytes() {
        acc = (acc << 6) | alphabet.iter().position(|&x| x == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((acc >> bits) as u8);
        }
    }
    let payload: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    payload["at"].as_str().map(str::to_string)
}

fn missed_dates(mismatches: &[serde_json::Value]) -> Vec<String> {
    mismatches
        .iter()
        .filter(|m| m["fn"] == "payloadDate" && m["expected"]["ok"].is_string())
        .filter_map(|m| inner_at(&m["args"][0]))
        .collect()
}

#[test]
fn record_and_fuzz_vary_a_date_inside_a_base64url_json_argument() {
    if !common::have("node") {
        return;
    }
    let (repo, dir) = bridged("payload", "payload.ts", PAYLOAD_TS, ISO_ONLY_PORT);
    let inputs = repo.join("inputs.jsonl");
    std::fs::write(
        &inputs,
        "{\"fn\":\"payloadDate\",\"args\":[\"eyJhdCI6IjIwMjYtMTEtMjVUMTA6MDA6MDBaIn0\"]}\n",
    )
    .unwrap();
    harness::record(&RecordOptions {
        crate_dir: &dir,
        count: 20,
        inputs: Some(&inputs),
        module: None,
        resolve_from: None,
        node_args: &[],
        sandbox: false,
    })
    .unwrap();
    harness::build(&dir).unwrap();
    let recorded = diff(&dir);
    let missed = missed_dates(&recorded.mismatches);
    assert!(
        recorded.failed > 0 && !missed.is_empty(),
        "the recording varies the date inside the payload: {:?}",
        recorded.mismatches
    );

    std::fs::write(
        dir.join(harness::CASES),
        std::fs::read_to_string(&inputs)
            .unwrap()
            .replace("]}", "],\"ok\":\"2026-11-25T10:00:00.000Z\"}"),
    )
    .unwrap();
    let out = Command::new(CLI)
        .args(["fuzz", "--seed", "1", "--cases", "30", "--json"])
        .arg(&dir)
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let fuzzed = missed_dates(report["mismatches"].as_array().unwrap());
    assert!(
        report["failed"].as_u64().unwrap() > 0 && !fuzzed.is_empty(),
        "fuzz varies the date inside a recorded payload: {report}"
    );
    std::fs::remove_dir_all(&repo).unwrap();
}
