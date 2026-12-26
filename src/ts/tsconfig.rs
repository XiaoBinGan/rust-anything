//! `compilerOptions.paths` from the nearest TypeScript or JavaScript project config.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

type SeenDirs = HashSet<PathBuf>;

/// Directory redirects do not advance the file-config depth, so they get their own bound.
const MAX_DIRECTORY_DEPTH: usize = 32;

/// Alias patterns, with targets as root-relative paths (`*` kept where the pattern had one).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathAliases {
    pub entries: Vec<(String, Vec<String>)>,
}

impl PathAliases {
    /// Walk up from the root-relative directory, checking TypeScript before JavaScript at each level.
    /// A tsconfig stops the search even with no aliases. A jsconfig stops it when at least one alias
    /// has a target.
    pub fn nearest(root: &Path, dir: &str) -> Self {
        let mut current = dir.trim_end_matches('/').to_string();
        loop {
            for file in ["tsconfig.json", "jsconfig.json"] {
                let candidate = if current.is_empty() {
                    file.to_string()
                } else {
                    format!("{current}/{file}")
                };
                if root.join(&candidate).is_file() {
                    let aliases = load(root, &candidate, 0)
                        .map(|c| c.into_aliases(root))
                        .unwrap_or_default();
                    if file == "tsconfig.json"
                        || aliases
                            .entries
                            .iter()
                            .any(|(_, targets)| !targets.is_empty())
                    {
                        return aliases;
                    }
                }
            }
            if current.is_empty() {
                return Self::default();
            }
            current = current
                .rsplit_once('/')
                .map_or(String::new(), |(parent, _)| parent.to_string());
        }
    }

    /// Root-relative base paths an import specifier may point at, in tsconfig order.
    pub fn candidates(&self, specifier: &str) -> Vec<String> {
        let mut best: Option<(usize, &Vec<String>, String)> = None;
        for (pattern, targets) in &self.entries {
            let matched = match pattern.split_once('*') {
                Some((prefix, suffix)) => specifier
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_suffix(suffix))
                    .map(|star| (prefix.len(), star.to_string())),
                None => (pattern == specifier).then(|| (usize::MAX, String::new())),
            };
            // TS picks the pattern with the longest prefix.
            if let Some((weight, star)) = matched
                && best.as_ref().is_none_or(|(w, _, _)| weight > *w)
            {
                best = Some((weight, targets, star));
            }
        }
        best.map(|(_, targets, star)| targets.iter().map(|t| t.replacen('*', &star, 1)).collect())
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct Config {
    base_url: Option<String>,
    paths: Option<Paths>,
}

struct Paths {
    dir: String,
    entries: Vec<(String, Vec<String>)>,
}

impl Config {
    fn overlay(&mut self, later: Self) {
        self.base_url = later.base_url.or(self.base_url.take());
        self.paths = later.paths.or(self.paths.take());
    }

    fn into_aliases(self, root: &Path) -> PathAliases {
        let Some(Paths { dir, mut entries }) = self.paths else {
            return PathAliases::default();
        };
        let base = self.base_url.unwrap_or(dir);
        for (_, targets) in &mut entries {
            targets.retain_mut(|target| {
                let Some(path) = project_target(root, &base, target) else {
                    return false;
                };
                *target = path;
                true
            });
        }
        PathAliases { entries }
    }
}

fn load(root: &Path, rel: &str, depth: usize) -> Option<Config> {
    let mut visited = std::collections::HashSet::new();
    let mut active = std::collections::HashSet::new();
    load_inner(root, rel, depth, &mut visited, &mut active)
}

fn load_inner(
    root: &Path,
    rel: &str,
    depth: usize,
    visited: &mut std::collections::HashSet<String>,
    active: &mut std::collections::HashSet<String>,
) -> Option<Config> {
    if depth > 8 || visited.len() >= 64 || !active.insert(rel.to_string()) {
        return None;
    }
    visited.insert(rel.to_string());
    let result = (|| {
        let candidate = root.join(rel);
        let root_canon = root.canonicalize().ok()?;
        let cand_canon = candidate.canonicalize().ok()?;
        if !cand_canon.starts_with(&root_canon) {
            return None;
        }
        let text = std::fs::read_to_string(&cand_canon).ok()?;
        let json: Value = json5::from_str(&text).ok()?;
        let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
        let extends: Vec<&str> = match &json["extends"] {
            Value::String(s) => vec![s.as_str()],
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let mut config = Config::default();
        for parent in extends {
            let target = if parent.starts_with('.') {
                let mut seen = SeenDirs::new();
                resolve_config_file(root, dir, parent, &mut seen, 0)
            } else {
                resolve_package_config(root, dir, parent)
            };
            if let Some(parent) =
                target.and_then(|target| load_inner(root, &target, depth + 1, visited, active))
            {
                config.overlay(parent);
            }
        }
        let options = &json["compilerOptions"];
        let paths = options["paths"].as_object().map(|paths| {
            let entries = paths
                .iter()
                .map(|(pattern, targets)| {
                    let targets = targets
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    (pattern.clone(), targets)
                })
                .collect();
            Paths {
                dir: dir.to_string(),
                entries,
            }
        });
        config.overlay(Config {
            base_url: options["baseUrl"]
                .as_str()
                .and_then(|base| join_checked(dir, base)),
            paths,
        });
        Some(config)
    })();
    active.remove(rel);
    result
}

/// Resolve a relative config path, including TypeScript's `.json`/`.jsonc` extensions.
fn resolve_config_file(
    root: &Path,
    dir: &str,
    path: &str,
    seen: &mut SeenDirs,
    directory_depth: usize,
) -> Option<String> {
    let candidate = join_checked(dir, path)?;
    let mut candidates = vec![candidate.clone()];
    if !path.ends_with(".json") && !path.ends_with(".jsonc") {
        candidates.push(format!("{candidate}.json"));
        candidates.push(format!("{candidate}.jsonc"));
    }
    for candidate in candidates {
        if is_project_file(root, &candidate) {
            return Some(candidate);
        }
    }
    resolve_config_directory(root, &candidate, seen, directory_depth + 1)
}

/// Resolve a package-style `extends` value using `node_modules` lookup from the
/// config's directory towards the project root.
fn resolve_package_config(root: &Path, dir: &str, specifier: &str) -> Option<String> {
    if specifier.is_empty() || specifier.starts_with('/') || specifier.contains('\\') {
        return None;
    }
    let parts: Vec<&str> = specifier.split('/').collect();
    let package_len = if parts.first()?.starts_with('@') {
        2
    } else {
        1
    };
    if parts.len() < package_len || parts[..package_len].iter().any(|part| part.is_empty()) {
        return None;
    }
    let package = parts[..package_len].join("/");
    let subpath = parts[package_len..].join("/");
    if parts.iter().any(|part| *part == "." || *part == "..") {
        return None;
    }

    let mut seen = SeenDirs::new();
    let mut search_dir = dir.to_string();
    loop {
        let package_dir = join_checked(&search_dir, &format!("node_modules/{package}"))?;
        if is_project_directory(root, &package_dir) {
            if subpath.is_empty() {
                if let Some(config) = package_tsconfig(root, &package_dir, &mut seen, 0) {
                    return Some(config);
                }
            } else if let Some(config) =
                resolve_config_file(root, &package_dir, &subpath, &mut seen, 0)
            {
                return Some(config);
            }
        }
        if search_dir.is_empty() {
            break;
        }
        search_dir = search_dir
            .rsplit_once('/')
            .map_or(String::new(), |(parent, _)| parent.to_string());
    }
    None
}

/// Resolve a package directory through its `package.json` `tsconfig` field,
/// then fall back to the conventional `tsconfig.json` entry point.
fn package_tsconfig(
    root: &Path,
    package_dir: &str,
    seen: &mut SeenDirs,
    directory_depth: usize,
) -> Option<String> {
    let key = root.join(package_dir).canonicalize().ok()?;
    if !seen.insert(key.clone()) {
        return None;
    }
    let package_json_rel = format!("{package_dir}/package.json");
    let resolved = if is_project_file(root, &package_json_rel)
        && let Ok(text) = std::fs::read_to_string(root.join(&package_json_rel))
        && let Ok(json) = serde_json::from_str::<Value>(crate::lang::without_bom(&text))
        && let Some(config) = json["tsconfig"].as_str()
        && let Some(path) = resolve_config_file(root, package_dir, config, seen, directory_depth)
    {
        Some(path)
    } else {
        resolve_config_file(root, package_dir, "tsconfig.json", seen, directory_depth)
    };
    seen.remove(&key);
    resolved
}

/// If a config path names a directory, resolve its package entry point or tsconfig file.
fn resolve_config_directory(
    root: &Path,
    dir: &str,
    seen: &mut SeenDirs,
    directory_depth: usize,
) -> Option<String> {
    if directory_depth > MAX_DIRECTORY_DEPTH || !is_project_directory(root, dir) {
        return None;
    }
    package_tsconfig(root, dir, seen, directory_depth)
}

fn is_project_directory(root: &Path, rel: &str) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    root.join(rel)
        .canonicalize()
        .is_ok_and(|path| path.starts_with(&root) && path.is_dir())
}

fn is_project_file(root: &Path, rel: &str) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    root.join(rel)
        .canonicalize()
        .is_ok_and(|path| path.starts_with(&root) && path.is_file())
}

/// `dir/rel`, with `.` and `..` collapsed; returns `None` if `..` escapes above root.
fn join_checked(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    for part in rel.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Absolute targets can contain wildcards. Strip the project prefix before
/// normalizing, without probing external files or expanding patterns.
fn project_target(root: &Path, base: &str, target: &str) -> Option<String> {
    let path = Path::new(target);
    if !path.is_absolute() {
        return join_checked(base, target);
    }
    let absolute = std::path::absolute(root).ok()?;
    let rel = path
        .strip_prefix(absolute)
        .ok()
        .or_else(|| path.strip_prefix(root.canonicalize().ok()?).ok())?;
    join_checked("", rel.to_str()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_targets_in_jsonc_parent_stay_inside_project() {
        let root = crate::app::temp_dir("absolute-tsconfig").unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"extends":"./parent.jsonc"}"#,
        )
        .unwrap();
        let config = serde_json::json!({"compilerOptions":{"baseUrl":"web","paths":{"@/*":[root.join("src/*"),root.join("../external/*")],"local":["./test"]}}});
        std::fs::write(root.join("parent.jsonc"), format!("// inherited\n{config}")).unwrap();
        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(aliases.candidates("@/helper"), ["src/helper"]);
        assert_eq!(aliases.candidates("local"), ["web/test"]);
    }

    #[test]
    fn a_package_manifest_saved_with_a_byte_order_mark_still_names_its_tsconfig() {
        let root = crate::app::temp_dir("package-tsconfig-bom").unwrap();
        std::fs::create_dir_all(root.join("node_modules/shared-config/config")).unwrap();
        std::fs::write(root.join("tsconfig.json"), r#"{"extends":"shared-config"}"#).unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/package.json"),
            "\u{feff}{\"name\":\"shared-config\",\"tsconfig\":\"config/base.json\"}",
        )
        .unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/config/base.json"),
            r#"{"compilerOptions":{"paths":{"@shared/*":["src/*"]}}}"#,
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            aliases.candidates("@shared/date"),
            ["node_modules/shared-config/config/src/date"]
        );
    }

    #[test]
    fn reads_the_nearest_jsconfig_when_tsconfig_is_absent() {
        let root = std::env::temp_dir().join(format!("ra-jsconfig-aliases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("web/src")).unwrap();
        std::fs::write(
            root.join("web/jsconfig.json"),
            r#"{"compilerOptions": {"paths": {"@/*": ["src/*"]}}}"#,
        )
        .unwrap();
        let js_aliases = PathAliases::nearest(&root, "web/src");

        std::fs::write(
            root.join("web/tsconfig.json"),
            r#"{"compilerOptions": {"paths": {"@/*": ["generated/*"]}}}"#,
        )
        .unwrap();
        let ts_aliases = PathAliases::nearest(&root, "web/src");
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(js_aliases.candidates("@/math"), ["web/src/math"]);
        assert_eq!(ts_aliases.candidates("@/math"), ["web/generated/math"]);
    }

    #[test]
    fn unusable_jsconfig_does_not_hide_an_ancestor_tsconfig() {
        let root =
            std::env::temp_dir().join(format!("ra-jsconfig-ancestor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("web/src")).unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions": {"paths": {"@/*": ["shared/*"]}}}"#,
        )
        .unwrap();
        let nested = root.join("web/jsconfig.json");
        std::fs::write(&nested, "{").unwrap();
        let malformed = PathAliases::nearest(&root, "web/src");
        std::fs::write(&nested, r#"{"compilerOptions": {"paths": {"@/*": []}}}"#).unwrap();
        let empty = PathAliases::nearest(&root, "web/src");
        std::fs::write(
            &nested,
            r#"{"compilerOptions": {"paths": {"@/*": ["src/*"]}}}"#,
        )
        .unwrap();
        std::fs::write(root.join("web/tsconfig.json"), "{}").unwrap();
        let authoritative = PathAliases::nearest(&root, "web/src");
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(malformed.candidates("@/math"), ["shared/math"]);
        assert_eq!(empty.candidates("@/math"), ["shared/math"]);
        assert!(authoritative.candidates("@/math").is_empty());
    }

    #[test]
    fn resolves_scoped_package_extends_from_node_modules() {
        let root = crate::app::temp_dir("package-tsconfig").unwrap();
        std::fs::create_dir_all(root.join("node_modules/@tsconfig/node20")).unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"extends":"@tsconfig/node20/tsconfig.json","compilerOptions":{"paths":{"@app/*":["app/*"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("node_modules/@tsconfig/node20/tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@shared/*":["shared/*"]}}}"#,
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert!(aliases.candidates("@shared/date").is_empty());
        assert_eq!(
            aliases.candidates("@app/main"),
            ["node_modules/@tsconfig/node20/app/main"]
        );
    }

    #[test]
    fn resolves_dotted_extensionless_config_names() {
        let root = crate::app::temp_dir("dotted-tsconfig").unwrap();
        std::fs::create_dir_all(root.join("configs")).unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "extends": "./configs/tsconfig.base" }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("configs/tsconfig.base.json"),
            r#"{ "compilerOptions": { "paths": { "@shared/*": ["src/*"] } } }"#,
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(aliases.candidates("@shared/date"), ["configs/src/date"]);
    }

    #[cfg(unix)]
    #[test]
    fn package_json_symlinks_cannot_escape_project_root() {
        let root = crate::app::temp_dir("package-tsconfig-symlink").unwrap();
        let outside = crate::app::temp_dir("outside-package-tsconfig").unwrap();
        std::fs::create_dir_all(root.join("node_modules/shared-config")).unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "extends": "shared-config" }"#,
        )
        .unwrap();
        std::fs::write(
            outside.join("package.json"),
            r#"{ "tsconfig": "outside.json" }"#,
        )
        .unwrap();
        std::fs::write(
            outside.join("outside.json"),
            r#"{ "compilerOptions": { "paths": { "@outside/*": ["src/*"] } } }"#,
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.join("package.json"),
            root.join("node_modules/shared-config/package.json"),
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
        assert!(aliases.candidates("@outside/date").is_empty());
    }

    #[test]
    fn resolves_package_root_using_package_json_tsconfig_field() {
        let root = crate::app::temp_dir("package-tsconfig-field").unwrap();
        std::fs::create_dir_all(root.join("node_modules/shared-config/config")).unwrap();
        std::fs::write(root.join("tsconfig.json"), r#"{"extends":"shared-config"}"#).unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/package.json"),
            r#"{"name":"shared-config","tsconfig":"config/base.json"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/config/base.json"),
            r#"{"compilerOptions":{"paths":{"@shared/*":["src/*"]}}}"#,
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            aliases.candidates("@shared/date"),
            ["node_modules/shared-config/config/src/date"]
        );
    }

    #[test]
    fn resolves_package_extends_from_ancestor_node_modules() {
        let root = crate::app::temp_dir("nested-package-tsconfig").unwrap();
        std::fs::create_dir_all(root.join("apps/web/src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/shared-config")).unwrap();
        std::fs::write(
            root.join("apps/web/tsconfig.json"),
            r#"{"extends":"shared-config"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"@shared/*":["src/*"]}}}"#,
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "apps/web/src");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            aliases.candidates("@shared/date"),
            ["node_modules/shared-config/src/date"]
        );
    }

    #[test]
    fn package_extends_cannot_escape_project_root() {
        let root = crate::app::temp_dir("package-tsconfig-boundary").unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"extends":"../../outside-config"}"#,
        )
        .unwrap();
        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert!(aliases.entries.is_empty());
    }

    #[test]
    fn a_package_manifest_whose_tsconfig_names_its_own_directory_falls_back() {
        let root = crate::app::temp_dir("package-tsconfig-self").unwrap();
        std::fs::create_dir_all(root.join("node_modules/shared-config")).unwrap();
        std::fs::write(root.join("tsconfig.json"), r#"{"extends":"shared-config"}"#).unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/package.json"),
            "\u{feff}{\"name\":\"shared-config\",\"tsconfig\":\".\"}",
        )
        .unwrap();
        std::fs::write(
            root.join("node_modules/shared-config/tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"@fallback/*":["src/*"]}}}"#,
        )
        .unwrap();

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            aliases.candidates("@fallback/date"),
            ["node_modules/shared-config/src/date"]
        );
    }

    #[test]
    fn a_long_chain_of_package_directory_redirects_stops_at_the_traversal_limit() {
        let root = crate::app::temp_dir("package-tsconfig-chain").unwrap();
        const CHAIN_LEN: usize = 64;
        const LAST_WITHIN_LIMIT: usize = 31;
        std::fs::write(root.join("tsconfig.json"), r#"{"extends":"./d0"}"#).unwrap();
        for index in 0..CHAIN_LEN {
            let dir = root.join(format!("d{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("package.json"),
                format!(r#"{{"name":"d{index}","tsconfig":"../d{}"}}"#, index + 1),
            )
            .unwrap();
        }
        for dir in [LAST_WITHIN_LIMIT, CHAIN_LEN - 1] {
            std::fs::write(
                root.join(format!("d{dir}/tsconfig.json")),
                r#"{"compilerOptions":{"paths":{"@fallback/*":["src/*"]}}}"#,
            )
            .unwrap();
        }

        let aliases = PathAliases::nearest(&root, "");
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            aliases.candidates("@fallback/date"),
            [format!("d{LAST_WITHIN_LIMIT}/src/date")]
        );
    }

    #[test]
    fn matches_like_typescript() {
        let aliases = PathAliases {
            entries: vec![
                ("~/*".into(), vec!["src/*".into()]),
                (
                    "@lib/*".into(),
                    vec!["packages/lib/src/*".into(), "vendor/lib/*".into()],
                ),
                ("@lib/special".into(), vec!["src/special.ts".into()]),
            ],
        };
        assert_eq!(aliases.candidates("~/util/strings"), ["src/util/strings"]);
        assert_eq!(
            aliases.candidates("@lib/a"),
            ["packages/lib/src/a", "vendor/lib/a"]
        );
        assert_eq!(aliases.candidates("@lib/special"), ["src/special.ts"]);
        assert!(aliases.candidates("lodash").is_empty());
    }
}
