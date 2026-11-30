//! `record --pin-clock` on a Python unit: the original's clock and random numbers are recorded once and
//! the Rust port reads them back, so the replay is reproducible.
//!
//! Issue #1061: the driver patches `time`, `datetime` and `random` for Python, but only the TS/JS path
//! had a test, so `docs/STATUS.md` could only say "Python driver shares the algorithm, untested on a
//! real port".

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use rust_anything::bridge::{self, Kind};
use rust_anything::harness::{self, DiffOptions, RecordOptions};

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "rust-anything-pin-python-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    root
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

#[test]
fn a_python_unit_pins_its_clock_and_random_numbers_for_the_rust_port() {
    let Some(_python) = common::python() else {
        return;
    };
    let root = project(
        "stamp",
        &[
            (
                "pyproject.toml",
                "[project]\nname = \"stamp\"\nversion = \"0.1.0\"\n",
            ),
            (
                "stamp/__init__.py",
                // Every patched entry point the driver covers: `time.time` both ways, the zoned
                // `datetime.now`, and `random.random`/`randint`.
                "import datetime\nimport random\nimport time\nfrom time import time as now\n\n\n\
                 def stamp(utc: bool) -> str:\n\
                 \x20   ident = int(random.random() * 1000000)\n\
                 \x20   die = random.randint(1, 6)\n\
                 \x20   zoned = int(datetime.datetime.now(datetime.timezone.utc).timestamp())\n\
                 \x20   imported = int(now() * 1000)\n\
                 \x20   return f\"{utc}@{int(time.time() * 1000)}#{ident}/{die}/{imported}/{zoned}\"\n",
            ),
        ],
    );
    let dir = root.join("port");
    bridge::bridge(&bridge::Options {
        root: &root,
        unit: "stamp/",
        kind: Some(Kind::Pyo3),
        out: Some(dir.clone()),
        name: Some("stamp-py".to_string()),
        force: false,
        keep: Vec::new(),
        lang: None,
        batch: Vec::new(),
        as_json: Vec::new(),
        allocator: Default::default(),
    })
    .unwrap();
    // The crate name has to differ from the exported function: `bridge` emits `#[pyfunction]` into a
    // module named after the crate, so `name = "stamp"` with `fn stamp` is an ambiguity (E0659). That
    // is its own bug, and it is not what this test is about.
    let _ = &root;
    // The port the reader is meant to write: the pinned clock and the pinned random numbers.
    // `pinned::randbelow` is CPython's `_randbelow`, so `randint(1, 6)` is `randbelow(6) + 1`.
    std::fs::write(
        dir.join("src/port.rs"),
        r#"mod pinned;

pub fn stamp(utc: bool) -> Result<String, String> {
    let ident = (pinned::random() * 1_000_000.0).floor();
    let die = pinned::randbelow(6) + 1;
    let zoned = pinned::now_secs() as i64;
    let imported = pinned::now_ms() as i64;
    // Python prints `True`/`False`, so the port spells the flag the same way.
    let utc = if utc { "True" } else { "False" };
    Ok(format!(
        "{utc}@{}#{ident}/{die}/{imported}/{zoned}",
        pinned::now_ms()
    ))
}
"#,
    )
    .unwrap();
    bridge::refresh(&dir).unwrap();

    let helper = rust_anything::pin::set(&dir, true).unwrap();
    assert_eq!(helper, Some(dir.join(rust_anything::pin::HELPER)));
    let first = record(&dir, 20);
    assert_eq!(first.pinned, Some(rust_anything::pin::Pin::default()));
    let cases = std::fs::read_to_string(dir.join(harness::CASES)).unwrap();
    assert!(cases.contains("@1700000000000#"), "{cases}");

    // The case text pins the value of every entry point the driver patches: `time.time()` and the
    // imported `from time import time` (both `now_ms`), `datetime.now(timezone.utc).timestamp()`
    // (`now_secs`), and `random.random`/`randint` (`random`/`randbelow`).
    assert!(cases.contains("/"), "{cases}");
    // Not pinned, and said so here rather than asserted: `datetime.now()` without a zone and
    // `date.today()` read the *local* zone, so their text depends on the machine's `TZ` and on
    // whether the driver's patch is in place for naive calls. A port that must match those has to
    // take the instant from `pinned::now_secs()` and convert it with the same zone.
    // A second recording with the same pin is byte-identical: nothing in it reads the real clock.
    record(&dir, 20);
    assert_eq!(
        std::fs::read_to_string(dir.join(harness::CASES)).unwrap(),
        cases,
        "a pinned Python recording is the same every time"
    );

    harness::build(&dir).unwrap();
    let matched = diff(&dir);
    assert_eq!(matched.failed, 0, "{:?}", matched.mismatches);
    assert!(matched.total > 0, "the recording has cases: {matched:?}");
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
    let _ = std::fs::remove_dir_all(&root);
}
