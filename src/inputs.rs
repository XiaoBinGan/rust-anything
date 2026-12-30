//! The inputs `record`, `fuzz` and held-out add to the generated ones: calls around the constants
//! of the source, and every call of a small declared domain. Both come from [`crate::boundaries`].

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::boundaries::{self, MAX_CASES};
use crate::bridge::Manifest;
use crate::harness::{self, RecordOptions};
use crate::lang::Lang;
use crate::ts::exports::{ExportedFn, LocalType, Param};

pub const BOUNDARY: &str = "boundary";
pub const DOMAIN: &str = "domain";
const BASES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompleteDomain {
    pub function: String,
    pub calls: usize,
    #[serde(skip)]
    module: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Boundary {
    pub inputs: usize,
    pub constants: usize,
    pub used: usize,
    pub left_out: usize,
    pub unread: usize,
    pub domains: Vec<CompleteDomain>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Boundary {
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.constants > 0 {
            out.push(
                boundaries::Boundaries {
                    args: vec![Value::Null; self.inputs],
                    constants: self.constants,
                    used: self.used,
                    left_out: self.left_out,
                    unread: self.unread,
                    notes: Vec::new(),
                }
                .line(),
            );
        }
        out.extend(self.notes.iter().cloned());
        out
    }
}

impl CompleteDomain {
    pub fn line(&self) -> String {
        format!(
            "tested: all {} of the declared domain of `{}`",
            crate::report::count(self.calls, "call"),
            self.function
        )
    }
}

pub(crate) struct Wanted<'a> {
    pub opts: &'a RecordOptions<'a>,
    pub manifest: &'a Manifest,
    pub port: Option<&'a str>,
    pub bases: &'a [Value],
    pub effects: bool,
    pub salt: u64,
}

pub(crate) struct Added {
    pub cases: Vec<Value>,
    pub boundary: Boundary,
    pub domains: Vec<(CompleteDomain, HashSet<String>)>,
    pub incomplete_domain_ids: HashSet<String>,
}

pub(crate) fn added(w: &Wanted) -> Result<Added> {
    let m = w.manifest;
    let mut out = Added {
        cases: Vec::new(),
        boundary: Boundary::default(),
        domains: Vec::new(),
        incomplete_domain_ids: HashSet::new(),
    };
    if w.opts.count == 0 {
        return Ok(out);
    }
    let environment: Vec<(String, String)> = harness::unicode_env().collect();
    let texts = !w.effects && only_computes(m);
    let mut types: BTreeMap<&str, Vec<LocalType>> = BTreeMap::new();
    for f in &m.exports {
        if !types.contains_key(f.file.as_str()) {
            let found = match m.language {
                Lang::Ts | Lang::Python => boundaries::types_of(m, &f.file)?,
                _ => Vec::new(),
            };
            types.insert(&f.file, found);
        }
        let types = &types[f.file.as_str()];
        let module = harness::module_path(w.opts, m, &f.file)?;
        let mut push = |args: Value, source: &str| {
            let mut case = json!({ "fn": f.name, "module": module, "args": args });
            harness::split_named(m.language, &f.params, &mut case);
            let id = crate::fuzz::case_id_for_language(&case, m.language);
            case[crate::recording::FROM] = json!({ "source": source });
            out.cases.push(case);
            id
        };
        if !f.params.is_empty()
            && let Ok(calls) = boundaries::complete_domain(m, f, types)
        {
            if w.salt == 0 && calls.len() > w.opts.count.max(MAX_CASES) {
                out.boundary.notes.push(format!(
                    "the {} of the declared domain of `{}` are more than `--count`: the held-out \
                     check runs them all when the original is fast enough",
                    crate::report::count(calls.len(), "call"),
                    f.name
                ));
                continue;
            }
            let domain = CompleteDomain {
                function: f.name.clone(),
                calls: calls.len(),
                module: module.clone(),
            };
            let ids = calls.into_iter().map(|args| push(args, DOMAIN)).collect();
            out.boundary.domains.push(domain.clone());
            out.domains.push((domain, ids));
            continue;
        }
        let found = boundaries::for_export(&boundaries::Request {
            manifest: m,
            export: f,
            types,
            port: w.port,
            bases: &bases(f, w.bases, m.language),
            texts,
            salt: w.salt,
            cases: w.opts.count.min(MAX_CASES),
        });
        let total = &mut out.boundary;
        total.inputs += found.args.len();
        total.constants += found.constants;
        total.used += found.used;
        total.left_out += found.left_out;
        total.unread += found.unread;
        for note in found.notes {
            if !total.notes.contains(&note) {
                total.notes.push(note);
            }
        }
        for (i, mut args) in found.args.into_iter().enumerate() {
            if m.language == Lang::Python && i % 4 == 3 {
                harness::intify(&f.params, &mut args);
            }
            push(args, BOUNDARY);
        }
    }
    retain_non_secret_cases(&mut out, &environment, m.language);
    Ok(out)
}

/// Remove generated cases that contain a value from a secret-looking environment variable.
/// Keep domain bookkeeping in sync so a partial domain is never reported as fully tested.
fn retain_non_secret_cases(added: &mut Added, environment: &[(String, String)], language: Lang) {
    let mut withheld_ids = HashSet::new();

    added.cases.retain(|case| {
        let secret =
            !harness::recorded_secrets(&case.to_string(), environment.iter().cloned()).is_empty();
        let source = case[crate::recording::FROM]["source"].as_str();
        if secret && source == Some(BOUNDARY) {
            added.boundary.inputs = added.boundary.inputs.saturating_sub(1);
        }
        if source == Some(DOMAIN) {
            let id = crate::fuzz::case_id_for_language(case, language);
            if secret {
                withheld_ids.insert(id);
            }
        }
        !secret
    });

    if withheld_ids.is_empty() {
        return;
    }

    // Keep every original domain ID as a required call. Since withheld IDs
    // cannot be scheduled, held-out validation cannot certify full coverage.
    added.incomplete_domain_ids.extend(withheld_ids);
    // Preserve boundary entries for clean same-named exports. Each domain
    // summary corresponds to the same-position entry in the per-export list.
    let mut domain_index = 0;
    added.boundary.domains.retain(|domain| {
        let Some((entry, ids)) = added.domains.get(domain_index) else {
            return true;
        };
        domain_index += 1;
        entry != domain
            || !ids
                .iter()
                .any(|id| added.incomplete_domain_ids.contains(id))
    });
    added.boundary.notes.push(
        "some declared-domain inputs were withheld because they contain a secret-looking environment variable; the full domain was not tested".to_string(),
    );
}

impl Added {
    pub(crate) fn large_domains(&self) -> Vec<CompleteDomain> {
        self.domains
            .iter()
            .filter(|(domain, _)| domain.calls > MAX_CASES)
            .map(|(domain, _)| domain.clone())
            .collect()
    }

    pub(crate) fn calls_of(&self, function: &str) -> Vec<Value> {
        self.cases
            .iter()
            .filter(|c| c["fn"] == function)
            .cloned()
            .collect()
    }

    pub(crate) fn leave_out(&mut self, domain: &CompleteDomain) {
        let Some(at) = self.domains.iter().position(|(d, _)| d == domain) else {
            return;
        };
        self.domains.remove(at);
        self.cases.retain(|case| {
            !(case["module"].as_str() == Some(domain.module.as_str())
                && case["fn"].as_str() == Some(domain.function.as_str())
                && case[crate::recording::FROM]["source"].as_str() == Some(DOMAIN))
        });
        if let Some(at) = self.boundary.domains.iter().position(|d| d == domain) {
            self.boundary.domains.remove(at);
        }
        self.boundary.notes.push(format!(
            "the {} of the declared domain of `{}` were not all run: the original is too slow \
             for that",
            crate::report::count(domain.calls, "call"),
            domain.function
        ));
    }
}

fn bases(f: &ExportedFn, cases: &[Value], language: Lang) -> Vec<Value> {
    cases
        .iter()
        .filter(|c| c["fn"].as_str() == Some(f.name.as_str()))
        .filter_map(|c| joined(&f.params, c, language))
        .take(BASES)
        .collect()
}

/// A case's arguments as one positional list, the shape the boundaries work on: a Python call
/// names its arguments from a point on (the keyword-only ones, and every one after a positional
/// parameter it left out, as `harness::split_named` writes them), and each parameter from there
/// takes its named argument or `undefined`. A call that names a positional-only parameter is one
/// Python refuses, so it is no base.
pub(crate) fn joined(params: &[Param], case: &Value, language: Lang) -> Option<Value> {
    let mut args = case["args"].as_array()?.clone();
    let Some(kwargs) = case["kwargs"].as_object().filter(|k| !k.is_empty()) else {
        return Some(Value::Array(args));
    };
    if language != Lang::Python
        || args.len() > params.len()
        || params[..args.len()].iter().any(|p| p.keyword_only)
        || params
            .iter()
            .any(|p| p.positional_only == Some(true) && kwargs.contains_key(&p.name))
    {
        return None;
    }
    let mut left = kwargs.len();
    for p in &params[args.len()..] {
        args.push(match kwargs.get(&p.name) {
            Some(v) => {
                left -= 1;
                v.clone()
            }
            None => boundaries::undefined(),
        });
    }
    (left == 0).then_some(Value::Array(args))
}

const PURE_JS: [&str; 9] = [
    "util",
    "url",
    "path",
    "buffer",
    "crypto",
    "assert",
    "string_decoder",
    "querystring",
    "punycode",
];
const PURE_PYTHON: [&str; 31] = [
    "__future__",
    "abc",
    "base64",
    "binascii",
    "bisect",
    "collections",
    "contextlib",
    "copy",
    "dataclasses",
    "datetime",
    "decimal",
    "enum",
    "fractions",
    "functools",
    "hashlib",
    "heapq",
    "html",
    "itertools",
    "json",
    "math",
    "numbers",
    "operator",
    "re",
    "statistics",
    "string",
    "struct",
    "textwrap",
    "types",
    "typing",
    "unicodedata",
    "uuid",
];

pub(crate) fn only_computes(m: &Manifest) -> bool {
    static REACHES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let reaches = REACHES.get_or_init(|| {
        regex::Regex::new(
            r"\b(?:process|Deno|Bun|globalThis)\b|(?:^|[^.\w])(?:fetch|eval|Function|require|open|exec|input|__import__|XMLHttpRequest|WebSocket|Worker)\s*\(",
        )
        .expect("a fixed pattern")
    });
    if !matches!(m.language, Lang::Ts | Lang::Python) {
        return false;
    }
    let files: Vec<PathBuf> = m
        .exports
        .iter()
        .map(|f| &f.file)
        .chain(m.classes.iter().map(|c| &c.file))
        .map(|file| m.root.join(file))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let files = harness::imported_closure(m, files);
    let own: HashSet<String> = files
        .iter()
        .filter_map(|f| {
            let stem = f.file_stem()?.to_str()?;
            let name = if stem == "__init__" {
                f.parent()?.file_name()?.to_str()?
            } else {
                stem
            };
            Some(name.to_string())
        })
        .collect();
    files.iter().all(|file| {
        let Some(text) = crate::recording::original_text(file) else {
            return false;
        };
        let code = crate::lang::effects::blank(m.language, &text);
        if reaches.is_match(&code) {
            return false;
        }
        let imports = match m.language {
            Lang::Python => crate::lang::scan(m.language, "", &text).imports,
            _ => crate::ts::scan::scan(&file.to_string_lossy(), &text).imports,
        };
        imports.iter().all(|i| {
            let spec = i.specifier.as_str();
            if i.type_only || spec.starts_with('.') {
                return true;
            }
            if m.language == Lang::Python {
                let top = spec.split('.').next().unwrap_or(spec);
                return PURE_PYTHON.contains(&top) || own.contains(top);
            }
            // A builtin can be imported through a subpath (`node:assert/strict`); the
            // module before the first `/` decides whether it only computes.
            let name = spec.strip_prefix("node:").unwrap_or(spec);
            PURE_JS.contains(&name.split('/').next().unwrap_or(name))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_reads_back_every_call_shape_the_split_writes() {
        let param = |name: &str, optional: bool, keyword_only: bool| Param {
            name: name.into(),
            ts_type: "unknown".into(),
            optional,
            keyword_only,
            positional_only: Some(false),
            ..Default::default()
        };
        // `pformat(object, indent=1, width=80, depth=None, *, compact=False)`.
        let params = [
            param("object", false, false),
            param("indent", true, false),
            param("width", true, false),
            param("depth", true, false),
            param("compact", true, true),
        ];
        let u = boundaries::undefined();
        // Arguments left out at the end are the same call as none.
        let trimmed = |v: Value| {
            let mut v = v.as_array().cloned().unwrap();
            while v.last() == Some(&u) {
                v.pop();
            }
            v
        };
        for args in [
            json!(["x", 2, u, 3, true]),
            json!(["x", u, u, 3, u]),
            json!(["x", 2, 80, u, true]),
            json!(["x", 2, u, u, u]),
            json!(["x", 2, 80, 3, u]),
        ] {
            let mut case = json!({ "fn": "pformat", "args": args });
            crate::harness::split_named(Lang::Python, &params, &mut case);
            let back = joined(&params, &case, Lang::Python).expect("a split call joins back");
            assert_eq!(trimmed(back), trimmed(args.clone()), "{case}");
        }
        let named = json!({ "args": ["x"], "kwargs": { "nope": 1 } });
        assert_eq!(joined(&params, &named, Lang::Python), None);
        // `def f(a, *, b=1, c=2)`: Python refuses `f(0, 5, c=7)`, since `b` is keyword-only.
        let keyword_only = [
            param("a", false, false),
            param("b", true, true),
            param("c", true, true),
        ];
        let reaching = json!({ "args": [0, 5], "kwargs": { "c": 7 } });
        assert_eq!(joined(&keyword_only, &reaching, Lang::Python), None);
        // `def f(a, /)`: Python refuses `f(a=7)`, so that is no base; `f(7)` is.
        let only = [Param {
            positional_only: Some(true),
            ..param("a", false, false)
        }];
        let by_name = json!({ "args": [], "kwargs": { "a": 7 } });
        assert_eq!(joined(&only, &by_name, Lang::Python), None);
        let by_position = json!({ "args": [7] });
        assert_eq!(joined(&only, &by_position, Lang::Python), Some(json!([7])));
    }

    fn unit(name: &str, language: &str, files: &[(&str, &str)], exports: Value) -> Manifest {
        let root = crate::app::temp_dir(name).unwrap();
        for (file, text) in files {
            std::fs::write(root.join(file), text).unwrap();
        }
        serde_json::from_value(json!({
            "schema": "x", "root": root, "unit": files[0].0, "language": language,
            "kind": if language == "python" { "pyo3" } else { "napi" },
            "crate_name": "a-rs", "exports": exports,
        }))
        .unwrap()
    }

    fn export(name: &str, file: &str, line: u32, params: Value) -> Value {
        json!({ "name": name, "file": file, "line": line, "params": params, "returns": "string", "is_async": false })
    }

    fn run(m: &Manifest, bases: &[Value], count: usize, salt: u64, effects: bool) -> Added {
        let opts = RecordOptions {
            crate_dir: &m.root,
            count,
            inputs: None,
            module: None,
            resolve_from: None,
            node_args: &[],
            sandbox: false,
        };
        added(&Wanted {
            opts: &opts,
            manifest: m,
            port: None,
            bases,
            effects,
            salt,
        })
        .unwrap()
    }

    #[test]
    fn keyword_only_arguments_stay_by_name_and_keep_the_base() {
        let m = unit(
            "inputs-keyword",
            "python",
            &[(
                "a.py",
                "def grade(label: str, *, score: int) -> str:\n    return label if score >= 90 else ''\n",
            )],
            json!([export(
                "grade",
                "a.py",
                1,
                json!([
                    { "name": "label", "ts_type": "string", "optional": false, "rest": false },
                    { "name": "score", "ts_type": "number", "optional": false, "rest": false,
                      "keyword_only": true, "native_type": "int" },
                ])
            )]),
        );
        let base = json!({ "fn": "grade", "args": ["mine"], "kwargs": { "score": 3 } });
        let a = run(&m, &[base], 50, 0, false);
        assert!(
            a.cases.iter().any(
                |c| c["args"] == json!(["mine"]) && c["kwargs"]["score"].as_f64() == Some(90.0)
            ),
            "{:?}",
            a.cases
        );
        assert!(
            a.cases
                .iter()
                .all(|c| c["from"] == json!({ "source": BOUNDARY })
                    && c["module"].as_str().is_some_and(|m| m.ends_with("a.py")))
        );
        assert_eq!(a.boundary.inputs, a.cases.len());
        std::fs::remove_dir_all(&m.root).unwrap();
    }

    #[test]
    fn a_small_domain_is_whole_and_a_large_one_is_left_to_held_out() {
        let flags = |n: usize| {
            let params: Vec<Value> = (0..n)
                .map(|i| json!({ "name": format!("p{i}"), "ts_type": "boolean", "optional": false, "rest": false }))
                .collect();
            json!([export("f", "a.ts", 1, Value::Array(params))])
        };
        let source = [("a.ts", "export function f() { return 7 }\n")];
        let small = unit("inputs-domain-small", "ts", &source, flags(3));
        let a = run(&small, &[], 2, 0, false);
        assert_eq!((a.cases.len(), a.domains[0].1.len()), (8, 8));
        assert_eq!(
            a.boundary.domains[0].line(),
            "tested: all 8 calls of the declared domain of `f`"
        );
        let large = unit("inputs-domain-large", "ts", &source, flags(9));
        let recorded = run(&large, &[], 2, 0, false);
        assert!(recorded.cases.is_empty() && recorded.domains.is_empty());
        assert!(recorded.boundary.notes[0].contains("512 calls"));
        assert_eq!(run(&large, &[], 2, 5, false).cases.len(), 512);
        for m in [small, large] {
            std::fs::remove_dir_all(&m.root).unwrap();
        }
    }

    #[test]
    fn a_source_text_is_an_input_only_when_the_unit_only_computes() {
        let params =
            json!([{ "name": "s", "ts_type": "string", "optional": false, "rest": false }]);
        let body = "export function f(s: string) { return s === 'secret-mode' ? 1 : 2 }\n";
        let has_text = |name: &str, files: &[(&str, &str)], effects: bool| {
            let m = unit(
                name,
                "ts",
                files,
                json!([export("f", "a.ts", 2, params.clone())]),
            );
            let a = run(&m, &[], 50, 0, effects);
            std::fs::remove_dir_all(&m.root).unwrap();
            a.cases.iter().any(|c| c["args"][0] == "secret-mode")
        };
        let with = |head: &str| format!("{head}\n{body}");
        let plain = with("import { join } from 'node:path'");
        assert!(has_text("inputs-text", &[("a.ts", &plain)], false));
        assert!(!has_text("inputs-text-effects", &[("a.ts", &plain)], true));
        for (i, head) in [
            "import { rmSync } from 'node:fs'",
            "import x from 'some-package'",
            "const x = () => process.env.HOME",
            "import { wipe } from './b.ts'",
        ]
        .into_iter()
        .enumerate()
        {
            let a = with(head);
            let files = [
                ("a.ts", a.as_str()),
                ("b.ts", "import 'child_process'\nexport const wipe = 1\n"),
            ];
            assert!(
                !has_text(&format!("inputs-text-{i}"), &files, false),
                "{head}"
            );
        }
    }

    #[test]
    fn a_pure_builtin_through_a_subpath_still_counts_as_only_computing() {
        let params =
            json!([{ "name": "s", "ts_type": "string", "optional": false, "rest": false }]);
        let body = "export function f(s: string) { return s === 'secret-mode' ? 1 : 2 }\n";
        let has_text = |name: &str, specifier: &str| {
            let source = format!("import assert from '{specifier}'\n{body}");
            let m = unit(
                name,
                "ts",
                &[("a.ts", &source)],
                json!([export("f", "a.ts", 2, params.clone())]),
            );
            let a = run(&m, &[], 50, 0, false);
            std::fs::remove_dir_all(&m.root).unwrap();
            a.cases.iter().any(|c| c["args"][0] == "secret-mode")
        };
        assert!(has_text("inputs-pure-assert", "node:assert"));
        assert!(has_text("inputs-pure-assert-strict", "node:assert/strict"));
        assert!(!has_text("inputs-pure-assert-fs", "node:fs/promises"));
    }

    #[test]
    fn another_language_gets_a_note_and_no_input() {
        let m = unit(
            "inputs-go",
            "go",
            &[("a.go", "package a\n")],
            json!([export(
                "F",
                "a.go",
                1,
                json!([{ "name": "n", "ts_type": "number", "optional": false, "rest": false }])
            )]),
        );
        let a = run(&m, &[], 50, 0, false);
        assert!(a.cases.is_empty());
        assert_eq!(a.boundary.lines().len(), 1, "{:?}", a.boundary);
        std::fs::remove_dir_all(&m.root).unwrap();
    }

    #[test]
    fn declared_domain_inputs_are_filtered_without_claiming_full_coverage() {
        let secret = "sk_live_domain_secret_value";
        let environment = vec![("PAYMENT_API_KEY".to_string(), secret.to_string())];
        let secret_case = json!({
            "fn": "domain_fn",
            "args": [secret],
            "from": { "source": DOMAIN }
        });
        let boundary_secret_case = json!({
            "fn": "boundary_fn",
            "args": [secret],
            "from": { "source": BOUNDARY }
        });
        let safe_case = json!({
            "fn": "domain_fn",
            "args": ["public-value"],
            "from": { "source": DOMAIN }
        });
        let secret_id = crate::fuzz::case_id_for_language(&secret_case, Lang::Ts);
        let safe_id = crate::fuzz::case_id_for_language(&safe_case, Lang::Ts);
        let domain = CompleteDomain {
            function: "domain_fn".into(),
            calls: 2,
            module: String::new(),
        };
        let mut added = Added {
            cases: vec![secret_case, boundary_secret_case, safe_case.clone()],
            boundary: Boundary {
                inputs: 1,
                domains: vec![domain.clone()],
                ..Boundary::default()
            },
            domains: vec![(domain, HashSet::from([secret_id.clone(), safe_id.clone()]))],
            incomplete_domain_ids: HashSet::new(),
        };

        retain_non_secret_cases(&mut added, &environment, Lang::Ts);

        assert_eq!(added.cases, vec![safe_case]);
        assert_eq!(added.domains.len(), 1);
        assert_eq!(added.domains[0].0.calls, 2);
        assert_eq!(
            added.domains[0].1,
            HashSet::from([secret_id.clone(), safe_id])
        );
        assert!(added.boundary.domains.is_empty());
        assert_eq!(added.boundary.inputs, 0);
        assert_eq!(
            added.incomplete_domain_ids,
            HashSet::from([secret_id.clone()])
        );
        assert_eq!(added.boundary.notes.len(), 1);
        assert!(added.boundary.notes[0].contains("the full domain was not tested"));
        assert!(!added.boundary.notes[0].contains(secret));

        let name_secret_case = json!({
            "fn": secret,
            "args": ["public-value"],
            "from": { "source": DOMAIN }
        });
        let name_secret_id = crate::fuzz::case_id_for_language(&name_secret_case, Lang::Ts);
        let other_name_secret_case = json!({
            "fn": secret,
            "args": ["different-safe-value"],
            "from": { "source": DOMAIN }
        });
        let other_name_secret_id =
            crate::fuzz::case_id_for_language(&other_name_secret_case, Lang::Ts);
        let mut name_secret = Added {
            cases: vec![name_secret_case, other_name_secret_case],
            boundary: Boundary::default(),
            domains: vec![(
                CompleteDomain {
                    function: secret.into(),
                    calls: 2,
                    module: String::new(),
                },
                HashSet::from([name_secret_id.clone(), other_name_secret_id.clone()]),
            )],
            incomplete_domain_ids: HashSet::new(),
        };
        retain_non_secret_cases(&mut name_secret, &environment, Lang::Ts);
        assert!(name_secret.cases.is_empty());
        assert_eq!(
            name_secret.incomplete_domain_ids,
            HashSet::from([name_secret_id.clone(), other_name_secret_id.clone()])
        );
        assert_eq!(name_secret.domains.len(), 1);
        assert_eq!(name_secret.domains[0].0.calls, 2);
        assert_eq!(name_secret.domains[0].1.len(), 2);
        assert!(
            name_secret
                .boundary
                .notes
                .iter()
                .all(|note| !note.contains(secret))
        );

        // Same-named exports remain separate by case identity: withholding one
        // module's secret-bearing argument must not mark the other module's calls withheld.
        let shared_a = json!({
            "fn": "shared_fn",
            "module": "module_a",
            "args": [secret],
            "from": { "source": DOMAIN }
        });
        let shared_b = json!({
            "fn": "shared_fn",
            "module": "module_b",
            "args": ["safe-value"],
            "from": { "source": DOMAIN }
        });
        let shared_a_id = crate::fuzz::case_id_for_language(&shared_a, Lang::Ts);
        let shared_b_id = crate::fuzz::case_id_for_language(&shared_b, Lang::Ts);
        let shared_domain = CompleteDomain {
            function: "shared_fn".into(),
            calls: 1,
            module: String::new(),
        };
        let mut same_name = Added {
            cases: vec![shared_a, shared_b.clone()],
            boundary: Boundary::default(),
            domains: vec![
                (shared_domain.clone(), HashSet::from([shared_a_id.clone()])),
                (shared_domain, HashSet::from([shared_b_id.clone()])),
            ],
            incomplete_domain_ids: HashSet::new(),
        };
        retain_non_secret_cases(&mut same_name, &environment, Lang::Ts);
        assert_eq!(same_name.cases, vec![shared_b]);
        assert_eq!(
            same_name.incomplete_domain_ids,
            HashSet::from([shared_a_id])
        );
        assert_eq!(same_name.domains.len(), 2);
        assert_eq!(same_name.domains[0].1.len(), 1);
        assert_eq!(same_name.domains[1].1, HashSet::from([shared_b_id]));
        let mut ordered = Added {
            cases: vec![
                json!({ "fn": "zeta", "args": [secret], "from": { "source": DOMAIN } }),
                json!({ "fn": "alpha", "args": [secret], "from": { "source": DOMAIN } }),
            ],
            boundary: Boundary::default(),
            domains: Vec::new(),
            incomplete_domain_ids: HashSet::new(),
        };
        retain_non_secret_cases(&mut ordered, &environment, Lang::Ts);
        assert_eq!(ordered.boundary.notes.len(), 1);
    }
    #[test]
    fn leaving_out_one_domain_does_not_drop_another_export_with_the_same_name() {
        let case = |module: &str| {
            json!({
                "fn": "f",
                "module": module,
                "args": [1],
                "from": { "source": DOMAIN }
            })
        };
        let domain = |module: &str| CompleteDomain {
            function: "f".into(),
            calls: 1,
            module: module.into(),
        };
        let a = domain("a.ts");
        let b = domain("b.ts");
        let mut added = Added {
            cases: vec![case("a.ts"), case("b.ts")],
            boundary: Boundary {
                domains: vec![a.clone(), b.clone()],
                ..Boundary::default()
            },
            domains: vec![(a.clone(), HashSet::new()), (b.clone(), HashSet::new())],
            incomplete_domain_ids: HashSet::new(),
        };
        added.leave_out(&a);
        assert_eq!(added.cases.len(), 1);
        assert_eq!(added.cases[0]["module"], "b.ts");
        assert_eq!(added.domains.len(), 1);
        assert_eq!(added.domains[0].0.module, "b.ts");
        assert_eq!(added.boundary.domains.len(), 1);
    }
}
