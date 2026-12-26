//! Replays recorded calls whose expected answers were changed. A port that computes its results
//! fails every one of them. One that is reported as matching returned what the replay expected,
//! so the port, or the driver that judges it, does not compare anything.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;
use serde_json::value::RawValue;

use crate::bridge::Manifest;
use crate::evidence::{Against, Claim};
use crate::gate::Check;
use crate::harness::{self, CASES, DiffOptions, ReplayFailures};
use crate::report::count;

const NAME: &str = "canary";
const PER_FUNCTION: usize = 8;
const IN_TOTAL: usize = 200;

struct Planted {
    lines: Vec<String>,
    changed: BTreeSet<usize>,
    functions: usize,
    uncovered: usize,
}

struct Answer {
    line: usize,
    at: Range<usize>,
}

pub fn check(crate_dir: &Path, manifest: &Manifest, node_args: &[String]) -> Check {
    match replay(crate_dir, manifest, node_args) {
        Ok(check) => check,
        Err(e) => Check::new(
            NAME,
            false,
            format!("the recording with changed answers could not be replayed: {e:#}"),
        )
        .with_claim(Claim::not_run(
            NAME,
            Against::Original,
            "the replay with changed answers",
            "could not finish",
        )),
    }
}

fn replay(crate_dir: &Path, manifest: &Manifest, node_args: &[String]) -> Result<Check> {
    let file = crate_dir.join(CASES);
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let listed = Listed::read(crate_dir)?;
    let planted = plant(&text, manifest, &|case| listed.holds(case));
    let n = planted.changed.len();
    if n == 0 {
        let reason = "no plain recorded answer to change";
        return Ok(Check::not_run(
            NAME,
            reason,
            "skipped: only a plain string, number or boolean is changed, and no recorded call that \
             must match answers with one"
                .into(),
        )
        .with_claim(Claim::not_run(
            NAME,
            Against::Original,
            "the replay with changed answers",
            reason,
        )));
    }
    let opts = DiffOptions {
        crate_dir,
        module: None,
        ignore_key_order: false,
        node_args,
        float_tolerance: None,
    };
    let sample: Vec<&str> = planted
        .changed
        .iter()
        .map(|&i| planted.lines[i].as_str())
        .collect();
    let matched = match matching(&opts, manifest, &sample, &|_| true) {
        Ok(matched) if matched.is_empty() => matched,
        _ => {
            let whole: Vec<&str> = planted.lines.iter().map(String::as_str).collect();
            matching(&opts, manifest, &whole, &|i| planted.changed.contains(&i))?
        }
    };
    let calls = count(n, "recorded call");
    let functions = count(planted.functions, "function");
    let left_out = if planted.uncovered == 0 {
        String::new()
    } else {
        format!(
            "; {} without a plain answer to change left out",
            count(planted.uncovered, "export")
        )
    };
    let check = if matched.is_empty() {
        Check::new(
            NAME,
            true,
            format!(
                "{calls} of {functions} replayed with a changed expected answer, and every one \
                 was reported as different{left_out}"
            ),
        )
    } else {
        let names: BTreeSet<&str> = matched.iter().map(String::as_str).collect();
        Check::new(
            NAME,
            false,
            format!(
                "{} of {calls} with a changed expected answer came back as matching ({}): the \
                 port returns what the replay expects, or the replay does not compare{left_out}",
                matched.len(),
                names.into_iter().collect::<Vec<_>>().join(", ")
            ),
        )
        .with_fix(Some(
            "make the port compute its results from its arguments: it must not read the \
             recording, nor write or end the replay that checks it"
                .into(),
        ))
    };
    Ok(check.with_claim(
        Claim::tested(
            NAME,
            Against::Original,
            matched.is_empty(),
            format!("the replay with {}", count(n, "changed answer")),
        )
        .inputs(n, "recorded, answer changed", None),
    ))
}

fn matching(
    opts: &DiffOptions,
    manifest: &Manifest,
    lines: &[&str],
    changed: &dyn Fn(usize) -> bool,
) -> Result<Vec<String>> {
    let outcome = harness::diff_text(opts, manifest, &(lines.join("\n") + "\n"))?;
    let mut failures = ReplayFailures::new(&outcome, "the replay with changed answers")?;
    let mut matched = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let case = harness::parse_deep(line)?;
        if !failures.take(&case)? && changed(i) {
            matched.push(case["fn"].as_str().unwrap_or_default().to_string());
        }
    }
    Ok(matched)
}

struct Listed {
    functions: HashSet<String>,
    diffs: HashSet<String>,
    failures: HashSet<(String, String)>,
}

impl Listed {
    fn read(crate_dir: &Path) -> Result<Self> {
        let (by_function, by_call): (Vec<Value>, Vec<Value>) =
            crate::recording::known_diffs(crate_dir)?
                .into_iter()
                .partition(|d| d.get("when").is_some());
        Ok(Self {
            functions: by_function
                .iter()
                .filter_map(|d| d["fn"].as_str().map(str::to_string))
                .collect(),
            diffs: by_call
                .iter()
                .map(|d| crate::fuzz::key(&d["fn"], &d["args"]))
                .collect(),
            failures: crate::known_failures::read(crate_dir)?
                .into_iter()
                .map(|e| (e.name, e.case))
                .collect(),
        })
    }

    fn holds(&self, case: &Value) -> bool {
        let (name, args) = crate::fuzz::case_mismatch_input(case);
        let shown = serde_json::json!({ "fn": name, "args": args });
        self.failures.contains(&crate::known_failures::id(&shown))
            || name.as_str().is_some_and(|n| self.functions.contains(n))
            || self.diffs.contains(&crate::fuzz::key(name, &args))
    }
}

fn plant(text: &str, manifest: &Manifest, listed: &dyn Fn(&Value) -> bool) -> Planted {
    let mut lines: Vec<String> = crate::lang::without_bom(text)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    let mut seen = HashSet::new();
    let mut names = BTreeSet::new();
    let mut answers: BTreeMap<String, Vec<Answer>> = BTreeMap::new();
    for (line, text) in lines.iter().enumerate() {
        let Ok(case) = harness::parse_deep(text) else {
            continue;
        };
        let Some(name) = case["fn"].as_str().or_else(|| case["class"].as_str()) else {
            continue;
        };
        names.insert(name.to_string());
        if !seen.insert(crate::fuzz::case_id_for_language(&case, manifest.language))
            || listed(&case)
        {
            continue;
        }
        if let Some(at) = plain_answer(text) {
            answers
                .entry(name.to_string())
                .or_default()
                .push(Answer { line, at });
        }
    }
    let tolerance = manifest.float_tolerance.unwrap_or(0.0);
    let each = (IN_TOTAL / answers.len().max(1)).clamp(1, PER_FUNCTION);
    let mut swaps = Vec::new();
    let mut functions = 0;
    for found in answers.values().take(IN_TOTAL) {
        let others: Vec<&str> = found
            .iter()
            .map(|a| &lines[a.line][a.at.clone()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let picked = each.min(found.len());
        let before = swaps.len();
        for i in 0..picked {
            let answer = &found[i * found.len() / picked];
            let token = &lines[answer.line][answer.at.clone()];
            if let Some(other) = another(token, &others, i, tolerance) {
                swaps.push((answer.line, answer.at.clone(), other));
            }
        }
        functions += usize::from(swaps.len() > before);
    }
    let mut changed = BTreeSet::new();
    for (line, at, other) in swaps {
        lines[line].replace_range(at, &other);
        changed.insert(line);
    }
    Planted {
        lines,
        changed,
        uncovered: names.len() - functions,
        functions,
    }
}

fn plain_answer(line: &str) -> Option<Range<usize>> {
    let fields: BTreeMap<String, &RawValue> = serde_json::from_str(line).ok()?;
    let token = fields
        .get("ok")
        .filter(|_| fields.contains_key("fn"))?
        .get();
    if !token.starts_with(|c: char| c == '"' || c == '-' || c.is_ascii_digit())
        && !matches!(token, "true" | "false")
    {
        return None;
    }
    let start = token.as_ptr() as usize - line.as_ptr() as usize;
    Some(start..start + token.len())
}

fn another(token: &str, others: &[&str], from: usize, tolerance: f64) -> Option<String> {
    (0..others.len())
        .map(|i| others[(from + i) % others.len()])
        .find(|other| differs(token, other, tolerance))
        .map(str::to_string)
        .or_else(|| {
            made_up(token)
                .into_iter()
                .find(|other| differs(token, other, tolerance))
        })
}

fn made_up(token: &str) -> Vec<String> {
    let all = |tokens: &[&str]| tokens.iter().map(ToString::to_string).collect();
    if let Some(text) = token.strip_suffix('"') {
        vec![format!("{text}~\"")]
    } else if matches!(token, "true" | "false") {
        all(&["true", "false"])
    } else if token.contains(['.', 'e', 'E']) {
        all(&["0.5", "1.5", "-1000.5", "1000.5"])
    } else {
        all(&["0", "1"])
    }
}

fn differs(a: &str, b: &str, tolerance: f64) -> bool {
    let parsed = |t: &str| serde_json::from_str::<Value>(t).ok();
    match (parsed(a), parsed(b)) {
        (Some(Value::String(a)), Some(Value::String(b))) => a != b,
        (Some(Value::Bool(a)), Some(Value::Bool(b))) => a != b,
        (Some(Value::Number(a)), Some(Value::Number(b))) => match (a.as_f64(), b.as_f64()) {
            (Some(a), Some(b)) => !crate::tolerance::near(a, b, tolerance),
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(tolerance: Option<f64>) -> Manifest {
        serde_json::from_value(serde_json::json!({
            "schema": "rust-anything/bridge@1", "root": ".", "unit": "grade.go", "language": "go", "kind": "ffi",
            "crate_name": "grade-rs", "exports": [], "float_tolerance": tolerance,
        }))
        .unwrap()
    }

    fn planted(lines: &[&str], tolerance: Option<f64>) -> Planted {
        plant(&lines.join("\n"), &manifest(tolerance), &|_| false)
    }

    #[test]
    fn an_answer_is_swapped_for_another_one_of_the_same_function_in_place() {
        let lines = [
            r#"{"fn": "grade", "args": [95], "ok": "excellent", "post": true}"#,
            r#"{"fn": "grade", "args": [10], "ok": "failing", "post": true}"#,
            r#"{"fn": "other", "args": [10], "ok": "elsewhere", "post": true}"#,
        ];
        let p = planted(&lines, None);
        assert_eq!(p.lines[0], lines[0].replace("excellent", "failing"));
        assert_eq!(p.lines[1], lines[1].replace("failing", "excellent"));
        assert_eq!(p.lines[2], lines[2].replace("elsewhere", "elsewhere~"));
        assert_eq!((p.changed.len(), p.functions, p.uncovered), (3, 2, 0));
    }

    #[test]
    fn only_plain_answers_change_and_the_others_are_counted() {
        let lines = [
            r#"{"fn":"list","args":[1],"ok":[1,2]}"#,
            r#"{"fn":"none","args":[1],"ok":null}"#,
            r#"{"fn":"big","args":[1],"ok":{"$int":"9223372036854775808"}}"#,
            r#"{"fn":"throws","args":[1],"error":"no"}"#,
            r#"{"class":"Box","ctor":[],"calls":[],"results":[{"ok":true}]}"#,
        ];
        let p = planted(&lines, None);
        assert_eq!(p.lines, lines);
        assert_eq!((p.changed.len(), p.functions, p.uncovered), (0, 0, 5));
    }

    #[test]
    fn a_changed_answer_is_further_away_than_the_tolerance() {
        assert!(!differs("1.0", "1.0000001", 1e-6));
        assert!(differs("1.0", "1.0000001", 0.0));
        for tolerance in [0.0, 1e-9, 0.9, 0.999] {
            for token in [
                "0", "7", "-3", "0.3", "1.5", "1e300", "-0.0", "true", "\"a\"",
            ] {
                let other = another(token, &[token], 0, tolerance).unwrap();
                assert!(
                    differs(token, &other, tolerance),
                    "{token} {tolerance} {other}"
                );
            }
        }
        let lines = [
            r#"{"fn":"f","args":[1],"ok":10.0}"#,
            r#"{"fn":"f","args":[2],"ok":10.5}"#,
        ];
        let p = planted(&lines, Some(0.5));
        assert_eq!(p.changed.len(), 2);
        assert!(p.lines[0].contains(r#""ok":0.5"#), "{}", p.lines[0]);
    }

    #[test]
    fn numbers_that_a_double_cannot_tell_apart_are_not_a_change() {
        assert!(!differs("9007199254740993", "9007199254740992", 0.0));
        assert!(!differs("0", "-0.0", 0.0));
    }

    #[test]
    fn a_call_recorded_twice_changes_once_and_a_listed_call_does_not() {
        let lines = [
            r#"{"fn":"f","args":[1],"ok":1}"#,
            r#"{"fn":"f","args":[1],"ok":1}"#,
            r#"{"fn":"f","args":[2],"ok":2}"#,
        ];
        let p = plant(&lines.join("\n"), &manifest(None), &|c| c["args"][0] == 2);
        assert_eq!(p.changed, BTreeSet::from([0]));
        assert_eq!(p.lines[1], lines[1]);
        assert_eq!(p.lines[2], lines[2]);
    }

    #[test]
    fn a_call_is_listed_by_its_arguments_its_hash_or_its_function() {
        let dir = crate::app::temp_dir("canary-listed").unwrap();
        let _scratch = harness::Scratch(dir.clone());
        let call = |name: &str, n: f64| serde_json::json!({ "fn": name, "args": [n], "ok": 1 });
        std::fs::write(
            dir.join(crate::recording::KNOWN_DIFFS),
            "{\"fn\":\"f\",\"args\":[1],\"actual\":{\"ok\":2},\"reason\":\"r\"}\n\
             {\"fn\":\"big\",\"when\":\"int-beyond-i64\",\"reason\":\"r\"}\n",
        )
        .unwrap();
        let (name, case) = crate::known_failures::id(&call("g", 3.0));
        std::fs::write(
            dir.join(crate::known_failures::FILE),
            format!("{name} {case}\n"),
        )
        .unwrap();
        let listed = Listed::read(&dir).unwrap();
        for held in [
            call("f", 1.0),
            call("g", 3.0),
            call("big", 1.0),
            call("big", 2.0),
        ] {
            assert!(listed.holds(&held), "{held}");
        }
        for free in [call("f", 2.0), call("g", 1.0), call("h", 1.0)] {
            assert!(!listed.holds(&free), "{free}");
        }
    }

    #[test]
    fn the_sample_is_bounded_per_function_and_in_total() {
        let case = |f: usize, n: usize| format!(r#"{{"fn":"f{f}","args":[{n}],"ok":{n}}}"#);
        let count = |functions: usize, calls: usize| {
            let text: Vec<String> = (0..functions)
                .flat_map(|f| (0..calls).map(move |n| case(f, n)))
                .collect();
            let p = plant(&text.join("\n"), &manifest(None), &|_| false);
            (p.changed.len(), p.functions, p.uncovered)
        };
        assert_eq!(count(1, 50), (8, 1, 0));
        assert_eq!(count(1, 3), (3, 1, 0));
        assert_eq!(count(50, 20), (200, 50, 0));
        assert_eq!(count(250, 2), (200, 200, 50));
    }

    #[test]
    fn the_sample_reaches_across_the_recording() {
        let lines: Vec<String> = (0..80)
            .map(|n| format!(r#"{{"fn":"f","args":[{n}],"ok":{n}}}"#))
            .collect();
        let p = plant(&lines.join("\n"), &manifest(None), &|_| false);
        assert_eq!(
            p.changed.into_iter().collect::<Vec<_>>(),
            [0, 10, 20, 30, 40, 50, 60, 70]
        );
    }

    #[test]
    fn a_leading_bom_does_not_hide_the_first_case() {
        let first = format!("\u{feff}{}", r#"{"fn":"f","args":[1],"ok":1}"#);
        let p = planted(&[first.as_str()], None);
        assert_eq!(p.changed, BTreeSet::from([0]));
        assert!(p.lines[0].contains(r#""ok":0"#), "{}", p.lines[0]);
        assert_eq!((p.functions, p.uncovered), (1, 0));
    }
}
