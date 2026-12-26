//! The places in the repository that reading the source files does not cover, and that may still
//! hold surface: UI files, `package.json` targets outside the inventory, files of another
//! language, folders skipped by name under a source folder.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use super::Family;
use crate::lang::Lang;
use crate::ts::discover::{FileKind, Package, Workspace};

/// A place that is not covered, and the families it may hide.
pub(super) struct Gap {
    pub families: Vec<Family>,
    pub site: String,
    pub reason: String,
}

/// The folders that nothing ever reads, not even to look for gaps.
const NEVER: [&str; 2] = [".git", "node_modules"];

/// Whether the walk of the repository `root` leaves out the folder `name` under `parent`: one of
/// `NEVER`, or a `target` (the output of cargo or Maven). A `target` that TypeScript discovery
/// reads as code is walked: one that is neither at the root nor beside a `package.json`
/// (`ts::discover::skips`). `lang` is `None` while the language is not chosen yet.
fn never(root: &Path, lang: Option<Lang>, parent: Option<&Path>, name: &str) -> bool {
    NEVER.contains(&name)
        || (name == "target"
            && (lang.is_some_and(|lang| lang != Lang::Ts)
                || crate::ts::discover::skips(root, parent, name)))
}

/// The code extensions that a `package.json` target reads.
const CODE: [&str; 8] = ["js", "mjs", "cjs", "ts", "mts", "cts", "jsx", "tsx"];

/// The output folders a compiled `main` points into, and that the source replaces.
const OUTPUT_DIRS: [&str; 5] = ["dist", "build", "lib", "out", "cjs"];

fn all() -> Vec<Family> {
    Family::ALL.to_vec()
}

fn example(files: &[String]) -> String {
    let shown: Vec<&str> = files.iter().take(3).map(String::as_str).collect();
    let more = files.len().saturating_sub(shown.len());
    if more > 0 {
        format!("{}, and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// All the gaps of the repository `root`. `sources` are the inventoried files, `read` all those
/// the registry read (the inventory and the closure of its imports).
pub(super) fn find(
    root: &Path,
    lang: Lang,
    workspace: &Workspace,
    sources: &HashSet<String>,
    read: &HashSet<String>,
) -> Vec<Gap> {
    let mut gaps = Vec::new();
    ui_files(workspace, &mut gaps);
    if lang == Lang::Ts {
        manifest_targets(root, workspace, sources, &mut gaps);
    }
    let RepoFiles {
        files,
        dir_links,
        file_links,
    } = repo_files(root, lang);
    other_languages(root, lang, &files, &mut gaps);
    skipped_dirs(root, lang, workspace, sources, &files, &mut gaps);
    symlinked_dirs(sources, &dir_links, &mut gaps);
    symlinked_files(root, lang, &file_links, read, &mut gaps);
    cython_files(root, lang, &files, &mut gaps);
    if lang == Lang::Python {
        importable_tests(workspace, &files, read, &mut gaps);
    }
    gaps
}

/// The configuration files (`next.config.js`, `vite.config.ts`) that discovery skips by name and
/// that nothing read, sorted. Node runs them: they may read the environment. A hidden file
/// (`.eslintrc.js`) is not walked and is not listed.
pub(super) fn config_files(
    root: &Path,
    lang: Lang,
    files: &[String],
    read: &HashSet<String>,
) -> Vec<String> {
    if lang != Lang::Ts {
        return Vec::new();
    }
    files
        .iter()
        .filter(|f| {
            let name = f.rsplit('/').next().unwrap_or(f);
            name.contains(".config.")
                && CODE.contains(&extension(f))
                && !declaration(f)
                && !read.contains(*f)
                && skipped_prefix(root, lang, f).is_none()
        })
        .cloned()
        .collect()
}

/// The folders that are symlinks under an inventoried folder: the walk does not follow them.
fn symlinked_dirs(sources: &HashSet<String>, links: &[String], gaps: &mut Vec<Gap>) {
    let under_source = |dir: &str| match dir.rsplit_once('/') {
        Some((parent, _)) => {
            let prefix = format!("{parent}/");
            sources.iter().any(|s| s.starts_with(&prefix))
        }
        None => !sources.is_empty(),
    };
    let hidden: Vec<String> = links.iter().filter(|l| under_source(l)).cloned().collect();
    if let Some(first) = hidden.first() {
        gaps.push(Gap {
            families: all(),
            site: format!("{first}:1"),
            reason: format!(
                "{} symlinked director(y/ies) are not followed ({})",
                hidden.len(),
                example(&hidden)
            ),
        });
    }
}

/// The code files that are symlinks: discovery lists only real files, so a link is read only if
/// an import names it (the closure does follow it). Whether it points inside the repository or
/// outside it, a link that nothing read hides every family.
fn symlinked_files(
    root: &Path,
    lang: Lang,
    links: &[String],
    read: &HashSet<String>,
    gaps: &mut Vec<Gap>,
) {
    let unread: Vec<String> = links
        .iter()
        .filter(|l| !read.contains(*l) && skipped_prefix(root, lang, l).is_none())
        .filter(|l| {
            let ext = extension(l);
            CODE.contains(&ext) || Lang::ALL.iter().any(|x| x.extensions().contains(&ext))
        })
        .cloned()
        .collect();
    if let Some(first) = unread.first() {
        gaps.push(Gap {
            families: all(),
            site: format!("{first}:1"),
            reason: format!(
                "{} not read ({})",
                files_are(unread.len(), "symlinked "),
                example(&unread)
            ),
        });
    }
}

/// "1 .pyx file is" / "2 .pyx files are"; `kind` is the adjective with its trailing space, or "".
fn files_are(n: usize, kind: &str) -> String {
    if n == 1 {
        format!("1 {kind}file is")
    } else {
        format!("{n} {kind}files are")
    }
}

/// `n` with `one` or `many`, no verb: "1 file", "2 files".
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The `.pyx` files (Cython): no reader reads them.
fn cython_files(root: &Path, lang: Lang, files: &[String], gaps: &mut Vec<Gap>) {
    let pyx: Vec<String> = files
        .iter()
        .filter(|f| extension(f) == "pyx" && skipped_prefix(root, lang, f).is_none())
        .cloned()
        .collect();
    if let Some(first) = pyx.first() {
        gaps.push(Gap {
            families: all(),
            site: format!("{first}:1"),
            reason: format!(
                "{} not read ({})",
                files_are(pyx.len(), ".pyx "),
                example(&pyx)
            ),
        });
    }
}

/// An importable `test/` or `testing/` subpackage that discovery classes as tests: if it does not
/// look like a test suite and nothing read it, it hides surface.
fn importable_tests(
    workspace: &Workspace,
    files: &[String],
    read: &HashSet<String>,
    gaps: &mut Vec<Gap>,
) {
    let known: HashSet<&str> = workspace.files.iter().map(|f| f.path.as_str()).collect();
    let mut per: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for file in workspace.files.iter().filter(|f| f.kind == FileKind::Test) {
        let parts: Vec<&str> = file.path.split('/').collect();
        let dirs = parts.len().saturating_sub(1);
        if let Some(i) = (0..dirs).find(|&i| matches!(parts[i], "test" | "testing")) {
            per.entry(parts[..=i].join("/"))
                .or_default()
                .push(&file.path);
        }
    }
    for (dir, members) in per {
        let init = format!("{dir}/__init__.py");
        let parent = dir.rsplit_once('/').map_or("", |(p, _)| p);
        let under_root = workspace.packages.iter().any(|p| {
            !p.src_root.is_empty()
                && (parent == p.src_root || parent.starts_with(&format!("{}/", p.src_root)))
        });
        let importable = known.contains(init.as_str())
            && (under_root || known.contains(format!("{parent}/__init__.py").as_str()));
        if !importable {
            continue;
        }
        let prefix = format!("{dir}/");
        let looks_like_tests = files.iter().any(|f| {
            f.starts_with(&prefix) && {
                let name = f.rsplit('/').next().unwrap_or(f);
                (name.starts_with("test_") && name.ends_with(".py"))
                    || name.ends_with("_test.py")
                    || name == "conftest.py"
            }
        });
        let unread = members.iter().filter(|m| !read.contains(**m)).count();
        if looks_like_tests || unread == 0 {
            continue;
        }
        gaps.push(Gap {
            families: vec![Family::Export, Family::Env, Family::ErrorPath],
            site: format!("{init}:1"),
            reason: format!(
                "{dir} is importable but classified as tests; {} not read",
                files_are(unread, "")
            ),
        });
    }
}

fn ui_files(workspace: &Workspace, gaps: &mut Vec<Gap>) {
    let ui: Vec<String> = workspace
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Ui)
        .map(|f| f.path.clone())
        .collect();
    if let Some(first) = ui.first() {
        gaps.push(Gap {
            families: all(),
            site: format!("{first}:1"),
            reason: format!(
                "{} not read and may export, read the environment or throw ({})",
                files_are(ui.len(), "UI "),
                example(&ui)
            ),
        });
    }
}

/// The size, in bytes, of the biggest file of the repository: what sizes the computation's stack.
pub(super) fn largest_file(root: &Path, lang: Option<Lang>) -> usize {
    use crate::walk::Entries;
    let top = root.to_path_buf();
    let walker = crate::walk::filtered(root, move |entry| {
        !(entry.file_type().is_some_and(|t| t.is_dir())
            && never(
                &top,
                lang,
                entry.path().parent(),
                &entry.file_name().to_string_lossy(),
            ))
    })
    .hidden(true)
    .require_git(false)
    .entries();
    walker
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| e.metadata().ok())
        .map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX))
        .max()
        .unwrap_or(0)
}

/// What the walk of the repository meets, relative to the root, sorted.
#[derive(Default)]
pub(super) struct RepoFiles {
    /// The real files, outside folders that nothing reads.
    pub files: Vec<String>,
    /// The folders that are symlinks: the walk does not follow them.
    pub dir_links: Vec<String>,
    /// The files that are symlinks: discovery does not list them.
    pub file_links: Vec<String>,
}

/// All the files of the repository, outside folders that nothing reads, and the symlinks.
pub(super) fn repo_files(root: &Path, lang: Lang) -> RepoFiles {
    use crate::walk::Entries;
    let top = root.to_path_buf();
    let walker = crate::walk::filtered(root, move |entry| {
        !(entry.file_type().is_some_and(|t| t.is_dir())
            && never(
                &top,
                Some(lang),
                entry.path().parent(),
                &entry.file_name().to_string_lossy(),
            ))
    })
    .hidden(true)
    .require_git(false)
    .entries();
    let mut out = RepoFiles::default();
    // An unreadable entry (permissions, a race with a deletion) is nothing the registry can read
    // either; discovery, which makes the inventory, stops on it.
    for entry in walker.flatten() {
        // The walk starts at `root`: every entry is below it.
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        match entry.file_type() {
            Some(t) if t.is_file() => out.files.push(rel),
            Some(t) if t.is_symlink() && entry.path().is_dir() => out.dir_links.push(rel),
            Some(t) if t.is_symlink() && entry.path().is_file() => out.file_links.push(rel),
            // An ordinary folder is walked; a broken link leads to nothing that Node or Python
            // can load.
            _ => {}
        }
    }
    out.files.sort();
    out.dir_links.sort();
    out.file_links.sort();
    out
}

fn extension(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.'))
        .map_or("", |(_, e)| e)
}

/// Whether `path` is a TypeScript declaration file: it holds only types, never code that runs.
fn declaration(path: &str) -> bool {
    [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

/// The first folder of the path that `lang`'s discovery skips by name (`lang::skips_dir`,
/// discovery's own rule: for TypeScript a build-output name counts only at the root or beside a
/// `package.json`).
fn skipped_prefix(root: &Path, lang: Lang, path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let dirs = parts.len().saturating_sub(1);
    (1..=dirs)
        .map(|n| parts[..n].join("/"))
        .find(|dir| crate::lang::skips_dir(lang, root, dir))
}

fn other_languages(root: &Path, lang: Lang, files: &[String], gaps: &mut Vec<Gap>) {
    let mut per: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for path in files {
        if skipped_prefix(root, lang, path).is_some() {
            continue;
        }
        let ext = extension(path);
        if let Some(other) = Lang::ALL
            .iter()
            .find(|l| **l != lang && l.extensions().contains(&ext))
        {
            per.entry(other.name()).or_default().push(path.clone());
        }
    }
    for (name, paths) in per {
        gaps.push(Gap {
            families: all(),
            site: format!("{}:1", paths[0]),
            reason: format!(
                "{} not read by the {} scan ({})",
                files_are(paths.len(), &format!("{name} ")),
                lang.name(),
                example(&paths)
            ),
        });
    }
}

fn skipped_dirs(
    root: &Path,
    lang: Lang,
    workspace: &Workspace,
    sources: &HashSet<String>,
    files: &[String],
    gaps: &mut Vec<Gap>,
) {
    let extensions = lang.extensions();
    let mut per: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in files {
        let Some(dir) = skipped_prefix(root, lang, path) else {
            continue;
        };
        if declaration(path) || !extensions.contains(&extension(path)) {
            continue;
        }
        per.entry(dir).or_default().push(path.clone());
    }
    // The parent folder directly holds an inventoried file.
    let holds_source = |parent: &str| {
        sources
            .iter()
            .any(|s| s.rsplit_once('/').is_some_and(|(d, _)| d == parent))
    };
    let under_src_root = |parent: &str| {
        workspace.packages.iter().any(|p: &Package| {
            !p.src_root.is_empty()
                && (parent == p.src_root || parent.starts_with(&format!("{}/", p.src_root)))
        })
    };
    for (dir, paths) in per {
        let Some((parent, name)) = dir.rsplit_once('/') else {
            continue;
        };
        if !(holds_source(parent) || under_src_root(parent)) {
            continue;
        }
        gaps.push(Gap {
            families: all(),
            site: format!("{}:1", paths[0]),
            reason: format!(
                "`{name}` is skipped by name but sits inside the source directory `{parent}` and \
                 holds {} ({})",
                plural(paths.len(), "file", "files"),
                example(&paths)
            ),
        });
    }
}

/// The strings of an `exports` value, with the conditions they go through.
fn strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        serde_json::Value::Object(map) => {
            for (key, v) in map {
                // Types do not run.
                if key != "types" {
                    strings(v, out);
                }
            }
        }
        _ => {}
    }
}

/// `path` without a `.extension` on its final component only, so a dotted directory
/// (`dist/v1.0/cli`) is not split at the directory's dot.
fn without_extension(path: &str) -> String {
    let (head, file) = match path.rsplit_once('/') {
        Some((head, file)) => (Some(head), file),
        None => (None, path),
    };
    let stem = if file == "." || file == ".." {
        file
    } else {
        file.rsplit_once('.').map_or(file, |(stem, _)| stem)
    };
    match head {
        Some(head) => format!("{head}/{stem}"),
        None => stem.to_string(),
    }
}

/// Whether the source file the compiled `target` (a path from the package in `dir`) comes from
/// is inventoried.
fn inventoried(dir: &str, target: &str, sources: &HashSet<String>) -> bool {
    let join = |path: &str| crate::ts::discover::join(dir, path);
    if sources.contains(&join(target)) {
        return true;
    }
    let stem = without_extension(target);
    let swapped = target.split_once('/').and_then(|(first, rest)| {
        OUTPUT_DIRS
            .contains(&first)
            .then(|| format!("src/{}", without_extension(rest)))
    });
    let bases = [Some(stem), swapped];
    bases.iter().flatten().any(|base| {
        let last = base.rsplit('/').next().unwrap_or("");
        let directory_index = !matches!(last, "" | "." | "..");
        CODE.iter().any(|e| {
            sources.contains(&join(&format!("{base}.{e}")))
                || (directory_index && sources.contains(&join(&format!("{base}/index.{e}"))))
        })
    })
}

/// The targets of each `package.json` (`bin`, `main`, `module`, `exports`) that no inventoried
/// file covers.
fn manifest_targets(
    root: &Path,
    workspace: &Workspace,
    sources: &HashSet<String>,
    gaps: &mut Vec<Gap>,
) {
    for package in &workspace.packages {
        let manifest = crate::ts::discover::join(&package.dir, "package.json");
        if !crate::obligations::stays_inside(root, &manifest) {
            gaps.push(Gap {
                families: all(),
                site: format!("{manifest}:1"),
                reason: "package.json is a link that leaves the repository, so its entry points are unknown".into(),
            });
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(&manifest)) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(crate::lang::without_bom(&text))
        else {
            gaps.push(Gap {
                families: all(),
                site: format!("{manifest}:1"),
                reason: "package.json is not valid JSON, so its entry points are unknown".into(),
            });
            continue;
        };
        let mut targets: Vec<(&str, Vec<Family>, String)> = Vec::new();
        let bin = [
            Family::Export,
            Family::Command,
            Family::Flag,
            Family::Env,
            Family::ErrorPath,
        ];
        let main = [
            Family::Export,
            Family::Route,
            Family::Env,
            Family::ErrorPath,
        ];
        for (field, families) in [
            ("bin", bin.to_vec()),
            ("main", main.to_vec()),
            ("module", main.to_vec()),
            ("exports", main.to_vec()),
        ] {
            let Some(value) = json.get(field) else {
                continue;
            };
            if field == "bin" && value.as_str().is_some_and(str::is_empty) {
                continue;
            }
            let mut found = Vec::new();
            strings(value, &mut found);
            for target in found {
                targets.push((field, families.clone(), target));
            }
        }
        for (field, families, target) in targets {
            let relative = target.trim_start_matches("./");
            if relative.contains('*') {
                gaps.push(Gap {
                    families,
                    site: format!("{manifest}:1"),
                    reason: format!(
                        "`{field}` target `{target}` is a pattern: the files it covers are not listed"
                    ),
                });
                continue;
            }
            let ext = extension(relative);
            let code = CODE.contains(&ext) || (field == "bin" && ext.is_empty());
            if !code || declaration(relative) {
                continue;
            }
            let path = crate::ts::discover::join(&package.dir, relative);
            if !inventoried(&package.dir, relative, sources) {
                gaps.push(Gap {
                    families,
                    site: format!("{manifest}:1"),
                    reason: format!(
                        "`{field}` points at `{path}`, which no inventoried source file backs"
                    ),
                });
            }
        }
    }
}

/// Whether the repository declares a command in a `package.json` (`bin`).
pub(super) fn declares_bin(root: &Path, workspace: &Workspace) -> bool {
    workspace.packages.iter().any(|package| {
        let manifest = crate::ts::discover::join(&package.dir, "package.json");
        crate::obligations::read_inside(root, &manifest)
            .and_then(|t| {
                serde_json::from_str::<serde_json::Value>(crate::lang::without_bom(&t)).ok()
            })
            .is_some_and(|j| {
                j.get("bin").is_some_and(|bin| match bin {
                    serde_json::Value::Object(entries) => !entries.is_empty(),
                    serde_json::Value::String(target) => !target.is_empty(),
                    other => !other.is_null(),
                })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(paths: &[&str]) -> HashSet<String> {
        paths.iter().map(|p| (*p).to_string()).collect()
    }

    #[test]
    fn a_compiled_target_is_backed_by_its_source() {
        let sources = set(&["src/cli.ts", "src/lib/index.ts"]);
        assert!(inventoried("", "dist/cli.js", &sources));
        assert!(inventoried("", "dist/lib/index.js", &sources));
        assert!(inventoried("", "dist/lib", &sources));
        assert!(!inventoried("", "dist/other.js", &sources));
        assert!(inventoried("", "src/cli.ts", &sources));
        let nested = set(&["packages/cli/src/cli.ts"]);
        assert!(inventoried("packages/cli", "dist/cli.js", &nested));
        assert!(!inventoried("packages/other", "dist/cli.js", &nested));
        let dotted_dir = set(&["packages/cli/src/v1.ts"]);
        assert!(!inventoried("packages/cli", "dist/v1.0/cli", &dotted_dir));
        let dotted_real = set(&["packages/cli/src/v1.0/cli.ts"]);
        assert!(inventoried("packages/cli", "dist/v1.0/cli", &dotted_real));
        let absolute = set(&["src/cli.ts"]);
        assert!(!inventoried("", "/src/cli.js", &absolute));
        let dotted_file = set(&["dist.ts"]);
        assert!(!inventoried("", "dist/..js", &dotted_file));
        assert!(!inventoried("", "dist/..js", &set(&["src/index.ts"])));
        assert!(!inventoried("", "dist/...js", &set(&["index.ts"])));
        let parent = set(&["packages/cli/index.ts"]);
        assert!(!inventoried("packages/cli", "..", &parent));
        let through_file = set(&["src/tool.ts"]);
        assert!(!inventoried("", "src/blocker.ts/../tool.js", &through_file));
    }

    #[test]
    fn config_files_are_the_unread_code_files_named_like_one() {
        // `dist` at the root and `fixtures` anywhere are skipped folders; `src/build` is code.
        let files: Vec<String> = [
            "dist/y.config.js",
            "next.config.js",
            "src/app.config.ts",
            "src/build/x.config.js",
            "src/config.ts",
            "src/fixtures/z.config.js",
            "types/a.config.d.ts",
            "types/a.config.d.mts",
            "types/a.config.d.cts",
            "vite.config.json",
            "web/vite.config.mts",
        ]
        .iter()
        .map(|f| (*f).to_string())
        .collect();
        let read = set(&["src/app.config.ts"]);
        let root = Path::new("no-such-repository");
        assert_eq!(
            config_files(root, Lang::Ts, &files, &read),
            [
                "next.config.js",
                "src/build/x.config.js",
                "web/vite.config.mts"
            ]
        );
        assert!(config_files(root, Lang::Python, &files, &read).is_empty());
    }

    #[test]
    fn declaration_files_are_not_code_gaps() {
        let root = (0_u64..)
            .find_map(|id| {
                let candidate = std::env::temp_dir().join(format!(
                    "rust-anything-gaps-declarations-{}-{id}",
                    std::process::id()
                ));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => Some(candidate),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(e) => panic!("creating {}: {e}", candidate.display()),
                }
            })
            .expect("a fresh temp directory");
        std::fs::create_dir_all(root.join("src/fixtures")).unwrap();
        std::fs::write(
            root.join("package.json"),
            "{\"name\":\"demo\",\"main\":\"dist/index.d.mts\"}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/demo.ts"),
            "export function run() { return 1 }\n",
        )
        .unwrap();
        for file in ["types.d.mts", "types.d.cts"] {
            std::fs::write(
                root.join("src/fixtures").join(file),
                "export type T = string;\n",
            )
            .unwrap();
        }
        let ledger = crate::obligations::ledger(&root, Some(Lang::Ts)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            !ledger.unresolved.iter().any(|u| {
                u.reason.contains("index.d.mts")
                    || u.site.ends_with("types.d.mts:1")
                    || u.site.ends_with("types.d.cts:1")
            }),
            "{:?}",
            ledger.unresolved
        );
    }

    /// The rule is discovery's own (`ts::discover::skips`): a build-output name is skipped at the
    /// root or beside a `package.json`, and is a folder of code anywhere else.
    #[test]
    fn the_first_skipped_folder_of_a_path_is_found() {
        let root =
            std::env::temp_dir().join(format!("rust-anything-gaps-skipped-{}", std::process::id()));
        let package = root.join("packages/x");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("package.json"), "{}\n").unwrap();
        let prefix = |path: &str| skipped_prefix(&root, Lang::Ts, path);

        assert_eq!(prefix("dist/a.js").as_deref(), Some("dist"));
        assert_eq!(
            prefix("packages/x/dist/a.js").as_deref(),
            Some("packages/x/dist")
        );
        assert_eq!(prefix("src/fixtures/a.ts").as_deref(), Some("src/fixtures"));
        // No `package.json` beside it: `src/commands/build` is code, as discovery reads it.
        assert_eq!(prefix("src/build/a.ts"), None);
        assert_eq!(prefix("packages/y/dist/a.js"), None);
        assert_eq!(prefix("src/a.ts"), None);
        // Python's list has no such exception: the name alone decides.
        assert_eq!(
            skipped_prefix(&root, Lang::Python, "pkg/build/a.py").as_deref(),
            Some("pkg/build")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_workspace_package_target_is_backed_by_its_src_file() {
        let root = (0_u64..)
            .find_map(|id| {
                let candidate = std::env::temp_dir().join(format!(
                    "rust-anything-gaps-workspace-{}-{id}",
                    std::process::id()
                ));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => Some(candidate),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(e) => panic!("creating {}: {e}", candidate.display()),
                }
            })
            .expect("a fresh temp directory");
        std::fs::create_dir_all(root.join("packages/cli/src")).unwrap();
        std::fs::write(
            root.join("package.json"),
            "{\"name\":\"root\",\"private\":true,\"workspaces\":[\"packages/*\"]}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("packages/cli/package.json"),
            "{\"name\":\"cli\",\"version\":\"1.0.0\",\"bin\":{\"cli\":\"dist/cli.js\"}}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("packages/cli/src/cli.ts"),
            "export function run() { return 1 }\n",
        )
        .unwrap();
        let ledger = crate::obligations::ledger(&root, Some(Lang::Ts)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            ledger
                .obligations
                .iter()
                .any(|o| o.id == "export:packages/cli/src/cli.ts#run"),
            "{:?}",
            ledger.obligations
        );
        assert!(ledger.unresolved.is_empty(), "{:?}", ledger.unresolved);
    }

    #[test]
    fn a_package_manifest_with_a_utf8_bom_is_read() {
        let root = (0_u64..)
            .find_map(|id| {
                let candidate = std::env::temp_dir().join(format!(
                    "rust-anything-gaps-bom-{}-{id}",
                    std::process::id()
                ));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => Some(candidate),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(e) => panic!("creating {}: {e}", candidate.display()),
                }
            })
            .expect("a fresh temp directory");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("package.json"),
            "\u{feff}{\"name\":\"demo\",\"bin\":{\"demo\":\"dist/demo.js\"}}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/demo.ts"),
            "export function run() { return 1 }\n",
        )
        .unwrap();
        let ledger = crate::obligations::ledger(&root, Some(Lang::Ts)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            !ledger
                .unresolved
                .iter()
                .any(|u| u.reason.contains("not valid JSON")),
            "{:?}",
            ledger.unresolved
        );
        assert!(
            ledger
                .obligations
                .iter()
                .any(|o| o.id == "export:src/demo.ts#run"),
            "{:?}",
            ledger.obligations
        );
    }
}
