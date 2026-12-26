use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, bail};
use serde::Serialize;

use super::Target;
use crate::lang::Lang;
use crate::risks::Risk;
use crate::ts::discover::{FileKind, Workspace, join};
use crate::ts::scan::FileFacts;

#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub packages: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub everything: bool,
}

impl Scope {
    pub fn everything() -> Self {
        Self {
            everything: true,
            ..Self::default()
        }
    }

    pub fn for_plan(
        packages: Vec<String>,
        include: Vec<String>,
        exclude: Vec<String>,
        whole_app: bool,
    ) -> Self {
        let everything = whole_app && packages.is_empty() && include.is_empty();
        Self {
            packages,
            include,
            exclude,
            everything,
        }
    }

    fn explicit(&self) -> bool {
        !self.packages.is_empty() || !self.include.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Unpublished,
    NotReached,
    Demo,
    Tooling,
    Excluded,
    NotIncluded,
    OtherPackage,
}

#[derive(Clone, Debug, Serialize)]
pub struct LeftOut {
    pub reason: Reason,
    pub what: String,
    pub files: usize,
    pub units: usize,
    pub samples: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PackageScope {
    pub name: String,
    pub published: bool,
    pub entries: Vec<String>,
    pub entries_from: Vec<String>,
    pub planned: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScopeReport {
    pub mode: &'static str,
    pub planned_files: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<PackageScope>,
    pub left_out: Vec<LeftOut>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

pub(super) struct Planned {
    pub planned: Vec<bool>,
    pub report: Option<ScopeReport>,
    pub entries: Vec<(String, Vec<usize>)>,
    pub runtime_entries: BTreeMap<String, usize>,
}

const DEMO_DIRS: &[&str] = &[
    "demo",
    "demos",
    "doc",
    "docs",
    "example",
    "examples",
    "sample",
    "samples",
    "stories",
    "storybook",
    ".storybook",
    "cypress",
];

const TOOLS: &[&str] = &[
    "babel",
    "commitlint",
    "cypress",
    "esbuild",
    "eslint",
    "gulpfile",
    "gruntfile",
    "jest",
    "karma",
    "lint-staged",
    "playwright",
    "postcss",
    "prettier",
    "rollup",
    "stylelint",
    "tailwind",
    "tsup",
    "vite",
    "vitest",
    "webpack",
];

const OUTPUT_SEGMENTS: &[&str] = &[
    "dist", "build", "lib", "out", "esm", "cjs", "es", "mjs", "umd", "types", "typings", "bundles",
    "module", "commonjs", "fesm2015", "fesm2020", "fesm2022", "esm2015", "esm2020", "esm2022",
];

const ENTRY_FIELDS: &[&str] = &[
    "main", "module", "types", "typings", "source", "svelte", "browser", "bin",
];

#[derive(Default)]
struct Manifest {
    found: bool,
    published: bool,
    declares_entry: bool,
    runtime: BTreeMap<String, Vec<String>>,
    entries: Vec<String>,
    patterns: Vec<String>,
    files: Vec<String>,
}

fn manifest(root: &Path, dir: &str) -> Manifest {
    let Ok(text) = std::fs::read_to_string(root.join(join(dir, "package.json"))) else {
        return Manifest::default();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
    else {
        return Manifest::default();
    };
    let mut m = Manifest {
        found: true,
        published: json["name"].as_str().is_some_and(|n| !n.is_empty())
            && json["private"].as_bool() != Some(true),
        ..Manifest::default()
    };
    // Keep exact package subpaths separate. Multiple runtime conditions are
    // unambiguous only when they all resolve to the same source file.
    if let Some(map) = json["exports"]
        .as_object()
        .filter(|m| m.keys().any(|k| k.starts_with('.')))
    {
        // Node rejects an exports object mixing conditions and subpaths.
        let valid = map.keys().all(|k| k == "." || k.starts_with("./"));
        for (key, value) in map {
            if valid
                && let Some(suffix) = key.strip_prefix('.')
                && !suffix.contains('*')
                && let Some(targets) = runtime_targets(value)
            {
                m.runtime.insert(suffix.to_string(), targets);
            }
        }
    } else if let Some(exports) = json.get("exports") {
        if let Some(targets) = runtime_targets(exports) {
            m.runtime.insert(String::new(), targets);
        }
    } else {
        let targets = m.runtime.entry(String::new()).or_default();
        for key in ["main", "module", "source", "svelte", "browser"] {
            if let Some(path) = json[key].as_str() {
                targets.push(path.to_string());
            }
        }
        if targets.is_empty() {
            targets.push("index".into());
        }
    }
    let mut exports = Vec::new();
    collect_strings(&json["exports"], &mut exports);
    let mut leaves: Vec<_> = exports.iter().filter_map(|s| export_path(s)).collect();
    m.declares_entry = !json["exports"].is_null();
    for field in ENTRY_FIELDS {
        let value = &json[*field];
        if *field == "browser" && value.is_object() {
            continue;
        }
        m.declares_entry |= !value.is_null();
        collect_strings(value, &mut leaves);
    }
    for leaf in leaves {
        if leaf.contains('*') {
            m.patterns.push(leaf);
        } else {
            m.entries.push(leaf);
        }
    }
    if let Some(files) = json["files"].as_array() {
        for f in files.iter().filter_map(|f| f.as_str()) {
            if f.starts_with('!') {
                continue;
            }
            let prefix = f.split('*').next().unwrap_or("");
            let prefix = prefix
                .trim_start_matches("./")
                .trim_end_matches('/')
                .to_string();
            if !prefix.is_empty() {
                m.files.push(prefix);
            }
        }
    }
    m
}

/// Validate before source remapping can strip an invalid segment. Decode each
/// URL segment separately so an escaped slash cannot smuggle in a new boundary.
fn export_path(target: &str) -> Option<String> {
    fn reserved(part: &str) -> bool {
        matches!(part, "." | "..") || part.eq_ignore_ascii_case("node_modules")
    }
    let target = target.strip_prefix("./")?;
    let path = if let Some((path, suffix)) = target.split_once(['?', '#']) {
        // Node checks reserved segments across the full target. The first
        // suffix fragment continues the preceding segment until a separator.
        for part in suffix.split(['/', '\\']).skip(1) {
            if reserved(&percent_encoding::percent_decode_str(part).decode_utf8_lossy()) {
                return None;
            }
        }
        path
    } else {
        target
    };
    if path.chars().any(char::is_control)
        || path.split('%').skip(1).any(|s| {
            !s.get(..2)
                .is_some_and(|hex| hex.bytes().all(|c| c.is_ascii_hexdigit()))
        })
    {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        let part = percent_encoding::percent_decode_str(part)
            .decode_utf8()
            .ok()?;
        if part.is_empty() || reserved(&part) || part.contains(['/', '\\', '\0']) {
            return None;
        }
        parts.push(part);
    }
    Some(format!("./{}", parts.join("/")))
}

/// An unavailable runtime condition (including null) must not disappear when
/// checking whether all branches agree. Type resolution has no runtime load.
fn runtime_targets(value: &serde_json::Value) -> Option<Vec<String>> {
    use serde_json::Value;
    fn collect(value: &Value, out: &mut Vec<String>) -> Option<()> {
        match value {
            // Without a standard Node ESM branch an import can fail even if
            // every custom condition and require point to the same file.
            Value::Object(map)
                if ["import", "node", "default"]
                    .iter()
                    .any(|key| map.contains_key(*key)) =>
            {
                for (key, target) in map {
                    // Node rejects array-index keys anywhere in a condition map.
                    if key
                        .parse::<u32>()
                        .is_ok_and(|i| i != u32::MAX && i.to_string() == *key)
                    {
                        return None;
                    }
                    if key != "types" && !key.starts_with("types@") {
                        collect(target, out)?;
                    }
                }
            }
            Value::Array(items) if !items.is_empty() => {
                for target in items {
                    collect(target, out)?;
                }
            }
            Value::String(path) => out.push(export_path(path)?),
            _ => return None,
        }
        Some(())
    }
    let mut targets = Vec::new();
    collect(value, &mut targets)?;
    Some(targets)
}

fn collect_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|v| collect_strings(v, out)),
        serde_json::Value::Object(map) => map.values().for_each(|v| collect_strings(v, out)),
        _ => {}
    }
}

fn source_bases(dir: &str, path: &str) -> Vec<String> {
    let rel = path.trim_start_matches("./");
    let rel = [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .find_map(|ext| rel.strip_suffix(ext))
        .unwrap_or(rel);
    let mut out = vec![join(dir, rel)];
    let mut segments: Vec<&str> = rel.split('/').collect();
    while segments.len() > 1 && OUTPUT_SEGMENTS.contains(&segments[0]) {
        segments.remove(0);
        let rest = segments.join("/");
        out.push(join(dir, &format!("src/{rest}")));
        out.push(join(dir, &rest));
    }
    out
}

fn first_segment<'p>(dir: &str, path: &'p str) -> Option<&'p str> {
    let rel = if dir.is_empty() {
        path
    } else {
        path.strip_prefix(dir)?.strip_prefix('/')?
    };
    let (first, rest) = rel.split_once('/')?;
    (!rest.is_empty()).then_some(first)
}

fn is_tooling(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let Some((stem, _)) = name.split_once('.') else {
        return false;
    };
    TOOLS.contains(&stem)
        && (name.matches('.').count() >= 2 || matches!(stem, "gulpfile" | "gruntfile"))
}

fn is_story(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.contains(".stories.") || name.contains(".story.")
}

fn matcher(root: &Path, patterns: &[String], flag: &str) -> Result<ignore::gitignore::Gitignore> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    for p in patterns {
        if let Err(e) = builder.add_line(None, p) {
            bail!("{flag} `{p}` is not a pattern: {e}");
        }
    }
    Ok(builder.build()?)
}

fn matches(m: &ignore::gitignore::Gitignore, path: &str) -> bool {
    m.matched_path_or_any_parents(path, false).is_ignore()
}

pub(super) fn plan(
    root: &Path,
    ws: &Workspace,
    facts: &[Option<FileFacts>],
    lang: Lang,
    scope: &Scope,
    classify: &dyn Fn(&str, &str) -> Target,
    find: &dyn Fn(&str) -> Option<usize>,
) -> Result<Planned> {
    let n = ws.files.len();
    let manifests: Vec<Manifest> = ws
        .packages
        .iter()
        .map(|p| {
            if lang == Lang::Ts {
                manifest(root, &p.dir)
            } else {
                Manifest::default()
            }
        })
        .collect();
    let mut runtime_entries = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for p in &ws.packages {
        if !seen.insert(&p.name) {
            duplicates.insert(&p.name);
        }
    }
    for (pi, p) in ws.packages.iter().enumerate() {
        if duplicates.contains(&p.name) {
            continue;
        }
        for (suffix, targets) in &manifests[pi].runtime {
            let resolve = |target: &String| {
                source_bases(&p.dir, target)
                    .iter()
                    .find_map(|base| find(base))
                    .or_else(|| {
                        (target == "index")
                            .then(|| find(&join(&p.dir, "src/index")))
                            .flatten()
                    })
                    .filter(|&i| ws.files[i].package == pi && ws.files[i].kind != FileKind::Test)
            };
            if let Some(i) = targets.first().and_then(resolve)
                && targets.iter().skip(1).all(|t| resolve(t) == Some(i))
            {
                let spec = format!("{}{suffix}", p.name);
                // The recorder probes workspace sources before Node resolves exports.
                // A disagreement needs review even for a single declared destination.
                if !p.dir.is_empty() {
                    let package = [(p.name.clone(), root.join(&p.src_root))];
                    let hook = crate::gate::workspace_targets(&package, &spec)
                        .into_iter()
                        .flat_map(|path| crate::gate::source_candidates(&path))
                        .find(|path| path.is_file());
                    if hook.is_some_and(|path| path != root.join(&ws.files[i].path)) {
                        continue;
                    }
                }
                runtime_entries.insert(spec, i);
            }
        }
    }
    if scope.everything && scope.exclude.is_empty() {
        return Ok(Planned {
            planned: vec![true; n],
            report: None,
            entries: Vec::new(),
            runtime_entries,
        });
    }
    let candidate = |i: usize| ws.files[i].kind != FileKind::Test;
    let exclude = matcher(root, &scope.exclude, "--exclude")?;
    let include = matcher(root, &scope.include, "--include")?;
    let mut chosen_packages = BTreeSet::new();
    for wanted in &scope.packages {
        let w = wanted.trim_start_matches("./").trim_end_matches('/');
        let found: Vec<usize> = ws
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.name == w || p.dir == w || (w == "." && p.dir.is_empty()))
            .map(|(i, _)| i)
            .collect();
        if found.is_empty() {
            let mut names: Vec<&str> = ws.packages.iter().map(|p| p.name.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            bail!(
                "no package `{wanted}`; the packages here are {}",
                names
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        chosen_packages.extend(found);
    }

    let mut entries: Vec<(Vec<usize>, Vec<String>)> = Vec::with_capacity(ws.packages.len());
    for (pi, p) in ws.packages.iter().enumerate() {
        let m = &manifests[pi];
        let mut found = BTreeSet::new();
        let mut from = BTreeSet::new();
        if lang == Lang::Ts {
            for e in &m.entries {
                if let Some(i) = source_bases(&p.dir, e).iter().find_map(|b| find(b))
                    && ws.files[i].package == pi
                    && candidate(i)
                {
                    found.insert(i);
                    from.insert("package.json".to_string());
                }
            }
            for pattern in &m.patterns {
                let before = pattern.split('*').next().unwrap_or("");
                let dir_part = before
                    .rsplit_once('/')
                    .map_or("", |(d, _)| d)
                    .trim_start_matches('.')
                    .trim_start_matches('/');
                let probe = if dir_part.is_empty() {
                    "x".to_string()
                } else {
                    format!("{dir_part}/x")
                };
                for base in source_bases(&p.dir, &probe) {
                    let prefix = base.strip_suffix("x").unwrap_or(&base).to_string();
                    let hits: Vec<usize> = (0..n)
                        .filter(|&i| {
                            ws.files[i].package == pi
                                && candidate(i)
                                && ws.files[i].path.starts_with(&prefix)
                        })
                        .collect();
                    if !hits.is_empty() {
                        found.extend(hits);
                        from.insert("package.json".to_string());
                        break;
                    }
                }
            }
            if m.found
                && let Target::File(i) = classify(&join(&p.dir, "package.json"), &p.name)
                && ws.files[i].package == pi
                && candidate(i)
            {
                found.insert(i);
                from.insert("tsconfig paths".to_string());
            }
            if found.is_empty() && m.found && !m.declares_entry {
                for base in ["index", "src/index"] {
                    if let Some(i) = find(&join(&p.dir, base))
                        && ws.files[i].package == pi
                        && candidate(i)
                    {
                        found.insert(i);
                        from.insert("index".to_string());
                        break;
                    }
                }
            }
        }
        entries.push((found.into_iter().collect(), from.into_iter().collect()));
    }

    let dynamic: Vec<bool> = (0..ws.packages.len())
        .map(|pi| {
            (0..n).any(|i| {
                ws.files[i].package == pi
                    && facts[i]
                        .as_ref()
                        .is_some_and(|f| f.risks.contains_key(&Risk::DynamicCode))
            })
        })
        .collect();
    let any_published = manifests.iter().any(|m| m.published);
    let explicit = scope.explicit();
    let default_mode = !explicit && !scope.everything;

    let mut reached = vec![false; n];
    if default_mode && lang == Lang::Ts {
        let mut queue: Vec<usize> = Vec::new();
        for (pi, m) in manifests.iter().enumerate() {
            if m.published || !any_published {
                queue.extend(&entries[pi].0);
            }
        }
        let mut seen_packages = BTreeSet::new();
        while let Some(i) = queue.pop() {
            if reached[i] {
                continue;
            }
            reached[i] = true;
            let Some(f) = &facts[i] else { continue };
            for import in &f.imports {
                match classify(&ws.files[i].path, &import.specifier) {
                    Target::File(j) if candidate(j) && !reached[j] => queue.push(j),
                    Target::Workspace(name) => {
                        for (pj, p) in ws.packages.iter().enumerate() {
                            if p.name == name && seen_packages.insert(pj) {
                                queue.extend(&entries[pj].0);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let under_files = |i: usize| {
        let p = &ws.packages[ws.files[i].package];
        manifests[ws.files[i].package].files.iter().any(|prefix| {
            let full = join(&p.dir, prefix);
            ws.files[i].path == full || ws.files[i].path.starts_with(&format!("{full}/"))
        })
    };
    let reach_trusted = |pi: usize| !entries[pi].0.is_empty() && !dynamic[pi];

    let mut planned = vec![false; n];
    let mut why: Vec<Option<(Reason, String)>> = vec![None; n];
    for i in 0..n {
        if !candidate(i) {
            continue;
        }
        let file = &ws.files[i];
        let p = &ws.packages[file.package];
        let verdict: Option<(Reason, String)> = if matches(&exclude, &file.path) {
            Some((Reason::Excluded, String::new()))
        } else if explicit {
            if !chosen_packages.is_empty() && !chosen_packages.contains(&file.package) {
                Some((Reason::OtherPackage, p.name.clone()))
            } else if !scope.include.is_empty() && !matches(&include, &file.path) {
                Some((Reason::NotIncluded, String::new()))
            } else {
                None
            }
        } else if scope.everything {
            None
        } else if lang == Lang::Ts && is_tooling(&file.path) {
            Some((Reason::Tooling, String::new()))
        } else if reached[i] {
            None
        } else if any_published && !manifests[file.package].published {
            Some((Reason::Unpublished, p.name.clone()))
        } else if manifests[file.package].published
            && reach_trusted(file.package)
            && !under_files(i)
        {
            Some((Reason::NotReached, p.name.clone()))
        } else if is_story(&file.path) {
            Some((Reason::Demo, file.path.clone()))
        } else if let Some(first) = first_segment(&p.dir, &file.path)
            && DEMO_DIRS.contains(&first)
        {
            Some((Reason::Demo, format!("{}/", join(&p.dir, first))))
        } else {
            None
        };
        planned[i] = verdict.is_none();
        why[i] = verdict;
    }

    let mut notes = Vec::new();
    let mut mode = if explicit {
        "options"
    } else if scope.everything {
        "everything"
    } else {
        "published"
    };
    let candidates = (0..n).filter(|&i| candidate(i)).count();
    let kept = (0..n).filter(|&i| planned[i]).count();
    if kept == 0 && candidates > 0 {
        let all_excluded =
            (0..n).all(|i| !candidate(i) || matches!(why[i], Some((Reason::Excluded, _))));
        if explicit || scope.everything || all_excluded {
            bail!(
                "nothing to plan: no source file under {} matches {} ({} found)",
                root.display(),
                if explicit {
                    "--package and --include"
                } else {
                    "what --exclude leaves"
                },
                crate::report::count(candidates, "source file")
            );
        }
        mode = "everything";
        notes.push(
            "The published-code default left out every file, so everything is planned.".into(),
        );
        for i in 0..n {
            if candidate(i) && !matches!(why[i], Some((Reason::Excluded, _))) {
                planned[i] = true;
                why[i] = None;
            }
        }
    }

    let mut groups: BTreeMap<(Reason, String), (usize, BTreeSet<String>)> = BTreeMap::new();
    for i in 0..n {
        if let Some((reason, what)) = &why[i] {
            let entry = groups.entry((*reason, what.clone())).or_default();
            entry.0 += 1;
            entry.1.insert(super::unit_id(
                &ws.packages[ws.files[i].package],
                &ws.files[i].path,
            ));
        }
    }
    let left_out = groups
        .into_iter()
        .map(|((reason, what), (files, units))| LeftOut {
            reason,
            what,
            files,
            units: units.len(),
            samples: units.into_iter().take(5).collect(),
        })
        .collect();

    let mut packages = Vec::new();
    let mut planned_entries = Vec::new();
    for (pi, p) in ws.packages.iter().enumerate() {
        if !(0..n).any(|i| planned[i] && ws.files[i].package == pi) {
            continue;
        }
        let own: Vec<usize> = entries[pi]
            .0
            .iter()
            .copied()
            .filter(|&i| planned[i])
            .collect();
        if lang == Lang::Ts && manifests[pi].found {
            let how = if mode != "published" {
                "as asked"
            } else if !manifests[pi].published {
                "reached from a published entry"
            } else if own.is_empty() {
                "whole package: no entry file found"
            } else if dynamic[pi] {
                "whole package: it imports code by computed names"
            } else {
                "from its entries"
            };
            packages.push(PackageScope {
                name: p.name.clone(),
                published: manifests[pi].published,
                entries: own.iter().map(|&i| ws.files[i].path.clone()).collect(),
                entries_from: entries[pi].1.clone(),
                planned: how,
            });
        }
        if !own.is_empty() {
            planned_entries.push((p.name.clone(), own));
        }
    }
    Ok(Planned {
        report: Some(ScopeReport {
            mode,
            planned_files: (0..n).filter(|&i| planned[i]).count(),
            packages,
            left_out,
            notes,
        }),
        planned,
        entries: planned_entries,
        runtime_entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_export_segments_before_source_mapping() {
        for invalid in [
            "././src/a.ts",
            "./src/../a.ts",
            "./src/.%2e/a.ts",
            "./src/%2E/a.ts",
            "./NODE_MODULES/a.ts",
            "./%6eode%5Fmodules/a.ts",
            "./src%2Fa.ts",
            "./src%5ca.ts",
            "./src\\a.ts",
            "./src/%zz.ts",
            "./src/%ff.ts",
            "./src/%00.ts",
            "./src/a.ts?x/%2e%2E/y",
            "./src/a.ts#x\\..\\y",
            "./src/a.ts?x#y/%6Eode_modules",
        ] {
            assert_eq!(export_path(invalid), None, "{invalid}");
        }
        assert_eq!(
            export_path("./src/%61%20b.ts").as_deref(),
            Some("./src/a b.ts")
        );
        assert_eq!(
            export_path("./src/node_modules.ts").as_deref(),
            Some("./src/node_modules.ts")
        );
    }

    #[test]
    fn maps_a_published_path_back_to_its_source() {
        assert_eq!(
            source_bases("packages/x", "./dist/esm/index.js"),
            [
                "packages/x/dist/esm/index.js",
                "packages/x/src/esm/index.js",
                "packages/x/esm/index.js",
                "packages/x/src/index.js",
                "packages/x/index.js",
            ]
        );
        assert_eq!(
            source_bases("", "./types/index.d.ts"),
            ["types/index", "src/index", "index"]
        );
    }

    #[test]
    fn tooling_and_demo_names() {
        assert!(is_tooling("jest.preset.js"));
        assert!(is_tooling("packages/a/webpack.common.js"));
        assert!(is_tooling("Gulpfile.js"));
        assert!(!is_tooling("src/webpack.ts"));
        assert!(!is_tooling("src/jest.ts"));
        assert!(is_story("src/button.stories.ts"));
        assert_eq!(
            first_segment("packages/a", "packages/a/docs/x.ts"),
            Some("docs")
        );
        assert_eq!(
            first_segment("", "src/com/example/demo/A.java"),
            Some("src")
        );
        assert_eq!(first_segment("", "index.ts"), None);
    }

    #[test]
    fn excluding_every_file_is_refused_instead_of_planned_as_everything() {
        use crate::ts::discover::{Package, SourceFile};
        let root = crate::app::temp_dir("scope-excluded").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("package.json"), "{\"name\":\"app\"}\n").unwrap();
        let ws = Workspace {
            packages: vec![Package {
                name: "app".into(),
                dir: String::new(),
                src_root: "src".into(),
                deps: Vec::new(),
                dev_deps: Vec::new(),
                namespaces: Vec::new(),
            }],
            files: vec![SourceFile {
                path: "src/index.ts".into(),
                package: 0,
                kind: FileKind::Source,
            }],
        };
        let facts = vec![None];
        let scope = Scope::for_plan(Vec::new(), Vec::new(), vec!["**".into()], false);
        let classify = |_: &str, _: &str| Target::External("x".into());
        let find = |_: &str| None;
        let result = plan(&root, &ws, &facts, Lang::Ts, &scope, &classify, &find);
        let _ = std::fs::remove_dir_all(&root);
        let err = match result {
            Ok(_) => panic!("a plan with every file excluded must be refused"),
            Err(err) => err,
        };
        let message = format!("{err:#}");
        assert!(message.contains("nothing to plan"), "{message}");
        assert!(message.contains("what --exclude leaves"), "{message}");
    }
}
