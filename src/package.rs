//! Step 6: turn a gated port into packages end users install, the way maturin and
//! `@napi-rs/cli` lay them out. Writes files only: it never builds for other platforms (the
//! generated GitHub Actions workflow does) and never publishes.
//!
//! - PyO3: a self-contained maturin project (abi3 wheel, importable under the original's module
//!   name) and a workflow that builds wheels for macOS, Linux (manylinux) and Windows.
//! - napi-rs: a main npm package whose loader picks `<name>-<platform>` from its
//!   `optionalDependencies` and falls back to the original JS, one package per platform holding
//!   one `.node`, and a workflow that builds and packs them.
//! - wasm-bindgen: one npm package with the built `pkg/`, the same on every platform.
//! - A CLI front door (`rust/app`) of an npm CLI: a main package whose command runs this
//!   platform's front door binary, with the original pinned as a dependency for every case the
//!   port does not cover, and one package per platform holding the binary (`cli.rs`).

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::bridge::{Kind, Manifest};

mod cli;

/// Written into the output folder; lists what the last run wrote, so a rerun replaces only that.
pub const STAMP: &str = "rust-anything-package.json";
const STAMP_SCHEMA: &str = "rust-anything/package@1";

pub struct Options<'a> {
    pub crate_dir: &'a Path,
    /// Package name on npm or PyPI; defaults to the crate name.
    pub name: Option<String>,
    /// Package version; defaults to the original package's.
    pub version: Option<String>,
    /// Output folder; defaults to `<crate>/package`.
    pub out: Option<PathBuf>,
    /// List what would be written, write nothing.
    pub dry_run: bool,
    /// napi: the module the loader requires when no binary fits the platform.
    pub fallback: Option<String>,
    /// CLI: the commands the package installs; defaults to the package name without its scope.
    pub bin: Vec<String>,
    /// CLI: the original npm package the front door falls back to, as `name@version`; defaults
    /// to the one in `node_modules` of the repository the front door belongs to.
    pub original: Option<String>,
}

/// What a package folder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    Napi,
    Wasm,
    Pyo3,
    /// A front door's binary per platform behind an npm command.
    Cli,
}

impl From<Kind> for Layout {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Wasm => Layout::Wasm,
            Kind::Pyo3 => Layout::Pyo3,
            _ => Layout::Napi,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub kind: Layout,
    pub name: String,
    pub version: String,
    pub out: PathBuf,
    /// Python: the module the wheel installs (`import <module>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// napi: the platform packages, `<name>-<key>`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    /// CLI: the commands the package installs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bin: Vec<String>,
    /// CLI: the original the package depends on, `name@version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    pub files: Vec<String>,
    pub dry_run: bool,
    pub notes: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Stamp {
    schema: String,
    kind: Layout,
    name: String,
    version: String,
    files: Vec<String>,
}

enum Content {
    Text(String),
    Copy(PathBuf),
}

/// A platform a napi port ships a binary for: the npm key napi-rs uses, the Rust target, and
/// the runner that builds it.
pub struct Platform {
    pub key: &'static str,
    pub target: &'static str,
    os: &'static str,
    cpu: &'static str,
    libc: Option<&'static str>,
    runner: &'static str,
    /// Whether the runner can load what it built (no cross-compiled check).
    native: bool,
}

pub const PLATFORMS: &[Platform] = &[
    Platform {
        key: "darwin-arm64",
        target: "aarch64-apple-darwin",
        os: "darwin",
        cpu: "arm64",
        libc: None,
        runner: "macos-latest",
        native: true,
    },
    Platform {
        key: "darwin-x64",
        target: "x86_64-apple-darwin",
        os: "darwin",
        cpu: "x64",
        libc: None,
        runner: "macos-latest",
        native: false,
    },
    Platform {
        key: "linux-x64-gnu",
        target: "x86_64-unknown-linux-gnu",
        os: "linux",
        cpu: "x64",
        libc: Some("glibc"),
        runner: "ubuntu-22.04",
        native: true,
    },
    Platform {
        key: "linux-arm64-gnu",
        target: "aarch64-unknown-linux-gnu",
        os: "linux",
        cpu: "arm64",
        libc: Some("glibc"),
        runner: "ubuntu-22.04-arm",
        native: true,
    },
    Platform {
        key: "win32-x64-msvc",
        target: "x86_64-pc-windows-msvc",
        os: "win32",
        cpu: "x64",
        libc: None,
        runner: "windows-latest",
        native: true,
    },
];

/// The napi key of the machine running rust-anything, if a package is built for it.
pub fn host_key() -> Option<&'static str> {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") if cfg!(target_env = "gnu") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") if cfg!(target_env = "gnu") => "aarch64-unknown-linux-gnu",
        ("windows", "x86_64") if cfg!(target_env = "msvc") => "x86_64-pc-windows-msvc",
        _ => return None,
    };
    PLATFORMS.iter().find(|p| p.target == target).map(|p| p.key)
}

pub fn package(opts: &Options) -> Result<Outcome> {
    let crate_dir = std::path::absolute(opts.crate_dir)?;
    if let Some(v) = &opts.version {
        validate_version(v)?;
    }
    if cli::is_front_door(&crate_dir) {
        return cli::package(&crate_dir, opts);
    }
    let manifest = Manifest::load(&crate_dir)?;
    let kind_label = match manifest.kind {
        Kind::Napi => "napi",
        Kind::Wasm => "wasm",
        Kind::Pyo3 => "PyO3",
        Kind::CAbi | Kind::Ffi => {
            let label = manifest
                .kind
                .label()
                .trim_start_matches("a ")
                .trim_start_matches("the ");
            bail!(
                "package covers napi-rs, wasm-bindgen and PyO3 crates; this one is a {} crate ({label})",
                manifest.language.name()
            );
        }
    };
    if !opts.bin.is_empty() && opts.original.is_some() {
        bail!(
            "--bin and --original are for CLI front doors (`rust/app`); this is a {kind_label} crate"
        );
    } else if !opts.bin.is_empty() {
        bail!("--bin is for CLI front doors (`rust/app`); this is a {kind_label} crate");
    } else if opts.original.is_some() {
        bail!("--original is for CLI front doors (`rust/app`); this is a {kind_label} crate");
    }
    if opts.fallback.is_some() && manifest.kind != Kind::Napi {
        bail!("--fallback is for napi crates; this is a {kind_label} crate");
    }
    let ported = crate::gate::ported_check(&crate_dir);
    if !ported.passed && !opts.dry_run {
        bail!(
            "{} is not a port yet: {}. Port it, check it with `rust-anything diff {2}`, then package again",
            crate_dir.display(),
            ported.detail,
            crate::app::cli_path(&crate_dir)
        );
    }
    let out = match &opts.out {
        Some(out) => std::path::absolute(out)?,
        None => crate_dir.join("package"),
    };
    let name = match &opts.name {
        Some(name) => name.clone(),
        None => manifest.crate_name.clone(),
    };
    let mut notes = Vec::new();
    let version = match &opts.version {
        Some(v) => v.clone(),
        None => original_version(&manifest).unwrap_or_else(|| {
            let v = cargo_version(&crate_dir).unwrap_or_else(|| "0.1.0".into());
            notes.push(format!(
                "No version found in the original package; using {v}. Pass --version to set one."
            ));
            v
        }),
    };
    let mut files: Vec<(String, Content)> = Vec::new();
    let mut module = None;
    let mut platforms = Vec::new();
    match manifest.kind {
        Kind::Pyo3 => {
            validate_pypi_name(&name)?;
            let m = python_module(&manifest);
            python_files(&crate_dir, &manifest, &name, &version, &m, &out, &mut files)?;
            notes.push(format!(
                "pip install {} builds the wheel locally (maturin, from PyPI); `maturin build \
                 --release` in {} writes it to target/wheels. The wheel installs `import {m}`.",
                crate::app::cli_path(&out),
                out.display()
            ));
            module = Some(m);
        }
        Kind::Napi => {
            validate_npm_name(&name, opts.name.is_some())?;
            platforms = PLATFORMS
                .iter()
                .map(|p| format!("{name}-{}", p.key))
                .collect();
            napi_files(
                &crate_dir, &manifest, &name, &version, opts, &out, &mut files, &mut notes,
            )?;
        }
        Kind::Wasm => {
            validate_npm_name(&name, opts.name.is_some())?;
            wasm_files(&crate_dir, &manifest, &name, &version, &mut files)?;
            notes.push(format!(
                "npm pack {} gives one tarball that runs on every platform.",
                crate::app::cli_path(&out)
            ));
        }
        Kind::CAbi | Kind::Ffi => unreachable!(),
    }
    if matches!(manifest.kind, Kind::Pyo3 | Kind::Napi) {
        let (workflow, note) = workflow_file(&manifest, &name, &version, &crate_dir, &out)?;
        files.push(workflow);
        notes.push(note);
    }
    notes.extend(crate::export_gaps::package_notes(&manifest));
    notes.push("Nothing was published.".into());
    let listed: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
    if !opts.dry_run {
        write(&out, manifest.kind.into(), &name, &version, files)?;
        if matches!(manifest.kind, Kind::Napi | Kind::Wasm) {
            notes.push(smoke_run(&crate_dir, &manifest, &out)?);
        } else {
            notes.push(
                "Not verified: the wheel was not built or run here, so the recorded cases were not replayed through it."
                    .into(),
            );
        }
    }
    Ok(Outcome {
        kind: manifest.kind.into(),
        name,
        version,
        out,
        module,
        platforms,
        bin: Vec::new(),
        original: None,
        files: listed,
        dry_run: opts.dry_run,
        notes,
    })
}

fn validate_pypi_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 214
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .last()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !ok {
        bail!("invalid Python package name `{name}`: use ASCII letters, digits, `-`, `_`, or `.`");
    }
    Ok(())
}

fn write(
    out: &Path,
    kind: Layout,
    name: &str,
    version: &str,
    files: Vec<(String, Content)>,
) -> Result<()> {
    let stamp_path = out.join(STAMP);
    if let Some((path, _)) = files.iter().find(|(path, _)| !safe_relative(path)) {
        bail!("refusing to write outside package output folder: `{path}`");
    }
    reject_symlink(&stamp_path)?;
    let mut listed = Vec::new();
    if stamp_path.exists() {
        let text = std::fs::read_to_string(&stamp_path)?;
        let old: Stamp = serde_json::from_str(crate::lang::without_bom(&text))
            .with_context(|| format!("parsing {}", stamp_path.display()))?;
        for file in &old.files {
            let path = out.join(file);
            if safe_relative(file) && path.is_file() {
                ensure_package_parent(out, &path)?;
                std::fs::remove_file(&path)?;
            }
        }
        listed = old.files;
    } else if out.exists()
        && std::fs::read_dir(out)
            .with_context(|| format!("reading {}", out.display()))?
            .next()
            .is_some()
    {
        bail!(
            "{} is not empty and was not written by `rust-anything package`; pass --out with an \
             empty or new folder",
            out.display()
        );
    }
    let written: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
    for path in &written {
        if !listed.contains(path) {
            listed.push(path.clone());
        }
    }
    let stamp = |files: Vec<String>| -> Result<()> {
        let stamp = Stamp {
            schema: STAMP_SCHEMA.into(),
            kind,
            name: name.into(),
            version: version.into(),
            files,
        };
        std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
        ensure_package_parent(out, &stamp_path)?;
        std::fs::write(&stamp_path, serde_json::to_string_pretty(&stamp)? + "\n")?;
        Ok(())
    };
    stamp(listed)?;
    for (path, content) in &files {
        let target = out.join(path);
        if let Some(parent) = target.parent() {
            ensure_package_parent_before_create(out, parent)?;
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        ensure_package_parent(out, &target)?;
        match content {
            Content::Text(text) => std::fs::write(&target, text),
            Content::Copy(from) => std::fs::copy(from, &target).map(|_| ()),
        }
        .with_context(|| format!("writing {}", target.display()))?;
    }
    stamp(written)
}

// Validate every existing parent component before create_dir_all: that call follows symlinks
// and could otherwise create directories outside the package before a later check rejects it.
fn ensure_package_parent_before_create(out: &Path, parent: &Path) -> Result<()> {
    let root = std::fs::canonicalize(out)
        .with_context(|| format!("resolving package output folder {}", out.display()))?;
    let relative = parent
        .strip_prefix(out)
        .context("package output parent is outside its output folder")?;
    let mut current = out.to_path_buf();
    for component in relative.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    bail!(
                        "refusing to create package output through non-directory or symlink: {}",
                        current.display()
                    );
                }
                let resolved = std::fs::canonicalize(&current).with_context(|| {
                    format!("resolving package output parent {}", current.display())
                })?;
                if !resolved.starts_with(&root) {
                    bail!(
                        "refusing package output path outside package output folder: {}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("checking package output parent {}", current.display())
                });
            }
        }
    }
    Ok(())
}

// Check the resolved parent, not just the lexical path: a normal-looking child can traverse
// outside the package when one of its parent directories is a symlink.
fn ensure_package_parent(out: &Path, target: &Path) -> Result<()> {
    let root = std::fs::canonicalize(out)
        .with_context(|| format!("resolving package output folder {}", out.display()))?;
    let parent = target
        .parent()
        .context("package output path has no parent directory")?;
    let resolved = std::fs::canonicalize(parent)
        .with_context(|| format!("resolving package output parent {}", parent.display()))?;
    if !resolved.starts_with(&root) {
        bail!(
            "refusing package output path outside package output folder: `{}`",
            target.display()
        );
    }
    reject_symlink(target)
}

fn reject_symlink(path: &Path) -> Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.file_type().is_symlink()
    {
        bail!("refusing to write through symlink: `{}`", path.display());
    }
    Ok(())
}

fn safe_relative(path: &str) -> bool {
    Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn validate_npm_name(name: &str, from_flag: bool) -> Result<()> {
    // A scoped name is exactly `@scope/name`, and npm applies the `.`/`_` rule to each segment:
    // `@x18n/.hidden`, `@x18n/_private`, `@x18n/fuzzy/extra`, `@x18n` and `@/fuzzy` are all
    // refused at publish time, so they are refused here instead of in the generated package.
    let (scope, bare) = match name.strip_prefix('@') {
        Some(rest) => match rest.split_once('/') {
            Some((scope, pkg)) => (Some(scope), pkg),
            None => (None, ""),
        },
        None => (None, name),
    };
    let segment = |s: &str| !s.is_empty() && !s.starts_with(['.', '_']) && !s.contains(['/', '@']);
    let ok = segment(bare)
        && scope.is_none_or(segment)
        && name.len() <= 214
        && name.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_' | '@' | '/')
        });
    if !ok {
        bail!(
            "{} is not a valid npm package name (lowercase, URL-safe){}",
            if from_flag {
                format!("`--name {name}`")
            } else {
                format!("`{name}`")
            },
            if from_flag { "" } else { "; pass --name" }
        );
    }
    Ok(())
}

/// `MAJOR.MINOR.PATCH` with an optional `-prerelease`, as npm's semver takes it (and PyPI
/// accepts): no whitespace, no leading zeros in a number.
fn validate_version(version: &str) -> Result<()> {
    let number = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
    };
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let ok = parts.len() == 3
        && parts.iter().all(|p| number(p))
        && pre.is_none_or(|pre| {
            pre.split('.').all(|id| {
                !id.is_empty()
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && (!id.bytes().all(|b| b.is_ascii_digit()) || number(id))
            })
        });
    if !ok {
        bail!(
            "`--version {version}` is not a valid package version (MAJOR.MINOR.PATCH, e.g. 1.2.0)"
        );
    }
    Ok(())
}

/// The version of the package the unit belongs to: the nearest `package.json` for JS, the
/// `pyproject.toml` (or `setup.cfg`, or `__version__`) for Python.
pub fn original_version(manifest: &Manifest) -> Option<String> {
    let root = &manifest.root;
    let unit = root.join(manifest.unit.trim_end_matches('/'));
    match manifest.language {
        crate::lang::Lang::Python => python_version(root, &unit),
        _ => package_json_field(root, unit.parent()?, |v| {
            v["version"].as_str().map(str::to_string)
        }),
    }
}

/// What `read` takes from the nearest `package.json` that holds it, walking up from `start` to
/// `root`.
pub fn package_json_field(
    root: &Path,
    start: &Path,
    read: impl Fn(&serde_json::Value) -> Option<String>,
) -> Option<String> {
    let mut dir = start.to_path_buf();
    loop {
        if let Ok(text) = std::fs::read_to_string(dir.join("package.json"))
            && let Ok(value) =
                serde_json::from_str::<serde_json::Value>(crate::lang::without_bom(&text))
            && let Some(v) = read(&value)
        {
            return Some(v);
        }
        if dir == *root || !dir.pop() || !dir.starts_with(root) {
            return None;
        }
    }
}

fn python_version(root: &Path, unit: &Path) -> Option<String> {
    if let Ok(text) = std::fs::read_to_string(root.join("pyproject.toml"))
        && let Ok(doc) = crate::lang::without_bom(&text).parse::<toml_edit::DocumentMut>()
    {
        let v = doc
            .get("project")
            .and_then(|p| p.get("version"))
            .or_else(|| {
                doc.get("tool")
                    .and_then(|t| t.get("poetry"))
                    .and_then(|p| p.get("version"))
            })
            .and_then(|v| v.as_str());
        if let Some(v) = v {
            return Some(v.to_string());
        }
    }
    if let Ok(text) = std::fs::read_to_string(root.join("setup.cfg")) {
        let mut in_metadata = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_metadata = line == "[metadata]";
            } else if in_metadata
                && let Some((key, value)) = line.split_once('=')
                && key.trim() == "version"
                && !value.trim().starts_with("attr:")
            {
                return Some(value.trim().to_string());
            }
        }
    }
    let init = if unit.is_dir() {
        unit.join("__init__.py")
    } else {
        unit.parent()?.join("__init__.py")
    };
    let text = std::fs::read_to_string(init).ok()?;
    crate::lang::without_bom(&text).lines().find_map(|l| {
        let rest = l.trim().strip_prefix("__version__")?.trim_start();
        let rest = rest.strip_prefix('=')?.trim();
        let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        rest[1..].split(quote).next().map(str::to_string)
    })
}

fn cargo_version(crate_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(crate_dir.join("Cargo.toml")).ok()?;
    let doc = crate::lang::without_bom(&text)
        .parse::<toml_edit::DocumentMut>()
        .ok()?;
    Some(doc.get("package")?.get("version")?.as_str()?.to_string())
}

/// The dotted module the original unit is imported as: `src/textkit/` is `textkit`,
/// `src/textkit/words.py` is `textkit.words`. Folders above count while they are packages
/// (hold `__init__.py`); without the sources, a leading `src/` or `lib/` is dropped.
pub fn python_module(manifest: &Manifest) -> String {
    let unit = manifest.unit.trim_end_matches('/');
    let unit = unit.strip_suffix("/__init__.py").unwrap_or(unit);
    let unit = unit.strip_suffix(".py").unwrap_or(unit);
    let parts: Vec<&str> = unit.split('/').filter(|p| !p.is_empty()).collect();
    let root = &manifest.root;
    let mut start = parts.len().saturating_sub(1);
    if root.join(unit).exists() || root.join(format!("{unit}.py")).exists() {
        while start > 0
            && root
                .join(parts[..start].join("/"))
                .join("__init__.py")
                .exists()
        {
            start -= 1;
        }
    } else {
        start = usize::from(matches!(parts.first(), Some(&"src" | &"lib")) && parts.len() > 1);
    }
    parts[start..].join(".")
}

#[allow(clippy::too_many_arguments)]
fn python_files(
    crate_dir: &Path,
    manifest: &Manifest,
    name: &str,
    version: &str,
    module: &str,
    out: &Path,
    files: &mut Vec<(String, Content)>,
) -> Result<()> {
    if out.starts_with(crate_dir.join("src")) || out.starts_with(crate_dir.join("python")) {
        bail!("--out cannot be inside the crate's src/ or python/ folder");
    }
    let (wrapper_dir, wrapper_name) = crate::harness_py::package(crate_dir, manifest);
    let wrapper = wrapper_dir.join(&wrapper_name);
    if !wrapper.join("__init__.py").exists() {
        bail!(
            "{} has no __init__.py; run `rust-anything refresh {}`",
            wrapper.display(),
            crate::app::cli_path(crate_dir)
        );
    }
    let cargo =
        std::fs::read_to_string(crate_dir.join("Cargo.toml")).context("reading Cargo.toml")?;
    let mut doc: toml_edit::DocumentMut = cargo.parse().context("parsing Cargo.toml")?;
    if !doc.contains_key("workspace") {
        doc.insert("workspace", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    files.push(("Cargo.toml".into(), Content::Text(doc.to_string())));
    for extra in ["Cargo.lock", "build.rs"] {
        let source = crate_dir.join(extra);
        if source.exists() {
            files.push((
                extra.into(),
                Content::Copy(source_within(crate_dir, &source)?),
            ));
        }
    }
    let src_dir = crate_dir.join("src");
    for file in tree(&src_dir)? {
        let source = src_dir.join(&file);
        files.push((
            format!("src/{}", slash(&file)),
            Content::Copy(source_within(&src_dir, &source)?),
        ));
    }
    let module_dir = format!("python/{}", module.replace('.', "/"));
    for file in tree(&wrapper)? {
        let file_name = file.file_name().unwrap_or_default().to_string_lossy();
        if file_name.starts_with("_native.")
            || file.components().any(|c| c.as_os_str() == "__pycache__")
        {
            continue;
        }
        let source = wrapper.join(&file);
        files.push((
            format!("{module_dir}/{}", slash(&file)),
            Content::Copy(source_within(&wrapper, &source)?),
        ));
    }
    files.push((
        "pyproject.toml".into(),
        Content::Text(pyproject(
            manifest,
            name,
            version,
            module,
            crate::codegen::has_python_module_feature(&doc),
        )),
    ));
    files.push((
        ".gitignore".into(),
        Content::Text("target/\ndist/\n*.so\n*.pyd\n__pycache__/\n".into()),
    ));
    Ok(())
}

fn pyproject(
    manifest: &Manifest,
    name: &str,
    version: &str,
    module: &str,
    module_feature: bool,
) -> String {
    let pkg_name = toml_edit::Value::from(name);
    let pkg_version = toml_edit::Value::from(version);
    let desc = toml_edit::Value::from(format!(
        "Rust port of `{}`, generated by rust-anything",
        manifest.unit
    ));
    let mod_name = toml_edit::Value::from(format!("{module}._native"));
    let features = if module_feature {
        format!("features = [\"{}\"]\n", crate::codegen::PYTHON_MODULE)
    } else {
        String::new()
    };
    format!(
        "[build-system]\nrequires = [\"maturin>=1.7,<2\"]\nbuild-backend = \"maturin\"\n\n\
         [project]\nname = {pkg_name}\nversion = {pkg_version}\n\
         description = {desc}\n\
         requires-python = \">=3.9\"\n\
         classifiers = [\"Programming Language :: Rust\", \"Programming Language :: Python :: Implementation :: CPython\"]\n\n\
         [tool.maturin]\nbindings = \"pyo3\"\nmodule-name = {mod_name}\npython-source = \"python\"\n{features}"
    )
}

#[allow(clippy::too_many_arguments)]
fn napi_files(
    crate_dir: &Path,
    manifest: &Manifest,
    name: &str,
    version: &str,
    opts: &Options,
    out: &Path,
    files: &mut Vec<(String, Content)>,
    notes: &mut Vec<String>,
) -> Result<()> {
    let lib = manifest.lib_name();
    let index = std::fs::read_to_string(crate_dir.join("index.cjs")).with_context(|| {
        format!(
            "reading index.cjs (run `rust-anything refresh {}`)",
            crate::app::cli_path(crate_dir)
        )
    })?;
    let load = format!("require('./{lib}.node')");
    if !index.contains(&load) {
        bail!(
            "index.cjs does not load `./{lib}.node`; run `rust-anything refresh {}` to regenerate it",
            crate::app::cli_path(crate_dir)
        );
    }
    let mut binding = index.replacen(&load, "require('./native.cjs').load().binding", 1);
    let guard = ship_adapter_guard(crate_dir, manifest, &mut binding, files)?;
    files.push(("binding.cjs".into(), Content::Text(binding)));
    files.push(("native.cjs".into(), Content::Text(native_cjs(name, &lib))));

    let mut shipped = vec!["index.cjs", "binding.cjs", "native.cjs"];
    shipped.extend(guard.as_deref());
    let fallback = match &opts.fallback {
        Some(spec) => Some(spec.clone()),
        None => match original_fallback(manifest) {
            Ok((file, path)) => {
                files.push((format!("fallback/{file}"), Content::Copy(path)));
                shipped.push("fallback/");
                Some(format!("./fallback/{file}"))
            }
            Err(why) => {
                notes.push(format!(
                    "No fallback: {why}. On a platform without a binary the package throws; pass \
                     --fallback <module> (e.g. the original npm package) to load it instead."
                ));
                None
            }
        },
    };
    files.push((
        "index.cjs".into(),
        Content::Text(index_cjs(name, fallback.as_deref())),
    ));

    let mut optional = serde_json::Map::new();
    for p in PLATFORMS {
        let pkg = format!("{name}-{}", p.key);
        optional.insert(pkg.clone(), json!(version));
        let node = format!("{lib}.{}.node", p.key);
        let mut platform = json!({
            "name": pkg,
            "version": version,
            "description": format!("{} binary of {name}, generated by rust-anything", p.target),
            "main": node,
            "files": [node],
            "os": [p.os],
            "cpu": [p.cpu],
        });
        if let Some(libc) = p.libc {
            platform["libc"] = json!([libc]);
        }
        files.push((
            format!("npm/{}/package.json", p.key),
            Content::Text(serde_json::to_string_pretty(&platform)? + "\n"),
        ));
    }
    let main = json!({
        "name": name,
        "version": version,
        "description": format!("Rust port of `{}`, generated by rust-anything", manifest.unit),
        "main": "index.cjs",
        "files": shipped,
        "optionalDependencies": optional,
    });
    files.push((
        "package.json".into(),
        Content::Text(serde_json::to_string_pretty(&main)? + "\n"),
    ));
    files.push((
        ".gitignore".into(),
        Content::Text("target/\ntarballs/\nnpm-built/\n*.node\n*.tgz\n".into()),
    ));

    let built = crate_dir.join(format!("{lib}.node"));
    match host_key() {
        Some(key) if built.exists() => {
            files.push((
                format!("npm/{key}/{lib}.{key}.node"),
                Content::Copy(built.clone()),
            ));
            if crate::harness::sources_newer_than(crate_dir, &built)
                || crate::built_from::require_current(crate_dir, manifest).is_err()
            {
                notes.push(format!(
                    "{} was not built from the crate's current sources; run `rust-anything build {}` and \
                     package again",
                    built.display(),
                    crate::app::cli_path(crate_dir)
                ));
            }
            notes.push(format!(
                "This machine's binary is in npm/{key}/. To try it: npm pack {} and \
                 npm pack {}, then npm install both tarballs.",
                crate::app::cli_path(out.join("npm").join(key)),
                crate::app::cli_path(out)
            ));
        }
        Some(_) => notes.push(format!(
            "No {lib}.node in the crate: run `rust-anything build {}` and package again to try \
             the package on this machine.",
            crate::app::cli_path(crate_dir)
        )),
        None => {}
    }
    Ok(())
}

/// The original unit as a file the package can ship and require: one JS file that imports
/// nothing.
fn original_fallback(manifest: &Manifest) -> Result<(String, PathBuf), String> {
    let path = manifest.root.join(&manifest.unit);
    if !path.is_file() {
        return Err(format!(
            "the original `{}` is not a single file in {}",
            manifest.unit,
            manifest.root.display()
        ));
    }
    Ok((standalone_js(&path)?, path))
}

/// The file name of `path` when it is one JS file that imports nothing, so a package can ship
/// it alone and Node can load it from `node_modules`.
fn standalone_js(path: &Path) -> Result<String, String> {
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    if ["ts", "mts", "cts", "tsx"]
        .iter()
        .any(|e| file.ends_with(&format!(".{e}")))
    {
        return Err(format!(
            "`{file}` is TypeScript, and Node does not strip types under node_modules"
        ));
    }
    if !["js", "cjs", "mjs"]
        .iter()
        .any(|e| file.ends_with(&format!(".{e}")))
    {
        return Err(format!("`{file}` is not a JS file"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let imports = text.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("import ")
            || l.starts_with("import{")
            || (l.starts_with("export ") && l.contains(" from "))
            || l.contains("require(")
            || l.contains("import(")
    });
    if imports {
        return Err(format!("`{file}` imports other modules"));
    }
    Ok(file)
}

/// Copies the unit's adapter guard (`<stem>.guard.js`) into the package as `guard/<file>` and
/// points `loader`'s require at the copy: the crate's loader requires it from the original's
/// source, which is not there once the package is installed. Whether there was a guard.
fn ship_adapter_guard(
    crate_dir: &Path,
    manifest: &Manifest,
    loader: &mut String,
    files: &mut Vec<(String, Content)>,
) -> Result<Option<String>> {
    let Some(file) = crate::bridge::adapter_guard(manifest) else {
        return Ok(None);
    };
    let path = manifest.root.join(&file);
    standalone_js(&path).map_err(|why| {
        anyhow::anyhow!(
            "the adapter guard {file} cannot ship in the package: {why}. Make it one JS file \
             that imports nothing, then package again"
        )
    })?;
    let from = format!("require({})", crate::bridge::guard_require(manifest, &file));
    if !loader.contains(&from) {
        // A port with no functions loads no guard, so there is nothing to ship.
        if !loader.contains("adapterChecks") {
            return Ok(None);
        }
        bail!(
            "index.cjs does not load the adapter guard {file}; run `rust-anything refresh {}` to \
             regenerate it",
            crate::app::cli_path(crate_dir)
        );
    }
    // npm treats entries in files as globs. Never use the source name as a pattern.
    let shipped = String::from("guard/adapter.guard.js");
    *loader = loader.replacen(
        &from,
        &format!("require({})", js_string(&format!("./{shipped}"))),
        1,
    );
    files.push((shipped.clone(), Content::Copy(path)));
    Ok(Some(shipped))
}

fn index_cjs(name: &str, fallback: Option<&str>) -> String {
    let no_build = |extra: &str| {
        format!(
            "throw new Error(\n      `{name} has no Rust build for ${{key}}{extra} (built for: ${{supported.join(', ')}})` +\n        (errors.length ? `:\\n${{errors.join('\\n')}}` : '')\n    )"
        )
    };
    let otherwise = match fallback {
        Some(spec) => format!(
            "if (process.env.RUST_ANYTHING_DEBUG) console.error(`{name}: using the original, not Rust (${{key}}${{errors.length ? ': ' + errors.join('; ') : ''}})`)\n    module.exports = require({})\n    backend = 'original'",
            js_string(spec)
        ),
        None => no_build(""),
    };
    format!(
        "'use strict'\n// Generated by `rust-anything package`: the Rust port for this platform, or the original.\n\
         // RUST_ANYTHING_MODE=old runs the original, =new never falls back to it (it throws instead),\n\
         // and module.rustAnythingBackend says which one answered.\n\
         const {{ load, supported }} = require('./native.cjs')\nconst {{ binding, key, errors }} = load()\n\
         const mode = process.env.RUST_ANYTHING_MODE\nlet backend = 'rust'\n\
         if (binding && mode !== 'old') {{\n  module.exports = require('./binding.cjs')\n}} else {{\n  \
         if (mode === 'new') {{\n    {}\n  }}\n  {otherwise}\n}}\n\
         module.rustAnythingBackend = backend\n\
         try {{\n  Object.defineProperty(module.exports, Symbol.for('rust-anything.backend'), {{ value: backend }})\n}} catch {{}}\n",
        no_build(" and RUST_ANYTHING_MODE=new does not fall back to the original")
    )
}

fn native_cjs(name: &str, lib: &str) -> String {
    let keys: Vec<String> = PLATFORMS.iter().map(|p| format!("'{}'", p.key)).collect();
    format!(
        r#"'use strict'
// Generated by `rust-anything package`: finds the binary for this platform.
const {{ platform, arch }} = process

function abi() {{
  if (platform === 'win32') return '-msvc'
  if (platform !== 'linux') return ''
  try {{
    return process.report.getReport().header.glibcVersionRuntime ? '-gnu' : '-musl'
  }} catch {{
    return '-gnu'
  }}
}}

const key = `${{platform}}-${{arch}}${{abi()}}`
const supported = [{keys}]
let loaded = null

function load() {{
  if (loaded) return loaded
  const errors = []
  let binding = null
  if (supported.includes(key)) {{
    for (const id of [`./npm/${{key}}/{lib}.${{key}}.node`, `{name}-${{key}}`]) {{
      try {{
        binding = require(id)
        break
      }} catch (e) {{
        errors.push(`${{id}}: ${{e.message.split('\n')[0]}}`)
      }}
    }}
  }}
  loaded = {{ binding, key, errors }}
  return loaded
}}

module.exports = {{ load, key, supported }}
"#,
        keys = keys.join(", ")
    )
}

/// Runs the recorded cases through the package that was just written, with its loader forbidden
/// to fall back to the original (`RUST_ANYTHING_MODE=new`): a package that only works because the
/// original answers fails here. Returns the note to print, and an error when a case differs.
fn smoke_run(crate_dir: &Path, manifest: &Manifest, out: &Path) -> Result<String> {
    use crate::harness::{DiffOptions, diff_exact};
    if !crate_dir.join(crate::harness::CASES).is_file() {
        return Ok(format!(
            "Not verified: {0} has no recorded cases, so nothing was run through the package; run `rust-anything record {1}` and package again.",
            crate_dir.display(),
            crate::app::cli_path(crate_dir)
        ));
    }
    if manifest.kind == Kind::Napi {
        let lib = manifest.lib_name();
        let has_binary =
            host_key().is_some_and(|key| out.join(format!("npm/{key}/{lib}.{key}.node")).is_file());
        if !has_binary {
            return Ok(format!(
                "Not verified: the package holds no binary for this machine, so the recorded cases were not run through it; `rust-anything build {}` and package again.",
                crate::app::cli_path(crate_dir)
            ));
        }
    }
    let scratch = crate::app::temp_dir("package-smoke")?;
    let preload = scratch.join("mode-new.cjs");
    std::fs::write(&preload, "process.env.RUST_ANYTHING_MODE = 'new'\n")?;
    let node_args = vec!["-r".to_string(), preload.to_string_lossy().into_owned()];
    let module = out.join("index.cjs");
    let result = diff_exact(&DiffOptions {
        crate_dir,
        module: Some(&module),
        ignore_key_order: false,
        node_args: &node_args,
        float_tolerance: None,
    });
    let _ = std::fs::remove_dir_all(&scratch);
    let outcome = result.with_context(|| {
        format!(
            "running the recorded cases through {}: the package does not load without the original",
            module.display()
        )
    })?;
    if outcome.total == 0 || outcome.failed > 0 || !outcome.missing.is_empty() {
        bail!(
            "the package answers {} of {} recorded cases differently from the original{}: run `rust-anything diff {} --module {}` for the first differences, fix the port and package again",
            outcome.failed,
            outcome.total,
            if outcome.missing.is_empty() {
                String::new()
            } else {
                format!(" and lacks {}", outcome.missing.join(", "))
            },
            crate::app::cli_path(crate_dir),
            crate::app::cli_path(module)
        );
    }
    Ok(format!(
        "Verified: all {} recorded cases ran through {} with no fallback to the original (RUST_ANYTHING_MODE=new).",
        outcome.total,
        module.display()
    ))
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "''".into())
}

fn wasm_files(
    crate_dir: &Path,
    manifest: &Manifest,
    name: &str,
    version: &str,
    files: &mut Vec<(String, Content)>,
) -> Result<()> {
    let pkg = crate_dir.join("pkg");
    let lib = manifest.lib_name();
    if !pkg.join(format!("{lib}.js")).exists() {
        bail!(
            "no wasm build in {}; run `rust-anything build {}` first",
            pkg.display(),
            crate::app::cli_path(crate_dir)
        );
    }
    let mut index = std::fs::read_to_string(crate_dir.join("index.cjs"))
        .with_context(|| format!("reading {}", crate_dir.join("index.cjs").display()))?;
    let guard = ship_adapter_guard(crate_dir, manifest, &mut index, files)?;
    files.push(("index.cjs".into(), Content::Text(index)));
    for file in tree(&pkg)? {
        let file_name = file.file_name().unwrap_or_default().to_string_lossy();
        if file_name == ".gitignore" || file_name == "package.json" {
            continue;
        }
        let source = pkg.join(&file);
        files.push((
            format!("pkg/{}", slash(&file)),
            Content::Copy(source_within(&pkg, &source)?),
        ));
    }
    let mut wasm_shipped = vec!["index.cjs", "pkg/"];
    wasm_shipped.extend(guard.as_deref());
    let main = json!({
        "name": name,
        "version": version,
        "description": format!("Rust port of `{}` (WebAssembly), generated by rust-anything", manifest.unit),
        "main": "index.cjs",
        "types": format!("pkg/{lib}.d.ts"),
        "files": wasm_shipped,
    });
    files.push((
        "package.json".into(),
        Content::Text(serde_json::to_string_pretty(&main)? + "\n"),
    ));
    Ok(())
}

/// The GitHub Actions workflow, written inside the output folder; GitHub runs workflows only
/// from the repository's `.github/workflows`, so the note says where to move it.
fn workflow_file(
    manifest: &Manifest,
    name: &str,
    version: &str,
    crate_dir: &Path,
    out: &Path,
) -> Result<((String, Content), String)> {
    let repo = git_root(out);
    let out_rel = repo
        .as_deref()
        .and_then(|r| relative(r, out))
        .unwrap_or_else(|| ".".into());
    let slug: String = name
        .trim_start_matches('@')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let (file, text) = match manifest.kind {
        Kind::Pyo3 => (
            format!("{slug}-wheels.yml"),
            wheels_yml(name, version, &python_module(manifest), &out_rel),
        ),
        _ => {
            let crate_rel = relative(out, crate_dir).context("relating the crate to --out")?;
            (
                format!("{slug}-npm.yml"),
                npm_yml(name, version, &manifest.lib_name(), &out_rel, &crate_rel),
            )
        }
    };
    let path = format!(".github/workflows/{file}");
    let note = match &repo {
        Some(repo) => format!(
            "CI: move {path} to {}/.github/workflows/ (GitHub runs workflows only from there); it \
             builds every platform and uploads the packages as artifacts.",
            repo.display()
        ),
        None => format!(
            "CI: {path} assumes {} is the repository root; move it to the repository's \
             .github/workflows/ and set `working-directory` to this folder.",
            out.display()
        ),
    };
    Ok(((path, Content::Text(text)), note))
}

fn wheels_yml(name: &str, version: &str, module: &str, dir: &str) -> String {
    format!(
        r#"# Generated by `rust-anything package`: abi3 wheels of {name} {version} (one per platform,
# every CPython from 3.9 on) and an sdist, uploaded as artifacts. Nothing is published.
name: {name} wheels

on:
  workflow_dispatch:
  push:
    tags: ['v*']

defaults:
  run:
    shell: bash
    working-directory: {dir}

jobs:
  wheels:
    name: ${{{{ matrix.target }}}}
    runs-on: ${{{{ matrix.os }}}}
    strategy:
      fail-fast: false
      matrix:
        include:
          - {{ os: macos-latest, target: aarch64-apple-darwin, check: true }}
          - {{ os: macos-latest, target: x86_64-apple-darwin, check: false }}
          - {{ os: ubuntu-latest, target: x86_64-unknown-linux-gnu, check: true }}
          - {{ os: ubuntu-latest, target: aarch64-unknown-linux-gnu, check: false }}
          - {{ os: windows-latest, target: x86_64-pc-windows-msvc, check: true }}
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-python@v5
        with:
          python-version: '3.12'
      - uses: PyO3/maturin-action@v1
        with:
          target: ${{{{ matrix.target }}}}
          manylinux: auto
          args: --release --out dist
          working-directory: {dir}
      - name: Import check
        if: matrix.check
        run: |
          python -m pip install {name} --no-index --find-links dist --force-reinstall
          python -c "import {module}"
      - uses: actions/upload-artifact@v4
        with:
          name: wheel-${{{{ matrix.target }}}}
          path: {dir}/dist

  sdist:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: PyO3/maturin-action@v1
        with:
          command: sdist
          args: --out dist
          working-directory: {dir}
      - uses: actions/upload-artifact@v4
        with:
          name: sdist
          path: {dir}/dist
"#
    )
}

fn npm_yml(name: &str, version: &str, lib: &str, dir: &str, crate_rel: &str) -> String {
    let matrix: String = PLATFORMS
        .iter()
        .map(|p| {
            let file = match p.os {
                "darwin" => format!("lib{lib}.dylib"),
                "linux" => format!("lib{lib}.so"),
                _ => format!("{lib}.dll"),
            };
            format!(
                "          - {{ key: {}, target: {}, os: {}, lib: {file}, check: {} }}\n",
                p.key, p.target, p.runner, p.native
            )
        })
        .collect();
    format!(
        r#"# Generated by `rust-anything package`: the {name} {version} npm packages (one per
# platform, plus the main one), packed and uploaded as artifacts. Nothing is published.
name: {name} npm packages

on:
  workflow_dispatch:
  push:
    tags: ['v*']

defaults:
  run:
    shell: bash
    working-directory: {dir}

jobs:
  build:
    name: ${{{{ matrix.key }}}}
    runs-on: ${{{{ matrix.os }}}}
    strategy:
      fail-fast: false
      matrix:
        include:
{matrix}    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with:
          node-version: 22
      - run: rustup target add ${{{{ matrix.target }}}}
      - run: cargo build --release --target ${{{{ matrix.target }}}} --manifest-path {crate_rel}/Cargo.toml --target-dir target
      - run: cp target/${{{{ matrix.target }}}}/release/${{{{ matrix.lib }}}} npm/${{{{ matrix.key }}}}/{lib}.${{{{ matrix.key }}}}.node
      - name: Load check
        if: matrix.check
        run: node -e "const r = require('./native.cjs').load(); if (!r.binding) throw new Error(r.errors.join('\n'))"
      - uses: actions/upload-artifact@v4
        with:
          name: npm-${{{{ matrix.key }}}}
          path: {dir}/npm/${{{{ matrix.key }}}}/*.node

  pack:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with:
          node-version: 22
      - uses: actions/download-artifact@v4
        with:
          pattern: npm-*
          path: {dir}/npm-built
      - run: |
          for built in npm-built/npm-*; do cp "$built"/*.node "npm/${{built##*/npm-}}/"; done
          mkdir -p tarballs
          for platform in npm/*/; do npm pack "./$platform" --pack-destination tarballs; done
          npm pack --pack-destination tarballs
      - uses: actions/upload-artifact@v4
        with:
          name: npm-tarballs
          path: {dir}/tarballs
"#
    )
}

fn git_root(from: &Path) -> Option<PathBuf> {
    let mut dir = from.to_path_buf();
    loop {
        if dir.join(".git").exists() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// `to` relative to `from`, with `/` separators; `.` when they are the same folder.
fn relative(from: &Path, to: &Path) -> Option<String> {
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    if from.first() != to.first() {
        return None;
    }
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".into(); from.len() - common];
    parts.extend(
        to[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().to_string()),
    );
    Some(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

/// Resolve a package source and refuse symlinks that escape their input directory.
fn source_within(root: &Path, source: &Path) -> Result<PathBuf> {
    let root = root
        .canonicalize()
        .with_context(|| format!("resolving package input directory {}", root.display()))?;
    let source = source
        .canonicalize()
        .with_context(|| format!("resolving package source {}", source.display()))?;
    if !source.starts_with(&root) {
        bail!(
            "refusing to package source outside input directory: {}",
            source.display()
        );
    }
    Ok(source)
}

/// Every file under `dir`, relative to it, sorted.
fn tree(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let entries = std::fs::read_dir(dir.join(&rel))
            .with_context(|| format!("reading {}", dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = rel.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn slash(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_that_stops_halfway_leaves_a_folder_the_next_run_takes_over() {
        let out = crate::app::temp_dir("package-halfway").unwrap().join("pkg");
        let files = |copy: &str| {
            vec![
                (
                    "Cargo.toml".to_string(),
                    Content::Text("[package]\n".into()),
                ),
                (
                    "src/lib.rs".to_string(),
                    Content::Copy(out.with_file_name(copy)),
                ),
                ("README.md".to_string(), Content::Text("x\n".into())),
            ]
        };
        std::fs::write(out.with_file_name("lib.rs"), "fn f() {}\n").unwrap();
        assert!(write(&out, Layout::Napi, "x", "1.0.0", files("missing.rs")).is_err());
        assert!(out.join("Cargo.toml").is_file());

        write(&out, Layout::Napi, "x", "1.0.0", files("lib.rs")).unwrap();
        let stamp: Stamp =
            serde_json::from_str(&std::fs::read_to_string(out.join(STAMP)).unwrap()).unwrap();
        assert_eq!(stamp.files, ["Cargo.toml", "src/lib.rs", "README.md"]);
        assert_eq!(
            std::fs::read_to_string(out.join("src/lib.rs")).unwrap(),
            "fn f() {}\n"
        );

        std::fs::write(out.join("mine.txt"), "user\n").unwrap();
        write(&out, Layout::Napi, "x", "1.0.0", files("lib.rs")).unwrap();
        assert!(out.join("mine.txt").is_file());
        std::fs::remove_dir_all(out.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn package_rejects_file_symlinks_that_escape_the_input_directory() {
        use std::os::unix::fs::symlink;

        let dir = crate::app::temp_dir("package-external-source-symlink").unwrap();
        let input = dir.join("src");
        let outside = dir.join("private.rs");
        std::fs::create_dir_all(&input).unwrap();
        std::fs::write(&outside, "private data\\n").unwrap();
        symlink(&outside, input.join("leak.rs")).unwrap();

        let error = source_within(&input, &input.join("leak.rs")).unwrap_err();
        assert!(
            format!("{error:#}").contains("outside input directory"),
            "{error:#}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn package_allows_file_symlinks_that_resolve_inside_the_input_directory() {
        use std::os::unix::fs::symlink;

        let dir = crate::app::temp_dir("package-internal-source-symlink").unwrap();
        let input = dir.join("src");
        std::fs::create_dir_all(&input).unwrap();
        std::fs::write(input.join("real.rs"), "pub fn inside() {}\\n").unwrap();
        symlink(input.join("real.rs"), input.join("alias.rs")).unwrap();

        let resolved = source_within(&input, &input.join("alias.rs")).unwrap();
        assert_eq!(resolved, input.join("real.rs").canonicalize().unwrap());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn package_names_an_output_path_blocked_by_a_file() {
        let dir = crate::app::temp_dir("package-blocked-output").unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "notes\n").unwrap();
        let child = file.join("pkg");
        let read = write(&file, Layout::Napi, "x", "1.0.0", vec![]).unwrap_err();
        let create = write(&child, Layout::Napi, "x", "1.0.0", vec![]).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            read.to_string()
                .contains(&format!("reading {}", file.display())),
            "{read:#}"
        );
        assert!(
            create
                .to_string()
                .contains(&format!("creating {}", child.display())),
            "{create:#}"
        );
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            relative(Path::new("/r/a/package"), Path::new("/r/a")).as_deref(),
            Some("..")
        );
        assert_eq!(
            relative(Path::new("/r"), Path::new("/r/rust/x/package")).as_deref(),
            Some("rust/x/package")
        );
        assert_eq!(
            relative(Path::new("/r"), Path::new("/r")).as_deref(),
            Some(".")
        );
    }

    #[test]
    fn npm_names() {
        assert!(validate_npm_name("fuzzy-rs", true).is_ok());
        assert!(validate_npm_name("@x18n/fuzzy", true).is_ok());
        assert!(validate_npm_name("Fuzzy", true).is_err());
        assert!(validate_npm_name("@x18n/", true).is_err());
        // npm applies the `.`/`_` rule to each segment, and a scope is `@scope/name` exactly.
        assert!(validate_npm_name("@x18n/.hidden", true).is_err());
        assert!(validate_npm_name("@x18n/_private", true).is_err());
        assert!(validate_npm_name("@x18n/fuzzy/extra", true).is_err());
        assert!(validate_npm_name("@x18n", true).is_err());
        assert!(validate_npm_name("@/fuzzy", true).is_err());
        assert!(validate_npm_name("fuzzy/extra", true).is_err());
        assert!(validate_npm_name("fuzzy@1", true).is_err());
        assert!(validate_npm_name("@x18n/fuzzy@1", true).is_err());
        let from_flag = validate_npm_name("Calc", true).unwrap_err().to_string();
        assert!(from_flag.starts_with("`--name Calc` is not"), "{from_flag}");
        assert!(!from_flag.contains("pass --name"), "{from_flag}");
        let from_crate = validate_npm_name("Calc", false).unwrap_err().to_string();
        assert!(from_crate.ends_with("; pass --name"), "{from_crate}");
    }

    #[test]
    fn package_versions() {
        for ok in ["1.2.3", "0.1.0", "1.2.3-beta.1", "10.0.0-rc-1", "1.0.0-0"] {
            assert!(validate_version(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "bogus",
            "1.0",
            " 1.0.0",
            "1.0.0 ",
            "1.2.3.4",
            "01.2.3",
            "1.2.3-",
            "1.2.3-beta..1",
            "1.2.3-01",
            "v1.2.3",
        ] {
            assert!(validate_version(bad).is_err(), "{bad:?}");
        }
        let refused = validate_version("2.0").unwrap_err().to_string();
        assert!(refused.starts_with("`--version 2.0` is not"), "{refused}");
        assert!(!refused.contains("pass --version"), "{refused}");
    }

    #[test]
    fn every_platform_has_a_unique_key() {
        let mut keys: Vec<&str> = PLATFORMS.iter().map(|p| p.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), PLATFORMS.len());
    }

    #[cfg(unix)]
    #[test]
    fn package_output_does_not_follow_symlinked_parent() {
        use std::os::unix::fs::symlink;

        let dir = crate::app::temp_dir("package-symlink-output").unwrap();
        let out = dir.join("package");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let source = dir.join("source.rs");
        std::fs::write(&source, "pub fn original() {}\n").unwrap();

        write(
            &out,
            Layout::Napi,
            "x",
            "1.0.0",
            vec![("src/lib.rs".into(), Content::Copy(source))],
        )
        .unwrap();

        std::fs::remove_dir_all(out.join("src")).unwrap();
        let victim = outside.join("lib.rs");
        std::fs::write(&victim, "keep me\n").unwrap();
        symlink(&outside, out.join("src")).unwrap();

        let result = write(
            &out,
            Layout::Napi,
            "x",
            "1.0.1",
            vec![("src/lib.rs".into(), Content::Text("overwritten\n".into()))],
        );

        assert!(
            result.is_err(),
            "a symlinked output parent must be rejected"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn package_output_does_not_create_nested_directories_through_symlinked_parent() {
        use std::os::unix::fs::symlink;

        let dir = crate::app::temp_dir("package-nested-symlink-output").unwrap();
        let out = dir.join("package");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        write(&out, Layout::Napi, "x", "1.0.0", vec![]).unwrap();
        symlink(&outside, out.join("src")).unwrap();

        let result = write(
            &out,
            Layout::Napi,
            "x",
            "1.0.1",
            vec![(
                "src/sub/lib.rs".into(),
                Content::Text("pub fn generated() {}\n".into()),
            )],
        );

        assert!(result.is_err(), "a symlinked parent must be rejected");
        assert!(
            !outside.join("sub").exists(),
            "validation must happen before creating directories outside the package"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stamp_paths_stay_inside() {
        assert!(safe_relative("npm/darwin-arm64/package.json"));
        assert!(!safe_relative("../x"));
        assert!(!safe_relative("/etc/passwd"));
    }

    #[test]
    fn the_original_python_version_is_read_from_an_init_saved_with_a_utf8_bom() {
        let scratch = crate::harness::Scratch(crate::app::temp_dir("pkg-init-bom").unwrap());
        std::fs::write(
            scratch.path().join("__init__.py"),
            "\u{feff}__version__ = \"9.8.7\"\n",
        )
        .unwrap();
        assert_eq!(
            python_version(scratch.path(), &scratch.path().join("demo.py")),
            Some("9.8.7".into())
        );
    }

    #[test]
    fn versions_read_manifests_with_utf8_bom() {
        let scratch = crate::harness::Scratch(crate::app::temp_dir("pkg-bom").unwrap());
        std::fs::write(
            scratch.path().join("pyproject.toml"),
            "\u{feff}[project]\nname = \"p\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        std::fs::write(
            scratch.path().join("Cargo.toml"),
            "\u{feff}[package]\nname = \"p\"\nversion = \"4.5.6\"\n",
        )
        .unwrap();
        assert_eq!(
            python_version(scratch.path(), &scratch.path().join("p.py")),
            Some("1.2.3".into())
        );
        assert_eq!(cargo_version(scratch.path()), Some("4.5.6".into()));
    }

    #[test]
    fn rerun_reads_a_stamp_saved_with_a_utf8_bom() {
        let out = crate::app::temp_dir("pkg-stamp-bom").unwrap().join("pkg");
        let files = |text: &str| vec![("README.md".to_string(), Content::Text(text.into()))];
        write(&out, Layout::Napi, "x", "1.0.0", files("before\n")).unwrap();
        let stamp = out.join(STAMP);
        let text = std::fs::read_to_string(&stamp).unwrap();
        std::fs::write(&stamp, format!("\u{feff}{text}")).unwrap();
        write(&out, Layout::Napi, "x", "1.0.0", files("replaced\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(out.join("README.md")).unwrap(),
            "replaced\n"
        );
        std::fs::remove_dir_all(out.parent().unwrap()).unwrap();
    }
}
