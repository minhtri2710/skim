//! tsconfig.json as TypeScript 5.9 reads it, and the options contract that hands its result to tsrs.
//!
//! The parse is TypeScript 5.9's (readConfigFile, parseJsonConfigFileContent with extends, ${configDir} templates and
//! the include/exclude/files specs), with its diagnostics. The contract then turns the TypeScript 5 options into tsrs
//! `CompilerOptions`: explicit values as given, and every option whose TypeScript 5 default differs from tsrs's
//! (target, module, moduleResolution, strict, types, libReplacement, ...) stored as TypeScript 5 computes it, so tsrs
//! getters see TypeScript 5 values. Node10 and Classic stay as they are for skim's resolver (resolver.rs).
use std::sync::Arc;

use indexmap::IndexMap;
use tsrs_ast::{Kind, Node, SourceFile, SourceFileParseOptions};
use tsrs_core::collections::OrderedMap;
use tsrs_core::tspath::{self, ComparePathsOptions};
use tsrs_core::{
    CompilerOptions, JsxEmit, ModuleDetectionKind, ModuleKind, ModuleResolutionKind, NewLineKind,
    P, ProjectReference, ScriptKind, ScriptTarget, Tristate,
};
use tsrs_module::ResolutionHost;
use tsrs_tsoptions::CompilerOptionsValue;
use tsrs_vfs::FS;

use super::filematch::{self, Specs};
use super::ts5opts::{BUILD, COMMON_WITH_BUILD, COMPILER, TYPE_ACQUISITION, WATCH};
use crate::js::{self, Value};

/// An enum option value: a number, or a lib file name.
#[derive(Clone, Copy)]
pub(super) enum V {
    N(i32),
    S(&'static str),
}

pub(super) enum Ty {
    Bool,
    Str,
    Num,
    Obj,
    List(&'static Opt),
    ListOrElement(&'static Opt),
    /// The names and values, and the deprecated names left out of the "must be" message.
    Enum(&'static [(&'static str, V)], &'static [&'static str]),
}

/// A TypeScript 5.9 option declaration.
pub(super) struct Opt {
    pub name: &'static str,
    pub ty: Ty,
    pub cmd_only: bool,
    pub file_path: bool,
    /// listPreserveFalsyValues
    pub falsy: bool,
    /// allowConfigDirTemplateSubstitution
    pub template: bool,
}

const fn opt(name: &'static str, ty: Ty) -> Opt {
    Opt {
        name,
        ty,
        cmd_only: false,
        file_path: false,
        falsy: false,
        template: false,
    }
}

static EXTENDS_ELEMENT: Opt = opt("extends", Ty::Str);
static EXTENDS: Opt = opt("extends", Ty::ListOrElement(&EXTENDS_ELEMENT));
static FILES_ELEMENT: Opt = opt("files", Ty::Str);
static FILES: Opt = opt("files", Ty::List(&FILES_ELEMENT));
static INCLUDE_ELEMENT: Opt = opt("include", Ty::Str);
static INCLUDE: Opt = opt("include", Ty::List(&INCLUDE_ELEMENT));
static EXCLUDE_ELEMENT: Opt = opt("exclude", Ty::Str);
static EXCLUDE: Opt = opt("exclude", Ty::List(&EXCLUDE_ELEMENT));
static REFERENCES_ELEMENT: Opt = opt("references", Ty::Obj);
static REFERENCES: Opt = opt("references", Ty::List(&REFERENCES_ELEMENT));
static COMPILE_ON_SAVE: Opt = opt("compileOnSave", Ty::Bool);

const CONFIG_DIR: &str = "${configDir}";

/// The options of one config as TypeScript 5 holds them: option name to value, None for a property set to undefined
/// (it still overrides an inherited value).
pub(super) type Opts = IndexMap<String, Option<Value>>;

// ---- diagnostics ----

/// A TypeScript 5 diagnostic: code, message text, and the file, line and column of a diagnostic in a config file.
#[derive(Clone, Debug, PartialEq)]
pub struct Diag {
    pub code: i32,
    pub text: String,
    pub at: Option<(String, usize, u32)>,
}

fn message(code: i32) -> &'static str {
    match code {
        1136 => "Property assignment expected.",
        1327 => "String literal with double quotes expected.",
        1328 => {
            "Property value can only be string literal, numeric literal, 'true', 'false', 'null', object literal or array literal."
        }
        5010 => "File specification cannot end in a recursive directory wildcard ('**'): '{0}'.",
        5023 => "Unknown compiler option '{0}'.",
        5024 => "Compiler option '{0}' requires a value of type {1}.",
        5025 => "Unknown compiler option '{0}'. Did you mean '{1}'?",
        5065 => {
            "File specification cannot contain a parent directory ('..') that appears after a recursive directory wildcard ('**'): '{0}'."
        }
        5078 => "Unknown watch option '{0}'.",
        5079 => "Unknown watch option '{0}'. Did you mean '{1}'?",
        5083 => "Cannot read file '{0}'.",
        5092 => "The root value of a '{0}' file must be an object.",
        5093 => "Compiler option '--{0}' may only be used with '--build'.",
        6046 => "Argument for '{0}' option must be: {1}.",
        6053 => "File '{0}' not found.",
        6114 => "Unknown option 'excludes'. Did you mean 'exclude'?",
        6258 => "'{0}' should be set inside the 'compilerOptions' object of the config json file",
        6266 => "Option '{0}' can only be specified on command line.",
        6369 => "Option '--build' must be the first command line argument.",
        8009 => "The '{0}' modifier can only be used in TypeScript files.",
        17010 => "Unknown type acquisition option '{0}'.",
        17018 => "Unknown type acquisition option '{0}'. Did you mean '{1}'?",
        18000 => "Circularity detected while resolving configuration: {0}",
        18002 => "The 'files' list in config file '{0}' is empty.",
        18051 => "Compiler option '{0}' cannot be given an empty string.",
        _ => unreachable!("message {code}"),
    }
}

fn format_message(code: i32, args: &[&str]) -> String {
    let mut text = message(code).to_string();
    for (i, a) in args.iter().enumerate() {
        text = text.replacen(&format!("{{{i}}}"), a, 1);
    }
    text
}

/// A config file parsed as JSON, for diagnostics at its nodes.
#[derive(Clone, Copy)]
struct Src {
    sf: P<SourceFile>,
}

impl Src {
    fn at(self, pos: u32) -> (String, usize, u32) {
        let (line, col) =
            tsrs_scanner::get_ecma_line_and_utf16_character_of_position(&*self.sf, pos);
        (self.sf.file_name().to_string(), line, col)
    }
}

/// createDiagnosticForNodeInSourceFileOrCompilerDiagnostic.
fn diag(src: Option<Src>, node: Option<P<Node>>, code: i32, args: &[&str]) -> Diag {
    let at = match (src, node) {
        (Some(src), Some(node)) => tsrs_scanner::get_error_range_for_node(src.sf, node)
            .source_pos()
            .map(|p| src.at(p)),
        _ => None,
    };
    Diag {
        code,
        text: format_message(code, args),
        at,
    }
}

/// ts.formatDiagnostics with "\n"; file names relative to the current directory of the process.
pub fn format_diagnostics(diags: &[Diag], cwd: &str) -> String {
    let mut out = String::new();
    for d in diags {
        if let Some((file, line, col)) = &d.at {
            let rel = tspath::convert_to_relative_path(
                file,
                &ComparePathsOptions {
                    use_case_sensitive_file_names: true,
                    current_directory: cwd.to_string(),
                },
            );
            out.push_str(&format!("{rel}({},{}): ", line + 1, col + 1));
        }
        out.push_str(&format!("error TS{}: {}\n", d.code, d.text));
    }
    out
}

// ---- JSON values ----

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn is_truthy(v: Option<&Value>) -> bool {
    v.is_some_and(truthy)
}

/// The keys a for-in loop visits.
fn for_in_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Object(o) => o.keys(),
        Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
        Value::String(s) => (0..js::utf16_len(s)).map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn member<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key
            .parse::<usize>()
            .ok()
            .filter(|i| i.to_string() == key)
            .and_then(|i| a.get(i)),
        _ => None,
    }
}

/// The elements TypeScript's map() visits in an array-like value.
fn array_like(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::String(s) => s
            .encode_utf16()
            .map(|u| Value::String(String::from_utf16_lossy(&[u])))
            .collect(),
        _ => Vec::new(),
    }
}

// ---- JSON syntax to values (convertToJson) ----

/// What an object literal is converted against: the root of a tsconfig, one of its option objects, or an option.
#[derive(Clone, Copy)]
enum Decl {
    Root,
    Compiler,
    Watch,
    TypeAcquisition,
    Opt(&'static Opt),
}

impl Decl {
    fn name(self) -> Option<&'static str> {
        match self {
            Decl::Root => None,
            Decl::Compiler => Some("compilerOptions"),
            Decl::Watch => Some("watchOptions"),
            Decl::TypeAcquisition => Some("typeAcquisition"),
            Decl::Opt(o) => Some(o.name),
        }
    }

    fn type_string(self) -> String {
        match self {
            Decl::Opt(o) => type_string(o),
            _ => "object".into(),
        }
    }

    fn element(self) -> Option<Decl> {
        match self {
            Decl::Opt(Opt {
                ty: Ty::List(e) | Ty::ListOrElement(e),
                ..
            }) => Some(Decl::Opt(e)),
            _ => None,
        }
    }

    fn element_option(self, key: &str) -> Option<Decl> {
        let find =
            |table: &'static [Opt]| table.iter().rev().find(|o| o.name == key).map(Decl::Opt);
        match self {
            Decl::Root => match key {
                "compilerOptions" => Some(Decl::Compiler),
                "watchOptions" => Some(Decl::Watch),
                "typeAcquisition" => Some(Decl::TypeAcquisition),
                "extends" => Some(Decl::Opt(&EXTENDS)),
                "references" => Some(Decl::Opt(&REFERENCES)),
                "files" => Some(Decl::Opt(&FILES)),
                "include" => Some(Decl::Opt(&INCLUDE)),
                "exclude" => Some(Decl::Opt(&EXCLUDE)),
                "compileOnSave" => Some(Decl::Opt(&COMPILE_ON_SAVE)),
                _ => None,
            },
            Decl::Compiler => find(COMPILER),
            Decl::Watch => find(WATCH),
            Decl::TypeAcquisition => find(TYPE_ACQUISITION),
            Decl::Opt(_) => None,
        }
    }
}

/// Receives each property set while converting a config file (onPropertySet).
trait Notifier {
    /// The one list every diagnostic of the conversion goes to, in order.
    fn errors(&mut self) -> &mut Vec<Diag>;
    fn on_property_set(
        &mut self,
        key: &str,
        value: Option<Value>,
        prop: P<Node>,
        parent: Option<Decl>,
        option: Option<Decl>,
    );
}

struct Converter<'n> {
    src: Src,
    errors: Vec<Diag>,
    notifier: Option<&'n mut dyn Notifier>,
    root: Option<Decl>,
}

impl Converter<'_> {
    fn is_double_quoted(&self, node: P<Node>) -> bool {
        if node.kind() != Kind::StringLiteral {
            return false;
        }
        let text = self.src.sf.text();
        let start = tsrs_scanner::skip_trivia(text, node.pos().expect_source("json node")) as usize;
        text.as_bytes().get(start) == Some(&b'"')
    }

    fn error(&mut self, node: P<Node>, code: i32, args: &[&str]) {
        let d = diag(Some(self.src), Some(node), code, args);
        match self.notifier.as_deref_mut() {
            Some(n) => n.errors().push(d),
            None => self.errors.push(d),
        }
    }

    fn object(&mut self, node: P<Node>, object_option: Option<Decl>) -> Value {
        let mut result = js::Object::new();
        for &element in node.properties() {
            if element.kind() != Kind::PropertyAssignment {
                self.error(element, 1136, &[]);
                continue;
            }
            if let Some(q) = element.question_token() {
                self.error(q, 8009, &["?"]);
            }
            let name = element.name().expect("property name");
            if !self.is_double_quoted(name) {
                self.error(name, 1327, &[]);
            }
            let key = if tsrs_ast::is_computed_non_literal_name(name) {
                None
            } else {
                tsrs_ast::try_get_text_of_property_name(name)
            };
            let option = match (&key, object_option) {
                (Some(k), Some(o)) if !k.is_empty() => o.element_option(k),
                _ => None,
            };
            let value = self.value(element.initializer().expect("property value"), option);
            if let Some(key) = key {
                if let Some(v) = &value {
                    result.insert(key.clone(), v.clone());
                } else {
                    result.insert(key.clone(), Value::Null);
                }
                if let Some(n) = self.notifier.as_deref_mut() {
                    n.on_property_set(&key, value, element, object_option, option);
                }
            }
        }
        Value::Object(result)
    }

    /// convertPropertyValueToJson: None for undefined.
    fn value(&mut self, node: P<Node>, option: Option<Decl>) -> Option<Value> {
        match node.kind() {
            Kind::TrueKeyword => return Some(Value::Bool(true)),
            Kind::FalseKeyword => return Some(Value::Bool(false)),
            Kind::NullKeyword => return Some(Value::Null),
            Kind::StringLiteral => {
                if !self.is_double_quoted(node) {
                    self.error(node, 1327, &[]);
                }
                return Some(Value::String(node.text().to_string()));
            }
            Kind::NumericLiteral => {
                return Some(Value::Number(tsrs_core::jsnum::from_string(node.text()).0));
            }
            Kind::PrefixUnaryExpression => {
                let p = node.as_prefix_unary_expression();
                if p.operator == Kind::MinusToken && p.operand.kind() == Kind::NumericLiteral {
                    return Some(Value::Number(
                        -tsrs_core::jsnum::from_string(p.operand.text()).0,
                    ));
                }
            }
            Kind::ObjectLiteralExpression => return Some(self.object(node, option)),
            Kind::ArrayLiteralExpression => {
                let element = option.and_then(Decl::element);
                return Some(Value::Array(
                    node.elements()
                        .iter()
                        .filter_map(|&e| self.value(e, element))
                        .collect(),
                ));
            }
            _ => {}
        }
        match option {
            Some(o) => {
                let ty = o.type_string();
                self.error(node, 5024, &[o.name().unwrap_or_default(), &ty]);
            }
            None => self.error(node, 1328, &[]),
        }
        None
    }

    /// convertConfigFileToObject.
    fn config_file_to_object(&mut self) -> Value {
        let root = self
            .src
            .sf
            .as_node()
            .statements()
            .first()
            .and_then(|s| s.expression());
        let Some(root) = root else {
            return Value::Object(js::Object::new());
        };
        if root.kind() != Kind::ObjectLiteralExpression {
            let name = if tspath::get_base_file_name(self.src.sf.file_name()) == "jsconfig.json" {
                "jsconfig.json"
            } else {
                "tsconfig.json"
            };
            self.error(root, 5092, &[name]);
            if root.kind() == Kind::ArrayLiteralExpression
                && let Some(&first) = root
                    .elements()
                    .iter()
                    .find(|e| e.kind() == Kind::ObjectLiteralExpression)
            {
                return self.value(first, self.root).unwrap_or(Value::Null);
            }
            return Value::Object(js::Object::new());
        }
        self.value(root, self.root).unwrap_or(Value::Null)
    }
}

fn parse_json_text(file_name: &str, text: &str) -> P<SourceFile> {
    let opts = SourceFileParseOptions {
        file_name: file_name.to_string(),
        path: tspath::Path::new(file_name),
        ..Default::default()
    };
    tsrs_parser::parse_source_file(opts, text, ScriptKind::JSON)
}

/// The value checks the tsrs JSON parser appends after parsing (validateJsonValue), as (code, position): TypeScript 5's
/// parser has none; its converter reports these with the option they belong to.
fn json_validation(sf: P<SourceFile>, node: Option<P<Node>>, out: &mut Vec<(i32, u32)>) {
    let Some(node) = node else { return };
    let text = sf.text();
    let span = |n: P<Node>| {
        let pos = n.pos().expect_source("json node");
        if tsrs_ast::node_is_missing(Some(n)) {
            pos
        } else {
            tsrs_scanner::skip_trivia(text, pos)
        }
    };
    let double_quoted = |n: P<Node>| {
        n.kind() == Kind::StringLiteral && text.as_bytes().get(span(n) as usize) != Some(&b'\'')
    };
    match node.kind() {
        Kind::TrueKeyword | Kind::FalseKeyword | Kind::NullKeyword | Kind::NumericLiteral => {}
        Kind::StringLiteral => {
            if !double_quoted(node) {
                out.push((1327, span(node)));
            }
        }
        Kind::PrefixUnaryExpression => {
            let p = node.as_prefix_unary_expression();
            if p.operator != Kind::MinusToken || p.operand.kind() != Kind::NumericLiteral {
                out.push((1328, span(node)));
            }
        }
        Kind::ObjectLiteralExpression => {
            for &element in node.properties() {
                if element.kind() != Kind::PropertyAssignment {
                    out.push((1136, span(element)));
                    continue;
                }
                if let Some(name) = element.name()
                    && !double_quoted(name)
                {
                    out.push((1327, span(name)));
                }
                json_validation(sf, element.initializer(), out);
            }
        }
        Kind::ArrayLiteralExpression => {
            for &e in node.elements() {
                json_validation(sf, Some(e), out);
            }
        }
        _ => out.push((1328, span(node))),
    }
}

/// The parse diagnostics TypeScript 5's JSON parser reports: the tsrs ones without its trailing value checks.
fn parse_diagnostics(sf: P<SourceFile>) -> Vec<Diag> {
    let src = Src { sf };
    let mut all: Vec<_> = sf.diagnostics().to_vec();
    let mut checks = Vec::new();
    json_validation(
        sf,
        sf.as_node()
            .statements()
            .first()
            .and_then(|s| s.expression()),
        &mut checks,
    );
    if checks.len() <= all.len() {
        let tail = &all[all.len() - checks.len()..];
        if tail
            .iter()
            .zip(&checks)
            .all(|(d, (code, pos))| d.code() == *code && d.pos() == Some(*pos))
        {
            all.truncate(all.len() - checks.len());
        }
    }
    all.iter()
        .map(|d| Diag {
            code: d.code(),
            text: d.localize(),
            at: d.pos().map(|p| src.at(p)),
        })
        .collect()
}

// ---- option values (convertJsonOption) ----

fn type_string(o: &Opt) -> String {
    match &o.ty {
        Ty::ListOrElement(e) => format!("{} or Array", type_string(e)),
        Ty::List(_) => "Array".into(),
        Ty::Bool => "boolean".into(),
        Ty::Num => "number".into(),
        Ty::Obj => "object".into(),
        Ty::Str | Ty::Enum(..) => "string".into(),
    }
}

fn is_options_value(o: &'static Opt, v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => !std::ptr::eq(o, &EXTENDS),
        Some(v) => match &o.ty {
            Ty::List(_) => matches!(v, Value::Array(_)),
            Ty::ListOrElement(e) => matches!(v, Value::Array(_)) || is_options_value(e, Some(v)),
            Ty::Bool => matches!(v, Value::Bool(_)),
            Ty::Num => matches!(v, Value::Number(_)),
            Ty::Str | Ty::Enum(..) => matches!(v, Value::String(_)),
            Ty::Obj => !matches!(v, Value::Bool(_) | Value::Number(_) | Value::String(_)),
        },
    }
}

fn starts_with_config_dir(s: &str) -> bool {
    s.len() >= CONFIG_DIR.len()
        && s.is_char_boundary(CONFIG_DIR.len())
        && s[..CONFIG_DIR.len()].eq_ignore_ascii_case(CONFIG_DIR)
}

/// The excludeDirectories/excludeFiles validation (specToDiagnostic without the trailing recursion check).
fn invalid_dot_dot_after_recursive_wildcard(s: &str) -> bool {
    let wildcard = if s.starts_with("**/") {
        Some(0)
    } else {
        s.find("/**/")
    };
    let Some(wildcard) = wildcard else {
        return false;
    };
    let last_dot = if s.ends_with("/..") {
        Some(s.len())
    } else {
        s.rfind("/../")
    };
    last_dot.is_some_and(|d| d > wildcard)
}

/// Where a value sits in a config file, for diagnostics.
#[derive(Clone, Copy, Default)]
struct At {
    src: Option<Src>,
    prop: Option<P<Node>>,
    value: Option<P<Node>>,
}

impl At {
    fn name(self) -> Option<P<Node>> {
        self.prop.and_then(|p| p.name())
    }

    fn element(self, index: usize) -> At {
        At {
            value: self.value.and_then(|v| v.elements().get(index).copied()),
            ..self
        }
    }
}

/// convertJsonOption: the option's value, None for undefined.
fn convert_option(
    o: &'static Opt,
    value: Option<&Value>,
    base: &str,
    errors: &mut Vec<Diag>,
    at: At,
) -> Option<Value> {
    if o.cmd_only {
        errors.push(diag(at.src, at.name(), 6266, &[o.name]));
        return None;
    }
    if !is_options_value(o, value) {
        errors.push(diag(at.src, at.value, 5024, &[o.name, &type_string(o)]));
        return None;
    }
    match (&o.ty, value) {
        (Ty::List(e), Some(Value::Array(items))) => {
            Some(convert_list(o, e, items, base, errors, at))
        }
        (Ty::ListOrElement(e), Some(Value::Array(items))) => {
            Some(convert_list(o, e, items, base, errors, at))
        }
        (Ty::ListOrElement(e), v) => convert_option(e, v, base, errors, at),
        (_, None | Some(Value::Null)) => None,
        (Ty::Enum(map, deprecated), Some(Value::String(s))) => {
            let key = js::to_lower(s);
            match map.iter().find(|(k, _)| *k == key) {
                Some((_, V::N(n))) => Some(Value::Number(f64::from(*n))),
                Some((_, V::S(s))) => Some(Value::String((*s).to_string())),
                None => {
                    let names: Vec<String> = map
                        .iter()
                        .filter(|(k, _)| !deprecated.contains(k))
                        .map(|(k, _)| format!("'{k}'"))
                        .collect();
                    errors.push(diag(
                        at.src,
                        at.value,
                        6046,
                        &[&format!("--{}", o.name), &names.join(", ")],
                    ));
                    None
                }
            }
        }
        (_, Some(v)) => {
            if o.name == "excludeDirectory" || o.name == "excludeFile" {
                let spec = v.as_str().unwrap_or_default();
                if invalid_dot_dot_after_recursive_wildcard(spec) {
                    errors.push(diag(at.src, at.value, 5065, &[spec]));
                    return None;
                }
            }
            match v {
                Value::String(s) if o.file_path => {
                    let s = tspath::normalize_slashes(s);
                    let s = if starts_with_config_dir(&s) {
                        s
                    } else {
                        tspath::get_normalized_absolute_path(&s, base)
                    };
                    Some(Value::String(if s.is_empty() { ".".into() } else { s }))
                }
                v => Some(v.clone()),
            }
        }
    }
}

fn convert_list(
    o: &Opt,
    element: &'static Opt,
    items: &[Value],
    base: &str,
    errors: &mut Vec<Diag>,
    at: At,
) -> Value {
    let converted = items
        .iter()
        .enumerate()
        .map(|(i, v)| convert_option(element, Some(v), base, errors, at.element(i)));
    Value::Array(
        converted
            .filter_map(|v| {
                if o.falsy {
                    Some(v.unwrap_or(Value::Null))
                } else {
                    v.filter(truthy)
                }
            })
            .collect(),
    )
}

// ---- unknown options ----

/// levenshteinWithMax over UTF-16 code units.
fn levenshtein_with_max(s1: &[u16], s2: &[u16], max: f64) -> Option<f64> {
    let lower = |u: u16| -> String { js::to_lower(&String::from_utf16_lossy(&[u])) };
    let mut previous: Vec<f64> = (0..=s2.len()).map(|i| i as f64).collect();
    let mut current = vec![0.0; s2.len() + 1];
    let big = max + 0.01;
    for i in 1..=s1.len() {
        let c1 = s1[i - 1];
        let min_j = (if i as f64 > max { i as f64 - max } else { 1.0 }).ceil() as usize;
        let max_j = (if s2.len() as f64 > max + i as f64 {
            max + i as f64
        } else {
            s2.len() as f64
        })
        .floor() as usize;
        current[0] = i as f64;
        let mut col_min = i as f64;
        for c in current.iter_mut().take(min_j).skip(1) {
            *c = big;
        }
        for j in min_j..=max_j {
            let substitution = if lower(c1) == lower(s2[j - 1]) {
                previous[j - 1] + 0.1
            } else {
                previous[j - 1] + 2.0
            };
            let dist = if c1 == s2[j - 1] {
                previous[j - 1]
            } else {
                (previous[j] + 1.0)
                    .min(current[j - 1] + 1.0)
                    .min(substitution)
            };
            current[j] = dist;
            col_min = col_min.min(dist);
        }
        for c in current.iter_mut().skip(max_j + 1) {
            *c = big;
        }
        if col_min > max {
            return None;
        }
        std::mem::swap(&mut previous, &mut current);
    }
    let res = previous[s2.len()];
    (res <= max).then_some(res)
}

/// getSpellingSuggestion over option names.
fn spelling_suggestion(name: &str, candidates: &'static [Opt]) -> Option<&'static str> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let len = units.len() as f64;
    let max_length_difference = 2f64.max((len * 0.34).floor());
    let mut best_distance = (len * 0.4).floor() + 1.0;
    let mut best = None;
    for c in candidates {
        let c_units: Vec<u16> = c.name.encode_utf16().collect();
        if (c_units.len() as f64 - len).abs() > max_length_difference || c.name == name {
            continue;
        }
        if c_units.len() < 3 && js::to_lower(c.name) != js::to_lower(name) {
            continue;
        }
        if let Some(d) = levenshtein_with_max(&units, &c_units, best_distance - 0.1) {
            best_distance = d;
            best = Some(c.name);
        }
    }
    best
}

#[derive(Clone, Copy)]
enum Group {
    Compiler,
    Watch,
    TypeAcquisition,
}

/// createUnknownOptionError.
fn unknown_option(key: &str, group: Group, at: At) -> Diag {
    let node = at.name();
    if let Group::Compiler = group {
        let lower = js::to_lower(key);
        if let Some(other) = BUILD.iter().rev().find(|o| js::to_lower(o.name) == lower) {
            return diag(
                at.src,
                node,
                if other.name == "build" { 6369 } else { 5093 },
                &[key],
            );
        }
    }
    let (table, unknown, did_you_mean) = match group {
        Group::Compiler => (COMPILER, 5023, 5025),
        Group::Watch => (WATCH, 5078, 5079),
        Group::TypeAcquisition => (TYPE_ACQUISITION, 17010, 17018),
    };
    match spelling_suggestion(key, table) {
        Some(s) => diag(at.src, node, did_you_mean, &[key, s]),
        None => diag(at.src, node, unknown, &[key]),
    }
}

/// convertOptionsFromJson.
fn convert_options(
    group: Group,
    json: Option<&Value>,
    base: &str,
    into: &mut Opts,
    errors: &mut Vec<Diag>,
) {
    let Some(json) = json.filter(|v| truthy(v)) else {
        return;
    };
    let table = match group {
        Group::Compiler => COMPILER,
        Group::Watch => WATCH,
        Group::TypeAcquisition => TYPE_ACQUISITION,
    };
    for id in for_in_keys(json) {
        match table.iter().rev().find(|o| o.name == id) {
            Some(o) => {
                let v = convert_option(o, member(json, &id), base, errors, At::default());
                into.insert(o.name.to_string(), v);
            }
            None => errors.push(unknown_option(&id, group, At::default())),
        }
    }
}

/// getDefaultCompilerOptions.
fn default_options(config_file_name: &str) -> Opts {
    let mut o = Opts::new();
    if !config_file_name.is_empty()
        && tspath::get_base_file_name(config_file_name) == "jsconfig.json"
    {
        o.insert("allowJs".into(), Some(Value::Bool(true)));
        o.insert("maxNodeModuleJsDepth".into(), Some(Value::Number(2.0)));
        o.insert(
            "allowSyntheticDefaultImports".into(),
            Some(Value::Bool(true)),
        );
        o.insert("skipLibCheck".into(), Some(Value::Bool(true)));
        o.insert("noEmit".into(), Some(Value::Bool(true)));
    }
    o
}

// ---- configs and extends (parseConfig) ----

struct Host<'a> {
    fs: &'a dyn FS,
    cwd: String,
}

impl ResolutionHost for Host<'_> {
    fn fs(&self) -> &dyn FS {
        self.fs
    }
    fn get_current_directory(&self) -> &str {
        &self.cwd
    }
}

struct Parsed {
    raw: Value,
    /// None when the config is not successfully parsed (circularity).
    options: Option<Opts>,
}

struct Ctx<'a> {
    host: &'a Host<'a>,
    errors: Vec<Diag>,
}

impl Ctx<'_> {
    /// getExtendsConfigPath.
    fn extends_path(&mut self, name: &str, base: &str, at: At) -> Option<String> {
        let name = tspath::normalize_slashes(name);
        if tspath::is_rooted_disk_path(&name) || name.starts_with("./") || name.starts_with("../") {
            let mut path = tspath::get_normalized_absolute_path(&name, base);
            if !self.host.fs.file_exists(&path) && !path.ends_with(".json") {
                path = format!("{path}.json");
                if !self.host.fs.file_exists(&path) {
                    self.errors.push(diag(at.src, at.value, 6053, &[&name]));
                    return None;
                }
            }
            return Some(path);
        }
        let resolved = tsrs_module::resolve_config(
            &name,
            &tspath::combine_paths(base, &["tsconfig.json"]),
            self.host,
        );
        if resolved.is_resolved() {
            return Some(resolved.resolved_file_name.to_string());
        }
        if name.is_empty() {
            self.errors
                .push(diag(at.src, at.value, 18051, &["extends"]));
        } else {
            self.errors.push(diag(at.src, at.value, 6053, &[&name]));
        }
        None
    }

    /// getExtendsConfigPathOrArray.
    fn extends_paths(
        &mut self,
        value: Option<&Value>,
        base: &str,
        config_file_name: &str,
        at: At,
    ) -> Option<Vec<String>> {
        let new_base = if config_file_name.is_empty() {
            base.to_string()
        } else {
            directory_of_combined_path(config_file_name, base)
        };
        match value {
            Some(Value::String(s)) => self.extends_path(s, &new_base, at).map(|p| vec![p]),
            Some(Value::Array(items)) => {
                let mut paths = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if let Value::String(s) = item {
                        paths.extend(self.extends_path(s, &new_base, at.element(i)));
                    } else {
                        convert_option(
                            &EXTENDS_ELEMENT,
                            value,
                            base,
                            &mut self.errors,
                            at.element(i),
                        );
                    }
                }
                Some(paths)
            }
            _ => {
                convert_option(&EXTENDS, value, base, &mut self.errors, at);
                None
            }
        }
    }

    /// getExtendedConfig.
    fn extended(&mut self, path: &str, stack: &[String]) -> Option<Parsed> {
        let Some(text) = self.host.fs.read_file(path) else {
            self.errors.push(diag(None, None, 5083, &[path]));
            return None;
        };
        let sf = parse_json_text(path, &text);
        let parse_errors = parse_diagnostics(sf);
        if !parse_errors.is_empty() {
            self.errors.extend(parse_errors);
            return None;
        }
        Some(self.parse_config(
            None,
            Some(Src { sf }),
            &tspath::get_directory_path(path),
            &tspath::get_base_file_name(path),
            stack,
        ))
    }

    /// parseConfig.
    fn parse_config(
        &mut self,
        json: Option<Value>,
        src: Option<Src>,
        base: &str,
        config_file_name: &str,
        stack: &[String],
    ) -> Parsed {
        let base = tspath::normalize_slashes(base);
        let resolved = tspath::get_normalized_absolute_path(config_file_name, &base);
        if stack.contains(&resolved) {
            let chain: Vec<&str> = stack
                .iter()
                .map(String::as_str)
                .chain([resolved.as_str()])
                .collect();
            self.errors
                .push(diag(None, None, 18000, &[&chain.join(" -> ")]));
            let raw = match (json, src) {
                (Some(j), _) => j,
                (None, Some(src)) => {
                    let mut c = Converter {
                        src,
                        errors: Vec::new(),
                        notifier: None,
                        root: None,
                    };
                    let root = src
                        .sf
                        .as_node()
                        .statements()
                        .first()
                        .and_then(|s| s.expression());
                    let raw = root.map_or_else(
                        || Value::Object(js::Object::new()),
                        |r| c.value(r, None).unwrap_or(Value::Null),
                    );
                    self.errors.extend(c.errors);
                    raw
                }
                (None, None) => unreachable!(),
            };
            return Parsed { raw, options: None };
        }
        let (mut raw, mut options, extended) = match (json, src) {
            (Some(json), _) => self.own_of_json(json, &base, config_file_name),
            (None, Some(src)) => self.own_of_source(src, &base, config_file_name),
            (None, None) => unreachable!(),
        };
        if is_truthy(options.get("paths").and_then(Option::as_ref)) {
            options.insert("pathsBasePath".into(), Some(Value::String(base.clone())));
        }
        if let Some(extended) = extended {
            let mut stack = stack.to_vec();
            stack.push(resolved);
            let mut result_options = Opts::new();
            let mut result_props: IndexMap<&str, Value> = IndexMap::new();
            for path in extended {
                let Some(Parsed {
                    raw: ext_raw,
                    options: Some(ext_options),
                }) = self.extended(&path, &stack)
                else {
                    continue;
                };
                let mut relative: Option<String> = None;
                for prop in ["include", "exclude", "files"] {
                    if is_truthy(member(&raw, prop)) {
                        continue;
                    }
                    let Some(list) = member(&ext_raw, prop).filter(|v| truthy(v)) else {
                        continue;
                    };
                    let mapped = array_like(list)
                        .into_iter()
                        .map(|p| match p {
                            Value::String(s)
                                if !(starts_with_config_dir(&s)
                                    || tspath::is_rooted_disk_path(&s)) =>
                            {
                                let rel = relative.get_or_insert_with(|| {
                                    let opts = ComparePathsOptions {
                                        use_case_sensitive_file_names: self
                                            .host
                                            .fs
                                            .use_case_sensitive_file_names(),
                                        current_directory: base.clone(),
                                    };
                                    tspath::convert_to_relative_path(
                                        &tspath::get_directory_path(&path),
                                        &opts,
                                    )
                                });
                                Value::String(tspath::combine_paths(rel, &[&s]))
                            }
                            p => p,
                        })
                        .collect();
                    result_props.insert(prop, Value::Array(mapped));
                }
                for (k, v) in ext_options {
                    result_options.insert(k, v);
                }
            }
            if let Value::Object(o) = &mut raw {
                for (prop, v) in result_props {
                    o.insert(prop.to_string(), v);
                }
            }
            for (k, v) in options {
                result_options.insert(k, v);
            }
            options = result_options;
        }
        Parsed {
            raw,
            options: Some(options),
        }
    }

    /// parseOwnConfigOfJson.
    fn own_of_json(
        &mut self,
        json: Value,
        base: &str,
        config_file_name: &str,
    ) -> (Value, Opts, Option<Vec<String>>) {
        if member(&json, "excludes").is_some() {
            self.errors.push(diag(None, None, 6114, &[]));
        }
        let mut options = default_options(config_file_name);
        convert_options(
            Group::Compiler,
            member(&json, "compilerOptions"),
            base,
            &mut options,
            &mut self.errors,
        );
        if !config_file_name.is_empty() {
            options.insert(
                "configFilePath".into(),
                Some(Value::String(tspath::normalize_slashes(config_file_name))),
            );
        }
        convert_options(
            Group::TypeAcquisition,
            member(&json, "typeAcquisition"),
            base,
            &mut Opts::new(),
            &mut self.errors,
        );
        convert_options(
            Group::Watch,
            member(&json, "watchOptions"),
            base,
            &mut Opts::new(),
            &mut self.errors,
        );
        if let Some(v) = member(&json, "compileOnSave") {
            convert_option(
                &COMPILE_ON_SAVE,
                Some(v),
                base,
                &mut self.errors,
                At::default(),
            );
        }
        let ext = member(&json, "extends");
        let extended = if is_truthy(ext) || ext.and_then(Value::as_str) == Some("") {
            self.extends_paths(ext, base, config_file_name, At::default())
        } else {
            None
        };
        (json, options, extended)
    }

    /// parseOwnConfigOfJsonSourceFile.
    fn own_of_source(
        &mut self,
        src: Src,
        base: &str,
        config_file_name: &str,
    ) -> (Value, Opts, Option<Vec<String>>) {
        let mut n = SourceNotifier {
            ctx: self,
            src,
            base,
            config_file_name,
            options: default_options(config_file_name),
            extended: None,
            root_compiler_options: Vec::new(),
            compiler_options_defined: false,
        };
        let mut c = Converter {
            src,
            errors: Vec::new(),
            notifier: Some(&mut n),
            root: Some(Decl::Root),
        };
        let json = c.config_file_to_object();
        let SourceNotifier {
            options,
            extended,
            root_compiler_options,
            compiler_options_defined,
            ..
        } = n;
        if let Some(&first) = root_compiler_options.first()
            && !compiler_options_defined
        {
            let key = tsrs_ast::get_text_of_property_name(first);
            self.errors
                .push(diag(Some(src), Some(first), 6258, &[&key]));
        }
        (json, options, extended)
    }
}

struct SourceNotifier<'c, 'h> {
    ctx: &'c mut Ctx<'h>,
    src: Src,
    base: &'c str,
    config_file_name: &'c str,
    options: Opts,
    extended: Option<Vec<String>>,
    root_compiler_options: Vec<P<Node>>,
    /// json.compilerOptions !== undefined
    compiler_options_defined: bool,
}

impl Notifier for SourceNotifier<'_, '_> {
    fn errors(&mut self) -> &mut Vec<Diag> {
        &mut self.ctx.errors
    }

    fn on_property_set(
        &mut self,
        key: &str,
        value: Option<Value>,
        prop: P<Node>,
        parent: Option<Decl>,
        option: Option<Decl>,
    ) {
        let at = At {
            src: Some(self.src),
            prop: Some(prop),
            value: prop.initializer(),
        };
        if matches!(parent, Some(Decl::Root)) && key == "compilerOptions" {
            self.compiler_options_defined = value.is_some();
        }
        let errors = &mut self.ctx.errors;
        let value = match option {
            Some(Decl::Opt(o)) if !std::ptr::eq(o, &EXTENDS) => {
                convert_option(o, value.as_ref(), self.base, errors, at)
            }
            Some(d @ (Decl::Compiler | Decl::Watch | Decl::TypeAcquisition)) => {
                if matches!(
                    value,
                    Some(Value::Bool(_) | Value::Number(_) | Value::String(_))
                ) {
                    errors.push(diag(
                        at.src,
                        at.value,
                        5024,
                        &[d.name().unwrap_or_default(), "object"],
                    ));
                    None
                } else {
                    value
                }
            }
            _ => value,
        };
        match parent {
            Some(p @ (Decl::Compiler | Decl::Watch | Decl::TypeAcquisition | Decl::Opt(_))) => {
                match option {
                    Some(Decl::Opt(o)) => {
                        if let Decl::Compiler = p {
                            self.options.insert(o.name.to_string(), value);
                        }
                    }
                    Some(_) => {}
                    None => {
                        let group = match p {
                            Decl::Compiler => Some(Group::Compiler),
                            Decl::Watch => Some(Group::Watch),
                            Decl::TypeAcquisition => Some(Group::TypeAcquisition),
                            _ => None,
                        };
                        if let Some(group) = group.filter(|_| !key.is_empty()) {
                            errors.push(unknown_option(key, group, at));
                        }
                    }
                }
            }
            Some(Decl::Root) => match option {
                Some(Decl::Opt(o)) if std::ptr::eq(o, &EXTENDS) => {
                    self.extended = self.ctx.extends_paths(
                        value.as_ref(),
                        self.base,
                        self.config_file_name,
                        at,
                    );
                }
                None => {
                    if key == "excludes" {
                        errors.push(diag(at.src, at.name(), 6114, &[]));
                    }
                    if COMPILER[COMMON_WITH_BUILD..].iter().any(|o| o.name == key) {
                        self.root_compiler_options.extend(prop.name());
                    }
                }
                Some(_) => {}
            },
            None => {}
        }
    }
}

fn directory_of_combined_path(file_name: &str, base: &str) -> String {
    tspath::get_directory_path(&tspath::get_normalized_absolute_path(file_name, base))
}

// ---- parseJsonConfigFileContent ----

/// A tsconfig.json (or an inferred project) as TypeScript 5.9 parses it, with the options for tsrs.
pub struct Config {
    /// The config file path; empty for an inferred project.
    pub path: String,
    pub options: P<CompilerOptions>,
    pub file_names: Vec<String>,
    pub project_references: Vec<ProjectReference>,
    /// The raw resolvePackageJsonExports and resolvePackageJsonImports (resolver.rs).
    pub raw_package_json_flags: (Tristate, Tristate),
    /// The TypeScript 5 options after extends and templates (for the contract tests).
    #[cfg(test)]
    pub(super) ts5: Opts,
}

fn substitute(value: &str, base: &str) -> String {
    tspath::get_normalized_absolute_path(&value.replacen(CONFIG_DIR, "./", 1), base)
}

fn substitute_list(list: &[Value], base: &str) -> Option<Vec<Value>> {
    if !list
        .iter()
        .any(|v| v.as_str().is_some_and(starts_with_config_dir))
    {
        return None;
    }
    Some(
        list.iter()
            .map(|v| match v.as_str() {
                Some(s) if starts_with_config_dir(s) => Value::String(substitute(s, base)),
                _ => v.clone(),
            })
            .collect(),
    )
}

/// handleOptionConfigDirTemplateSubstitution.
fn substitute_templates(options: &mut Opts, base: &str) {
    for o in COMPILER
        .iter()
        .filter(|o| o.template || (!o.cmd_only && o.file_path))
    {
        let Some(Some(value)) = options.get(o.name).cloned() else {
            continue;
        };
        let replaced = match (&o.ty, &value) {
            (Ty::Str, Value::String(s)) if starts_with_config_dir(s) => {
                Some(Value::String(substitute(s, base)))
            }
            (Ty::List(_), Value::Array(list)) => substitute_list(list, base).map(Value::Array),
            (Ty::Obj, Value::Object(map)) => {
                let mut changed = false;
                let out: js::Object = map
                    .iter()
                    .map(|(k, v)| match v {
                        Value::Array(list) => match substitute_list(list, base) {
                            Some(l) => {
                                changed = true;
                                (k, Value::Array(l))
                            }
                            None => (k, v.clone()),
                        },
                        _ => (k, v.clone()),
                    })
                    .collect();
                changed.then_some(Value::Object(out))
            }
            _ => None,
        };
        if let Some(r) = replaced {
            options.insert(o.name.to_string(), Some(r));
        }
    }
}

enum Prop<'v> {
    NoProp,
    NotArray,
    Array(&'v [Value]),
}

/// getPropFromRaw for a JSON config.
fn prop_from_raw<'v>(
    raw: &'v Value,
    prop: &str,
    valid: fn(&Value) -> bool,
    type_name: &str,
    errors: &mut Vec<Diag>,
) -> Prop<'v> {
    match member(raw, prop) {
        None | Some(Value::Null) => Prop::NoProp,
        Some(Value::Array(a)) => {
            if !a.iter().all(valid) {
                errors.push(diag(None, None, 5024, &[prop, type_name]));
            }
            Prop::Array(a)
        }
        Some(_) => {
            errors.push(diag(None, None, 5024, &[prop, "Array"]));
            Prop::NotArray
        }
    }
}

/// validateSpecs.
fn validate_specs(
    specs: &[Value],
    disallow_trailing_recursion: bool,
    errors: &mut Vec<Diag>,
) -> Vec<String> {
    let trailing = crate::re!(r"(?:^|\/)\*\*\/?$");
    specs
        .iter()
        .filter_map(Value::as_str)
        .filter(|spec| {
            let code = if disallow_trailing_recursion && trailing.test(spec) {
                Some(5010)
            } else if invalid_dot_dot_after_recursive_wildcard(spec) {
                Some(5065)
            } else {
                None
            };
            if let Some(code) = code {
                errors.push(diag(None, None, code, &[spec]));
            }
            code.is_none()
        })
        .map(str::to_string)
        .collect()
}

fn substitute_specs(specs: Vec<String>, base: &str) -> Vec<String> {
    specs
        .into_iter()
        .map(|s| {
            if starts_with_config_dir(&s) {
                substitute(&s, base)
            } else {
                s
            }
        })
        .collect()
}

fn computed_allow_js(o: &Opts) -> bool {
    match o.get("allowJs").and_then(Option::as_ref) {
        Some(v) => truthy(v),
        None => is_truthy(o.get("checkJs").and_then(Option::as_ref)),
    }
}

/// parseJsonConfigFileContent(json, host, basePath, undefined, configFileName) with the system host.
fn parse_json_config_content(
    json: Value,
    fs: &dyn FS,
    cwd: &str,
    base: &str,
    config_file_name: &str,
) -> (Config, Vec<Diag>) {
    let host = Host {
        fs,
        cwd: cwd.to_string(),
    };
    let mut ctx = Ctx {
        host: &host,
        errors: Vec::new(),
    };
    let parsed = ctx.parse_config(Some(json), None, base, config_file_name, &[]);
    let raw = parsed.raw;
    let mut options = parsed.options.unwrap_or_default();
    substitute_templates(&mut options, base);
    if config_file_name.is_empty() {
        options.shift_remove("configFilePath");
    } else {
        options.insert(
            "configFilePath".into(),
            Some(Value::String(tspath::normalize_slashes(config_file_name))),
        );
    }
    let base_for_files = tspath::normalize_path(&if config_file_name.is_empty() {
        base.to_string()
    } else {
        directory_of_combined_path(config_file_name, base)
    });
    let errors = &mut ctx.errors;

    let references = prop_from_raw(
        &raw,
        "references",
        |v| !matches!(v, Value::Bool(_) | Value::Number(_) | Value::String(_)),
        "object",
        errors,
    );
    let files = match prop_from_raw(&raw, "files", |v| v.as_str().is_some(), "string", errors) {
        Prop::Array(a) => Some(a),
        _ => None,
    };
    if let Some(files) = files {
        let no_references = match references {
            Prop::NoProp => true,
            Prop::Array(a) => a.is_empty(),
            Prop::NotArray => false,
        };
        if files.is_empty() && no_references && member(&raw, "extends").is_none() {
            let name = if config_file_name.is_empty() {
                "tsconfig.json"
            } else {
                config_file_name
            };
            errors.push(diag(None, None, 18002, &[name]));
        }
    }
    let mut include: Option<Vec<Value>> =
        match prop_from_raw(&raw, "include", |v| v.as_str().is_some(), "string", errors) {
            Prop::Array(a) => Some(a.to_vec()),
            _ => None,
        };
    let exclude_raw = prop_from_raw(&raw, "exclude", |v| v.as_str().is_some(), "string", errors);
    let mut exclude: Option<Vec<Value>> = match &exclude_raw {
        Prop::Array(a) => Some(a.to_vec()),
        _ => None,
    };
    if let Prop::NoProp = exclude_raw {
        let dirs: Vec<Value> = ["outDir", "declarationDir"]
            .iter()
            .filter_map(|k| options.get(*k).and_then(Option::as_ref))
            .filter(|v| truthy(v))
            .cloned()
            .collect();
        if !dirs.is_empty() {
            exclude = Some(dirs);
        }
    }
    if files.is_none() && include.is_none() {
        include = Some(vec![Value::String("**/*".into())]);
    }
    let include =
        include.map(|i| substitute_specs(validate_specs(&i, true, errors), &base_for_files));
    let exclude =
        exclude.map(|e| substitute_specs(validate_specs(&e, false, errors), &base_for_files));
    let files: Vec<String> = substitute_specs(
        files
            .unwrap_or_default()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        &base_for_files,
    );
    let specs = Specs {
        files,
        include,
        exclude,
    };

    let co = to_compiler_options(&options);
    let file_names = filematch::file_names(
        &specs,
        &base_for_files,
        computed_allow_js(&options),
        co.resolve_json_module.is_true(),
        fs.use_case_sensitive_file_names(),
    );

    // getProjectReferences reads "references" again, with its diagnostics
    let mut project_references = Vec::new();
    if let Prop::Array(refs) = prop_from_raw(
        &raw,
        "references",
        |v| !matches!(v, Value::Bool(_) | Value::Number(_) | Value::String(_)),
        "object",
        errors,
    ) {
        for r in refs {
            match member(r, "path") {
                Some(Value::String(p)) => project_references.push(ProjectReference {
                    path: tspath::get_normalized_absolute_path(p, &base_for_files),
                    original_path: p.clone(),
                    circular: is_truthy(member(r, "circular")),
                }),
                _ => errors.push(diag(None, None, 5024, &["reference.path", "string"])),
            }
        }
    }
    let tristate = |k: &str| match options.get(k).and_then(Option::as_ref) {
        Some(v) if truthy(v) => Tristate::True,
        Some(_) => Tristate::False,
        None => Tristate::Unknown,
    };
    let raw_package_json_flags = (
        tristate("resolvePackageJsonExports"),
        tristate("resolvePackageJsonImports"),
    );
    let errors = std::mem::take(errors);
    let config = Config {
        path: tspath::normalize_slashes(config_file_name),
        options: P::new(co),
        file_names,
        project_references,
        raw_package_json_flags,
        #[cfg(test)]
        ts5: options,
    };
    (config, errors)
}

/// The config at an absolute path, as skim's projects read it: an unreadable file or a parse error is an error. `cwd`
/// is the current directory of the process.
pub fn parse_tsconfig(path: &str, fs: &dyn FS, cwd: &str) -> Result<Config, String> {
    let read_error = |d: Diag| format!("cannot read {path}:\n{}", format_diagnostics(&[d], cwd));
    let Some(text) = fs.read_file(path) else {
        return Err(read_error(diag(None, None, 5083, &[path])));
    };
    let sf = parse_json_text(path, &text);
    let mut errors = parse_diagnostics(sf);
    let mut c = Converter {
        src: Src { sf },
        errors: Vec::new(),
        notifier: None,
        root: None,
    };
    let json = c.config_file_to_object();
    errors.extend(c.errors);
    if let Some(first) = errors.into_iter().next() {
        return Err(read_error(first));
    }
    let (config, errors) =
        parse_json_config_content(json, fs, cwd, &tspath::get_directory_path(path), path);
    if !errors.is_empty() {
        return Err(format!(
            "invalid {path}:\n{}",
            format_diagnostics(&errors, cwd)
        ));
    }
    Ok(config)
}

/// A referenced project's config as a TypeScript 5 program reads it (parseJsonSourceFileConfigFileContent of the
/// JSON source file): None when unreadable, diagnostics ignored.
pub fn read_tsconfig(path: &str, fs: &dyn FS, cwd: &str) -> Option<Config> {
    let text = fs.read_file(path)?;
    let sf = parse_json_text(path, &text);
    let mut c = Converter {
        src: Src { sf },
        errors: Vec::new(),
        notifier: None,
        root: None,
    };
    let json = c.config_file_to_object();
    Some(parse_json_config_content(json, fs, cwd, &tspath::get_directory_path(path), path).0)
}

/// The inferred program of a project without a tsconfig.json: TypeScript 5's parse of these options and files.
pub fn inferred_config(root: &str, files: &[String], fs: &dyn FS) -> Config {
    let mut options = js::Object::new();
    options.insert("allowJs".into(), Value::Bool(true));
    options.insert("target".into(), Value::str("ESNext"));
    options.insert("module".into(), Value::str("ESNext"));
    options.insert("moduleResolution".into(), Value::str("Bundler"));
    options.insert("noEmit".into(), Value::Bool(true));
    options.insert("skipLibCheck".into(), Value::Bool(true));
    let mut json = js::Object::new();
    json.insert("compilerOptions".into(), Value::Object(options));
    json.insert(
        "files".into(),
        Value::Array(files.iter().map(|f| Value::str(f.clone())).collect()),
    );
    parse_json_config_content(Value::Object(json), fs, root, root, "").0
}

// ---- the contract ----

fn to_options_value(v: &Value) -> CompilerOptionsValue {
    match v {
        Value::Bool(b) => CompilerOptionsValue::Bool(*b),
        Value::Number(n) => CompilerOptionsValue::Float(*n),
        Value::String(s) => CompilerOptionsValue::String(s.clone()),
        Value::Array(a) => CompilerOptionsValue::Array(a.iter().map(to_options_value).collect()),
        Value::Object(o) => {
            let mut m = OrderedMap::default();
            for (k, v) in o.iter() {
                m.insert(k, to_options_value(v));
            }
            CompilerOptionsValue::Object(m)
        }
        _ => CompilerOptionsValue::Null,
    }
}

/// The tsrs value of a TypeScript 5 enum option (TypeScript 5 and tsrs number moduleDetection and newLine apart).
fn enum_value(name: &str, n: i32) -> Option<CompilerOptionsValue> {
    Some(match name {
        "target" => CompilerOptionsValue::ScriptTarget(ScriptTarget(n)),
        "module" => CompilerOptionsValue::ModuleKind(ModuleKind(n)),
        "moduleResolution" => CompilerOptionsValue::ModuleResolutionKind(ModuleResolutionKind(n)),
        "jsx" => CompilerOptionsValue::JsxEmit(JsxEmit(n)),
        "moduleDetection" => CompilerOptionsValue::ModuleDetectionKind(match n {
            1 => ModuleDetectionKind::Legacy,
            2 => ModuleDetectionKind::Auto,
            _ => ModuleDetectionKind::Force,
        }),
        "newLine" => CompilerOptionsValue::NewLineKind(if n == 0 {
            NewLineKind::CRLF
        } else {
            NewLineKind::LF
        }),
        _ => return None,
    })
}

fn tristate(b: bool) -> Tristate {
    if b { Tristate::True } else { Tristate::False }
}

/// The tsrs options of TypeScript 5 options: explicit values as given, TypeScript 5 defaults where tsrs's differ.
fn to_compiler_options(o: &Opts) -> CompilerOptions {
    let mut co = CompilerOptions::default();
    for (name, value) in o {
        let Some(value) = value else { continue };
        let declared = COMPILER.iter().find(|d| d.name == name);
        let v = match (declared.map(|d| &d.ty), value) {
            (Some(Ty::Enum(..)), Value::Number(n)) => match enum_value(name, *n as i32) {
                Some(v) => v,
                None => continue,
            },
            (
                Some(Ty::List(Opt {
                    ty: Ty::Str | Ty::Enum(..),
                    ..
                })),
                Value::Array(a),
            ) => CompilerOptionsValue::StringArray(
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
            ),
            // TypeScript 5 goes through a string substitution list by its characters
            (_, Value::Object(paths)) if name == "paths" => to_options_value(&Value::Object(
                paths
                    .iter()
                    .map(|(k, v)| {
                        (
                            k,
                            match v {
                                Value::String(_) => Value::Array(array_like(v)),
                                v => v.clone(),
                            },
                        )
                    })
                    .collect(),
            )),
            _ => to_options_value(value),
        };
        tsrs_tsoptions::parse_compiler_options_worker(name, &v, &mut co);
    }

    // target and module as TypeScript 5 computes them (ES3 counts as unset)
    if co.target == ScriptTarget::NONE {
        co.target = match co.module {
            ModuleKind::NODE16 | ModuleKind::NODE18 => ScriptTarget::ES2022,
            ModuleKind::NODE20 => ScriptTarget::ES2023,
            ModuleKind::NODE_NEXT => ScriptTarget::ES_NEXT,
            _ => ScriptTarget::ES5,
        };
    }
    if !o.contains_key("module") || o["module"].is_none() {
        co.module = if co.target >= ScriptTarget::ES2015 {
            ModuleKind::ES2015
        } else {
            ModuleKind::COMMON_JS
        };
    }
    if co.module_resolution == ModuleResolutionKind::UNKNOWN {
        co.module_resolution = match co.module {
            ModuleKind::COMMON_JS => ModuleResolutionKind::NODE10,
            ModuleKind::NODE16 | ModuleKind::NODE18 | ModuleKind::NODE20 => {
                ModuleResolutionKind::NODE16
            }
            ModuleKind::NODE_NEXT => ModuleResolutionKind::NODE_NEXT,
            ModuleKind::PRESERVE => ModuleResolutionKind::BUNDLER,
            _ => ModuleResolutionKind::CLASSIC,
        };
    }
    if co.module_detection == ModuleDetectionKind::None {
        co.module_detection =
            if ModuleKind::NODE16 <= co.module && co.module <= ModuleKind::NODE_NEXT {
                ModuleDetectionKind::Force
            } else {
                ModuleDetectionKind::Auto
            };
    }
    let mr = co.module_resolution;
    let supports_exports = matches!(
        mr,
        ModuleResolutionKind::NODE16
            | ModuleResolutionKind::NODE_NEXT
            | ModuleResolutionKind::BUNDLER
    );
    co.resolve_package_json_exports =
        tristate(supports_exports && co.resolve_package_json_exports != Tristate::False);
    co.resolve_package_json_imports =
        tristate(supports_exports && co.resolve_package_json_imports != Tristate::False);
    if co.resolve_json_module == Tristate::Unknown {
        co.resolve_json_module = tristate(
            matches!(co.module, ModuleKind::NODE20 | ModuleKind::NODE_NEXT)
                || mr == ModuleResolutionKind::BUNDLER,
        );
    }
    if co.use_define_for_class_fields == Tristate::Unknown {
        co.use_define_for_class_fields = tristate(co.target >= ScriptTarget::ES2022);
    }
    if co.strict == Tristate::Unknown {
        co.strict = Tristate::False;
    }
    if co.no_unchecked_side_effect_imports == Tristate::Unknown {
        co.no_unchecked_side_effect_imports = Tristate::False;
    }
    if co.lib_replacement == Tristate::Unknown {
        co.lib_replacement = Tristate::True;
    }
    if co.types.is_none() {
        co.types = Some(vec!["*".to_string()]);
    }
    // the library files by the names tsrs knows them by
    if let Some(lib) = &mut co.lib {
        for l in lib.iter_mut() {
            *l = super::tslibs::tsrs_name(l).to_string();
        }
    }
    // TypeScript 5 resolves bare names against baseUrl when no paths key matches: a "*" key with paths based there
    if !co.base_url.is_empty() {
        co.paths_base_path = co.base_url.clone();
        let mut paths = co.paths.as_deref().cloned().unwrap_or_default();
        if !paths.contains_key("*") {
            paths.insert("*".to_string(), Some(vec!["*".to_string()]));
        }
        co.paths = Some(Arc::new(paths));
    }
    co
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js::Object;

    fn tri(t: Tristate) -> Value {
        match t {
            Tristate::Unknown => Value::Null,
            t => Value::Bool(t == Tristate::True),
        }
    }
    fn s(v: &str) -> Value {
        if v.is_empty() {
            Value::Null
        } else {
            Value::str(v)
        }
    }
    fn list(v: &Option<Vec<String>>) -> Value {
        v.as_ref().map_or(Value::Null, |l| {
            Value::Array(l.iter().map(|x| Value::str(x.clone())).collect())
        })
    }

    /// The fields the reference dumps (optcmp/dump5.ts), as tsrs getters see them.
    fn dump(o: &CompilerOptions) -> Object {
        let mut m = Object::new();
        let mut put = |k: &str, v: Value| m.insert(k.to_string(), v);
        let n = |v: i32| Value::Number(f64::from(v));
        let b = Value::Bool;
        put("target", n(o.target.0));
        put("module", n(o.module.0));
        put("moduleResolution", n(o.module_resolution.0));
        put(
            "moduleDetection",
            n(match o.module_detection {
                ModuleDetectionKind::Legacy => 1,
                ModuleDetectionKind::Auto => 2,
                ModuleDetectionKind::Force => 3,
                ModuleDetectionKind::None => 0,
            }),
        );
        put(
            "resolvePackageJsonExports",
            tri(o.resolve_package_json_exports),
        );
        put(
            "resolvePackageJsonImports",
            tri(o.resolve_package_json_imports),
        );
        put("resolveJsonModule", b(o.get_resolve_json_module()));
        put(
            "useDefineForClassFields",
            b(o.get_use_define_for_class_fields()),
        );
        put("allowJs", b(o.get_allow_js()));
        put("isolatedModules", b(o.get_isolated_modules()));
        for (k, v) in [
            ("noImplicitAny", o.no_implicit_any),
            ("strictNullChecks", o.strict_null_checks),
            ("strictFunctionTypes", o.strict_function_types),
            ("strictBindCallApply", o.strict_bind_call_apply),
            (
                "strictPropertyInitialization",
                o.strict_property_initialization,
            ),
            (
                "strictBuiltinIteratorReturn",
                o.strict_builtin_iterator_return,
            ),
            ("alwaysStrict", o.always_strict),
            (
                "useUnknownInCatchVariables",
                o.use_unknown_in_catch_variables,
            ),
            ("noImplicitThis", o.no_implicit_this),
        ] {
            put(k, b(o.get_strict_option_value(v)));
        }
        for (k, v) in [
            ("strict", o.strict),
            ("checkJs", o.check_js),
            ("noLib", o.no_lib),
            ("skipLibCheck", o.skip_lib_check),
            (
                "noUncheckedSideEffectImports",
                o.no_unchecked_side_effect_imports,
            ),
            ("preserveSymlinks", o.preserve_symlinks),
            (
                "allowImportingTsExtensions",
                o.allow_importing_ts_extensions,
            ),
            (
                "rewriteRelativeImportExtensions",
                o.rewrite_relative_import_extensions,
            ),
            ("experimentalDecorators", o.experimental_decorators),
            ("emitDecoratorMetadata", o.emit_decorator_metadata),
            (
                "exactOptionalPropertyTypes",
                o.exact_optional_property_types,
            ),
            ("noUncheckedIndexedAccess", o.no_unchecked_indexed_access),
            ("verbatimModuleSyntax", o.verbatim_module_syntax),
            ("noResolve", o.no_resolve),
            ("composite", o.composite),
            ("declaration", o.declaration),
            ("emitDeclarationOnly", o.emit_declaration_only),
            ("libReplacement", o.lib_replacement),
            ("noDtsResolution", o.no_dts_resolution),
            ("allowArbitraryExtensions", o.allow_arbitrary_extensions),
        ] {
            put(k, tri(v));
        }
        put(
            "jsx",
            if o.jsx.0 == 0 {
                Value::Null
            } else {
                n(o.jsx.0)
            },
        );
        put(
            "maxNodeModuleJsDepth",
            o.max_node_module_js_depth
                .map_or(Value::Null, |d| Value::Number(d as f64)),
        );
        for (k, v) in [
            ("jsxImportSource", &o.jsx_import_source),
            ("jsxFactory", &o.jsx_factory),
            ("jsxFragmentFactory", &o.jsx_fragment_factory),
            ("reactNamespace", &o.react_namespace),
            ("rootDir", &o.root_dir),
            ("outDir", &o.out_dir),
            ("declarationDir", &o.declaration_dir),
            ("baseUrl", &o.base_url),
            ("configFilePath", &o.config_file_path),
            ("pathsBasePath", &o.paths_base_path),
        ] {
            put(k, s(v));
        }
        for (k, v) in [
            ("customConditions", &o.custom_conditions),
            ("moduleSuffixes", &o.module_suffixes),
            ("rootDirs", &o.root_dirs),
            ("typeRoots", &o.type_roots),
            ("types", &o.types),
        ] {
            put(k, list(v));
        }
        // the library files by their TypeScript 5.9 names
        put(
            "lib",
            list(&o.lib.as_ref().map(|l| {
                l.iter()
                    .map(|n| crate::extract::tslibs::ts5_name(n).to_string())
                    .collect()
            })),
        );
        put(
            "newLine",
            match o.new_line {
                NewLineKind::CRLF => n(0),
                NewLineKind::LF => n(1),
                NewLineKind::None => Value::Null,
            },
        );
        put(
            "paths",
            o.paths.as_ref().map_or(Value::Null, |p| {
                Value::Array(
                    p.iter()
                        .map(|(k, v)| Value::Array(vec![Value::str(k.clone()), list(v)]))
                        .collect(),
                )
            }),
        );
        m
    }

    /// What the contract stores for a TypeScript 5 option left unset: TypeScript 5's meaning of the unset value.
    fn effective(mut want: Object) -> Object {
        for (k, v) in [
            ("strict", Value::Bool(false)),
            ("noUncheckedSideEffectImports", Value::Bool(false)),
            ("libReplacement", Value::Bool(true)),
            ("types", Value::Array(vec![Value::str("*")])),
        ] {
            if want.get(k) == Some(&Value::Null) {
                want.insert(k.into(), v);
            }
        }
        if let Some(Value::Array(paths)) = want.get("paths").cloned() {
            // a string substitution list is the list of its characters
            let paths = paths
                .into_iter()
                .map(|e| {
                    let mut e = e.as_array().unwrap().to_vec();
                    if let Value::String(s) = &e[1] {
                        e[1] =
                            Value::Array(s.chars().map(|c| Value::String(c.to_string())).collect());
                    }
                    Value::Array(e)
                })
                .collect();
            want.insert("paths".into(), Value::Array(paths));
        }
        if let Some(base) = want.get("baseUrl").filter(|v| **v != Value::Null).cloned() {
            let mut paths = want
                .get("paths")
                .and_then(Value::as_array)
                .map(<[Value]>::to_vec)
                .unwrap_or_default();
            if !paths
                .iter()
                .any(|e| e.as_array().unwrap()[0] == Value::str("*"))
            {
                paths.push(Value::Array(vec![
                    Value::str("*"),
                    Value::Array(vec![Value::str("*")]),
                ]));
            }
            want.insert("paths".into(), Value::Array(paths));
            want.insert("pathsBasePath".into(), base);
        }
        want
    }

    /// TypeScript 5 keeps a non-string paths substitution (and fails when resolution reaches it); tsrs paths hold strings.
    const NON_STRING_PATHS: &str = "<D>/oc/ot/t15.json";

    /// Options, root files, references and errors of 271 synthetic configs against TypeScript 5.9.3
    /// (tests/fixtures/tsconfig-options.json from optcmp/dump5.ts; D3 interop options excluded).
    #[test]
    fn configs_match_reference() {
        let fixture =
            js::parse_json(include_str!("../../tests/fixtures/tsconfig-options.json")).unwrap();
        let tmp = std::env::temp_dir().join(format!("skim-tsconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let dir =
            tspath::normalize_slashes(&std::fs::canonicalize(&tmp).unwrap().to_string_lossy());
        for (p, c) in fixture
            .as_object()
            .unwrap()
            .get("files")
            .unwrap()
            .as_object()
            .unwrap()
            .iter()
        {
            let path = std::path::Path::new(&dir).join(&p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, c.as_str().unwrap()).unwrap();
        }
        let fs = tsrs_vfs::osvfs::fs();
        let mut failures = Vec::new();
        let cases = fixture
            .as_object()
            .unwrap()
            .get("expected")
            .unwrap()
            .as_array()
            .unwrap();
        for case in cases {
            let case = case.as_object().unwrap();
            let id = case.get("path").unwrap().as_str().unwrap();
            let path = id.replace("<D>", &dir);
            let got = match parse_tsconfig(&path, fs, &dir) {
                Err(e) => (Some(e.replace(&dir, "<D>")), None),
                Ok(c) => {
                    let files: Vec<Value> =
                        c.file_names.iter().map(|f| Value::str(f.clone())).collect();
                    let refs: Vec<Value> = c
                        .project_references
                        .iter()
                        .map(|r| {
                            Value::Array(vec![
                                Value::str(r.path.clone()),
                                Value::str(r.original_path.clone()),
                                Value::Bool(r.circular),
                            ])
                        })
                        .collect();
                    let rel = |v: Value| js::parse_json(&v.to_json().replace(&dir, "<D>")).unwrap();
                    (
                        None,
                        Some((
                            rel(Value::Object(dump(&c.options))),
                            rel(Value::Array(files)),
                            rel(Value::Array(refs)),
                        )),
                    )
                }
            };
            let want_error = case
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string);
            let want = case.get("options").map(|o| {
                let mut want = effective(o.as_object().unwrap().clone());
                if id == NON_STRING_PATHS {
                    let mut paths = want.get("paths").unwrap().as_array().unwrap().to_vec();
                    paths[1] =
                        Value::Array(vec![Value::str("c"), Value::Array(vec![Value::str("d")])]);
                    want.insert("paths".into(), Value::Array(paths));
                }
                (
                    Value::Object(want),
                    case.get("files").unwrap().clone(),
                    case.get("references").unwrap().clone(),
                )
            });
            if got.0 != want_error || got.1 != want {
                let show = |v: &Option<(Value, Value, Value)>| {
                    v.as_ref()
                        .map(|(o, f, r)| format!("{} {} {}", o.to_json(), f.to_json(), r.to_json()))
                };
                failures.push(format!(
                    "{id}\n  got  {:?} {:?}\n  want {want_error:?} {:?}",
                    got.0,
                    show(&got.1),
                    show(&want)
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(
            failures.is_empty(),
            "{} of {} configs differ:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
    }
}
