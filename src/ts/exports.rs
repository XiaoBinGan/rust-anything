//! Exported functions of a TS/JS file, with their parameter and return types as written.

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BindingPattern, Declaration, ExportDefaultDeclarationKind, Expression, FormalParameters,
    Program, Statement, TSType, TSTypeAnnotation, UnaryOperator,
};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use serde::{Deserialize, Serialize};

use super::jsdoc::{self, JsDoc, ParamTag};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    /// The type in the TS-like dialect; `unknown` when there is no annotation.
    pub ts_type: String,
    pub optional: bool,
    pub rest: bool,
    /// The default value as written in the source, when the language has defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Python keyword-only parameter (after `*`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyword_only: bool,
    /// Python: whether the parameter is positional-only (before `/`), which a call cannot name.
    /// `None` where that is not known: another language, or a manifest written before Python
    /// recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positional_only: Option<bool>,
    /// The exact source type, for languages whose bridge must match it (C: `size_t`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_type: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedFn {
    pub name: String,
    /// Source file, relative to the repository root.
    pub file: String,
    pub line: u32,
    pub params: Vec<Param>,
    /// The TS return type as written; `unknown` when there is no annotation.
    pub returns: String,
    pub is_async: bool,
    #[serde(default)]
    pub is_generator: bool,
    /// Names of the function's own type parameters (`T` in `f<T>(x: T)`).
    #[serde(default)]
    pub type_params: Vec<String>,
    /// The body checks `instanceof`: class identity, which does not survive a bridge.
    #[serde(default)]
    pub uses_instanceof: bool,
    /// Why the function must stay in its language, found by the language plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    /// Functions the body calls, as the language plugin names them: `name`, or `Owner.name`
    /// through a class (`Config.instance`). `bridge` follows them to the unit's other functions.
    #[serde(skip)]
    pub calls: Vec<String>,
    /// Parameters the body changes in place (TS/JS and Python): the port takes them by `&mut`
    /// and `record` keeps their value after the call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mutates: Vec<String>,
    /// The body writes to standard output: the port takes `stdout: &mut String` and `record`
    /// keeps what was printed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prints: bool,
    #[serde(skip)]
    pub warnings: Vec<String>,
    /// The exact source return type (C: `unsigned long`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_return: Option<String>,
    /// The declaration as written (C: `int word_count(const char *text)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prototype: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_module: bool,
    /// Java: the exception types of the `throws` clause, nested and imported ones qualified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub throws: Vec<String>,
    /// Java: the source file's on-demand and `static` imports that `throws` may need.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub throws_imports: Vec<String>,
}

/// An exported class: its constructor and public instance methods, or why it must stay in TS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedClass {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub constructor: Vec<Param>,
    pub methods: Vec<ExportedFn>,
    /// Set when the class cannot cross a bridge as it is (inheritance, public fields, ...).
    pub blocker: Option<String>,
}

/// A JS constructor assigning `this.x = ...` exposes a field just like a class declaration
/// `x = ...`. The generated bindings only expose methods. In TypeScript the field declarations
/// say which assignments are private. In JavaScript private fields use `#x`.
fn js_constructor_field(constructor: &oxc_ast::ast::Function) -> Option<String> {
    use oxc_ast::ast::{Class, Function, SimpleAssignmentTarget};
    use oxc_ast_visit::{Visit, walk};
    use oxc_syntax::scope::ScopeFlags;

    struct Field(Option<String>);
    impl<'a> Visit<'a> for Field {
        // Nested functions have their own `this`. Arrows share the constructor's.
        fn visit_function(&mut self, _: &Function<'a>, _: ScopeFlags) {}

        fn visit_class(&mut self, class: &Class<'a>) {
            // A nested class evaluates its base and computed keys in the enclosing
            // scope. Methods, field initializers and static blocks have their own `this`.
            if let Some(heritage) = &class.heritage {
                self.visit_class_heritage(heritage);
            }
            for element in &class.body.body {
                if element.computed()
                    && let Some(key) = element.property_key()
                {
                    self.visit_property_key(key);
                }
            }
        }

        // Oxc reaches these leaf targets through assignments, nested patterns, updates
        // and loop heads. Looking only at the outer assignment misses `[this.x] = xs`.
        fn visit_simple_assignment_target(&mut self, it: &SimpleAssignmentTarget<'a>) {
            if self.0.is_some() {
                return;
            }
            match it {
                SimpleAssignmentTarget::StaticMemberExpression(m)
                    if matches!(
                        m.object.get_inner_expression(),
                        Expression::ThisExpression(_)
                    ) =>
                {
                    self.0 = Some(format!("public field `{}`", m.property.name));
                }
                SimpleAssignmentTarget::ComputedMemberExpression(m)
                    if matches!(
                        m.object.get_inner_expression(),
                        Expression::ThisExpression(_)
                    ) =>
                {
                    self.0 = Some("computed public field".into());
                }
                _ => walk::walk_simple_assignment_target(self, it),
            }
        }
    }
    let mut field = Field(None);
    field.visit_formal_parameters(&constructor.params);
    if let Some(body) = &constructor.body {
        field.visit_function_body(body);
    }
    field.0
}

/// Module export names are more permissive than bindings declared in strict mode.
pub(crate) fn valid_module_binding(name: &str) -> bool {
    oxc_syntax::identifier::is_identifier_name(name)
        && !oxc_syntax::keyword::is_reserved_keyword(name)
        && !matches!(name, "eval" | "arguments")
}

/// Runtime classes exported directly or by a local ESM export list.
pub fn exported_classes(path: &str, source: &str) -> Vec<ExportedClass> {
    classes_with_stdout(path, source)
        .into_iter()
        .map(|(class, _)| class)
        .collect()
}

/// A class recording observes calls, but never captures constructor stdout. Keep
/// this observation in the plan and out of the bridge signature.
pub(crate) fn classes_with_stdout(path: &str, source: &str) -> Vec<(ExportedClass, Option<u32>)> {
    use oxc_ast::ast::{ClassElement, MethodDefinitionKind, TSAccessibility};
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    let text = |span: oxc_span::Span| source[span.start as usize..span.end as usize].to_string();
    let line = |offset: u32| {
        u32::try_from(source[..offset as usize].matches('\n').count() + 1).unwrap_or(u32::MAX)
    };
    // Export lists can precede the declaration. Resolve only classes declared in this file:
    // re-exports of imported names are followed separately by `reexports`.
    let mut local = std::collections::HashMap::new();
    let mut listed = Vec::new();
    for statement in &ret.program.body {
        let (class, direct) = match statement {
            Statement::ExportDeclaration(export) => {
                let Declaration::ClassDeclaration(class) = &export.declaration else {
                    continue;
                };
                (class, true)
            }
            Statement::ClassDeclaration(class) => (class, false),
            Statement::ExportDefaultDeclaration(export) => {
                let ExportDefaultDeclarationKind::ClassDeclaration(class) = &export.declaration
                else {
                    if let Some(Expression::Identifier(id)) = export
                        .declaration
                        .as_expression()
                        .map(Expression::get_inner_expression)
                    {
                        listed.push((id.name.to_string(), "default".to_string()));
                    }
                    continue;
                };
                if let Some(id) = &class.id {
                    listed.push((id.name.to_string(), "default".to_string()));
                }
                (class, false)
            }
            Statement::ExportNamedDeclaration(export) if !export.export_kind.is_type() => {
                for spec in &export.specifiers {
                    if !spec.export_kind.is_type() {
                        listed.push((
                            spec.local.name().to_string(),
                            spec.exported.name().to_string(),
                        ));
                    }
                }
                continue;
            }
            _ => continue,
        };
        let Some(id) = &class.id else { continue };
        if class.declare {
            continue;
        }
        local.insert(id.name.as_str(), class);
        if direct {
            listed.push((id.name.to_string(), id.name.to_string()));
        }
    }
    // Each generated class is a distinct constructor. Even one original alias alongside a
    // wrapper would change equality and instanceof, so keep every name for the same class.
    let mut counts = std::collections::HashMap::new();
    for (binding, _) in &listed {
        *counts.entry(binding.as_str()).or_insert(0usize) += 1;
    }
    let prints =
        |span| crate::lang::effects::observed(crate::lang::Lang::Ts, &[], &text(span)).prints;
    let mut out = Vec::new();
    for (binding, name) in &listed {
        let Some(class) = local.get(binding.as_str()) else {
            continue;
        };
        let mut blockers: Vec<String> = Vec::new();
        if counts[binding.as_str()] > 1 {
            blockers.push("multiple export names share one constructor".into());
        }
        if !valid_module_binding(name)
            || crate::bridge::rust_ident(name) != *name
            || !name.starts_with(|c: char| c.is_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            blockers.push("the export name cannot be used as a class binding".into());
        }
        if class.heritage.is_some() {
            blockers.push("extends another class".into());
        }
        if class.r#abstract {
            blockers.push("abstract class".into());
        }
        let mut constructor = Vec::new();
        let mut stdout = None;
        let mut methods = Vec::new();
        for element in &class.body.body {
            match element {
                ClassElement::MethodDefinition(m) => {
                    let hidden = m.key.is_private_identifier()
                        || matches!(
                            m.accessibility,
                            Some(TSAccessibility::Private | TSAccessibility::Protected)
                        );
                    let name = m
                        .key
                        .static_name()
                        .and_then(|n| n.as_str().map(str::to_string));
                    let doc = jsdoc::leading(source, m.span.start as usize).unwrap_or_default();
                    match m.kind {
                        MethodDefinitionKind::Constructor => {
                            constructor = params_of(source, &m.value.params, &doc);
                            if let Some(reason) = crate::lang::effects::constructor_reason(
                                &effect_names(&constructor, &m.value.params),
                                &text(m.span),
                            ) {
                                blockers.push(format!("constructor: {reason}"));
                            }
                            if stdout.is_none()
                                && (m.value.params.items.iter().any(|p| {
                                    p.initializer.as_ref().is_some_and(|e| prints(e.span()))
                                }) || m
                                    .value
                                    .body
                                    .as_ref()
                                    .is_some_and(|body| prints(body.span)))
                            {
                                stdout = Some(line(m.span.start));
                            }
                            if source_type.is_javascript()
                                && let Some(reason) = js_constructor_field(&m.value)
                            {
                                blockers.push(reason);
                            }
                            if m.value.params.rest.is_some() {
                                blockers.push("the constructor takes a rest parameter".into());
                            }
                            // `constructor(public data)`: a parameter property is a public field.
                            if m.value.params.items.iter().any(|p| {
                                matches!(p.accessibility, Some(TSAccessibility::Public))
                                    || (p.readonly && p.accessibility.is_none())
                            }) {
                                blockers.push("public parameter properties".into());
                            }
                        }
                        _ if hidden => {}
                        MethodDefinitionKind::Get | MethodDefinitionKind::Set => {
                            blockers.push(format!("accessor `{}`", name.unwrap_or_default()));
                        }
                        MethodDefinitionKind::Method if m.r#static => {
                            blockers.push(format!("static method `{}`", name.unwrap_or_default()));
                        }
                        MethodDefinitionKind::Method => {
                            let Some(name) = name else {
                                blockers.push("computed method name".into());
                                continue;
                            };
                            let f = &m.value;
                            let params = params_of(source, &f.params, &doc);
                            // A rest parameter is not part of the bridged signature: keep the class.
                            if f.params.rest.is_some() {
                                blockers.push(format!("method `{name}` takes a rest parameter"));
                            }
                            // Printing or changing an argument is not seen by the recording (a
                            // method that returns nothing is seen through the calls after it).
                            let blocker = crate::lang::effects::reason(
                                crate::lang::Lang::Ts,
                                &effect_names(&params, &f.params),
                                &text(m.span),
                            );
                            methods.push(ExportedFn {
                                name,
                                file: path.to_string(),
                                line: line(m.span.start),
                                params,
                                returns: annotation(
                                    source,
                                    f.return_type.as_deref(),
                                    doc.returns.as_ref(),
                                ),
                                is_async: f.r#async,
                                is_generator: f.generator,
                                type_params: Vec::new(),
                                uses_instanceof: uses_instanceof(&text(m.span)),
                                blocker,
                                ..Default::default()
                            });
                        }
                    }
                }
                ClassElement::PropertyDefinition(p) if !p.declare => {
                    if !p.r#static
                        && stdout.is_none()
                        && p.value.as_ref().is_some_and(|e| prints(e.span()))
                    {
                        stdout = Some(line(p.span.start));
                    }
                    let hidden = p.key.is_private_identifier()
                        || matches!(
                            p.accessibility,
                            Some(TSAccessibility::Private | TSAccessibility::Protected)
                        );
                    if !hidden {
                        let name = p
                            .key
                            .static_name()
                            .and_then(|n| n.as_str().map(str::to_string))
                            .unwrap_or_default();
                        blockers.push(format!("public field `{name}`"));
                    }
                }
                ClassElement::PropertyDefinition(_) => {}
                ClassElement::AccessorProperty(_) => blockers.push("accessor property".into()),
                ClassElement::StaticBlock(_) => blockers.push("static block".into()),
                ClassElement::TSIndexSignature(_) => {}
            }
        }
        for m in &methods {
            if m.is_async || m.is_generator {
                blockers.push(format!("async or generator method `{}`", m.name));
            }
            let returns_self = m
                .returns
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|w| w == binding.as_str() || w == "this");
            if returns_self {
                blockers.push(format!("method `{}` returns an instance", m.name));
                // A fluent API may return the same instance from dozens of methods.
                break;
            }
        }
        out.push((
            ExportedClass {
                name: name.clone(),
                file: path.to_string(),
                line: line(class.span.start),
                constructor,
                methods,
                blocker: (!blockers.is_empty()).then(|| blockers.join(", ")),
            },
            stdout,
        ));
    }
    out
}

/// Top-level `export function f()` and `export const f = () => ...` declarations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReExport {
    All(String),
    Named(String, Vec<(String, String)>),
}

pub fn reexports(path: &str, source: &str) -> Vec<ReExport> {
    use oxc_ast::ast::ImportDeclarationSpecifier;
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    let mut imported = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for statement in &ret.program.body {
        match statement {
            Statement::ImportDeclaration(import) if !import.import_kind.is_type() => {
                for spec in import.specifiers.iter().flatten() {
                    let (local, name) = match spec {
                        ImportDeclarationSpecifier::ImportSpecifier(s)
                            if !s.import_kind.is_type() =>
                        {
                            (s.local.name.to_string(), s.imported.name().to_string())
                        }
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                            (s.local.name.to_string(), "default".to_string())
                        }
                        _ => continue,
                    };
                    imported.insert(local, (import.source.value.display().to_string(), name));
                }
            }
            Statement::ExportAllDeclaration(export)
                if export.exported.is_none() && !export.export_kind.is_type() =>
            {
                out.push(ReExport::All(export.source.value.display().to_string()));
            }
            Statement::ExportFromDeclaration(export) if !export.export_kind.is_type() => {
                let names: Vec<(String, String)> = export
                    .specifiers
                    .iter()
                    .filter(|s| !s.export_kind.is_type())
                    .map(|s| (s.local.name().to_string(), s.exported.name().to_string()))
                    .collect();
                if !names.is_empty() {
                    out.push(ReExport::Named(
                        export.source.value.display().to_string(),
                        names,
                    ));
                }
            }
            Statement::ExportNamedDeclaration(export) if !export.export_kind.is_type() => {
                for s in export
                    .specifiers
                    .iter()
                    .filter(|s| !s.export_kind.is_type())
                {
                    if let Some((from, name)) = imported.get(s.local.name().as_str()) {
                        out.push(ReExport::Named(
                            from.clone(),
                            vec![(name.clone(), s.exported.name().to_string())],
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

pub fn exported_functions(path: &str, source: &str) -> Vec<ExportedFn> {
    functions(path, source, false)
}

pub fn declared_functions(path: &str, source: &str) -> Vec<ExportedFn> {
    functions(path, source, true)
}

fn annotation(source: &str, ann: Option<&TSTypeAnnotation>, doc: Option<&String>) -> String {
    match ann {
        Some(a) => {
            let span = a.type_annotation.span();
            source[span.start as usize..span.end as usize].to_string()
        }
        None => doc.cloned().unwrap_or_else(|| "unknown".into()),
    }
}

/// Class methods and free functions use the same types: explicit TS, then JSDoc, then defaults.
fn params_of(source: &str, params: &FormalParameters, doc: &JsDoc) -> Vec<Param> {
    let mut out: Vec<Param> = params
        .items
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let name = binding_name(&p.pattern).unwrap_or_else(|| format!("arg{i}"));
            let tag = doc.param(&name);
            let documented = tag.and_then(|t| t.ts_type.clone());
            Param {
                ts_type: match (&p.type_annotation, documented, p.initializer.as_deref()) {
                    (Some(a), _, _) => annotation(source, Some(a), None),
                    (None, Some(t), _) => t,
                    // `namespaced = true`: the type comes from the default value.
                    (None, None, Some(Expression::BooleanLiteral(_))) => "boolean".into(),
                    (None, None, Some(Expression::NumericLiteral(_))) => "number".into(),
                    (None, None, Some(Expression::UnaryExpression(u)))
                        if matches!(
                            u.operator,
                            UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus
                        ) && matches!(u.argument, Expression::NumericLiteral(_)) =>
                    {
                        "number".into()
                    }
                    (
                        None,
                        None,
                        Some(Expression::StringLiteral(_) | Expression::TemplateLiteral(_)),
                    ) => "string".into(),
                    (None, None, _) => "unknown".into(),
                },
                optional: p.optional
                    || p.initializer.is_some()
                    || (p.type_annotation.is_none() && tag.is_some_and(|t| t.optional)),
                rest: false,
                name,
                ..Default::default()
            }
        })
        .collect();
    if let Some(rest) = &params.rest {
        let name = binding_name(&rest.rest.argument).unwrap_or_else(|| "rest".into());
        let ts_type = match (&rest.type_annotation, doc.param(&name)) {
            (
                None,
                Some(ParamTag {
                    ts_type: Some(t), ..
                }),
            ) => t.clone(),
            (ann, _) => annotation(source, ann.as_deref(), None),
        };
        out.push(Param {
            name,
            ts_type,
            optional: true,
            rest: true,
            ..Default::default()
        });
    }
    out
}

fn functions(path: &str, source: &str, declarations: bool) -> Vec<ExportedFn> {
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    let process_aliases = process_aliases(&ret.program.body);
    let text = |span: oxc_span::Span| source[span.start as usize..span.end as usize].to_string();
    let line = |offset: u32| {
        u32::try_from(source[..offset as usize].matches('\n').count() + 1).unwrap_or(u32::MAX)
    };
    let function_entry = |f: &oxc_ast::ast::Function, doc: &JsDoc, exported: Option<String>| {
        let name = match (&exported, f.id.as_ref()) {
            (Some(e), _) => e.clone(),
            (None, Some(id)) => id.name.as_str().to_string(),
            (None, None) => return None,
        };
        let params = params_of(source, &f.params, doc);
        let code = text(f.span);
        let returns = inferred_returns(
            annotation(source, f.return_type.as_deref(), doc.returns.as_ref()),
            &code,
            f.generator,
            f.body.is_some(),
        );
        let blocker = if f.params.rest.is_some() {
            Some("takes a rest parameter".to_string())
        } else if f.body.is_some() {
            effect_blocker(&params, &f.params, &code)
        } else {
            None
        };
        let (mutates, prints) = observed_ts_effects(&params, &f.params, &code);
        Some(ExportedFn {
            mutates,
            prints,
            warnings: crate::lang::effects::port_warnings(
                crate::lang::Lang::Ts,
                &code,
                &[],
                &process_aliases,
            ),
            name,
            file: path.to_string(),
            line: line(f.span.start),
            blocker,
            params,
            returns,
            is_async: f.r#async,
            is_generator: f.generator,
            type_params: type_params_of(f.type_parameters.as_deref(), &text),
            uses_instanceof: uses_instanceof(&code),
            ..Default::default()
        })
    };
    let expr_entry =
        |name: String, init: Option<&Expression>, doc: &JsDoc, exported: Option<String>| {
            let type_names =
                |tp: Option<&oxc_ast::ast::TSTypeParameterDeclaration>| type_params_of(tp, &text);
            let (fn_params, returns, is_async, is_generator, span, type_params) = match init {
                Some(Expression::ArrowFunctionExpression(f)) => (
                    &f.params,
                    f.return_type.as_deref(),
                    f.r#async,
                    false,
                    f.span,
                    type_names(f.type_parameters.as_deref()),
                ),
                Some(Expression::FunctionExpression(f)) => (
                    &f.params,
                    f.return_type.as_deref(),
                    f.r#async,
                    f.generator,
                    f.span,
                    type_names(f.type_parameters.as_deref()),
                ),
                _ => return None,
            };
            let params = params_of(source, fn_params, doc);
            let code = text(span);
            let block_body = match init {
                Some(Expression::ArrowFunctionExpression(f)) => {
                    matches!(f.body, oxc_ast::ast::ArrowFunctionBody::FunctionBody(_))
                }
                _ => true,
            };
            let returns = inferred_returns(
                annotation(source, returns, doc.returns.as_ref()),
                &code,
                is_generator,
                block_body,
            );
            let (mutates, prints) = observed_ts_effects(&params, fn_params, &code);
            Some(ExportedFn {
                mutates,
                prints,
                warnings: crate::lang::effects::port_warnings(
                    crate::lang::Lang::Ts,
                    &code,
                    &[],
                    &process_aliases,
                ),
                name: exported.unwrap_or(name),
                file: path.to_string(),
                line: line(span.start),
                blocker: if fn_params.rest.is_some() {
                    Some("takes a rest parameter".to_string())
                } else {
                    effect_blocker(&params, fn_params, &code)
                },
                params,
                returns,
                is_async,
                is_generator,
                type_params,
                uses_instanceof: uses_instanceof(&code),
                ..Default::default()
            })
        };
    let declarator_entry =
        |declarator: &oxc_ast::ast::VariableDeclarator, doc: &JsDoc, exported: Option<String>| {
            let name = binding_name(&declarator.id)?;
            expr_entry(name, declarator.init.as_ref(), doc, exported)
        };

    let mut out = Vec::new();
    let mut local = std::collections::HashMap::new();
    let mut listed = Vec::new();
    for statement in &ret.program.body {
        let doc = jsdoc::leading(source, statement.span().start as usize).unwrap_or_default();
        match statement {
            Statement::ExportDeclaration(export) => match &export.declaration {
                // Overload signatures have no body: the implementation signature follows them.
                Declaration::FunctionDeclaration(f) if f.body.is_some() != declarations => {
                    out.extend(function_entry(f, &doc, None));
                }
                Declaration::VariableDeclaration(vars) => {
                    for declarator in &vars.declarations {
                        if !declarations {
                            out.extend(declarator_entry(declarator, &doc, None));
                            continue;
                        }
                        let Some(name) = binding_name(&declarator.id) else {
                            continue;
                        };
                        let Some(function) =
                            declarator.type_annotation.as_ref().and_then(|annotation| {
                                match &annotation.type_annotation {
                                    TSType::TSFunctionType(function) => Some(function),
                                    _ => None,
                                }
                            })
                        else {
                            continue;
                        };
                        out.push(ExportedFn {
                            name,
                            file: path.to_string(),
                            line: line(declarator.span.start),
                            params: params_of(source, &function.params, &JsDoc::default()),
                            returns: annotation(source, Some(&function.return_type), None),
                            type_params: type_params_of(function.type_parameters.as_deref(), &text),
                            ..Default::default()
                        });
                    }
                }
                _ => {}
            },
            Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(f)
                    if f.body.is_some() != declarations =>
                {
                    out.extend(function_entry(f, &doc, Some("default".to_string())));
                }
                ExportDefaultDeclarationKind::ArrowFunctionExpression(_) if !declarations => {
                    out.extend(expr_entry(
                        "default".into(),
                        export.declaration.as_expression(),
                        &doc,
                        Some("default".into()),
                    ));
                }
                _ => {}
            },
            Statement::ExportNamedDeclaration(export)
                if !declarations && !export.export_kind.is_type() =>
            {
                for spec in &export.specifiers {
                    if !spec.export_kind.is_type() {
                        listed.push((
                            spec.local.name().to_string(),
                            spec.exported.name().to_string(),
                        ));
                    }
                }
            }
            Statement::FunctionDeclaration(f) if f.body.is_some() => {
                if let Some(id) = &f.id {
                    local.insert(id.name.as_str().to_string(), (Local::Function(f), doc));
                }
            }
            Statement::VariableDeclaration(vars) => {
                for declarator in &vars.declarations {
                    if let Some(name) = binding_name(&declarator.id) {
                        local.insert(name, (Local::Declarator(declarator), doc.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    for (name, exported) in listed {
        match local.get(&name) {
            Some((Local::Function(f), doc)) => out.extend(function_entry(f, doc, Some(exported))),
            Some((Local::Declarator(d), doc)) => {
                out.extend(declarator_entry(d, doc, Some(exported)));
            }
            None => {}
        }
    }
    let commonjs = if declarations {
        Vec::new()
    } else {
        commonjs_of(&ret.program)
    };
    for export in commonjs {
        let name = Some(export.name.clone());
        let declared = match export.value {
            Expression::Identifier(id) => match local.get(id.name.as_str()) {
                Some(found) => Some(found),
                None => continue,
            },
            _ => None,
        };
        let found = match declared {
            Some((Local::Function(f), doc)) => {
                function_entry(f, doc, name).map(|entry| (entry, function_uses_this(f)))
            }
            Some((Local::Declarator(d), doc)) => declarator_entry(d, doc, name)
                .map(|entry| (entry, d.init.as_ref().is_some_and(uses_this))),
            None => {
                let doc = jsdoc::leading(source, export.at as usize).unwrap_or_default();
                expr_entry(export.name.clone(), Some(export.value), &doc, name)
                    .map(|entry| (entry, uses_this(export.value)))
            }
        };
        if let Some((mut entry, on_itself)) = found {
            if on_itself && entry.blocker.is_none() {
                entry.blocker = Some("uses `this`, the object it is called on".into());
            }
            entry.whole_module = export.whole;
            out.push(entry);
        }
    }
    for entry in &mut out {
        if entry.blocker.is_none() && !oxc_syntax::identifier::is_identifier_name(&entry.name) {
            entry.blocker = Some("its export name is not a JavaScript identifier".into());
        }
    }
    out
}

/// The exported name and the local name of each CommonJS export that has one.
pub(crate) fn commonjs_locals(path: &str, source: &str) -> Vec<(String, String)> {
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    commonjs_of(&ret.program)
        .into_iter()
        .filter_map(|e| match e.value {
            Expression::Identifier(id) => Some((e.name, id.name.to_string())),
            _ => None,
        })
        .collect()
}

/// Each exported name and the local name it takes its value from.
pub(crate) fn export_locals(path: &str, source: &str) -> Vec<(String, String)> {
    let mut out = commonjs_locals(path, source);
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    for statement in &ret.program.body {
        match statement {
            Statement::ExportNamedDeclaration(export) if !export.export_kind.is_type() => {
                let values = export
                    .specifiers
                    .iter()
                    .filter(|s| !s.export_kind.is_type());
                out.extend(values.map(|spec| {
                    (
                        spec.exported.name().to_string(),
                        spec.local.name().to_string(),
                    )
                }));
            }
            Statement::ExportDeclaration(export) => {
                if let Declaration::FunctionDeclaration(f) = &export.declaration
                    && let Some(id) = &f.id
                {
                    out.push((id.name.to_string(), id.name.to_string()));
                }
            }
            Statement::ExportDefaultDeclaration(export) => {
                let local = match &export.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                        f.id.as_ref().map(|id| id.name.to_string())
                    }
                    other => match other.as_expression() {
                        Some(Expression::Identifier(id)) => Some(id.name.to_string()),
                        _ => None,
                    },
                };
                out.extend(local.map(|local| ("default".to_string(), local)));
            }
            _ => {}
        }
    }
    out
}

fn is_module_exports(e: &Expression) -> bool {
    matches!(e, Expression::StaticMemberExpression(m)
        if m.property.name == "exports"
            && matches!(&m.object, Expression::Identifier(o) if o.name == "module"))
}

fn is_exports(e: &Expression) -> bool {
    is_module_exports(e) || matches!(e, Expression::Identifier(o) if o.name == "exports")
}

fn is_the_exports_name(value: &Expression) -> bool {
    matches!(value, Expression::Identifier(o) if o.name == "exports")
}

fn fills_exports(value: &Expression) -> bool {
    let Expression::CallExpression(call) = value else {
        return false;
    };
    matches!(&call.callee, Expression::StaticMemberExpression(m)
        if m.property.name == "assign"
            && matches!(&m.object, Expression::Identifier(o) if o.name == "Object"))
        && call
            .arguments
            .first()
            .and_then(|a| a.as_expression())
            .is_some_and(|first| is_exports(first.get_inner_expression()))
}

fn names_exports(value: &Expression) -> bool {
    struct Find(bool);
    impl<'a> oxc_ast_visit::Visit<'a> for Find {
        fn visit_identifier_reference(&mut self, id: &oxc_ast::ast::IdentifierReference<'a>) {
            self.0 |= id.name == "exports" || id.name == "module";
        }
    }
    let mut find = Find(false);
    oxc_ast_visit::Visit::visit_expression(&mut find, value);
    find.0
}

/// What a CommonJS assignment targets: `Some(None)` for `module.exports = ...`,
/// `Some(Some(name))` for `exports.name = ...`, `None` when it is not one.
fn commonjs_target(left: &oxc_ast::ast::AssignmentTarget) -> Option<Option<String>> {
    use oxc_ast::ast::AssignmentTarget;
    match left {
        AssignmentTarget::StaticMemberExpression(m)
            if m.property.name == "exports"
                && matches!(&m.object, Expression::Identifier(o) if o.name == "module") =>
        {
            Some(None)
        }
        AssignmentTarget::StaticMemberExpression(m) if is_exports(&m.object) => {
            Some(Some(m.property.name.to_string()))
        }
        AssignmentTarget::ComputedMemberExpression(m) if is_exports(&m.object) => {
            match &m.expression {
                Expression::StringLiteral(key) => Some(Some(key.value.as_str()?.to_string())),
                _ => None,
            }
        }
        _ => None,
    }
}

fn through_exports(left: &oxc_ast::ast::AssignmentTarget) -> bool {
    use oxc_ast::ast::AssignmentTarget;
    let object = match left {
        AssignmentTarget::StaticMemberExpression(m) => &m.object,
        AssignmentTarget::ComputedMemberExpression(m) => &m.object,
        _ => return false,
    };
    matches!(object, Expression::Identifier(id) if id.name == "exports")
}

pub(crate) struct CommonJs<'b, 'a> {
    pub(crate) name: String,
    pub(crate) value: &'b Expression<'a>,
    pub(crate) at: u32,
    whole: bool,
}

fn assign_commonjs<'b, 'a>(
    out: &mut Vec<CommonJs<'b, 'a>>,
    expression: &'b Expression<'a>,
    attached: &mut bool,
) {
    use oxc_ast::ast::AssignmentTarget;
    let mut targets = Vec::new();
    let mut whole = false;
    let mut again = false;
    let mut value = expression.get_inner_expression();
    while let Expression::AssignmentExpression(assign) = value {
        if assign.operator != oxc_syntax::operator::AssignmentOperator::Assign {
            return;
        }
        let target = commonjs_target(&assign.left);
        whole |= target == Some(None);
        again |= matches!(&assign.left,
            AssignmentTarget::AssignmentTargetIdentifier(id) if id.name == "exports");
        if *attached || !through_exports(&assign.left) {
            targets.extend(target.map(|t| (t, assign.span.start)));
        }
        value = assign.right.get_inner_expression();
    }
    let same = is_exports(value) || fills_exports(value);
    if whole && !same {
        *attached = again;
    } else if whole && is_the_exports_name(value) {
        *attached = true;
    } else if again {
        *attached = whole || is_module_exports(value) || (*attached && same);
    }
    for (target, at) in targets {
        let Some(name) = target else {
            if is_exports(value) {
                continue;
            }
            match value {
                Expression::ObjectExpression(object) => assign_object(out, object),
                Expression::Identifier(_)
                | Expression::FunctionExpression(_)
                | Expression::ArrowFunctionExpression(_)
                | Expression::ClassExpression(_) => {
                    out.clear();
                    out.push(CommonJs {
                        name: "default".into(),
                        value,
                        at,
                        whole: true,
                    });
                }
                _ => {
                    if names_exports(value) {
                        out.retain(|e| e.name != "default");
                    } else {
                        out.clear();
                    }
                    out.push(CommonJs {
                        name: "default".into(),
                        value,
                        at,
                        whole: true,
                    });
                }
            }
            continue;
        };
        assign_name(out, name, value, at);
    }
}

fn assign_name<'b, 'a>(
    out: &mut Vec<CommonJs<'b, 'a>>,
    name: String,
    value: &'b Expression<'a>,
    at: u32,
) {
    if out.iter().any(|e| e.whole && e.name == name) {
        return;
    }
    out.retain(|e| e.name != name);
    out.push(CommonJs {
        name,
        value,
        at,
        whole: false,
    });
}

fn assign_object<'b, 'a>(
    out: &mut Vec<CommonJs<'b, 'a>>,
    object: &'b oxc_ast::ast::ObjectExpression<'a>,
) {
    use oxc_ast::ast::{ObjectPropertyKind, PropertyKind};
    if !object
        .properties
        .iter()
        .any(|p| matches!(p, ObjectPropertyKind::SpreadProperty(_)))
    {
        out.clear();
    }
    for property in &object.properties {
        let ObjectPropertyKind::ObjectProperty(property) = property else {
            continue;
        };
        let Some(name) = property
            .key
            .static_name()
            .and_then(|n| n.as_str().map(str::to_string))
        else {
            continue;
        };
        out.retain(|e| e.name != name);
        if property.kind == PropertyKind::Init {
            out.push(CommonJs {
                name,
                value: property.value.get_inner_expression(),
                at: property.span.start,
                whole: false,
            });
        }
    }
}

pub(crate) fn commonjs_of<'b, 'a>(program: &'b Program<'a>) -> Vec<CommonJs<'b, 'a>> {
    let statements = || {
        program.body.iter().filter_map(|statement| match statement {
            Statement::ExpressionStatement(e) => Some(&e.expression),
            _ => None,
        })
    };
    let mut out = Vec::new();
    let mut attached = true;
    for expression in statements() {
        assign_commonjs(&mut out, expression, &mut attached);
    }
    let Some(local) = whole_name(&out) else {
        return out;
    };
    let object = object_named(program, local);
    let (whole, mut writes): (Vec<_>, Vec<_>) =
        std::mem::take(&mut out).into_iter().partition(|e| e.whole);
    match object {
        Some(object) => assign_object(&mut out, object),
        None => out = whole,
    }
    for expression in statements() {
        let mut value = expression.get_inner_expression();
        let mut names = Vec::new();
        while let Expression::AssignmentExpression(assign) = value {
            names.extend(property_of(&assign.left, local).map(|n| (n, assign.span.start)));
            value = assign.right.get_inner_expression();
        }
        writes.extend(names.into_iter().map(|(name, at)| CommonJs {
            name,
            value,
            at,
            whole: false,
        }));
    }
    writes.sort_by_key(|write| write.at);
    for write in writes {
        assign_name(&mut out, write.name, write.value, write.at);
    }
    out
}

pub(crate) fn replaced_exports(program: &Program) -> Vec<String> {
    let kept = commonjs_of(program);
    let mut names = Vec::new();
    for statement in &program.body {
        let Statement::ExpressionStatement(e) = statement else {
            continue;
        };
        let mut value = e.expression.get_inner_expression();
        while let Expression::AssignmentExpression(assign) = value {
            names.extend(commonjs_target(&assign.left).flatten());
            value = assign.right.get_inner_expression();
        }
    }
    names.retain(|name| !kept.iter().any(|e| e.name == *name));
    names
}

pub(crate) fn exports_a_named_object(program: &Program) -> bool {
    let mut out = Vec::new();
    let mut attached = true;
    for statement in &program.body {
        if let Statement::ExpressionStatement(e) = statement {
            assign_commonjs(&mut out, &e.expression, &mut attached);
        }
    }
    whole_name(&out).is_some_and(|name| object_named(program, name).is_some())
}

fn whole_name<'b>(exports: &[CommonJs<'b, '_>]) -> Option<&'b str> {
    exports.iter().find_map(|e| match e.value {
        Expression::Identifier(id) if e.whole => Some(id.name.as_str()),
        _ => None,
    })
}

fn object_named<'b, 'a>(
    program: &'b Program<'a>,
    name: &str,
) -> Option<&'b oxc_ast::ast::ObjectExpression<'a>> {
    program.body.iter().find_map(|statement| {
        let Statement::VariableDeclaration(vars) = statement else {
            return None;
        };
        let found = vars
            .declarations
            .iter()
            .find(|d| binding_name(&d.id).as_deref() == Some(name))?;
        match found.init.as_ref()?.get_inner_expression() {
            Expression::ObjectExpression(object) => Some(&**object),
            _ => None,
        }
    })
}

fn property_of(target: &oxc_ast::ast::AssignmentTarget, name: &str) -> Option<String> {
    use oxc_ast::ast::AssignmentTarget;
    let named = |e: &Expression| matches!(e, Expression::Identifier(id) if id.name == name);
    let key = match target {
        AssignmentTarget::StaticMemberExpression(m) if named(&m.object) => {
            m.property.name.to_string()
        }
        AssignmentTarget::ComputedMemberExpression(m) if named(&m.object) => match &m.expression {
            Expression::StringLiteral(key) => key.value.as_str()?.to_string(),
            _ => return None,
        },
        _ => return None,
    };
    (key != "prototype").then_some(key)
}

pub(crate) fn is_commonjs(path: &str, source: &str) -> bool {
    if !source.contains("exports") {
        return false;
    }
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    ret.program.body.iter().any(|statement| {
        let Statement::ExpressionStatement(e) = statement else {
            return false;
        };
        let mut value = e.expression.get_inner_expression();
        while let Expression::AssignmentExpression(assign) = value {
            if commonjs_target(&assign.left).is_some() {
                return true;
            }
            value = assign.right.get_inner_expression();
        }
        false
    })
}

pub(crate) fn commonjs_binding(
    path: &str,
    source: &str,
    exported: &str,
) -> Option<Result<String, String>> {
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    let export = commonjs_of(&ret.program)
        .into_iter()
        .find(|e| e.name == exported)?;
    let form = if export.whole {
        "module.exports".to_string()
    } else {
        format!("exports.{exported}")
    };
    Some(match export.value {
        Expression::Identifier(id) => Ok(id.name.to_string()),
        _ => Err(format!(
            "{path} gives the function straight to `{form}`, so the file has no name for it that \
             the switch could change. Declare it (`function name(..) {{..}}`), then write \
             `{form} = name`, or import the module `rust-anything shadow` writes"
        )),
    })
}

#[derive(Default)]
struct OwnThis(bool);

impl<'a> oxc_ast_visit::Visit<'a> for OwnThis {
    fn visit_this_expression(&mut self, _: &oxc_ast::ast::ThisExpression) {
        self.0 = true;
    }

    fn visit_function(&mut self, _: &oxc_ast::ast::Function<'a>, _: oxc_syntax::scope::ScopeFlags) {
    }

    fn visit_class(&mut self, class: &oxc_ast::ast::Class<'a>) {
        if let Some(heritage) = &class.heritage {
            self.visit_class_heritage(heritage);
        }
        for element in &class.body.body {
            if element.computed()
                && let Some(key) = element.property_key()
            {
                self.visit_property_key(key);
            }
        }
    }
}

fn function_uses_this(f: &oxc_ast::ast::Function) -> bool {
    use oxc_ast_visit::Visit;
    let mut own = OwnThis::default();
    own.visit_formal_parameters(&f.params);
    if let Some(body) = &f.body {
        own.visit_function_body(body);
    }
    own.0
}

fn uses_this(value: &Expression) -> bool {
    use oxc_ast_visit::Visit;
    if let Expression::FunctionExpression(f) = value {
        return function_uses_this(f);
    }
    let mut own = OwnThis::default();
    own.visit_expression(value);
    own.0
}

enum Local<'b, 'a> {
    Function(&'b oxc_ast::ast::Function<'a>),
    Declarator(&'b oxc_ast::ast::VariableDeclarator<'a>),
}

/// Type parameters as `T`, or `T extends <constraint>` when constrained.
fn type_params_of(
    tp: Option<&oxc_ast::ast::TSTypeParameterDeclaration>,
    text: &dyn Fn(oxc_span::Span) -> String,
) -> Vec<String> {
    tp.map(|tp| {
        tp.params
            .iter()
            .map(|p| match &p.constraint {
                Some(c) => format!("{} extends {}", p.name.name.as_str(), text(c.span())),
                None => p.name.name.as_str().to_string(),
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The return type of a function with no annotation: `void` when its block body never returns a
/// value, so `bridge` keeps it (the recording only compares return values).
fn inferred_returns(returns: String, code: &str, generator: bool, block_body: bool) -> String {
    if returns == "unknown"
        && block_body
        && !generator
        && !crate::lang::effects::has_value_return(crate::lang::Lang::Ts, code)
    {
        "void".into()
    } else {
        returns
    }
}

/// The wire names a destructured parameter arg0. Its bound process still
/// shadows the Node global, just as it does in the file scan.
fn effect_names<'a>(params: &'a [Param], bindings: &FormalParameters) -> Vec<&'a str> {
    let mut names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
    for name in ["process", "os"] {
        if !names.contains(&name) && super::scan::binds_name(bindings, name) {
            names.push(name);
        }
    }
    names
}

/// Rest bindings own shallow copies. Distinguish writes to those copies
/// from writes through the references shared with the wire argument.
/// Report each wire name once, in parameter order, even for nested patterns.
fn observed_ts_effects(
    params: &[Param],
    bindings: &FormalParameters,
    code: &str,
) -> (Vec<String>, bool) {
    let lang = crate::lang::Lang::Ts;
    if bindings
        .items
        .iter()
        .all(|b| matches!(b.pattern, BindingPattern::BindingIdentifier(_)))
    {
        return observed_effects(lang, params, code);
    }
    use oxc_ast_visit::Visit;

    struct RestCopies(Vec<String>);
    impl<'a> Visit<'a> for RestCopies {
        fn visit_binding_rest_element(&mut self, rest: &oxc_ast::ast::BindingRestElement<'a>) {
            if let BindingPattern::BindingIdentifier(id) = &rest.argument {
                self.0.push(id.name.to_string());
            } else {
                self.visit_binding_pattern(&rest.argument);
            }
        }
    }
    let mut copies = RestCopies(Vec::new());
    let mut names = Vec::new();
    let mut owners = Vec::new();
    for (param, binding) in params.iter().zip(&bindings.items) {
        copies.visit_binding_pattern(&binding.pattern);
        if matches!(
            param.ts_type.as_str(),
            "string" | "number" | "boolean" | "bigint"
        ) {
            continue;
        }
        for id in binding.pattern.get_binding_identifiers() {
            names.push(id.name.as_str());
            owners.push(&param.name);
        }
    }
    let seen = crate::lang::effects::observed_with_rest(lang, &names, code, &copies.0, false);
    let mut mutates = Vec::new();
    for (binding, owner) in names.into_iter().zip(owners) {
        if mutates.last() != Some(owner) && seen.mutates.iter().any(|s| s == binding) {
            mutates.push(owner.clone());
        }
    }
    (mutates, seen.prints)
}

fn effect_blocker(params: &[Param], bindings: &FormalParameters, code: &str) -> Option<String> {
    let names = effect_names(params, bindings);
    // An untyped parameter that the body calls is a function.
    let untyped: Vec<&str> = params
        .iter()
        .filter(|p| p.ts_type == "unknown" && !p.rest)
        .map(|p| p.name.as_str())
        .collect();
    crate::lang::effects::called_param(crate::lang::Lang::Ts, &untyped, code)
        .or_else(|| crate::lang::effects::function_reason(crate::lang::Lang::Ts, &names, code))
}

/// The effects `record` sees in a top-level function: what it changes in place and whether it
/// prints. Only parameters that can change in place count (a string or a number cannot).
pub fn observed_effects(
    lang: crate::lang::Lang,
    params: &[Param],
    code: &str,
) -> (Vec<String>, bool) {
    let names: Vec<&str> = params
        .iter()
        .filter(|p| {
            // A Ruby string changes in place (`s << "!"`); in the others it is a value.
            let value = if lang == crate::lang::Lang::Ruby {
                matches!(p.ts_type.as_str(), "number" | "boolean")
            } else if lang == crate::lang::Lang::Csharp {
                // Arrays and collections change under the caller; a string, a number and a struct
                // do not.
                !p.native_type.as_deref().is_some_and(|t| {
                    t.ends_with("[]")
                        || [
                            "List",
                            "IList",
                            "ICollection",
                            "Dictionary",
                            "IDictionary",
                            "HashSet",
                            "ISet",
                            "Queue",
                            "Stack",
                            "LinkedList",
                            "SortedDictionary",
                            "SortedList",
                            "SortedSet",
                        ]
                        .iter()
                        .any(|c| t.split('<').next() == Some(*c))
                })
            } else if matches!(lang, crate::lang::Lang::Java | crate::lang::Lang::Kotlin) {
                // Arrays and collections change under the caller; a String, a boxed number and
                // a primitive do not.
                !p.native_type.as_deref().is_some_and(|t| {
                    let t = t.strip_prefix("java.util.").unwrap_or(t);
                    t.ends_with("[]")
                        || [
                            "List",
                            "ArrayList",
                            "LinkedList",
                            "Map",
                            "HashMap",
                            "TreeMap",
                            "LinkedHashMap",
                            "Set",
                            "HashSet",
                            "TreeSet",
                            "LinkedHashSet",
                            "Collection",
                            "Deque",
                            "ArrayDeque",
                            "Queue",
                            "SortedMap",
                            "SortedSet",
                        ]
                        .iter()
                        .any(|c| t.split('<').next() == Some(*c))
                })
            } else if lang == crate::lang::Lang::Go {
                // A slice's elements and a map change under the caller; an array, a struct and a
                // scalar are copies.
                !p.native_type.as_deref().is_some_and(|t| {
                    t.starts_with("[]")
                        || t.starts_with("map[")
                        || (!t.starts_with('[')
                            && (p.ts_type.ends_with("[]") || p.ts_type.starts_with("Record<")))
                })
            } else {
                matches!(
                    p.ts_type.as_str(),
                    "string" | "number" | "boolean" | "bigint"
                )
            };
            !value
        })
        .map(|p| p.name.as_str())
        .collect();
    // The Java and Kotlin exporters resolve visible JDK imports before this
    // call. Bare names here can belong to a parameter or a project class.
    let seen = crate::lang::effects::observed_with_rest(lang, &names, code, &[], true);
    (seen.mutates, seen.prints)
}

fn uses_instanceof(code: &str) -> bool {
    code.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .any(|word| word == "instanceof")
}

/// A top-level interface or type alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalType {
    pub name: String,
    /// The whole interface, or the right-hand side of a type alias.
    pub text: String,
    /// A type alias without type parameters: its uses can be replaced by `text`.
    pub alias: bool,
}

/// Interfaces and type aliases declared at the top level of a parsed file: the caller can share
/// one parse with its own walk of the AST.
pub fn types_of_program(source: &str, program: &Program) -> Vec<LocalType> {
    let text = |span: oxc_span::Span| source[span.start as usize..span.end as usize].to_string();
    let mut out = Vec::new();
    for statement in &program.body {
        let declaration = match statement {
            Statement::ExportDeclaration(export) => &export.declaration,
            Statement::TSInterfaceDeclaration(_) | Statement::TSTypeAliasDeclaration(_) => {
                match statement.as_declaration() {
                    Some(d) => d,
                    None => continue,
                }
            }
            _ => continue,
        };
        match declaration {
            Declaration::TSInterfaceDeclaration(d) => out.push(LocalType {
                name: d.id.name.as_str().to_string(),
                text: text(d.span),
                alias: false,
            }),
            Declaration::TSTypeAliasDeclaration(d) => out.push(LocalType {
                name: d.id.name.as_str().to_string(),
                text: text(d.type_annotation.span()),
                alias: d.type_parameters.is_none(),
            }),
            _ => {}
        }
    }
    out
}

/// Interfaces and type aliases declared at the top level of a file.
pub fn local_types(path: &str, source: &str) -> Vec<LocalType> {
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
    let allocator = Allocator::default();
    crate::ts::note_parse();
    let ret = Parser::new(&allocator, source, source_type).parse();
    types_of_program(source, &ret.program)
}

/// The module's names for Node's `process` and its `emitWarning`: `import proc from 'process'`,
/// `import * as proc from 'node:process'` and `const proc = require('process')` give
/// `proc` -> `process`; `import { emitWarning } from 'node:process'`, `const { emitWarning } =
/// process` and `const { emitWarning } = require('process')` give `emitWarning` ->
/// `process.emitWarning`. Only module-level statements are read.
fn process_aliases(body: &[Statement]) -> std::collections::HashMap<String, String> {
    use oxc_ast::ast::ImportDeclarationSpecifier;
    fn is_process(name: &str) -> bool {
        matches!(name, "process" | "node:process")
    }
    fn declare(
        declaration: &oxc_ast::ast::VariableDeclaration,
        out: &mut std::collections::HashMap<String, String>,
    ) {
        for d in &declaration.declarations {
            let from_process = match &d.init {
                Some(Expression::Identifier(id)) => id.name.as_str() == "process",
                Some(Expression::CallExpression(call)) => {
                    matches!(&call.callee, Expression::Identifier(f) if f.name.as_str() == "require")
                        && matches!(
                            call.arguments.first().and_then(|a| a.as_expression()),
                            Some(Expression::StringLiteral(l)) if l.value.as_str().is_some_and(is_process)
                        )
                }
                _ => false,
            };
            if !from_process {
                continue;
            }
            match &d.id {
                BindingPattern::BindingIdentifier(id)
                    if matches!(&d.init, Some(Expression::CallExpression(_))) =>
                {
                    out.insert(id.name.to_string(), "process".into());
                }
                BindingPattern::ObjectPattern(pattern) => {
                    for property in &pattern.properties {
                        if property
                            .key
                            .static_name()
                            .is_some_and(|k| k == "emitWarning")
                            && let Some(local) = binding_name(&property.value)
                        {
                            out.insert(local, "process.emitWarning".into());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = std::collections::HashMap::new();
    for statement in body {
        match statement {
            Statement::ImportDeclaration(import)
                if !import.import_kind.is_type()
                    && import.source.value.as_str().is_some_and(is_process) =>
            {
                for spec in import.specifiers.iter().flatten() {
                    match spec {
                        ImportDeclarationSpecifier::ImportSpecifier(s)
                            if !s.import_kind.is_type() =>
                        {
                            let local = s.local.name.to_string();
                            match s.imported.name().as_str() {
                                "emitWarning" => out.insert(local, "process.emitWarning".into()),
                                "default" => out.insert(local, "process".into()),
                                _ => None,
                            };
                        }
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                            out.insert(s.local.name.to_string(), "process".into());
                        }
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                            out.insert(s.local.name.to_string(), "process".into());
                        }
                        _ => {}
                    }
                }
            }
            Statement::VariableDeclaration(declaration) => declare(declaration, &mut out),
            Statement::ExportDeclaration(export) => {
                if let Declaration::VariableDeclaration(declaration) = &export.declaration {
                    declare(declaration, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

fn binding_name(pattern: &BindingPattern) -> Option<String> {
    match pattern {
        BindingPattern::BindingIdentifier(id) => Some(id.name.as_str().to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_name_that_is_not_an_identifier_stays_in_js() {
        let source = "const f = (n: number): number => n\nexport { f as \"x'] = 1; run(); //\" }\n";
        let found = exported_functions("a.ts", source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].blocker.as_deref(),
            Some("its export name is not a JavaScript identifier")
        );
    }

    #[test]
    fn reads_function_and_arrow_exports() {
        let found = exported_functions(
            "a.ts",
            "export function score(query: string, text: string): number { return 1 }\n\
             export const words = (text: string, ...extra: string[]): string[] => []\n\
             export async function load(path?: string, strict = false) {}\n\
             function hidden() {}\n\
             export const value = 1\n",
        );
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["score", "words", "load"]);
        assert_eq!(found[0].params[1].ts_type, "string");
        assert_eq!(found[0].returns, "number");
        assert_eq!(found[1].line, 2);
        assert!(found[1].params[1].rest);
        assert_eq!(found[1].blocker.as_deref(), Some("takes a rest parameter"));
        assert!(found[2].is_async && found[2].params[0].optional);
        assert_eq!(
            (
                found[2].params[1].ts_type.as_str(),
                found[2].params[1].optional
            ),
            ("boolean", true)
        );
        // No annotation and no `return x`: it returns nothing, which `bridge` keeps in JS.
        assert_eq!(found[2].returns, "void");
    }

    #[test]
    fn a_function_that_changes_an_argument_or_prints_is_observed_and_one_that_does_nothing_is_not()
    {
        let found = exported_functions(
            "e.ts",
            "export function fill(o: {n: number}) { o.n = 99 }\n\
             export function mutate(a: number[]): number { a.push(1); return a.length }\n\
             export function log(s: string): string { console.log(s); return s }\n\
             export const quiet = (s: string) => { void s }\n\
             export const arrow = (s: string) => s.length\n\
             export function pure(a: number[]): number[] { const b = [...a]; b.sort(); return b }\n",
        );
        let by = |n: &str| found.iter().find(|f| f.name == n).unwrap();
        assert_eq!(by("fill").returns, "void");
        // Seen by `record` (the arguments after the call, standard output): not a blocker.
        assert_eq!(by("mutate").blocker, None);
        assert_eq!(by("mutate").mutates, ["a"]);
        assert_eq!(by("log").blocker, None);
        assert!(by("log").prints);
        assert_eq!(by("fill").mutates, ["o"]);
        assert_eq!(by("pure").mutates, Vec::<String>::new());
        assert_eq!(by("quiet").returns, "void");
        assert_eq!(by("arrow").returns, "unknown");
        assert_eq!(by("pure").blocker, None);
    }

    #[test]
    fn reads_each_form_of_export_default_as_default() {
        let named = exported_functions(
            "a.ts",
            "export default function slugify(s: string): string { return s }\n",
        );
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].name, "default");
        assert_eq!(named[0].returns, "string");
        let anonymous = exported_functions(
            "b.ts",
            "export default function (n: number): number { return n }\n",
        );
        assert_eq!(anonymous[0].name, "default");
        let arrow = exported_functions(
            "c.ts",
            "export default (s: string): number => s.length\nexport function other(): void {}\n",
        );
        let names: Vec<_> = arrow.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["default", "other"]);
    }

    #[test]
    fn an_export_default_overload_is_declared_once() {
        let declared = declared_functions(
            "d.ts",
            "export default function f(a: string): string;\nexport default function f(a: number): number;\nexport default function f(a: any): any { return a }\n",
        );
        assert_eq!(declared.len(), 2);
    }

    #[test]
    fn a_declared_const_function_type_describes_its_parameters_and_return() {
        let declared = declared_functions(
            "a.d.ts",
            "export declare const slugify: (s: string, limit?: number) => string;\n\
             export declare const count: (...xs: number[]) => number;\n",
        );
        let by = |name: &str| {
            declared
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("{name}: {declared:?}"))
        };
        let slugify = by("slugify");
        assert_eq!(
            slugify
                .params
                .iter()
                .map(|p| (p.name.as_str(), p.ts_type.as_str(), p.optional))
                .collect::<Vec<_>>(),
            [("s", "string", false), ("limit", "number", true)]
        );
        assert_eq!(slugify.returns, "string");
        let count = by("count");
        assert_eq!(count.params.len(), 1);
        assert!(count.params[0].rest);
        assert_eq!(count.params[0].ts_type, "number[]");
        assert_eq!(count.returns, "number");
    }

    #[test]
    fn an_arrow_parameter_default_does_not_decide_the_body() {
        let found = exported_functions(
            "d.ts",
            "export const expr = (s: string, g = () => {}) => s.length\n\
             export const block = (s: string, g = (x: number) => x) => { g(1) }\n",
        );
        let by = |n: &str| found.iter().find(|f| f.name == n).unwrap();
        assert_eq!(by("expr").returns, "unknown");
        assert_eq!(by("block").returns, "void");
    }

    #[test]
    fn a_class_with_a_rest_parameter_or_a_mutating_method_is_kept() {
        let classes = exported_classes(
            "c.ts",
            "export class Joiner { constructor(sep: string, ...parts: string[]) {} add(x: string, ...more: string[]): string { return x } }\n\
             export class Sorter { run(a: number[]): number { a.sort(); return a[0] } }\n\
             export class Ok { run(a: number[]): number { return a.length } }\n",
        );
        let by = |n: &str| classes.iter().find(|c| c.name == n).unwrap();
        assert!(
            by("Joiner")
                .blocker
                .as_deref()
                .unwrap()
                .contains("rest parameter")
        );
        assert!(
            crate::bridge::class_reason(by("Sorter"), &[], true)
                .unwrap()
                .contains("mutates")
        );
        assert_eq!(crate::bridge::class_reason(by("Ok"), &[], true), None);
    }

    #[test]
    fn reads_jsdoc_types_of_untyped_parameters() {
        let found = exported_functions(
            "m.js",
            "/**\n * @param {string} source\n * @param {?number} [limit]\n * @returns {string[]}\n */\n\
             export function parse(source, limit = 0) { return [] }\n\
             /** @param {...string} parts */\n\
             export const join = (...parts) => parts.join('')\n\
             /** @param {function(string): number} f */\n\
             export function apply(f, n = 1) {}\n\
             export function step(n = -1, delta = -0.5, bias = +2) { return n + delta + bias }\n",
        );
        let types = |i: usize| -> Vec<(&str, bool)> {
            found[i]
                .params
                .iter()
                .map(|p| (p.ts_type.as_str(), p.optional))
                .collect()
        };
        assert_eq!(types(0), [("string", false), ("(number) | null", true)]);
        assert_eq!(found[0].returns, "string[]");
        assert_eq!(types(1), [("(string)[]", true)]);
        assert_eq!(found[1].returns, "unknown");
        assert_eq!(types(2), [("unknown", false), ("number", true)]);
        assert_eq!(
            types(3),
            [("number", true), ("number", true), ("number", true)]
        );
    }

    #[test]
    fn listed_classes_use_the_export_name_and_keep_local_blockers() {
        let classes = exported_classes(
            "api.ts",
            "export { Local as Meter, type Private };\n\
             class Local { read(): number { return 1 } }\n\
             class Private {}\n\
             class Point { clone(): Point { return new Point() } }\n\
             class Hidden {}\n\
             export type { Hidden };\n\
             export { Point as Vector, Point };\n\
             export { Hidden as Other } from './other';\n\
             export class Direct { ping() {} }\n\
             export { Direct as Alias };\n",
        );
        assert_eq!(classes.len(), 5, "{classes:?}");
        let by = |n: &str| classes.iter().find(|c| c.name == n).unwrap();
        assert_eq!(by("Meter").line, 2);
        assert_eq!(by("Meter").methods[0].returns, "number");
        assert!(by("Meter").blocker.is_none());
        for name in ["Point", "Vector"] {
            assert!(
                by(name)
                    .blocker
                    .as_deref()
                    .unwrap()
                    .contains("returns an instance")
            );
        }
        assert_eq!(by("Direct").methods, by("Alias").methods);
    }

    #[test]
    fn all_aliases_of_one_class_share_a_blocker() {
        for text in [
            "class C {} export { C as A, C as B };",
            "export class C {} export { C as 'other-name' };",
            "export default class C {} export { C };",
            "class C {} export { C }; export default (C);",
            "class C {} export { C as A, C as default };",
        ] {
            let classes = exported_classes("named.mjs", text);
            assert_eq!(classes.len(), 2, "{text}");
            for c in &classes {
                assert!(
                    c.blocker
                        .as_deref()
                        .is_some_and(|b| b.contains("share one constructor")),
                    "{text}: {c:?}"
                );
            }
        }
        let single = exported_classes("named.ts", "class C {} export { C as A, type C as B };");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].blocker, None);
    }

    #[test]
    fn constructor_field_analysis_follows_the_enclosing_this() {
        for src in [
            "class C { constructor(n = (this.x = 1)) {} } export { C };",
            "class C { constructor() { class I { [this.x = 1]() {} } } } export { C };",
            "class C { constructor() { const I = class { [this.x = 1] = 2 }; } } export { C };",
            "class C { constructor() { class I extends (this.x = 1, Object) {} } } export { C };",
        ] {
            let classes = exported_classes("fields.mjs", src);
            assert_eq!(
                classes[0].blocker.as_deref(),
                Some("public field `x`"),
                "{src}"
            );
        }
        let safe = exported_classes(
            "safe.js",
            "class C { constructor() { class I { x = (this.y = 1); static { this.z = 2 } f() { this.w = 3 } } } } export { C };",
        );
        assert_eq!(safe[0].blocker, None);
        for name in ["eval", "arguments"] {
            let src = format!("class C {{}} export {{ C as {name} }};");
            let classes = exported_classes("strict.js", &src);
            assert!(
                classes[0]
                    .blocker
                    .as_deref()
                    .unwrap()
                    .contains("class binding")
            );
        }
    }

    #[test]
    fn class_fields_include_nested_assignment_targets_but_not_reads() {
        for (body, reason) in [
            ("[this.x] = [1]", "public field `x`"),
            ("({ point: [this.x = 1] } = input)", "public field `x`"),
            ("({ x: this[k] } = input)", "computed public field"),
            ("[...this.x] = values", "public field `x`"),
            ("for (this.x of input) {}", "public field `x`"),
            ("this.x++", "public field `x`"),
            ("(() => { [this.x] = [1] })()", "public field `x`"),
        ] {
            let src = format!("class C {{ constructor() {{ {body} }} }} export {{ C }};");
            let classes = exported_classes("fields.js", &src);
            assert_eq!(classes[0].blocker.as_deref(), Some(reason), "{body}");
        }
        let classes = exported_classes(
            "private.js",
            "class C { #n; constructor() { [this.#n] = [this.x]; function inner() { [this.y] = [1] } } } export { C };",
        );
        assert_eq!(classes[0].blocker, None);
    }

    #[test]
    fn constructor_assignments_keep_public_javascript_fields_in_the_original() {
        let classes = exported_classes(
            "objects.js",
            "class Backend { constructor(input) { if (input) this.gl = input.gl } }\n\
             class Dynamic { constructor(key) { this[key] = 1 } }\n\
             class Counter { #n; /**/ constructor() { this.#n = 1; function nested() { this.x = 2 } } }\n\
             export { Backend, Dynamic, Counter };\n",
        );
        assert_eq!(classes[0].blocker.as_deref(), Some("public field `gl`"));
        assert_eq!(classes[1].blocker.as_deref(), Some("computed public field"));
        assert_eq!(classes[2].blocker, None);
    }

    #[test]
    fn listed_javascript_classes_use_documented_signatures_and_default_parameters() {
        let classes = exported_classes(
            "coords.js",
            "class Spherical {\n\
                 /** @param {number} [radius=1] */\n\
                 constructor(radius = 1, enabled = false) {}\n\
                 /** @param {number} value\n\
                  * @return {Spherical} The same instance. */\n\
                 set(value) { this.radius = value; return this; }\n\
             }\n\
             export { Spherical as Coordinates };\n",
        );
        let c = &classes[0];
        assert_eq!(c.constructor[0].ts_type, "number");
        assert!(c.constructor[0].optional);
        assert_eq!(c.constructor[1].ts_type, "boolean");
        assert_eq!(c.methods[0].params[0].ts_type, "number");
        assert_eq!(c.methods[0].returns, "Spherical");
        assert!(
            c.blocker
                .as_deref()
                .unwrap()
                .contains("returns an instance")
        );
    }

    #[test]
    fn reads_classes() {
        let classes = exported_classes(
            "a.ts",
            "export class Counter {\n  private lines: string[] = []\n  #seen = 0\n  constructor(initial: string, private readonly sep = '\\n') {}\n\
             add(text: string): number { return 1 }\n  private hidden(): void {}\n  values(): string[] { return [] }\n}\n\
             export class Box extends Counter { get size(): number { return 1 } static of(): Box { return new Box('') } }\n\
             export class Point { x = 1\n  constructor(public y: number) {}\n  clone(): Point { return this } }\n",
        );
        assert_eq!(classes.len(), 3);
        let counter = &classes[0];
        assert_eq!(counter.blocker, None);
        assert_eq!(counter.constructor.len(), 2);
        assert_eq!(
            counter
                .methods
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            ["add", "values"]
        );
        let blocked = classes[1].blocker.as_deref().unwrap();
        assert!(
            blocked.contains("extends")
                && blocked.contains("accessor")
                && blocked.contains("static")
        );
        let point = classes[2].blocker.as_deref().unwrap();
        assert!(
            point.contains("public field `x`")
                && point.contains("parameter properties")
                && point.contains("returns an instance")
        );
    }

    #[test]
    fn notices_instanceof() {
        let found = exported_functions(
            "a.ts",
            "export function isErr(e: unknown): boolean { return e instanceof Error }\n\
             export const plain = (instanceofCount: number): number => instanceofCount\n",
        );
        assert!(found[0].uses_instanceof);
        assert!(!found[1].uses_instanceof);
    }

    #[test]
    fn reads_local_types() {
        let types = local_types(
            "a.ts",
            "export interface LineIndex { readonly line: (n: number) => string }\ntype Id = string\n",
        );
        let names: Vec<&str> = types.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["LineIndex", "Id"]);
        assert!(types[0].text.contains("=>") && !types[0].alias);
        assert_eq!((types[1].text.as_str(), types[1].alias), ("string", true));
    }

    #[test]
    fn reads_reexports_and_imported_names_exported_again() {
        let found = reexports(
            "index.ts",
            "import { a as b } from './a'\nimport type { T } from './t'\nexport * from './all'\n\
             export * as ns from './ns'\nexport { x, y as z } from './xy'\n\
             export type { U } from './u'\nexport { b, T }\n",
        );
        assert_eq!(
            found,
            [
                ReExport::All("./all".into()),
                ReExport::Named(
                    "./xy".into(),
                    vec![("x".into(), "x".into()), ("y".into(), "z".into())]
                ),
                ReExport::Named("./a".into(), vec![("a".into(), "b".into())]),
            ]
        );
    }

    #[test]
    fn reads_export_lists() {
        let found = exported_functions(
            "a.js",
            "function printDoc(doc, options) { return doc }\n\
             const width = (text) => text.length\n\
             function hidden() {}\n\
             const value = 1\n\
             export { printDoc, width as getWidth, value };\n",
        );
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["printDoc", "getWidth"]);
        assert_eq!(found[0].params.len(), 2);
        assert_eq!(found[1].line, 2);
    }

    #[test]
    fn reads_commonjs_exports() {
        let found = exported_functions(
            "a.js",
            "\"use strict\";\n\
             async function lintText(args, text) { return text }\n\
             const width = (text) => text.length\n\
             function helper() {}\n\
             const value = 1\n\
             module.exports = { lintText, getWidth: width, value, other: () => 1 };\n\
             module.exports.helper = helper;\n",
        );
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["lintText", "getWidth", "other", "helper"]);
        assert!(found[0].is_async);
        assert_eq!(found[0].params.len(), 2);
        let exported = exported_functions("b.js", "function f(a) {}\nexports.f = f;\n");
        assert_eq!(exported.len(), 1);
        assert!(exported_functions("c.js", "function f() {}\nfoo.exports = { f };\n").is_empty());
    }

    #[test]
    fn reads_every_common_commonjs_form() {
        let names = |source: &str| -> Vec<(String, bool)> {
            exported_functions("a.js", source)
                .into_iter()
                .map(|f| (f.name, f.whole_module))
                .collect()
        };
        for (source, want) in [
            (
                "function slug(s) { return s }\nmodule.exports = slug;\n",
                vec![("default", true)],
            ),
            (
                "module.exports = function (s) { return s }\n",
                vec![("default", true)],
            ),
            ("module.exports = (s) => s\n", vec![("default", true)]),
            (
                "exports.two = function (s) { return s }\nexports.three = (s) => s\n",
                vec![("two", false), ("three", false)],
            ),
            ("module.exports.x = (s) => s\n", vec![("x", false)]),
            ("exports[\"y\"] = (s) => s\n", vec![("y", false)]),
            (
                "module.exports = { a: (s) => s, b(s) { return s }, 'c': function (s) { return s } }\n",
                vec![("a", false), ("b", false), ("c", false)],
            ),
            (
                "function slug(s) { return s }\nexports = module.exports = slug\nexports.other = (s) => s\n",
                vec![("default", true), ("other", false)],
            ),
            (
                "function slug(s) { return s }\nexports.default = slug\n",
                vec![("default", false)],
            ),
            (
                "function which(s) { return s }\nconst sync = (s) => s\nwhich.sync = sync\nmodule.exports = which\nwhich.other = (s) => s\nwhich.prototype = {}\n",
                vec![("default", true), ("sync", false), ("other", false)],
            ),
            (
                "const a = (s) => s\nconst api = { a, b(s) { return s } }\napi.c = (s) => s\nmodule.exports = api\n",
                vec![("a", false), ("b", false), ("c", false)],
            ),
            (
                "const env = (s) => s\nmodule.exports = env\nmodule.exports.default = env\n",
                vec![("default", true)],
            ),
            (
                "const f = (s) => s\nmodule.exports = Object.assign(f, { g: f })\n",
                vec![],
            ),
            (
                "exports.a = (s) => s\nexports.a = (s) => s + 1\n",
                vec![("a", false)],
            ),
            (
                "exports.gone = (s) => s\nmodule.exports = (s) => s\n",
                vec![("default", true)],
            ),
            (
                "exports.gone = (s) => s\nmodule.exports = make((s) => s)\n",
                vec![],
            ),
            (
                "module.exports = (s) => s\nexports.lost = (s) => s\nmodule.exports.kept = (s) => s\n",
                vec![("default", true), ("kept", false)],
            ),
            (
                "module.exports = (s) => s\nexports = module.exports\nexports.back = (s) => s\n",
                vec![("default", true), ("back", false)],
            ),
            (
                "module.exports = {}\nmodule.exports = exports\nexports.a = (s) => s\n",
                vec![("a", false)],
            ),
            (
                "exports = exports\nexports.a = (s) => s\n",
                vec![("a", false)],
            ),
            (
                "module.exports = Object.assign(exports, {})\nexports.a = (s) => s\n",
                vec![("a", false)],
            ),
            (
                "exports.a = (s) => s\nmodule.exports = Object.assign(exports, { b: 1 })\n",
                vec![("a", false)],
            ),
            (
                "const lib = require('lib')\nmodule.exports = lib\nexports.n = 1\n",
                vec![],
            ),
            (
                "module.exports = { get a() { return 1 }, ...rest, b: 1 }\n",
                vec![],
            ),
        ] {
            let want: Vec<(String, bool)> =
                want.into_iter().map(|(n, w)| (n.to_string(), w)).collect();
            assert_eq!(names(source), want, "{source}");
        }
    }

    #[test]
    fn the_last_write_to_a_commonjs_name_is_the_one_read() {
        for (source, arity) in [
            (
                "const api = {}\napi.f = () => 1\nmodule.exports = api\nmodule.exports.f = (a, b) => a\n",
                2,
            ),
            (
                "const api = {}\nmodule.exports = api\nmodule.exports.f = (a, b) => a\napi.f = () => 1\n",
                0,
            ),
        ] {
            let found = exported_functions("a.js", source);
            assert_eq!(found.len(), 1, "{source}");
            assert_eq!(found[0].params.len(), arity, "{source}");
        }
    }

    #[test]
    fn a_computed_class_key_reads_the_receiver_of_the_function_around_it() {
        for (source, blocked) in [
            (
                "exports.pick = function () { class C { [this.key]() {} } return new C() }\n",
                true,
            ),
            (
                "exports.pick = function () { class C { get() { return this.key } } return new C().get() }\n",
                false,
            ),
        ] {
            let found = exported_functions("a.js", source);
            let on_itself = found[0]
                .blocker
                .as_deref()
                .is_some_and(|b| b.contains("uses `this`"));
            assert_eq!(on_itself, blocked, "{source}");
        }
    }

    #[test]
    fn a_commonjs_function_keeps_its_types_and_one_that_uses_this_stays() {
        let found = exported_functions(
            "a.js",
            "/** @param {string} s\n * @returns {number} */\nexports.size = function (s) { return s.length }\n\
             module.exports.of = {}\n\
             exports.own = function () { return this.size('a') }\n\
             exports.inner = function (s) { return [s].map(function () { return this }) }\n\
             function Old(x) { this.x = x }\nexports.Old = Old\n",
        );
        let by = |n: &str| found.iter().find(|f| f.name == n).unwrap();
        assert_eq!(by("size").params[0].ts_type, "string");
        assert_eq!(by("size").returns, "number");
        assert_eq!(by("size").line, 3);
        for name in ["own", "Old"] {
            assert!(by(name).blocker.as_deref().unwrap().contains("`this`"));
        }
        assert_eq!(by("inner").blocker, None);
    }

    #[test]
    fn process_emit_warning_is_ported_with_a_warning() {
        let found = exported_functions(
            "a.ts",
            "export function deprecatedSum(a: number, b: number): number {\n\
               process.emitWarning('old', 'DeprecationWarning');\n  return a + b;\n}\n\
             export const warnsLoudly = (n: number): number => {\n\
               process.emitWarning('x');\n  console.warn(n);\n  return n;\n};\n\
             export const plain = (n: number): number => n;\n",
        );
        let get = |name: &str| found.iter().find(|f| f.name == name).unwrap();
        assert_eq!(get("deprecatedSum").blocker, None);
        assert_eq!(
            get("deprecatedSum").warnings,
            [crate::lang::effects::NODE_EMITS_WARNING]
        );
        assert!(
            get("warnsLoudly")
                .blocker
                .as_deref()
                .is_some_and(|b| b.starts_with("prints (`console.warn`)"))
        );
        assert!(get("plain").warnings.is_empty());
    }

    #[test]
    fn imported_process_names_are_ported_with_a_warning() {
        use crate::lang::effects::NODE_EMITS_WARNING;
        for (imports, call) in [
            (
                "import { emitWarning } from 'node:process';",
                "emitWarning('old')",
            ),
            (
                "import { emitWarning } from 'process';",
                "emitWarning('old')",
            ),
            (
                "import { emitWarning as warn } from 'process';",
                "warn('old')",
            ),
            ("import proc from 'process';", "proc.emitWarning('old')"),
            (
                "import * as proc from 'node:process';",
                "proc.emitWarning('old')",
            ),
            (
                "import { default as proc } from 'process';",
                "proc.emitWarning('old')",
            ),
            ("const { emitWarning } = process;", "emitWarning('old')"),
            ("const { emitWarning: warn } = process;", "warn('old')"),
            (
                "export const { emitWarning } = process;",
                "emitWarning('old')",
            ),
            (
                "const { emitWarning } = require('process');",
                "emitWarning('old')",
            ),
            (
                "const proc = require('node:process');",
                "proc.emitWarning('old')",
            ),
        ] {
            let source = format!(
                "{imports}\nexport function old(n: number): number {{\n  {call};\n  return n;\n}}\n\
                 export const plain = (n: number): number => n;\n"
            );
            let found = exported_functions("a.ts", &source);
            let get = |name: &str| found.iter().find(|f| f.name == name).unwrap();
            assert_eq!(get("old").blocker, None, "{source}");
            assert_eq!(get("old").warnings, [NODE_EMITS_WARNING], "{source}");
            assert!(get("plain").warnings.is_empty());
        }
        // not from `process`, or not imported at all
        for source in [
            "import { emitWarning } from './mine';\nexport function f(n: number): number {\n  emitWarning('x');\n  return n;\n}\n",
            "const { emitWarning } = require('./mine');\nexport function f(n: number): number {\n  emitWarning('x');\n  return n;\n}\n",
            "export function f(n: number): number {\n  emitWarning('x');\n  return n;\n}\n",
            "// import { emitWarning } from 'process';\nexport function f(n: number): number {\n  emitWarning('x');\n  return n;\n}\n",
            "import type { emitWarning } from 'process';\nexport function f(n: number): number {\n  emitWarning('x');\n  return n;\n}\n",
        ] {
            let found = exported_functions("a.ts", source);
            assert!(found[0].warnings.is_empty(), "{source}");
        }
    }

    #[test]
    fn rest_containers_are_copies_but_their_nested_objects_remain_shared() {
        let fns = exported_functions(
            "rest.ts",
            r#"
            export function own({...copy}: {n:number}): number { copy.n = 7; return copy.n }
            export const array = ([...copy]: number[]) => { copy.push(1); copy[0] = 2; return copy }
            export function nested({...copy}: any) { copy.obj.n = 7; return copy }
            export const indexed = ([...copy]: any[]) => { copy[0].n = 7; return copy }
            export function shared({obj}: any) { obj.n = 7; return obj }
        "#,
        );
        assert_eq!(fns.len(), 5);
        for f in &fns[..2] {
            assert!(f.mutates.is_empty(), "{f:?}");
        }
        for f in &fns[2..] {
            assert_eq!(f.mutates, ["arg0"], "{f:?}");
        }
    }

    #[test]
    fn destructured_writes_use_one_wire_name_per_argument() {
        let found = exported_functions(
            "a.ts",
            r#"
            export function update({process}: {process: {argv0: string}}): number {
                process.argv0 = "new"; return 1;
            }
            export const edit = (x: number[], {payload: {item: process, other}}: any): number => {
                other.push(2); process.argv0 = "new"; x.push(1); return 2;
            };
            export function read({process}: {process: {argv0: string}}): string {return process.argv0}
        "#,
        );
        assert_eq!(found[0].blocker, None);
        assert_eq!(found[0].mutates, ["arg0"]);
        assert_eq!(found[1].mutates, ["x", "arg1"]);
        assert_eq!(found[2].blocker, None);
        assert!(found[2].mutates.is_empty());
    }

    #[test]
    fn destructuring_shadows_process_by_binding_not_wire_name() {
        let found = exported_functions("a.ts", "
            export function label({process}: {process: {argv0: string}}): string { return process.argv0 }
            export const local = ({item: process}: {item: {argv0: string}}): string => process.argv0
            export const globalRead = ({process: item}: {process: string}): string => process.argv0
        ");
        assert_eq!(found[0].params[0].name, "arg0");
        assert_eq!(found[0].blocker, None);
        assert_eq!(found[1].blocker, None);
        assert!(
            found[2]
                .blocker
                .as_deref()
                .is_some_and(|s| s.contains("environment"))
        );
    }

    #[test]
    fn declare_fields_do_not_hide_constructor_mutations() {
        let classes = exported_classes(
            "a.ts",
            "export class Cache { declare value: number; constructor(a: number[]) { a.push(1) } read(): number { return 0 } }",
        );
        assert!(
            classes[0]
                .blocker
                .as_deref()
                .unwrap()
                .contains("constructor")
        );
    }

    #[test]
    fn declare_class_fields_are_type_only_and_do_not_block_a_class() {
        let classes = exported_classes(
            "a.ts",
            "export class Cache {\n  declare hidden: string\n  constructor(seed: string) {}\n  read(): string { return '' }\n}\n",
        );
        assert_eq!(classes.len(), 1);
        assert_eq!(classes[0].blocker, None, "{:?}", classes[0]);
        assert_eq!(classes[0].methods.len(), 1);
    }
}
