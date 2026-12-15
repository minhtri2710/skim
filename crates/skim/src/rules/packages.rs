//! Package rules for TypeScript and JavaScript files (src/rules/packages.ts): imports of deprecated packages, of
//! packages missing from the nearest package.json, of devDependencies from production code and of installed
//! packages without types. Files without a package.json above them are not checked against a manifest.

use std::collections::HashMap;
use std::path::Path;

use super::imports::{ImportEdge, import_edges};
use crate::config::RulesConfig;
use crate::js::{Object, Value};
use crate::jsre::JsRegex;
use crate::manifests::{Installed, ManifestIndex};
use crate::model::{FindingFact, finding_id};
use crate::store::Store;
use crate::workspace::Workspace;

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
    let stem = crate::re!(r"\.[cm]?js$").replace_first(main, "");
    for c in ["index.d.ts".to_string(), format!("{stem}.d.ts")] {
        if Path::new(&installed.dir).join(c).exists() {
            return Ok(true);
        }
    }
    Ok(index.installed_from(file, &types_package(pkg))?.is_some())
}

fn is_data_import(e: &ImportEdge) -> bool {
    crate::re!(r"^[^ ]+\/[^ /]+\.(json|jsonc|wasm|txt|toml|ya?ml|css|scss|svg|png|jpe?g|gif|webp|woff2?|ttf|html|md)( |$)").test(&e.edge.provenance.detail)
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
    let tool_config = crate::re!(r"(^|\/)[^/]+\.config\.[cm]?[jt]s$");
    let languages: HashMap<String, String> = store
        .list_files()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|f| (f.path, f.language))
        .collect();
    let mut out = Vec::new();
    for e in import_edges(
        &store
            .list_edges(Some("imports"))
            .map_err(|e| e.to_string())?,
    ) {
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
