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
    CompilerOptions, ModuleKind, ModuleResolutionKind, P, ProjectReference, ScriptKind,
    ScriptTarget, Tristate,
};
use tsrs_module::ResolutionHost;
use tsrs_tsoptions::{CommandLineOption as Opt, CommandLineOptionKind as Ty, CompilerOptionsValue};
use tsrs_vfs::FS;

use super::filematch::{self, Specs};
use super::ts5opts::{self, COMPILER, TYPE_ACQUISITION, WATCH, opt};
use skim_core::js::{self, Value};

static EXTENDS: Opt = opt("extends", Ty::ListOrElement);
static FILES: Opt = opt("files", Ty::List);
static INCLUDE: Opt = opt("include", Ty::List);
static EXCLUDE: Opt = opt("exclude", Ty::List);
static REFERENCES: Opt = opt("references", Ty::List);
static COMPILE_ON_SAVE: Opt = opt("compileOnSave", Ty::Boolean);

const CONFIG_DIR: &str = "${configDir}";

/// The options of one config as TypeScript 5 holds them: option name to value, None for a property set to undefined
/// (it still overrides an inherited value).
pub(super) type Opts = IndexMap<String, Option<Value>>;

// ---- diagnostics ----

/// A TypeScript 5 diagnostic: code, message text, and the file, line and column of a diagnostic in a config file.
#[derive(Clone, Debug, PartialEq)]
struct Diag {
    code: i32,
    text: String,
    at: Option<(String, usize, u32)>,
}

fn format_message(code: i32, args: &[&str]) -> String {
    // The generated catalog is ordered by diagnostic code, including private watch messages.
    let messages = &tsrs_diagnostics::ALL_MESSAGES;
    let index = messages
        .binary_search_by_key(&code, |m| m.code())
        .expect("known config diagnostic");
    tsrs_diagnostics::format_strings(
        messages[index].text(),
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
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
fn format_diagnostics(diags: &[Diag], cwd: &str) -> String {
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

pub(super) fn truthy(v: &Value) -> bool {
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
pub(super) fn for_in_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Object(o) => o.keys(),
        Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
        Value::String(s) => (0..js::utf16_len(s)).map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

pub(super) fn member<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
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
    Group(Group),
    Opt(&'static Opt),
}

impl Decl {
    fn name(self) -> Option<&'static str> {
        match self {
            Decl::Root => None,
            Decl::Group(Group::Compiler) => Some("compilerOptions"),
            Decl::Group(Group::Watch) => Some("watchOptions"),
            Decl::Group(Group::TypeAcquisition) => Some("typeAcquisition"),
            Decl::Opt(o) => Some(o.name),
        }
    }

    fn type_string(self) -> &'static str {
        match self {
            Decl::Opt(o) => type_string(o),
            _ => "object",
        }
    }

    fn element(self) -> Option<Decl> {
        match self {
            Decl::Opt(o) => ts5opts::element(o).map(Decl::Opt),
            _ => None,
        }
    }

    fn element_option(self, key: &str) -> Option<Decl> {
        match self {
            Decl::Root => match key {
                "compilerOptions" => Some(Decl::Group(Group::Compiler)),
                "watchOptions" => Some(Decl::Group(Group::Watch)),
                "typeAcquisition" => Some(Decl::Group(Group::TypeAcquisition)),
                "extends" => Some(Decl::Opt(&EXTENDS)),
                "references" => Some(Decl::Opt(&REFERENCES)),
                "files" => Some(Decl::Opt(&FILES)),
                "include" => Some(Decl::Opt(&INCLUDE)),
                "exclude" => Some(Decl::Opt(&EXCLUDE)),
                "compileOnSave" => Some(Decl::Opt(&COMPILE_ON_SAVE)),
                _ => None,
            },
            Decl::Group(group) => group.find(key).map(Decl::Opt),
            Decl::Opt(_) => None,
        }
    }
}

struct Converter<'n, 'c, 'h> {
    src: Src,
    errors: Vec<Diag>,
    notifier: Option<&'n mut SourceNotifier<'c, 'h>>,
}

impl Converter<'_, '_, '_> {
    fn plain(src: Src) -> Self {
        Self {
            src,
            errors: Vec::new(),
            notifier: None,
        }
    }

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
            Some(n) => n.ctx.errors.push(d),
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
                self.error(node, 5024, &[o.name().unwrap_or_default(), ty]);
            }
            None => self.error(node, 1328, &[]),
        }
        None
    }

    /// convertConfigFileToObject.
    fn config_file_to_object(&mut self) -> Value {
        let declaration = self.notifier.as_ref().map(|_| Decl::Root);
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
                return self.value(first, declaration).unwrap_or(Value::Null);
            }
            return Value::Object(js::Object::new());
        }
        self.value(root, declaration).unwrap_or(Value::Null)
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
    let mut all = sf.diagnostics();
    if all.is_empty() {
        return Vec::new();
    }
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
            all = &all[..all.len() - checks.len()];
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

fn type_string(o: &Opt) -> &'static str {
    match o.kind {
        Ty::ListOrElement => "string or Array",
        Ty::List => "Array",
        Ty::Boolean => "boolean",
        Ty::Number => "number",
        Ty::Object => "object",
        Ty::String | Ty::Enum => "string",
    }
}

fn is_options_value(o: &Opt, v: Option<&Value>) -> bool {
    let Some(v) = v.filter(|v| **v != Value::Null) else {
        return o.kind != Ty::ListOrElement;
    };
    match o.kind {
        Ty::List => matches!(v, Value::Array(_)),
        Ty::ListOrElement => matches!(v, Value::Array(_) | Value::String(_)),
        Ty::Boolean => matches!(v, Value::Bool(_)),
        Ty::Number => matches!(v, Value::Number(_)),
        Ty::String | Ty::Enum => matches!(v, Value::String(_)),
        Ty::Object => matches!(v, Value::Array(_) | Value::Object(_)),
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
    if o.is_command_line_only {
        errors.push(diag(at.src, at.name(), 6266, &[o.name]));
        return None;
    }
    if !is_options_value(o, value) {
        errors.push(diag(at.src, at.value, 5024, &[o.name, type_string(o)]));
        return None;
    }
    match (o.kind, value) {
        (Ty::List | Ty::ListOrElement, Some(Value::Array(items))) => Some(convert_list(
            o,
            ts5opts::element(o).unwrap(),
            items,
            base,
            errors,
            at,
        )),
        (_, None | Some(Value::Null)) => None,
        (Ty::Enum, Some(Value::String(s))) => {
            let converted = ts5opts::enum_value(o, &js::to_lower(s));
            if converted.is_none() {
                errors.push(diag(
                    at.src,
                    at.value,
                    6046,
                    &[&format!("--{}", o.name), &ts5opts::enum_names(o)],
                ));
            }
            converted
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
                Value::String(s) if o.is_file_path => {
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
                if o.list_preserve_falsy_values {
                    Some(v.unwrap_or(Value::Null))
                } else {
                    v.filter(truthy)
                }
            })
            .collect(),
    )
}

// ---- unknown options ----

/// getSpellingSuggestion over option names.
fn spelling_suggestion(name: &str, candidates: &'static [&'static Opt]) -> Option<&'static str> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let len = units.len() as f64;
    let max_length_difference = 2f64.max((len * 0.34).floor());
    let mut best_distance = (len * 0.4).floor() + 1.0;
    let mut best = None;
    let mut buffers = tsrs_core::LevenshteinBuffers::default();
    for c in candidates {
        let c_units: Vec<u16> = c.name.encode_utf16().collect();
        if (c_units.len() as f64 - len).abs() > max_length_difference || c.name == name {
            continue;
        }
        if c_units.len() < 3 && js::to_lower(c.name) != js::to_lower(name) {
            continue;
        }
        if let Some(d) = tsrs_core::levenshtein_with_max(
            &mut buffers,
            &units,
            &c_units,
            best_distance - 0.1,
            |u| {
                // Option names are ASCII. Only simple one-unit folds can match them.
                char::from_u32(u.into())
                    .and_then(|c| {
                        let mut lower = c.to_lowercase();
                        let first = lower.next()?;
                        lower.next().is_none().then_some(first as u16)
                    })
                    .unwrap_or(u)
            },
        ) {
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

impl Group {
    fn declarations(self) -> &'static [&'static Opt] {
        match self {
            Group::Compiler => &COMPILER,
            Group::Watch => WATCH,
            Group::TypeAcquisition => TYPE_ACQUISITION,
        }
    }

    fn find(self, key: &str) -> Option<&'static Opt> {
        self.declarations().iter().copied().find(|o| o.name == key)
    }
}

/// createUnknownOptionError.
fn unknown_option(key: &str, group: Group, at: At) -> Diag {
    let node = at.name();
    if let Group::Compiler = group {
        let lower = js::to_lower(key);
        if ts5opts::build_option(&lower) {
            return diag(
                at.src,
                node,
                if lower == "build" { 6369 } else { 5093 },
                &[key],
            );
        }
    }
    let (unknown, did_you_mean) = match group {
        Group::Compiler => (5023, 5025),
        Group::Watch => (5078, 5079),
        Group::TypeAcquisition => (17010, 17018),
    };
    match spelling_suggestion(key, group.declarations()) {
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
    for id in for_in_keys(json) {
        match group.find(&id) {
            Some(o) => {
                let v = convert_option(o, member(json, &id), base, errors, At::default());
                if matches!(group, Group::Compiler) {
                    into.insert(o.name.to_string(), v);
                }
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
                            EXTENDS.elements().unwrap(),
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
    fn extended(&mut self, path: &str, stack: &[String]) -> Option<(Value, Opts)> {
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
        let base = tspath::get_directory_path(path);
        let file = tspath::get_base_file_name(path);
        let resolved = tspath::get_normalized_absolute_path(&file, &base);
        if stack.contains(&resolved) {
            let chain: Vec<&str> = stack
                .iter()
                .map(String::as_str)
                .chain([resolved.as_str()])
                .collect();
            self.errors
                .push(diag(None, None, 18000, &[&chain.join(" -> ")]));
            // Report malformed values on the cyclic source too, but never inherit its options.
            let mut c = Converter::plain(Src { sf });
            if let Some(root) = sf
                .as_node()
                .statements()
                .first()
                .and_then(|s| s.expression())
            {
                c.value(root, None);
            }
            self.errors.extend(c.errors);
            return None;
        }
        let own = self.own_of_source(Src { sf }, &base, &file);
        Some(self.inherit(own, &base, resolved, stack))
    }

    fn inherit(
        &mut self,
        (mut raw, mut options, extended): (Value, Opts, Option<Vec<String>>),
        base: &str,
        resolved: String,
        stack: &[String],
    ) -> (Value, Opts) {
        if is_truthy(options.get("paths").and_then(Option::as_ref)) {
            options.insert(
                "pathsBasePath".into(),
                Some(Value::String(base.to_string())),
            );
        }
        if let Some(extended) = extended {
            let mut stack = stack.to_vec();
            stack.push(resolved);
            let mut result_options = Opts::new();
            let mut result_props: IndexMap<&str, Value> = IndexMap::new();
            for path in extended {
                let Some((ext_raw, ext_options)) = self.extended(&path, &stack) else {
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
                                        current_directory: base.to_string(),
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
                result_options.extend(ext_options);
            }
            if let Value::Object(o) = &mut raw {
                for (prop, v) in result_props {
                    o.insert(prop.to_string(), v);
                }
            }
            result_options.extend(options);
            options = result_options;
        }
        (raw, options)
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
        convert_options(
            Group::TypeAcquisition,
            member(&json, "typeAcquisition"),
            base,
            &mut options,
            &mut self.errors,
        );
        convert_options(
            Group::Watch,
            member(&json, "watchOptions"),
            base,
            &mut options,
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

impl SourceNotifier<'_, '_> {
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
            Some(d @ Decl::Group(_)) => {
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
            Some(Decl::Group(group)) => match option {
                Some(Decl::Opt(o)) if matches!(group, Group::Compiler) => {
                    self.options.insert(o.name.to_string(), value);
                }
                None if !key.is_empty() => errors.push(unknown_option(key, group, at)),
                _ => {}
            },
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
                    if ts5opts::compiler_only(key) {
                        self.root_compiler_options.extend(prop.name());
                    }
                }
                Some(_) => {}
            },
            Some(Decl::Opt(_)) | None => {}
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
    /// Explicit settings before defaults, for the project ownership tests.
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
    for o in COMPILER.iter().filter(|o| {
        o.allow_config_dir_template_substitution || (!o.is_command_line_only && o.is_file_path)
    }) {
        let Some(Some(value)) = options.get(o.name) else {
            continue;
        };
        let replaced = match (o.kind, value) {
            (Ty::String, Value::String(s)) if starts_with_config_dir(s) => {
                Some(Value::String(substitute(s, base)))
            }
            (Ty::List, Value::Array(list)) => substitute_list(list, base).map(Value::Array),
            (Ty::Object, Value::Object(map)) => {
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
    let trailing = skim_core::re!(r"(?:^|\/)\*\*\/?$");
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
    let base = tspath::normalize_slashes(base);
    let resolved = tspath::get_normalized_absolute_path(config_file_name, &base);
    let own = ctx.own_of_json(json, &base, config_file_name);
    let (raw, mut options) = ctx.inherit(own, &base, resolved, &[]);
    let base = base.as_str();
    substitute_templates(&mut options, base);
    if !config_file_name.is_empty() {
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

    let (co, raw_package_json_flags) = to_compiler_options(&options);
    let file_names = filematch::file_names(
        &specs,
        &base_for_files,
        co.get_allow_js(),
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
/// is the current directory of resolution (the project root); diagnostics name files relative to `shown_from` (the
/// directory of the process).
pub fn parse_tsconfig(
    path: &str,
    fs: &dyn FS,
    cwd: &str,
    shown_from: &str,
) -> Result<Config, String> {
    let read_error = |d: Diag| {
        format!(
            "cannot read {path}:\n{}",
            format_diagnostics(&[d], shown_from)
        )
    };
    let Some(text) = fs.read_file(path) else {
        return Err(read_error(diag(None, None, 5083, &[path])));
    };
    let sf = parse_json_text(path, &text);
    let mut errors = parse_diagnostics(sf);
    let mut c = Converter::plain(Src { sf });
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
            format_diagnostics(&errors, shown_from)
        ));
    }
    Ok(config)
}

/// A referenced project's config as a TypeScript 5 program reads it (parseJsonSourceFileConfigFileContent of the
/// JSON source file): None when unreadable, diagnostics ignored.
pub fn read_tsconfig(path: &str, fs: &dyn FS, cwd: &str) -> Option<Config> {
    let text = fs.read_file(path)?;
    let sf = parse_json_text(path, &text);
    let mut c = Converter::plain(Src { sf });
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

fn tristate(b: bool) -> Tristate {
    if b { Tristate::True } else { Tristate::False }
}

/// The tsrs options of TypeScript 5 options: explicit values as given, TypeScript 5 defaults where tsrs's differ.
fn to_compiler_options(o: &Opts) -> (CompilerOptions, (Tristate, Tristate)) {
    let mut co = CompilerOptions::default();
    for (name, value) in o {
        let Some(value) = value else { continue };
        let v = if let ("paths", Value::Object(paths)) = (name.as_str(), value) {
            // TypeScript 5 goes through a string substitution list by its characters.
            CompilerOptionsValue::Object(
                paths
                    .iter()
                    .map(|(k, v)| {
                        let substitutions = match v {
                            Value::String(_) => to_options_value(&Value::Array(array_like(v))),
                            v => to_options_value(v),
                        };
                        (k, substitutions)
                    })
                    .collect(),
            )
        } else {
            to_options_value(value)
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
    co.module_detection = co.get_emit_module_detection_kind();
    let raw = (
        co.resolve_package_json_exports,
        co.resolve_package_json_imports,
    );
    let mr = co.module_resolution;
    let supports_exports = matches!(
        mr,
        ModuleResolutionKind::NODE16
            | ModuleResolutionKind::NODE_NEXT
            | ModuleResolutionKind::BUNDLER
    );
    co.resolve_package_json_exports =
        tristate(supports_exports && co.get_resolve_package_json_exports());
    co.resolve_package_json_imports =
        tristate(supports_exports && co.get_resolve_package_json_imports());
    if co.resolve_json_module == Tristate::Unknown {
        co.resolve_json_module = tristate(
            matches!(co.module, ModuleKind::NODE20 | ModuleKind::NODE_NEXT)
                || mr == ModuleResolutionKind::BUNDLER,
        );
    }
    co.use_define_for_class_fields = tristate(co.get_use_define_for_class_fields());
    co.strict = co.strict.default_if_unknown(Tristate::False);
    co.no_unchecked_side_effect_imports = co
        .no_unchecked_side_effect_imports
        .default_if_unknown(Tristate::False);
    co.lib_replacement = co.lib_replacement.default_if_unknown(Tristate::True);
    if co.types.is_none() {
        co.types = Some(vec!["*".to_string()]);
    }
    // TypeScript 5 resolves bare names against baseUrl when no paths key matches: a "*" key with paths based there
    if !co.base_url.is_empty() {
        co.paths_base_path = co.base_url.clone();
        let paths = Arc::make_mut(co.paths.get_or_insert_with(Arc::default));
        if !paths.contains_key("*") {
            paths.insert("*".to_string(), Some(vec!["*".to_string()]));
        }
    }
    (co, raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;
    use skim_core::js::Object;
    use tsrs_core::{ModuleDetectionKind, NewLineKind};

    #[test]
    fn config_uses_embedded_lib_names_and_rejects_newer_compiler_settings() {
        let dir = TmpDir::new("tsconfig-libs");
        let path = dir.join("tsconfig.json");
        let parse = |text: &str| {
            std::fs::write(&path, text).unwrap();
            parse_tsconfig(
                path.to_str().unwrap(),
                tsrs_vfs::osvfs::fs(),
                dir.str(),
                dir.str(),
            )
        };
        let config = parse(
            r#"{"compilerOptions": {
            "lib": ["ESNext.Array", "esnext.collection", "esnext.error", "esnext.float16"],
            "moduleResolution": "node", "resolvePackageJsonExports": true,
            "moduleDetection": "legacy", "newLine": "crlf"
        }}"#,
        )
        .unwrap();
        let opts = config.options;
        assert_eq!(opts.module_resolution, ModuleResolutionKind::NODE10);
        assert_eq!(opts.resolve_package_json_exports, Tristate::False);
        assert_eq!(
            config.raw_package_json_flags,
            (Tristate::True, Tristate::Unknown)
        );
        assert_eq!(opts.module_detection, ModuleDetectionKind::Legacy);
        assert_eq!(opts.new_line, NewLineKind::CRLF);
        let libs = opts.lib.as_deref().unwrap();
        assert_eq!(libs.len(), 4);
        for (name, expected) in libs.iter().zip(["array", "collection", "error", "float16"]) {
            assert_eq!(
                crate::extract::tslibs::ts5_name(name),
                format!("lib.esnext.{expected}.d.ts")
            );
            assert!(crate::extract::tslibs::lib_text(name).is_some());
        }
        for setting in [
            r#""lib":["es2026.array"]"#,
            r#""target":"es2025""#,
            r#""runExternalCode":true"#,
        ] {
            assert!(
                parse(&format!(r#"{{"compilerOptions":{{{setting}}}}}"#)).is_err(),
                "{setting}"
            );
        }
    }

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
        let tmp = TmpDir::new("tsconfig");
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
            let got = match parse_tsconfig(&path, fs, &dir, &dir) {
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
        assert!(
            failures.is_empty(),
            "{} of {} configs differ:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
    }
}
