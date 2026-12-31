//! The program of a port translated by hand ([`crate::app::port_crate`]): `gate` builds it from
//! the code as it is, and no replay runs one from before the last edit.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::app::{PassingBuild, Tested, resolve_word, shell_quote, shell_split};
use crate::built_from::{self, Built, Place};
use crate::walk::Canonical;

/// What `gate` replays the recorded cases against when it is given no `--build`.
pub(crate) enum OwnBuild {
    /// The command line of the crate's program, just built.
    Made {
        run: String,
        /// Features of its crate that this build leaves off.
        left_out: Vec<String>,
        /// The build of the last full replay that passed, when gate did not make it.
        other: Option<PassingBuild>,
    },
    /// The build of the last full replay that passed, which still runs the code as it is.
    Saved(PassingBuild),
    /// The same after the code or a file of its command changed, when gate cannot build it.
    Changed(PassingBuild),
    /// The crate's programs, when there is not exactly one to run.
    Unnamed(Vec<String>),
}

/// Lets one gate of a port at a time work: a second one would build another version while the first
/// still runs the cases. Held until the file is dropped.
pub(crate) fn alone(crate_dir: &Path) -> Result<File> {
    let place = Place::port(crate_dir, Vec::new(), &crate::cache::shared_dir());
    let folder = place.folder();
    std::fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    let path = folder.join("gate.lock");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    if matches!(lock.try_lock(), Err(TryLockError::WouldBlock)) {
        eprintln!("waiting for another gate of {}", crate_dir.display());
    }
    lock.lock()?;
    Ok(lock)
}

/// Makes the next cargo command compile the code as it is, also after a file was put back with an
/// old date, which cargo does not notice. A crate cargo cannot read is left to the checks.
pub(crate) fn settle(crate_dir: &Path, target: &Path) -> Result<()> {
    match Port::read(crate_dir) {
        Ok(port) => Place::port(&port.dir, port.members, target).settle(),
        Err(_) => Ok(()),
    }
}

/// The port's own program, built into `target`. It gets the arguments of the last full replay that
/// passed, else the ones the recorded command gives the original.
pub(crate) fn own_build(
    repo: &Path,
    crate_dir: &Path,
    target: &Path,
    saved: Option<PassingBuild>,
    recorded: &[String],
) -> Result<OwnBuild> {
    let port = Port::read(crate_dir)?;
    let words = saved
        .as_ref()
        .and_then(|saved| shell_split(&saved.build).ok())
        .unwrap_or_default();
    let (before, program, after) = match (port.own_word(repo, &words), saved.clone()) {
        (Some((at, program)), _) => (&words[..at], Some(program), &words[at + 1..]),
        (None, Some(saved)) => {
            let current = runs_cargo(&words)
                || saved.tested.as_ref().is_some_and(|then| {
                    port.tested(repo, &words)
                        .is_some_and(|now| then.is_still(&now))
                });
            return Ok(if current {
                OwnBuild::Saved(saved)
            } else {
                OwnBuild::Changed(saved)
            });
        }
        (None, None) => (&[][..], port.default(), arguments(repo, recorded)),
    };
    let Some(program) = program else {
        let names = port.chosen().map(|p| p.name.clone()).collect();
        return Ok(OwnBuild::Unnamed(names));
    };
    let built = port.build(target, program)?;
    let built = built.to_string_lossy();
    let run = before
        .iter()
        .map(String::as_str)
        .chain([built.as_ref()])
        .chain(after.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    Ok(OwnBuild::Made {
        run,
        left_out: program.left_out.clone(),
        other: saved.filter(|saved| !saved.built_by_gate),
    })
}

/// Compiles what a `cargo run` would compile inside the first case, where it counts against the
/// time of that case. What cargo says is left to the case.
pub(crate) fn compile_first(repo: &Path, command: &[String]) {
    const MOST: usize = 64 << 20;
    if !runs_cargo(command) {
        return;
    }
    let words: Vec<String> = command
        .iter()
        .take_while(|word| *word != "--")
        .map(|word| match word.as_str() {
            "run" | "r" => "build".to_string(),
            word => resolve_word(repo, word),
        })
        .collect();
    let mut cmd = Command::new(&words[0]);
    cmd.args(&words[1..]).current_dir(repo);
    let _ = crate::process::whole_output(&mut cmd, crate::process::BUILD, MOST);
}

/// `cargo run` builds what it runs.
fn runs_cargo(words: &[String]) -> bool {
    words.first().and_then(|word| program_name(word)).as_deref() == Some("cargo")
        && words.iter().any(|word| word == "run" || word == "r")
}

/// What follows the original's own program in the recorded command: `--port {port}` of
/// `node server.js --port {port}`.
fn arguments<'a>(repo: &Path, recorded: &'a [String]) -> &'a [String] {
    original_program(repo, recorded).map_or(&[], |at| &recorded[at + 1..])
}

/// Where a recorded command names the original's program: the last file of code in the repository
/// (`cli.js` of `node -r ./setup.js cli.js data.json`), else the first file there.
fn original_program(repo: &Path, recorded: &[String]) -> Option<usize> {
    let repo = real(repo);
    let files: Vec<(usize, PathBuf)> = recorded
        .iter()
        .map(|word| PathBuf::from(resolve_word(&repo, word)))
        .enumerate()
        .filter(|(_, file)| file.is_file() && file.starts_with(&repo))
        .collect();
    files
        .iter()
        .rfind(|(_, file)| is_code(file))
        .or(files.first())
        .map(|(at, _)| *at)
}

fn is_code(file: &Path) -> bool {
    const ENDINGS: [&str; 21] = [
        "bat", "cjs", "cmd", "cs", "cts", "go", "java", "js", "jsx", "kts", "mjs", "mts", "php",
        "pl", "ps1", "py", "rb", "sh", "swift", "ts", "tsx",
    ];
    file.extension()
        .and_then(|ending| ending.to_str())
        .is_some_and(|ending| ENDINGS.contains(&ending))
}

/// A program or a script, not a data file a command also names.
fn runs(file: &Path) -> bool {
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(file).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    };
    #[cfg(not(unix))]
    let executable = file.extension().is_some_and(|ending| ending == "exe");
    file.is_file() && (executable || is_code(file))
}

/// Whether a command starts the original as it was recorded, with or without its interpreter.
pub(crate) fn runs_original(repo: &Path, words: &[String], recorded: &[String]) -> bool {
    let resolved = |words: &[String]| -> Vec<String> {
        let first = words.first().and_then(|word| program_name(word));
        let rest = words.iter().skip(1).map(|word| resolve_word(repo, word));
        first.into_iter().chain(rest).collect()
    };
    let starts_its_program = || {
        let program = original_program(repo, recorded)?;
        let file = resolve_word(repo, &recorded[program]);
        let at = words
            .iter()
            .take(2)
            .position(|word| resolve_word(repo, word) == file)?;
        Some(words[at + 1..] == recorded[program + 1..])
    };
    !words.is_empty()
        && (resolved(words) == resolved(recorded) || starts_its_program() == Some(true))
}

fn real(path: &Path) -> PathBuf {
    path.canonical().unwrap_or_else(|_| path.to_path_buf())
}

fn program_name(word: &str) -> Option<String> {
    let name = Path::new(word).file_name()?.to_str()?;
    Some(
        name.strip_suffix(std::env::consts::EXE_SUFFIX)
            .unwrap_or(name)
            .to_string(),
    )
}

/// The crate of a port, as cargo reads it.
struct Port {
    dir: PathBuf,
    /// The other crates of its workspace that lie inside it.
    members: Vec<PathBuf>,
    programs: Vec<Program>,
    default_run: Option<String>,
}

struct Program {
    name: String,
    package: String,
    required_features: Vec<String>,
    left_out: Vec<String>,
    /// Of a crate that a plain `cargo build` in the port's folder builds.
    chosen: bool,
}

impl Port {
    fn read(crate_dir: &Path) -> Result<Port> {
        const MOST: usize = 64 << 20;
        let dir = real(crate_dir);
        let mut cmd = Command::new("cargo");
        cmd.args([
            "metadata",
            "--no-deps",
            "--format-version=1",
            "--manifest-path",
        ])
        .arg(dir.join("Cargo.toml"))
        .current_dir(&dir);
        let out = crate::process::whole_output(&mut cmd, crate::process::QUICK, MOST)?;
        ensure!(
            out.success(),
            "cargo metadata in {} failed:\n{}",
            crate_dir.display(),
            crate::gate::last_lines(&out.stderr_text(), 15)
        );
        let doc: Value = serde_json::from_slice(&out.stdout).context("reading cargo metadata")?;
        let folder = |package: &Value| {
            let manifest = PathBuf::from(package["manifest_path"].as_str().unwrap_or_default());
            manifest.parent().map(real).unwrap_or_default()
        };
        let inside: Vec<Value> = list(&doc["packages"])
            .into_iter()
            .filter(|package| folder(package).starts_with(&dir))
            .collect();
        let is_root = doc["workspace_root"]
            .as_str()
            .is_some_and(|root| real(Path::new(root)) == dir);
        let defaults = list(&doc["workspace_default_members"]);
        let chosen = |package: &Value| {
            if is_root && !defaults.is_empty() {
                defaults.contains(&package["id"])
            } else {
                is_root || folder(package) == dir
            }
        };
        let mut programs = Vec::new();
        for package in &inside {
            for target in list(&package["targets"]).iter().filter(|t| is_program(t)) {
                let required_features: Vec<_> = list(&target["required-features"])
                    .iter()
                    .map(text)
                    .collect();
                programs.push(Program {
                    name: text(&target["name"]),
                    package: text(&package["id"]),
                    left_out: left_out(&package["features"], &required_features),
                    required_features,
                    chosen: chosen(package),
                });
            }
        }
        if !programs.iter().any(|program| program.chosen) {
            for program in &mut programs {
                program.chosen = true;
            }
        }
        Ok(Port {
            members: inside
                .iter()
                .map(folder)
                .filter(|member| *member != dir)
                .collect(),
            default_run: inside
                .iter()
                .filter(|package| {
                    programs
                        .iter()
                        .any(|p| p.chosen && package["id"] == p.package.as_str())
                })
                .find_map(|package| package["default_run"].as_str().map(str::to_string)),
            programs,
            dir,
        })
    }

    fn chosen(&self) -> impl Iterator<Item = &Program> {
        self.programs.iter().filter(|program| program.chosen)
    }

    fn named(&self, word: &str) -> Option<&Program> {
        let name = program_name(word)?;
        self.chosen()
            .chain(&self.programs)
            .find(|program| program.name == name)
    }

    fn default(&self) -> Option<&Program> {
        if let Some(name) = &self.default_run {
            return self.named(name);
        }
        let mut chosen = self.chosen();
        chosen.next().filter(|_| chosen.next().is_none())
    }

    /// Where a command names a program that a plain build of this crate makes again, maybe under a
    /// new name. A script, a copy (without a `.d` file beside it), an example or the program of
    /// another profile or crate runs as it was given.
    fn own_word(&self, repo: &Path, words: &[String]) -> Option<(usize, &Program)> {
        let spaced = |c: char| c == '=' || c.is_whitespace();
        words.iter().enumerate().find_map(|(at, word)| {
            let path = PathBuf::from(resolve_word(repo, word));
            let folder = path.parent()?.file_name()?;
            if word.starts_with('-')
                || !path.is_absolute() && word.contains(spaced)
                || folder != "release" && folder != "debug"
            {
                return None;
            }
            let named = self.named(word);
            let ours = match sources(&path) {
                Some(files) => {
                    named.is_some() || files.iter().any(|f| real(f).starts_with(&self.dir))
                }
                None => !path.exists() && (at == 0 || named.is_some()),
            };
            named
                .or_else(|| self.default())
                .filter(|_| ours)
                .map(|program| (at, program))
        })
    }

    /// The code and the programs a command names, by content.
    fn tested(&self, repo: &Path, words: &[String]) -> Option<Tested> {
        let named: Vec<PathBuf> = words
            .iter()
            .map(|word| PathBuf::from(resolve_word(repo, word)))
            .filter(|file| runs(file))
            .collect();
        let (code, lockfile) = built_from::port_sources(&self.dir, &self.members, &named).ok()?;
        let mut files = Sha256::new();
        for file in &named {
            files.update(built_from::digest(file).ok()?);
        }
        Some(Tested {
            code,
            lockfile,
            files: crate::verifier::hex(&files.finalize()),
        })
    }

    fn build(&self, target: &Path, program: &Program) -> Result<PathBuf> {
        let place = Place::port(&self.dir, self.members.clone(), target);
        place.build(&program.name, || {
            let made = match self.cargo_build(target, program, &[])? {
                Some(made) => made,
                None => {
                    let features = program.required_features.join(",");
                    let only = ["--package", &program.package, "--bin", &program.name];
                    let mut only = only.to_vec();
                    if !features.is_empty() {
                        only.extend(["--features", &features]);
                    }
                    self.cargo_build(target, program, &only)?
                        .with_context(|| format!("cargo built no program `{}`", program.name))?
                }
            };
            Ok(Built {
                linked: made.clone(),
                installed: made,
            })
        })
    }

    /// `None` when that build leaves `program` out: it needs a feature, or its crate is not one a
    /// plain `cargo build` in this folder makes.
    fn cargo_build(
        &self,
        target: &Path,
        program: &Program,
        only: &[&str],
    ) -> Result<Option<PathBuf>> {
        const MOST: usize = 256 << 20;
        let mut cmd = Command::new("cargo");
        cmd.args([
            "build",
            "--release",
            "--message-format=json-render-diagnostics",
        ])
        .args(only)
        .arg("--manifest-path")
        .arg(self.dir.join("Cargo.toml"))
        .current_dir(&self.dir)
        .env("CARGO_TARGET_DIR", target);
        let out = crate::process::whole_output(&mut cmd, crate::process::BUILD, MOST)?;
        ensure!(
            out.success(),
            "cargo build --release in {} failed:\n{}",
            self.dir.display(),
            crate::gate::last_lines(&out.stderr_text(), 15)
        );
        Ok(out
            .stdout_text()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|m| m["reason"] == "compiler-artifact" && is_program(&m["target"]))
            .filter(|m| {
                m["package_id"] == program.package.as_str()
                    && m["target"]["name"] == program.name.as_str()
            })
            .find_map(|m| m["executable"].as_str().map(PathBuf::from)))
    }
}

fn left_out(features: &Value, required: &[String]) -> Vec<String> {
    let Some(features) = features.as_object() else {
        return Vec::new();
    };
    let mut on: Vec<String> = Vec::new();
    let mut next = required.to_vec();
    next.push("default".into());
    while let Some(feature) = next.pop() {
        if !on.contains(&feature) {
            next.extend(
                features
                    .get(&feature)
                    .iter()
                    .flat_map(|f| list(f))
                    .map(|f| text(&f)),
            );
            on.push(feature);
        }
    }
    features
        .keys()
        .filter(|feature| !on.contains(feature))
        .cloned()
        .collect()
}

fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn is_program(target: &Value) -> bool {
    list(&target["kind"]).iter().any(|kind| kind == "bin")
}

/// What a full replay of `build` tests, by content.
pub(crate) fn tested(repo: &Path, crate_dir: &Path, build: &str) -> Option<Tested> {
    Port::read(crate_dir)
        .ok()?
        .tested(repo, &shell_split(build).ok()?)
}

/// Whether the port changed since `build` last passed, while every program it names stayed the same.
/// For a script or a copy of the program nothing shows whether it was built again.
pub(crate) fn maybe_old(repo: &Path, crate_dir: &Path, build: &str, now: &Tested) -> bool {
    let by_cargo = |words: Vec<String>| {
        runs_cargo(&words)
            || words
                .iter()
                .any(|word| sources(Path::new(&resolve_word(repo, word))).is_some())
    };
    !shell_split(build).is_ok_and(by_cargo)
        && crate::app::passing_build(crate_dir)
            .filter(|saved| saved.build == build)
            .and_then(|saved| saved.tested)
            .is_some_and(|then| then.code != now.code && then.files == now.files)
}

/// Why the command of a `--build` would not test the code as it is. Dates decide, so a command
/// that passed with this very code is not asked.
pub(crate) fn out_of_date(repo: &Path, build: &str) -> Option<String> {
    let words = shell_split(build).ok()?;
    let port = crate::app::port_crate(repo);
    let why = words.iter().find_map(|word| {
        let program = PathBuf::from(resolve_word(repo, word));
        let why = changed_since_built(&program, port.as_deref())?;
        Some(format!(
            "{} {why}, so it would not test the current port: build it again first",
            program.display()
        ))
    })?;
    let passed = port.as_deref().is_some_and(|port| {
        crate::app::passing_build(port)
            .filter(|saved| saved.build == build)
            .and_then(|saved| saved.tested)
            .is_some_and(|then| tested(repo, port, build).is_some_and(|now| then.is_still(&now)))
    });
    (!passed).then_some(why)
}

/// Why a `--build` does not test the crate at all: cargo made its program of another folder.
pub(crate) fn built_elsewhere(repo: &Path, crate_dir: &Path, build: &str) -> Option<String> {
    let crate_dir = real(crate_dir);
    shell_split(build).ok()?.iter().find_map(|word| {
        let program = PathBuf::from(resolve_word(repo, word));
        let files = sources(&program)?;
        let other = files.iter().find(|file| file.is_file())?;
        (!files.iter().any(|file| real(file).starts_with(&crate_dir))).then(|| {
            format!(
                "{} was built from {}, not from the port at {}",
                program.display(),
                other.display(),
                crate_dir.display()
            )
        })
    })
}

/// The files that went into a program: cargo names them in the `.d` file beside it.
fn sources(program: &Path) -> Option<Vec<PathBuf>> {
    if !program.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(program.with_extension("d")).ok()?;
    Some(built_from::listed(&text))
}

/// Every file and folder below a folder Cargo named in the dep-info: a build script's
/// `cargo:rerun-if-changed` of a folder watches it in all its subfolders, not only in its own
/// entries.
fn below(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path.clone());
            }
            found.push(path);
        }
    }
    found
}

/// A source saved or removed after cargo built `program`. A date in the future says nothing: no
/// build could be newer.
fn changed_since_built(program: &Path, port: Option<&Path>) -> Option<String> {
    let files = sources(program)?;
    let saved_at = |file: &Path| std::fs::metadata(file).and_then(|m| m.modified()).ok();
    let built = saved_at(program)?;
    let now = SystemTime::now();
    let code = port.map(|port| real(port).join("src"));
    files
        .iter()
        .flat_map(|file| match std::fs::read_dir(file) {
            Ok(_) => below(file),
            Err(_) => vec![file.clone()],
        })
        .find_map(|file| match saved_at(&file) {
            Some(at) => {
                (at > built && at <= now).then(|| format!("is older than {}", file.display()))
            }
            None => code
                .as_ref()
                .is_some_and(|code| file.starts_with(code))
                .then(|| format!("was built from {}, which is gone", file.display())),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_without_a_dep_file_is_not_judged() {
        let me = std::env::current_exe().unwrap();
        assert_eq!(
            changed_since_built(&me.with_file_name("missing"), None),
            None
        );
    }

    #[test]
    fn a_source_that_is_gone_and_a_file_in_a_listed_folder_count() {
        let scratch = crate::harness::Scratch(crate::app::temp_dir("port-build").unwrap());
        let port = real(scratch.path());
        std::fs::create_dir_all(port.join("src")).unwrap();
        std::fs::create_dir_all(port.join("templates")).unwrap();
        let program = port.join("app");
        let date = |file: &Path, seconds: u64| {
            let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            let file = std::fs::File::options().write(true).open(file).unwrap();
            file.set_modified(at).unwrap();
        };
        for file in ["app", "src/main.rs", "templates/page.html"] {
            std::fs::write(port.join(file), "").unwrap();
            date(&port.join(file), 1_000);
        }
        let list = |files: &[&str]| {
            let files: Vec<_> = files
                .iter()
                .map(|f| port.join(f).display().to_string().replace(' ', "\\ "))
                .collect();
            std::fs::write(
                port.join("app.d"),
                format!("{}: {}\n", program.display(), files.join(" ")),
            )
            .unwrap();
        };
        let changed = || changed_since_built(&program, Some(&port));
        list(&["src/main.rs", "templates"]);
        assert_eq!(changed(), None);
        date(&port.join("templates/page.html"), 2_000);
        assert!(changed().unwrap().contains("page.html"));
        list(&["src/main.rs", "src/old.rs"]);
        assert!(changed().unwrap().contains("old.rs, which is gone"));
        list(&["src/main.rs", "target/release/build/out/made.rs"]);
        assert_eq!(changed(), None);
    }

    /// Cargo's dep-info names a folder when a build script watches it (`cargo:rerun-if-changed`).
    /// `changed_since_built` read only that folder's own entries, so a saved file one level down
    /// left the program accepted as current. A saved file in a subfolder counts now.
    #[cfg(unix)]
    #[test]
    fn a_file_in_a_folder_below_a_listed_folder_counts() {
        let scratch = crate::harness::Scratch(crate::app::temp_dir("port-build-nested").unwrap());
        let port = real(scratch.path());
        std::fs::create_dir_all(port.join("src")).unwrap();
        std::fs::create_dir_all(port.join("templates/sub")).unwrap();
        let program = port.join("app");
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let date = |file: &Path, at: SystemTime| {
            std::fs::File::open(file).unwrap().set_modified(at).unwrap();
        };
        for file in [
            "app",
            "src/main.rs",
            "templates/direct.html",
            "templates/sub/page.html",
        ] {
            std::fs::write(port.join(file), "").unwrap();
            date(&port.join(file), old);
        }
        date(&port.join("templates"), old);
        date(&port.join("templates/sub"), old);
        let list: Vec<_> = ["src/main.rs", "templates"]
            .iter()
            .map(|f| port.join(f).display().to_string())
            .collect();
        std::fs::write(
            port.join("app.d"),
            format!("{}: {}\n", program.display(), list.join(" ")),
        )
        .unwrap();
        let changed = || changed_since_built(&program, Some(&port));
        assert_eq!(changed(), None);
        let nested = port.join("templates/sub/page.html");
        date(
            &nested,
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000),
        );
        assert!(changed().unwrap().contains("page.html"));
    }

    #[test]
    fn the_program_of_a_command_is_its_file_name() {
        let exe = std::env::consts::EXE_SUFFIX;
        assert_eq!(
            program_name(&format!("target/release/app{exe}")).as_deref(),
            Some("app")
        );
        assert_eq!(program_name("./app.sh").as_deref(), Some("app.sh"));
    }

    #[test]
    fn the_recorded_command_is_the_original_however_it_is_written() {
        let scratch = crate::harness::Scratch(crate::app::temp_dir("port-original").unwrap());
        let repo = real(scratch.path());
        std::fs::write(repo.join("cli.js"), "").unwrap();
        let words = |line: &str| shell_split(line).unwrap();
        let recorded = words("node cli.js --port {port}");
        assert_eq!(arguments(&repo, &recorded), ["--port", "{port}"]);
        assert!(arguments(&repo, &words("npm run start")).is_empty());
        std::fs::write(repo.join("setup.js"), "").unwrap();
        std::fs::write(repo.join("data.json"), "").unwrap();
        let recorded_with = |line: &str| arguments(&repo, &words(line)).join(" ");
        assert_eq!(
            recorded_with("node -r ./setup.js cli.js --port 1"),
            "--port 1"
        );
        assert_eq!(recorded_with("node cli.js data.json"), "data.json");
        assert!(runs_original(
            &repo,
            &words("/usr/bin/node ./cli.js --port {port}"),
            &recorded
        ));
        assert!(!runs_original(&repo, &words("node cli.js"), &recorded));
        assert!(runs_original(
            &repo,
            &words("./cli.js --port {port}"),
            &recorded
        ));
        assert!(!runs_original(
            &repo,
            &words("env PORT=rust ./cli.js --port {port}"),
            &recorded
        ));
        assert!(!runs_original(&repo, &[], &[]));
    }
}
