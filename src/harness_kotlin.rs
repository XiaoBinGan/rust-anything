//! The Kotlin side of record, build, diff and bench.
//!
//! Mirrors the Java harness, but compiles the original Kotlin sources with `kotlinc` into a
//! fat jar (`-include-runtime`, so the Kotlin stdlib is on the runtime classpath) and then
//! compiles the generated Java reflection driver and wrappers against that jar. Kotlin
//! static methods are callable from Java, so the same `rustanything.RustAnythingDriver`
//! is used for record, diff and bench.

use crate::walk::Canonical;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::bridge::Manifest;
use crate::harness::{BenchRow, CASES, DiffOutcome, Scratch};

const WORK_DIR: &str = ".rust-anything";

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let _scratch = crate::harness::scratch_cwd(cmd)?;
    let output = cmd.output().with_context(|| format!("running {what}"))?;
    if !output.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let tail: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with("Picked up JAVA_TOOL_OPTIONS"))
            .rev()
            .take(30)
            .collect();
        bail!(
            "{what} failed ({}):\n{}",
            output.status,
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
    }
    Ok(())
}

fn java_files(dir: &Path) -> Vec<PathBuf> {
    files_with_ext(dir, "java")
}

fn files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    crate::walk::builder(dir)
        .require_git(false)
        .build()
        .flatten()
        .map(|e| e.into_path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect()
}

/// The `CLASSPATH` variable's entries: the classes a unit imports from outside its tree, which a
/// Gradle or Maven module compiles against. Made absolute, since kotlinc, javac and java run in a
/// scratch folder; a `lib/*` entry keeps its `*`.
fn user_classpath() -> Vec<PathBuf> {
    std::env::var_os("CLASSPATH")
        .map(|v| {
            std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| std::path::absolute(&p).unwrap_or(p))
                .collect()
        })
        .unwrap_or_default()
}

/// Classpath for a generated driver run: generated classes, the original Kotlin fat jar when
/// recording (the Rust side needs no Kotlin sources), and the unit's own dependencies.
struct Classpath {
    classes: PathBuf,
    original_jar: Option<PathBuf>,
    user: Vec<PathBuf>,
}

impl Classpath {
    fn value(&self) -> Result<OsString> {
        let mut parts = vec![self.classes.as_path()];
        if let Some(jar) = &self.original_jar {
            parts.push(jar.as_path());
        }
        parts.extend(self.user.iter().map(PathBuf::as_path));
        std::env::join_paths(parts).context("building Java classpath")
    }
}

fn needs_android_sdk(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == std::ffi::OsStr::new("androidTest"))
        || std::fs::read_to_string(path).is_ok_and(|text| {
            crate::lang::kotlin::scan(&text)
                .imports
                .iter()
                .any(|import| {
                    let spec = import.specifier.as_str();
                    spec.starts_with("android.")
                        || spec.starts_with("androidx.")
                        || spec.starts_with("com.google.android.")
                })
        })
}

// RUST_ANYTHING_KOTLINC_ARGS is a list of literal compiler arguments, not
// shell syntax. Spaces are preserved. A value cannot contain a semicolon.
fn extra_kotlinc_args(value: Option<OsString>) -> Result<Vec<OsString>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let value = value
        .to_str()
        .context("RUST_ANYTHING_KOTLINC_ARGS requires UTF-8")?;
    anyhow::ensure!(
        !value.contains(['\n', '\r']),
        "RUST_ANYTHING_KOTLINC_ARGS must be a single line"
    );
    Ok(value
        .split(';')
        .filter(|s| !s.is_empty())
        .map(OsString::from)
        .collect())
}

// All three tools accept one double-quoted argument per line. Preserve the
// existing Windows path conversion for kotlinc only. Arbitrary compiler
// options and JVM properties can contain literal backslashes.
fn write_args<'a>(
    cmd: &mut Command,
    path: &Path,
    args: impl Iterator<Item = &'a OsString>,
    kotlin_paths: usize,
) -> Result<()> {
    let mut text = String::new();
    for (i, arg) in args.enumerate() {
        let value = arg.to_str().context("JVM argument files require UTF-8")?;
        anyhow::ensure!(
            !value.contains(['\n', '\r']),
            "JVM argument files require one line per argument"
        );
        let slash = if cfg!(windows) && i < kotlin_paths {
            "/"
        } else {
            "\\\\"
        };
        text.push('"');
        text.push_str(&value.replace('\\', slash).replace('"', "\\\""));
        text.push_str("\"\n");
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    let mut flag = OsString::from("@");
    flag.push(std::path::absolute(path)?);
    cmd.arg(flag);
    Ok(())
}

// kotlinc.bat reaches cmd.exe's 8191-character limit well before the
// Win32 process limit. Reserve room for the wrapper and its JVM arguments.
fn compiler_args(
    cmd: &mut Command,
    work: &Path,
    args: &[OsString],
    extra: &[OsString],
) -> Result<()> {
    let threshold = if cfg!(windows) { 4_000 } else { 28_000 };
    let all = args.iter().chain(extra);
    if all.clone().map(|a| a.len() + 3).sum::<usize>() <= threshold {
        cmd.args(all);
        return Ok(());
    }
    write_args(cmd, &work.join("kotlinc-args.txt"), all, args.len())
}

// Neither java nor javac goes through the Kotlin batch wrapper. Only
// Windows needs a spill here. Unix callers can pass native non-UTF-8 paths.
fn java_command(program: &str, args: &[OsString]) -> Result<(Command, Option<Scratch>)> {
    let mut cmd = Command::new(program);
    if cfg!(windows) && args.iter().map(|a| a.len() + 3).sum::<usize>() > 28_000 {
        let guard = java_argfile(&mut cmd, args)?;
        Ok((cmd, Some(guard)))
    } else {
        cmd.args(args);
        Ok((cmd, None))
    }
}

fn java_argfile(cmd: &mut Command, args: &[OsString]) -> Result<Scratch> {
    if cmd.get_program() == "javac" {
        // -encoding only selects the source encoding. Set the compiler
        // JVM's default charset before javac reads the UTF-8 argument file.
        cmd.arg("-J-Dfile.encoding=UTF-8");
    } else {
        // The Windows java launcher decodes these bytes in its native code
        // page, independently of -Dfile.encoding. Never guess at a path.
        anyhow::ensure!(
            args.iter().all(|arg| arg.as_encoded_bytes().is_ascii()),
            "long Windows java commands need ASCII arguments: shorten CLASSPATH \
             to avoid the argument file or use ASCII project and dependency paths"
        );
    }
    let dir = Scratch(crate::app::temp_dir("jvm-args")?);
    write_args(cmd, &dir.path().join("args.txt"), args.iter(), 0)?;
    Ok(dir)
}

// kotlinc can succeed without writing the requested output, for example
// with -help or a second -d. Never put the previous original on the classpath.
fn fresh_jar(jar: &Path, compile: impl FnOnce() -> Result<()>) -> Result<()> {
    match std::fs::remove_file(jar) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing stale {}", jar.display())),
    }
    compile()?;
    let output = std::fs::symlink_metadata(jar)
        .with_context(|| format!("kotlinc did not produce {}", jar.display()))?;
    anyhow::ensure!(
        output.is_file() && output.len() > 0,
        "kotlinc did not produce a nonempty regular file at {}",
        jar.display()
    );
    Ok(())
}

fn rust_wrapper_sources(dir: &Path) -> Vec<PathBuf> {
    java_files(dir)
        .into_iter()
        .filter(|p| !p.ends_with("rustanything/RustAnythingJson.java"))
        .filter(|p| !crate::harness_java::is_shadow(p))
        .collect()
}

/// Compiles the support driver and either the original Kotlin sources (`rust: false`) or
/// the generated Java JNI wrappers (`rust: true`).
fn compile(crate_dir: &Path, m: &Manifest, rust: bool) -> Result<Classpath> {
    let crate_dir = crate_dir.canonical()?;
    let work = crate_dir.join(WORK_DIR);
    let support = work.join("kotlin-support/rust-anything");
    std::fs::create_dir_all(&support)?;
    std::fs::write(
        support.join("RustAnythingJson.java"),
        crate::codegen_kotlin::JSON_JAVA,
    )?;
    std::fs::write(
        support.join("RustAnythingDriver.java"),
        crate::codegen_kotlin::DRIVER_JAVA,
    )?;

    let classes = work.join(if rust {
        "kotlin-rust"
    } else {
        "kotlin-original"
    });
    if classes.exists() {
        std::fs::remove_dir_all(&classes)?;
    }
    std::fs::create_dir_all(&classes)?;

    let user = user_classpath();
    let mut original_jar = None;
    let mut cp = Vec::new();
    if !rust {
        let jar = work.join("kotlin-original.jar");
        let ws = crate::lang::kotlin::discover(&m.root)?;
        let all: Vec<PathBuf> = ws
            .files
            .iter()
            .filter(|f| f.kind == crate::ts::discover::FileKind::Source)
            .map(|f| m.root.join(&f.path))
            .collect();
        // Compile the unit being ported plus its local dependencies: an `app/Api.kt` may
        // import `util/Helpers.kt` outside the unit. Keep Android-only sources (Activities,
        // Compose, androidx imports) out, since they need an SDK classpath the host lacks.
        let unit = m.root.join(&m.unit);
        let sources: Vec<PathBuf> = all
            .iter()
            .filter(|p| p.starts_with(&unit) || !needs_android_sdk(p))
            .cloned()
            .collect();
        let sources = if sources.is_empty() { all } else { sources };
        let mut cmd = Command::new("kotlinc");
        let mut kotlinc_args: Vec<OsString> = vec![
            OsString::from("-include-runtime"),
            OsString::from("-d"),
            jar.clone().into_os_string(),
        ];
        // The classes the unit imports from outside its tree, as a Gradle module compiles
        // against its dependencies.
        if !user.is_empty() {
            kotlinc_args.push(OsString::from("-cp"));
            kotlinc_args.push(std::env::join_paths(&user).context("building Java classpath")?);
        }
        kotlinc_args.extend(sources.iter().map(|p| p.clone().into_os_string()));
        let extra = extra_kotlinc_args(std::env::var_os("RUST_ANYTHING_KOTLINC_ARGS"))?;
        compiler_args(&mut cmd, &work, &kotlinc_args, &extra)?;
        fresh_jar(&jar, || run(&mut cmd, "kotlinc (original sources)")).map_err(|e| {
            let text = format!("{e:#}");
            if missing_classes(&text) {
                anyhow::anyhow!(
                    "{text}\n\nThe sources use classes from outside their tree (a library or another \
                     module). Set CLASSPATH to the jars and class folders the project builds against \
                     and run again: kotlinc and the driver both read it."
                )
            } else {
                e
            }
        })?;
        original_jar = Some(jar.clone());
        cp.push(jar);
    }

    let mut sources = java_files(&work.join("kotlin-support"));
    if rust {
        sources.extend(rust_wrapper_sources(&crate_dir.join("java")));
    }
    cp.extend(user.iter().cloned());
    let mut args = Vec::from(["-encoding", "UTF-8", "-nowarn"].map(OsString::from));
    if !cp.is_empty() {
        args.push("-cp".into());
        args.push(std::env::join_paths(&cp).context("building Java classpath")?);
    }
    args.push("-d".into());
    args.push(classes.as_os_str().to_owned());
    args.extend(sources.into_iter().map(PathBuf::into_os_string));
    let (mut javac, _argfile) = java_command("javac", &args)?;
    run(
        &mut javac,
        if rust {
            "javac (driver and wrapper classes)"
        } else {
            "javac (driver against original Kotlin classes)"
        },
    )?;
    Ok(Classpath {
        classes,
        original_jar,
        user,
    })
}

/// Whether kotlinc failed on types it could not find, as a Gradle or Maven module compiled
/// without its dependencies does.
fn missing_classes(kotlinc: &str) -> bool {
    kotlinc.contains("error: unresolved reference")
}

/// Java class files for a dexed on-device run: the support driver plus either the original
/// Kotlin fat jar (`rust: false`) or the generated JNI wrappers (`rust: true`).
pub(crate) fn android_classes(
    crate_dir: &Path,
    m: &Manifest,
    rust: bool,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let cp = compile(crate_dir, m, rust)?;
    let jars = cp.original_jar.into_iter().collect();
    Ok((cp.classes, jars))
}

fn driver_command(
    crate_dir: &Path,
    m: &Manifest,
    mode: &str,
    cases: &Path,
    out: &Path,
    min_ms: u64,
    rust: bool,
) -> Result<(Command, Option<Scratch>)> {
    let cp = compile(crate_dir, m, rust)?;
    let targets = crate_dir.canonical()?.join(WORK_DIR).join("targets.json");
    std::fs::write(&targets, crate::codegen_kotlin::targets(m).to_string())?;
    let mut args = Vec::from(["-XX:-UsePerfData", "-Dfile.encoding=UTF-8"].map(OsString::from));
    if m.messages {
        args.push("-Drust-anything.messages=true".into());
    }
    if m.ignore_key_order {
        args.push("-Drust-anything.keyorder=sort".into());
    }
    if rust {
        let lib = crate::harness_c::built_library(crate_dir, m)?;
        let mut property = OsString::from(format!("-Drust-anything.lib.{}=", m.lib_name()));
        property.push(lib.canonical()?);
        args.push(property);
    }
    args.extend([
        "-cp".into(),
        cp.value()?,
        "rustanything.RustAnythingDriver".into(),
        mode.into(),
        targets.into_os_string(),
        std::path::absolute(cases)?.into_os_string(),
        std::path::absolute(out)?.into_os_string(),
        min_ms.to_string().into(),
    ]);
    java_command("java", &args)
}

fn driver(
    crate_dir: &Path,
    m: &Manifest,
    mode: &str,
    cases: &Path,
    out: &Path,
    min_ms: u64,
    rust: bool,
) -> Result<()> {
    let (mut cmd, _argfile) = driver_command(crate_dir, m, mode, cases, out, min_ms, rust)?;
    run(&mut cmd, &format!("java driver ({mode})"))
}

pub fn record(
    crate_dir: &Path,
    m: &Manifest,
    cases: &[Value],
    sandbox: Option<&Path>,
) -> Result<PathBuf> {
    std::fs::create_dir_all(crate_dir.join(WORK_DIR))?;
    let out = crate_dir.join(CASES);
    let _lock = crate::harness_c::driver_lock(crate_dir)?;
    // The watchdog runs each part to completion before constructing the
    // next command. Keep this part's argument file alive until then.
    let mut argfile = None;
    crate::harness::record_cases(
        cases,
        &crate_dir.join(WORK_DIR),
        &out,
        "java driver (record)",
        sandbox,
        |inputs, part| {
            let (cmd, guard) = driver_command(crate_dir, m, "record", inputs, part, 0, false)?;
            argfile = guard;
            Ok(cmd)
        },
    )?;
    drop(argfile);
    Ok(out)
}

pub fn diff(crate_dir: &Path, m: &Manifest) -> Result<DiffOutcome> {
    crate::harness::with_recording(crate_dir, |input| diff_from(crate_dir, m, input))
        .map(|(result, _)| result)
}

pub(crate) fn diff_from(
    crate_dir: &Path,
    m: &Manifest,
    cases: std::path::PathBuf,
) -> Result<DiffOutcome> {
    if !cases.exists() {
        bail!(
            "no {CASES} in {} (run `rust-anything record` first)",
            crate_dir.display()
        );
    }
    let out = crate::harness::fresh_result(crate_dir, "diff")?;
    let _lock = crate::harness_c::driver_lock(crate_dir)?;
    let (mut cmd, _argfile) = driver_command(crate_dir, m, "diff", &cases, &out, 0, true)?;
    let output = crate::harness::watched(&mut cmd, &crate_dir.join(WORK_DIR), &cases);
    crate::harness::read_driver_result(crate_dir, &out, "Kotlin driver (diff)", output)
}

pub fn bench(crate_dir: &Path, m: &Manifest, min_ms: u64) -> Result<Vec<BenchRow>> {
    let cases = crate_dir.join(CASES);
    if !cases.exists() {
        bail!(
            "no {CASES} in {} (run `rust-anything record` first)",
            crate_dir.display()
        );
    }
    let _lock = crate::harness_c::driver_lock(crate_dir)?;
    let mut timings = Vec::new();
    for rust in [false, true] {
        let out = crate_dir.join(WORK_DIR).join(if rust {
            "bench-rust.json"
        } else {
            "bench-original.json"
        });
        timings.push(crate::harness_c::timings(&out, || {
            driver(crate_dir, m, "bench", &cases, &out, min_ms, rust)
        })?);
    }
    Ok(crate::harness::bench_rows(m, &timings[0], &timings[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_compiler_must_replace_the_original_jar() {
        let dir = Scratch(crate::app::temp_dir("kotlin-jar").unwrap());
        let jar = dir.path().join("kotlin-original.jar");
        std::fs::write(&jar, b"old").unwrap();
        let error = fresh_jar(&jar, || Ok(())).unwrap_err();
        assert!(error.to_string().contains("kotlinc did not produce"));
        assert!(!jar.exists());
        assert!(fresh_jar(&jar, || std::fs::write(&jar, b"").map_err(Into::into)).is_err());
        fresh_jar(&jar, || {
            assert!(!jar.exists());
            std::fs::write(&jar, b"new")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(jar).unwrap(), b"new");
    }

    #[test]
    fn uncleared_stale_jar_stops_compilation() {
        let dir = Scratch(crate::app::temp_dir("kotlin-jar-blocked").unwrap());
        let jar = dir.path().join("kotlin-original.jar");
        std::fs::create_dir(&jar).unwrap();
        assert!(fresh_jar(&jar, || panic!("compiler must not run")).is_err());
        assert!(jar.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn compiler_cannot_substitute_a_link_to_an_old_jar() {
        let dir = Scratch(crate::app::temp_dir("kotlin-jar-link").unwrap());
        let jar = dir.path().join("kotlin-original.jar");
        let old = dir.path().join("old.jar");
        std::fs::write(&old, b"stale").unwrap();
        assert!(
            fresh_jar(&jar, || {
                std::os::unix::fs::symlink(&old, &jar)?;
                Ok(())
            })
            .is_err()
        );
    }

    #[test]
    fn short_kotlin_source_lists_keep_native_path_arguments() {
        let mut cmd = Command::new("kotlinc");
        let args = [OsString::from("src/one with spaces.kt")];
        compiler_args(&mut cmd, Path::new("."), &args, &[]).unwrap();
        assert!(cmd.get_args().eq(&args));
    }

    #[test]
    fn long_kotlin_source_lists_use_one_quoted_argfile() {
        let work = crate::app::temp_dir("kotlinc args").unwrap();
        let mut args = vec![OsString::from("-cp"), OsString::from(r#"a b\c"d"#)];
        args.extend((0..2300).map(|i| OsString::from(format!("source {i}.kt"))));
        let mut cmd = Command::new("kotlinc");
        compiler_args(&mut cmd, &work, &args, &[]).unwrap();
        let file = work.join("kotlinc-args.txt");
        assert_eq!(cmd.get_args().count(), 1);
        assert_eq!(
            cmd.get_args().next().unwrap(),
            format!("@{}", file.display()).as_str()
        );
        let text = std::fs::read_to_string(file).unwrap();
        let expected = if cfg!(windows) {
            r#""a b/c\"d""#
        } else {
            r#""a b\\c\"d""#
        };
        assert_eq!(text.lines().nth(1), Some(expected));
        assert_eq!(text.lines().last(), Some("\"source 2299.kt\""));
        std::fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn extra_kotlin_options_remain_literal_in_both_invocations() {
        let value = r#"-Xfriend-paths=C:\build out\lib;;-P;key="value""#;
        let extra = extra_kotlinc_args(Some(value.into())).unwrap();
        assert_eq!(extra.len(), 3);
        assert_eq!(extra[0], r#"-Xfriend-paths=C:\build out\lib"#);
        let dir = Scratch(crate::app::temp_dir("kotlin-options").unwrap());
        let mut short = Command::new("kotlinc");
        compiler_args(&mut short, dir.path(), &[], &extra).unwrap();
        assert!(short.get_args().eq(&extra));
        let mut long = Command::new("kotlinc");
        compiler_args(&mut long, dir.path(), &["a".repeat(29_000).into()], &extra).unwrap();
        let text = std::fs::read_to_string(dir.path().join("kotlinc-args.txt")).unwrap();
        assert_eq!(
            text.lines().nth(1),
            Some(r#""-Xfriend-paths=C:\\build out\\lib""#)
        );
        assert_eq!(text.lines().last(), Some(r#""key=\"value\"""#));
        assert!(extra_kotlinc_args(Some("bad\nvalue".into())).is_err());
    }

    #[test]
    fn java_argument_files_are_absolute_quoted_and_private_to_each_command() {
        let args = ["-cp".into(), OsString::from(r#"C:\classes a;D:\b"#)];
        let mut cmd = Command::new("java");
        let first = java_argfile(&mut cmd, &args).unwrap();
        let mut other = Command::new("javac");
        let second = java_argfile(&mut other, &["another".into()]).unwrap();
        let path = std::path::absolute(first.path().join("args.txt")).unwrap();
        let mut expected = OsString::from("@");
        expected.push(&path);
        assert!(cmd.get_args().eq([expected.as_os_str()]));
        assert_ne!(first.path(), second.path());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().nth(1), Some(r#""C:\\classes a;D:\\b""#));
        drop(first);
        assert!(!path.exists());
        assert!(second.path().join("args.txt").is_file());
    }

    #[test]
    fn java_argfile_encoding_depends_on_the_tool() {
        let args = ["-cp".into(), OsString::from(r"C:\dép\a b")];
        let mut javac = Command::new("javac");
        let dir = java_argfile(&mut javac, &args).unwrap();
        let mut flags = javac.get_args();
        assert_eq!(flags.next().unwrap(), "-J-Dfile.encoding=UTF-8");
        assert!(flags.next().unwrap().as_encoded_bytes().starts_with(b"@"));
        let text = std::fs::read_to_string(dir.path().join("args.txt")).unwrap();
        assert_eq!(text.lines().nth(1), Some(r#""C:\\dép\\a b""#));

        let mut java = Command::new("java");
        let Err(error) = java_argfile(&mut java, &args) else {
            panic!("java must not reinterpret a UTF-8 path in its native code page");
        };
        assert!(error.to_string().contains("shorten CLASSPATH"));
        assert_eq!(java.get_args().count(), 0);
        let (direct, guard) = java_command("java", &args).unwrap();
        assert!(guard.is_none());
        assert!(direct.get_args().eq(&args));
    }

    #[test]
    fn java_tools_spill_only_wide_windows_commands() {
        for program in ["java", "javac"] {
            let args = [OsString::from("-cp"), "x".repeat(30_000).into()];
            let (cmd, guard) = java_command(program, &args).unwrap();
            assert_eq!(guard.is_some(), cfg!(windows));
            if cfg!(windows) {
                assert_eq!(
                    cmd.get_args().count(),
                    if program == "javac" { 2 } else { 1 }
                );
            } else {
                assert!(cmd.get_args().eq(&args));
            }
            let (cmd, guard) = java_command(program, &args[..1]).unwrap();
            assert!(guard.is_none());
            assert!(cmd.get_args().eq(&args[..1]));
        }
    }

    #[cfg(unix)]
    #[test]
    fn wide_unix_classpaths_keep_non_utf8_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let args = [
            OsString::from("-cp"),
            OsString::from_vec(vec![0xff; 30_000]),
        ];
        for program in ["java", "javac"] {
            let (cmd, guard) = java_command(program, &args).unwrap();
            assert!(guard.is_none());
            assert!(cmd.get_args().eq(&args));
        }
    }

    #[test]
    fn needs_android_sdk_cases() {
        let dir = crate::app::temp_dir("kotlin-android-sdk").unwrap();

        // A file under src/androidTest/ is true even with no imports
        let android_test_dir = dir.join("src").join("androidTest");
        std::fs::create_dir_all(&android_test_dir).unwrap();
        let test_file = android_test_dir.join("EmptyTest.kt");
        std::fs::write(&test_file, "class EmptyTest\n").unwrap();
        assert!(needs_android_sdk(&test_file));

        // import androidx.core.Foo is true
        let androidx_file = dir.join("AndroidX.kt");
        std::fs::write(
            &androidx_file,
            "package com.example\nimport androidx.core.Foo\n",
        )
        .unwrap();
        assert!(needs_android_sdk(&androidx_file));

        // Indented import android.os.Bundle is true
        let indented_file = dir.join("Indented.kt");
        std::fs::write(
            &indented_file,
            "package com.example\n    import android.os.Bundle\n",
        )
        .unwrap();
        assert!(needs_android_sdk(&indented_file));

        // import com.google.android. is true
        let gms_file = dir.join("Gms.kt");
        std::fs::write(
            &gms_file,
            "package com.example\nimport com.google.android.material.button.MaterialButton\n",
        )
        .unwrap();
        assert!(needs_android_sdk(&gms_file));

        // import kotlin.math.abs is false
        let kotlin_file = dir.join("Math.kt");
        std::fs::write(
            &kotlin_file,
            "package com.example\nimport kotlin.math.abs\n\nfun f(x: Int) = abs(x)\n",
        )
        .unwrap();
        assert!(!needs_android_sdk(&kotlin_file));

        // A comment that mentions import android. mid-line is false
        let comment_file = dir.join("Comment.kt");
        std::fs::write(
            &comment_file,
            "package com.example\n// note: do not import android.os.Bundle\n/* another import android.widget */\n",
        )
        .unwrap();
        assert!(!needs_android_sdk(&comment_file));

        // A path that does not exist is false
        let nonexistent = dir.join("does_not_exist.kt");
        assert!(!needs_android_sdk(&nonexistent));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn android_imports_in_comments_and_strings_are_ignored() {
        let dir = crate::app::temp_dir("kotlin-android-text").unwrap();
        let cases = [
            (
                "Block.kt",
                "package com.example\n/*\nimport android.os.Bundle\n*/\nfun f() = 1\n",
                false,
            ),
            (
                "Raw.kt",
                "package com.example\nval sample = \"\"\"\nimport androidx.compose.runtime.Composable\n\"\"\"\n",
                false,
            ),
            (
                "Aliased.kt",
                "package com.example\nimport com.google.android.gms.tasks.Task as GmsTask\n",
                true,
            ),
        ];
        for (name, source, expected) in cases {
            let path = dir.join(name);
            std::fs::write(&path, source).unwrap();
            assert_eq!(needs_android_sdk(&path), expected, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests_shadow_sources {
    use super::*;

    #[test]
    fn kotlin_wrapper_sources_skip_java_shadow_classes() {
        let dir = std::env::temp_dir().join(format!(
            "ra-kotlin-shadow-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("rustanything")).unwrap();
        std::fs::write(dir.join("Foo.java"), "class Foo {}").unwrap();
        std::fs::write(
            dir.join("FooShadow.java"),
            format!("// {}", crate::codegen_java::SHADOW_MARK),
        )
        .unwrap();
        std::fs::write(
            dir.join("rustanything/RustAnythingJson.java"),
            "class RustAnythingJson {}",
        )
        .unwrap();
        let names: Vec<String> = rust_wrapper_sources(&dir)
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(names, ["Foo.java"]);
    }
}
