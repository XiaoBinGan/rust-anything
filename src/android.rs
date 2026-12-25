//! Android NDK builds: the JNI `cdylib` for each ABI, installed into `jniLibs/`.
//!
//! The JVM records and diffs on the host; an Android app needs the same library built for
//! its ABIs instead. This links with the NDK's clang directly, so `cargo-ndk` is not needed:
//! the only moving parts are the linker path and the Rust target.
//!
//! `record` and `diff` run on a desktop JVM, or under ART on a connected device with `--profile
//! android --device` (see `android_device`). What this adds is a library Gradle can package:
//! `<crate>/jniLibs/<abi>/lib*.so`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::bridge::{Kind, Manifest};
use crate::lang::Lang;

/// The ABIs built when `--abi` is not given: phones (64 and 32 bit) and emulators.
pub const DEFAULT_ABIS: &[Abi] = &[Abi::Arm64, Abi::Armv7, Abi::X86_64];

/// The generated Java runtime uses `java.util.Optional` and `java.util.function` (API 24) and
/// `ThreadLocal.withInitial` (API 26), so libraries built for a lower API would load but fail in
/// the wrapper before the first call reaches Rust. API 26 is the honest floor.
pub const MIN_API: u32 = 26;

/// The API level the libraries target when `--api` is not given.
pub const DEFAULT_API: u32 = MIN_API;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    Arm64,
    Armv7,
    X86_64,
    X86,
}

impl Abi {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "arm64-v8a" => Ok(Self::Arm64),
            "armeabi-v7a" => Ok(Self::Armv7),
            "x86_64" => Ok(Self::X86_64),
            "x86" => Ok(Self::X86),
            other => bail!(
                "unknown Android ABI `{other}`; use one of arm64-v8a, armeabi-v7a, x86_64, x86"
            ),
        }
    }

    /// The name Gradle uses for the ABI directory.
    pub fn name(self) -> &'static str {
        match self {
            Self::Arm64 => "arm64-v8a",
            Self::Armv7 => "armeabi-v7a",
            Self::X86_64 => "x86_64",
            Self::X86 => "x86",
        }
    }

    /// The Rust target triple.
    pub fn triple(self) -> &'static str {
        match self {
            Self::Arm64 => "aarch64-linux-android",
            Self::Armv7 => "armv7-linux-androideabi",
            Self::X86_64 => "x86_64-linux-android",
            Self::X86 => "i686-linux-android",
        }
    }

    /// Android's 16 KB page-size requirement applies to 64-bit libraries.
    fn is_64_bit(self) -> bool {
        matches!(self, Self::Arm64 | Self::X86_64)
    }

    /// The NDK clang driver's prefix; the API level is appended (`aarch64-linux-android26-clang`).
    fn clang_prefix(self) -> &'static str {
        match self {
            Self::Arm64 => "aarch64-linux-android",
            Self::Armv7 => "armv7a-linux-androideabi",
            Self::X86_64 => "x86_64-linux-android",
            Self::X86 => "i686-linux-android",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Library {
    pub abi: &'static str,
    pub path: PathBuf,
    /// JNI entry points checked against the library's dynamic symbols.
    pub entry_points: usize,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub ndk: PathBuf,
    pub api: u32,
    pub libraries: Vec<Library>,
}

pub struct Options {
    /// ABIs to build; `DEFAULT_ABIS` when empty.
    pub abis: Vec<String>,
    pub api: u32,
    /// NDK root; found from the environment and the SDK when `None`.
    pub ndk: Option<PathBuf>,
    /// Where to install the libraries; `<crate>/jniLibs` when `None`.
    pub out: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            abis: Vec::new(),
            api: DEFAULT_API,
            ndk: None,
            out: None,
        }
    }
}

/// Builds the JNI library for each ABI and installs it under `<out>/<abi>/`.
pub fn build(crate_dir: &Path, manifest: &Manifest, opts: &Options) -> Result<Report> {
    if !matches!(manifest.language, Lang::Java | Lang::Kotlin) {
        bail!(
            "an Android build needs a JNI crate (Java or Kotlin), not {}",
            manifest.language.name()
        );
    }
    if manifest.kind != Kind::Ffi {
        bail!(
            "an Android build needs an `ffi` crate, not {:?}",
            manifest.kind
        );
    }
    check_api(opts.api)?;
    let ndk = ndk_root(opts.ndk.as_deref())?;
    let bin = ndk
        .join("toolchains/llvm/prebuilt")
        .join(host_tag())
        .join("bin");
    if !bin.is_dir() {
        bail!("no NDK toolchain in {}", bin.display());
    }
    let mut abis = Vec::new();
    if opts.abis.is_empty() {
        abis.extend_from_slice(DEFAULT_ABIS);
    } else {
        for name in &opts.abis {
            let abi = Abi::parse(name)?;
            if !abis.contains(&abi) {
                abis.push(abi);
            }
        }
    }
    check_targets(crate_dir, &abis)?;
    let out = opts
        .out
        .clone()
        .unwrap_or_else(|| crate_dir.join("jniLibs"));
    let lib = manifest.lib_name();
    let target_dir = crate::cache::target_for(crate_dir)?.dir;
    let mut libraries = Vec::new();
    let mut staged_libraries = Vec::new();
    let place = crate::built_from::Place::android(crate_dir, &target_dir);
    // Keep Place's cached artifact paths stable and outside jniLibs. Publishing into the
    // consumer-facing directory happens only after every requested ABI has built and validated.
    let staging = target_dir.join("rust-anything-android-staging");
    for abi in abis {
        let (linker, target_arg) = ndk_linker(&bin, abi, opts.api, cfg!(windows))?;
        let entry_points = std::cell::Cell::new(0);
        let path = place.build(abi.name(), || {
            let started = std::time::SystemTime::now();
            let mut cmd = Command::new("cargo");
            cmd.args([
                "build",
                "--message-format=json-render-diagnostics",
                "--release",
                "--target",
                abi.triple(),
                "--manifest-path",
            ])
            .arg(crate_dir.join("Cargo.toml"))
            // Cargo config and rust-toolchain.toml belong to the crate, not to whoever called us.
            .current_dir(crate_dir)
            .env("CARGO_TARGET_DIR", &target_dir)
            .env(linker_var(abi.triple()), &linker)
            // `cc`-based build scripts (none today, but crates bring them) read these.
            .env(format!("CC_{}", abi.triple().replace('-', "_")), &linker)
            .env(
                format!("AR_{}", abi.triple().replace('-', "_")),
                ndk_tool(&bin, "llvm-ar"),
            )
            // Android requires 16 KB ELF alignment on 64-bit devices (Play enforces it for new
            // apps since 2025). NDK r28+ does this by default; the flags are harmless on newer NDKs.
            .env(
                rustflags_var(abi.triple()),
                format!(
                    "-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384{}",
                    target_arg.as_ref()
                        .map(|t| format!(" -C link-arg=--target={t}"))
                        .unwrap_or_default()
                ),
            );
            if let Some(target) = &target_arg {
                // A build script invoking clang.exe also needs the Android API.
                let key = format!("CFLAGS_{}", abi.triple().replace('-', "_"));
                let mut flags = std::env::var_os(&key).unwrap_or_default();
                if !flags.is_empty() {
                    flags.push(" ");
                }
                flags.push(format!("--target={target}"));
                cmd.env(key, flags);
            }
            let messages = run(&mut cmd, &format!("cargo build --target {}", abi.triple()))?;
            let built = target_dir
                .join(abi.triple())
                .join("release")
                .join(format!("lib{lib}.so"));
            if !built.is_file() {
                bail!("no library at {}", built.display());
            }
            let features = artifact_features(&messages, &built)?;
            entry_points.set(check_symbols(
                crate_dir,
                abi,
                &ndk_tool(&bin, "llvm-nm"),
                &built,
                &features,
            )?);
            check_page_size(abi, &ndk_tool(&bin, "llvm-readelf"), &built)?;
            let staged = staging.join(abi.name()).join(format!("lib{lib}.so"));
            if let Some(dir) = staged.parent() {
                std::fs::create_dir_all(dir)?;
            }
            crate::harness::install_dated(&built, &staged, crate_dir, started)?;
            Ok(crate::built_from::Built {
                linked: built,
                installed: staged,
            })
        })?;
        let dest = out.join(abi.name()).join(format!("lib{lib}.so"));
        staged_libraries.push((path, dest.clone()));
        libraries.push(Library {
            abi: abi.name(),
            path: dest,
            entry_points: entry_points.get(),
        });
    }
    publish_libraries(&staged_libraries)?;
    Ok(Report {
        ndk,
        api: opts.api,
        libraries,
    })
}

/// Publish a complete ABI set without exposing a half-updated set to Gradle.
///
/// Every staged library is copied beside its destination first. Existing destinations are then
/// moved to backups before any new file is installed. If a rename fails, already-installed files
/// are removed and the backups are restored.
fn publish_libraries(libraries: &[(PathBuf, PathBuf)]) -> Result<()> {
    struct Pending {
        destination: PathBuf,
        temporary: PathBuf,
        backup: PathBuf,
        had_previous: bool,
        installed: bool,
    }

    let mut pending: Vec<Pending> = Vec::with_capacity(libraries.len());
    for (index, (staged, destination)) in libraries.iter().enumerate() {
        let parent = destination
            .parent()
            .context("Android library destination has no parent directory")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let name = destination
            .file_name()
            .context("Android library destination has no file name")?
            .to_string_lossy();
        let suffix = format!("{}-{index}", std::process::id());
        let temporary = parent.join(format!(".{name}.{suffix}.tmp"));
        let backup = parent.join(format!(".{name}.{suffix}.bak"));
        if temporary.exists() || backup.exists() {
            bail!(
                "Android library publication has leftover transaction files beside {}",
                destination.display()
            );
        }
        if let Err(error) = std::fs::copy(staged, &temporary)
            .with_context(|| format!("staging {} for publication", staged.display()))
        {
            let _ = std::fs::remove_file(&temporary);
            for item in &pending {
                let _ = std::fs::remove_file(&item.temporary);
            }
            return Err(error);
        }
        pending.push(Pending {
            destination: destination.clone(),
            temporary,
            backup,
            had_previous: false,
            installed: false,
        });
    }

    for index in 0..pending.len() {
        if pending[index].destination.exists() {
            if let Err(error) = std::fs::rename(&pending[index].destination, &pending[index].backup)
                .with_context(|| {
                    format!(
                        "backing up existing Android library {}",
                        pending[index].destination.display()
                    )
                })
            {
                for item in pending.iter().take(index) {
                    if item.had_previous {
                        let _ = std::fs::rename(&item.backup, &item.destination);
                    }
                }
                for item in &pending {
                    let _ = std::fs::remove_file(&item.temporary);
                }
                return Err(error);
            }
            pending[index].had_previous = true;
        }
    }

    for index in 0..pending.len() {
        if let Err(error) = std::fs::rename(&pending[index].temporary, &pending[index].destination)
            .with_context(|| {
                format!(
                    "publishing Android library {}",
                    pending[index].destination.display()
                )
            })
        {
            for item in pending.iter().take(index) {
                if item.installed {
                    let _ = std::fs::remove_file(&item.destination);
                }
            }
            for item in &pending {
                if item.had_previous {
                    let _ = std::fs::rename(&item.backup, &item.destination);
                }
                let _ = std::fs::remove_file(&item.temporary);
            }
            return Err(error);
        }
        pending[index].installed = true;
    }

    for item in &pending {
        if item.had_previous {
            std::fs::remove_file(&item.backup).with_context(|| {
                format!(
                    "removing previous Android library backup {}",
                    item.backup.display()
                )
            })?;
        }
    }
    Ok(())
}

/// The generated Java runtime needs API 26+ even though the NDK itself can link for API 21.
pub fn check_api(api: u32) -> Result<()> {
    if api < MIN_API {
        bail!(
            "--api {api} is too low: the generated Java runtime needs API {MIN_API}+ \
             (java.util.Optional, java.util.function, ThreadLocal.withInitial)"
        );
    }
    Ok(())
}

/// The NDK root: `--ndk`, then `ANDROID_NDK_HOME`/`ANDROID_NDK_ROOT`, then the newest complete
/// NDK under `ANDROID_HOME`/`ANDROID_SDK_ROOT`, then the usual SDK folders.
pub fn ndk_root(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return valid_ndk(path);
    }
    for var in ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"] {
        if let Some(path) = std::env::var_os(var) {
            let path = Path::new(&path);
            return match valid_ndk_reason(path) {
                Ok(()) => Ok(path.to_path_buf()),
                Err(reason) => bail!(
                    "{var} is set to {}, which is not a usable Android NDK ({reason}): \
                     point it at an installed NDK or unset it",
                    path.display()
                ),
            };
        }
    }
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(sdk) = std::env::var_os(var)
            && let Some(ndk) = newest_ndk(Path::new(&sdk).join("ndk"))
        {
            return Ok(ndk);
        }
    }
    for sdk in sdk_folders() {
        if let Some(ndk) = newest_ndk(sdk.join("ndk")) {
            return Ok(ndk);
        }
    }
    bail!(
        "Android NDK not found: set ANDROID_NDK_HOME, pass `--ndk <path>`, or install one with \
         `sdkmanager \"ndk;28.0.13004108\"`"
    )
}

/// A usable NDK needs its clang toolchain for this host, not just a `source.properties` file:
/// an interrupted `sdkmanager` download often leaves an empty newer directory behind.
fn valid_ndk_reason(path: &Path) -> Result<(), String> {
    if path
        .join("toolchains/llvm/prebuilt")
        .join(host_tag())
        .join("bin")
        .is_dir()
    {
        Ok(())
    } else {
        Err(format!("no toolchains/llvm/prebuilt/{}/bin", host_tag()))
    }
}

fn valid_ndk(path: &Path) -> Result<PathBuf> {
    match valid_ndk_reason(path) {
        Ok(()) => Ok(path.to_path_buf()),
        Err(reason) => bail!("{} is not a usable Android NDK ({reason})", path.display()),
    }
}

/// Orders SDK and NDK directory names by version. A final release sorts above a release
/// candidate of the same numeric version, while a newer numeric version still wins.
pub(crate) fn version_key(name: &str) -> (Vec<u32>, bool) {
    let mut numbers: Vec<u32> = Vec::new();
    let mut prerelease = false;
    for part in name.split(['-', '_', '.']) {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("alpha")
            || lower.starts_with("beta")
            || lower.starts_with("rc")
            || lower.starts_with("preview")
        {
            prerelease = true;
            break;
        }
        numbers.extend(
            part.split(|c: char| !c.is_ascii_digit())
                .filter_map(|part| part.parse::<u32>().ok()),
        );
    }
    (numbers, !prerelease)
}

fn newest_ndk(dir: PathBuf) -> Option<PathBuf> {
    let mut found: Vec<((Vec<u32>, bool), PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("source.properties").is_file() && valid_ndk(p).is_ok())
        .map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            (version_key(&name), p)
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.pop().map(|(_, p)| p)
}

pub fn sdk_folders() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        out.push(home.join("Android/Sdk"));
        out.push(home.join("Library/Android/sdk"));
        out.push(home.join("Documents/Android/Sdk"));
    }
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        out.push(PathBuf::from(local).join("Android/Sdk"));
    }
    out.push(PathBuf::from("/usr/lib/android-sdk"));
    out.push(PathBuf::from("/opt/android-sdk"));
    out
}

/// NDK prebuilts are x86_64 even on Linux machines with an arm64 CPU; say so when they are absent.
fn host_tag() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin-x86_64"
    } else if cfg!(windows) {
        "windows-x86_64"
    } else {
        // NDK prebuilts are x86_64 even on Linux hosts with an arm64 CPU.
        "linux-x86_64"
    }
}

fn linker_var(triple: &str) -> String {
    format!(
        "CARGO_TARGET_{}_LINKER",
        triple.replace('-', "_").to_uppercase()
    )
}

/// An NDK tool that CreateProcess can exec: the `.exe` when the NDK ships one (Windows),
/// the bare name otherwise (a real binary on Linux and macOS).
fn ndk_tool(bin: &Path, name: &str) -> PathBuf {
    let exe = bin.join(format!("{name}.exe"));
    if exe.is_file() { exe } else { bin.join(name) }
}

/// The per-API Windows NDK driver is usually a shell or cmd script.
/// Check that this API exists before handing its target to clang.exe.
fn ndk_linker(bin: &Path, abi: Abi, api: u32, windows: bool) -> Result<(PathBuf, Option<String>)> {
    let target = format!("{}{}", abi.clang_prefix(), api);
    let driver = bin.join(format!("{target}-clang"));
    if windows && driver.with_extension("exe").is_file() {
        return Ok((driver.with_extension("exe"), None));
    }
    if !driver.is_file() && !(windows && driver.with_extension("cmd").is_file()) {
        bail!(
            "no NDK linker for API {} at {}; this NDK does not ship that API level, lower `--api` (minimum {})",
            api,
            driver.display(),
            MIN_API
        );
    }
    if windows {
        let clang = bin.join("clang.exe");
        anyhow::ensure!(
            clang.is_file(),
            "missing NDK compiler at {}",
            clang.display()
        );
        Ok((clang, Some(target)))
    } else {
        Ok((driver, None))
    }
}

fn rustflags_var(triple: &str) -> String {
    format!(
        "CARGO_TARGET_{}_RUSTFLAGS",
        triple.replace('-', "_").to_uppercase()
    )
}

/// Fails before cargo does, listing every target to install at once.
fn check_targets(crate_dir: &Path, abis: &[Abi]) -> Result<()> {
    let Some(installed) = installed_targets(crate_dir) else {
        return Ok(());
    };
    let missing: Vec<&str> = abis
        .iter()
        .map(|a| a.triple())
        .filter(|t| !installed.iter().any(|i| i == t))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    bail!(
        "Rust targets for Android are not installed: {}",
        format_args!("rustup target add {}", missing.join(" "))
    )
}

fn installed_targets(crate_dir: &Path) -> Option<Vec<String>> {
    let out = crate::process::output(
        Command::new("rustup")
            .args(["target", "list", "--installed"])
            .current_dir(crate_dir),
        crate::process::QUICK,
    )
    .ok()?;
    out.success().then(|| {
        out.stdout_text()
            .lines()
            .map(str::trim)
            .map(String::from)
            .collect()
    })
}

/// Ask the actual build which features Cargo enabled, including defaults and
/// workspace feature unification. A dependency's features do not describe our cdylib.
fn artifact_features(messages: &str, built: &Path) -> Result<Vec<String>> {
    let target = built.canonicalize()?;
    for line in messages.lines().rev() {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if msg["reason"] == "compiler-artifact"
            && msg["filenames"].as_array().is_some_and(|files| {
                files.iter().filter_map(|f| f.as_str()).any(|file| {
                    let path = Path::new(file);
                    path.file_name() == built.file_name()
                        && path.canonicalize().is_ok_and(|p| p == target)
                })
            })
        {
            return serde_json::from_value(msg["features"].clone())
                .context("reading Cargo artifact features");
        }
    }
    bail!("Cargo did not report the built library {}", built.display())
}

/// Evaluate the Android target predicates known at verification time. An
/// unknown build-script flag cannot excuse a missing entry point.
fn android_cfg(meta: &syn::Meta, abi: Abi, features: &[String]) -> Option<bool> {
    match meta {
        syn::Meta::NameValue(pair) => {
            let syn::Expr::Lit(value) = &pair.value else {
                return None;
            };
            let syn::Lit::Str(value) = &value.lit else {
                return None;
            };
            let expected = match pair.path.get_ident()?.to_string().as_str() {
                "target_arch" => match abi {
                    Abi::Arm64 => "aarch64",
                    Abi::Armv7 => "arm",
                    Abi::X86_64 => "x86_64",
                    Abi::X86 => "x86",
                },
                "feature" => return Some(features.contains(&value.value())),
                "target_os" => "android",
                "target_family" => "unix",
                "target_endian" => "little",
                "target_pointer_width" => {
                    if abi.is_64_bit() {
                        "64"
                    } else {
                        "32"
                    }
                }
                _ => return None,
            };
            Some(value.value() == expected)
        }
        syn::Meta::Path(path) if path.is_ident("unix") => Some(true),
        syn::Meta::Path(path) if path.is_ident("windows") => Some(false),
        syn::Meta::List(list) => {
            let parts = list
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .ok()?;
            if list.path.is_ident("not") && parts.len() == 1 {
                return android_cfg(parts.first()?, abi, features).map(|v| !v);
            }
            let all = list.path.is_ident("all");
            if !all && !list.path.is_ident("any") {
                return None;
            }
            let mut result = Some(all);
            for part in parts {
                match android_cfg(&part, abi, features) {
                    Some(value) if value != all => return Some(value),
                    None => result = None,
                    _ => {}
                }
            }
            result
        }
        _ => None,
    }
}

fn enabled_for(attrs: &[syn::Attribute], abi: Abi, features: &[String]) -> bool {
    // Unknown cfg_attr conditions cannot justify ignoring an entry point.
    fn enabled(meta: &syn::Meta, abi: Abi, features: &[String]) -> bool {
        let syn::Meta::List(list) = meta else {
            return true;
        };
        if list.path.is_ident("cfg") {
            return list
                .parse_args::<syn::Meta>()
                .ok()
                .and_then(|m| android_cfg(&m, abi, features))
                != Some(false);
        }
        if list.path.is_ident("cfg_attr")
            && let Ok(parts) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            && parts.first().and_then(|m| android_cfg(m, abi, features)) == Some(true)
        {
            return parts
                .iter()
                .skip(1)
                .all(|part| enabled(part, abi, features));
        }
        true
    }
    attrs.iter().all(|attr| enabled(&attr.meta, abi, features))
}

/// Local functions can have JNI-looking names but no exported symbol.
/// Follow explicit symbol renames, including Rust 2024's unsafe attributes.
fn jni_export(meta: &syn::Meta, name: &str, abi: Abi, features: &[String]) -> Option<String> {
    match meta {
        syn::Meta::Path(path) if path.is_ident("no_mangle") => Some(name.to_owned()),
        syn::Meta::NameValue(pair) if pair.path.is_ident("export_name") => {
            if let syn::Expr::Lit(value) = &pair.value
                && let syn::Lit::Str(literal) = &value.lit
            {
                return Some(literal.value());
            }
            None
        }
        syn::Meta::List(list) if list.path.is_ident("unsafe") => {
            jni_export(&list.parse_args::<syn::Meta>().ok()?, name, abi, features)
        }
        syn::Meta::List(list) if list.path.is_ident("cfg_attr") => {
            let parts = list
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .ok()?;
            if android_cfg(parts.first()?, abi, features) == Some(false) {
                return None;
            }
            parts
                .iter()
                .skip(1)
                .find_map(|attr| jni_export(attr, name, abi, features))
        }
        _ => None,
    }
}

/// The JNI entry points `src/lib.rs` declares.
fn expected_symbols(crate_dir: &Path, abi: Abi, features: &[String]) -> Result<Vec<String>> {
    let lib = std::fs::read_to_string(crate_dir.join("src/lib.rs"))
        .with_context(|| format!("reading {}/src/lib.rs", crate_dir.display()))?;
    // Parse declarations instead of searching source text. The ABI is itself a string
    // literal, and comments, examples and escaped quotes can all contain signatures.
    struct Entries<'a> {
        abi: Abi,
        features: &'a [String],
        names: Vec<String>,
        local: bool,
    }
    impl<'ast> syn::visit::Visit<'ast> for Entries<'_> {
        fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
            if enabled_for(&module.attrs, self.abi, self.features) {
                syn::visit::visit_item_mod(self, module);
            }
        }

        fn visit_block(&mut self, block: &'ast syn::Block) {
            let previous = self.local;
            self.local = true;
            syn::visit::visit_block(self, block);
            self.local = previous;
        }

        fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
            if !enabled_for(&function.attrs, self.abi, self.features) {
                return;
            }
            let sig = &function.sig;
            if sig
                .abi
                .as_ref()
                .and_then(|abi| abi.name.as_ref())
                .is_some_and(|abi| abi.value() == "system")
            {
                let name = sig.ident.to_string();
                let exported = function
                    .attrs
                    .iter()
                    .find_map(|attr| jni_export(&attr.meta, &name, self.abi, self.features))
                    .or_else(|| (!self.local).then_some(name));
                if let Some(symbol) = exported.filter(|s| s.starts_with("Java_")) {
                    self.names.push(symbol);
                }
            }
            syn::visit::visit_item_fn(self, function);
        }
    }
    let file = syn::parse_file(&lib).context("parsing src/lib.rs for JNI entry points")?;
    let mut entries = Entries {
        abi,
        features,
        local: false,
        names: Vec::new(),
    };
    syn::visit::Visit::visit_file(&mut entries, &file);
    let mut symbols = entries.names;
    symbols.sort();
    symbols.dedup();
    if symbols.is_empty() {
        bail!(
            "{} declares no JNI entry points; is this a Java or Kotlin crate?",
            crate_dir.join("src/lib.rs").display()
        );
    }
    Ok(symbols)
}

/// Runs a build tool with the same timeout and output cap as the rest of the tool.
fn run(cmd: &mut Command, what: &str) -> Result<String> {
    let out = crate::process::output(cmd, crate::process::BUILD)
        .with_context(|| format!("running {what}"))?;
    if out.success() {
        return Ok(out.stdout_text());
    }
    let stderr = out.stderr_text();
    let tail: Vec<&str> = stderr.lines().rev().take(25).collect();
    bail!(
        "{what} failed ({}):\n{}",
        out.status,
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    )
}

/// Checks that the built library exports every declared JNI entry point, which catches a library
/// that links but would fail `System.loadLibrary` with `UnsatisfiedLinkError`.
fn check_symbols(
    crate_dir: &Path,
    abi: Abi,
    nm: &Path,
    library: &Path,
    features: &[String],
) -> Result<usize> {
    let expected = expected_symbols(crate_dir, abi, features)?;
    let out = crate::process::output(
        Command::new(nm).args(["-D", "--defined-only"]).arg(library),
        crate::process::QUICK,
    )
    .with_context(|| format!("running {}", nm.display()))?;
    if !out.success() {
        bail!("{} failed on {}", nm.display(), library.display());
    }
    let have = out.stdout_text();
    let missing: Vec<&String> = expected
        .iter()
        .filter(|s| {
            !have
                .lines()
                .any(|l| l.split_whitespace().any(|w| w == s.as_str()))
        })
        .collect();
    if !missing.is_empty() {
        bail!(
            "the {} library {} does not export {}",
            abi.name(),
            library.display(),
            missing
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(expected.len())
}

/// Every `LOAD` segment of a 64-bit Android library must be 16 KB aligned.
fn check_page_size(abi: Abi, readelf: &Path, library: &Path) -> Result<()> {
    if !abi.is_64_bit() {
        return Ok(());
    }
    let text = run(
        Command::new(readelf).arg("-l").arg(library),
        &format!("llvm-readelf -l (ABI {})", abi.name()),
    )?;
    check_alignment(&text).with_context(|| format!("checking {}", library.display()))
}

fn check_alignment(readelf: &str) -> Result<()> {
    let segments: Vec<&str> = readelf
        .lines()
        .filter(|l| l.split_whitespace().next() == Some("LOAD"))
        .collect();
    if segments.is_empty() {
        bail!("llvm-readelf listed no LOAD segments");
    }
    let misaligned: Vec<&str> = segments
        .iter()
        .copied()
        .filter(|line| {
            line.split_whitespace()
                .last()
                .and_then(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16).ok())
                .is_none_or(|align| align < 0x4000)
        })
        .collect();
    if !misaligned.is_empty() {
        bail!(
            "{} {} not 16 KB aligned: {}",
            crate::report::count(misaligned.len(), "LOAD segment"),
            if misaligned.len() == 1 { "is" } else { "are" },
            misaligned[0]
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_android_publication_preserves_every_existing_abi() {
        let scratch =
            crate::harness::Scratch(crate::app::temp_dir("android-publish-failure").unwrap());
        let root = scratch.path();
        let out = root.join("jniLibs");
        let arm = out.join("arm64-v8a/libbridge.so");
        let x86 = out.join("x86_64/libbridge.so");
        std::fs::create_dir_all(arm.parent().unwrap()).unwrap();
        std::fs::create_dir_all(x86.parent().unwrap()).unwrap();
        std::fs::write(&arm, b"old-arm").unwrap();
        std::fs::write(&x86, b"old-x86").unwrap();
        let staged = root.join("staged-arm.so");
        std::fs::write(&staged, b"new-arm").unwrap();

        let result = publish_libraries(&[
            (staged, arm.clone()),
            (root.join("missing-x86.so"), x86.clone()),
        ]);

        assert!(result.is_err());
        assert_eq!(std::fs::read(arm).unwrap(), b"old-arm");
        assert_eq!(std::fs::read(x86).unwrap(), b"old-x86");
    }

    #[test]
    fn android_publication_replaces_the_requested_abi_set() {
        let scratch =
            crate::harness::Scratch(crate::app::temp_dir("android-publish-success").unwrap());
        let root = scratch.path();
        let arm = root.join("jniLibs/arm64-v8a/libbridge.so");
        let x86 = root.join("jniLibs/x86_64/libbridge.so");
        let staged_arm = root.join("staged-arm.so");
        let staged_x86 = root.join("staged-x86.so");
        std::fs::write(&staged_arm, b"new-arm").unwrap();
        std::fs::write(&staged_x86, b"new-x86").unwrap();

        publish_libraries(&[(staged_arm, arm.clone()), (staged_x86, x86.clone())]).unwrap();

        assert_eq!(std::fs::read(arm).unwrap(), b"new-arm");
        assert_eq!(std::fs::read(x86).unwrap(), b"new-x86");
    }

    #[test]
    fn parses_gradle_abi_names() {
        assert_eq!(Abi::parse("arm64-v8a").unwrap(), Abi::Arm64);
        assert_eq!(Abi::parse("armeabi-v7a").unwrap(), Abi::Armv7);
        assert_eq!(Abi::parse("x86_64").unwrap(), Abi::X86_64);
        assert!(Abi::parse("mips").is_err());
    }

    #[test]
    fn clang_driver_names_match_the_ndk() {
        assert_eq!(
            format!("{}{}-clang", Abi::Arm64.clang_prefix(), 21),
            "aarch64-linux-android21-clang"
        );
        assert_eq!(
            format!("{}{}-clang", Abi::Armv7.clang_prefix(), 21),
            "armv7a-linux-androideabi21-clang"
        );
    }

    #[test]
    fn windows_ndk_uses_clang_exe_only_for_available_api_levels() {
        let scratch = crate::harness::Scratch(crate::app::temp_dir("ndk-linker").unwrap());
        let bin = scratch.path();
        let driver = bin.join("aarch64-linux-android26-clang");
        std::fs::write(&driver, b"#!/bin/sh").unwrap();
        assert!(ndk_linker(bin, Abi::Arm64, 26, true).is_err());
        for exe in [
            "clang.exe",
            "llvm-nm.exe",
            "llvm-ar.exe",
            "llvm-readelf.exe",
        ] {
            std::fs::write(bin.join(exe), b"MZ").unwrap();
        }
        assert_eq!(
            ndk_linker(bin, Abi::Arm64, 26, false).unwrap(),
            (driver.clone(), None)
        );
        assert_eq!(
            ndk_linker(bin, Abi::Arm64, 26, true).unwrap(),
            (
                bin.join("clang.exe"),
                Some("aarch64-linux-android26".into())
            )
        );
        assert!(ndk_linker(bin, Abi::Arm64, 99, true).is_err());
        std::fs::rename(&driver, driver.with_extension("cmd")).unwrap();
        assert_eq!(
            ndk_linker(bin, Abi::Arm64, 26, true).unwrap().0,
            bin.join("clang.exe")
        );
        for tool in ["llvm-ar", "llvm-nm", "llvm-readelf"] {
            assert_eq!(ndk_tool(bin, tool), bin.join(tool).with_extension("exe"));
        }
    }

    #[test]
    fn rejects_too_low_an_api() {
        assert!(check_api(DEFAULT_API).is_ok());
        assert!(check_api(21).unwrap_err().to_string().contains("API 26"));
    }

    #[test]
    fn the_newest_complete_ndk_wins() {
        let dir = std::env::temp_dir().join(format!("ra-ndk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for version in ["25.1.8937393", "30.0.16248370", "99.0.0"] {
            let root = dir.join(version);
            std::fs::create_dir_all(root.join("source.properties").parent().unwrap()).unwrap();
            std::fs::write(root.join("source.properties"), "").unwrap();
            // 99.0.0 is an interrupted download: no clang toolchain.
            if version != "99.0.0" {
                std::fs::create_dir_all(
                    root.join("toolchains/llvm/prebuilt")
                        .join(host_tag())
                        .join("bin"),
                )
                .unwrap();
            }
        }
        let found = newest_ndk(dir.clone()).unwrap();
        assert_eq!(found.file_name().unwrap(), "30.0.16248370");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_release_candidate_does_not_beat_its_final_ndk() {
        let dir = std::env::temp_dir().join(format!("ra-ndk-prerelease-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for version in ["30.0.16248370", "30.0.16248370-rc1"] {
            let root = dir.join(version);
            std::fs::create_dir_all(
                root.join("toolchains/llvm/prebuilt")
                    .join(host_tag())
                    .join("bin"),
            )
            .unwrap();
            std::fs::write(root.join("source.properties"), "").unwrap();
        }
        let found = newest_ndk(dir.clone()).unwrap();
        assert_eq!(found.file_name().unwrap(), "30.0.16248370");
        assert!(version_key("35.0.0") > version_key("35.0.0-rc4"));
        assert!(version_key("36.0.0-rc1") > version_key("35.0.0"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_16kb_check_reads_elf_load_alignment() {
        let aligned = "  LOAD 0x000000 0x00000000 0x00000000 0x1000 0x1000 R E 0x4000\n\
                       LOAD 0x001000 0x00001000 0x00001000 0x0200 0x0200 R W 0x4000\n";
        assert!(check_alignment(aligned).is_ok());
        let bad = aligned.replace("0x4000\n", "0x1000\n");
        assert!(
            check_alignment(&bad)
                .unwrap_err()
                .to_string()
                .starts_with("2 LOAD segments are not 16 KB aligned: ")
        );
        let one_bad = aligned.replacen("0x4000\n", "0x1000\n", 1);
        assert!(
            check_alignment(&one_bad)
                .unwrap_err()
                .to_string()
                .starts_with("1 LOAD segment is not 16 KB aligned: ")
        );
        assert!(check_alignment("no segments here").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_symbol_check_ignores_comments_and_reports_missing_entries() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("ra-symbols-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "// fn Java_pkg_Fake_not_real()\n\
             pub extern \"system\" fn Java_pkg_Fake_call() {}\n",
        )
        .unwrap();
        let script = |name: &str, body: &str| {
            let text = dir.join(format!("{name}.txt"));
            std::fs::write(&text, body).unwrap();
            let path = dir.join(name);
            assert!(
                Command::new("cp")
                    .arg(&text)
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let nm = script("nm", "#!/bin/sh\nexit 0\n");
        let err = check_symbols(&dir, Abi::Arm64, &nm, Path::new("libfake.so"), &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("Java_pkg_Fake_call"), "{err}");
        assert!(!err.contains("not_real"), "{err}");
        assert!(err.contains("arm64-v8a"), "{err}");
        let nm = script("nm-found", "#!/bin/sh\necho '0000 T Java_pkg_Fake_call'\n");
        assert_eq!(
            check_symbols(&dir, Abi::Arm64, &nm, Path::new("libfake.so"), &[]).unwrap(),
            1
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn jni_uses_features_from_the_matching_cargo_artifact() {
        let dir = std::env::temp_dir().join(format!("ra-abi-feature-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            r#"
            pub extern "system" fn Java_A() {}
            #[cfg_attr(feature = "rename", unsafe(export_name = "Java_C"))]
            extern "system" fn helper() {}
            #[cfg(not(feature = "rename"))]
            pub extern "system" fn Java_Default() {}
        "#,
        )
        .unwrap();
        let built = dir.join("libbridge.so");
        std::fs::write(&built, "").unwrap();
        for (features, want) in [(vec![], "Java_Default"), (vec!["rename"], "Java_C")] {
            let artifact = serde_json::json!({"reason":"compiler-artifact","filenames":[built],"features":features});
            let dependency = serde_json::json!({"reason":"compiler-artifact","filenames":[dir.join("libdep.so")],"features":["other"]});
            let messages = format!("{artifact}\n{dependency}\n");
            let actual = artifact_features(&messages, &built).unwrap();
            assert_eq!(actual, features);
            assert_eq!(
                expected_symbols(&dir, Abi::Arm64, &actual).unwrap(),
                ["Java_A", want]
            );
        }
        assert!(artifact_features("", &built).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn jni_checks_follow_target_cfg_on_functions_and_modules() {
        let dir = std::env::temp_dir().join(format!("ra-abi-cfg-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            r#"
            #[cfg(all(target_os="android", target_arch="aarch64"))]
            pub extern "system" fn Java_A() {}
            #[cfg(any(target_arch="x86_64", target_arch="x86"))]
            mod emulator { pub extern "system" fn Java_X() {} }
            #[cfg(not(target_pointer_width="32"))]
            pub extern "system" fn Java_Wide() {}
            #[cfg(unknown_build_flag)]
            pub extern "system" fn Java_Unknown() {}
            #[cfg_attr(target_arch="x86", cfg(any()))]
            fn helper() {
                extern "system" fn Java_NotExported() {}
                #[unsafe(no_mangle)]
                pub extern "system" fn Java_Inner() {}
                #[unsafe(export_name="Java_Renamed")]
                extern "system" fn local() {}
                #[cfg_attr(target_arch="x86", no_mangle)]
                extern "system" fn Java_Disabled() {}
            }
            #[cfg_attr(unknown_build_flag, cfg(any()))]
            pub extern "system" fn Java_Maybe() {}
        "#,
        )
        .unwrap();
        assert_eq!(
            expected_symbols(&dir, Abi::Arm64, &[]).unwrap(),
            [
                "Java_A",
                "Java_Inner",
                "Java_Maybe",
                "Java_Renamed",
                "Java_Unknown",
                "Java_Wide"
            ]
        );
        assert_eq!(
            expected_symbols(&dir, Abi::X86, &[]).unwrap(),
            ["Java_Maybe", "Java_Unknown", "Java_X"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_entry_point_in_a_comment_or_a_string_is_not_declared() {
        let dir = std::env::temp_dir().join(format!("ra-declared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let lib = [
            r#"const S: &str = "error"; const URL: &str = "a://b/*";"#,
            "pub extern \"system\" fn Java_com_example_Add_add() {}",
            "mod nested { pub unsafe extern \"system\"\n fn Java_pkg_Nested_call() {} }",
            "extern \"C\" fn Java_pkg_WrongAbi() {}",
            "    // pub extern \"system\" fn Java_com_example_Add_line_comment() {}",
            "    /// pub extern \"system\" fn Java_com_example_Add_doc_comment() {}",
            "    /* pub extern \"system\" fn Java_com_example_Add_block_comment() {} */",
            "    /*",
            "     * pub extern \"system\" fn Java_com_example_Add_block_line() {}",
            "     */",
            "    const HELP: &str = r#\"extern \"system\" fn Java_com_example_Add_string\"#;",
        ]
        .join("\n");
        std::fs::write(dir.join("src/lib.rs"), lib).unwrap();
        assert_eq!(
            expected_symbols(&dir, Abi::Arm64, &[]).unwrap(),
            vec!["Java_com_example_Add_add", "Java_pkg_Nested_call"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
