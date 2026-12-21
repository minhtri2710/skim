//! Package rules for TypeScript and JavaScript files (src/rules/packages.ts): imports of deprecated packages, of
//! packages missing from the nearest package.json, of devDependencies from production code and of installed
//! packages without types. Files without a package.json above them are not checked against a manifest.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::config_ast::build_facts;
use super::imports::{ImportEdge, import_edges};
use crate::config::RulesConfig;
use crate::manifests::{Installed, ManifestIndex};
use crate::nav::files::{read_text, workspace_files};
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::js::{Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{FindingFact, finding_id};

/// Dependency types that make a package available in production installs.
const PRODUCTION: &[&str] = &["npm", "npm-optional", "npm-peer"];

/// True when an exports map declares a "types" condition anywhere.
fn exports_types(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.iter().any(|(k, x)| k == "types" || exports_types(x)),
        Value::Array(a) => a.iter().any(exports_types),
        _ => false,
    }
}

/// "@scope/name" -> "@types/scope__name", "name" -> "@types/name" (the DefinitelyTyped naming).
fn types_package(pkg: &str) -> String {
    match pkg.strip_prefix('@') {
        Some(rest) => format!("@types/{}", rest.replacen('/', "__", 1)),
        None => format!("@types/{pkg}"),
    }
}

fn has_types(
    index: &ManifestIndex,
    file: &str,
    pkg: &str,
    installed: &Installed,
) -> Result<bool, String> {
    let json = &installed.json;
    let is_str = |k: &str| matches!(json.get(k), Some(Value::String(_)));
    if is_str("types") || is_str("typings") || json.get("exports").is_some_and(exports_types) {
        return Ok(true);
    }
    let main = json
        .get("main")
        .and_then(Value::as_str)
        .unwrap_or("index.js");
    let stem = skim_core::re!(r"\.[cm]?js$").replace_first(main, "");
    for c in ["index.d.ts".to_string(), format!("{stem}.d.ts")] {
        if Path::new(&installed.dir).join(c).exists() {
            return Ok(true);
        }
    }
    Ok(index.installed_from(file, &types_package(pkg))?.is_some())
}

fn is_data_import(e: &ImportEdge) -> bool {
    skim_core::re!(r"^[^ ]+\/[^ /]+\.(json|jsonc|wasm|txt|toml|ya?ml|css|scss|svg|png|jpe?g|gif|webp|woff2?|ttf|html|md)( |$)").test(&e.edge.provenance.detail)
}

fn finding(
    rule_id: &str,
    severity: &str,
    e: &ImportEdge,
    message: String,
    mut extra: Vec<(&str, Value)>,
) -> FindingFact {
    let loc = e.location();
    let mut evidence = Object::new();
    for (k, v) in extra.drain(..) {
        evidence.insert(k.to_string(), v);
    }
    evidence.insert("import".into(), import_evidence(e));
    FindingFact {
        id: finding_id(
            rule_id,
            &loc,
            &[e.edge.from_id.clone(), e.edge.to_id.clone()],
        ),
        rule_id: rule_id.into(),
        severity: severity.into(),
        message,
        location: loc,
        evidence: Value::Object(evidence),
    }
}

/// The evidence an import contributes to a finding.
pub fn import_evidence(e: &ImportEdge) -> Value {
    let mut prov = Object::new();
    prov.insert(
        "source".into(),
        Value::str(e.edge.provenance.source.clone()),
    );
    prov.insert(
        "confidence".into(),
        Value::Number(e.edge.provenance.confidence),
    );
    let mut o = Object::new();
    o.insert("from".into(), Value::str(e.from.clone()));
    o.insert("to".into(), Value::str(e.target()));
    o.insert(
        "line".into(),
        Value::Number(e.edge.provenance.start_line as f64),
    );
    o.insert(
        "specifier".into(),
        Value::str(e.edge.provenance.detail.clone()),
    );
    o.insert(
        "dependencyTypes".into(),
        Value::Array(
            e.dependency_types()
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    o.insert("provenance".into(), Value::Object(prov));
    Value::Object(o)
}

fn severity_of(config: &RulesConfig, key: &str) -> Option<String> {
    config
        .get(key)
        .as_object()
        .and_then(|o| o.get("severity"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Files only a bundler call builds: those a statically named bundler entry reaches through value imports, minus any
/// that a file outside the bundle also imports as a value (that file runs them without the bundler). Test files, tool
/// configs and the scripts that call a bundler are not consumers: they run at build or test time.
fn bundle_only_files(
    ws: &Workspace,
    edges: &[ImportEdge],
    tests: &JsRegex,
    tool_config: &skim_core::jsre::JsRegex,
) -> Result<HashSet<String>, String> {
    let all = workspace_files(ws)?;
    let known: HashSet<String> = all.iter().cloned().collect();
    let mut roots: Vec<String> = Vec::new();
    let mut builders: HashSet<String> = HashSet::new();
    for f in all
        .iter()
        .filter(|f| skim_core::re!(r"\.[cm]?[jt]sx?$").test(f))
    {
        let Some(text) = read_text(ws, f) else {
            continue;
        };
        if !(text.contains("entrypoints") || text.contains("entryPoints")) {
            continue;
        }
        if let Some(b) = build_facts(f, &text, &known)
            && !b.bundled.is_empty()
        {
            roots.extend(b.bundled);
            builders.insert(f.clone());
        }
    }
    if roots.is_empty() {
        return Ok(HashSet::new());
    }
    let runtime = super::unused::runtime_roots(ws, &all, &known);
    let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in edges {
        if let Some(to) = e.to_file.as_deref()
            && !e.dependency_types().iter().any(|t| t == "type-only")
        {
            next.entry(&e.from).or_default().push(to);
        }
    }
    let mut bundle: HashSet<&str> = roots.iter().map(String::as_str).collect();
    let mut queue: Vec<&str> = bundle.iter().copied().collect();
    while let Some(f) = queue.pop() {
        for to in next.get(f).map(Vec::as_slice).unwrap_or(&[]) {
            if bundle.insert(to) {
                queue.push(to);
            }
        }
    }
    // a runtime consumer shares its imports with the bundle: what it reaches is not bundle-only
    let consumer = |f: &str| {
        !bundle.contains(f) && !builders.contains(f) && !tests.test(f) && !tool_config.test(f)
    };
    let mut shared: HashSet<&str> = HashSet::new();
    let mut queue: Vec<&str> = Vec::new();
    for e in edges {
        if let Some(to) = e.to_file.as_deref()
            && bundle.contains(to)
            && consumer(&e.from)
            && !e.dependency_types().iter().any(|t| t == "type-only")
            && shared.insert(to)
        {
            queue.push(to);
        }
    }
    // a package entry or script runs without the bundler even when nothing imports it
    for r in &runtime {
        if bundle.contains(r.as_str()) && shared.insert(r) {
            queue.push(r);
        }
    }
    while let Some(f) = queue.pop() {
        for to in next.get(f).map(Vec::as_slice).unwrap_or(&[]) {
            if shared.insert(to) {
                queue.push(to);
            }
        }
    }
    Ok(bundle
        .into_iter()
        .filter(|f| !shared.contains(f))
        .map(str::to_string)
        .collect())
}

pub fn package_findings(
    store: &Store,
    ws: &Workspace,
    config: &RulesConfig,
) -> Result<Vec<FindingFact>, String> {
    let (deprecated, undeclared, dev_in_prod, types_missing) = (
        severity_of(config, "deprecated"),
        severity_of(config, "undeclared"),
        severity_of(config, "devInProd"),
        severity_of(config, "typesMissing"),
    );
    if deprecated.is_none()
        && undeclared.is_none()
        && dev_in_prod.is_none()
        && types_missing.is_none()
    {
        return Ok(Vec::new());
    }
    let index = ManifestIndex::new(ws);
    let tests = JsRegex::new(config.get("testFiles").as_str().unwrap_or(""), "")?;
    let tool_config = skim_core::re!(r"(^|\/)[^/]+\.config\.[cm]?[jt]s$");
    let languages: HashMap<String, String> = store
        .files()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|f| (f.path.clone(), f.language.clone()))
        .collect();
    let mut out = Vec::new();
    let edges = import_edges(&store.import_facts().map_err(|e| e.to_string())?);
    let bundle_only = if dev_in_prod.is_some() {
        bundle_only_files(ws, &edges, &tests, tool_config)?
    } else {
        HashSet::new()
    };
    for e in edges {
        let Some(pkg) = e.to_package.as_deref() else {
            continue;
        };
        let types = e.dependency_types();
        // "global" is TypeScript's pseudo-package of lib declarations
        if pkg == "global"
            || types.iter().any(|t| t == "core")
            || !matches!(
                languages.get(&e.from).map(String::as_str),
                Some("typescript" | "javascript")
            )
        {
            continue;
        }
        let manifest = index.manifest_of(&e.from)?;
        let installed = index.installed_from(&e.from, pkg)?;
        if let (Some(sev), Some(m)) = (&undeclared, &manifest)
            && types.iter().any(|t| t == "npm-no-pkg")
        {
            out.push(finding(
                "undeclared",
                sev,
                &e,
                format!(
                    "{} imports {pkg}, which {} does not declare",
                    e.from, m.path
                ),
                vec![
                    ("package", Value::str(pkg)),
                    ("manifest", Value::str(m.path.clone())),
                ],
            ));
        }
        let dev_only = types.iter().any(|t| t == "npm-dev")
            && !types.iter().any(|t| PRODUCTION.contains(&t.as_str()));
        if let (Some(sev), Some(m)) = (&dev_in_prod, &manifest)
            && dev_only
            && !types.iter().any(|t| t == "type-only")
            && !bundle_only.contains(&e.from)
            && !tests.test(&e.from)
            && !tool_config.test(&e.from)
        {
            out.push(finding(
                "dev-in-prod",
                sev,
                &e,
                format!(
                    "{} imports {pkg}, declared only in devDependencies of {}",
                    e.from, m.path
                ),
                vec![
                    ("package", Value::str(pkg)),
                    ("manifest", Value::str(m.path.clone())),
                ],
            ));
        }
        let Some(installed) = installed else { continue };
        if let (Some(sev), Some(Value::String(notice))) =
            (&deprecated, installed.json.get("deprecated"))
        {
            out.push(finding(
                "deprecated",
                sev,
                &e,
                format!("{} imports the deprecated package {pkg}: {notice}", e.from),
                vec![
                    ("package", Value::str(pkg)),
                    ("notice", Value::str(notice.clone())),
                ],
            ));
        }
        if let Some(sev) = &types_missing
            && !is_data_import(&e)
            && !has_types(&index, &e.from, pkg, &installed)?
        {
            let types = types_package(pkg);
            out.push(finding(
                    "types:missing",
                    sev,
                    &e,
                    format!("{pkg} has no type declarations, so calls and effects through it may be missed; install {types} if it exists"),
                    vec![("package", Value::str(pkg)), ("typesPackage", Value::str(types))],
                ));
        }
    }
    Ok(out)
}
