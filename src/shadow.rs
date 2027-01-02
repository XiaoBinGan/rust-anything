//! Step 4: a drop-in module that runs the TS original and the Rust port side by side.
//!
//! Import the generated module where the app imported the original. Every call returns the
//! original's result; the Rust result is compared and mismatches are reported. Once production
//! traffic shows no mismatches, `RUST_ANYTHING_MODE=new` switches to Rust, still without a code change.

use crate::walk::Canonical;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::bridge::Manifest;
use crate::harness::CODEC_JS;

#[derive(Debug, Serialize)]
pub struct ShadowOutcome {
    pub path: PathBuf,
    pub exports: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn switched_on(crate_dir: &Path, manifest: &Manifest) -> Vec<String> {
    if !crate::enable::is_supported(manifest)
        || !crate::enable::is_enabled(crate_dir).unwrap_or(false)
    {
        return Vec::new();
    }
    if crate::enable::is_damaged(crate_dir, manifest) {
        return vec![format!(
            "the block `enable` wrote into the original of {} was edited or is incomplete, so some \
             calls may reach the Rust port and some not. `rust-anything disable {}` says which line.",
            manifest.crate_name,
            crate::app::cli_path(crate_dir)
        )];
    }
    vec![format!(
        "{} is switched on, so the original's file already runs the Rust port. The shadow does not \
         compare calls to a switched function, and an original that calls one reaches Rust too. Run \
         `rust-anything disable {}` first to compare with the original.",
        manifest.crate_name,
        crate::app::cli_path(crate_dir)
    )]
}

pub(crate) fn manual_switch_advice(crate_dir: &Path, manifest: &Manifest) -> Option<String> {
    use crate::lang::Lang;

    let advice = match manifest.language {
        Lang::Php => format!(
            "PHP cannot redefine a function once the original is loaded, so there is no shadow \
             module for PHP yet; once `diff` passes, require {} in place of the original files{}",
            crate_dir
                .join(crate::codegen_php::wrapper_path(manifest))
                .display(),
            kept_first(manifest)
        ),
        Lang::Swift => format!(
            "Swift binds calls when it compiles, so there is no shadow module for Swift yet; once \
             `diff` passes, compile {} into the target in place of the original file{}",
            crate_dir
                .join(crate::codegen_swift::wrapper_path(manifest))
                .display(),
            kept_first(manifest)
        ),
        Lang::Csharp => format!(
            "C# binds calls when it compiles, so there is no shadow module for C# yet; once `diff` \
             passes, compile {} into the project and call the {} classes (or alias \
             them with `using`), with the built library next to the app",
            crate_dir
                .join(crate::codegen_csharp::wrapper_path(manifest))
                .display(),
            crate::codegen_csharp::rust_namespaces_text(manifest)
        ),
        Lang::Go if manifest.exports.is_empty() && !manifest.classes.is_empty() => format!(
            "a Go shadow compares functions only, so there is no shadow module for {}; once `diff` \
             passes, import {} from {} in place of the original package{}",
            class_names(manifest),
            crate::harness_go::wrapper_module(manifest),
            crate_dir.join("go").display(),
            kept_first(manifest)
        ),
        _ => return None,
    };
    Some(advice)
}

fn class_names(manifest: &Manifest) -> String {
    let names: Vec<String> = manifest
        .classes
        .iter()
        .map(|c| format!("`{}`", c.name))
        .collect();
    names.join(", ")
}

pub(crate) fn link_switch_advice(crate_dir: &Path, manifest: &Manifest) -> Option<String> {
    (manifest.language == crate::lang::Lang::C).then(|| {
        format!(
            "C switches at link time. From {}, to switch to Rust, link target/release/lib{}.a \
             (or the .so) instead of the C objects. To run both and compare, run `rust-anything \
             shadow`, compile the original C sources with the -D flags in shadow/flags.txt, then \
             link the shadow with those compiled objects{}",
            crate_dir.display(),
            manifest.lib_name(),
            kept_first(manifest),
        )
    })
}

pub(crate) fn unsupported_shadow_advice(crate_dir: &Path, manifest: &Manifest) -> Option<String> {
    if manifest.language == crate::lang::Lang::Powershell {
        return Some(format!(
            "there is no shadow module for PowerShell yet; once `diff` passes, `rust-anything \
             enable {}` dot-sources {} at the end of the original file",
            crate::app::cli_path(crate_dir),
            crate_dir
                .join(crate::codegen_powershell::wrapper_path(manifest))
                .display()
        ));
    }
    manual_switch_advice(crate_dir, manifest)
}

/// The environment variable that names the file a TS or Python shadow appends each mismatching
/// call to, one JSON line in `record --inputs` format with what each side gave. `fuzz --journal`
/// reads it back, and `record --inputs` accepts a line as it is, dropping `expected`, `actual`
/// and `at` before it runs the call again. Only calls of functions are journaled: a class method or constructor
/// (`Counter.add`, `Counter constructor`) is reported on stderr but never written to the file,
/// since a journal line holds one call and a class mismatch depends on the calls before it.
pub const JOURNAL_ENV: &str = "RUST_ANYTHING_SHADOW_JOURNAL";

/// What `shadow` tells the user about the journal of a TS or Python shadow that exports
/// `exports` (as [`ShadowOutcome::exports`] lists them: classes are `class <Name>`). A unit of
/// classes only has nothing to journal, so it gets no command that could never produce a case.
pub fn journal_notes(exports: &[String], fuzz_path: &str) -> Vec<String> {
    let classes = exports.iter().any(|e| e.starts_with("class "));
    let functions = exports.iter().any(|e| !e.starts_with("class "));
    let mut notes = Vec::new();
    if functions {
        notes.push(format!(
            "{JOURNAL_ENV}=<file> appends each mismatching call to <file>; `rust-anything fuzz {fuzz_path} --journal <file> --keep` turns the ones that reproduce into cases."
        ));
    }
    if classes {
        notes.push(if functions {
            "Mismatches in a class method or constructor are printed but not journaled.".to_string()
        } else {
            format!(
                "{JOURNAL_ENV} journals function calls only, and this unit exports only classes: their mismatches are printed but not journaled."
            )
        });
    }
    notes
}

/// How a TS or Python shadow mirrors calls: which, how many and until when.
#[derive(Debug, Default, Clone)]
pub struct Mirror {
    /// The share of calls compared, above 0 and at most 1; every call when `None`.
    pub sample: Option<f64>,
    /// Compare until the end of this UTC day (`YYYY-MM-DD`); after it the original runs alone.
    pub until: Option<String>,
    /// Exports and classes with side effects: the original runs alone, the port is never called.
    pub side_effects: Vec<String>,
}

impl Mirror {
    fn is_default(&self) -> bool {
        self.sample.is_none() && self.until.is_none() && self.side_effects.is_empty()
    }

    fn sample(&self) -> Result<f64> {
        let sample = self.sample.unwrap_or(1.0);
        anyhow::ensure!(
            sample.is_finite() && sample > 0.0 && sample <= 1.0,
            "`--sample` is the share of calls to compare: above 0 and at most 1, not {sample}"
        );
        Ok(sample)
    }

    /// The first second after the `until` day, UTC.
    fn until_secs(&self) -> Result<Option<i64>> {
        self.until.as_deref().map(end_of_day).transpose()
    }

    fn check_names(&self, manifest: &Manifest) -> Result<()> {
        let known: Vec<&str> = manifest
            .exports
            .iter()
            .map(|f| f.name.as_str())
            .chain(manifest.classes.iter().map(|c| c.name.as_str()))
            .collect();
        for name in &self.side_effects {
            anyhow::ensure!(
                known.contains(&name.as_str()),
                "`--side-effects {name}`: no ported function or class is called `{name}` (ported: {})",
                known.join(", ")
            );
        }
        Ok(())
    }
}

/// The first second after the UTC day `date` (`YYYY-MM-DD`), as seconds since 1970.
fn end_of_day(date: &str) -> Result<i64> {
    let bad = || anyhow::anyhow!("`--until {date}`: write the last day to compare as YYYY-MM-DD");
    let mut parts = date.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return Err(bad());
    }
    let (y, m, d): (i64, i64, i64) = (
        y.parse().map_err(|_| bad())?,
        m.parse().map_err(|_| bad())?,
        d.parse().map_err(|_| bad())?,
    );
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days_in = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&m) || d < 1 || d > days_in[(m - 1) as usize] {
        return Err(bad());
    }
    let (y, mp) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((era * 146_097 + doe - 719_468 + 1) * 86_400)
}

const COPY_ARGS_TS: &str = r#"const types: typeof import('node:util').types = native && createRequire(import.meta.url)('node:util').types
// structuredClone turns Node Buffers into plain Uint8Arrays. Clone references to
// the Buffers along with the arguments so restoring them keeps shared views intact.
function copyArgs(args: unknown[]): unknown[] {
  const buffers: Uint8Array[] = []
  const seen = new Set<object>()
  function visit(value: unknown): void {
    if (value === null || typeof value !== 'object' || seen.has(value) || types.isProxy(value)) return
    seen.add(value)
    if (ArrayBuffer.isView(value)) {
      // Buffer.isBuffer can trigger getPrototypeOf on an inherited proxy.
      let proto = Object.getPrototypeOf(value)
      while (proto && !types.isProxy(proto)) {
        if (proto === globalThis.Buffer.prototype) {
          buffers.push(value as Uint8Array)
          break
        }
        proto = Object.getPrototypeOf(proto)
      }
    } else if (types.isMap(value)) {
      // Like structuredClone, read the entries without calling user iterators.
      Map.prototype.forEach.call(value, (item, key) => { visit(key); visit(item) })
    } else if (types.isSet(value)) {
      Set.prototype.forEach.call(value, visit)
    } else {
      // Leave getters to structuredClone so they run only once.
      for (const key of Object.keys(value)) visit(Object.getOwnPropertyDescriptor(value, key)?.value)
    }
  }
  visit(args)
  const copy = structuredClone({ args, buffers })
  for (const view of copy.buffers) Object.setPrototypeOf(view, globalThis.Buffer.prototype)
  return copy.args
}"#;

pub fn shadow(crate_dir: &Path, out: Option<&Path>) -> Result<ShadowOutcome> {
    shadow_with(crate_dir, out, &Mirror::default())
}

/// [`shadow`], mirroring calls as `mirror` says (TS/JS and Python).
pub fn shadow_with(crate_dir: &Path, out: Option<&Path>, mirror: &Mirror) -> Result<ShadowOutcome> {
    let manifest = Manifest::load(crate_dir)?;
    let crate_dir = crate_dir
        .canonical()
        .with_context(|| format!("resolving {}", crate_dir.display()))?;
    if !mirror.is_default() {
        let ts = manifest.language == crate::lang::Lang::Ts
            && manifest.kind != crate::bridge::Kind::CAbi;
        anyhow::ensure!(
            ts || manifest.language == crate::lang::Lang::Python,
            "`--sample`, `--until` and `--side-effects` are read by the TS/JS and Python shadow \
             modules only; a {} shadow compares every call",
            manifest.language.name()
        );
        mirror.sample()?;
        mirror.until_secs()?;
        mirror.check_names(&manifest)?;
    }
    if manifest.language == crate::lang::Lang::Python {
        return shadow_python(&crate_dir, &manifest, out, mirror);
    }
    if manifest.kind == crate::bridge::Kind::CAbi {
        return shadow_c(&crate_dir, &manifest, out);
    }
    if matches!(
        manifest.language,
        crate::lang::Lang::Java | crate::lang::Lang::Kotlin
    ) {
        let dir = out.map_or_else(|| crate_dir.join("java"), Path::to_path_buf);
        let port = std::fs::read_to_string(crate_dir.join("src/port.rs")).unwrap_or_default();
        let mut api = crate::codegen::parse_port(&port);
        crate::bridge::match_export_names(&manifest, &mut api);
        let files = crate::codegen_java::shadows(&manifest, &api);
        for (path, _) in &files {
            let target = dir.join(path.trim_start_matches("shadow/"));
            if target.exists() {
                bail!("{} exists; remove it first or pass --out", target.display());
            }
        }
        let mut first = None;
        for (path, text) in &files {
            let target = dir.join(path.trim_start_matches("shadow/"));
            let folder = target.parent().context("no folder")?;
            std::fs::create_dir_all(folder)
                .with_context(|| format!("creating {}", folder.display()))?;
            std::fs::write(&target, with_kill_switch(text, &manifest.crate_name))
                .with_context(|| format!("writing {}", target.display()))?;
            first.get_or_insert(target);
        }
        return Ok(ShadowOutcome {
            path: first.context("no class to shadow")?,
            exports: manifest.exports.iter().map(|f| f.name.clone()).collect(),
            notes: Vec::new(),
        });
    }
    if let Some(advice) = unsupported_shadow_advice(&crate_dir, &manifest) {
        bail!("{advice}");
    }
    if manifest.language == crate::lang::Lang::Ruby {
        let path = match out {
            Some(p) => p.to_path_buf(),
            None => crate_dir
                .join("ruby")
                .join(format!("{}_shadow.rb", manifest.lib_name())),
        };
        if path.exists() {
            bail!("{} exists; remove it first or pass --out", path.display());
        }
        let dir = path.parent().context("output path has no folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        // `build` puts the extension in `<crate>/ruby`; the shadow may be written anywhere, so say
        // where it is from the shadow's own folder (just its name when they are the same folder).
        let extension = crate_dir
            .canonical()?
            .join("ruby")
            .join(format!("{}_native", manifest.lib_name()));
        let native = relative(&dir.canonical()?, &extension);
        let native = native.strip_prefix("./").unwrap_or(&native);
        std::fs::write(
            &path,
            with_kill_switch(
                &crate::codegen_ruby::shadow(&manifest, native),
                &manifest.crate_name,
            ),
        )
        .with_context(|| format!("writing {}", path.display()))?;
        return Ok(ShadowOutcome {
            path,
            exports: manifest.exports.iter().map(|f| f.name.clone()).collect(),
            notes: Vec::new(),
        });
    }
    if manifest.language == crate::lang::Lang::Go {
        let pkg = crate::codegen_go::package_name(&manifest);
        let path = match out {
            Some(p) => p.to_path_buf(),
            None => crate_dir
                .join("go")
                .join("shadow")
                .join(format!("{pkg}.go")),
        };
        if path.exists() {
            bail!("{} exists; remove it first or pass --out", path.display());
        }
        let dir = path.parent().context("output path has no folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let original = crate::harness_go::import_path(&manifest)?;
        std::fs::write(
            &path,
            with_kill_switch(
                &crate::codegen_go::shadow(&manifest, &original),
                &manifest.crate_name,
            ),
        )
        .with_context(|| format!("writing {}", path.display()))?;
        let _ = crate::process::output(
            std::process::Command::new("gofmt").arg("-w").arg(&path),
            crate::process::QUICK,
        );
        let notes = if manifest.classes.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "Not in the shadow, because a Go shadow compares functions only: {}.",
                class_names(&manifest)
            )]
        };
        return Ok(ShadowOutcome {
            path,
            exports: manifest.exports.iter().map(|f| f.name.clone()).collect(),
            notes,
        });
    }
    let mut files: Vec<&str> = manifest
        .exports
        .iter()
        .map(|f| f.file.as_str())
        .chain(manifest.js_only.iter().map(|j| j.file.as_str()))
        .chain(manifest.classes.iter().map(|c| c.file.as_str()))
        .collect();
    files.sort_unstable();
    files.dedup();
    let stem = manifest.crate_name.trim_end_matches("-rs");
    let path = match out {
        Some(p) => p.to_path_buf(),
        None => crate_dir.join("shadow").join(format!("{stem}.shadow.ts")),
    };
    if path.exists() {
        bail!("{} exists; remove it first or pass --out", path.display());
    }
    let dir = path.parent().context("output path has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let dir = dir.canonical()?;

    let mut shadow_helper = "raShadow".to_owned();
    let exported_names = manifest
        .exports
        .iter()
        .map(|f| f.name.as_str())
        .chain(manifest.classes.iter().map(|c| c.name.as_str()))
        .chain(manifest.js_only.iter().map(|j| j.name.as_str()))
        .collect::<std::collections::HashSet<_>>();
    let mut suffix = 0;
    while exported_names.contains(shadow_helper.as_str()) {
        suffix += 1;
        shadow_helper = format!("raShadow{suffix}");
    }

    let mut default_local = "raDefault".to_owned();
    let mut default_suffix = 0;
    while exported_names.contains(default_local.as_str()) || default_local == shadow_helper {
        default_suffix += 1;
        default_local = format!("raDefault{default_suffix}");
    }
    // A wrapper in module scope can hide a global even inside the helper closure.
    // Keep the imports and the globals used by the shadow and CODEC_JS available.
    let reserved = [
        "console",
        "createRequire",
        "globalThis",
        "process",
        "structuredClone",
        "undefined",
        "Array",
        "ArrayBuffer",
        "BigInt",
        "Buffer",
        "DataView",
        "Date",
        "Error",
        "JSON",
        "Map",
        "Math",
        "Number",
        "Object",
        "Reflect",
        "RegExp",
        "Set",
        "String",
        "Uint8Array",
        "WebAssembly",
    ];
    let imports: std::collections::HashSet<_> =
        (0..files.len()).map(|i| format!("legacy{i}")).collect();
    let conflicts = |name: &str| reserved.contains(&name) || imports.contains(name);
    let mut aliases: std::collections::BTreeMap<&str, String> = Default::default();
    let mut n = 0;
    for name in manifest
        .exports
        .iter()
        .map(|f| f.name.as_str())
        .chain(manifest.js_only.iter().map(|j| j.name.as_str()))
        .chain(manifest.classes.iter().map(|c| c.name.as_str()))
    {
        let local = if name == "default" {
            default_local.clone()
        } else if crate::ts::exports::valid_module_binding(name) && !conflicts(name) {
            name.to_string()
        } else {
            n += 1;
            while exported_names.contains(format!("raExport{n}").as_str()) {
                n += 1;
            }
            format!("raExport{n}")
        };
        aliases.insert(name, local);
    }
    let export_as = |name: &str, local: &str| {
        if oxc_syntax::identifier::is_identifier_name(name) {
            format!("export {{ {local} as {name} }}\n")
        } else {
            format!("export {{ {local} as {} }}\n", serde_json::json!(name))
        }
    };

    let export_wrapper = |name: &str, local: &str| {
        let export = export_as(name, local);
        // Preserve the wrapper's inferred name without modifying forwarded values.
        if conflicts(name) {
            format!(
                "Object.defineProperty({local}, 'name', {{ value: {} }})\n{export}",
                serde_json::json!(name)
            )
        } else {
            export
        }
    };

    let mut code = String::from(
        "// Generated by rust-anything: runs the TS original and the Rust port side by side.\n\
         // RUST_ANYTHING_MODE=old: original only. shadow (default): original result, Rust compared.\n\
         // new: Rust only. Report mismatches with `onMismatch`; counts are in `shadowStats`.\n\
         /* eslint-disable */\n\
         import { createRequire } from 'node:module'\n",
    );
    let targets: Vec<_> = files
        .iter()
        .map(|file| serde_json::json!(ts_import(&dir, &manifest.root.join(file))))
        .collect();
    for (i, target) in targets.iter().enumerate() {
        code.push_str(&format!("import * as legacy{i} from {target}\n"));
    }
    code.push_str(&format!(
        "\ntype Mode = 'old' | 'shadow' | 'new'\n\
         export interface Mismatch {{ fn: string, args: unknown[], expected: unknown, actual: unknown }}\n\
         // The helpers live in one object, so an export named `enc`, `same`, `check`... cannot clash\n\
         // with them (each export is declared at the top level under its own name).\n\
         const {shadow_helper} = (() => {{\n\
         const mode: Mode = ((globalThis as any).process?.env?.RUST_ANYTHING_MODE ?? 'shadow') as Mode\n\
         let native: any = null\n\
         if (mode !== 'old') {{\n\
         \x20 try {{\n\
         \x20   native = createRequire(import.meta.url)({native})\n\
         \x20 }}\n\
         \x20 catch (error) {{\n\
         \x20   if (mode === 'new') throw error\n\
         \x20   console.warn('[rust-anything] Rust module not loaded, running the original only:', (error as Error).message)\n\
         \x20 }}\n\
         }}\n\
         const shadowStats: {{ calls: number, mismatches: number, alreadyRust?: number }} = {{ calls: 0, mismatches: 0 }}\n\
         const alreadyRust = new Set<string>()\n\
         function sameFunction(name: string, legacy: unknown): boolean {{\n\
         \x20 if (legacy !== native[name] && !Object.values(native).includes(legacy)) return false\n\
         \x20 shadowStats.alreadyRust = (shadowStats.alreadyRust ?? 0) + 1\n\
         \x20 if (!alreadyRust.has(name)) {{\n\
         \x20   alreadyRust.add(name)\n\
         \x20   console.warn(`[rust-anything] not comparing ${{name}}: ${{{crate_name}}} is switched on, so the original's file already runs the Rust port. Run \\`rust-anything disable\\` on that crate to compare again.`)\n\
         \x20 }}\n\
         \x20 return true\n\
         }}\n\
         // Which calls are compared: a share of them (`--sample`), until a day (`--until`), never the\n\
         // exports with side effects (`--side-effects`), which the original runs alone.\n\
         const mirror = {{ sample: {sample}, until: {until} as number | null, sideEffects: new Set<string>({side_effects}) }}\n\
         function live(): boolean {{\n\
         \x20 return mirror.until === null || Date.now() < mirror.until\n\
         }}\n\
         function compares(name: string): boolean {{\n\
         \x20 if (mode === 'old' || !native || mirror.sideEffects.has(name) || !live()) return false\n\
         \x20 return mirror.sample >= 1 || Math.random() < mirror.sample\n\
         }}\n\
         // {journal_env} names a file each mismatching call is appended to, in `record --inputs`\n\
         // format: `rust-anything fuzz --journal` turns the ones that reproduce into cases.\n\
         // Only function calls are journaled; a class method or constructor mismatch is reported only.\n\
         const journalPath: string = (globalThis as any).process?.env?.{journal_env} ?? ''\n\
         function journal(name: string, input: unknown, m: Mismatch): void {{\n\
         \x20 if (!journalPath || name.includes('.') || name.includes(' ')) return\n\
         \x20 try {{\n\
         \x20   createRequire(import.meta.url)('node:fs').appendFileSync(journalPath, JSON.stringify({{ fn: name, args: input, expected: m.expected, actual: m.actual, at: new Date().toISOString() }}) + '\\n')\n\
         \x20 }}\n\
         \x20 catch {{}}\n\
         }}\n\
         let report = (m: Mismatch): void => {{\n\
         \x20 if (shadowStats.mismatches <= 10) console.warn('[rust-anything] mismatch in', m.fn, JSON.stringify(encoded(m.args)), 'expected', JSON.stringify(m.expected), 'got', JSON.stringify(m.actual))\n\
         }}\n\
         function onMismatch(handler: (m: Mismatch) => void): void {{\n\
         \x20 report = handler\n\
         }}\n\
         {codec}\n\
         let unencodable = 0\n\
         function encoded(v: unknown): unknown {{\n\
         \x20 try {{\n\
         \x20   return enc(v)\n\
         \x20 }}\n\
         \x20 catch {{\n\
         \x20   return {{ $unencodable: (v as any)?.constructor?.name ?? typeof v, seq: ++unencodable }}\n\
         \x20 }}\n\
         }}\n\
         // The comparison `diff` and `gate` make, with the settings saved by `record`: floats within\n\
         // `floatTolerance`, keys in any order with `sortKeys`, and an error agreeing by its class (a\n\
         // plain `Error` for a class of the original's own, or the built-in class that one extends),\n\
         // its message compared too with `compareMessages`. A Rust panic never agrees.\n\
         const floatTolerance: number | null = {float_tolerance}\n\
         const sortKeys: boolean = {sort_keys}\n\
         const compareMessages: boolean = {compare_messages}\n\
         const BUILT_IN_ERRORS = ['Error', 'TypeError', 'RangeError', 'SyntaxError', 'ReferenceError', 'URIError', 'EvalError', 'AggregateError']\n\
         function errorTypeOk(want: string, got: string, base?: string): boolean {{\n\
         \x20 return BUILT_IN_ERRORS.includes(want) ? got === want : got === 'Error' || got === want || (base !== undefined && got === base)\n\
         }}\n\
         function close(e: any, a: any): boolean {{\n\
         \x20 if (typeof e === 'number' && typeof a === 'number') return e === a || (!(Number.isInteger(e) && Number.isInteger(a)) && Math.abs(e - a) <= floatTolerance! * Math.max(Math.abs(e), Math.abs(a), 1))\n\
         \x20 if (Array.isArray(e) || Array.isArray(a)) return Array.isArray(e) && Array.isArray(a) && e.length === a.length && e.every((x, i) => close(x, a[i]))\n\
         \x20 if (e === null || a === null || typeof e !== 'object' || typeof a !== 'object') return e === a\n\
         \x20 const ek = Object.keys(e), ak = Object.keys(a)\n\
         \x20 return ek.length === ak.length && (sortKeys || ek.every((k, i) => k === ak[i])) && ek.every(k => Object.hasOwn(a, k) && close(e[k], a[k]))\n\
         }}\n\
         function agrees(want: any, actual: any): boolean {{\n\
         \x20 const {{ error: wantError, error_type: wantType, error_base: wantBase, ...wantRest }} = want\n\
         \x20 const {{ error: gotError, error_type: gotType, ...gotRest }} = actual\n\
         \x20 if ('error' in want || 'error' in actual) {{\n\
         \x20   if (!('error' in want && 'error' in actual) || gotError.startsWith('Rust panic:') || !errorTypeOk(wantType, gotType, wantBase)) return false\n\
         \x20   if (compareMessages && gotError !== wantError) return false\n\
         \x20 }}\n\
         \x20 return floatTolerance === null ? same(wantRest, gotRest, sortKeys) : close(wantRest, gotRest)\n\
         }}\n\
         function compare(name: string, args: unknown[], want: unknown, actual: unknown, input?: unknown): void {{\n\
         \x20 if (!agrees(want, actual)) {{\n\
         \x20   shadowStats.mismatches++\n\
         \x20   const m = {{ fn: name, args, expected: want, actual }}\n\
         \x20   journal(name, input ?? encoded(args), m)\n\
         \x20   report(m)\n\
         \x20 }}\n\
         }}\n\
         // A synchronous result can have a throwing, non-enumerable then getter.\n\
         function isThenable(value: unknown): value is PromiseLike<unknown> {{\n\
         \x20 try {{ return typeof (value as any)?.then === 'function' }}\n\
         \x20 catch {{ return false }}\n\
         }}\n\
         function check(name: string, args: unknown[], want: unknown, run: () => unknown): void {{\n\
         \x20 shadowStats.calls++\n\
         \x20 let result: unknown\n\
         \x20 try {{\n\
         \x20   result = run()\n\
         \x20 }}\n\
         \x20 catch (error) {{\n\
         \x20   return compare(name, args, want, portThrown(error))\n\
         \x20 }}\n\
         \x20 // An async port: compare when it settles; callers never wait for Rust.\n\
         \x20 if (isThenable(result)) {{\n\
         \x20   result.then(\n\
         \x20     value => compare(name, args, want, {{ ok: encoded(value) }}),\n\
         \x20     error => compare(name, args, want, portThrown(error)),\n\
         \x20   )\n\
         \x20   return\n\
         \x20 }}\n\
         \x20 compare(name, args, want, {{ ok: encoded(result) }})\n\
         }}\n\
         // A method can return a promise without being declared async. Start both calls in\n\
         // invocation order and compare the settled results without replacing the caller's promise.\n\
         function checkMethod(name: string, args: unknown[], expected: unknown, run: () => unknown): void {{\n\
         \x20 // Observing a lazy thenable can start work that only the caller should trigger.\n\
         \x20 if (!types.isPromise(expected)) {{\n\
         \x20   return check(name, args, {{ ok: encoded(expected) }}, run)\n\
         \x20 }}\n\
         \x20 shadowStats.calls++\n\
         \x20 const ok = (value: unknown) => ({{ ok: encoded(value) }})\n\
         \x20 // Either side can settle first. Neither observer has a caller to handle a rejection.\n\
         \x20 const pair: {{ want?: unknown, actual?: unknown }} = {{}}\n\
         \x20 const settle = (side: 'want' | 'actual', encode: (v: unknown) => unknown) => (value: unknown): void => {{\n\
         \x20   try {{ pair[side] = encode(value) }}\n\
         \x20   catch {{ pair[side] = {{ $unencodable: 'method result', seq: ++unencodable }} }}\n\
         \x20   if (pair.want === undefined || pair.actual === undefined) return\n\
         \x20   // A throwing mismatch reporter must not reject the observer either.\n\
         \x20   try {{ compare(name, args, pair.want, pair.actual) }}\n\
         \x20   catch {{}}\n\
         \x20 }}\n\
         \x20 const got = settle('actual', ok)\n\
         \x20 const failed = settle('actual', portThrown)\n\
         \x20 try {{\n\
         \x20   const value = run()\n\
         \x20   if (types.isPromise(value)) globalThis.Promise.prototype.then.call(value, got, failed)\n\
         \x20   else if (isThenable(value)) globalThis.Promise.resolve(value).then(got, failed)\n\
         \x20   else got(value)\n\
         \x20 }}\n\
         \x20 catch (error) {{\n\
         \x20   failed(error)\n\
         \x20 }}\n\
         \x20 // A subclass can start work in its own then. Observe the promise directly.\n\
         \x20 try {{\n\
         \x20   globalThis.Promise.prototype.then.call(expected, settle('want', ok), settle('want', thrown))\n\
         \x20 }}\n\
         \x20 catch {{\n\
         \x20   // Even the built-in then can throw while reading the constructor or Symbol.species.\n\
         \x20 }}\n\
         }}\n\
         // What the original threw: its message, its class and the built-in class that one extends.\n\
         function thrown(error: unknown): {{ error: string, error_type: string, error_base?: string }} {{\n\
         \x20 const type = errorType(error)\n\
         \x20 const base = error instanceof Error && !BUILT_IN_ERRORS.includes(type) ? errorBase(error) : undefined\n\
         \x20 return {{ error: thrownText(error), error_type: type, ...(base ? {{ error_base: base }} : {{}}) }}\n\
         }}\n\
         function errorType(error: unknown): string {{\n\
         \x20 if (!(error instanceof Error)) return 'Error'\n\
         \x20 const name = error.constructor?.name\n\
         \x20 return name && name !== 'Error' ? name : (typeof error.name === 'string' && error.name ? error.name : 'Error')\n\
         }}\n\
         function errorBase(error: Error): string | undefined {{\n\
         \x20 for (let p = Object.getPrototypeOf(error); p; p = Object.getPrototypeOf(p)) {{\n\
         \x20   const name = BUILT_IN_ERRORS.find(n => (globalThis as any)[n]?.prototype === p)\n\
         \x20   if (name) return name === 'Error' ? undefined : name\n\
         \x20 }}\n\
         \x20 return undefined\n\
         }}\n\
         // What the port threw, as `diff` reads it: a panic says so in its message.\n\
         function portThrown(error: unknown): {{ error: string, error_type: string }} {{\n\
         \x20 const text = thrownText(error)\n\
         \x20 const panic = (error as any)?.code === 'RUST_PANIC' || (typeof WebAssembly !== 'undefined' && error instanceof WebAssembly.RuntimeError) || text.startsWith('Rust panic:')\n\
         \x20 return {{ error: panic && !text.startsWith('Rust panic:') ? `Rust panic: ${{text}}` : text, error_type: error instanceof Error && error.name ? error.name : 'Error' }}\n\
         }}\n\
         // What a throw says, compared as a port can say it: a Rust String has no lone surrogate, so\n\
         // each one in the original's message reads as U+FFFD, as recordings keep it.\n\
         function thrownText(error: unknown): string {{\n\
         \x20 const text = String((error as Error)?.message ?? error)\n\
         \x20 let out = ''\n\
         \x20 for (let i = 0; i < text.length; i++) {{\n\
         \x20   const unit = text.charCodeAt(i)\n\
         \x20   if (unit >= 0xd800 && unit <= 0xdbff && (text.charCodeAt(i + 1) & 0xfc00) === 0xdc00) {{\n\
         \x20     out += text.slice(i, i + 2)\n\
         \x20     i++\n\
         \x20   }}\n\
         \x20   else out += unit >= 0xd800 && unit <= 0xdfff ? '\\ufffd' : text[i]\n\
         \x20 }}\n\
         \x20 return out\n\
         }}\n\
         /** What a call changed and printed, for the exports whose port changes arguments or prints. */\n\
         const effectful = new Set<string>({effectful})\n\
         function ran(run: () => unknown, passThrough: boolean): {{ value?: unknown, error?: unknown, threw: boolean, text: string }} {{\n\
         \x20 const stream = process.stdout\n\
         \x20 const original = stream.write\n\
         \x20 let text = ''\n\
         \x20 let decoder: InstanceType<typeof globalThis.TextDecoder> | undefined\n\
         \x20 const printed = () => text + (decoder?.decode() ?? '')\n\
         \x20 stream.write = function (chunk: any, ...rest: any[]): boolean {{\n\
         \x20   const explicit = typeof rest[0] === 'string' ? rest[0] : ''\n\
         \x20   // Validate before capture, including binary writes that Node would reject.\n\
         \x20   if (explicit && explicit !== 'buffer' && !globalThis.Buffer.isEncoding(explicit)) {{\n\
         \x20     globalThis.Buffer.from('', explicit as BufferEncoding)\n\
         \x20   }}\n\
         \x20   decoder ??= new globalThis.TextDecoder('utf-8', {{ ignoreBOM: true }})\n\
         \x20   // setDefaultEncoding can change between writes. Node has no public getter.\n\
         \x20   const bytes = typeof chunk === 'string'\n\
         \x20     ? globalThis.Buffer.from(chunk, explicit || (stream as any)._writableState?.defaultEncoding || 'utf8') : chunk\n\
         \x20   text += decoder.decode(bytes, {{ stream: true }})\n\
         \x20   return passThrough ? original.call(stream, chunk, ...rest) : true\n\
         \x20 }} as any\n\
         \x20 try {{\n\
         \x20   return {{ value: run(), threw: false, text: printed() }}\n\
         \x20 }}\n\
         \x20 catch (error) {{\n\
         \x20   return {{ error, threw: true, text: printed() }}\n\
         \x20 }}\n\
         \x20 finally {{\n\
         \x20   stream.write = original\n\
         \x20 }}\n\
         }}\n\
         {COPY_ARGS_TS}\n\
         // The original runs on the caller's arguments and prints as usual; Rust runs on copies taken\n\
         // before, with its output held back, and both are compared on result, arguments after the\n\
         // call and what was printed.\n\
         function callEffectful(name: string, legacy: any, args: unknown[]): any {{\n\
         \x20 let theirs: unknown[] | null = null\n\
         \x20 try {{ theirs = copyArgs(args) }} catch {{ theirs = null }}\n\
         \x20 const first = ran(() => legacy(...args), true)\n\
         \x20 if (theirs && !(first.value && typeof (first.value as any).then === 'function')) {{\n\
         \x20   shadowStats.calls++\n\
         \x20   const input = journalPath ? encoded(theirs) : undefined\n\
         \x20   const second = ran(() => native[name](...theirs!), false)\n\
         \x20   const view = (r: typeof first, after: unknown[], error: (e: unknown) => unknown): unknown => ({{ ...(r.threw ? error(r.error) as object : {{ ok: encoded(r.value) }}), args_after: encoded(after), stdout: r.text }})\n\
         \x20   compare(name, args, view(first, args, thrown), view(second, theirs, portThrown), input)\n\
         \x20 }}\n\
         \x20 if (first.threw) throw first.error\n\
         \x20 return first.value\n\
         }}\n\
         function call(name: string, legacy: any, args: unknown[]): any {{\n\
         \x20 if (mode === 'old' || !native) return legacy(...args)\n\
         \x20 if (mode === 'new') return native[name](...args)\n\
         \x20 if (sameFunction(name, legacy) || !compares(name)) return legacy(...args)\n\
         \x20 if (effectful.has(name)) return callEffectful(name, legacy, args)\n\
         \x20 // The original's result is always what callers get; it runs first and may throw, and then\n\
         \x20 // Rust has to fail the same way (the message is compared), which is where a port that\n\
         \x20 // validates differently shows.\n\
         \x20 let expected: unknown\n\
         \x20 try {{\n\
         \x20   expected = legacy(...args)\n\
         \x20 }} catch (error) {{\n\
         \x20   check(name, args, thrown(error), () => native[name](...args))\n\
         \x20   throw error\n\
         \x20 }}\n\
         \x20 if (expected && typeof (expected as any).then === 'function') {{\n\
         \x20   return (expected as Promise<unknown>).then((value) => {{\n\
         \x20     check(name, args, {{ ok: encoded(value) }}, () => native[name](...args))\n\
         \x20     return value\n\
         \x20   }}, (error) => {{\n\
         \x20     check(name, args, thrown(error), () => native[name](...args))\n\
         \x20     throw error\n\
         \x20   }})\n\
         \x20 }}\n\
         \x20 check(name, args, {{ ok: encoded(expected) }}, () => native[name](...args))\n\
         \x20 return expected\n\
         }}\n\
         function exported(module: any, name: string): any {{\n\
         \x20 const whole = module.default\n\
         \x20 return name === 'default' && whole !== null && typeof whole === 'object' ? whole.default : module[name] ?? whole?.[name]\n\
         }}\n\
         return {{ exported, mode, native, shadowStats, onMismatch, report: (m: Mismatch): void => report(m), checkMethod, thrown, check, call, compares, live }}\n\
         }})()\n\
         export const shadowStats = {shadow_helper}.shadowStats\n\
         /** Replace the default reporter (console.warn for the first 10 mismatches). */\n\
         export function onMismatch(handler: (m: Mismatch) => void): void {{\n\
         \x20 {shadow_helper}.onMismatch(handler)\n\
         }}\n",
        native = serde_json::to_string(&ts_module_path(&dir, &crate_dir.join("index.cjs")))?,
        crate_name = serde_json::to_string(&manifest.crate_name)?,
        effectful = serde_json::to_string(
            &manifest
                .exports
                .iter()
                .filter(|f| !f.mutates.is_empty() || f.prints)
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
        )?,
        sample = mirror.sample()?,
        until = mirror
            .until_secs()?
            .map_or_else(|| "null".to_string(), |s| (s * 1000).to_string()),
        side_effects = serde_json::to_string(&mirror.side_effects)?,
        journal_env = JOURNAL_ENV,
        float_tolerance = manifest
            .float_tolerance
            .map_or_else(|| "null".to_string(), |t| format!("{t:?}")),
        sort_keys = manifest.ignore_key_order,
        compare_messages = manifest.messages,
        codec = CODEC_JS.trim().replace("const enc = (v, stack = [])", "const enc = (v: any, stack: any[] = []): any")
            .replace("const dec = (v)", "const dec = (v: any): any")
            .replace("const canon = (v, sort)", "const canon = (v: any, sort: boolean): any")
            .replace("const same = (a, b, sort = false)", "const same = (a: unknown, b: unknown, sort = false): boolean"),
        shadow_helper = shadow_helper,
    ));
    let commonjs: std::collections::HashSet<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            std::fs::read_to_string(manifest.root.join(file))
                .is_ok_and(|text| crate::ts::exports::is_commonjs(file, &text))
        })
        .map(|(i, _)| i)
        .collect();
    for f in &manifest.exports {
        let i = files.iter().position(|file| *file == f.file).unwrap_or(0);
        // `default` is not a binding name: the wrapper gets a local name and is exported as it.
        let local = aliases[f.name.as_str()].as_str();
        let (kind, original) = if commonjs.contains(&i) {
            (
                "any".to_string(),
                format!("{shadow_helper}.exported(legacy{i}, '{}')", f.name),
            )
        } else {
            let direct = format!("legacy{i}.{}", f.name);
            (format!("typeof {direct}"), direct)
        };
        code.push_str(&format!(
            "\n{export}const {local}: {kind} = ((...args: unknown[]) => {shadow_helper}.call('{name}', {original}, args)) as any\n",
            export = if local == f.name { "export " } else { "" },
            name = f.name,
        ));
        if local != f.name {
            code.push_str(&export_wrapper(&f.name, local));
        }
    }
    for c in &manifest.classes {
        let i = files.iter().position(|file| *file == c.file).unwrap_or(0);
        let local = aliases[c.name.as_str()].as_str();
        let methods: String = c
            .methods
            .iter()
            .map(|m| format!("  {name}(...args: any[]): any {{\n    return this.#call('{name}', args)\n  }}\n", name = m.name))
            .collect();
        code.push_str(&format!(
            "\n/** `{name}`: a TS instance and a Rust instance side by side; callers get the TS results. */\n\
             {export}class {local} {{\n\
             \x20 #legacy: any = null\n\
             \x20 #native: any = null\n\
             \x20 constructor(...args: any[]) {{\n\
             \x20   if ({shadow_helper}.mode === 'new' && {shadow_helper}.native) {{\n\
             \x20     this.#native = new {shadow_helper}.native.{name}(...args)\n\
             \x20     return\n\
             \x20   }}\n\
             \x20   try {{\n\
             \x20     this.#legacy = new (legacy{i} as any).{name}(...args)\n\
             \x20   }} catch (error) {{\n\
             \x20     try {{\n\
             \x20       if ({shadow_helper}.compares('{name}')) {{\n\
             \x20         {shadow_helper}.check('{name} constructor', args, {shadow_helper}.thrown(error), () => {{\n\
             \x20           new {shadow_helper}.native.{name}(...args)\n\
             \x20           return true\n\
             \x20         }})\n\
             \x20       }}\n\
             \x20     }} finally {{\n\
             \x20       // Even a failure describing or reporting the error must leave the original intact.\n\
             \x20       throw error\n\
             \x20     }}\n\
             \x20   }}\n\
             \x20   if (!{shadow_helper}.compares('{name}')) return\n\
             \x20   try {{\n\
             \x20     this.#native = new {shadow_helper}.native.{name}(...args)\n\
             \x20   }}\n\
             \x20   catch (error) {{\n\
             \x20     shadowStats.mismatches++\n\
             \x20     {shadow_helper}.report({{ fn: '{name} constructor', args, expected: {{ ok: true }}, actual: {{ error: String((error as Error)?.message ?? error) }} }})\n\
             \x20   }}\n\
             \x20 }}\n\
             {methods}             \x20 #call(method: string, args: unknown[]): any {{\n\
             \x20   if (!this.#legacy) return this.#native[method](...args)\n\
             \x20   if (!this.#native || !{shadow_helper}.live()) return this.#legacy[method](...args)\n\
             \x20   let expected: unknown\n\
             \x20   try {{\n\
             \x20     expected = this.#legacy[method](...args)\n\
             \x20   }} catch (error) {{\n\
             \x20     {shadow_helper}.check(`{name}.${{method}}`, args, {shadow_helper}.thrown(error), () => this.#native[method](...args))\n\
             \x20     throw error\n\
             \x20   }}\n\
             \x20   {shadow_helper}.checkMethod(`{name}.${{method}}`, args, expected, () => this.#native[method](...args))\n\
             \x20   return expected\n\
             \x20 }}\n\
             }}\n",
            name = c.name,
            export = if local == c.name { "export " } else { "" },
            shadow_helper = shadow_helper
        ));
        if local != c.name {
            code.push_str(&export_wrapper(&c.name, local));
        }
    }
    let defaults: Vec<&&str> = files
        .iter()
        .filter(|file| {
            manifest
                .js_only
                .iter()
                .any(|j| j.name == "default" && j.file == **file)
                || has_default_export(&manifest.root.join(file))
        })
        .collect();
    let own_default = defaults.len() != 1 || manifest.exports.iter().any(|f| f.name == "default");
    let in_commonjs = |j: &crate::bridge::JsOnly| {
        files
            .iter()
            .position(|file| *file == j.file)
            .is_some_and(|i| commonjs.contains(&i))
    };
    let default_written = !own_default
        && manifest
            .js_only
            .iter()
            .any(|j| j.name == "default" && in_commonjs(j));
    for j in manifest
        .js_only
        .iter()
        .filter(|j| j.name != "default" || default_written)
    {
        // A quoted alias or keyword can be an export name without being a legal local
        // binding. The `export *` below already forwards it from the original.
        if !crate::ts::exports::valid_module_binding(&j.name) && !in_commonjs(j) {
            continue;
        }
        let i = files.iter().position(|file| *file == j.file).unwrap_or(0);
        let original = if j.name == "default" {
            format!("{shadow_helper}.exported(legacy{i}, 'default') ?? (legacy{i} as any).default")
        } else if commonjs.contains(&i) {
            format!(
                "{shadow_helper}.exported(legacy{i}, {})",
                serde_json::json!(j.name)
            )
        } else if oxc_syntax::identifier::is_identifier_name(&j.name) {
            format!("legacy{i}.{}", j.name)
        } else {
            format!("legacy{i}[{}]", serde_json::json!(j.name))
        };
        let local = aliases[j.name.as_str()].as_str();
        code.push_str(&format!(
            "\n/** Stays in TS ({}). */\n{}const {local} = {original}\n",
            j.reason.replace("*/", "* /"),
            if local == j.name { "export " } else { "" },
        ));
        if local != j.name {
            code.push_str(&export_as(&j.name, local));
        }
    }
    for whole in manifest.exports.iter().filter(|f| f.whole_module) {
        let i = files
            .iter()
            .position(|file| *file == whole.file)
            .unwrap_or(0);
        let ported: Vec<String> = manifest
            .exports
            .iter()
            .filter(|f| !f.whole_module && f.file == whole.file)
            .map(|f| match aliases[f.name.as_str()].as_str() {
                local if local == f.name => f.name.clone(),
                local => format!("{}: {local}", f.name),
            })
            .collect();
        code.push_str(&format!(
            "\n{{\n  const own: any = {{ ...(legacy{i} as any).default, {} }}\n  \
             for (const key of Reflect.ownKeys(own)) \
             Object.defineProperty({default_local}, key, {{ value: own[key], writable: true, enumerable: true, configurable: true }})\n}}\n",
            ported.join(", ")
        ));
    }
    for (file, target) in files.iter().zip(&targets) {
        code.push_str(&format!("\nexport * from {target}\n"));
        if !own_default && !default_written && defaults[0] == file {
            code.push_str(&format!("export {{ default }} from {target}\n"));
        }
    }
    std::fs::write(&path, with_kill_switch(&code, &manifest.crate_name))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(ShadowOutcome {
        path,
        exports: manifest
            .exports
            .iter()
            .map(|f| f.name.clone())
            .chain(manifest.classes.iter().map(|c| format!("class {}", c.name)))
            .collect(),
        notes: switched_on(&crate_dir, &manifest),
    })
}

/// Makes the shadow honor the unit's kill switch, `RUST_ANYTHING_UNIT_<NAME>=original`, before
/// `RUST_ANYTHING_MODE`: the original package can send one unit back on its own.
/// What a refusal adds when the wrapper it points to leaves out functions that stay in the
/// original file (issue #1198); empty when none stay.
fn kept_first(manifest: &Manifest) -> String {
    crate::bridge::kept_cut_over(&manifest.js_only, manifest.language.name(), None)
        .map(|note| format!("; {note}"))
        .unwrap_or_default()
}

fn has_default_export(path: &std::path::Path) -> bool {
    let Ok(src) = std::fs::read_to_string(path) else {
        return false;
    };
    // Ask the parser: only a real default export (or a value specifier renamed to
    // `default`) counts. Text in comments, strings, regex literals and type-only
    // exports does not, and a literal may be written without a space or across lines.
    let source_type =
        oxc_span::SourceType::from_path(path).unwrap_or_else(|_| oxc_span::SourceType::ts());
    let allocator = oxc_allocator::Allocator::default();
    let ret = oxc_parser::Parser::new(&allocator, &src, source_type).parse();
    if !ret.fatal_error && !ret.diagnostics.has_errors() {
        let exports_default =
            |export_kind: &oxc_ast::ast::ImportOrExportKind,
             specifiers: &[oxc_ast::ast::ExportSpecifier]| {
                !export_kind.is_type()
                    && specifiers
                        .iter()
                        .any(|s| !s.export_kind.is_type() && s.exported.name() == "default")
            };
        return ret.program.body.iter().any(|statement| match statement {
            // `export default interface Foo {}` is erased before Node runs the module, so it
            // is not a runtime default a caller could import.
            oxc_ast::ast::Statement::ExportDefaultDeclaration(export) => !matches!(
                export.declaration,
                oxc_ast::ast::ExportDefaultDeclarationKind::TSInterfaceDeclaration(_)
            ),
            oxc_ast::ast::Statement::ExportNamedDeclaration(export) => {
                exports_default(&export.export_kind, &export.specifiers)
            }
            // `export { value as default } from './values.ts'` supplies the default through
            // the re-export, which lives in its own statement kind.
            oxc_ast::ast::Statement::ExportFromDeclaration(export) => {
                exports_default(&export.export_kind, &export.specifiers)
            }
            // `export * as default from './values.ts'` is a renamed export-all, which is
            // the statement kind that supplies the default.
            oxc_ast::ast::Statement::ExportAllDeclaration(export)
                if !export.export_kind.is_type() =>
            {
                export
                    .exported
                    .as_ref()
                    .is_some_and(|name| name.name() == "default")
            }
            _ => false,
        });
    }
    // A file the parser rejects keeps a text scan, so an unusual module still gets
    // its default re-export.
    let code = mask_comments_and_strings(&src);
    code.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("export default ")
            || trimmed.starts_with("export default{")
            || trimmed.starts_with("export default(")
            || (trimmed.starts_with("export {") && trimmed.contains("as default"))
    })
}

/// Replaces comments and string or template literal contents with spaces, keeping line breaks,
/// so declaration scans do not mistake commented-out or quoted text for real code.
fn mask_comments_and_strings(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            out.push_str("  ");
            chars.next();
            for d in chars.by_ref() {
                if d == '\n' {
                    out.push('\n');
                    break;
                }
                out.push(' ');
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            out.push_str("  ");
            chars.next();
            let mut previous = '\0';
            for d in chars.by_ref() {
                out.push(if d == '\n' { '\n' } else { ' ' });
                if previous == '*' && d == '/' {
                    break;
                }
                previous = d;
            }
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            let quote = c;
            out.push(' ');
            let mut escaped = false;
            for d in chars.by_ref() {
                out.push(if d == '\n' { '\n' } else { ' ' });
                if escaped {
                    escaped = false;
                } else if d == '\\' {
                    escaped = true;
                } else if d == quote {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn with_kill_switch(text: &str, crate_name: &str) -> String {
    let switch = crate::front_door::kill_switch(crate_name);
    text.replacen(
        "((globalThis as any).process?.env?.RUST_ANYTHING_MODE ?? 'shadow')",
        &format!(
            "((globalThis as any).process?.env?.{switch} === 'original' ? 'old' : ((globalThis as any).process?.env?.RUST_ANYTHING_MODE ?? 'shadow'))"
        ),
        1,
    )
    .replacen(
        "_MODE = os.environ.get(\"RUST_ANYTHING_MODE\", \"shadow\")",
        &format!(
            "_MODE = \"old\" if os.environ.get(\"{switch}\") == \"original\" else os.environ.get(\"RUST_ANYTHING_MODE\", \"shadow\")"
        ),
        1,
    )
    .replacen(
        "MODE = ENV.fetch(\"RUST_ANYTHING_MODE\", \"shadow\")",
        &format!(
            "MODE = ENV[\"{switch}\"] == \"original\" ? \"old\" : ENV.fetch(\"RUST_ANYTHING_MODE\", \"shadow\")"
        ),
        1,
    )
    .replacen(
        "var mode = func() string {\n",
        &format!(
            "var mode = func() string {{\n\tif os.Getenv(\"{switch}\") == \"original\" {{\n\t\treturn \"old\"\n\t}}\n"
        ),
        1,
    )
    .replace(
        "System.getProperty(\"rust-anything.mode\", \"shadow\")",
        &format!(
            "(\"original\".equals(System.getenv(\"{switch}\")) ? \"old\" : System.getProperty(\"rust-anything.mode\", \"shadow\"))"
        ),
    )
}

/// Keep the shadow relocatable unless the modules are on different drives or shares.
fn ts_module_path(from: &Path, to: &Path) -> String {
    if let (Some(Component::Prefix(a)), Some(Component::Prefix(b))) =
        (from.components().next(), to.components().next())
        && a != b
    {
        return to.to_string_lossy().into_owned();
    }
    relative(from, to)
}

/// Node resolves ES imports as URLs. The native createRequire call takes a filesystem path.
fn ts_import(from: &Path, to: &Path) -> String {
    let path = ts_module_path(from, to);
    if Path::new(&path).is_absolute() {
        return crate::app::node_file_url(&path);
    }
    // Leave Unicode intact for TypeScript's filesystem-based module resolution.
    path.replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F")
        .replace('\t', "%09")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

/// An ES import specifier for `to`, relative to the folder `from`.
pub(crate) fn relative(from: &Path, to: &Path) -> String {
    let from: Vec<Component> = from.components().collect();
    let to_parts: Vec<Component> = to.components().collect();
    let common = from
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<String> =
        std::iter::repeat_n("..".to_string(), from.len() - common).collect();
    parts.extend(
        to_parts[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    let joined = parts.join("/");
    if joined.starts_with("..") {
        joined
    } else {
        format!("./{joined}")
    }
}

/// The Python shadow module: same functions and classes, original first, Rust compared.
fn shadow_python(
    crate_dir: &Path,
    manifest: &Manifest,
    out: Option<&Path>,
    mirror: &Mirror,
) -> Result<ShadowOutcome> {
    let stem = manifest
        .crate_name
        .trim_end_matches("-rs")
        .replace('-', "_");
    let path = match out {
        Some(p) => p.to_path_buf(),
        None => crate_dir.join("shadow").join(format!("{stem}_shadow.py")),
    };
    if path.exists() {
        bail!("{} exists; remove it first or pass --out", path.display());
    }
    let dir = path.parent().context("output path has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut files: Vec<&str> = manifest
        .exports
        .iter()
        .map(|f| f.file.as_str())
        .chain(manifest.classes.iter().map(|c| c.file.as_str()))
        .chain(manifest.js_only.iter().map(|j| j.file.as_str()))
        .collect();
    files.sort_unstable();
    files.dedup();
    let module_of = |file: &str| files.iter().position(|f| *f == file).unwrap_or(0);
    let sources = format!(
        "[{}]",
        files
            .iter()
            .map(|f| format!("{:?}", manifest.root.join(f).to_string_lossy()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    // The exports whose port changes arguments or prints: run on copies, compared on all three.
    let effectful_names = format!(
        "{{{}}}",
        manifest
            .exports
            .iter()
            .filter(|f| !f.mutates.is_empty() || f.prints)
            .map(|f| format!("{:?}", f.name))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut code = format!(
        "\"\"\"Generated by rust-anything: runs the Python original and the Rust port side by side.\n\n\
         RUST_ANYTHING_MODE=old: original only. shadow (default): original result, Rust compared.\n\
         new: Rust only. Report mismatches with `on_mismatch`; counts are in `stats`.\n\"\"\"\n\
         import contextlib\nimport copy\nimport importlib\nimport io\nimport os\nimport random\nimport sys\nimport threading\nimport time\n\n\
         _MODE = os.environ.get(\"RUST_ANYTHING_MODE\", \"shadow\")\n\
         _SOURCES = {sources}\n\
         _PACKAGE_DIR = {package_dir:?}\n{driver_helpers}\n\
         _legacy = [load(p) for p in _SOURCES]\n\
         _native = None\n\
         if _MODE != \"old\":\n    try:\n        sys.path.insert(0, _PACKAGE_DIR)\n        _native = importlib.import_module({lib:?})\n\
         \x20   except ImportError as error:\n        if _MODE == \"new\":\n            raise\n\
         \x20       print(\"[rust-anything] Rust module not loaded, running the original only:\", error, file=sys.stderr)\n\n\
         stats = {{\"calls\": 0, \"mismatches\": 0}}\n\n\n\
         def _default_report(m):\n    if stats[\"mismatches\"] <= 10:\n        print(\"[rust-anything] mismatch in\", m[\"fn\"], m, file=sys.stderr)\n\n\n\
         _report = _default_report\n\n\n\
         def on_mismatch(handler):\n    \"\"\"Replace the default reporter (stderr for the first 10 mismatches).\"\"\"\n    global _report\n    _report = handler\n\n\n\
         def _snapshot(kwargs):\n    \"\"\"The keyword arguments as they are before the call, detached from what the call may change.\n\n    The shadow must never fail the caller's call: a value that cannot be encoded (an iterator that\n    raises, a structure too deep) is named by its type instead.\n    \"\"\"\n    if not kwargs:\n        return None\n    return {{key: _encoded(value, True) for key, value in kwargs.items()}}\n\n\n\
         def _encoded(value, values=False, enc=_driver_enc):\n    try:\n        return enc(value, values=values)\n    except (KeyboardInterrupt, SystemExit):\n        raise\n    except BaseException:  # noqa: BLE001\n        return {{\"$unencodable\": type(value).__name__}}\n\n\n\
         def _entry(name, args, snapshot, expected, actual):\n    \"\"\"One mismatch report; the keyword arguments of the call are in it when it had any.\"\"\"\n    entry = {{\"fn\": name, \"args\": args, \"expected\": expected, \"actual\": actual}}\n    if snapshot:\n        entry[\"kwargs\"] = snapshot\n    return entry\n\n\n\
         # Which calls are compared: a share of them (`--sample`), until a day (`--until`), never the\n\
         # exports with side effects (`--side-effects`), which the original runs alone.\n\
         _SAMPLE = {sample}\n_UNTIL = {until}\n_SIDE_EFFECTS = {side_effects}\n\n\
         _ALREADY_RUST = set()\n\n\n\
         def _same_function(name, legacy):\n    if legacy is not getattr(_native, name, None):\n        return False\n    stats[\"already_rust\"] = stats.get(\"already_rust\", 0) + 1\n\
         \x20   if name not in _ALREADY_RUST:\n        _ALREADY_RUST.add(name)\n        try:\n\
         \x20           print(f\"[rust-anything] not comparing {{name}}: {crate_name} is switched on, so the original's file already runs the Rust port. Run `rust-anything disable` on that crate to compare again.\", file=sys.stderr)\n\
         \x20       except Exception:  # noqa: BLE001\n            pass\n\
         \x20   return True\n\n\n\
         # The comparison `diff` and `gate` make, with the settings saved by `record`: floats within\n\
         # _TOLERANCE, keys in any order with _SORT, and an error agreeing by its type, its message\n\
         # compared too with _MESSAGES.\n\
         _TOLERANCE = {tolerance}\n_SORT = {sort_keys}\n_MESSAGES = {messages}\n\n\n\
         def _live():\n    return _UNTIL is None or time.time() < _UNTIL\n\n\n\
         def _compares(name):\n    if name in _SIDE_EFFECTS or not _live():\n        return False\n    return _SAMPLE >= 1 or random.random() < _SAMPLE\n\n\n\
         # {journal_env} names a file each mismatching call is appended to, in `record --inputs`\n\
         # format: `rust-anything fuzz --journal` turns the ones that reproduce into cases.\n\
         # Only function calls are journaled; a class method or constructor mismatch is reported only.\n\
         _JOURNAL = os.environ.get(\"{journal_env}\") or None\n_journal_lock = threading.Lock()\n\n\n\
         def _journal(name, args, kwargs, expected, actual):\n    if not _JOURNAL or \".\" in name or \" \" in name:\n        return\n\
         \x20   entry = {{\"fn\": name, \"args\": args, \"expected\": expected, \"actual\": actual, \"at\": time.strftime(\"%Y-%m-%dT%H:%M:%SZ\", time.gmtime())}}\n\
         \x20   if kwargs:\n        entry[\"kwargs\"] = kwargs\n\
         \x20   try:\n        line = json.dumps(entry, ensure_ascii=False)\n        with _journal_lock, open(_JOURNAL, \"a\", encoding=\"utf-8\") as f:\n            f.write(line + \"\\n\")\n\
         \x20   except Exception:  # noqa: BLE001\n        pass\n\n\n\
         def _check(name, args, snapshot, expected, run, raised=None, enc=_driver_enc):\n    stats[\"calls\"] += 1\n    try:\n        actual = {{\"ok\": enc(run())}}\n\
         \x20   except (KeyboardInterrupt, SystemExit):\n        raise\n    except BaseException as e:  # noqa: BLE001\n        actual = {{\"error\": _shadow_error(e)}}\n\
         \x20   want = {{\"error\": _shadow_error(raised)}} if raised is not None else {{\"ok\": _encoded(expected)}}\n    if not _agrees(want, actual):\n\
         \x20       stats[\"mismatches\"] += 1\n        if _JOURNAL:\n            _journal(name, [_encoded(a, True) for a in args], snapshot, want, actual)\n        _report(_entry(name, args, snapshot, want, actual))\n\n\n\
         _EFFECTFUL = {effectful}\n\n\n\
         _local = threading.local()\n_lock = threading.Lock()\n_stdout = {{\"proxy\": None, \"users\": 0}}\n\n\n\
         class _Stdout:\n    def __init__(self, real):\n        self._real = real\n\n\
         \x20   def write(self, text):\n        for buffer, passes in reversed(getattr(_local, \"sinks\", [])):\n            buffer.write(text)\n            if not passes:\n                return len(text)\n        return self._real.write(text)\n\n\
         \x20   def writelines(self, lines):\n        for line in lines:\n            self.write(line)\n\n\
         \x20   def __getattr__(self, name):\n        return getattr(self._real, name)\n\n\n\
         class _Capture(io.StringIO):\n    # The original's output in one call, and its empty writes: a port's `stdout` text cannot show those.\n    def __init__(self):\n        super().__init__()\n        self.empty = 0\n\n    def write(self, text):\n        if not text:\n            self.empty += 1\n        return super().write(text)\n\n\n\
         @contextlib.contextmanager\ndef _printed(buffer, passes):\n    with _lock:\n        if _stdout[\"users\"] == 0:\n            _stdout[\"proxy\"] = _Stdout(sys.stdout)\n            sys.stdout = _stdout[\"proxy\"]\n        _stdout[\"users\"] += 1\n\
         \x20   sinks = getattr(_local, \"sinks\", None)\n    if sinks is None:\n        sinks = _local.sinks = []\n    sinks.append((buffer, passes))\n    try:\n        yield\n    finally:\n        sinks.pop()\n\
         \x20       with _lock:\n            _stdout[\"users\"] -= 1\n            if _stdout[\"users\"] == 0:\n                if sys.stdout is _stdout[\"proxy\"]:\n                    sys.stdout = _stdout[\"proxy\"]._real\n                _stdout[\"proxy\"] = None\n\n\n\
         def _call_effectful(module, name, args, kwargs, enc=_driver_enc):\n    \"\"\"The original runs on the caller's arguments and prints as usual; Rust runs on copies taken before,\n    with its output held back; both are compared on result, arguments after the call and output.\"\"\"\n\
         \x20   legacy = getattr(_legacy[module], name)\n    try:\n        theirs = copy.deepcopy((args, kwargs))\n    except BaseException:  # noqa: BLE001\n        theirs = None\n\
         \x20   printed, raised, expected = _Capture(), None, None\n    try:\n        with _printed(printed, True):\n            expected = legacy(*args, **kwargs)\n\
         \x20   except (KeyboardInterrupt, SystemExit):\n        raise\n    except BaseException as e:  # noqa: BLE001\n        raised = e\n\
         \x20   if printed.empty:\n        stats[\"uncompared_empty_writes\"] = stats.get(\"uncompared_empty_writes\", 0) + 1\n        if stats[\"uncompared_empty_writes\"] <= 10:\n            try:\n                print(\"[rust-anything] empty write not compared in\", name, file=sys.stderr)\n            except Exception:  # noqa: BLE001\n                pass\n\
         \x20   if theirs is not None:\n        stats[\"calls\"] += 1\n        want = {{\"error\": _shadow_error(raised)}} if raised is not None else {{\"ok\": _encoded(expected)}}\n\
         \x20       want.update(_after_call(args, kwargs, printed))\n\
         \x20       snapshot = _snapshot(theirs[1])\n        before = [_encoded(a, True) for a in theirs[0]] if _JOURNAL else None\n        held = io.StringIO()\n        try:\n            with _printed(held, False):\n                got = {{\"ok\": enc(getattr(_native, name)(*theirs[0], **theirs[1]))}}\n\
         \x20       except (KeyboardInterrupt, SystemExit):\n            raise\n        except BaseException as e:  # noqa: BLE001\n            got = {{\"error\": _shadow_error(e)}}\n\
         \x20       got.update(_after_call(theirs[0], theirs[1], held))\n\
         \x20       if not _agrees(want, got):\n            stats[\"mismatches\"] += 1\n            if before is not None:\n                _journal(name, before, snapshot, want, got)\n            _report(_entry(name, list(args), snapshot, want, got))\n\
         \x20   if raised is not None:\n        raise raised\n    return expected\n\n\n\
         def _call(module, name, args, kwargs):\n    legacy = getattr(_legacy[module], name)\n    if _native is None:\n        return legacy(*args, **kwargs)\n\
         \x20   if _MODE == \"new\":\n        return getattr(_native, name)(*args, **kwargs)\n    if _same_function(name, legacy) or not _compares(name):\n        return legacy(*args, **kwargs)\n    if name in _EFFECTFUL:\n        return _call_effectful(module, name, args, kwargs)\n    snapshot = _snapshot(kwargs)\n    try:\n        expected = legacy(*args, **kwargs)\n\
         \x20   except (KeyboardInterrupt, SystemExit):\n        raise\n    except BaseException as e:  # noqa: BLE001\n\
         \x20       # The original raised: callers get that, and Rust has to raise the same.\n\
         \x20       _check(name, list(args), snapshot, None, lambda: getattr(_native, name)(*args, **kwargs), e)\n        raise\n\
         \x20   _check(name, list(args), snapshot, expected, lambda: getattr(_native, name)(*args, **kwargs))\n    return expected\n",
        sources = sources,
        package_dir = crate_dir.join("python").to_string_lossy(),
        effectful = effectful_names,
        sample = mirror.sample()?,
        until = mirror
            .until_secs()?
            .map_or_else(|| "None".to_string(), |s| s.to_string()),
        side_effects = if mirror.side_effects.is_empty() {
            "frozenset()".to_string()
        } else {
            format!(
                "frozenset({{{}}})",
                mirror
                    .side_effects
                    .iter()
                    .map(|n| format!("{n:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
        journal_env = JOURNAL_ENV,
        tolerance = manifest
            .float_tolerance
            .map_or_else(|| "None".to_string(), |t| format!("{t:?}")),
        sort_keys = if manifest.ignore_key_order {
            "True"
        } else {
            "False"
        },
        messages = if manifest.messages { "True" } else { "False" },
        lib = manifest.lib_name(),
        crate_name = manifest.crate_name,
        driver_helpers = py_helpers(),
    );
    for f in &manifest.exports {
        code.push_str(&format!(
            "\n\ndef {name}(*args, **kwargs):\n    return _call({m}, {name:?}, args, kwargs)\n",
            name = f.name,
            m = module_of(&f.file)
        ));
    }
    for c in &manifest.classes {
        let methods: String = c
            .methods
            .iter()
            .map(|m| {
                format!(
                    "\n    def {name}(self, *args, **kwargs):\n        return self._call({name:?}, args, kwargs)\n",
                    name = m.name
                )
            })
            .collect();
        code.push_str(&format!(
            "\n\nclass {name}:\n    \"\"\"A Python instance and a Rust instance side by side; callers get the Python results.\"\"\"\n\n\
             \x20   def __init__(self, *args, **kwargs):\n        self._legacy = None\n        self._native = None\n\
             \x20       if _MODE == \"new\" and _native is not None:\n            self._native = _native.{name}(*args, **kwargs)\n            return\n\
             \x20       snapshot = _snapshot(kwargs)\n        self._legacy = getattr(_legacy[{m}], {name:?})(*args, **kwargs)\n        if _native is None or _MODE == \"old\" or not _compares({name:?}):\n            return\n\
             \x20       try:\n            self._native = _native.{name}(*args, **kwargs)\n        except (KeyboardInterrupt, SystemExit):\n            raise\n        except BaseException as e:  # noqa: BLE001\n\
             \x20           stats[\"mismatches\"] += 1\n            _report(_entry(\"{name} constructor\", list(args), snapshot, {{\"ok\": True}}, {{\"error\": _shadow_error(e)}}))\n\n\
             \x20   def _call(self, method, args, kwargs):\n        if self._legacy is None:\n            return getattr(self._native, method)(*args, **kwargs)\n\
             \x20       if self._native is None or not _live():\n            return getattr(self._legacy, method)(*args, **kwargs)\n\
             \x20       snapshot = _snapshot(kwargs)\n        try:\n            expected = getattr(self._legacy, method)(*args, **kwargs)\n\
             \x20       except (KeyboardInterrupt, SystemExit):\n            raise\n        except BaseException as e:  # noqa: BLE001\n\
             \x20           _check(f\"{name}.{{method}}\", list(args), snapshot, None, lambda: getattr(self._native, method)(*args, **kwargs), e)\n            raise\n\
             \x20       _check(f\"{name}.{{method}}\", list(args), snapshot, expected, lambda: getattr(self._native, method)(*args, **kwargs))\n        return expected\n{methods}",
            name = c.name,
            m = module_of(&c.file)
        ));
    }
    for j in &manifest.js_only {
        code.push_str(&format!(
            "\n\n# Stays in Python ({}).\n{name} = _legacy[{m}].{name}\n",
            j.reason,
            name = j.name,
            m = module_of(&j.file)
        ));
    }
    std::fs::write(&path, with_kill_switch(&code, &manifest.crate_name))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(ShadowOutcome {
        path,
        exports: manifest
            .exports
            .iter()
            .map(|f| f.name.clone())
            .chain(manifest.classes.iter().map(|c| format!("class {}", c.name)))
            .collect(),
        notes: switched_on(crate_dir, manifest),
    })
}

/// Builds `BIG`, `enc`, `enc_str`, `standard_value` from `harness_py::DRIVER_PY` so shadow
/// comparisons stay in sync with the Python driver, paired with the shadow-only helpers below.
/// The slice starts at the driver's first line, so it brings the modules `enc` uses.
fn py_helpers() -> String {
    let driver = crate::harness_py::DRIVER_PY;
    let end = driver
        .find("\ndef dec(")
        .expect("harness_py::DRIVER_PY must define dec after standard_value");
    let driver_enc = &driver[..end];
    let start = driver
        .find("def error_text(")
        .expect("harness_py::DRIVER_PY must define error_text");
    let end = driver[start..]
        .find("\ndef required_count(")
        .expect("harness_py::DRIVER_PY must define required_count after error_text");
    let driver_error = &driver[start..start + end];
    let start = driver
        .find("def error_type(")
        .expect("harness_py::DRIVER_PY must define error_type");
    let end = driver[start..]
        .find("\ndef same_effects(")
        .expect("harness_py::DRIVER_PY must define same_effects after same");
    let driver_same = driver[start..start + end].trim_end();
    // An export named enc or error_args can replace a global even inside another
    // helper. Keep the driver's encoders and comparisons in the same closure.
    let mut helpers = String::from("\nimport json\n\n\ndef _driver_helpers():\n");
    for line in driver_enc
        .trim_start()
        .lines()
        .chain(driver_error.lines())
        .chain(driver_same.lines())
    {
        if !line.is_empty() {
            helpers.push_str("    ");
            helpers.push_str(line);
        }
        helpers.push('\n');
    }
    format!("{helpers}{PY_HELPERS}\n")
}

/// Shadow uses the driver's encoders and comparison rules.
const PY_HELPERS: &str = r#"

    def canon(v, sort):
        return json.dumps(v, sort_keys=sort, ensure_ascii=False)

    return enc, error_text, canon, same


# Bind these in function defaults before a project can export even the private names via __all__.
_driver_enc, _driver_error_text, _driver_canon, _driver_same = _driver_helpers()


def _shadow_error(e, error_text=_driver_error_text):
    try:
        return error_text(e)
    except (KeyboardInterrupt, SystemExit):
        raise
    except BaseException:
        # Fall back to text if an argument cannot be encoded. Even a broken
        # __str__ must not replace the exception the caller should receive.
        try:
            return f"{type(e).__name__}: {e}"
        except (KeyboardInterrupt, SystemExit):
            raise
        except BaseException:
            return f"{type(e).__name__}: <unprintable>"


def _as_float(v):
    if isinstance(v, float):
        return v
    if isinstance(v, dict) and len(v) == 1 and isinstance(v.get("$float"), str):
        try:
            f = float(v["$float"])
        except ValueError:
            return None
        return f if f.is_integer() else None
    return None


def _near(x, y):
    return abs(x - y) <= _TOLERANCE * max(abs(x), abs(y), 1.0)


def _close(e, a, canon=_driver_canon):
    if _TOLERANCE is None:
        return canon(e, _SORT) == canon(a, _SORT)
    x, y = _as_float(e), _as_float(a)
    if x is not None and y is not None:
        return _near(x, y)
    numbers = all(isinstance(v, (int, float)) and not isinstance(v, bool) for v in (e, a))
    if numbers and (isinstance(e, float) or isinstance(a, float)):
        return e == a or _near(float(e), float(a))
    if isinstance(e, list) and isinstance(a, list):
        return len(e) == len(a) and all(_close(x, y) for x, y in zip(e, a))
    if isinstance(e, dict) and isinstance(a, dict):
        # Compare the escaped dict's fields directly. Its values still use the codec.
        if (len(e) == len(a) == 1 and isinstance(e.get("$object"), dict)
                and isinstance(a.get("$object"), dict)):
            e, a = e["$object"], a["$object"]
        return (
            len(e) == len(a)
            and (_SORT or list(e) == list(a))
            and all(k in a and _close(v, a[k]) for k, v in e.items())
        )
    return canon(e, _SORT) == canon(a, _SORT)


def _after_call(args, kwargs, output):
    state = {"args_after": [_encoded(a) for a in args], "stdout": output.getvalue()}
    if kwargs:
        state["kwargs_after"] = {key: _encoded(value) for key, value in kwargs.items()}
    return state


def _agrees(want, got, same=_driver_same):
    """The original's result and the port's agree as `diff` would have them agree."""
    if "error" in want or "error" in got:
        errors = ({"error": want["error"]} if "error" in want else {}, {"error": got["error"]} if "error" in got else {})
        if not same(errors[0], errors[1], _SORT, _MESSAGES):
            return False
    rest = [{k: v for k, v in side.items() if k != "error"} for side in (want, got)]
    return _close(rest[0], rest[1])


def load(path):
    path = os.path.abspath(path)
    directory, filename = os.path.split(path)
    parts = [os.path.splitext(filename)[0]]
    while os.path.exists(os.path.join(directory, "__init__.py")):
        directory, package = os.path.split(directory)
        parts.insert(0, package)
    if parts[-1] == "__init__":
        parts.pop()
    if directory not in sys.path:
        sys.path.insert(0, directory)
    return importlib.import_module(".".join(parts))
"#;

/// C: a shadow translation unit, and the `-D` flags that rename the originals beside it.
fn shadow_c(crate_dir: &Path, manifest: &Manifest, out: Option<&Path>) -> Result<ShadowOutcome> {
    let stem = manifest
        .crate_name
        .trim_end_matches("-rs")
        .replace('-', "_");
    let path = match out {
        Some(p) => p.to_path_buf(),
        None => crate_dir.join("shadow").join(format!("{stem}_shadow.c")),
    };
    if path.exists() {
        bail!("{} exists; remove it first or pass --out", path.display());
    }
    let dir = path.parent().context("output path has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(&path, crate::codegen_c::shadow_c(manifest))
        .with_context(|| format!("writing {}", path.display()))?;
    let flags = dir.join("flags.txt");
    std::fs::write(&flags, crate::codegen_c::shadow_flags(manifest))
        .with_context(|| format!("writing {}", flags.display()))?;
    Ok(ShadowOutcome {
        path,
        exports: manifest.exports.iter().map(|f| f.name.clone()).collect(),
        notes: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::{py_helpers, relative};
    use std::path::Path;

    #[test]
    fn builds_relative_specifiers() {
        assert_eq!(
            relative(Path::new("/r/rust/x/shadow"), Path::new("/r/src/a.ts")),
            "../../../src/a.ts"
        );
        assert_eq!(
            relative(Path::new("/r/rust/x"), Path::new("/r/rust/x/index.cjs")),
            "./index.cjs"
        );
    }

    #[test]
    fn typescript_shadow_escapes_only_the_import_specifier() {
        let dir = Path::new("/port/shadow");
        let file = Path::new("/src/café #1%20?.ts");
        assert_eq!(
            super::ts_import(dir, file),
            "../../src/café %231%2520%3F.ts"
        );
        assert_eq!(super::ts_module_path(dir, file), "../../src/café #1%20?.ts");
    }

    #[cfg(windows)]
    #[test]
    fn typescript_shadow_resolves_modules_across_drives_and_shares() {
        let dir = Path::new(r"D:\port\shadow");
        assert_eq!(
            super::ts_import(dir, Path::new(r"C:\my src\#1%20.ts")),
            "file:///C:/my%20src/%231%2520.ts"
        );
        assert_eq!(
            super::ts_import(dir, Path::new(r"\\server\share\util.ts")),
            "file://server/share/util.ts"
        );
        assert_eq!(
            super::ts_module_path(dir, Path::new(r"C:\native#1\index.cjs")),
            r"C:\native#1\index.cjs"
        );
        assert_eq!(
            super::ts_import(dir, Path::new(r"D:\port\util#1.ts")),
            "../util%231.ts"
        );
    }

    fn bridged(name: &str, file: &str, source: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "rust-anything-shadow-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(file), source).unwrap();
        let crate_dir = root.join("rust/orig-rs");
        crate::bridge::bridge(&crate::bridge::Options {
            root: &root,
            unit: file,
            kind: None,
            out: Some(crate_dir.clone()),
            name: Some("orig-rs".into()),
            force: false,
            keep: Vec::new(),
            lang: None,
            batch: Vec::new(),
            as_json: Vec::new(),
            allocator: Default::default(),
        })
        .unwrap();
        (root, crate_dir)
    }

    #[test]
    fn the_php_refusal_names_what_stays_in_php() {
        // Issue #1198: requiring the wrapper in place of the original drops what stayed there.
        let source = "<?php\nfunction slugify(string $s): string { return strtolower($s); }\n\
                      function total(int ...$xs): int { return array_sum($xs); }\n";
        let (root, crate_dir) = bridged("php-kept", "text.php", source);
        let refused = super::shadow(&crate_dir, None).unwrap_err().to_string();
        assert!(refused.contains("no shadow module for PHP"), "{refused}");
        assert!(
            refused.contains(
                "in place of the original files; `total` stays in PHP: move it out of `text.php` \
                 into a file you keep first"
            ),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(root);

        let source = "<?php\nfunction slugify(string $s): string { return strtolower($s); }\n";
        let (root, crate_dir) = bridged("php-none-kept", "text.php", source);
        let refused = super::shadow(&crate_dir, None).unwrap_err().to_string();
        assert!(
            refused.ends_with("in place of the original files"),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_go_shadow_compares_functions_and_says_which_types_it_leaves_out() {
        let class = "package box\n\ntype Box struct{ n int }\n\n\
                     func NewBox(n int) *Box { return &Box{n} }\n\n\
                     func (b *Box) Size() int { return b.n }\n";
        let (root, crate_dir) = bridged("go-class", "box.go", class);
        std::fs::write(root.join("go.mod"), "module example.com/box\n\ngo 1.22\n").unwrap();
        let refused = super::shadow(&crate_dir, None).unwrap_err().to_string();
        assert!(
            refused.starts_with(
                "a Go shadow compares functions only, so there is no shadow module for `Box`; once \
                 `diff` passes, import rust-anything.local/orig_rs from "
            ),
            "{refused}"
        );
        let manifest = crate::bridge::Manifest::load(&crate_dir).unwrap();
        let enable = crate::enable::supported_in(&crate_dir, &manifest).unwrap_err();
        assert_eq!(enable.to_string(), refused);
        let _ = std::fs::remove_dir_all(root);

        let both = format!("{class}\nfunc Double(n int) int {{ return 2 * n }}\n");
        let (root, crate_dir) = bridged("go-class-and-function", "box.go", &both);
        std::fs::write(root.join("go.mod"), "module example.com/box\n\ngo 1.22\n").unwrap();
        let shadow = super::shadow(&crate_dir, None).unwrap();
        assert_eq!(shadow.exports, ["Double"]);
        assert_eq!(
            shadow.notes,
            ["Not in the shadow, because a Go shadow compares functions only: `Box`."]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn python() -> Option<&'static str> {
        ["python3", "python"].into_iter().find(|p| {
            std::process::Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
    }

    fn python_shadow(name: &str, source: &str, stand_in: &str, script: &str) -> serde_json::Value {
        python_mirror(
            name,
            source,
            stand_in,
            script,
            &super::Mirror::default(),
            None,
        )
    }

    fn python_mirror(
        name: &str,
        source: &str,
        stand_in: &str,
        script: &str,
        mirror: &super::Mirror,
        journal: Option<&Path>,
    ) -> serde_json::Value {
        let python = python().expect("python3");
        let (root, crate_dir) = bridged(name, "orig.py", source);
        let package = crate_dir.join("python/orig_rs");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("__init__.py"), stand_in).unwrap();
        let shadow = super::shadow_with(&crate_dir, None, mirror).unwrap();
        let mut cmd = std::process::Command::new(python);
        cmd.args(["-c", script])
            .arg(shadow.path.parent().unwrap())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env_remove("RUST_ANYTHING_MODE")
            .env_remove(super::JOURNAL_ENV);
        if let Some(journal) = journal {
            cmd.env(super::JOURNAL_ENV, journal);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = std::fs::remove_dir_all(root);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        serde_json::from_str(stdout.lines().last().unwrap_or_default()).unwrap()
    }

    #[test]
    fn python_shadow_compares_mutations_of_keyword_arguments() {
        if python().is_none() {
            return;
        }
        let source = "def sort_in_place(xs: list[int]) -> None:\n    xs.sort()\n";
        let stand_in = "def sort_in_place(xs):\n    xs.reverse()\n";
        let script = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import orig_shadow as s
seen = []
s.on_mismatch(seen.append)
xs = [3, 1, 2]
s.sort_in_place(xs=xs)
s.sort_in_place(xs=[2, 1])  # Both leave this list sorted.
print(json.dumps([xs, seen, s.stats]))
"#;
        let out = python_shadow("keyword-mutation", source, stand_in, script);
        assert_eq!(out[0], serde_json::json!([1, 2, 3]));
        assert_eq!(out[2]["calls"], 2, "{out}");
        assert_eq!(out[2]["mismatches"], 1, "{out}");
        let report = &out[1][0];
        assert_eq!(report["kwargs"]["xs"], serde_json::json!([3, 1, 2]));
        assert_eq!(
            report["expected"]["kwargs_after"]["xs"],
            serde_json::json!([1, 2, 3])
        );
        assert_eq!(
            report["actual"]["kwargs_after"]["xs"],
            serde_json::json!([2, 1, 3])
        );
    }

    #[test]
    fn python_shadow_calls_on_two_threads_leave_stdout_to_the_app() {
        if python().is_none() {
            return;
        }
        let source = "import threading\n\ngates = {}\n\n\ndef shout(x):\n    print(\"orig:\", x)\n    \
                      gate = gates.get(x)\n    if gate:\n        gate[0].set()\n        gate[1].wait()\n    return x\n";
        let stand_in = "import sys\n\n\ndef shout(x):\n    sys.stdout.write(\"orig: %s\\n\" % x)\n    return x\n";
        let script = "import io, json, sys, threading\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      real = io.StringIO()\n\
                      sys.stdout = real\n\
                      import orig_shadow as s\n\
                      import orig\n\
                      gates = {x: (threading.Event(), threading.Event()) for x in (1, 2)}\n\
                      orig.gates.update(gates)\n\
                      a = threading.Thread(target=s.shout, args=(1,))\n\
                      a.start()\n\
                      gates[1][0].wait()\n\
                      b = threading.Thread(target=s.shout, args=(2,))\n\
                      b.start()\n\
                      gates[2][0].wait()\n\
                      print(\"app\")\n\
                      gates[1][1].set()\n\
                      a.join()\n\
                      gates[2][1].set()\n\
                      b.join()\n\
                      restored = sys.stdout is real\n\
                      print(\"after\")\n\
                      sys.stdout = sys.__stdout__\n\
                      print(json.dumps({\"restored\": restored, \"text\": real.getvalue(), \"stats\": s.stats}))\n";
        let out = python_shadow("threads", source, stand_in, script);
        assert_eq!(out["restored"], true, "{out}");
        assert_eq!(out["text"], "orig: 1\norig: 2\napp\nafter\n", "{out}");
        assert_eq!(
            out["stats"],
            serde_json::json!({ "calls": 2, "mismatches": 0 })
        );
    }

    #[test]
    fn python_shadow_reports_a_port_that_returns_an_enum_members_value() {
        if python().is_none() {
            return;
        }
        let source = "import enum\n\n\nclass Level(enum.IntEnum):\n    LOW = 1\n    HIGH = 2\n\n\n\
                      def level(n, *, at=0):\n    return Level.HIGH if n > at else Level.LOW\n\n\n\
                      def loud_level(n, *, at=0):\n    print(n)\n    return level(n, at=at)\n";
        let stand_in = "import sys\n\n\ndef level(n, *, at=0):\n    return 2 if n > at else 1\n\n\n\
                        def loud_level(n, *, at=0):\n    sys.stdout.write(f\"{n}\\n\")\n    return level(n, at=at)\n";
        // The journal's arguments call the original again, so an enum argument is kept by value.
        let script = "import enum, json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      s.on_mismatch(lambda m: None)\n\
                      class Size(enum.IntEnum):\n    BIG = 20\n    TEN = 10\n\
                      v = s.level(Size.BIG, at=Size.TEN)\n\
                      s.loud_level(Size.BIG, at=Size.TEN)\n\
                      print(json.dumps({\"name\": v.name, \"stats\": s.stats}))\n";
        let dir = crate::app::temp_dir("enum-py").unwrap();
        let journal = dir.join("mismatches.jsonl");
        let out = python_mirror(
            "enum",
            source,
            stand_in,
            script,
            &super::Mirror::default(),
            Some(&journal),
        );
        assert_eq!(out["name"], "HIGH", "{out}");
        assert_eq!(
            out["stats"],
            serde_json::json!({ "calls": 2, "mismatches": 2 }),
            "{out}"
        );
        // `loud_level` prints, so it goes through the path that also compares the output.
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(lines.len(), 2, "{lines:?}");
        for line in &lines {
            assert_eq!(line["args"], serde_json::json!([20]), "{line}");
            assert_eq!(line["kwargs"], serde_json::json!({ "at": 10 }), "{line}");
            assert_eq!(line["actual"]["ok"], serde_json::json!(2), "{line}");
            assert_eq!(line["expected"]["ok"]["$object"], "Level", "{line}");
            assert_eq!(line["expected"]["ok"]["attrs"]["_name_"], "HIGH", "{line}");
        }
    }

    #[test]
    fn python_shadow_accepts_a_port_that_returns_the_same_enum_member() {
        if python().is_none() {
            return;
        }
        let source = "import enum\n\n\nclass Level(enum.IntEnum):\n    LOW = 1\n    HIGH = 2\n\n\n\
                      def level(n):\n    return Level.HIGH if n > 0 else Level.LOW\n";
        let stand_in = "from orig import Level\n\n\ndef level(n):\n    return Level.HIGH if n > 0 else Level.LOW\n";
        let script = "import json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      seen = []\n\
                      s.on_mismatch(seen.append)\n\
                      s.level(3)\n\
                      s.level(-3)\n\
                      print(json.dumps({\"stats\": s.stats, \"seen\": seen}, default=repr))\n";
        let out = python_shadow("same-enum", source, stand_in, script);
        assert_eq!(
            out["stats"],
            serde_json::json!({ "calls": 2, "mismatches": 0 }),
            "{out}"
        );
    }

    #[test]
    fn the_sliced_python_driver_defines_every_name_it_reads() {
        let Some(python) = python() else {
            return;
        };
        // Runs a slice alone and follows each global name the roots load, through the functions
        // the slice defines: a name neither defined nor built in fails only on the value that
        // reaches it (an object reached `dataclasses` and `instance_fields`, #2730).
        let check = "import builtins, dis, sys, types\n\
                     ns = {'__name__': 'sliced', '__file__': sys.argv[1]}\n\
                     exec(compile(open(sys.argv[1], encoding='utf-8').read(), 'sliced', 'exec'), ns)\n\
                     missing, seen = set(), set(sys.argv[2:])\n\
                     def walk(code):\n\
                     \x20   for ins in dis.get_instructions(code):\n\
                     \x20       if ins.opname not in ('LOAD_GLOBAL', 'LOAD_NAME'):\n\
                     \x20           continue\n\
                     \x20       name = ins.argval\n\
                     \x20       if name not in ns:\n\
                     \x20           if not hasattr(builtins, name):\n\
                     \x20               missing.add(name)\n\
                     \x20       elif isinstance(ns[name], types.FunctionType) and name not in seen:\n\
                     \x20           seen.add(name)\n\
                     \x20           walk(ns[name].__code__)\n\
                     \x20   for const in code.co_consts:\n\
                     \x20       if isinstance(const, types.CodeType):\n\
                     \x20           walk(const)\n\
                     for root in sys.argv[2:]:\n\
                     \x20   walk(ns[root].__code__)\n\
                     print(sorted(missing))\n";
        let dir = crate::app::temp_dir("sliced-py").unwrap();
        for (label, text, roots) in [
            (
                "shadow",
                super::py_helpers(),
                &["_driver_helpers", "_shadow_error"][..],
            ),
            (
                "from-tests hook",
                crate::from_tests::python_hook(),
                &["enc"][..],
            ),
        ] {
            let file = dir.join("sliced.py");
            std::fs::write(&file, text).unwrap();
            let out = std::process::Command::new(python)
                .args(["-c", check])
                .arg(&file)
                .args(roots)
                .env_remove("RUST_ANYTHING_CAPTURE")
                .env_remove("RUST_ANYTHING_CAPTURE_FUNCS")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]", "{label}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn python_shadow_keeps_escaped_float_strings_exact() {
        if python().is_none() {
            return;
        }
        let source = "def label(x):\n    return {'$float': '1.0'}\n\n\
                      def nested(x):\n    return {'$object': 1.0}\n";
        let stand_in = "def label(x):\n    return {'$float': '1.00'}\n\n\
                        def nested(x):\n    return {'$object': 1.0000000001}\n";
        let script = "import json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      s._TOLERANCE = 1e-9\n\
                      names = []\n\
                      s.on_mismatch(lambda m: names.append(m['fn']))\n\
                      s.label(1)\n\
                      s.nested(1)\n\
                      print(json.dumps(names))\n";
        assert_eq!(
            python_shadow("escaped-floats", source, stand_in, script),
            serde_json::json!(["label"])
        );
    }

    #[test]
    fn python_shadow_compares_an_object_result() {
        if python().is_none() {
            return;
        }
        let source = "import dataclasses\n\n\n@dataclasses.dataclass\nclass Point:\n    x: int\n    y: int\n\n\n\
                      def right(x):\n    return Point(x, x + 1)\n\n\n\
                      def wrong(x):\n    return Point(x, x + 1)\n";
        let stand_in = "import dataclasses\n\n\n@dataclasses.dataclass\nclass Point:\n    x: int\n    y: int\n\n\n\
                        def right(x):\n    return Point(x, x + 1)\n\n\n\
                        def wrong(x):\n    return Point(x, x)\n";
        let script = "import json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      seen = []\n\
                      s.on_mismatch(seen.append)\n\
                      s.right(1)\n\
                      s.wrong(1)\n\
                      print(json.dumps({\"stats\": s.stats, \"seen\": seen}))\n";
        let out = python_shadow("objects", source, stand_in, script);
        assert_eq!(
            out["stats"],
            serde_json::json!({ "calls": 2, "mismatches": 1 }),
            "{out}"
        );
        let seen = &out["seen"][0];
        assert_eq!(seen["fn"], "wrong", "{out}");
        assert_eq!(
            seen["actual"],
            serde_json::json!({ "ok": { "$object": "Point", "attrs": { "x": 1, "y": 1 } } }),
            "{out}"
        );
    }

    #[test]
    fn python_shadow_returns_a_result_too_deep_to_compare() {
        if python().is_none() {
            return;
        }
        let source = "def nest(n):\n    v = []\n    for _ in range(n):\n        v = [v]\n    return v\n\n\n\
                      def nest_loud(n):\n    print(\"nest\")\n    return nest(n)\n";
        let stand_in = "import sys\n\n\ndef nest(n):\n    return []\n\n\n\
                        def nest_loud(n):\n    sys.stdout.write(\"nest\\n\")\n    return []\n";
        let script = "import json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      seen = []\n\
                      s.on_mismatch(seen.append)\n\
                      out = []\n\
                      for f in (s.nest, s.nest_loud):\n\
                      \x20   try:\n\
                      \x20       v = f(5000)\n\
                      \x20       out.append(type(v).__name__)\n\
                      \x20   except BaseException as e:\n\
                      \x20       out.append(type(e).__name__)\n\
                      print(json.dumps({\"out\": out, \"stats\": s.stats, \"seen\": len(seen)}))\n";
        let out = python_shadow("deep", source, stand_in, script);
        assert_eq!(out["out"], serde_json::json!(["list", "list"]), "{out}");
        assert_eq!(
            out["stats"],
            serde_json::json!({ "calls": 2, "mismatches": 2 })
        );
        assert_eq!(out["seen"], 2, "{out}");
    }

    #[test]
    fn typescript_shadow_keeps_buffer_views_when_copying_arguments() {
        if !crate::harness::test_support::runs("node") {
            return;
        }
        let (root, crate_dir) = bridged(
            "buffer-ts",
            "bytes.ts",
            "export function bump(o: any): void { o.bytes[1] += 1 }\n",
        );
        std::fs::write(
            crate_dir.join("index.cjs"),
            "exports.bump = o => { o.bytes[1] += 1; if (o.replace) o.bytes = Uint8Array.from(o.bytes) }\n",
        )
        .unwrap();
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                r#"import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
const s = await import(pathToFileURL(process.argv[1]).href)
s.onMismatch(() => {})
const bytes = Buffer.from([0, 1])
const view = new Uint8Array(bytes.buffer, bytes.byteOffset + 1, 1)
const map = new Map([[bytes, new Set([Buffer.from([2])])]])
s.bump({ bytes, view, map })
assert.equal(bytes[1], 2)
assert.equal(s.shadowStats.calls, 1)
assert.equal(s.shadowStats.mismatches, 0)
s.bump({ bytes, replace: true })
assert.equal(s.shadowStats.mismatches, 1)
// structuredClone rejects a proxy without inspecting its properties. The
// original must still see the caller's bytes, untouched by the copy attempt.
const data = Buffer.from([0, 1])
const proxy = new Proxy({}, { ownKeys() { data[1]++; return [] } })
const tags = new Set([1])
tags[Symbol.iterator] = function () { data[1]++; return this.values() }
s.bump({ bytes: data, tags, proxy })
assert.equal(data[1], 2)
assert.equal(s.shadowStats.calls, 2)
// A real view may inherit from a proxy. Only count traps before bump runs.
const viewBytes = Uint8Array.of(0, 1)
Object.setPrototypeOf(viewBytes, new Proxy(Uint8Array.prototype, {
  getPrototypeOf(target) {
    if (viewBytes[1] === 1) viewBytes[1]++
    return Reflect.getPrototypeOf(target)
  }
}))
s.bump({ bytes: viewBytes })
assert.equal(viewBytes[1], 2)
assert.equal(s.shadowStats.calls, 3)"#,
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env_remove("RUST_ANYTHING_MODE")
            .env_remove(super::JOURNAL_ENV)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_returns_a_result_too_deep_to_compare() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export function nest(n: number): unknown[] {\n  let v: unknown[] = []\n  \
                      for (let i = 0; i < n; i++) v = [v]\n  return v\n}\n\n\
                      export async function nestLater(n: number): Promise<unknown[]> {\n  return nest(n)\n}\n\n\
                      export function nestTwin(n: number): unknown {\n  return nest(n)\n}\n";
        let (root, crate_dir) = bridged("deep-ts", "deep.ts", source);
        std::fs::write(
            crate_dir.join("index.cjs"),
            "exports.nest = () => []\nexports.nestLater = async () => []\n\
             exports.nestTwin = () => ({ $unencodable: 'Array' })\n",
        )
        .unwrap();
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const s = await import(pathToFileURL(process.argv[1]).href)\n\
                 s.onMismatch(() => {})\n\
                 const out = []\n\
                 for (const f of [s.nest, s.nestLater, s.nestTwin]) {\n\
                 \x20 try { out.push(Array.isArray(await f(200000))) } catch (e) { out.push(e.constructor.name) }\n\
                 }\n\
                 await new Promise(r => setTimeout(r, 0))\n\
                 console.log(JSON.stringify({ out, stats: s.shadowStats }))",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env_remove("RUST_ANYTHING_MODE")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let out: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out["out"], serde_json::json!([true, true, true]), "{out}");
        assert_eq!(
            out["stats"],
            serde_json::json!({ "calls": 3, "mismatches": 3 }),
            "a port answering what an unencodable result is named as is no match"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_reexports_constants_and_default() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export const SEP = '-'\n\
                      export function trim(s: string): string { return s.trim() }\n\
                      export default function slug(s: string): string { return trim(s).toLowerCase().replace(/ +/g, SEP) }\n";
        let (root, crate_dir) = bridged("slug-ts", "slug's #1%20.ts", source);
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const mod = await import(pathToFileURL(process.argv[1]).href)\n\
                 console.log(mod.default(' Hello World '), mod.SEP)",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "old")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello-world -");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_compares_settled_class_results_including_rejections() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = r#"export const negative = new RangeError('negative')
export let release: (value: number) => void
export const first = new Promise<number>(resolve => { release = resolve })
export const current = Object.defineProperty({ n: 1 }, 'then', {
  get() { throw new Error('then getter') }
})
export let executions = 0
export const lazy = Object.defineProperty({ n: 1 }, 'then', {
  value(resolve: (n: number) => void) { resolve(++executions) }
})
export class Price {
  snapshot(): { n: number } { return current }
  query(): { n: number } { return lazy }
  read(n: number): Promise<number> {
    if (n === 0) return first
    if (n < 0) return Promise.reject(negative)
    return Promise.resolve(n + 1)
  }
}"#;
        let (root, crate_dir) = bridged("promise-method", "price.ts", source);
        std::fs::write(
            crate_dir.join("index.cjs"),
            r#"exports.Price = class {
  query() { return { n: 1 } }
  snapshot() {
    globalThis.calls.push('snapshot')
    return Object.defineProperty({ n: 1 }, 'then', {
      get() { throw new Error('port then getter') }
    })
  }
  read(n) {
    globalThis.calls.push(n)
    if (n === -1) throw new RangeError('negative')
    if (n === -2) return Promise.reject(new TypeError('negative'))
    if (n === 2) return {}
    if (n === 7) return Promise.reject(Object.create(null))
    return n + 1
  }
}"#,
        )
        .unwrap();
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args([
                "--no-warnings",
                "--experimental-strip-types",
                "--input-type=module",
                "-e",
            ])
            .arg(
                r#"import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
import { Price as Original, first, release, negative, current, lazy, executions } from './price.ts'
const s = await import(pathToFileURL(process.argv[1]).href)
const seen = new Map()
s.onMismatch(m => seen.set(m.args[0], m))
globalThis.calls = []
const p = new s.Price()
assert.equal(p.read(0), first)
assert.equal(await p.read(1), 2)
assert.equal(await p.read(2), 3)
assert.deepEqual(seen.get(2).expected, { ok: 3 })
for (const n of [-1, -2]) await assert.rejects(p.read(n), e => e === negative)
assert.deepEqual(globalThis.calls, [0, 1, 2, -1, -2])
release(1)
await new Promise(resolve => setImmediate(resolve))
assert.deepEqual(s.shadowStats, { calls: 5, mismatches: 2 })
assert.equal(seen.get(2).fn, 'Price.read')
assert.equal(seen.get(-2).expected.error_type, 'RangeError')
assert.equal(seen.get(-2).actual.error_type, 'TypeError')
assert.equal(p.snapshot(), current)
assert.equal(globalThis.calls.at(-1), 'snapshot')
assert.deepEqual(s.shadowStats, { calls: 6, mismatches: 2 })
const query = p.query()
assert.equal(query, lazy)
await new Promise(resolve => setImmediate(resolve))
assert.equal(executions, 0)
assert.equal(await query, 1)
assert.deepEqual(s.shadowStats, { calls: 7, mismatches: 2 })
let starts = 0
class Lazy extends Promise {
  then(...args) { starts++; return super.then(...args) }
}
const deferred = Lazy.resolve(9)
Original.prototype.read = () => deferred
assert.equal(p.read(3), deferred)
await new Promise(resolve => setImmediate(resolve))
assert.equal(starts, 0)
assert.deepEqual(seen.get(3).expected, { ok: 9 })
assert.equal(await deferred, 9)
assert.equal(starts, 1)
const guarded = Object.defineProperty(Promise.resolve(10), 'then', {
  get() { throw new Error('unexpected then lookup') }
})
Original.prototype.read = () => guarded
assert.equal(p.read(4), guarded)
await new Promise(resolve => setImmediate(resolve))
assert.deepEqual(seen.get(4).expected, { ok: 10 })
class PrivatePromise extends Promise {
  static get [Symbol.species]() { throw new Error('no chaining') }
}
const privateResult = PrivatePromise.resolve(6)
Original.prototype.read = () => privateResult
assert.equal(p.read(5), privateResult)
assert.equal(globalThis.calls.at(-1), 5)

// A handled rejection must not leave a second, rejected observer promise.
const leaked = []
process.on('unhandledRejection', reason => leaked.push(reason))
const reason = Object.create(null)
Original.prototype.read = () => Promise.reject(reason)
await assert.rejects(p.read(6), e => e === reason)
let resolve
Original.prototype.read = () => new Promise(r => { resolve = r })
const pending = p.read(7)
await new Promise(r => setImmediate(r))
assert.deepEqual(leaked, [])
assert.deepEqual(seen.get(6).actual, { ok: 7 })
s.onMismatch(m => { seen.set(m.args[0], m); throw new Error('reporter') })
resolve(8)
assert.equal(await pending, 8)
await new Promise(r => setImmediate(r))
assert.deepEqual(leaked, [])
assert.deepEqual(seen.get(7).expected, { ok: 8 })"#,
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "shadow")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_loads_with_exports_named_like_its_helpers() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export function enc(s: string): string { return s.split('').reverse().join('') }\n\
                      export function same(a: string, b: string): boolean { return a.toLowerCase() === b.toLowerCase() }\n\
                      export function check(s: string): boolean { return s.length > 0 }\n\
                      export function WeakSet(x: number): number { return x + 1 }\n\
                      export function createRequire(x: number): number { return x + 2 }\n\
                      export function legacy0(x: number): number { return x + 3 }\n\
                      export function raExport1(x: number): number { return x + 4 }\n\
                      export function raShadow(s: string): string { return s.toUpperCase() }\n";
        let (root, crate_dir) = bridged("codec-ts", "codec.ts", source);
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const mod = await import(pathToFileURL(process.argv[1]).href)\n\
                 console.log(mod.enc('abc'), mod.same('A', 'a'), mod.check('x'), mod.raShadow('ok'), mod.WeakSet(14),\n\
                             mod.createRequire(1), mod.legacy0(1), mod.raExport1(1))",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "old")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "cba true true OK 15 3 4 5"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_keeps_globals_available_when_comparing_exports() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export function Object(n: number): number { return n + 1 }\n\
                      export class Set { next(n: number): number { return n + 2 } }\n";
        let (root, crate_dir) = bridged("globals-ts", "globals.ts", source);
        std::fs::write(
            crate_dir.join("index.cjs"),
            "exports.Object = n => n + 1\nexports.Set = class { next(n) { return n + 3 } }\n",
        )
        .unwrap();
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const s = await import(pathToFileURL(process.argv[1]).href)\n\
                 const seen = []\n\
                 s.onMismatch(m => seen.push(m.fn))\n\
                 console.log(s.Object.name, s.Object(1), s.Set.name, new s.Set().next(1), s.shadowStats.calls, seen.join(','))",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "shadow")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "Object 2 Set 3 2 Set.next"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_of_a_folder_with_two_default_exports_still_loads() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "rust-anything-shadow-two-defaults-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(
            root.join("lib/a.ts"),
            "export function plus1(n: number): number { return n + 1 }\n\
             export default function a(n: number): number { return plus1(n) * 2 }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("lib/b.ts"),
            "export function minus1(n: number): number { return n - 1 }\n\
             export default function b(n: number): number { return minus1(n) * 3 }\n",
        )
        .unwrap();
        let crate_dir = root.join("rust/lib-rs");
        crate::bridge::bridge(&crate::bridge::Options {
            root: &root,
            unit: "lib",
            kind: None,
            out: Some(crate_dir.clone()),
            name: Some("lib-rs".into()),
            force: false,
            keep: Vec::new(),
            lang: None,
            batch: Vec::new(),
            as_json: Vec::new(),
            allocator: Default::default(),
        })
        .unwrap();
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let text = std::fs::read_to_string(&shadow.path).unwrap();
        assert!(!text.contains("export { default }"), "{text}");
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const mod = await import(pathToFileURL(process.argv[1]).href)\n\
                 console.log(mod.plus1(1), mod.minus1(1))",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "old")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "2 0");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_export_detection_ignores_comments_and_literals() {
        let root = std::env::temp_dir().join(format!(
            "rust-anything-shadow-default-export-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("ghost.ts");
        std::fs::write(
            &path,
            "// export default 1\n\
             const text = 'export default function nope() {}'\n\
             const other = \"export { x as default }\"\n\
             /*\nexport { y as default }\n*/\n\
             export function plus1(n: number): number { return n + 1 }\n",
        )
        .unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export default function real() {}\n").unwrap();
        assert!(super::has_default_export(&path));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_export_detection_ignores_type_only_exports_and_regex_literals() {
        let root = std::env::temp_dir().join(format!(
            "rust-anything-shadow-default-type-only-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("ghost.ts");
        std::fs::write(
            &path,
            "type T = number\n\
             export type { T as default }\n\
             export function test(s: string): boolean {\n\
               return /export default/.test(s)\n\
             }\n",
        )
        .unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export { type T as default }\n").unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export default interface Foo { x: number }\n").unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export default[1, 2]\n").unwrap();
        assert!(super::has_default_export(&path));
        std::fs::write(&path, "export { value as default }\n").unwrap();
        assert!(super::has_default_export(&path));
        std::fs::write(&path, "export { value as default } from './values.ts'\n").unwrap();
        assert!(super::has_default_export(&path));
        std::fs::write(&path, "export { type T as default } from './values.ts'\n").unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export type { T as default } from './values.ts'\n").unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export * as default from './values.ts'\n").unwrap();
        assert!(super::has_default_export(&path));
        std::fs::write(&path, "export * as ns from './values.ts'\n").unwrap();
        assert!(!super::has_default_export(&path));
        std::fs::write(&path, "export type * as default from './values.ts'\n").unwrap();
        assert!(!super::has_default_export(&path));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_keeps_a_constant_default_export_without_a_space() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export default[1, 2]\n\
                      export function plus1(n: number): number { return n + 1 }\n";
        let (root, crate_dir) = bridged("array-default-ts", "array.ts", source);
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const mod = await import(pathToFileURL(process.argv[1]).href)\n\
                 console.log(JSON.stringify(mod.default), mod.plus1(1))",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "old")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[1,2] 2");
        let _ = std::fs::remove_dir_all(root);

        let source = "const value = [1, 2]\n\
                      export {\n  value as default,\n}\n\
                      export function plus1(n: number): number { return n + 1 }\n";
        let (root, crate_dir) = bridged("listed-default-ts", "listed.ts", source);
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let text = std::fs::read_to_string(&shadow.path).unwrap();
        assert!(text.contains("export { default } from"), "{text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_ignores_a_default_export_inside_a_block_comment() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "/*\nexport default function ghost(): void {}\n*/\n\
                      export function plus1(n: number): number { return n + 1 }\n";
        let (root, crate_dir) = bridged("commented-default-ts", "commented.ts", source);
        let shadow = super::shadow(&crate_dir, None).unwrap();
        let out = std::process::Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e"])
            .arg(
                "import { pathToFileURL } from 'node:url'\n\
                 const mod = await import(pathToFileURL(process.argv[1]).href)\n\
                 console.log(mod.plus1(1))",
            )
            .arg(&shadow.path)
            .current_dir(&root)
            .env("RUST_ANYTHING_MODE", "old")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "2");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn python_shadow_helpers_come_from_driver_py() {
        let helpers = py_helpers();
        assert!(helpers.contains("BIG = 2 ** 53"));
        assert!(helpers.contains("def enc("));
        assert!(helpers.contains("def enc_str("));
        assert!(helpers.contains("def standard_value("));
        assert!(helpers.contains("def canon("));
        assert!(!helpers.contains("def dec("));
    }

    #[test]
    fn an_out_under_a_file_names_the_file() {
        // Issue #1749: the folder could not be created, and the error named nothing.
        let source = "def shout(s: str) -> str:\n    return s.upper() + \"!\"\n";
        let (root, crate_dir) = bridged("out-under-file", "shout.py", source);
        let notes = root.join("notes.txt");
        std::fs::write(&notes, "").unwrap();
        let out = notes.join("shout_shadow.py");
        let refused = format!("{:#}", super::shadow(&crate_dir, Some(&out)).unwrap_err());
        assert!(
            refused.starts_with(&format!("creating {}: ", notes.display())),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn until_is_the_first_second_after_that_utc_day() {
        assert_eq!(super::end_of_day("1970-01-01").unwrap(), 86_400);
        assert_eq!(super::end_of_day("2000-02-29").unwrap(), 951_868_800);
        assert_eq!(super::end_of_day("2026-12-31").unwrap(), 1_798_761_600);
        for bad in [
            "2026-02-29",
            "2026-13-01",
            "2026-1-01",
            "26-01-01",
            "2026-01-01T00",
            "soon",
        ] {
            assert!(super::end_of_day(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_mirror_is_checked_before_anything_is_written() {
        let source = "def shout(s):\n    return s.upper()\n";
        let (root, crate_dir) = bridged("mirror-checks", "shout.py", source);
        let refused = |mirror: super::Mirror| {
            super::shadow_with(&crate_dir, None, &mirror)
                .unwrap_err()
                .to_string()
        };
        let sample = refused(super::Mirror {
            sample: Some(0.0),
            ..Default::default()
        });
        assert!(sample.contains("above 0 and at most 1"), "{sample}");
        let until = refused(super::Mirror {
            until: Some("2026-02-30".into()),
            ..Default::default()
        });
        assert!(until.contains("YYYY-MM-DD"), "{until}");
        let named = refused(super::Mirror {
            side_effects: vec!["save".into()],
            ..Default::default()
        });
        assert!(
            named.contains("no ported function or class is called `save`"),
            "{named}"
        );
        assert!(!crate_dir.join("shadow").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn python_shadow_journals_mismatches_and_leaves_side_effects_and_expired_calls_alone() {
        if python().is_none() {
            return;
        }
        let source = "def shout(s, end=\"!\"):\n    return s.upper() + end\n\n\n\
                      def save(s):\n    return len(s)\n";
        let stand_in = "calls = []\n\n\ndef shout(s, end=\"!\"):\n    calls.append(\"shout\")\n    return s + end\n\n\n\
                        def save(s):\n    calls.append(\"save\")\n    return 0\n";
        let script = "import json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      s.on_mismatch(lambda m: None)\n\
                      out = [s.shout(\"a\"), s.shout(\"b\", end=\"?\"), s.save(\"abc\")]\n\
                      print(json.dumps({\"out\": out, \"stats\": s.stats, \"native\": s._native.calls}))\n";
        let dir =
            std::env::temp_dir().join(format!("rust-anything-journal-py-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join("mismatches.jsonl");
        let mirror = super::Mirror {
            side_effects: vec!["save".into()],
            ..Default::default()
        };
        let out = python_mirror("journal", source, stand_in, script, &mirror, Some(&journal));
        assert_eq!(out["out"], serde_json::json!(["A!", "B?", 3]), "{out}");
        assert_eq!(
            out["native"],
            serde_json::json!(["shout", "shout"]),
            "{out}"
        );
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["fn"], "shout");
        assert_eq!(lines[0]["args"], serde_json::json!(["a"]));
        assert_eq!(lines[0]["expected"], serde_json::json!({ "ok": "A!" }));
        assert_eq!(lines[0]["actual"], serde_json::json!({ "ok": "a!" }));
        assert_eq!(lines[1]["kwargs"], serde_json::json!({ "end": "?" }));

        let expired = super::Mirror {
            until: Some("2000-01-01".into()),
            ..Default::default()
        };
        let _ = std::fs::remove_file(&journal);
        let out = python_mirror(
            "expired",
            source,
            stand_in,
            script,
            &expired,
            Some(&journal),
        );
        assert_eq!(out["native"], serde_json::json!([]), "{out}");
        assert!(!journal.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn typescript_shadow_journals_mismatches_and_leaves_side_effects_and_expired_calls_alone() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export function shout(s: string): string { return s.toUpperCase() + '!' }\n\
                      export function save(s: string): number { return s.length }\n\
                      export class Counter {\n  private n = 0\n  add(k: number): number { this.n += k; return this.n }\n}\n";
        let (root, crate_dir) = bridged("journal-ts", "loud.ts", source);
        std::fs::write(
            crate_dir.join("index.cjs"),
            "const calls = []\nexports.calls = calls\n\
             exports.shout = (s) => { calls.push('shout'); return s + '!' }\n\
             exports.save = (s) => { calls.push('save'); return 0 }\n\
             exports.Counter = class { constructor() { calls.push('Counter'); this.n = 0 } add(k) { this.n += 2 * k; return this.n } }\n",
        )
        .unwrap();
        let journal = root.join("mismatches.jsonl");
        let run = |mirror: &super::Mirror| {
            let out = root.join("shadow").join("loud.shadow.ts");
            let _ = std::fs::remove_file(&out);
            let shadow = super::shadow_with(&crate_dir, Some(&out), mirror).unwrap();
            let out = std::process::Command::new("node")
                .args(["--no-warnings", "--input-type=module", "-e"])
                .arg(
                    "import { pathToFileURL } from 'node:url'\n\
                     import { createRequire } from 'node:module'\n\
                     const s = await import(pathToFileURL(process.argv[1]).href)\n\
                     s.onMismatch(() => {})\n\
                     const c = new s.Counter()\n\
                     const out = [s.shout('a'), s.save('abc'), c.add(1)]\n\
                     const native = createRequire(import.meta.url)(process.argv[2]).calls\n\
                     console.log(JSON.stringify({ out, stats: s.shadowStats, native }))",
                )
                .arg(&shadow.path)
                .arg(crate_dir.join("index.cjs"))
                .current_dir(&root)
                .env_remove("RUST_ANYTHING_MODE")
                .env(super::JOURNAL_ENV, &journal)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
        };
        let mirror = super::Mirror {
            side_effects: vec!["save".into()],
            ..Default::default()
        };
        let out = run(&mirror);
        assert_eq!(out["out"], serde_json::json!(["A!", 3, 1]), "{out}");
        assert_eq!(
            out["native"],
            serde_json::json!(["Counter", "shout"]),
            "{out}"
        );
        assert_eq!(out["stats"]["mismatches"], 2, "{out}");
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "class calls are not journaled: {lines:?}");
        assert_eq!(lines[0]["fn"], "shout");
        assert_eq!(lines[0]["args"], serde_json::json!(["a"]));
        assert_eq!(lines[0]["actual"], serde_json::json!({ "ok": "a!" }));

        std::fs::remove_file(&journal).unwrap();
        let expired = super::Mirror {
            until: Some("2000-01-01".into()),
            ..Default::default()
        };
        let out = run(&expired);
        assert_eq!(out["out"], serde_json::json!(["A!", 3, 1]), "{out}");
        assert_eq!(out["native"], serde_json::json!([]), "{out}");
        assert!(!journal.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_journal_hint_is_given_only_where_a_function_can_fill_the_journal() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let both = super::journal_notes(&names(&["sign", "class Counter"]), "rust/lib-rs");
        assert_eq!(both.len(), 2, "{both:?}");
        assert!(both[0].contains("fuzz rust/lib-rs --journal <file> --keep"));
        assert!(
            both[1].contains("class method or constructor") && both[1].contains("not journaled")
        );
        let functions = super::journal_notes(&names(&["sign"]), "rust/lib-rs");
        assert_eq!(functions.len(), 1);
        assert!(functions[0].contains("--journal"));
        let classes = super::journal_notes(&names(&["class Counter"]), "rust/lib-rs");
        assert_eq!(classes.len(), 1, "{classes:?}");
        assert!(!classes[0].contains("--journal") && classes[0].contains("only classes"));
        assert!(super::journal_notes(&[], "rust/lib-rs").is_empty());
    }

    fn save_settings(crate_dir: &Path, tolerance: Option<f64>, any_order: bool, messages: bool) {
        let mut m = crate::bridge::Manifest::load(crate_dir).unwrap();
        m.float_tolerance = tolerance;
        m.ignore_key_order = any_order;
        m.messages = messages;
        m.save(crate_dir).unwrap();
    }

    #[test]
    fn the_shadow_modules_bake_in_the_saved_comparison_settings() {
        let generated = |name: &str, file: &str, source: &str, saved: bool| {
            let (root, crate_dir) = bridged(name, file, source);
            if saved {
                save_settings(&crate_dir, Some(1e-9), true, true);
            }
            let path = super::shadow_with(&crate_dir, None, &super::Mirror::default())
                .unwrap()
                .path;
            let text = std::fs::read_to_string(path).unwrap();
            let _ = std::fs::remove_dir_all(root);
            text
        };
        let ts = "export function half(x: number): number { return x / 2 }\n";
        let text = generated("settings-ts", "half.ts", ts, false);
        assert!(text.contains("const floatTolerance: number | null = null\n"));
        assert!(text.contains("const sortKeys: boolean = false\n"));
        assert!(text.contains("const compareMessages: boolean = false\n"));
        assert!(text.contains("if (!agrees(want, actual))"), "{text}");
        let text = generated("settings-ts-saved", "half.ts", ts, true);
        assert!(text.contains("const floatTolerance: number | null = 1e-9\n"));
        assert!(text.contains("const sortKeys: boolean = true\n"));
        assert!(text.contains("const compareMessages: boolean = true\n"));
        let py = "def half(x):\n    return x / 2\n";
        let text = generated("settings-py", "half.py", py, false);
        assert!(text.contains("_TOLERANCE = None\n_SORT = False\n_MESSAGES = False\n"));
        assert!(!text.contains("canon(want, False)"), "{text}");
        assert!(text.contains("def same(expected, actual, sort, messages=False):"));
        let text = generated("settings-py-saved", "half.py", py, true);
        assert!(text.contains("_TOLERANCE = 1e-9\n_SORT = True\n_MESSAGES = True\n"));
    }

    #[test]
    fn typescript_shadow_compares_rejected_constructors_and_rethrows_the_original() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export const negative = new RangeError('negative start')\n\
                      export class Counter {\n\
                        constructor(n: number) { if (n < 0) throw negative }\n\
                        value(): number { return 1 }\n\
                      }\n";
        let (root, crate_dir) = bridged("ctor-errors-ts", "counter.ts", source);
        std::fs::write(
            crate_dir.join("index.cjs"),
            "exports.Counter = class { constructor(n) {\n\
               if (n === -2) throw new TypeError('negative start')\n\
               if (n === -3) throw new RangeError('negative start')\n\
               if (n === -4) throw new RangeError('different')\n\
               if (n === -5) throw Object.assign(new RangeError('negative start'), { code: 'RUST_PANIC' })\n\
             } }\n",
        )
        .unwrap();
        let journal = root.join("mismatches.jsonl");
        let run = |file: &str, mirror: &super::Mirror| {
            let path = root.join(file);
            super::shadow_with(&crate_dir, Some(&path), mirror).unwrap();
            let out = std::process::Command::new("node")
                .args(["--no-warnings", "--experimental-strip-types", "--input-type=module", "-e"])
                .arg(
                    r#"import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
import { negative } from './counter.ts'
const s = await import(pathToFileURL(process.argv[1]).href)
const seen = []
s.onMismatch(m => seen.push([m.fn, m.args[0], m.expected.error_type, m.actual.ok ?? m.actual.error_type]))
for (const n of [-1, -2, -3, -4, -5]) assert.throws(() => new s.Counter(n), e => e === negative)
assert.equal(s.shadowStats.mismatches, seen.length)
s.onMismatch(() => { throw new Error('reporting failed') })
assert.throws(() => new s.Counter(-1), e => e === negative)
console.log(JSON.stringify(seen))"#,
                )
                .arg(path)
                .current_dir(&root)
                .env("RUST_ANYTHING_MODE", "shadow")
                .env(super::JOURNAL_ENV, &journal)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(!journal.exists());
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
        };
        let accepted = serde_json::json!(["Counter constructor", -1, "RangeError", true]);
        let wrong = serde_json::json!(["Counter constructor", -2, "RangeError", "TypeError"]);
        let message = serde_json::json!(["Counter constructor", -4, "RangeError", "RangeError"]);
        let panic = serde_json::json!(["Counter constructor", -5, "RangeError", "RangeError"]);
        let all = super::Mirror::default();
        assert_eq!(
            run("default.ts", &all),
            serde_json::json!([accepted, wrong, panic])
        );
        save_settings(&crate_dir, None, false, true);
        assert_eq!(
            run("strict.ts", &all),
            serde_json::json!([accepted, wrong, message, panic])
        );
        let skip = super::Mirror {
            side_effects: vec!["Counter".into()],
            ..Default::default()
        };
        assert_eq!(run("skip.ts", &skip), serde_json::json!([]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn typescript_shadow_compares_errors_by_class_and_values_with_the_saved_settings() {
        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let source = "export class ParseError extends SyntaxError {}\n\
                      export function parse(s: string): number { throw new ParseError('unexpected ' + s) }\n\
                      export function check(s: string): number { throw new TypeError('bad ' + s) }\n\
                      export function boom(s: string): number { throw new Error(s) }\n\
                      export function num(s: string): number { return 0.1 + 0.2 }\n\
                      export function pair(s: string): object { return { a: 1, b: 2 } }\n";
        let (root, crate_dir) = bridged("errors-ts", "errs.ts", source);
        std::fs::write(
            crate_dir.join("index.cjs"),
            "exports.parse = (s) => { throw new SyntaxError('other words') }\n\
             exports.check = (s) => { throw new RangeError('bad ' + s) }\n\
             exports.boom = (s) => { throw Object.assign(new Error(s), { code: 'RUST_PANIC' }) }\n\
             exports.num = (s) => 0.3\n\
             exports.pair = (s) => ({ b: 2, a: 1 })\n",
        )
        .unwrap();
        let run = || {
            let out = root.join("shadow").join("errs.shadow.ts");
            let _ = std::fs::remove_file(&out);
            let shadow =
                super::shadow_with(&crate_dir, Some(&out), &super::Mirror::default()).unwrap();
            let out = std::process::Command::new("node")
                .args(["--no-warnings", "--experimental-strip-types", "--input-type=module", "-e"])
                .arg(
                    "import { pathToFileURL } from 'node:url'\n\
                     const s = await import(pathToFileURL(process.argv[1]).href)\n\
                     const names = []\n\
                     s.onMismatch(m => names.push(m.fn))\n\
                     for (const f of ['parse', 'check', 'boom', 'num', 'pair']) { try { s[f]('x') } catch {} }\n\
                     console.log(JSON.stringify(names))",
                )
                .arg(&shadow.path)
                .current_dir(&root)
                .env_remove("RUST_ANYTHING_MODE")
                .env_remove(super::JOURNAL_ENV)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
        };
        assert_eq!(
            run(),
            serde_json::json!(["check", "boom", "num", "pair"]),
            "a subclass of SyntaxError agrees with a SyntaxError of other words"
        );
        save_settings(&crate_dir, Some(1e-9), true, true);
        assert_eq!(run(), serde_json::json!(["parse", "check", "boom"]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn python_shadow_compares_errors_by_type_and_values_with_the_saved_settings() {
        let Some(python) = python() else {
            return;
        };
        let source = "def parse(s):\n    if s:\n        raise ValueError('unexpected ' + s)\n    return 0\n\n\n\
                      def error_text(e):\n    return 'user function'\n\n\n\
                      def code(s):\n    if s:\n        raise ValueError(2)\n    return 0\n\n\n\
                      def detail(s):\n    if s:\n        raise ValueError(s, 1)\n    return 0\n\n\n\
                      def matching(s):\n    if s:\n        raise ValueError(s, 1)\n    return 0\n\n\n\
                      def missing(s):\n    if s:\n        raise FileNotFoundError(2, 'missing', s)\n    return 0\n\n\n\
                      def check(s):\n    if s:\n        raise KeyError(s)\n    return 0\n\n\n\
                      def num(s):\n    return 0.1 + 0.2\n\n\n\
                      def pair(s):\n    return {'a': 1, 'b': 2}\n";
        let stand_in = "def parse(s):\n    raise ValueError('other words')\n\n\n\
                        def error_text(e):\n    return 'user function'\n\n\n\
                        def code(s):\n    raise ValueError('2')\n\n\n\
                        def detail(s):\n    raise ValueError(s, True)\n\n\n\
                        def matching(s):\n    raise ValueError(s, 1)\n\n\n\
                        def missing(s):\n    raise FileNotFoundError(2, 'missing', 'other')\n\n\n\
                        def check(s):\n    raise IndexError(s)\n\n\n\
                        def num(s):\n    return 0.3\n\n\n\
                        def pair(s):\n    return {'b': 2, 'a': 1}\n";
        let (root, crate_dir) = bridged("errors-py", "orig.py", source);
        let package = crate_dir.join("python/orig_rs");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("__init__.py"), stand_in).unwrap();
        let script = "import json, sys\n\
                      sys.path.insert(0, sys.argv[1])\n\
                      import orig_shadow as s\n\
                      assert s.error_text('x') == 'user function'\n\
                      names = []\n\
                      s.on_mismatch(lambda m: names.append(m['fn']))\n\
                      for f in ('parse', 'code', 'detail', 'matching', 'missing', 'check', 'num', 'pair'):\n    \
                          try:\n        getattr(s, f)('x')\n    except Exception:\n        pass\n\
                      print(json.dumps(names))\n";
        let run = || {
            let out = crate_dir.join("shadow").join("orig_shadow.py");
            let _ = std::fs::remove_file(&out);
            let shadow = super::shadow_with(&crate_dir, None, &super::Mirror::default()).unwrap();
            let out = std::process::Command::new(python)
                .args(["-c", script])
                .arg(shadow.path.parent().unwrap())
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env_remove("RUST_ANYTHING_MODE")
                .env_remove(super::JOURNAL_ENV)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            serde_json::from_str::<serde_json::Value>(stdout.lines().last().unwrap_or_default())
                .unwrap()
        };
        assert_eq!(
            run(),
            serde_json::json!(["code", "detail", "missing", "check", "num", "pair"])
        );
        save_settings(&crate_dir, Some(1e-9), true, true);
        assert_eq!(
            run(),
            serde_json::json!(["parse", "code", "detail", "missing", "check"])
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn python_shadow_does_not_call_project_enc_to_compare_exceptions() {
        if python().is_none() {
            return;
        }
        let source = r#"
calls = []

def enc(*args):
    calls.append(args)
    return "user function"

def check(n: int) -> int:
    if n:
        raise ValueError([n])
    return n
"#;
        let result = python_shadow(
            "error-encoder-py",
            source,
            &source.replace("raise ValueError([n])", "raise ValueError([1])"),
            r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import orig_shadow as s
import orig

seen = []
s.on_mismatch(lambda m: seen.append(m["args"]))
for n in (1, 2):
    try:
        s.check(n)
    except ValueError as error:
        assert error.args == ([n],)
assert not orig.calls, orig.calls
assert s.enc(3) == "user function"
print(json.dumps(seen))
"#,
        );
        assert_eq!(result, serde_json::json!([[2]]));
    }

    #[test]
    fn python_shadow_keeps_comparisons_private_when_project_exports_share_their_names() {
        if python().is_none() {
            return;
        }
        for name in [
            "error_args",
            "error_type",
            "same",
            "canon",
            "_driver_canon",
            "_driver_same",
            "_driver_enc",
            "_driver_error_text",
        ] {
            let source = format!(
                r#"
__all__ = ["{name}", "check"]

def {name}(text: str) -> str:
    return text.split(":", 1)[0]

def check(n: int) -> int:
    if n:
        raise ValueError(n)
    return n
"#
            );
            let result = python_shadow(
                &format!("compare-{name}-py"),
                &source,
                &source.replace(
                    "raise ValueError(n)",
                    "raise ValueError('2' if n == 2 else n)",
                ),
                &format!(
                    r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import orig_shadow as s

seen = []
s.on_mismatch(lambda m: seen.append(m["args"]))
assert s.check(0) == 0
for n in (2, 1):
    try:
        s.check(n)
    except ValueError as error:
        assert error.args == (n,)
    else:
        raise AssertionError("lost the original exception")
assert s.{name}("key:value") == "key"
print(json.dumps([seen, s.stats["calls"]]))
"#
                ),
            );
            assert_eq!(result, serde_json::json!([[[2]], 4]), "{name}");
        }
    }

    #[test]
    fn python_shadow_preserves_an_exception_it_cannot_describe() {
        if python().is_none() {
            return;
        }
        let source = "def fail(error):\n    if error:\n        raise error\n    return 0\n";
        let result = python_shadow(
            "unprintable-py",
            source,
            source,
            r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import orig_shadow as s

class Broken(Exception):
    def __str__(self):
        raise RuntimeError("cannot format")

error = Broken()
try:
    s.fail(error)
except Exception as caught:
    print(json.dumps(caught is error))
"#,
        );
        assert_eq!(result, true);
    }
}
