use std::collections::{HashMap, HashSet};
use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrayExpressionElement, BindingPattern, Declaration, ExportDefaultDeclarationKind,
    Expression, ImportDeclarationSpecifier, ObjectPropertyKind, Statement, VariableDeclaration,
};
use oxc_parser::Parser;
use oxc_span::SourceType;
use serde::Serialize;

use crate::bridge::Manifest;
use crate::lang::Lang;
use crate::ts::exports::{commonjs_of, exports_a_named_object, replaced_exports};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LeftOut {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub reason: String,
    pub constant: bool,
    #[serde(skip)]
    pub conditional: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Account {
    pub left_out: Vec<LeftOut>,
    pub unlisted: Vec<String>,
    /// Python functions and classes that look public but that the module's `__all__` leaves out,
    /// each with its place.
    pub outside_all: Vec<String>,
}

impl Account {
    pub fn functions(&self) -> impl Iterator<Item = &LeftOut> {
        self.left_out.iter().filter(|l| !l.constant)
    }

    pub fn constants(&self) -> Option<String> {
        let names: Vec<String> = self
            .left_out
            .iter()
            .filter(|l| l.constant)
            .map(|l| format!("`{}`", l.name))
            .collect();
        (!names.is_empty()).then(|| names.join(", "))
    }

    fn outside_all(&self) -> Option<String> {
        (!self.outside_all.is_empty()).then(|| {
            format!(
                "Not ported, because `__all__` leaves them out: {}",
                self.outside_all.join(", ")
            )
        })
    }

    pub fn notes(&self, lang: Lang) -> Vec<String> {
        let mut notes = Vec::new();
        let functions = listed(self.functions());
        if !functions.is_empty() {
            notes.push(format!("Not ported and not listed as kept: {functions}."));
        }
        if let Some(constants) = self.constants() {
            notes.push(format!(
                "Constants are not ported: {constants}. Read them from the original."
            ));
        }
        if let Some(outside) = self.outside_all() {
            notes.push(format!("{outside}. To bridge one, add it to `__all__`."));
        }
        if !self.unlisted.is_empty() {
            notes.push(format!(
                "Whether the original exports more is unknown: {}.",
                self.unlisted.join("; ")
            ));
        }
        if let Some(limit) = crate::obligations::export_limit(lang) {
            notes.push(format!("The original may export more: {limit}."));
        }
        notes
    }
}

fn targets(lang: Lang, file: &str, module: &str) -> Vec<String> {
    if lang != Lang::Python {
        return crate::obligations::import_candidates(file, module);
    }
    let name = module.trim_start_matches('.');
    let dots = module.len() - name.len();
    let mut folders: Vec<&str> = file.split('/').collect();
    if dots == 0 || dots > folders.len() {
        return Vec::new();
    }
    folders.truncate(folders.len() - dots);
    folders.extend(name.split('.').filter(|part| !part.is_empty()));
    let base = folders.join("/");
    vec![
        format!("{base}.py"),
        format!("{base}/__init__.py")
            .trim_start_matches('/')
            .to_string(),
    ]
}

pub fn account(root: &Path, lang: Lang, named: &[(&str, &str)], files: &[String]) -> Account {
    let mut out = Account::default();
    if !matches!(lang, Lang::Ts | Lang::Python) {
        return out;
    }
    let slashed = |file: &str| file.replace('\\', "/");
    let named: HashSet<(String, &str)> = named
        .iter()
        .map(|(file, name)| (slashed(file), *name))
        .collect();
    let files: Vec<&String> = files
        .iter()
        .filter(|f| ![".vue", ".svelte", ".astro"].iter().any(|e| f.ends_with(e)))
        .collect();
    for file in files.iter().copied() {
        let Some((text, _)) = crate::analyze::read_source(&root.join(file)) else {
            out.unlisted
                .push(format!("{file}: the file could not be read"));
            continue;
        };
        let text = crate::recording::strip_enable_blocks(text);
        if lang == Lang::Python {
            out.outside_all.extend(
                crate::lang::python::outside_dunder_all(&text)
                    .into_iter()
                    .filter(|(name, _)| !named.contains(&(slashed(file), name.as_str())))
                    .map(|(name, line)| format!("`{name}` ({file}:{line})")),
            );
        }
        let mut read = crate::obligations::file_exports(root, lang, file, &text);
        let shapes = match lang {
            Lang::Python => python_shapes(&text),
            _ => {
                let found = ts_shapes(file, &text);
                read.named
                    .retain(|e| e.name != "__esModule" && !found.gone.contains(&e.name));
                for (name, line) in found.commonjs {
                    if !read.named.iter().any(|e| e.name == name) {
                        read.named.push(crate::obligations::FileExport {
                            name,
                            line,
                            detail: None,
                        });
                    }
                }
                found.shapes
            }
        };
        let mut seen = HashSet::new();
        for export in read.named {
            let head = if shapes.contains_key(&export.name) {
                export.name.as_str()
            } else {
                export.name.split('.').next().unwrap_or(&export.name)
            };
            if named.contains(&(slashed(file), export.name.as_str()))
                || named.contains(&(slashed(file), head))
                || !seen.insert(head.to_string())
            {
                continue;
            }
            let shape = shapes.get(head);
            let ported_there = matches!(shape, Some(Shape::From { module, name })
                if targets(lang, file, module)
                    .into_iter()
                    .any(|target| named.contains(&(target, name.as_str()))));
            if ported_there && matches!(shape, Some(Shape::From { name, .. }) if name == head) {
                continue;
            }
            let (reason, constant) = match shape {
                Some(Shape::From { module, name }) if ported_there => (
                    format!("another name for `{name}` of `{module}`, which has its own entry"),
                    false,
                ),
                Some(shape) => shape.reason(),
                None => (unread(export.detail.as_deref()), false),
            };
            out.left_out.push(LeftOut {
                name: head.to_string(),
                file: file.clone(),
                line: export.line,
                reason,
                constant: constant || export.detail.as_deref() == Some("enum"),
                conditional: export.detail.as_deref() == Some("conditional value"),
            });
        }
        for (line, module) in read.stars {
            if !targets(lang, file, &module)
                .iter()
                .any(|target| files.contains(&target))
            {
                out.unlisted.push(format!(
                    "{file}:{line}: every export of `{module}` is exported again, and that file \
                     is not part of this unit"
                ));
            }
        }
        out.unlisted.extend(
            read.unresolved
                .into_iter()
                .map(|(line, reason)| format!("{file}:{line}: {reason}")),
        );
    }
    out
}

fn of_the_unit(lang: Lang, name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    match lang {
        Lang::Python => {
            extension == "py"
                && !stem.starts_with("test_")
                && !stem.ends_with("_test")
                && !matches!(stem, "conftest" | "setup" | "__main__")
        }
        Lang::Ts => {
            matches!(
                extension,
                "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"
            ) && ![".d", ".test", ".spec", ".config", ".stories", ".bench"]
                .iter()
                .any(|end| stem.ends_with(end))
        }
        _ => false,
    }
}

pub fn of_crate(manifest: &Manifest) -> Account {
    let named: Vec<(&str, &str)> = manifest
        .exports
        .iter()
        .map(|f| (f.file.as_str(), f.name.as_str()))
        .chain(
            manifest
                .classes
                .iter()
                .map(|c| (c.file.as_str(), c.name.as_str())),
        )
        .chain(
            manifest
                .js_only
                .iter()
                .map(|j| (j.file.as_str(), j.name.as_str())),
        )
        .collect();
    let mut files: Vec<String> = named
        .iter()
        .map(|(file, _)| file.to_string())
        .filter(|f| !f.is_empty())
        .collect();
    let unit = manifest.root.join(&manifest.unit);
    if unit.is_file() {
        files.push(manifest.unit.clone());
    }
    for entry in std::fs::read_dir(&unit).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if of_the_unit(manifest.language, &name) && entry.path().is_file() {
            files.push(match manifest.unit.trim_matches(['.', '/']) {
                "" => name,
                folder => format!("{folder}/{name}"),
            });
        }
    }
    files.sort_unstable();
    files.dedup();
    account(&manifest.root, manifest.language, &named, &files)
}

pub fn gate_note(manifest: &Manifest) -> Option<String> {
    let account = of_crate(manifest);
    let missing = listed(account.functions());
    let outside = account.outside_all();
    if missing.is_empty() && account.unlisted.is_empty() && outside.is_none() {
        return None;
    }
    let mut note = format!(
        "exports: {} ported, {} kept in the original, {} not accounted for",
        manifest.exports.len() + manifest.classes.len(),
        manifest.js_only.len(),
        account.functions().count()
    );
    if !missing.is_empty() {
        note.push_str(&format!(
            ": {missing}. The port does not have {}, and nothing else here says so. To list what \
             stays, or to port it, run `rust-anything bridge <root> {} --out <new folder>` and \
             copy src/port.rs into it",
            if account.functions().count() == 1 {
                "it"
            } else {
                "them"
            },
            manifest.unit
        ));
    }
    if !account.unlisted.is_empty() {
        note.push_str(&format!(
            "; there may be more, unknown: {}",
            account.unlisted.join("; ")
        ));
    }
    if let Some(outside) = outside {
        note.push_str(&format!(". {outside}"));
    }
    Some(note)
}

pub fn package_notes(manifest: &Manifest) -> Vec<String> {
    let account = of_crate(manifest);
    let kept = manifest
        .js_only
        .iter()
        .map(|j| format!("`{}` ({})", j.name, j.reason));
    let functions: Vec<String> = kept
        .chain(
            account
                .functions()
                .map(|l| format!("`{}` ({})", l.name, l.reason)),
        )
        .collect();
    let mut notes = Vec::new();
    if !functions.is_empty() {
        notes.push(format!(
            "Not in the package, although the original exports {}: {}. Callers that use {} need \
             the original.",
            if functions.len() == 1 { "it" } else { "them" },
            functions.join(", "),
            if functions.len() == 1 { "it" } else { "them" },
        ));
    }
    if let Some(constants) = account.constants() {
        notes.push(format!("Constants not in the package: {constants}."));
    }
    if !account.unlisted.is_empty() {
        notes.push(format!(
            "Whether the original exports more is unknown: {}.",
            account.unlisted.join("; ")
        ));
    }
    notes
}

fn listed<'a>(left: impl Iterator<Item = &'a LeftOut>) -> String {
    left.map(|l| format!("`{}` ({}:{}, {})", l.name, l.file, l.line, l.reason))
        .collect::<Vec<_>>()
        .join(", ")
}

const A_FUNCTION: &str = "a function";
const A_CLASS: &str = "a class";

pub fn kept_reason(left: &LeftOut) -> String {
    if left.reason == A_FUNCTION || left.reason == A_CLASS {
        format!("{}, exported in a way `bridge` does not read", left.reason)
    } else {
        left.reason.clone()
    }
}

fn unread(detail: Option<&str>) -> String {
    match detail {
        Some("class") => "a class `bridge` does not read".into(),
        Some("conditional value") => "defined only under a condition".into(),
        Some("listed in __all__") => "listed in `__all__`, and not defined in the file".into(),
        Some(detail) if detail.starts_with("re-export") => detail.to_string(),
        _ => "exported in a way `bridge` does not read".into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    Constant,
    Other(String),
    From { module: String, name: String },
}

impl Shape {
    fn reason(&self) -> (String, bool) {
        match self {
            Shape::Constant => ("a value, not a function".into(), true),
            Shape::Other(reason) => (reason.clone(), false),
            Shape::From { module, name } if name == "=" => (
                format!("whatever `{module}` exports: bridge that file"),
                false,
            ),
            Shape::From { module, name } if name == "*" => (
                format!("everything `{module}` exports, as one object"),
                false,
            ),
            Shape::From { module, name } => (
                format!("`{name}` of `{module}`, exported again: bridge that file"),
                false,
            ),
        }
    }

    fn other(reason: impl Into<String>) -> Self {
        Shape::Other(reason.into())
    }
}

#[derive(Default)]
struct Locals<'b, 'a> {
    map: HashMap<String, Bound<'b, 'a>>,
    known: std::cell::RefCell<HashMap<(String, usize), Shape>>,
}

enum Bound<'b, 'a> {
    Value(&'b Expression<'a>),
    Shape(Shape),
}

const MAX_HOPS: usize = 16;

struct TsExports {
    shapes: HashMap<String, Shape>,
    commonjs: Vec<(String, u32)>,
    gone: Vec<String>,
}

fn ts_shapes(path: &str, source: &str) -> TsExports {
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    let mut locals = Locals::default();
    let mut exported: Vec<(String, Bound)> = Vec::new();
    let mut names: Vec<(String, String)> = Vec::new();
    for statement in &ret.program.body {
        match statement {
            Statement::ImportDeclaration(import) => {
                let module = import.source.value.display().to_string();
                for spec in import.specifiers.iter().flatten() {
                    let (local, name) = match spec {
                        ImportDeclarationSpecifier::ImportSpecifier(s) => {
                            (s.local.name.to_string(), s.imported.name().to_string())
                        }
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                            (s.local.name.to_string(), "default".to_string())
                        }
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                            (s.local.name.to_string(), "*".to_string())
                        }
                    };
                    let module = module.clone();
                    locals
                        .map
                        .insert(local, Bound::Shape(Shape::From { module, name }));
                }
            }
            Statement::ExportFromDeclaration(export) => {
                let module = export.source.value.display().to_string();
                for spec in &export.specifiers {
                    let shape = Shape::From {
                        module: module.clone(),
                        name: spec.local.name().to_string(),
                    };
                    exported.push((spec.exported.name().to_string(), Bound::Shape(shape)));
                }
            }
            Statement::ExportNamedDeclaration(export) => {
                for spec in &export.specifiers {
                    names.push((
                        spec.exported.name().to_string(),
                        spec.local.name().to_string(),
                    ));
                }
            }
            Statement::ExportDeclaration(export) => {
                for name in declare(&export.declaration, &mut locals.map) {
                    names.push((name.clone(), name));
                }
            }
            Statement::ExportDefaultDeclaration(export) => {
                let bound = match &export.declaration {
                    ExportDefaultDeclarationKind::ClassDeclaration(_) => {
                        Bound::Shape(Shape::other("a class exported as the default"))
                    }
                    other => match other.as_expression() {
                        Some(value) => Bound::Value(value),
                        None => continue,
                    },
                };
                exported.push(("default".into(), bound));
            }
            Statement::TSExportAssignment(export) => {
                exported.push(("default".into(), Bound::Value(&export.expression)));
            }
            Statement::VariableDeclaration(vars) => {
                declare_variables(vars, &mut locals.map);
            }
            Statement::FunctionDeclaration(f) => {
                if let Some(id) = &f.id {
                    locals
                        .map
                        .insert(id.name.to_string(), Bound::Shape(Shape::other(A_FUNCTION)));
                }
            }
            Statement::ClassDeclaration(c) => {
                if let Some(id) = &c.id {
                    locals
                        .map
                        .insert(id.name.to_string(), Bound::Shape(Shape::other(A_CLASS)));
                }
            }
            Statement::TSEnumDeclaration(e) => {
                locals
                    .map
                    .insert(e.id.name.to_string(), Bound::Shape(Shape::Constant));
            }
            _ => {}
        }
    }
    let mut out = HashMap::new();
    for (name, local) in names {
        let shape = local_shape(&local, &locals, 0);
        out.insert(name, shape);
    }
    for (name, bound) in exported {
        let shape = match &bound {
            Bound::Value(value) => shape_of(value, &locals, 0),
            Bound::Shape(shape) => shape.clone(),
        };
        out.insert(name, shape);
    }
    let mut gone = replaced_exports(&ret.program);
    if exports_a_named_object(&ret.program) {
        gone.push("default".into());
    }
    let mut commonjs = Vec::new();
    for export in commonjs_of(&ret.program) {
        let line = source[..export.at as usize].matches('\n').count() as u32 + 1;
        commonjs.push((export.name.clone(), line));
        out.insert(export.name, shape_of(export.value, &locals, 0));
    }
    TsExports {
        shapes: out,
        commonjs,
        gone,
    }
}

fn declare<'b, 'a>(
    declaration: &'b Declaration<'a>,
    locals: &mut HashMap<String, Bound<'b, 'a>>,
) -> Vec<String> {
    let (name, shape) = match declaration {
        Declaration::VariableDeclaration(vars) => return declare_variables(vars, locals),
        Declaration::ClassDeclaration(c) => (
            c.id.as_ref().map(|id| id.name.to_string()),
            Shape::other(A_CLASS),
        ),
        Declaration::TSEnumDeclaration(e) => (Some(e.id.name.to_string()), Shape::Constant),
        Declaration::TSNamespaceDeclaration(ns) => {
            (Some(ns.id.name.to_string()), Shape::other("a namespace"))
        }
        _ => return Vec::new(),
    };
    let Some(name) = name else {
        return Vec::new();
    };
    locals.insert(name.clone(), Bound::Shape(shape));
    vec![name]
}

fn declare_variables<'b, 'a>(
    vars: &'b VariableDeclaration<'a>,
    locals: &mut HashMap<String, Bound<'b, 'a>>,
) -> Vec<String> {
    let mut names = Vec::new();
    for declarator in &vars.declarations {
        if let (BindingPattern::BindingIdentifier(id), Some(init)) =
            (&declarator.id, &declarator.init)
        {
            locals.insert(id.name.to_string(), Bound::Value(init));
            names.push(id.name.to_string());
            continue;
        }
        for id in declarator.id.get_binding_identifiers() {
            let shape = Shape::other("set when the module loads");
            locals.insert(id.name.to_string(), Bound::Shape(shape));
            names.push(id.name.to_string());
        }
    }
    names
}

fn local_shape(name: &str, locals: &Locals, hops: usize) -> Shape {
    match locals.map.get(name) {
        Some(Bound::Value(value)) if hops < MAX_HOPS => {
            let key = (name.to_string(), hops);
            if let Some(shape) = locals.known.borrow().get(&key) {
                return shape.clone();
            }
            let shape = shape_of(value, locals, hops + 1);
            locals.known.borrow_mut().insert(key, shape.clone());
            shape
        }
        Some(Bound::Shape(shape)) => shape.clone(),
        _ => Shape::other("set when the module loads"),
    }
}

fn shape_of(value: &Expression, locals: &Locals, hops: usize) -> Shape {
    match value.get_inner_expression() {
        Expression::StringLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::BigIntLiteral(_)
        | Expression::RegExpLiteral(_)
        | Expression::TemplateLiteral(_)
        | Expression::UnaryExpression(_)
        | Expression::BinaryExpression(_) => Shape::Constant,
        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => {
            Shape::other(A_FUNCTION)
        }
        Expression::ClassExpression(_) => Shape::other(A_CLASS),
        Expression::ArrayExpression(list) => {
            let holds_code = list.elements.iter().any(|e| match e {
                ArrayExpressionElement::Elision(_) => false,
                e => e.as_expression().is_none_or(|e| {
                    hops >= MAX_HOPS || shape_of(e, locals, hops + 1) != Shape::Constant
                }),
            });
            if holds_code {
                Shape::other("a list that can hold functions")
            } else {
                Shape::Constant
            }
        }
        Expression::ObjectExpression(object) => {
            let holds_code = object.properties.iter().any(|p| match p {
                ObjectPropertyKind::SpreadProperty(_) => true,
                ObjectPropertyKind::ObjectProperty(p) => {
                    hops >= MAX_HOPS || shape_of(&p.value, locals, hops + 1) != Shape::Constant
                }
            });
            if holds_code {
                Shape::other("an object that can hold functions")
            } else {
                Shape::Constant
            }
        }
        Expression::Identifier(id) if id.name == "undefined" => Shape::Constant,
        Expression::Identifier(id) => match local_shape(&id.name, locals, hops) {
            Shape::Other(reason) if reason == A_FUNCTION || reason == A_CLASS => {
                Shape::other(format!(
                    "the {} `{}`, exported in a way `bridge` does not port",
                    reason.trim_start_matches("a "),
                    id.name
                ))
            }
            shape => shape,
        },
        Expression::CallExpression(call) => called(call, locals, hops),
        Expression::NewExpression(new) => match &new.callee {
            Expression::Identifier(id)
                if matches!(id.name.as_str(), "Map" | "Set" | "Date" | "RegExp") =>
            {
                Shape::Constant
            }
            Expression::Identifier(id) => {
                Shape::other(format!("an object made by `new {}`", id.name))
            }
            _ => Shape::other("an object made by `new`"),
        },
        _ => Shape::other("set when the module loads"),
    }
}

fn called(call: &oxc_ast::ast::CallExpression, locals: &Locals, hops: usize) -> Shape {
    let first = call.arguments.first().and_then(Argument::as_expression);
    match (&call.callee, first) {
        (Expression::Identifier(id), Some(Expression::StringLiteral(module)))
            if id.name == "require" =>
        {
            Shape::From {
                module: module.value.display().to_string(),
                name: "=".into(),
            }
        }
        (Expression::Identifier(id), _) if id.name == "Symbol" => Shape::Constant,
        (Expression::StaticMemberExpression(m), Some(inner))
            if m.property.name == "freeze"
                && matches!(&m.object, Expression::Identifier(o) if o.name == "Object")
                && hops < MAX_HOPS =>
        {
            shape_of(inner, locals, hops + 1)
        }
        (Expression::Identifier(id), _) => Shape::other(made_by(&id.name)),
        (Expression::StaticMemberExpression(m), _) => Shape::other(made_by(&m.property.name)),
        _ => Shape::other("made by a call when the module loads, so it may be a function"),
    }
}

fn made_by(callee: &str) -> String {
    format!("made by calling `{callee}` when the module loads, so it may be a function")
}

const PYTHON_DATA: &[&str] = &[
    "TypeVar",
    "NewType",
    "ParamSpec",
    "frozenset",
    "set",
    "dict",
    "list",
    "tuple",
    "compile",
    "Decimal",
    "Path",
    "object",
    "getLogger",
    "float",
    "int",
    "str",
    "bytes",
];

fn python_shape(
    value: tree_sitter::Node,
    source: &str,
    known: &HashMap<String, Shape>,
    depth: usize,
) -> Shape {
    let text = |node: tree_sitter::Node| source[node.byte_range()].to_string();
    let all_data = |node: tree_sitter::Node| {
        depth < MAX_HOPS
            && crate::lang::syntax::named_children(node)
                .into_iter()
                .filter(|child| child.kind() != "comment")
                .all(|child| match child.kind() {
                    "identifier" => known.get(&text(child)) == Some(&Shape::Constant),
                    _ => python_shape(child, source, known, depth + 1) == Shape::Constant,
                })
    };
    match value.kind() {
        "string"
        | "concatenated_string"
        | "integer"
        | "float"
        | "true"
        | "false"
        | "none"
        | "ellipsis"
        | "unary_operator"
        | "binary_operator"
        | "comparison_operator"
        | "not_operator" => Shape::Constant,
        "parenthesized_expression" | "pair" if all_data(value) => Shape::Constant,
        "list" | "tuple" | "set" | "dictionary" | "expression_list" => {
            if all_data(value) {
                Shape::Constant
            } else {
                Shape::other("a collection that can hold functions")
            }
        }
        "subscript" => {
            let of = value.child_by_field_name("value").map(text);
            let of = of.as_deref().unwrap_or_default();
            let last = of.rsplit('.').next().unwrap_or(of);
            if matches!(
                last,
                "list" | "dict" | "tuple" | "set" | "frozenset" | "type" | "environ"
            ) || (last.starts_with(|c: char| c.is_ascii_uppercase())
                && last.contains(|c: char| c.is_ascii_lowercase()))
            {
                Shape::Constant
            } else {
                Shape::other("set when the module loads")
            }
        }
        "lambda" => Shape::other("a `lambda`"),
        "identifier" | "attribute" => Shape::other(format!("another name for `{}`", text(value))),
        "call" => {
            let callee = value.child_by_field_name("function").map(text);
            let callee = callee.as_deref().unwrap_or("a function");
            let last = callee.rsplit('.').next().unwrap_or(callee);
            if PYTHON_DATA.contains(&last) {
                Shape::Constant
            } else {
                Shape::other(made_by(last))
            }
        }
        _ => Shape::other("set when the module loads"),
    }
}

fn python_shapes(source: &str) -> HashMap<String, Shape> {
    let mut out = HashMap::new();
    let Some(tree) = crate::lang::python::parse(source) else {
        return out;
    };
    let text = |node: tree_sitter::Node| source[node.byte_range()].to_string();
    for statement in crate::lang::syntax::named_children(tree.root_node()) {
        if let "function_definition" | "class_definition" | "decorated_definition" =
            statement.kind()
        {
            let definition = statement
                .child_by_field_name("definition")
                .unwrap_or(statement);
            if let Some(name) = definition.child_by_field_name("name") {
                let kind = if definition.kind() == "class_definition" {
                    A_CLASS
                } else {
                    A_FUNCTION
                };
                out.insert(text(name), Shape::other(kind));
            }
            continue;
        }
        if statement.kind() != "expression_statement" {
            continue;
        }
        let Some(assignment) = crate::lang::syntax::named_children(statement)
            .into_iter()
            .find(|n| n.kind() == "assignment")
        else {
            continue;
        };
        let (Some(left), Some(right)) = (
            assignment.child_by_field_name("left"),
            assignment.child_by_field_name("right"),
        ) else {
            continue;
        };
        if left.kind() != "identifier" {
            continue;
        }
        let shape = python_shape(right, source, &out, 0);
        out.insert(text(left), shape);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crate_of(name: &str, unit: &str, source: &str, manifest: serde_json::Value) -> Account {
        let root = crate::app::temp_dir(name).unwrap();
        std::fs::write(root.join(unit), source).unwrap();
        let mut value = serde_json::json!({
            "schema": crate::bridge::SCHEMA, "root": root, "unit": unit,
            "crate_name": "demo", "exports": []
        });
        for (key, field) in manifest.as_object().unwrap() {
            value[key] = field.clone();
        }
        let account = of_crate(&serde_json::from_value(value).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
        account
    }

    fn shown(account: &Account) -> Vec<(&str, bool)> {
        account
            .left_out
            .iter()
            .map(|l| (l.name.as_str(), l.constant))
            .collect()
    }

    #[test]
    fn every_typescript_export_outside_the_manifest_is_named() {
        let account = crate_of(
            "gaps-ts",
            "a.ts",
            "import { memo } from './memo'\n\
             const one = (n: number) => n\n\
             export const two = memo(one)\n\
             export const alias = one\n\
             export const api = { one }\n\
             export const all = [one]\n\
             export const RATE = 2, LIST = [1], TABLE = Object.freeze({ a: 1 })\n\
             export enum Mode { A }\n\
             export namespace ns { export function f() { return 1 } }\n\
             export { memo }\n\
             export { one }\n\
             export default one\n\
             export type T = string\n",
            serde_json::json!({ "language": "ts", "kind": "napi",
                "js_only": [{ "name": "one", "file": "a.ts", "line": 2, "reason": "r" }] }),
        );
        assert_eq!(
            shown(&account),
            [
                ("two", false),
                ("alias", false),
                ("api", false),
                ("all", false),
                ("RATE", true),
                ("LIST", true),
                ("TABLE", true),
                ("Mode", true),
                ("ns", false),
                ("memo", false),
                ("default", false),
            ]
        );
        let reason = |n: &str| {
            let found = account.left_out.iter().find(|l| l.name == n).unwrap();
            found.reason.clone()
        };
        assert!(
            reason("two").contains("calling `memo`"),
            "{}",
            reason("two")
        );
        assert!(reason("memo").contains("`./memo`"), "{}", reason("memo"));
        assert!(reason("default").contains("`one`"), "{}", reason("default"));
    }

    #[test]
    fn a_relative_python_import_is_found_from_the_importing_file() {
        let of = |file: &str, module: &str| targets(Lang::Python, file, module);
        assert_eq!(
            of("pkg/__init__.py", ".b"),
            ["pkg/b.py", "pkg/b/__init__.py"]
        );
        assert_eq!(
            of("pkg/sub/a.py", "..x.y"),
            ["pkg/x/y.py", "pkg/x/y/__init__.py"]
        );
        assert_eq!(of("a.py", ".b")[0], "b.py");
        assert!(of("a.py", "...b").is_empty() && of("a.py", "json").is_empty());
    }

    #[test]
    fn every_python_export_outside_the_manifest_is_named() {
        let account = crate_of(
            "gaps-py",
            "a.py",
            "from functools import lru_cache\n\
             RATE = 2\n\
             def one(n):\n    return n\n\
             cached = lru_cache(one)\n\
             Alias = one\n\
             short = lambda n: n\n\
             _hidden = 1\n",
            serde_json::json!({ "language": "python", "kind": "pyo3",
                "js_only": [{ "name": "one", "file": "a.py", "line": 3, "reason": "r" }] }),
        );
        assert_eq!(
            shown(&account),
            [
                ("RATE", true),
                ("cached", false),
                ("Alias", false),
                ("short", false)
            ]
        );
    }

    #[test]
    fn python_data_is_a_constant_and_what_may_hold_code_is_not() {
        let shapes = python_shapes(
            "from typing import Dict\nRATE = 2\nNAMES = ['a', RATE]\nTABLE = {'a': (1, 2)}\n\
             Alias = Dict[str, int]\n_handlers = [lambda n: n]\nhandler = _handlers[0]\n\
             ROUTES = {'a': print}\nsquares = [f for f in ROUTES]\n",
        );
        let mut constant: Vec<&str> = shapes
            .iter()
            .filter(|(_, shape)| **shape == Shape::Constant)
            .map(|(name, _)| name.as_str())
            .collect();
        constant.sort_unstable();
        assert_eq!(constant, ["Alias", "NAMES", "RATE", "TABLE"]);
    }

    #[test]
    fn lists_of_lists_are_read_once() {
        let mut source = String::from("const a0 = 1\n");
        for n in 1..=7 {
            let inner = vec![format!("a{}", n - 1); 24].join(", ");
            source.push_str(&format!("const a{n} = [{inner}]\n"));
        }
        source.push_str("export { a7 }\n");
        let started = std::time::Instant::now();
        assert_eq!(ts_shapes("a.ts", &source).shapes["a7"], Shape::Constant);
        assert!(started.elapsed().as_secs() < 10);
    }

    #[test]
    fn a_dot_in_a_key_and_a_new_name_for_a_ported_function_are_reported() {
        let manifest = serde_json::json!({ "language": "ts", "kind": "napi" });
        let source = "const f = make()\nexports['api.v2'] = wrap(f)\n";
        let account = crate_of("gaps-dot", "a.js", source, manifest);
        assert_eq!(shown(&account), [("api.v2", false)]);

        let root = crate::app::temp_dir("gaps-alias").unwrap();
        std::fs::write(root.join("a.ts"), "export function f() { return 1 }\n").unwrap();
        let barrel = "export { f } from './a'\nexport { f as alias } from './a'\n";
        std::fs::write(root.join("index.ts"), barrel).unwrap();
        let files = ["a.ts".to_string(), "index.ts".to_string()];
        let account = super::account(&root, Lang::Ts, &[("a.ts", "f")], &files);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(shown(&account), [("alias", false)]);
        assert!(account.left_out[0].reason.contains("another name for `f`"));
    }

    #[test]
    fn a_file_of_the_unit_without_an_entry_in_the_manifest_is_read() {
        let root = crate::app::temp_dir("gaps-folder").unwrap();
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        for (file, text) in [
            ("pkg/__init__.py", "RATE = 2\n"),
            ("pkg/words.py", "def one(n):\n    return n\n"),
            ("pkg/test_words.py", "def helper():\n    pass\n"),
        ] {
            std::fs::write(root.join(file), text).unwrap();
        }
        let manifest = serde_json::json!({
            "schema": crate::bridge::SCHEMA, "root": root, "unit": "pkg", "crate_name": "demo",
            "language": "python", "kind": "pyo3", "exports": [],
            "js_only": [{ "name": "one", "file": "pkg/words.py", "line": 1, "reason": "r" }]
        });
        let account = of_crate(&serde_json::from_value(manifest).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(shown(&account), [("RATE", true)]);
    }

    #[test]
    fn a_place_no_reader_can_list_is_unknown_and_not_empty() {
        let manifest = serde_json::json!({ "language": "ts", "kind": "napi" });
        let source = "for (const k of ['a']) exports[k] = () => 1\n";
        let account = crate_of("gaps-loop", "a.js", source, manifest);
        assert!(account.left_out.is_empty());
        assert!(account.unlisted[0].starts_with("a.js:1: "), "{account:?}");
    }
}
