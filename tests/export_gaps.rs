mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use rust_anything::bridge::{self, Manifest};
use rust_anything::harness::{self, DiffOptions, RecordOptions};
use rust_anything::{contract, enable, export_gaps, shadow};

const MIXED: &str = "/** @param {number} n @returns {number} */\n\
     function twice(n) { return n * 2 }\n\
     const memo = (fn) => fn\n\
     exports.twice = twice\n\
     /** @param {number} n @returns {number} */\n\
     exports.thrice = function (n) { return n * 3 }\n\
     exports.cached = memo(twice)\n\
     exports.RATE = 4\n";

fn project(name: &str, file: &str, source: &str) -> common::Scratch {
    let root = common::Scratch::new(
        std::env::temp_dir().join(format!("rust-anything-gaps-{name}-{}", std::process::id())),
    );
    std::fs::write(root.join(file), source).unwrap();
    root
}

fn try_bridge(root: &Path, unit: &str, keep: &[&str]) -> anyhow::Result<bridge::Outcome> {
    bridge::bridge(&bridge::Options {
        root,
        unit,
        kind: None,
        out: Some(root.join("rust/port-rs")),
        name: Some("port-rs".into()),
        force: false,
        keep: keep.iter().map(|k| k.to_string()).collect(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
}

fn bridged(root: &Path, unit: &str) -> PathBuf {
    try_bridge(root, unit, &[]).unwrap().crate_dir
}

fn record(dir: &Path) {
    harness::record(&RecordOptions {
        crate_dir: dir,
        count: 20,
        inputs: None,
        module: None,
        resolve_from: None,
        node_args: &[],
        sandbox: false,
    })
    .unwrap();
}

fn replay(dir: &Path, port: &str) -> harness::DiffOutcome {
    let module = dir.join("stand-in.cjs");
    std::fs::write(&module, port).unwrap();
    harness::diff(&DiffOptions {
        crate_dir: dir,
        module: Some(&module),
        ignore_key_order: false,
        node_args: &[],
        float_tolerance: None,
    })
    .unwrap()
}

fn node(root: &Path, code: &str) -> String {
    let out = Command::new("node")
        .args(["--no-warnings", "--input-type=commonjs", "-e", code])
        .current_dir(root)
        .env_remove("RUST_ANYTHING_MODE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn edit_manifest(dir: &Path, change: impl Fn(&mut serde_json::Value)) {
    let path = dir.join(bridge::MANIFEST);
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    change(&mut manifest);
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&manifest).unwrap() + "\n",
    )
    .unwrap();
}

#[test]
fn bridge_names_every_export_it_leaves_out() {
    let root = project("names", "a.js", MIXED);
    let outcome = try_bridge(&root, "a.js", &[]).unwrap();
    assert_eq!(outcome.exports, ["twice", "thrice"]);
    let kept: Vec<&str> = outcome.kept.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(kept, ["cached"]);
    assert!(
        outcome.kept[0].reason.contains("calling `memo`"),
        "{:?}",
        outcome.kept
    );
    assert_eq!(outcome.left_out.len(), 1);
    assert!(outcome.left_out[0].constant && outcome.left_out[0].name == "RATE");
    let notes = outcome.notes.join("\n");
    assert!(notes.contains("`cached` stays in"), "{notes}");
    assert!(
        notes.contains("Constants are not ported: `RATE`"),
        "{notes}"
    );
    assert_eq!(
        export_gaps::gate_note(&Manifest::load(&outcome.crate_dir).unwrap()),
        None
    );
}

#[test]
fn keep_accepts_an_export_only_the_fuller_list_has() {
    let root = project("keep", "a.js", MIXED);
    let outcome = try_bridge(&root, "a.js", &["cached: a cache in JS"]).unwrap();
    assert_eq!(outcome.kept[0].reason, "a cache in JS");
}

#[test]
fn gate_names_an_export_the_manifest_does_not_mention() {
    let root = project("gate", "a.js", MIXED);
    let dir = bridged(&root, "a.js");
    edit_manifest(&dir, |m| {
        m["exports"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["name"] != "thrice");
    });
    let note = export_gaps::gate_note(&Manifest::load(&dir).unwrap()).unwrap();
    assert!(
        note.starts_with(
            "exports: 1 ported, 1 kept in the original, 1 not accounted for: `thrice` (a.js:6"
        ),
        "{note}"
    );
    assert!(!note.contains("RATE"), "{note}");
}

#[test]
fn bridge_and_gate_name_what_a_python_all_leaves_out() {
    let source = "__all__ = [\"severity\"]\n\n\n\
         def severity(s: str) -> str:\n    return s.lower()\n\n\n\
         def reference(s: str) -> str:\n    return s.strip()\n\n\n\
         class Finding:\n    pass\n\n\n\
         def _private(s: str) -> str:\n    return s\n\n\n\
         def helper(s: str) -> str:\n    return s\n\n\n\
         def listed(s: str) -> str:\n    return s\n\n\n\
         del helper, [listed]\n\
         cache = {(\"a\", reference): 1}\n\
         del cache[\"a\", reference]\n";
    let root = project("python-all", "models.py", source);
    let outcome = try_bridge(&root, "models.py", &[]).unwrap();
    assert_eq!(outcome.exports, ["severity"]);
    let left = "Not ported, because `__all__` leaves them out: `reference` (models.py:8), \
         `Finding` (models.py:12)";
    let bridge_note = format!("{left}. To bridge one, add it to `__all__`.");
    assert!(outcome.notes.contains(&bridge_note), "{:?}", outcome.notes);
    let gate = |dir: &Path| export_gaps::gate_note(&Manifest::load(dir).unwrap());
    let note = gate(&outcome.crate_dir).unwrap();
    assert!(note.ends_with(left), "{note}");

    // A port made while `__all__` listed the name still has it.
    let shorter = source.replace("[\"severity\"]", "[\"Finding\"]");
    std::fs::write(root.join("models.py"), shorter).unwrap();
    let note = gate(&outcome.crate_dir).unwrap();
    assert!(!note.contains("`severity`"), "{note}");

    // Without `__all__` every name with no underscore is an export with its own entry.
    let (_, open) = source.split_once("\n\n\n").unwrap();
    let (open, _) = open.split_once("def helper").unwrap();
    let root = project("python-no-all", "models.py", open);
    let outcome = try_bridge(&root, "models.py", &[]).unwrap();
    assert_eq!(outcome.exports, ["severity", "reference", "class Finding"]);
    assert_eq!(gate(&outcome.crate_dir), None);
}

#[test]
fn refresh_keeps_the_contract_of_a_port_made_before_the_fuller_list() {
    let root = project("contract", "a.js", MIXED);
    let dir = bridged(&root, "a.js");
    edit_manifest(&dir, |m| {
        m["js_only"] = serde_json::json!([]);
        m["exports"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["name"] != "thrice");
    });
    let path = dir.join(bridge::MANIFEST);
    let before = std::fs::read(&path).unwrap();
    let digest = |dir: &Path| contract::check(dir, None).map(|c| c.sha256);
    if common::have("node") {
        record(&dir);
    }
    let pinned = digest(&dir);
    bridge::refresh(&dir).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    if let Ok(pinned) = pinned {
        assert_eq!(digest(&dir).unwrap(), pinned);
    }
}

#[test]
fn a_file_without_a_function_says_what_it_does_export() {
    let root = project(
        "constants",
        "a.js",
        "exports.RATE = 4\nfor (const k of ['x']) exports[k] = 1\n",
    );
    let refused = format!("{:#}", try_bridge(&root, "a.js", &[]).unwrap_err());
    assert!(refused.contains("exports no functions"), "{refused}");
    assert!(refused.contains("`RATE`"), "{refused}");
    assert!(refused.contains("is unknown: a.js:2"), "{refused}");
}

#[test]
fn the_exports_bridge_reads_are_the_ones_require_returns() {
    if !common::have("node") {
        return;
    }
    for (i, source) in [
        "function slug(s) { return s }\nmodule.exports = slug\n",
        "module.exports = function (s) { return s }\n",
        "module.exports = (s) => s\nmodule.exports.other = (s) => s\n",
        "function slug(s) { return s }\nexports = module.exports = slug\nexports.other = (s) => s\n",
        "exports.a = (s) => s\nexports['b'] = function (s) { return s }\nmodule.exports.c = (s) => s\n",
        "const c = (s) => s\nmodule.exports = { a(s) { return s }, b: (s) => s, c }\n",
        "exports.gone = (s) => s\nmodule.exports = { a: (s) => s }\n",
        "const memo = (f) => f\nmodule.exports = memo((s) => s)\nmodule.exports.b = (s) => s\n",
        "class Box { get(s) { return s } }\nmodule.exports = { Box, b: (s) => s }\n",
        "const which = (s) => s\nconst whichSync = (s) => s\nwhich.sync = whichSync\nmodule.exports = which\nwhich.memo = [whichSync].map((f) => f)[0]\n",
        "const b = (s) => s\nconst api = { a: (s) => s, b }\nmodule.exports = api\napi.c = (s) => s\n",
        "const env = (s) => s\nmodule.exports = env\nmodule.exports.default = env\nenv.b = (s) => s\n",
    ]
    .iter()
    .enumerate()
    {
        let root = project(&format!("require-{i}"), "a.js", source);
        let outcome = try_bridge(&root, "a.js", &[]).unwrap();
        let mut named: Vec<String> = outcome
            .exports
            .into_iter()
            .chain(outcome.kept.into_iter().map(|k| k.name))
            .collect();
        named.sort();
        let real = node(
            &root,
            "const m = require('./a.js'); const f = Object.keys(m).filter(k => typeof m[k] === 'function'); \
             if (typeof m === 'function' && !f.includes('default')) f.push('default'); console.log(f.sort().join())",
        );
        assert_eq!(named.join(","), real, "{source}");
    }
}

const SLUG: &str = "/** @param {string} s @returns {string} */\n\
     function slug(s) { return s.toLowerCase() }\n\
     module.exports = slug\n\
     /** @param {string} s @returns {string} */\n\
     module.exports.shout = function (s) { return s.toUpperCase() }\n";

#[test]
fn a_module_that_is_a_function_is_recorded_and_a_wrong_port_of_it_fails() {
    if !common::have("node") {
        return;
    }
    let root = project("slug", "a.js", SLUG);
    let dir = bridged(&root, "a.js");
    record(&dir);
    let right = replay(
        &dir,
        "module.exports = (s) => s.toLowerCase()\nmodule.exports.default = module.exports\n\
         module.exports.shout = (s) => s.toUpperCase()\n",
    );
    assert!(right.total > 20 && right.failed == 0, "{right:?}");
    let wrong = replay(
        &dir,
        "module.exports = (s) => s\nmodule.exports.default = module.exports\n\
         module.exports.shout = (s) => s.toUpperCase()\n",
    );
    assert!(wrong.failed > 0, "{wrong:?}");
    assert!(wrong.mismatches.iter().all(|m| m["fn"] == "default"));
}

#[test]
fn a_default_written_as_exports_default_is_recorded() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "transpiled",
        "a.js",
        "Object.defineProperty(exports, '__esModule', { value: true })\n\
         /** @param {string} s @returns {string} */\n\
         function slug(s) { return s.toLowerCase() }\nexports.default = slug\n",
    );
    let dir = bridged(&root, "a.js");
    record(&dir);
    let port = "exports.default = (s) => s.toLowerCase()\n";
    assert_eq!(replay(&dir, port).failed, 0);
    assert!(replay(&dir, "exports.default = (s) => s\n").failed > 0);
}

#[test]
fn an_es_default_export_is_replayed() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "es-default",
        "a.mjs",
        "/** @param {string} s */\nexport default function slug(s) { return s.toLowerCase() }\n",
    );
    let dir = bridged(&root, "a.mjs");
    record(&dir);
    assert_eq!(
        replay(&dir, "exports.default = (s) => s.toLowerCase()\n").failed,
        0
    );
    assert!(replay(&dir, "exports.default = (s) => s\n").failed > 0);
}

#[test]
fn enable_rebinds_a_module_that_is_a_named_function_and_disable_restores_it() {
    if !common::have("node") {
        return;
    }
    let root = project("enable", "a.js", SLUG);
    let dir = bridged(&root, "a.js");
    std::fs::write(
        dir.join("index.cjs"),
        "exports.default = () => 'rust'\nexports.shout = () => 'RUST'\n",
    )
    .unwrap();
    let call = "const f = require('./a.js'); console.log(f('Ab'), f.shout('Ab'))";
    let on = enable::enable(&dir).unwrap();
    assert_eq!(on.functions, ["default"]);
    assert!(
        on.skipped[0].starts_with("shout: ") && on.skipped[0].contains("`exports.shout`"),
        "{:?}",
        on.skipped
    );
    assert_eq!(node(&root, call), "rust AB");
    let off = enable::disable(&dir).unwrap();
    assert_eq!(off.functions, ["default"]);
    assert_eq!(std::fs::read_to_string(root.join("a.js")).unwrap(), SLUG);
}

#[test]
fn enable_refuses_an_export_without_a_name_and_leaves_the_file_alone() {
    let source = "/** @param {string} s @returns {string} */\n\
         module.exports = function (s) { return s.toLowerCase() }\n";
    let root = project("anonymous", "a.js", source);
    let dir = bridged(&root, "a.js");
    std::fs::write(dir.join("index.cjs"), "exports.default = () => 'rust'\n").unwrap();
    let refused = format!("{:#}", enable::enable(&dir).unwrap_err());
    assert!(refused.contains("`module.exports = name`"), "{refused}");
    assert!(refused.contains("rust-anything shadow"), "{refused}");
    assert_eq!(std::fs::read_to_string(root.join("a.js")).unwrap(), source);
}

#[test]
fn enable_does_not_rebind_a_local_function_that_shares_the_name_of_an_export() {
    let source = "/** @param {string} s @returns {string} */\n\
         function slug(s) { return s }\n\
         /** @param {string} s @returns {string} */\n\
         exports.slug = function (s) { return slug(s) + '!' }\n";
    let root = project("shared-name", "a.js", source);
    let dir = bridged(&root, "a.js");
    std::fs::write(dir.join("index.cjs"), "exports.slug = () => 'rust'\n").unwrap();
    assert!(enable::enable(&dir).is_err());
    assert_eq!(std::fs::read_to_string(root.join("a.js")).unwrap(), source);
}

#[test]
fn the_shadow_compares_commonjs_exports_and_forwards_the_rest() {
    if !common::have("node") {
        return;
    }
    let root = project(
        "shadow",
        "a.cjs",
        &SLUG.replace(
            "module.exports.shout",
            "module.exports.RATE = 4\nmodule.exports.shout",
        ),
    );
    let dir = bridged(&root, "a.cjs");
    std::fs::write(
        dir.join("index.cjs"),
        "exports.default = (s) => s\nexports.shout = (s) => s.toUpperCase()\n",
    )
    .unwrap();
    let path = shadow::shadow(&dir, None).unwrap().path;
    let out = node(
        &root,
        &format!(
            "import({:?}).then((m) => {{ m.onMismatch(() => {{}}); console.log(m.default('Ab'), m.shout('Ab'), \
             m.default.shout('Ab'), m.default.RATE, JSON.stringify(m.shadowStats)) }})",
            path.to_str().unwrap()
        ),
    );
    assert_eq!(out, "ab AB AB 4 {\"calls\":3,\"mismatches\":1}");
}

#[test]
fn the_python_shadow_still_loads_with_the_names_bridge_keeps() {
    let Some(python) = common::python() else {
        return;
    };
    let root = project(
        "python",
        "words.py",
        "from functools import lru_cache\nimport sys\n\nRATE = 2\n\n\n\
         def double(n: int) -> int:\n    return n * RATE\n\n\n\
         cached = lru_cache(double)\nif sys.platform == \"none\":\n    extra = cached\n",
    );
    let outcome = try_bridge(&root, "words.py", &[]).unwrap();
    let kept: Vec<&str> = outcome.kept.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(kept, ["cached"]);
    let left: Vec<&str> = outcome.left_out.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(left, ["RATE", "extra"]);
    let path = shadow::shadow(&outcome.crate_dir, None).unwrap().path;
    let script =
        "import runpy, sys; m = runpy.run_path(sys.argv[1]); print(m['cached'](4), m['double'](4))";
    let out = Command::new(python)
        .args(["-W", "ignore", "-c", script])
        .arg(&path)
        .env("RUST_ANYTHING_MODE", "old")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "8 8");
}

#[test]
fn a_name_that_is_no_identifier_stays_in_the_original_and_the_rest_works() {
    if !common::have("node") {
        return;
    }
    let source = "/** @param {string} s @returns {string} */\n\
         exports['to-kebab'] = function (s) { return s + '-' }\n\
         /** @param {string} s @returns {string} */\n\
         exports.delete = function (s) { return s + 'd' }\n\
         /** @param {string} s @returns {string} */\n\
         exports.plain = function (s) { return s + 'p' }\n";
    let root = project("odd-names", "a.cjs", source);
    let dir = bridged(&root, "a.cjs");
    let manifest = Manifest::load(&dir).unwrap();
    let names: Vec<&str> = manifest.exports.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["delete", "plain"]);
    assert_eq!(manifest.js_only[0].name, "to-kebab");
    assert!(
        manifest.js_only[0]
            .reason
            .contains("not a JavaScript identifier")
    );
    let check = Command::new("node")
        .arg("--check")
        .arg(dir.join("index.cjs"))
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    std::fs::write(
        dir.join("index.cjs"),
        "exports.delete = (s) => s + 'd'\nexports.plain = (s) => s\n",
    )
    .unwrap();
    let path = shadow::shadow(&dir, None).unwrap().path;
    let out = node(
        &root,
        &format!(
            "import({:?}).then((m) => {{ m.onMismatch(() => {{}}); \
             console.log(m.delete('a'), m.plain('a'), m['to-kebab']('a'), m.shadowStats.mismatches) }})",
            path.to_str().unwrap()
        ),
    );
    assert_eq!(out, "ad ap a- 1");
}

#[test]
fn a_property_the_original_sets_on_its_function_stays_out_of_the_rust_module() {
    if !common::have("node") {
        return;
    }
    let root = project("own-property", "a.js", SLUG);
    let dir = bridged(&root, "a.js");
    let whole = rust_anything::codegen::whole_module_cjs(&Manifest::load(&dir).unwrap());
    std::fs::write(
        root.join("rust.cjs"),
        format!("module.exports = {{ default: function slug(s) {{ return s }}, shout: () => 'rust' }}\n{whole}"),
    )
    .unwrap();
    let out = node(
        &root,
        "const m = require('./rust.cjs'); m.default.shout = () => 'js'; \
         console.log(m('a'), m.name, m.length, m.shout())",
    );
    assert_eq!(out, "a slug 1 rust");
    std::fs::write(
        root.join("rust.cjs"),
        format!("module.exports = {{ default: (s) => s, prototype: () => 'p' }}\n{whole}"),
    )
    .unwrap();
    let code = "const m = require('./rust.cjs'); console.log(m('a'), m.prototype())";
    assert_eq!(node(&root, code), "a p");
}

#[test]
fn a_shadow_passes_on_what_the_original_keeps() {
    if !common::have("node") {
        return;
    }
    let typed = "/** @param {string} s @returns {string} */\n";
    for (name, source, port, code, want) in [
        (
            "kept-default",
            format!(
                "{typed}exports.a = function (s) {{ return s + 'a' }}\nexports.default = function () {{ return typeof this }}\n"
            ),
            "exports.a = (s) => s + 'a'\n",
            "typeof m.default, m.default()",
            "function object",
        ),
        (
            "kept-quoted",
            format!(
                "const local = (s) => s + 'k'\n{typed}function ok(s) {{ return s + 'o' }}\nconst api = {{ 'not-valid': local, ok }}\nmodule.exports = api\n"
            ),
            "exports.ok = (s) => s + 'o'\n",
            "m['not-valid']('a'), m.ok('a')",
            "ak ao",
        ),
        (
            "own-name",
            format!(
                "{typed}function slug(s) {{ return s + 's' }}\nObject.defineProperty(slug, 'name', {{ value: 'mine', enumerable: true }})\nmodule.exports = slug\n"
            ),
            "module.exports = (s) => s + 's'\nmodule.exports.default = module.exports\n",
            "m.default('a'), m.default.name",
            "as mine",
        ),
    ] {
        let root = project(name, "a.cjs", &source);
        let dir = bridged(&root, "a.cjs");
        std::fs::write(dir.join("index.cjs"), port).unwrap();
        let path = shadow::shadow(&dir, None).unwrap().path;
        let script = format!(
            "import({:?}).then((m) => console.log({code}))",
            path.to_str().unwrap()
        );
        assert_eq!(node(&root, &script), want, "{name}");
    }
}

#[test]
fn a_reason_for_an_export_under_a_condition_is_refused() {
    let Some(_) = common::python() else {
        return;
    };
    let root = project(
        "keep-condition",
        "words.py",
        "import sys\n\ndef double(n: int) -> int:\n    return n * 2\n\n\n\
         if sys.platform == \"none\":\n    extra = double\n",
    );
    let refused = try_bridge(&root, "words.py", &["extra: stays"]).unwrap_err();
    assert!(
        refused.to_string().contains("under a condition"),
        "{refused:#}"
    );
}
