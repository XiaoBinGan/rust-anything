//! PowerShell: script modules (`.psm1`) and scripts (`.ps1`), their `Import-Module`, `using
//! module` and dot-sourced imports, risks, and the functions a module exports with their
//! `param()` types mapped into the TS-like type dialect.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use tree_sitter::Node;

use super::syntax::{self, named_children, text};
use crate::risks::{Risk, regex_needs_fancy};
use crate::ts::deps::CrateMatch;
use crate::ts::discover::{FileKind, Package, SourceFile, Workspace};
use crate::ts::exports::{ExportedFn, Param};
use crate::ts::scan::{FileFacts, Import};

fn language() -> tree_sitter::Language {
    tree_sitter_powershell::LANGUAGE.into()
}

/// Parses PowerShell after repairing one shape the grammar rejects but PowerShell accepts: a
/// function's `param(...)` block followed on the same line by its body,
/// `function f { param($x) 1 }`. The grammar wants a statement terminator after the block; a
/// `;` in place of the whitespace after it is one, and keeps every byte offset and line number
/// of the source the tree is read against.
fn parse(source: &str) -> Option<tree_sitter::Tree> {
    let tree = syntax::parse(&language(), source)?;
    if !tree.root_node().has_error() {
        return Some(tree);
    }
    let mut fixed = source.as_bytes().to_vec();
    let mut changed = false;
    syntax::walk(tree.root_node(), |node| {
        if node.kind() != "param_block" {
            return;
        }
        let end = node.end_byte();
        if !matches!(fixed.get(end), Some(b' ' | b'\t')) {
            return;
        }
        let next = source[end..]
            .trim_start_matches([' ', '\t'])
            .as_bytes()
            .first()
            .copied();
        if next.is_none_or(|b| matches!(b, b'\n' | b'\r' | b';' | b'}' | b'#')) {
            return;
        }
        fixed[end] = b';';
        changed = true;
    });
    if !changed {
        return Some(tree);
    }
    let fixed = std::str::from_utf8(&fixed).ok()?;
    syntax::parse(&language(), fixed)
}

pub(crate) const SKIP_DIRS: &[&str] = &["node_modules", "target", "bin", "obj", "out", "Output"];

/// Windows PowerShell ISE saves UTF-16 with a BOM. A lossy decode is unsafe
/// for generated bindings and especially for editing the original in place.
pub(crate) fn decode_source(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>> {
    let (encoding, skip) = encoding_rs::Encoding::for_bom(bytes).unwrap_or((encoding_rs::UTF_8, 0));
    encoding
        .decode_without_bom_handling_and_without_replacement(&bytes[skip..])
        .ok_or_else(|| anyhow::anyhow!("invalid {} PowerShell source", encoding.name()))
}

/// Preserve the original BOM and byte order, including UTF-8 with or without a BOM.
pub(crate) fn encode_source(original: &[u8], text: &str) -> Vec<u8> {
    let (encoding, skip) =
        encoding_rs::Encoding::for_bom(original).unwrap_or((encoding_rs::UTF_8, 0));
    let mut out = original[..skip].to_vec();
    if encoding == encoding_rs::UTF_8 {
        out.extend_from_slice(text.as_bytes());
    } else if encoding == encoding_rs::UTF_16LE {
        out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    } else {
        out.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    }
    out
}

// ---- discovery -------------------------------------------------------------------------------

/// PowerShell doubles a delimiter to embed it. Only double quotes
/// interpret the backtick escape. Preserve typographic apostrophes.
fn module_name(content: &str, single: bool) -> String {
    let delimiter = |c| {
        if single {
            matches!(c, '\'' | '‘' | '’' | '‚' | '‛')
        } else {
            matches!(c, '"' | '“' | '”' | '„')
        }
    };
    let mut result = String::new();
    let mut chars = content.chars().peekable();
    while let Some(c) = chars.next() {
        if delimiter(c) && chars.peek().copied().is_some_and(delimiter) {
            chars.next();
        }
        if !single
            && c == '`'
            && let Some(next) = chars.next()
        {
            result.push(match next {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '0' => '\0',
                'a' => '\x07',
                'b' => '\x08',
                'e' => '\x1b',
                'f' => '\x0c',
                'v' => '\x0b',
                other => other,
            });
        } else {
            result.push(c);
        }
    }
    result
}

/// Read only the manifest's RequiredModules entry. Using the parser keeps comments,
/// here-strings, and even a sample assignment in Description out of the result.
fn required_modules(source: &str) -> Vec<String> {
    manifest_values(source, "RequiredModules").unwrap_or_default()
}

fn manifest_values(source: &str, key: &str) -> Option<Vec<String>> {
    // The grammar expects ASCII delimiters and LF/CRLF. PowerShell also accepts
    // typographic quotation marks and old manifests with CR-only line endings.
    let mut original = super::without_bom(source)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if !original.contains("@{") {
        original = format!("@{{\n{original}\n}}");
    }
    // Parse ASCII delimiters, then read names from the original spans. A
    // typographic apostrophe inside a double-quoted name is part of its value.
    let mut replacements = Vec::new();
    let mut source = String::with_capacity(original.len());
    for ch in original.chars() {
        let normalized = match ch {
            '‘' | '’' | '‚' | '‛' => '\'',
            '“' | '”' | '„' => '"',
            _ => ch,
        };
        if ch != normalized {
            replacements.push(source.len());
        }
        source.push(normalized);
    }
    // Each quote above takes three UTF-8 bytes in the original.
    let original_offset = |byte: usize| byte + 2 * replacements.partition_point(|&at| at < byte);
    let tree = syntax::parse(&language(), &source)?;
    let mut body = None;
    syntax::walk(tree.root_node(), |n| {
        if body.is_none() && n.kind() == "hash_literal_body" {
            body = Some(n);
        }
    });
    let key_is = |entry: Node, key: &str| {
        entry.kind() == "hash_entry"
            && named_children(entry).into_iter().any(|n| {
                n.kind() == "key_expression"
                    && text(n, &source)
                        .trim()
                        .trim_matches(['\'', '"'])
                        .eq_ignore_ascii_case(key)
            })
    };
    let required = body.and_then(|b| named_children(b).into_iter().find(|&e| key_is(e, key)))?;
    if key != "RequiredModules" && required.has_error() {
        return None;
    }
    // An entry can be a quoted name or a module specification. In the latter
    // case only ModuleName is a dependency, never a version or a GUID.
    let mut names = Vec::new();
    let mut stack = vec![required];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "variable" | "script_block_expression" if key != "RequiredModules" => return None,
            "key_expression" | "comment" => continue,
            "hash_entry" if n != required && !key_is(n, "ModuleName") => continue,
            "string_literal" => {
                let literal = text(n, &source);
                if let Some(body) = literal
                    .strip_prefix("@'\n")
                    .and_then(|b| b.strip_suffix("\n'@"))
                {
                    if !body.is_empty() {
                        names.push(
                            original[original_offset(n.start_byte() + 3)
                                ..original_offset(n.end_byte() - 3)]
                                .to_string(),
                        );
                    }
                    continue;
                }
                let name = if literal.len() >= 2
                    && literal.starts_with(['\'', '"'])
                    && literal.ends_with(['\'', '"'])
                {
                    &original
                        [original_offset(n.start_byte() + 1)..original_offset(n.end_byte() - 1)]
                } else {
                    literal
                };
                if !name.is_empty() {
                    names.push(module_name(name, literal.starts_with('\'')));
                }
            }
            _ => stack.extend(named_children(n).into_iter().rev()),
        }
    }
    let mut unique = Vec::with_capacity(names.len());
    for name in names {
        if !unique
            .iter()
            .any(|seen: &String| seen.eq_ignore_ascii_case(&name))
        {
            unique.push(name);
        }
    }
    Some(unique)
}

pub(super) fn filter_manifest(root: &Path, path: &str, functions: &mut Vec<ExportedFn>) {
    let file = Path::new(path);
    if !file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("psm1"))
    {
        return;
    }
    let Ok(manifest) = root.join(file).with_extension("psd1").canonicalize() else {
        return;
    };
    if !root.canonicalize().is_ok_and(|r| manifest.starts_with(r)) || !manifest.is_file() {
        return;
    }
    let Ok(bytes) = std::fs::read(manifest) else {
        return;
    };
    let Ok(source) = decode_source(&bytes) else {
        return;
    };
    if let Some(modules) = manifest_values(&source, "RootModule")
        && !modules.iter().any(|m| {
            let mut trimmed = m.as_str();
            while let Some(rest) = trimmed
                .strip_prefix("./")
                .or_else(|| trimmed.strip_prefix(".\\"))
            {
                trimmed = rest;
            }
            file.file_name()
                .is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(trimmed))
                || file
                    .file_stem()
                    .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(trimmed))
        })
    {
        return;
    }
    if let Some(patterns) = manifest_values(&source, "FunctionsToExport") {
        functions.retain(|f| patterns.iter().any(|p| wildcard(p, &f.name)));
    }
}

fn is_test(rel: &str, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".tests.ps1")
        || lower.ends_with(".test.ps1")
        || rel
            .split('/')
            .any(|p| matches!(p.to_ascii_lowercase().as_str(), "test" | "tests"))
}

pub fn discover(root: &Path) -> Result<Workspace> {
    let mut packages: Vec<Package> = Vec::new();
    let mut files = Vec::new();
    use crate::walk::Entries;
    let walker = crate::walk::filtered(root, |e| {
        !(e.file_type().is_some_and(|t| t.is_dir())
            && SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
    })
    .hidden(true)
    .require_git(false)
    .entries();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        let dir = rel
            .rsplit_once('/')
            .map_or(String::new(), |(d, _)| d.to_string());
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".psd1") {
            let text = std::fs::read(entry.path())
                .ok()
                .and_then(|bytes| decode_source(&bytes).ok().map(std::borrow::Cow::into_owned))
                .unwrap_or_default();
            if !text.to_ascii_lowercase().contains("moduleversion") {
                continue;
            }
            let deps = required_modules(&text);
            let module = name[..name.len() - ".psd1".len()].to_string();
            match packages.iter_mut().find(|p| p.dir == dir) {
                Some(p) => {
                    for dep in deps {
                        if !p.deps.iter().any(|seen| seen.eq_ignore_ascii_case(&dep)) {
                            p.deps.push(dep);
                        }
                    }
                    p.name = module;
                }
                None => packages.push(Package {
                    name: module,
                    src_root: dir.clone(),
                    dir,
                    deps,
                    dev_deps: Vec::new(),
                    namespaces: Vec::new(),
                }),
            }
        } else if lower.ends_with(".ps1") || lower.ends_with(".psm1") {
            let kind = if is_test(&rel, &name) {
                FileKind::Test
            } else {
                FileKind::Source
            };
            files.push((rel, kind));
        }
    }
    if !packages.iter().any(|p| p.dir.is_empty()) {
        packages.push(Package {
            name: root
                .file_name()
                .map_or_else(|| "root".into(), |n| n.to_string_lossy().into_owned()),
            dir: String::new(),
            src_root: String::new(),
            deps: Vec::new(),
            dev_deps: Vec::new(),
            namespaces: Vec::new(),
        });
    }
    packages.sort_by(|a, b| a.dir.cmp(&b.dir));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let files = files
        .into_iter()
        .map(|(path, kind)| {
            let package = packages
                .iter()
                .enumerate()
                .filter(|(_, p)| p.dir.is_empty() || path.starts_with(&format!("{}/", p.dir)))
                .max_by_key(|(_, p)| p.dir.len())
                .map_or(0, |(i, _)| i);
            SourceFile {
                path,
                package,
                kind,
            }
        })
        .collect();
    Ok(Workspace { packages, files })
}

fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() {
        rest.to_string()
    } else {
        format!("{dir}/{rest}")
    }
}

// ---- risks and imports -----------------------------------------------------------------------

/// The command a `command` node runs, lower-cased (`import-module`), or `None` for `& $x` and
/// `. path`.
fn command_name(node: Node, source: &str) -> Option<String> {
    let name = node.child_by_field_name("command_name")?;
    (name.kind() == "command_name").then(|| text(name, source).to_ascii_lowercase())
}

/// The arguments of a command that are not `-Parameter` names, in order.
fn command_words<'s>(node: Node, source: &'s str) -> Vec<&'s str> {
    let Some(elements) = node.child_by_field_name("command_elements") else {
        return Vec::new();
    };
    let mut words = Vec::new();
    let mut named = false;
    for child in named_children(elements) {
        match child.kind() {
            "command_parameter" => named = text(child, source).eq_ignore_ascii_case("-Name"),
            "command_argument_sep" | "redirection" => {}
            "generic_token" | "string_literal" | "array_literal_expression" => {
                if named {
                    words.clear();
                }
                words.push(text(child, source).trim().trim_matches(['\'', '"']));
                if named {
                    break;
                }
            }
            _ => {}
        }
    }
    words
}

/// A path as written after `.` or `Import-Module`, relative to the file: `$PSScriptRoot/x.ps1`
/// and `.\x.ps1` become `./x.ps1`.
fn local_path(spec: &str) -> Option<String> {
    let spec = spec.trim().trim_matches(['\'', '"']).replace('\\', "/");
    let rest = ["$PSScriptRoot/", "${PSScriptRoot}/", "./"]
        .iter()
        .find_map(|p| {
            spec.get(..p.len())
                .filter(|head| head.eq_ignore_ascii_case(p))
                .map(|_| &spec[p.len()..])
        })
        .map(str::to_string)
        .or_else(|| spec.starts_with("../").then(|| spec.clone()))?;
    if rest.contains('$') || rest.contains('(') {
        return None;
    }
    Some(if rest.starts_with("../") {
        rest
    } else {
        format!("./{rest}")
    })
}

const COMPARISONS: &[&str] = &[
    "-eq",
    "-ne",
    "-gt",
    "-ge",
    "-lt",
    "-le",
    "-like",
    "-notlike",
    "-match",
    "-notmatch",
    "-contains",
    "-notcontains",
    "-in",
    "-notin",
    "-replace",
    "-split",
];

/// Whether a statement of a function body sends a value to the pipeline without `return`,
/// `Write-Output` or an assignment: PowerShell's implicit output.
fn implicit_output(node: Node, source: &str) -> bool {
    if node.kind() != "pipeline" {
        return false;
    }
    let mut assigns = false;
    let mut silent = false;
    syntax::walk(node, |n| match n.kind() {
        "assignment_expression" => assigns = true,
        "command" => {
            if let Some(name) = command_name(n, source)
                && (name.starts_with("write-host")
                    || name.starts_with("out-null")
                    || name.starts_with("set-")
                    || name.starts_with("remove-")
                    || name.starts_with("add-")
                    || name == "throw")
            {
                silent = true;
            }
        }
        _ => {}
    });
    !assigns && !silent && !text(node, source).trim_start().starts_with("[void]")
}

pub fn scan(source: &str) -> FileFacts {
    let mut facts = FileFacts {
        loc: syntax::loc(source, crate::lang::Lang::Powershell),
        ..FileFacts::default()
    };
    let Some(tree) = parse(source) else {
        return facts;
    };
    let root = tree.root_node();
    facts.parse_errors = usize::from(root.has_error());
    let add = |facts: &mut FileFacts, risk: Risk, node: Node| {
        facts
            .risks
            .entry(risk)
            .or_default()
            .push(syntax::line(node))
    };
    syntax::walk(root, |node| match node.kind() {
        "command" => {
            let invoked = node
                .child(0)
                .filter(|c| c.kind() == "command_invokation_operator")
                .map(|c| text(c, source).trim().to_string());
            if invoked.as_deref() == Some(".") {
                let target = node
                    .child_by_field_name("command_name")
                    .map_or("", |n| text(n, source));
                match local_path(target) {
                    Some(spec) => facts.imports.push(Import {
                        specifier: spec,
                        type_only: false,
                        dynamic: false,
                    }),
                    None => add(&mut facts, Risk::DynamicCode, node),
                }
                return;
            }
            if invoked.as_deref() == Some("&") {
                add(&mut facts, Risk::Callbacks, node);
                return;
            }
            let Some(name) = command_name(node, source) else {
                return;
            };
            if name == "export-modulemember"
                && node
                    .child_by_field_name("command_elements")
                    .is_some_and(|elements| function_list_details(text(elements, source)).1)
            {
                add(&mut facts, Risk::DynamicCode, node);
            }
            match name.as_str() {
                "import-module" | "ipmo" | "using" => {
                    let words = command_words(node, source);
                    let spec = if name == "using" {
                        match words.as_slice() {
                            [kind, spec, ..] if kind.eq_ignore_ascii_case("module") => Some(*spec),
                            _ => None,
                        }
                    } else {
                        words.first().copied()
                    };
                    if let Some(spec) = spec {
                        if spec.contains('$') && local_path(spec).is_none() {
                            add(&mut facts, Risk::DynamicCode, node);
                        } else {
                            facts.imports.push(Import {
                                specifier: local_path(spec).unwrap_or_else(|| spec.to_string()),
                                type_only: false,
                                dynamic: false,
                            });
                        }
                    }
                }
                "invoke-expression" | "iex" | "invoke-command" | "start-job" | "add-type" => {
                    add(&mut facts, Risk::DynamicCode, node)
                }
                "foreach-object" | "%" | "where-object" | "?" => {
                    facts.loops += 1;
                    add(&mut facts, Risk::Callbacks, node);
                }
                "sort-object" | "sort" | "group-object" | "group" => {
                    add(&mut facts, Risk::OrderedCollections, node)
                }
                "write-output" | "echo" => add(&mut facts, Risk::PipelineOutput, node),
                "get-date" | "get-random" | "new-guid" => {
                    add(&mut facts, Risk::ClockAndRandom, node)
                }
                "convertto-json" | "convertfrom-json" => add(&mut facts, Risk::Json, node),
                "write-error" => add(&mut facts, Risk::Exceptions, node),
                "start-threadjob" | "start-process" => add(&mut facts, Risk::Concurrency, node),
                _ => {}
            }
        }
        "comparison_operator" => {
            let op = text(node, source).to_ascii_lowercase();
            let marker = op.strip_prefix('-').and_then(|o| o.chars().next());
            let bare = match marker {
                Some('c' | 'i') => format!("-{}", &op[2..]),
                _ => op.clone(),
            };
            if COMPARISONS.contains(&op.as_str())
                || (marker == Some('i') && COMPARISONS.contains(&bare.as_str()))
            {
                add(&mut facts, Risk::CaseInsensitive, node);
            }
            if matches!(
                bare.as_str(),
                "-match" | "-notmatch" | "-replace" | "-split"
            ) && let Some(pattern) = node.next_named_sibling()
            {
                let mut literal = None;
                syntax::walk(pattern, |n| {
                    if literal.is_none()
                        && n.kind() == "string_literal"
                        && source[pattern.start_byte()..n.start_byte()]
                            .trim()
                            .is_empty()
                    {
                        literal = Some(text(n, source));
                    }
                });
                match literal {
                    Some(p)
                        if regex_needs_fancy(p.trim_matches(['\'', '"']), "")
                            || p.contains("(?<") =>
                    {
                        add(&mut facts, Risk::RegexSyntax, node)
                    }
                    Some(_) => {}
                    None => add(&mut facts, Risk::DynamicRegex, node),
                }
            }
        }
        "switch_statement" => add(&mut facts, Risk::CaseInsensitive, node),
        "variable" => {
            let v = text(node, source).to_ascii_lowercase();
            if v == "$null" {
                add(&mut facts, Risk::NullReferences, node);
            } else if v.starts_with("$script:") || v.starts_with("$global:") {
                add(&mut facts, Risk::DynamicTyping, node);
            }
        }
        "hash_literal_expression" => {
            let ordered = node
                .parent()
                .and_then(|p| p.parent())
                .filter(|p| p.kind() == "cast_expression")
                .is_some_and(|p| {
                    text(p, source)
                        .to_ascii_lowercase()
                        .starts_with("[ordered]")
                });
            if ordered {
                add(&mut facts, Risk::OrderedCollections, node);
            } else {
                add(&mut facts, Risk::UnorderedIteration, node);
            }
        }
        "cast_expression" => add(&mut facts, Risk::LooseConversion, node),
        "multiplicative_expression" | "multiplicative_argument_expression"
            if named_children(node).len() > 1 && text(node, source).contains('/') =>
        {
            add(&mut facts, Risk::LooseConversion, node)
        }
        "try_statement" | "trap_statement" => add(&mut facts, Risk::Exceptions, node),
        "flow_control_statement"
            if text(node, source).to_ascii_lowercase().starts_with("throw") =>
        {
            add(&mut facts, Risk::Exceptions, node)
        }
        "script_block_expression" => add(&mut facts, Risk::Callbacks, node),
        "class_statement" => add(&mut facts, Risk::ClassInheritance, node),
        "foreach_statement" | "for_statement" | "while_statement" | "do_statement" => {
            facts.loops += 1
        }
        "function_statement" => {
            let body = node
                .named_children(&mut node.walk())
                .find(|c| c.kind() == "script_block")
                .and_then(|b| b.child_by_field_name("script_block_body"));
            if let Some(statements) = body.and_then(|b| {
                named_children(b)
                    .into_iter()
                    .find(|c| c.kind() == "statement_list")
            }) && named_children(statements)
                .into_iter()
                .any(|s| implicit_output(s, source))
            {
                add(&mut facts, Risk::PipelineOutput, node);
            }
        }
        _ => {}
    });
    facts
}

/// Modules that ship with PowerShell: no crate needed to replace an import of them.
fn builtin(module: &str) -> bool {
    let m = module.to_ascii_lowercase();
    m.starts_with("microsoft.powershell.")
        || matches!(
            m.as_str(),
            "psreadline" | "packagemanagement" | "powershellget" | "threadjob" | "cimcmdlets"
        )
}

pub fn resolve(
    from: &str,
    spec: &str,
    index: &HashMap<&str, usize>,
    _ws: &Workspace,
) -> super::Resolution {
    if spec.starts_with("./") || spec.starts_with("../") {
        let dir = from.rsplit_once('/').map_or("", |(d, _)| d);
        let joined = join(dir, spec.trim_start_matches("./"));
        let Some(path) = normalize(&joined) else {
            return super::Resolution::Unresolved;
        };
        for candidate in [
            path.clone(),
            format!("{path}.psm1"),
            format!("{path}.ps1"),
            format!("{path}/{}.psm1", path.rsplit('/').next().unwrap_or(&path)),
        ] {
            if let Some(i) = index.get(candidate.as_str()) {
                return super::Resolution::File(*i);
            }
        }
        if let Some(manifest) = path.strip_suffix(".psd1") {
            let module = manifest.rsplit('/').next().unwrap_or(manifest);
            if let Some(i) = index.get(format!("{manifest}.psm1").as_str()).or_else(|| {
                let dir = manifest.rsplit_once('/').map_or("", |(d, _)| d);
                index.get(join(dir, &format!("{module}.psm1")).as_str())
            }) {
                return super::Resolution::File(*i);
            }
        }
        return super::Resolution::Unresolved;
    }
    if builtin(spec) {
        return super::Resolution::Stdlib;
    }
    super::Resolution::External(spec.to_string())
}

fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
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

/// Rust counterparts of common PowerShell Gallery modules.
pub fn lookup(module: &str) -> Option<CrateMatch> {
    crate::crates::find("powershell", module)
}

// ---- exports ---------------------------------------------------------------------------------

/// The `T` of `Nullable[T]`, `System.Nullable[T]` or `Nullable[[T]]`, if `t` is one.
fn nullable_inner(t: &str) -> Option<&str> {
    let t = t.trim();
    let lower = t.to_ascii_lowercase();
    let prefix = if lower.starts_with("system.nullable[") {
        "system.nullable["
    } else if lower.starts_with("nullable[") {
        "nullable["
    } else {
        return None;
    };
    let inner = t.get(prefix.len()..)?.strip_suffix(']')?.trim();
    Some(
        inner
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(inner)
            .trim(),
    )
}

/// A PowerShell type as written inside `[...]` (`string`, `int[]`, `System.Int64`), in the
/// dialect; `None` for a .NET object that does not cross as JSON.
pub fn ps_to_ts(t: &str) -> Option<String> {
    let t = t.trim();
    if let Some(inner) = t.strip_suffix("[]") {
        let inner = ps_to_ts(inner)?;
        return Some(if inner.contains(' ') {
            format!("({inner})[]")
        } else {
            format!("{inner}[]")
        });
    }
    if let Some(inner) = nullable_inner(t) {
        let lower = inner.to_ascii_lowercase();
        let lower = lower.strip_prefix("system.").unwrap_or(&lower);
        if matches!(lower, "switch" | "management.automation.switchparameter") {
            return None;
        }
        return match ps_to_ts(inner).as_deref() {
            Some(inner @ ("int" | "number" | "boolean")) => Some(format!("{inner} | undefined")),
            _ => None,
        };
    }
    let lower = t.to_ascii_lowercase();
    let lower = lower.strip_prefix("system.").unwrap_or(&lower);
    Some(
        match lower {
            "string" => "string",
            "int" | "int32" | "long" | "int64" | "int16" | "short" | "byte" | "sbyte"
            | "uint16" | "ushort" | "uint32" | "uint" => "int",
            "double" | "single" | "float" => "number",
            "bool" | "boolean" | "switch" | "management.automation.switchparameter" => "boolean",
            "array" | "object[]" | "collections.arraylist" => "unknown[]",
            "hashtable"
            | "collections.hashtable"
            | "collections.idictionary"
            | "ordered"
            | "collections.specialized.ordereddictionary"
            | "pscustomobject"
            | "management.automation.pscustomobject" => "Record<string, unknown>",
            "object" | "psobject" | "management.automation.psobject" => "unknown",
            _ => return None,
        }
        .to_string(),
    )
}

/// The type a `[...]` constraint names, without brackets (`[string[]]` gives `string[]`).
fn type_of(attribute: Node, source: &str) -> Option<String> {
    let literal = named_children(attribute)
        .into_iter()
        .find(|c| c.kind() == "type_literal")?;
    let t = text(literal, source).trim();
    Some(
        t.strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .unwrap_or(t)
            .trim()
            .to_string(),
    )
}

/// The name of a `[Name(...)]` attribute, lower-cased.
fn attribute_name(attribute: Node, source: &str) -> Option<String> {
    let name = named_children(attribute)
        .into_iter()
        .find(|c| c.kind() == "attribute_name")?;
    Some(text(name, source).trim().to_ascii_lowercase())
}

fn attributes<'t>(list: Option<Node<'t>>) -> Vec<Node<'t>> {
    list.map(|l| {
        named_children(l)
            .into_iter()
            .filter(|a| a.kind() == "attribute")
            .collect()
    })
    .unwrap_or_default()
}

/// The param block of a function: `param(...)` in its body, or `function f(...)`.
fn param_block<'t>(function: Node<'t>) -> Option<Node<'t>> {
    let children = named_children(function);
    if let Some(declared) = children
        .iter()
        .find(|c| c.kind() == "function_parameter_declaration")
    {
        return Some(*declared);
    }
    for c in children {
        if matches!(c.kind(), "script_block" | "ERROR")
            && let Some(block) = named_children(c)
                .into_iter()
                .find(|n| n.kind() == "param_block")
        {
            return Some(block);
        }
    }
    None
}

/// The statically listed names, or `None` when every function must remain a candidate.
fn exported_names(root: Node, source: &str) -> Option<Vec<String>> {
    let mut names: Option<Vec<String>> = None;
    let mut dynamic = false;
    for statement in named_children(root)
        .into_iter()
        .filter(|n| n.kind() == "statement_list")
        .flat_map(named_children)
        .filter(|n| n.kind() != "function_statement")
    {
        let mut commands = Vec::new();
        syntax::walk(statement, |n| {
            if n.kind() == "command" {
                commands.push(n);
            }
        });
        for command in commands {
            if command_name(command, source).as_deref() != Some("export-modulemember") {
                continue;
            }
            let list = names.get_or_insert_with(Vec::new);
            let elements = command
                .child_by_field_name("command_elements")
                .map_or("", |e| text(e, source));
            let (listed, is_dynamic) = function_list_details(elements);
            list.extend(listed);
            dynamic |= is_dynamic;
        }
    }
    if dynamic {
        // A dynamic list cannot be narrowed statically. Keep every function as a
        // conservative candidate; scan() reports the unresolved export expression.
        None
    } else {
        names
    }
}

/// `text` with up to `column` leading spaces taken off every line after the first, which starts
/// at that column in the source.
fn dedent(text: &str, column: usize) -> String {
    let mut lines = text.lines();
    let mut out = lines.next().unwrap_or("").to_string();
    for line in lines {
        let spaces = line.len() - line.trim_start_matches([' ', '\t']).len();
        out.push('\n');
        out.push_str(&line[spaces.min(column)..]);
    }
    out
}

/// The names after `-Function` (or in the first position) of `Export-ModuleMember`'s arguments:
/// a word that starts with `-` outside an array is the next parameter (supporting `-Function:Val`
/// colon syntax), unless a comma comes before it.
#[cfg(test)]
fn function_list(arguments: &str) -> Vec<String> {
    function_list_details(arguments).0
}

fn function_list_details(arguments: &str) -> (Vec<String>, bool) {
    let mut param = "-function".to_string();
    let mut list = Vec::new();
    let mut dynamic = false;
    let (bytes, mut i, mut depth, mut after_comma) = (arguments.as_bytes(), 0, 0usize, false);
    // Look through the same trivia when deciding whether a comma extends this parameter.
    let skip_trivia = |mut k: usize| {
        while let Some(&ch) = bytes.get(k) {
            match ch {
                b' ' | b'\t' | b'\r' | b'\n' => k += 1,
                b'#' => {
                    k = arguments[k..].find('\n').map_or(bytes.len(), |n| k + n);
                }
                b'<' if bytes.get(k + 1) == Some(&b'#') => {
                    k = arguments[k + 2..]
                        .find("#>")
                        .map_or(bytes.len(), |n| k + 4 + n);
                }
                b'`' if matches!(bytes.get(k + 1), Some(b'\r' | b'\n')) => k += 1,
                _ => break,
            }
        }
        k
    };
    let next_is_comma = |k| bytes.get(skip_trivia(k)) == Some(&b',');
    loop {
        i = skip_trivia(i);
        let Some(&ch) = bytes.get(i) else { break };
        match ch {
            b',' => {
                after_comma = true;
                i += 1;
            }
            b'@' if bytes.get(i + 1) == Some(&b'(') => {
                depth += 1;
                after_comma = false;
                i += 2;
            }
            b'(' => {
                if param.starts_with("-f") && (i == 0 || bytes[i - 1] != b'@') {
                    dynamic = true;
                }
                depth += 1;
                after_comma = false;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                after_comma = false;
                i += 1;
                if depth == 0 && !next_is_comma(i) {
                    param = "-cmdlet".into();
                }
            }
            b'-' if depth == 0 && !after_comma => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b':' | b',' | b'(' | b')'
                    )
                {
                    i += 1;
                }
                param = arguments[start..i].to_ascii_lowercase();
                if bytes.get(i) == Some(&b':') {
                    i += 1;
                }
            }
            q @ (b'\'' | b'"') => {
                let start = i + 1;
                i = start;
                while i < bytes.len() {
                    if bytes[i] == q && bytes.get(i + 1) == Some(&q) {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q {
                        break;
                    }
                    i += if q == b'"' && bytes[i] == b'`' && i + 1 < bytes.len() {
                        2
                    } else {
                        1
                    };
                }
                let raw = &arguments[start..i];
                let word = if q == b'\'' {
                    raw.replace("''", "'")
                } else {
                    if raw.contains('$') {
                        dynamic |= param.starts_with("-f");
                    }
                    raw.replace("\"\"", "\"")
                };
                if param.starts_with("-f") && !word.is_empty() {
                    list.push(word);
                }
                i = (i + 1).min(bytes.len());
                after_comma = false;
                if depth == 0 && !next_is_comma(i) {
                    param = "-cmdlet".into();
                }
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'(' | b')')
                {
                    i += 1;
                }
                let word = arguments[start..i].trim();
                if param.starts_with("-f") && !word.is_empty() {
                    dynamic |= word.contains('$');
                    list.push(word.to_string());
                }
                after_comma = false;
                if depth == 0 && !next_is_comma(i) {
                    param = "-cmdlet".into();
                }
            }
        }
    }
    (list, dynamic)
}

fn wildcard(pattern: &str, name: &str) -> bool {
    let lower_pattern = pattern.to_lowercase();
    let chars: Vec<char> = lower_pattern.chars().collect();
    let mut re = String::with_capacity(lower_pattern.len() + 2);
    re.push('^');
    let mut i = 0;
    let mut has_close_bracket = true;
    while i < chars.len() {
        match chars[i] {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '[' => {
                if has_close_bracket
                    && let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == ']')
                {
                    if rel_end > 0 {
                        let end = i + 1 + rel_end;
                        let class = &chars[i + 1..end];
                        re.push('[');
                        for (offset, &ch) in class.iter().enumerate() {
                            if matches!(ch, '\\' | '[' | '&' | '~')
                                || (ch == '^' && offset == 0)
                                || (ch == '-'
                                    && (class.get(offset + 1) == Some(&'-')
                                        || (offset > 0 && class[offset - 1] == '-')))
                            {
                                re.push('\\');
                            }
                            re.push(ch);
                        }
                        re.push(']');
                        i = end;
                    } else {
                        re.push_str(r"\[");
                    }
                } else {
                    has_close_bracket = false;
                    re.push_str(r"\[");
                }
            }
            ch => re.push_str(&regex::escape(&ch.to_string())),
        }
        i += 1;
    }
    re.push('$');
    regex::Regex::new(&re).is_ok_and(|re| re.is_match(&name.to_lowercase()))
}

/// What keeps a parameter of type `t` in PowerShell, if anything.
fn parameter_blocker(name: &str, t: &str) -> String {
    let without_array = t.trim().trim_end_matches("[]");
    let lower = nullable_inner(without_array)
        .unwrap_or(without_array)
        .to_ascii_lowercase();
    let element = lower.as_str();
    let element = element.strip_prefix("system.").unwrap_or(element);
    // The reasons C# gives for the same .NET types.
    if matches!(element, "uint64" | "ulong") {
        format!("takes `${name}` (`[{t}]`), wider than a JSON-safe integer")
    } else if element == "decimal" {
        format!("takes `${name}` (`[{t}]`), a 128-bit decimal no JSON number keeps exactly")
    } else if element == "char" {
        format!("takes `${name}` (`[{t}]`), a UTF-16 code unit")
    } else if lower == "scriptblock" || lower.ends_with(".scriptblock") {
        format!("takes a script block `${name}`")
    } else if lower == "ref" {
        format!("takes `${name}` by reference (`[ref]`)")
    } else {
        format!("takes a .NET object `${name}` (`[{t}]`)")
    }
}

/// The command name a function declaration defines. PowerShell's scope qualifiers choose where
/// the function lives; they are not part of its name, which manifests and `Get-Command` use. An
/// unknown prefix is part of the function's name (`function foo:bar` defines `foo:bar`).
fn function_command_name(declared: &str) -> &str {
    let Some((scope, name)) = declared.split_once(':') else {
        return declared;
    };
    if !name.is_empty()
        && ["global", "local", "script", "private"]
            .iter()
            .any(|known| scope.eq_ignore_ascii_case(known))
    {
        name
    } else {
        declared
    }
}

fn function_fn(path: &str, node: Node, source: &str) -> Option<ExportedFn> {
    let name = function_command_name(
        named_children(node)
            .into_iter()
            .find(|c| c.kind() == "function_name")
            .map(|n| text(n, source).trim())?,
    )
    .to_string();
    let keyword = text(node, source)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut blocker = None;
    if keyword == "filter" {
        blocker = Some("a filter: it runs once per pipeline item".to_string());
    } else if keyword == "workflow" {
        blocker = Some("a workflow".to_string());
    }
    let block = param_block(node);
    let declared = block.is_some_and(|b| b.kind() == "function_parameter_declaration");
    let list = block.and_then(|b| {
        named_children(b)
            .into_iter()
            .find(|c| c.kind() == "parameter_list")
    });
    let block_attributes = block.filter(|b| b.kind() == "param_block").and_then(|b| {
        named_children(b)
            .into_iter()
            .find(|c| c.kind() == "attribute_list")
    });
    let mut returns = "unknown".to_string();
    for attribute in attributes(block_attributes) {
        if attribute_name(attribute, source).as_deref() == Some("outputtype") {
            let mut found = None;
            syntax::walk(attribute, |n| {
                if found.is_none() && n.kind() == "type_literal" {
                    let t = text(n, source).trim();
                    let inner = t
                        .strip_prefix('[')
                        .and_then(|r| r.strip_suffix(']'))
                        .unwrap_or(t);
                    found = Some(inner.to_string());
                }
            });
            if let Some(t) = found.and_then(|t| ps_to_ts(&t)) {
                returns = t;
            }
        }
    }
    let mut params = Vec::new();
    for p in list
        .map(named_children)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.kind() == "script_parameter")
    {
        let Some(var) = named_children(p)
            .into_iter()
            .find(|c| c.kind() == "variable")
        else {
            continue;
        };
        let pname = text(var, source)
            .trim_start_matches('$')
            .trim_start_matches('{')
            .trim_end_matches('}')
            .to_string();
        let attrs = attributes(
            named_children(p)
                .into_iter()
                .find(|c| c.kind() == "attribute_list"),
        );
        let declared_type = attrs.iter().rev().find_map(|a| type_of(*a, source));
        let mut mandatory = false;
        let mut allow_null = false;
        for a in &attrs {
            let Some(aname) = attribute_name(*a, source) else {
                continue;
            };
            if matches!(
                aname.as_str(),
                "parameter"
                    | "system.management.automation.parameter"
                    | "management.automation.parameter"
            ) {
                let args = named_children(*a)
                    .into_iter()
                    .find(|c| c.kind() == "attribute_arguments")
                    .map(named_children)
                    .unwrap_or_default();
                for arg in args {
                    let Some(flag) = named_children(arg)
                        .into_iter()
                        .find(|c| c.kind() == "simple_name")
                        .map(|n| text(n, source).trim().to_ascii_lowercase())
                    else {
                        continue;
                    };
                    let value = text(arg, source)
                        .split_once('=')
                        .map(|(_, value)| value.trim())
                        .unwrap_or("$true");
                    if flag == "mandatory" && !value.eq_ignore_ascii_case("$false") {
                        mandatory = true;
                    }
                    if matches!(
                        flag.as_str(),
                        "valuefrompipeline" | "valuefrompipelinebypropertyname"
                    ) && !value.eq_ignore_ascii_case("$false")
                    {
                        blocker.get_or_insert_with(|| format!("takes pipeline input `${pname}`"));
                    }
                }
            } else if matches!(
                aname.as_str(),
                "allownull"
                    | "system.management.automation.allownull"
                    | "management.automation.allownull"
            ) {
                allow_null = true;
            }
        }
        let default = named_children(p)
            .into_iter()
            .find(|c| c.kind() == "script_parameter_default")
            .map(|d| {
                text(d, source)
                    .trim()
                    .trim_start_matches('=')
                    .trim()
                    .to_string()
            });
        let mut ts_type = match &declared_type {
            Some(t) => match ps_to_ts(t) {
                Some(ts) => ts,
                None => {
                    blocker.get_or_insert_with(|| parameter_blocker(&pname, t));
                    "unknown".into()
                }
            },
            None => "unknown".into(),
        };
        if mandatory
            && !allow_null
            && let Some(inner) = ts_type.strip_suffix(" | undefined")
        {
            ts_type = inner.to_string();
        }
        let by_reference = matches!(ts_type.as_str(), "unknown" | "Record<string, unknown>")
            || ts_type.ends_with("[]");
        let nullable = ts_type.ends_with(" | undefined");
        let null_default = default
            .as_deref()
            .is_none_or(|d| d.eq_ignore_ascii_case("$null"));
        params.push(Param {
            name: pname,
            ts_type,
            optional: !mandatory && (by_reference || nullable) && null_default,
            rest: false,
            default,
            keyword_only: false,
            positional_only: None,
            native_type: declared_type.map(|t| format!("[{t}]")),
        });
    }
    let mut named_blocks = false;
    let mut pipeline_input = false;
    let mut dynamic = false;
    syntax::walk(node, |n| match n.kind() {
        "named_block" => {
            let block = text(n, source).trim_start().to_ascii_lowercase();
            if !block.starts_with("end") {
                named_blocks = true;
            }
        }
        "variable" => {
            let mut v = text(n, source).to_ascii_lowercase();
            if v.starts_with("${") && v.ends_with('}') {
                v.remove(1);
                v.pop();
            } else if v.starts_with('@') {
                v.replace_range(..1, "$");
            }
            if let Some(rest) = v
                .strip_prefix("$local:")
                .or_else(|| v.strip_prefix("$private:"))
            {
                v = format!("${rest}");
            }
            if v == "$input" {
                pipeline_input = true;
            }
            if matches!(v.as_str(), "$pscmdlet" | "$args" | "$psboundparameters") {
                dynamic = true;
            }
        }
        _ => {}
    });
    if named_blocks {
        blocker
            .get_or_insert_with(|| "has `begin`/`process` blocks: it streams the pipeline".into());
    }
    if pipeline_input {
        blocker.get_or_insert_with(|| "reads pipeline input (`$input`)".into());
    }
    if dynamic {
        blocker.get_or_insert_with(|| "reads `$PSCmdlet`, `$args` or `$PSBoundParameters`".into());
    }
    if blocker.is_none() {
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        blocker = super::effects::reason(super::Lang::Powershell, &names, text(node, source));
    }
    let prototype = match block {
        Some(_) if declared => Some(format!("param({})", list.map_or("", |l| text(l, source)))),
        Some(b) => Some(dedent(text(b, source), b.start_position().column)),
        None => Some("param()".to_string()),
    };
    Some(ExportedFn {
        name,
        file: path.to_string(),
        line: syntax::line(node),
        params,
        returns,
        blocker,
        prototype,
        ..ExportedFn::default()
    })
}

pub fn exports(path: &str, source: &str) -> Vec<ExportedFn> {
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".psm1") || lower.ends_with(".ps1")) {
        return Vec::new();
    }
    let Some(tree) = parse(source) else {
        return Vec::new();
    };
    let root = tree.root_node();
    let listed = if lower.ends_with(".psm1") {
        exported_names(root, source)
    } else {
        None
    };
    let mut out = Vec::new();
    for statement in named_children(root)
        .into_iter()
        .filter(|n| n.kind() == "statement_list")
        .flat_map(named_children)
    {
        if statement.kind() != "function_statement" {
            continue;
        }
        let Some(f) = function_fn(path, statement, source) else {
            continue;
        };
        if let Some(names) = &listed
            && !names.iter().any(|n| wildcard(n, &f.name))
        {
            continue;
        }
        out.push(f);
    }
    out
}

/// The byte offset just past the line where the last top-level function ends: where `enable`
/// puts its block, after every function it redefines and before the script's own code runs.
pub fn after_functions(source: &str) -> Option<usize> {
    let tree = parse(source)?;
    let end = named_children(tree.root_node())
        .into_iter()
        .filter(|n| n.kind() == "statement_list")
        .flat_map(named_children)
        .filter(|n| n.kind() == "function_statement")
        .map(|n| n.end_byte())
        .max()?;
    Some(
        source[end..]
            .find('\n')
            .map_or(source.len(), |i| end + i + 1),
    )
}

/// The parameter block a generated wrapper declares, as the original wrote it.
pub fn param_text(f: &ExportedFn) -> &str {
    f.prototype.as_deref().unwrap_or("param()")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_limits_public_functions() {
        let root = std::env::temp_dir().join(format!("ra-powershell-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for (expr, n) in [("@('Get-Pub*')", 1), ("@()", 0), ("'*'", 2)] {
            std::fs::write(
                root.join("Demo.psd1"),
                format!("@{{ RootModule='Demo.psm1'\nFunctionsToExport={expr}\n}}"),
            )
            .unwrap();
            let mut f = exports(
                "Demo.psm1",
                "function Get-Public { 1 }\nfunction Get-Other { 2 }",
            );
            filter_manifest(&root, "Demo.psm1", &mut f);
            assert_eq!(f.len(), n, "{expr}");
        }
        std::fs::remove_file(root.join("Demo.psd1")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    #[test]
    fn named_module_and_pipeline_flags() {
        assert_eq!(
            scan("Import-Module -RequiredVersion 5.0.0 -Name Pester").imports[0].specifier,
            "Pester"
        );
        for (v, enabled) in [("$false", false), ("$true", true)] {
            let f = exports(
                "Demo.psm1",
                &format!(
                    "function Test-X {{ param([Parameter(ValueFromPipeline = {v})][string]$x) $x }}"
                ),
            );
            assert_eq!(
                f[0].blocker
                    .as_deref()
                    .is_some_and(|b| b.contains("pipeline")),
                enabled
            );
        }
    }
    const MODULE: &str = include_str!("../../tests/fixtures/powershell-module/TextTools.psm1");

    fn find<'a>(fns: &'a [ExportedFn], name: &str) -> &'a ExportedFn {
        fns.iter().find(|f| f.name == name).unwrap_or_else(|| {
            panic!(
                "{name} not in {:?}",
                fns.iter().map(|f| &f.name).collect::<Vec<_>>()
            )
        })
    }

    #[test]
    fn module_functions_and_their_parameter_types() {
        let fns = exports("TextTools.psm1", MODULE);
        let slug = find(&fns, "ConvertTo-Slug");
        let params: Vec<(&str, &str, bool, Option<&str>)> = slug
            .params
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.ts_type.as_str(),
                    p.optional,
                    p.default.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            params,
            [
                ("Text", "string", false, None),
                ("Separator", "string", false, Some("'-'")),
                ("MaxLength", "int", false, Some("0")),
            ]
        );
        assert_eq!(slug.returns, "string");
        assert!(slug.blocker.is_none());
        assert!(
            slug.prototype
                .as_deref()
                .unwrap()
                .starts_with("[CmdletBinding()]"),
            "{:?}",
            slug.prototype
        );
        let mean = find(&fns, "Measure-Mean");
        assert_eq!(mean.params[0].ts_type, "number[]");
        assert!(mean.params[0].optional);
        assert_eq!(mean.returns, "number");
        let initials = find(&fns, "Get-Initials");
        assert_eq!(
            initials
                .params
                .iter()
                .map(|p| p.ts_type.as_str())
                .collect::<Vec<_>>(),
            ["string[]", "boolean"]
        );
        let setting = find(&fns, "Get-Setting");
        assert_eq!(setting.params[0].ts_type, "Record<string, unknown>");
        assert_eq!(setting.params[2].ts_type, "unknown");
        assert!(setting.params[2].optional);
        assert_eq!(find(&fns, "Test-Equal").returns, "boolean");
    }

    #[test]
    fn what_stays_in_powershell_says_why() {
        let fns = exports("TextTools.psm1", MODULE);
        let reasons: Vec<(&str, &str)> = fns
            .iter()
            .filter_map(|f| Some((f.name.as_str(), f.blocker.as_deref()?)))
            .collect();
        assert_eq!(
            reasons,
            [
                ("Get-Lines", "takes pipeline input `$Line`"),
                ("Format-Stamp", "takes a .NET object `$At` (`[datetime]`)"),
                ("Invoke-Twice", "takes a script block `$Action`"),
            ]
        );
    }

    #[test]
    fn export_module_member_limits_the_exports() {
        let text = "function Public-One { 1 }\nfunction helper { 2 }\nfunction Public-Two { 3 }\nExport-ModuleMember -Function Public-*\n";
        let names: Vec<String> = exports("m.psm1", text)
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, ["Public-One", "Public-Two"]);
        let all: Vec<String> = exports("m.psm1", "function a { 1 }\nfunction b { 2 }\n")
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(all, ["a", "b"]);
        let script: Vec<String> = exports("s.ps1", text).into_iter().map(|f| f.name).collect();
        assert_eq!(script.len(), 3, "a script has no export list");
    }

    #[test]
    fn dynamic_module_exports_keep_candidates_and_report_uncertainty() {
        let source = "function Get-User { 'user' }\nfunction Get-Admin { 'admin' }\n$names = @('Get-User', 'Get-Admin')\nExport-ModuleMember -Function $names\n";
        let names: Vec<String> = exports("Tools.psm1", source)
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, ["Get-User", "Get-Admin"]);
        assert!(
            scan(source).risks.contains_key(&Risk::DynamicCode),
            "dynamic module exports must be visible in the risk report"
        );

        let computed = "function Get-User { 'user' }\nfunction Get-Admin { 'admin' }\nExport-ModuleMember -Function (Get-ExportNames)\n";
        let computed_names: Vec<String> = exports("Tools.psm1", computed)
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(computed_names, ["Get-User", "Get-Admin"]);
        assert!(scan(computed).risks.contains_key(&Risk::DynamicCode));

        let literal = "function Get-User { 'user' }\nExport-ModuleMember -Function '$names'\n";
        assert!(exports("Tools.psm1", literal).is_empty());
        assert!(
            !scan(literal).risks.contains_key(&Risk::DynamicCode),
            "a single-quoted variable-looking name is literal"
        );
    }

    #[test]
    fn inline_parameters_and_nested_functions() {
        let text = "function Add([int]$a, [int]$b = 2) {\n    function inner { 1 }\n    $a + $b\n}\nfilter Odd { if ($_ % 2) { $_ } }\nfunction Stream {\n    param([int[]]$xs)\n    begin { $n = 0 }\n    process { $n++ }\n    end { $n }\n}\n";
        let fns = exports("x.ps1", text);
        let names: Vec<&str> = fns.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Add", "Odd", "Stream"]);
        assert_eq!(fns[0].params[1].default.as_deref(), Some("2"));
        assert_eq!(
            fns[0].prototype.as_deref(),
            Some("param([int]$a, [int]$b = 2)")
        );
        assert!(fns[1].blocker.as_deref().unwrap().starts_with("a filter"));
        assert!(fns[2].blocker.as_deref().unwrap().contains("process"));
    }

    #[test]
    fn a_param_block_followed_by_its_body_on_the_same_line_parses() {
        let source = "function Get-Count {\n    param($value) 1\n}\n";
        let facts = scan(source);
        assert_eq!(facts.parse_errors, 0);
        assert!(facts.risks.contains_key(&Risk::PipelineOutput));
        let fns = exports("m.psm1", source);
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].name, "Get-Count");
        assert_eq!(fns[0].params[0].name, "value");
    }

    #[test]
    fn types_map_into_the_dialect() {
        assert_eq!(ps_to_ts("string").as_deref(), Some("string"));
        assert_eq!(ps_to_ts("System.Int64").as_deref(), Some("int"));
        assert_eq!(
            ps_to_ts("System.Nullable[int]").as_deref(),
            Some("int | undefined")
        );
        assert_eq!(ps_to_ts("double[]").as_deref(), Some("number[]"));
        assert_eq!(
            ps_to_ts("hashtable[]").as_deref(),
            Some("(Record<string, unknown>)[]")
        );
        assert_eq!(ps_to_ts("switch").as_deref(), Some("boolean"));
        assert_eq!(ps_to_ts("DateTime"), None);
        assert_eq!(ps_to_ts("char"), None);
        assert_eq!(ps_to_ts("decimal"), None);
        assert_eq!(ps_to_ts("System.UInt64"), None);
        assert_eq!(ps_to_ts("ulong"), None);
        assert_eq!(ps_to_ts("decimal[]"), None);
        assert_eq!(ps_to_ts("uint32").as_deref(), Some("int"));
        assert_eq!(ps_to_ts("double").as_deref(), Some("number"));
        assert_eq!(ps_to_ts("single").as_deref(), Some("number"));
    }

    #[test]
    fn nullable_value_type_parameters_are_bridgeable() {
        let fns = exports(
            "Text.psm1",
            "function No-Default { param([System.Nullable[int]]$Value) $Value }\n\
             function Null-Default { param([Nullable[double]]$Value = $null) $Value }\n\
             function Mandatory { param([Parameter(Mandatory)][Nullable[bool]]$Value) $Value }\n\
             function Mandatory-AllowNull { param([Parameter(Mandatory)][AllowNull()][Nullable[bool]]$Value) $Value }\n\
             function Qualified-System { param([System.Management.Automation.Parameter(Mandatory)][System.Management.Automation.AllowNull()][Nullable[int]]$Value) $Value }\n\
             function Qualified-Short { param([Management.Automation.Parameter(Mandatory)][Management.Automation.AllowNull()][Nullable[int]]$Value) $Value }\n\
             function Unrelated-AllowNull { param([Parameter(Mandatory)][Example.AllowNull()][Nullable[int]]$Value) $Value }\n\
             function Unrelated-Parameter { param([Example.Parameter(Mandatory)][Nullable[int]]$Value) $Value }\n\
             function Concrete-Default { param([Nullable[int]]$Value = 5) $Value }",
        );
        for name in ["No-Default", "Null-Default"] {
            let export = find(&fns, name);
            assert!(export.params[0].optional, "{name}");
            assert_eq!(export.blocker, None, "{name}");
        }
        for name in ["Mandatory", "Mandatory-AllowNull", "Concrete-Default"] {
            let export = find(&fns, name);
            assert!(!export.params[0].optional, "{name}");
            assert_eq!(export.blocker, None, "{name}");
        }
        assert_eq!(
            find(&fns, "No-Default").params[0].ts_type,
            "int | undefined"
        );
        assert_eq!(
            find(&fns, "Null-Default").params[0].ts_type,
            "number | undefined"
        );
        assert_eq!(find(&fns, "Mandatory").params[0].ts_type, "boolean");
        assert_eq!(
            find(&fns, "Mandatory-AllowNull").params[0].ts_type,
            "boolean | undefined"
        );
        for name in ["Qualified-System", "Qualified-Short"] {
            let param = &find(&fns, name).params[0];
            assert!(!param.optional, "{name}");
            assert_eq!(param.ts_type, "int | undefined", "{name}");
        }
        let param = &find(&fns, "Unrelated-Parameter").params[0];
        assert!(param.optional);
        assert_eq!(param.ts_type, "int | undefined");
        let param = &find(&fns, "Unrelated-AllowNull").params[0];
        assert!(!param.optional);
        assert_eq!(param.ts_type, "int");
    }

    #[test]
    fn parameter_help_message_does_not_make_nullable_parameter_mandatory() {
        let fns = exports(
            "Text.psm1",
            "function Unqualified { param([Parameter(HelpMessage='Choose a mode, mandatory, or ask for help')][Nullable[double]]$Value) $Value }\n\
             function Qualified { param([System.Management.Automation.Parameter(HelpMessage=\"Choose a mode, mandatory, or ask for help\")][Nullable[double]]$Value) $Value }\n\
             function Pipeline-In-Help { param([Parameter(HelpMessage='Choose a mode, ValueFromPipeline')][Nullable[double]]$Value) $Value }\n\
             function Mandatory-Bare { param([Parameter(Mandatory)][Nullable[double]]$Value) $Value }\n\
             function Mandatory-True { param([Parameter(Mandatory=$true)][Nullable[double]]$Value) $Value }\n\
             function Mandatory-False { param([Parameter(Mandatory=$false)][Nullable[double]]$Value) $Value }",
        );
        for name in ["Unqualified", "Qualified", "Pipeline-In-Help"] {
            let param = &find(&fns, name).params[0];
            assert!(param.optional, "{name}");
            assert_eq!(param.ts_type, "number | undefined", "{name}");
            assert_eq!(find(&fns, name).blocker, None, "{name}");
        }
        for name in ["Mandatory-Bare", "Mandatory-True"] {
            let param = &find(&fns, name).params[0];
            assert!(!param.optional, "{name}");
            assert_eq!(param.ts_type, "number", "{name}");
        }
        let param = &find(&fns, "Mandatory-False").params[0];
        assert!(param.optional);
        assert_eq!(param.ts_type, "number | undefined");
    }

    #[test]
    fn nullable_output_type_maps_to_the_optional_inner_type() {
        let fns = exports(
            "Values.psm1",
            "function Get-Maybe { [OutputType([Nullable[double]])] param() $null }",
        );
        assert_eq!(find(&fns, "Get-Maybe").returns, "number | undefined");
    }

    #[test]
    fn nullable_mapping_accepts_only_supported_value_types() {
        for (ty, expected) in [
            ("Nullable[int]", Some("int | undefined")),
            ("System.Nullable[Int32]", Some("int | undefined")),
            ("Nullable[long]", Some("int | undefined")),
            ("Nullable[uint32]", Some("int | undefined")),
            ("Nullable[double]", Some("number | undefined")),
            ("System.Nullable[single]", Some("number | undefined")),
            ("Nullable[bool]", Some("boolean | undefined")),
            ("Nullable[System.Boolean]", Some("boolean | undefined")),
            ("System.Nullable[[int]]", Some("int | undefined")),
            ("Nullable[ int ]", Some("int | undefined")),
            ("Nullable[string]", None),
            ("Nullable[hashtable]", None),
            ("Nullable[object]", None),
            ("Nullable[int[]]", None),
            ("Nullable[Nullable[int]]", None),
            ("Nullable[decimal]", None),
            ("Nullable[uint64]", None),
            ("Nullable[char]", None),
            ("Nullable[switch]", None),
            ("Nullable[ switch ]", None),
            (
                "Nullable[System.Management.Automation.SwitchParameter]",
                None,
            ),
            (
                "Nullable[ System.Management.Automation.SwitchParameter ]",
                None,
            ),
        ] {
            assert_eq!(ps_to_ts(ty).as_deref(), expected, "{ty}");
        }
    }

    #[test]
    fn functions_reading_psboundparameters_stay_in_powershell() {
        let fns = exports(
            "Values.psm1",
            "function Test-Unbraced { param([Nullable[int]]$Value) $PSBoundParameters.ContainsKey('Value') }\n\
             function Test-Braced { param([Nullable[int]]$Value) ${PSBoundParameters}.ContainsKey('Value') }\n\
             function Test-Copy { param([Nullable[int]]$Value) $PSBoundParametersCopy.ContainsKey('Value') }\n\
             function Test-Braced-Copy { param([Nullable[int]]$Value) ${PSBoundParametersX}.ContainsKey('Value') }\n\
             function Test-Args { ${args} }\n\
             function Test-Local { $local:PSBoundParameters.ContainsKey('Value') }\n\
             function Test-Local-Braced-Args { ${LOCAL:args} }\n\
             function Test-Private { $PrIvAtE:PSCmdlet }\n\
             function Test-Global-Args { $global:args }\n\
             function Test-Script-Args { $script:args }\n\
             function Test-Splat { param([Nullable[int]]$Value) Forward @PSBoundParameters }\n\
             function Test-Args-Splat { Forward @args }",
        );
        for name in [
            "Test-Unbraced",
            "Test-Braced",
            "Test-Local",
            "Test-Local-Braced-Args",
            "Test-Private",
            "Test-Splat",
            "Test-Args-Splat",
        ] {
            assert_eq!(
                find(&fns, name).blocker.as_deref(),
                Some("reads `$PSCmdlet`, `$args` or `$PSBoundParameters`"),
                "{name}"
            );
        }
        for name in ["Test-Copy", "Test-Braced-Copy"] {
            assert_eq!(find(&fns, name).blocker, None, "{name}");
        }
        for (name, reason) in [
            (
                "Test-Global-Args",
                "uses state outside its arguments (`$global:`): a port would own a second copy",
            ),
            (
                "Test-Script-Args",
                "uses state outside its arguments (`$script:`): a port would own a second copy",
            ),
        ] {
            assert_eq!(find(&fns, name).blocker.as_deref(), Some(reason), "{name}");
        }
        assert_eq!(
            find(&fns, "Test-Args").blocker.as_deref(),
            Some("reads `$PSCmdlet`, `$args` or `$PSBoundParameters`")
        );
    }

    #[test]
    fn nullable_blocked_value_types_keep_the_specific_reason() {
        let fns = exports(
            "Values.psm1",
            "function Get-Price { param([Nullable[decimal]]$Value) $Value }\n\
             function Get-Code { param([System.Nullable[[char]]]$Value) $Value }",
        );
        assert_eq!(
            find(&fns, "Get-Price").blocker.as_deref(),
            Some(
                "takes `$Value` (`[Nullable[decimal]]`), a 128-bit decimal no JSON number keeps exactly"
            )
        );
        assert_eq!(
            find(&fns, "Get-Code").blocker.as_deref(),
            Some("takes `$Value` (`[System.Nullable[[char]]]`), a UTF-16 code unit")
        );
        assert_eq!(
            parameter_blocker("Value", "Nullable[decimal][]"),
            "takes `$Value` (`[Nullable[decimal][]]`), a 128-bit decimal no JSON number keeps exactly"
        );
        assert_eq!(
            parameter_blocker("Value", "decimal[][]"),
            "takes `$Value` (`[decimal[][]]`), a 128-bit decimal no JSON number keeps exactly"
        );
    }

    #[test]
    fn char_parameters_stay_in_powershell() {
        for ty in ["char", "System.Char", "char[]"] {
            let text = format!("function Get-Code {{ param([{ty}]$C) return [int]$C }}");
            let fns = exports("Text.psm1", &text);
            assert_eq!(
                find(&fns, "Get-Code").blocker,
                Some(format!("takes `$C` (`[{ty}]`), a UTF-16 code unit"))
            );
        }

        let fns = exports(
            "Text.psm1",
            "function Get-Text { param([string]$Text) $Text }",
        );
        let export = find(&fns, "Get-Text");
        assert_eq!(export.blocker, None);
        assert_eq!(export.params[0].ts_type, "string");
    }

    #[test]
    fn decimal_and_uint64_stay_in_powershell_with_the_csharp_reasons() {
        let text = "function Add-Tax {\n    param([decimal]$Amount, [decimal]$Rate)\n    return $Amount * (1 + $Rate)\n}\n\nfunction Get-Next {\n    param([uint64]$Id)\n    return $Id + 1\n}\n\nfunction Get-Big {\n    param([System.UInt64[]]$Ids)\n    $Ids\n}\n\nfunction Get-Half {\n    param([uint32]$N, [double]$X, [single]$Y)\n    $N / 2\n}\n";
        let fns = exports("Money.psm1", text);
        assert_eq!(
            find(&fns, "Add-Tax").blocker.as_deref(),
            Some("takes `$Amount` (`[decimal]`), a 128-bit decimal no JSON number keeps exactly")
        );
        assert_eq!(
            find(&fns, "Get-Next").blocker.as_deref(),
            Some("takes `$Id` (`[uint64]`), wider than a JSON-safe integer")
        );
        assert_eq!(
            find(&fns, "Get-Big").blocker.as_deref(),
            Some("takes `$Ids` (`[System.UInt64[]]`), wider than a JSON-safe integer")
        );
        let half = find(&fns, "Get-Half");
        assert!(half.blocker.is_none(), "{:?}", half.blocker);
        let types: Vec<&str> = half.params.iter().map(|p| p.ts_type.as_str()).collect();
        assert_eq!(types, ["int", "number", "number"]);
    }

    #[test]
    fn imports_and_risks() {
        let text = "using module ./Other.psm1\n. \"$PSScriptRoot/Helpers.ps1\"\nImport-Module PSReadLine\nImport-Module Pester\nfunction F {\n    param([string]$a)\n    if ($a -eq 'x') { $null }\n    $h = @{ a = 1 }\n    $a -replace '(?<=a)b', 'c'\n    $a\n}\n";
        let facts = scan(text);
        let specs: Vec<&str> = facts.imports.iter().map(|i| i.specifier.as_str()).collect();
        assert_eq!(
            specs,
            ["./Other.psm1", "./Helpers.ps1", "PSReadLine", "Pester"]
        );
        for risk in [
            Risk::CaseInsensitive,
            Risk::NullReferences,
            Risk::UnorderedIteration,
            Risk::RegexSyntax,
            Risk::PipelineOutput,
        ] {
            assert!(
                facts.risks.contains_key(&risk),
                "{risk:?}: {:?}",
                facts.risks
            );
        }
    }

    #[test]
    fn marked_operator_variants_keep_their_regex_and_case_risks() {
        let risks = |body: &str| scan(&format!("function F($s, $p) {{ {body} }}\n")).risks;
        for op in ["-cmatch", "-imatch", "-cnotmatch", "-inotmatch"] {
            let r = risks(&format!("$s {op} '(?<=a)b'"));
            assert!(r.contains_key(&Risk::RegexSyntax), "{op}: {r:?}");
        }
        for op in ["-creplace", "-ireplace", "-csplit", "-isplit"] {
            let r = risks(&format!("$s {op} $p"));
            assert!(r.contains_key(&Risk::DynamicRegex), "{op}: {r:?}");
        }
        assert!(risks("$s -creplace $p, 'replacement'").contains_key(&Risk::DynamicRegex));
        for op in ["-ieq", "-ilike", "-icontains"] {
            let r = risks(&format!("$s {op} 'a'"));
            assert!(r.contains_key(&Risk::CaseInsensitive), "{op}: {r:?}");
        }
        for op in ["-ceq", "-clike", "-ccontains"] {
            let r = risks(&format!("$s {op} 'a'"));
            assert!(!r.contains_key(&Risk::CaseInsensitive), "{op}: {r:?}");
        }
    }

    #[test]
    fn a_here_string_inside_the_module_list_keeps_the_next_name() {
        let text = "@{\n    ModuleVersion = '1.0'\n    RequiredModules = @(\n@'\nPester\n'@\n 'PSReadLine'\n    )\n}\n";
        let modules = required_modules(text);
        assert!(modules.iter().any(|m| m == "PSReadLine"), "{modules:?}");
        assert!(modules.iter().all(|m| m != "OldModule"), "{modules:?}");
    }

    #[test]
    fn doubled_delimiters_retain_the_original_quote_family() {
        let text = r#"@{ RequiredModules = @('A’’B', 'A''C', "D`"E", "F’G", 'H`I') }"#;
        assert_eq!(required_modules(text), ["A’B", "A'C", "D\"E", "F’G", "H`I"]);
    }

    #[test]
    fn typographic_quotes_inside_names_are_data() {
        let text = r#"@{ RequiredModules = @("A’B", ‘C“D’, “Café”, "'quoted'") }"#;
        assert_eq!(required_modules(text), ["A’B", "C“D", "Café", "'quoted'"]);
    }

    #[test]
    fn a_manifest_names_its_required_modules() {
        let text = "@{\n    ModuleVersion = '1.0'\n    RequiredModules = @('PSReadLine', @{ ModuleName = 'Pester'; ModuleVersion = '5.0' })\n}\n";
        assert_eq!(required_modules(text), ["PSReadLine", "Pester"]);
    }

    #[test]
    fn discovery_reads_a_utf16_manifest() {
        static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "rust-anything-powershell-utf16-manifest-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let manifest = "@{ ModuleVersion = '1.0'; RequiredModules = @('PSReadLine', 'Pester') }";
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(manifest.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(root.join("TextTools.psd1"), bytes).unwrap();

        let workspace = discover(&root).unwrap();
        let package = workspace
            .packages
            .iter()
            .find(|p| p.dir.is_empty())
            .unwrap();
        assert_eq!(package.name, "TextTools");
        assert_eq!(package.deps, ["PSReadLine", "Pester"]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_commented_manifest_line_does_not_replace_the_real_list() {
        let text = "@{\n    ModuleVersion = '1.0'\n    # RequiredModules = @('OldModule')\n    <# RequiredModules = @('BlockModule') #>\n    RequiredModules = @('Pester')\n}\n";
        assert_eq!(required_modules(text), ["Pester"]);
    }

    #[test]
    fn a_commented_required_modules_example_is_not_the_manifest_property() {
        let text =
            "@{\n    # RequiredModules = @('OldModule')\n    RequiredModules = @('Pester')\n}\n";
        assert_eq!(required_modules(text), ["Pester"]);
        let text = "@{ ModuleVersion = '1.0'; RequiredModules = @('Pester') }\n";
        assert_eq!(required_modules(text), ["Pester"]);
        assert!(required_modules("@{\n    # RequiredModules = @('OldModule')\n}\n").is_empty());
        let text = "# header\r@{\rModuleVersion = '1.0'\rRequiredModules = @('Pester')\r}";
        assert_eq!(required_modules(text), ["Pester"]);
    }

    #[test]
    fn smart_quotes_hide_a_comment_after_an_apostrophe() {
        let text = "@{\n    ModuleVersion = '1.0'\n    Description = \u{201c}Bob's module\u{201d}\n    RequiredModules = @(\n        # 'OldModule'\n        'Pester'\n    )\n}\n";
        assert_eq!(required_modules(text), ["Pester"]);
    }

    #[test]
    fn a_here_string_hides_a_comment_after_an_apostrophe() {
        let text = "@{\n    ModuleVersion = '1.0'\n    Description = @'\nIt's useful.\n'@\n    RequiredModules = @(\n        'Pester',\n        # 'OldModule'\n        'PSReadLine'\n    )\n}\n";
        assert_eq!(required_modules(text), ["Pester", "PSReadLine"]);
    }

    #[test]
    fn a_lone_carriage_return_ends_a_comment() {
        let text = "@{\rModuleVersion = '1.0'\r# note\rRequiredModules = @('Pester')\r}\r";
        assert_eq!(required_modules(text), ["Pester"]);
    }

    #[test]
    fn a_double_here_string_keeps_quotes_literal() {
        let text = "@{\n    ModuleVersion = '1.0'\n    Description = @\"\nA \u{201c}quoted\u{201d} \"value\".\n\"@\n    RequiredModules = @(\n        # 'OldModule'\n        'Pester'\n    )\n}\n";
        assert_eq!(required_modules(text), ["Pester"]);
    }

    #[test]
    fn a_hash_inside_a_module_name_is_not_a_comment() {
        let text = "@{\n    ModuleVersion = '1.0'\n    RequiredModules = @('A#B')\n}\n";
        assert_eq!(required_modules(text), ["A#B"]);
    }

    #[test]
    fn a_cr_only_manifest_can_comment_inside_required_modules() {
        let text =
            "# RequiredModules = @('Pester')\rRequiredModules = @(\r# explanation\r'Pester'\r)";
        assert_eq!(required_modules(text), ["Pester"]);
    }

    #[test]
    fn many_required_modules_mentions_on_a_comment_line_are_ignored() {
        let mut text = "# ".to_string();
        text.push_str(&"RequiredModules ".repeat(5_000));
        text.push_str("\nRequiredModules = @('Pester')\n");
        assert_eq!(required_modules(&text), ["Pester"]);
    }

    #[test]
    fn required_modules_ignores_quoted_examples_and_comments_after_here_strings() {
        let text = r##"@{
    Description = “Bob's module. RequiredModules = @('OldModule')”
    Notes = @'
It's useful.
'@
    Author = @"
A "quote" and # inside.
"@
    PrivateData = @{ RequiredModules = @('Nested') }
    'RequiredModules' = @(
        'Pester',
        # 'OldModule'
        @{ ModuleName = 'P#S'; ModuleVersion = '5.0' }
    )
}"##;
        assert_eq!(required_modules(text), ["Pester", "P#S"]);
    }

    fn local(spec: &str) -> Option<String> {
        local_path(spec)
    }

    #[test]
    fn local_path_reads_script_root_and_dot_forms() {
        assert_eq!(local("$PSScriptRoot/x.ps1").as_deref(), Some("./x.ps1"));
        assert_eq!(local("${PSScriptRoot}\\x.ps1").as_deref(), Some("./x.ps1"));
        assert_eq!(local(".\\x.ps1").as_deref(), Some("./x.ps1"));
        assert_eq!(local("./lib/x.ps1").as_deref(), Some("./lib/x.ps1"));
        assert_eq!(
            local("$PSScriptRoot\\lib\\x.ps1").as_deref(),
            Some("./lib/x.ps1")
        );
    }

    #[test]
    fn local_path_ignores_case_quotes_and_spaces() {
        assert_eq!(local("$psscriptroot/x.ps1").as_deref(), Some("./x.ps1"));
        assert_eq!(local("$PSSCRIPTROOT\\x.ps1").as_deref(), Some("./x.ps1"));
        assert_eq!(local("'.\\x.ps1'").as_deref(), Some("./x.ps1"));
        assert_eq!(local("\"$PSScriptRoot/x.ps1\"").as_deref(), Some("./x.ps1"));
        assert_eq!(local("  ./x.ps1  ").as_deref(), Some("./x.ps1"));
    }

    #[test]
    fn local_path_keeps_parent_paths() {
        assert_eq!(local("../x.ps1").as_deref(), Some("../x.ps1"));
        assert_eq!(local("..\\x.ps1").as_deref(), Some("../x.ps1"));
        assert_eq!(local("'../lib/x.ps1'").as_deref(), Some("../lib/x.ps1"));
    }

    #[test]
    fn local_path_rejects_modules_absolute_and_built_paths() {
        assert_eq!(local("Pester"), None);
        assert_eq!(local("C:\\x.ps1"), None);
        assert_eq!(local("/usr/x.ps1"), None);
        assert_eq!(local("x.ps1"), None);
        assert_eq!(local(""), None);
        assert_eq!(local("$PSScriptRoot/$name.ps1"), None);
        assert_eq!(local("$PSScriptRoot/$(Get-Name).ps1"), None);
        assert_eq!(local("./(Join-Path a b)"), None);
    }

    #[test]
    fn function_list_handles_multiline_arrays_colon_syntax_and_spaced_commas() {
        for first in ["'Get-Foo'", "Get-Foo", "@('Get-Foo')"] {
            for gap in [" <# note #> ", " `\r\n", " `\n"] {
                let args = format!("-Function {first}{gap}, 'Set-Bar'");
                assert_eq!(function_list(&args), ["Get-Foo", "Set-Bar"], "{args}");
            }
        }
        let module = "function Get-Public { 1 }\nExport-ModuleMember -Function @(' Get-* ')\n";
        assert!(exports("Tools.psm1", module).is_empty());
        let unpadded = module.replace(" Get-* ", "Get-*");
        assert_eq!(exports("Tools.psm1", &unpadded).len(), 1);
        assert_eq!(
            function_list("-Function @( 'Get-Foo', 'Set-Bar' )"),
            vec!["Get-Foo", "Set-Bar"]
        );
        assert_eq!(
            function_list("-Function @(\n    'Get-Foo'\n    # comment\n    'Set-Bar'\n) -Alias gf"),
            vec!["Get-Foo", "Set-Bar"]
        );
        assert_eq!(function_list("-Function:Get-Foo"), vec!["Get-Foo"]);
        assert_eq!(
            function_list("-Function:@('Get-Foo', 'Set-Bar') -Alias gf"),
            vec!["Get-Foo", "Set-Bar"]
        );
        assert_eq!(
            function_list("-Function 'Get-Foo' , 'Set-Bar' -Variable v"),
            vec!["Get-Foo", "Set-Bar"]
        );
        assert_eq!(
            function_list("-Alias gf -Function Get-Foo, Set-Bar"),
            vec!["Get-Foo", "Set-Bar"]
        );
        assert_eq!(
            function_list("-Function @('Get-Public'\n<#\n'Get-Private'\n#>\n)"),
            vec!["Get-Public"]
        );
        assert_eq!(function_list("-Function 'Get-*''*'"), vec!["Get-*'*"]);
        assert_eq!(function_list(r#"-Function "Get-*""*""#), vec![r#"Get-*"*"#]);
        assert_eq!(function_list("-Function Get#Foo"), vec!["Get#Foo"]);
    }

    #[test]
    fn discover_reads_utf16_psd1_manifests() {
        let manifest =
            "@{\n    ModuleVersion = '1.2.3'\n    RequiredModules = @('Pester', 'PSReadLine')\n}\n";
        let utf16le: Vec<u8> = [0xFFu8, 0xFE]
            .into_iter()
            .chain(manifest.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let utf16be: Vec<u8> = [0xFEu8, 0xFF]
            .into_iter()
            .chain(manifest.encode_utf16().flat_map(u16::to_be_bytes))
            .collect();

        for (label, bytes) in [("le", utf16le), ("be", utf16be)] {
            let root = std::env::temp_dir()
                .join(format!("ra-ps-utf16-psd1-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("MyTools.psd1"), &bytes).unwrap();
            std::fs::write(root.join("MyTools.psm1"), "function Get-Demo { 1 }\n").unwrap();

            let ws = discover(&root).unwrap();
            let _ = std::fs::remove_dir_all(&root);

            assert_eq!(
                ws.packages.len(),
                1,
                "utf16{label} manifest should be discovered"
            );
            assert_eq!(ws.packages[0].name, "MyTools");
            assert_eq!(ws.packages[0].deps, vec!["Pester", "PSReadLine"]);
        }
    }

    #[test]
    fn discover_deduplicates_non_adjacent_and_merged_manifest_deps() {
        let root = crate::app::temp_dir("ps-dedup-deps").unwrap();
        std::fs::write(
            root.join("First.psd1"),
            "@{\n    ModuleVersion = '1.0.0'\n    RequiredModules = @('Az.Accounts', 'Pester', 'az.accounts')\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Second.psd1"),
            "@{\n    ModuleVersion = '1.0.0'\n    RequiredModules = @('pester', 'PSReadLine')\n}\n",
        )
        .unwrap();

        let ws = discover(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(ws.packages.len(), 1);
        assert_eq!(ws.packages[0].deps.len(), 3);
        assert!(
            ws.packages[0]
                .deps
                .iter()
                .any(|d| d.eq_ignore_ascii_case("Az.Accounts"))
        );
        assert!(
            ws.packages[0]
                .deps
                .iter()
                .any(|d| d.eq_ignore_ascii_case("Pester"))
        );
        assert!(
            ws.packages[0]
                .deps
                .iter()
                .any(|d| d.eq_ignore_ascii_case("PSReadLine"))
        );
    }

    #[test]
    fn filter_manifest_matches_root_module_without_psm1_extension() {
        let root = crate::app::temp_dir("ps-root-module-stem").unwrap();
        let module_src = "function Get-Alpha { 1 }\nfunction Get-Beta { 2 }\nfunction Get-Gamma { 3 }\nfunction Get-Éclair { 4 }\n";
        std::fs::write(root.join("MyTools.psm1"), module_src).unwrap();
        std::fs::write(
            root.join("MyTools.psd1"),
            "@{\n    ModuleVersion = '1.0.0'\n    RootModule = './MyTools'\n    FunctionsToExport = @('Get-[AB]*', 'Get-éclair')\n}\n",
        )
        .unwrap();

        let mut fns = exports("MyTools.psm1", module_src);
        filter_manifest(&root, "MyTools.psm1", &mut fns);
        let names: Vec<&str> = fns.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["Get-Alpha", "Get-Beta", "Get-Éclair"]);

        std::fs::write(
            root.join("MyTools.psd1"),
            "@{\n    ModuleVersion = '1.0.0'\n    RootModule = 'OtherModule'\n    FunctionsToExport = @('Get-Alpha')\n}\n",
        )
        .unwrap();
        let mut other_fns = exports("MyTools.psm1", module_src);
        filter_manifest(&root, "MyTools.psm1", &mut other_fns);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(other_fns.len(), 4);
        assert!(wildcard("Get-[a&&b]", "Get-a") && wildcard("Get-[a&&b]", "Get-b"));
        assert!(
            wildcard("Get-[a~~b]", "Get-a")
                && wildcard("Get-[a--b]", "Get-b")
                && wildcard("Get-[a-c]", "Get-b")
        );
    }

    #[test]
    fn scope_qualifiers_are_not_part_of_the_exported_command_name() {
        let source = "function ScRiPt:Get-Script { 1 }\n\
                      function global:Get-Global { 2 }\n\
                      function local:Get-Local { 3 }\n\
                      function private:Get-Private { 4 }\n\
                      function tool:Get-Thing { 5 }\n";
        let names: Vec<String> = exports("Scoped.psm1", source)
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(
            names,
            [
                "Get-Script",
                "Get-Global",
                "Get-Local",
                "Get-Private",
                "tool:Get-Thing"
            ]
        );

        let root = crate::app::temp_dir("ps-scoped-function-name").unwrap();
        std::fs::write(root.join("Scoped.psm1"), source).unwrap();
        std::fs::write(
            root.join("Scoped.psd1"),
            "@{\n    ModuleVersion = '1.0.0'\n    RootModule = 'Scoped.psm1'\n    \
             FunctionsToExport = @('Get-Script', 'Get-Global', 'Get-Local', 'Get-Private')\n}\n",
        )
        .unwrap();
        let report = crate::analyze::analyze_lang(&root, crate::lang::Lang::Powershell).unwrap();
        let unit = report
            .units
            .iter()
            .find(|unit| unit.files.iter().any(|file| file == "Scoped.psm1"))
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!((unit.exports, unit.bridgeable), (4, 4), "{unit:?}");
    }
}
