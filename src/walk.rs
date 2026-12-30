//! Directory walks that read `.gitignore` the way git does: from the repository root down to the
//! scanned folder and below it, never from folders above the repository (a `*` in a home-folder
//! `.gitignore` would otherwise hide every file).

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ignore::gitignore::Gitignore;
use ignore::{DirEntry, WalkBuilder, WalkState};

/// `.gitignore` files in the folders between the repository root and the scanned folder.
struct Outer {
    root: PathBuf,
    base: PathBuf,
    matchers: Vec<(PathBuf, Gitignore)>,
    /// Whether a `.gitignore` in a folder above `root` ignores `root` or one of its parent
    /// folders: git ignores everything below an excluded folder, so none of it is walked.
    ignored: bool,
    /// The `.gitignore` of each folder at or below `root`, each read once: one of them can
    /// re-include what a `.gitignore` above the root ignores.
    inner: Mutex<HashMap<PathBuf, Option<Gitignore>>>,
}

impl Outer {
    fn new(root: &Path) -> Option<Self> {
        let base = root.canonical().ok()?;
        if base.join(".git").exists() {
            return None;
        }
        let repo = base.ancestors().skip(1).find(|d| d.join(".git").exists())?;
        let mut matchers: Vec<(PathBuf, Gitignore)> = base
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(repo))
            .filter_map(|d| {
                let file = d.join(".gitignore");
                file.is_file()
                    .then(|| (d.to_path_buf(), Gitignore::new(file).0))
            })
            .collect();
        matchers.reverse();
        let ignored = base
            .ancestors()
            .take_while(|d| d.starts_with(repo))
            .any(|d| outer_ignores(&matchers, d, true));
        (!matchers.is_empty()).then(|| Self {
            root: root.to_path_buf(),
            base,
            matchers,
            ignored,
            inner: Mutex::new(HashMap::new()),
        })
    }

    /// Whether the walk drops `entry`: a `.gitignore` above the root ignores it, and no
    /// `.gitignore` at or below the root re-includes it.
    fn ignores(&self, entry: &DirEntry) -> bool {
        if entry.depth() == 0 {
            return false;
        }
        if self.ignored {
            return true;
        }
        let rel = entry
            .path()
            .strip_prefix(&self.root)
            .unwrap_or(entry.path());
        let path = self.base.join(rel);
        let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
        self.outside_ignores(&path, is_dir) && !self.reincludes(rel, &path, is_dir)
    }

    /// Whether a `.gitignore` in a folder above the root ignores `path`: the nearest of them with
    /// a rule for it decides.
    fn outside_ignores(&self, path: &Path, is_dir: bool) -> bool {
        outer_ignores(&self.matchers, path, is_dir)
    }

    /// Whether a `.gitignore` at or below the root re-includes `path`, which `rel` names under the
    /// root: the nearest of them with a rule for it decides, as git reads the files of the folders
    /// between the root and the file. A folder the walk itself prunes cannot re-include one, which
    /// is git's rule too: nothing below a folder git ignores is re-included.
    fn reincludes(&self, rel: &Path, path: &Path, is_dir: bool) -> bool {
        for folder in rel.ancestors().skip(1) {
            let Some(gitignore) = self.gitignore(&self.base.join(folder)) else {
                continue;
            };
            let found = gitignore.matched(path, is_dir);
            if found.is_ignore() {
                return false;
            }
            if found.is_whitelist() {
                return true;
            }
        }
        false
    }

    /// The `.gitignore` in `folder`, read once per walk.
    fn gitignore(&self, folder: &Path) -> Option<Gitignore> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(read) = inner.get(folder) {
            return read.clone();
        }
        let file = folder.join(".gitignore");
        let read = file.is_file().then(|| Gitignore::new(&file).0);
        inner.insert(folder.to_path_buf(), read.clone());
        read
    }
}

/// Whether one of the `.gitignore` files above the root ignores `path`, a file or a folder: the
/// nearest file with a rule for it decides, and a file says nothing about its own folder.
fn outer_ignores(matchers: &[(PathBuf, Gitignore)], path: &Path, is_dir: bool) -> bool {
    for (folder, matcher) in matchers.iter().rev() {
        if path == folder || !path.starts_with(folder) {
            continue;
        }
        let found = matcher.matched(path, is_dir);
        if found.is_ignore() {
            return true;
        }
        if found.is_whitelist() {
            return false;
        }
    }
    false
}

/// `canonicalize` without Windows' `\\?\` verbatim prefix, which `java -cp`, `-D` library
/// paths and other tools reject. Elsewhere it is `canonicalize` itself.
pub trait Canonical {
    fn canonical(&self) -> std::io::Result<PathBuf>;
}

impl Canonical for Path {
    fn canonical(&self) -> std::io::Result<PathBuf> {
        let path = self.canonicalize()?;
        Ok(match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
            _ => path,
        })
    }
}

/// `root` as [`Canonical::canonical`] resolves it, or `no folder <root>` when it does not exist,
/// the words `analyze`, `log` and `rules` use, instead of the operating system's error.
pub fn resolve_root(root: &Path) -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    require_existing_path(root, "")?;
    root.canonical()
        .with_context(|| format!("resolving {}", root.display()))
}

pub(crate) fn require_existing_path(path: &Path, hint: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    if !path
        .try_exists()
        .with_context(|| format!("reading {}", path.display()))?
    {
        anyhow::bail!("no folder {}{hint}", path.display());
    }
    Ok(())
}

/// [`resolve_root`] for a command that runs a workload in the folder: a file as the root would
/// become the workload's working directory, and the spawn would fail with an error that reads as
/// if the interpreter were missing.
pub fn resolve_workload_root(root: &Path, command: &str) -> anyhow::Result<PathBuf> {
    let resolved = resolve_root(root)?;
    anyhow::ensure!(
        resolved.is_dir(),
        "{} is a file; `{command}` takes the folder of the repository",
        root.display()
    );
    Ok(resolved)
}

/// Whether a URL uses the case-insensitive `file://` scheme.
pub fn is_file_url(url: &str) -> bool {
    url.get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file://"))
}

/// Local file URLs have an empty authority or an explicit localhost.
pub fn is_local_file_url(url: &str) -> bool {
    if !is_file_url(url) {
        return false;
    }
    let rest = &url[7..];
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // Some V8 coverage reports percent-encode the entire absolute path.
    if rest.contains('/') || !rest.contains('%') {
        return false;
    }
    let decoded = percent_encoding::percent_decode_str(rest).decode_utf8_lossy();
    (decoded.starts_with('/') && !decoded.starts_with("//")) || has_drive(&decoded)
}

/// The path a local `file://` URL names, percent-decoded. An empty authority and `localhost` are
/// local. On Windows the URL is `file:///C:/...`; when `root` is a drive path the slash before the
/// drive letter is dropped so the path compares with it. Under a Unix root `/C:/repo` the slash is
/// part of the path and stays.
pub fn file_url_path(url: &str, root: &Path) -> Option<String> {
    if !is_local_file_url(url) {
        return None;
    }
    let path = &url[7..];
    let path = match path.split_once('/') {
        Some((host, _)) if host.eq_ignore_ascii_case("localhost") => &path[host.len()..],
        None if path.eq_ignore_ascii_case("localhost") => "/",
        _ => path,
    };
    let path = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    Some(match path.strip_prefix('/') {
        Some(rest) if has_drive(rest) && has_drive(&root.to_string_lossy()) => rest.to_string(),
        _ => path.into_owned(),
    })
}

/// Whether a path starts with a Windows drive: `C:/` or `C:\`.
pub fn has_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

/// A crate `bridge` generated inside the project: its wrappers reuse the original's names, so a
/// source walk that entered it would find every class or module twice.
fn bridge_crate(entry: &DirEntry) -> bool {
    entry.depth() > 0
        && entry.file_type().is_some_and(|t| t.is_dir())
        && entry.path().join(crate::bridge::MANIFEST).is_file()
}

/// The repository's `rust/` folder once rust-anything works in it (a recording in `app-cases/`
/// or a front door in `app/`): everything a port writes lives there, and none of it is the
/// original's source. A project's own `rust/` folder without that state is walked as usual.
fn port_folder(entry: &DirEntry) -> bool {
    entry.depth() == 1
        && entry.file_name() == "rust"
        && entry.file_type().is_some_and(|t| t.is_dir())
        && ["app-cases", "app"]
            .iter()
            .any(|d| entry.path().join(d).join(crate::app::CONFIG_FILE).is_file())
}

/// Folders that never hold source: dependencies, build output and version control. Language
/// discovery leaves most of them to ignore rules, so a walk without those rules skips them itself.
const NEVER: [&str; 6] = ["node_modules", "target", "vendor", ".git", "dist", "build"];

pub(crate) fn never_holds_source(name: &str) -> bool {
    NEVER.contains(&name)
}

/// Whether `path`, an entry of a walk of `root`, is inside a folder that never holds source. Only
/// the part below `root` counts: no walk filters its own root, so a repository in a folder called
/// `build` is walked, and counting the root's own name would make every file under it look
/// skipped.
fn never_folder(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .any(|c| NEVER.contains(&c.as_os_str().to_string_lossy().as_ref()))
}

thread_local! {
    static RULES_OFF: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with every walk `filtered` builds on this thread reading no ignore rules
/// (`.gitignore`, `.ignore`, git's excludes and an enclosing repository's), and skipping the
/// folders that never hold source instead. A language's own discovery run inside `f` finds what it
/// would find if those rules excluded nothing.
pub fn without_ignore_rules<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            RULES_OFF.with(|off| off.set(self.0));
        }
    }
    let _restore = Restore(RULES_OFF.with(|off| off.replace(true)));
    f()
}

/// A walk of `root` that keeps an entry when `keep` says so and git would not ignore it.
pub fn filtered<F>(root: &Path, keep: F) -> WalkBuilder
where
    F: Fn(&DirEntry) -> bool + Send + Sync + 'static,
{
    let mut walk = WalkBuilder::new(root);
    walk.parents(false).sort_by_file_name(std::ffi::OsStr::cmp);
    let rules_off = RULES_OFF.with(Cell::get);
    if rules_off {
        walk.git_ignore(false)
            .git_exclude(false)
            .git_global(false)
            .ignore(false);
    }
    let outer = (!rules_off)
        .then(|| Outer::new(root))
        .flatten()
        .map(Arc::new);
    let walk_root = root.to_path_buf();
    walk.filter_entry(move |e| {
        keep(e)
            && !bridge_crate(e)
            && !port_folder(e)
            && !outer.as_ref().is_some_and(|o| o.ignores(e))
            // The walks never filter `root` itself: a repository in a folder called `build` is
            // walked.
            && !(rules_off && never_folder(e.path(), &walk_root))
    });
    walk
}

const SERIAL_DIRS: usize = 64;

const PARALLEL_THREADS: usize = 4;

pub trait Entries {
    fn entries(&self) -> std::vec::IntoIter<Result<DirEntry, ignore::Error>>;
}

impl Entries for WalkBuilder {
    fn entries(&self) -> std::vec::IntoIter<Result<DirEntry, ignore::Error>> {
        let mut found = Vec::new();
        let mut dirs = 0;
        for entry in self.build() {
            if entry
                .as_ref()
                .is_ok_and(|e| e.file_type().is_some_and(|t| t.is_dir()))
            {
                dirs += 1;
                if dirs == SERIAL_DIRS + 1 {
                    let threads = std::thread::available_parallelism()
                        .map_or(1, |n| n.get())
                        .min(PARALLEL_THREADS);
                    if threads > 1 {
                        return parallel(self, threads).into_iter();
                    }
                }
            }
            found.push(entry);
        }
        found.into_iter()
    }
}

fn parallel(walk: &WalkBuilder, threads: usize) -> Vec<Result<DirEntry, ignore::Error>> {
    struct Batch<'a> {
        all: &'a Mutex<Vec<Result<DirEntry, ignore::Error>>>,
        mine: Vec<Result<DirEntry, ignore::Error>>,
    }
    impl Drop for Batch<'_> {
        fn drop(&mut self) {
            self.all
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .append(&mut self.mine);
        }
    }
    let all = Mutex::new(Vec::new());
    let mut walk = walk.clone();
    walk.threads(threads).build_parallel().run(|| {
        let mut batch = Batch {
            all: &all,
            mine: Vec::new(),
        };
        Box::new(move |entry| {
            batch.mine.push(entry);
            WalkState::Continue
        })
    });
    let mut all = all.into_inner().unwrap_or_else(PoisonError::into_inner);
    all.sort_by(|a, b| match (a, b) {
        (Ok(a), Ok(b)) => a.path().cmp(b.path()),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => std::cmp::Ordering::Equal,
    });
    all
}

/// A walk of `root` that skips only what git would ignore.
pub fn builder(root: &Path) -> WalkBuilder {
    filtered(root, |_| true)
}

/// Files with one of `extensions` under `root` that ignore rules exclude, outside folders that
/// never hold source (dependencies, build output, version control). `analyze` counts ignored
/// source with each language's own discovery inside `without_ignore_rules` instead, so a folder
/// that discovery skips holds none; this count goes by extension only.
pub fn ignored_files(root: &Path, extensions: &[&str]) -> usize {
    let has_ext = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.contains(&e))
    };
    let skipped = root.to_path_buf();
    let all = WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(true)
        .filter_entry(move |e| !never_folder(e.path(), &skipped))
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()) && has_ext(e.path()))
        .count();
    let walked = root.to_path_buf();
    let kept = builder(root)
        .hidden(true)
        .require_git(false)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()) && has_ext(e.path()))
        .filter(move |e| !never_folder(e.path(), &walked))
        .count();
    all.saturating_sub(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localhost_file_urls_name_local_paths() {
        let root = Path::new("/repo");
        assert_eq!(
            file_url_path("file://localhost/tmp/My%20App/a.ts", root).as_deref(),
            Some("/tmp/My App/a.ts")
        );
        assert_eq!(
            file_url_path("FiLe://LOCALHOST/tmp/a.ts", root).as_deref(),
            Some("/tmp/a.ts")
        );
    }

    #[test]
    fn bare_localhost_file_urls_name_the_root() {
        let root = Path::new("/repo");
        for url in ["file://localhost", "file://LOCALHOST"] {
            assert_eq!(file_url_path(url, root).as_deref(), Some("/"));
        }
    }

    #[test]
    fn file_url_schemes_are_case_insensitive_and_paths_stay_percent_decoded() {
        let root = Path::new("/repo");
        for url in [
            "file:///repo/My%20File.ts",
            "FILE:///repo/My%20File.ts",
            "File:///repo/My%20File.ts",
            "fIlE:///repo/My%20File.ts",
        ] {
            assert!(is_file_url(url));
            assert_eq!(
                file_url_path(url, root).as_deref(),
                Some("/repo/My File.ts")
            );
        }
        assert_eq!(file_url_path("FILE://remote/path", root), None);
        assert!(!is_file_url("https://example.com/file.ts"));
        assert_eq!(file_url_path("https://example.com/file.ts", root), None);
    }

    #[test]
    fn a_walk_yields_entries_in_name_order_whatever_the_file_system_order() {
        let dir = std::env::temp_dir().join(format!("ra-walk-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("m")).unwrap();
        let names = [
            "zeta",
            "alpha",
            "mid",
            "beta",
            "omega",
            "gamma",
            "delta",
            "pom.xml",
            "build.gradle",
            "A.csproj",
            "Z.csproj",
            "kappa",
            "iota",
            "theta",
            "eta",
            "nu",
        ];
        for name in names {
            std::fs::write(dir.join(name), "").unwrap();
            std::fs::write(dir.join("m").join(name), "").unwrap();
        }
        let walked: Vec<String> = builder(&dir)
            .build()
            .flatten()
            .filter(|e| e.depth() > 0)
            .map(|e| {
                e.path()
                    .strip_prefix(&dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        let mut sorted = names.to_vec();
        sorted.push("m");
        sorted.sort_unstable();
        let mut expected = Vec::new();
        for name in sorted {
            expected.push(name.to_string());
            if name == "m" {
                let mut inner = names.to_vec();
                inner.sort_unstable();
                expected.extend(inner.iter().map(|n| format!("m/{n}")));
            }
        }
        assert_eq!(walked, expected);
    }

    #[test]
    fn a_workload_root_that_is_a_file_is_refused_by_name() {
        let dir = std::env::temp_dir().join(format!("ra-workload-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("package.json");
        std::fs::write(&file, "{}").unwrap();
        for command in ["profile", "go"] {
            let message = format!("{:#}", resolve_workload_root(&file, command).unwrap_err());
            assert_eq!(
                message,
                format!(
                    "{} is a file; `{command}` takes the folder of the repository",
                    file.display()
                )
            );
        }
        assert_eq!(
            resolve_workload_root(&dir, "profile").unwrap(),
            dir.canonical().unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_root_is_no_folder_not_an_os_error() {
        let missing =
            std::env::temp_dir().join(format!("ra-no-such-folder-{}", std::process::id()));
        let message = format!("{:#}", resolve_root(&missing).unwrap_err());
        assert_eq!(message, format!("no folder {}", missing.display()));
        let here = std::env::temp_dir();
        assert_eq!(resolve_root(&here).unwrap(), here.canonical().unwrap());
    }

    fn files(root: &Path) -> Vec<String> {
        let mut out: Vec<String> = builder(root)
            .hidden(true)
            .require_git(false)
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| {
                e.path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn ignore_files_above_the_repository_are_not_read() {
        let tmp = std::env::temp_dir().join(format!("ra-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let repo = tmp.join("home/proj");
        std::fs::create_dir_all(repo.join("src/gen")).unwrap();
        std::fs::write(tmp.join("home/.gitignore"), "*\n").unwrap();
        std::fs::write(repo.join("src/a.ts"), "").unwrap();
        std::fs::write(repo.join("src/gen/b.ts"), "").unwrap();
        assert_eq!(
            files(&repo),
            ["src/a.ts", "src/gen/b.ts"],
            "not a repository"
        );

        std::fs::create_dir(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".gitignore"), "/src/gen/\n").unwrap();
        assert_eq!(files(&repo), ["src/a.ts"], "repository root");
        assert_eq!(
            files(&repo.join("src")),
            ["a.ts"],
            "folder inside the repository"
        );

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_scanned_folder_inside_a_folder_git_ignores_keeps_nothing() {
        let tmp = std::env::temp_dir().join(format!("ra-walk-ignored-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("gen/deep")).unwrap();
        std::fs::write(repo.join(".gitignore"), "gen/\n").unwrap();
        std::fs::write(repo.join("gen/a.ts"), "").unwrap();
        std::fs::write(repo.join("gen/deep/b.ts"), "").unwrap();
        assert_eq!(files(&repo), Vec::<String>::new());
        assert_eq!(
            files(&repo.join("gen")),
            Vec::<String>::new(),
            "git ignores the folder and everything below it"
        );
        assert_eq!(files(&repo.join("gen/deep")), Vec::<String>::new());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn bridge_crates_inside_the_project_are_not_source() {
        let tmp = std::env::temp_dir().join(format!("ra-walk-bridge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::create_dir_all(tmp.join("rust/x-rs/java")).unwrap();
        std::fs::write(tmp.join("src/A.java"), "").unwrap();
        std::fs::write(tmp.join("rust/x-rs/rust-anything.json"), "{}").unwrap();
        std::fs::write(tmp.join("rust/x-rs/java/A.java"), "").unwrap();
        assert_eq!(files(&tmp), ["src/A.java"]);
        assert!(
            files(&tmp.join("rust/x-rs")).contains(&"java/A.java".to_string()),
            "a walk of the crate itself still sees its files"
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_root_inside_a_folder_that_never_holds_source_ignores_nothing_extra() {
        let tmp = std::env::temp_dir().join(format!("ra-walk-never-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        // The same folder twice: once under a name of its own, once under `build`, which is a
        // folder the walks skip below their root. Its own name is not below its root.
        let plain = tmp.join("plain");
        let under_build = tmp.join("build/proj");
        for root in [&plain, &under_build] {
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(root.join("src/a.ts"), "").unwrap();
            std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
            std::fs::write(root.join("a.log"), "").unwrap();
            assert_eq!(
                ignored_files(root, &["ts", "log"]),
                1,
                "only the .log file is ignored, in {}",
                root.display()
            );
        }
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_gitignore_below_the_root_reincludes_what_one_above_it_ignores() {
        let tmp = std::env::temp_dir().join(format!("ra-walk-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let src = repo.join("src");
        std::fs::create_dir_all(src.join("out")).unwrap();
        // The repository ignores every `.log` and its own `out` folder; the scanned folder
        // re-includes one log and one file of that folder.
        std::fs::write(repo.join(".gitignore"), "*.log\nout/\n").unwrap();
        std::fs::write(src.join(".gitignore"), "!keep.log\n!out/keep.ts\n").unwrap();
        for file in [
            "src/keep.log",
            "src/drop.log",
            "src/a.ts",
            "src/out/keep.ts",
        ] {
            std::fs::write(repo.join(file), "").unwrap();
        }
        // git reads both files, and the deeper one re-includes the log.
        assert_eq!(files(&src), ["a.ts", "keep.log"]);
        // `out` is a folder git ignores, and a file in one stays ignored however a `.gitignore`
        // below it reads: the walk prunes the folder at the root, so `keep.ts` is never reached.
        assert_eq!(files(&repo), ["src/a.ts", "src/keep.log"]);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    fn listed(
        entries: impl Iterator<Item = Result<DirEntry, ignore::Error>>,
        root: &Path,
    ) -> Vec<String> {
        entries
            .flatten()
            .map(|e| {
                let kind = match e.file_type() {
                    Some(t) if t.is_symlink() => "link",
                    Some(t) if t.is_dir() => "dir",
                    _ => "file",
                };
                let rel = e.path().strip_prefix(root).unwrap().to_string_lossy();
                format!("{kind} {}", rel.replace('\\', "/"))
            })
            .collect()
    }

    fn tree(root: &Path) {
        let _ = std::fs::remove_dir_all(root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(".gitignore", "*.log\n!keep.log\n/ignored/\nnode_modules/\n");
        write("ignored/a.py", "");
        write("node_modules/dep/index.js", "");
        write("keep.log", "");
        write("drop.log", "");
        write(".env", "");
        write(".cache/x.py", "");
        write("rust/x-rs/rust-anything.json", "{}");
        write("rust/x-rs/src/lib.py", "");
        write("a/inner.py", "");
        write("a-b/inner.py", "");
        write("a.b", "");
        write("A/upper.py", "");
        for i in 0..90 {
            write(&format!("pkg{i}/src/m{}.py", 90 - i), "");
        }
        write("pkg3/.gitignore", "!*.log\n");
        write("pkg3/src/re.log", "");
        write("pkg5/.ignore", "secret.txt\n");
        write("pkg5/secret.txt", "");
        write("pkg5/open.txt", "");
        #[cfg(unix)]
        {
            let outside = root.with_extension("outside");
            std::fs::write(&outside, "").unwrap();
            std::os::unix::fs::symlink(root, root.join("loop")).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("hosts")).unwrap();
            std::os::unix::fs::symlink(root.join("missing"), root.join("dangling")).unwrap();
            write("locked/hidden.py", "");
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
        }
    }

    fn untree(root: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                root.join("locked"),
                std::fs::Permissions::from_mode(0o755),
            );
            let _ = std::fs::remove_file(root.with_extension("outside"));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_parallel_walk_lists_what_the_serial_walk_lists_in_the_same_order() {
        let root = std::env::temp_dir().join(format!("ra-walk-parallel-{}", std::process::id()));
        tree(&root);
        let discovery = || {
            let mut walk = filtered(&root, |_| true);
            walk.hidden(true).require_git(false);
            walk
        };
        let walks = [discovery(), builder(&root), {
            let mut walk = filtered(&root, |e| e.file_name() != ".git");
            walk.standard_filters(false).max_depth(Some(4));
            walk
        }];
        let mut serial_lists = Vec::new();
        for walk in &walks {
            let serial = listed(walk.build(), &root);
            assert!(
                serial.iter().filter(|e| e.starts_with("dir ")).count() > SERIAL_DIRS,
                "the tree is big enough for the parallel walk"
            );
            assert_eq!(listed(parallel(walk, 4).into_iter(), &root), serial);
            for _ in 0..5 {
                assert_eq!(listed(walk.entries(), &root), serial);
            }
            serial_lists.push(serial);
        }
        let locked = std::fs::read_dir(root.join("locked")).is_err();
        untree(&root);

        let discovered = &serial_lists[0];
        let has = |entry: &str| discovered.iter().any(|e| e == entry);
        for kept in [
            "file keep.log",
            "file pkg3/src/re.log",
            "file pkg5/open.txt",
            "file a.b",
            "file pkg0/src/m90.py",
        ] {
            assert!(has(kept), "{kept} is listed");
        }
        for dropped in [
            "file drop.log",
            "file ignored/a.py",
            "file node_modules/dep/index.js",
            "file pkg5/secret.txt",
            "file .env",
            "file .cache/x.py",
            "dir rust/x-rs",
            "file rust/x-rs/src/lib.py",
        ] {
            assert!(!has(dropped), "{dropped} is not listed");
        }
        let position = |entry: &str| discovered.iter().position(|e| e == entry).unwrap();
        assert!(position("file a/inner.py") < position("dir a-b"));
        assert!(position("file a-b/inner.py") < position("file a.b"));
        if cfg!(unix) {
            assert!(has("link loop") && has("link hosts") && has("link dangling"));
            assert!(!discovered.iter().any(|e| e.contains("loop/")));
            assert!(has("dir locked") && has("file locked/hidden.py") != locked);
        }
    }

    #[test]
    fn a_small_tree_is_walked_on_the_calling_thread_with_its_errors_in_place() {
        let root = std::env::temp_dir().join(format!("ra-walk-small-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/b")).unwrap();
        std::fs::write(root.join("src/a.py"), "").unwrap();
        std::fs::write(root.join("src/b/c.py"), "").unwrap();
        let walk = builder(&root);
        let serial: Vec<String> = walk
            .build()
            .map(|e| match e {
                Ok(e) => e.path().display().to_string(),
                Err(e) => e.to_string(),
            })
            .collect();
        let entries: Vec<String> = walk
            .entries()
            .map(|e| match e {
                Ok(e) => e.path().display().to_string(),
                Err(e) => e.to_string(),
            })
            .collect();
        let missing = builder(&root.join("missing")).entries().collect::<Vec<_>>();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(entries, serial);
        assert_eq!(missing.len(), 1);
        assert!(missing[0].as_ref().is_err_and(|e| e.depth() == Some(0)));
    }
}
