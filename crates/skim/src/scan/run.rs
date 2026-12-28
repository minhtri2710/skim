//! The scan phase (src/scan/run.ts): secret and IaC findings over every discovered file, cached per file under its
//! content hash.

use super::iac::{
    is_compose_file, is_dockerfile, is_yaml, scan_compose, scan_dockerfile, scan_kubernetes,
    scan_terraform,
};
use super::secrets::{SecretOptions, env_file_hit, is_env_file, scan_secrets};
use super::{ScanHit, hit_to_finding};
use crate::nav::files::{read_text, workspace_files};
use crate::rules::cache::{CheckCache, PhaseFindings};
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::js::{Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{FindingFact, sha256};

/// Env files tracked by git in the project directories (an untracked .env is the intended setup).
fn tracked_env_files(ws: &Workspace, candidates: &[&String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for p in &ws.projects {
        let own: Vec<String> = candidates
            .iter()
            .filter(|f| ws.project_of(f).is_some_and(|o| o.name == p.name))
            .map(|f| f[p.prefix.len()..].to_string())
            .collect();
        if own.is_empty() {
            continue;
        }
        let mut args = vec!["ls-files", "-z", "--"];
        args.extend(own.iter().map(String::as_str));
        match crate::git::git(&p.root, &args) {
            Ok(stdout) => {
                for f in stdout.split('\0').filter(|f| !f.is_empty()) {
                    let f = format!("{}{f}", p.prefix);
                    if !out.contains(&f) {
                        out.push(f);
                    }
                }
            }
            // not a git repository: nothing is committed
            Err(crate::git::GitError::Failed(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(out)
}

fn hit_to_js(h: &ScanHit) -> Value {
    let mut o = Object::new();
    o.insert("ruleId".into(), Value::str(h.rule_id.clone()));
    o.insert("severity".into(), Value::str(h.severity.clone()));
    o.insert("file".into(), Value::str(h.file.clone()));
    o.insert("line".into(), Value::Number(h.line as f64));
    o.insert("col".into(), Value::Number(h.col as f64));
    o.insert("message".into(), Value::str(h.message.clone()));
    o.insert("evidence".into(), Value::Object(h.evidence.clone()));
    o.insert("confidence".into(), Value::Number(h.confidence));
    if let Some(d) = &h.detail {
        o.insert("detail".into(), Value::str(d.clone()));
    }
    Value::Object(o)
}

fn hit_from_js(v: &Value) -> ScanHit {
    let o = v.as_object();
    let get = |k: &str| o.and_then(|o| o.get(k));
    let s = |k: &str| {
        get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let n = |k: &str| get(k).and_then(Value::as_f64).unwrap_or(0.0);
    ScanHit {
        rule_id: s("ruleId"),
        severity: s("severity"),
        file: s("file"),
        line: n("line") as i64,
        col: n("col") as i64,
        message: s("message"),
        evidence: get("evidence")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        confidence: n("confidence"),
        detail: get("detail").and_then(Value::as_str).map(str::to_string),
    }
}

/// Secret and IaC findings over every discovered file (the workspace excludes apply). Values are redacted at the
/// scanner, so no finding field holds more than the first 4 characters of a secret. A file's findings depend on its
/// text only: they are cached under its content hash (the index's for indexed files, else hashed here), so only new
/// or changed files are scanned. Tracked env files are checked every run (git state, not text).
pub fn scan_findings(ws: &Workspace, store: &Store) -> Result<PhaseFindings<FindingFact>, String> {
    let (secrets, iac) = (ws.config.get("secrets"), ws.config.get("iac"));
    let on = |v: &Value| {
        matches!(
            v.as_object().and_then(|o| o.get("enabled")),
            Some(Value::Bool(true))
        )
    };
    let (secrets_on, iac_on) = (on(secrets), on(iac));
    if !secrets_on && !iac_on {
        return Ok(PhaseFindings {
            findings: vec![],
            analyzed: vec![],
        });
    }
    let severity = secrets
        .as_object()
        .and_then(|o| o.get("severity"))
        .and_then(Value::as_str)
        .unwrap_or("error")
        .to_string();
    let allow: Vec<JsRegex> = secrets
        .as_object()
        .and_then(|o| o.get("allow"))
        .and_then(Value::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .map(|r| JsRegex::new(r, ""))
        .collect::<Result<_, _>>()?;
    let files = workspace_files(ws)?;
    let indexed: std::collections::HashMap<String, String> = store
        .files()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|f| (f.path.clone(), f.content_hash.clone()))
        .collect();
    let mut cache = CheckCache::new(
        ws,
        store,
        "scan",
        &Value::Array(vec![secrets.clone(), iac.clone()]),
    )?;
    let mut hits: Vec<ScanHit> = Vec::new();
    if secrets_on {
        let envs: Vec<&String> = files.iter().filter(|f| is_env_file(f)).collect();
        for f in tracked_env_files(ws, &envs)? {
            hits.push(env_file_hit(&f, &severity));
        }
    }
    let opts = SecretOptions {
        severity,
        allow: &allow,
    };
    // the files the index does not record are hashed on several threads (a changed one is read again below)
    let unindexed: Vec<&String> = files.iter().filter(|f| !indexed.contains_key(*f)).collect();
    let hashed: std::collections::HashMap<&String, String> = unindexed
        .iter()
        .copied()
        .zip(crate::par::map(&unindexed, |f| {
            read_text(ws, f).as_deref().map(sha256).unwrap_or_default()
        }))
        .collect();
    for file in &files {
        let hash = match indexed.get(file) {
            Some(h) => h.clone(),
            None => hashed[file].clone(),
        };
        if let Some(rows) = cache.get(file, &hash) {
            hits.extend(rows.iter().map(hit_from_js));
            continue;
        }
        let text = read_text(ws, file);
        let mut found: Vec<ScanHit> = Vec::new();
        if let Some(text) = &text {
            if secrets_on {
                found.extend(scan_secrets(file, text, &opts));
            }
            if iac_on {
                if is_dockerfile(file) {
                    found.extend(scan_dockerfile(file, text));
                } else if is_compose_file(file) {
                    found.extend(scan_compose(file, text));
                } else if is_yaml(file) {
                    found.extend(scan_kubernetes(file, text));
                } else if file.ends_with(".tf") {
                    found.extend(scan_terraform(file, text));
                }
            }
        }
        cache.set(file, &hash, found.iter().map(hit_to_js).collect());
        hits.extend(found);
    }
    cache.save()?;
    Ok(PhaseFindings {
        findings: hits.iter().map(hit_to_finding).collect(),
        analyzed: cache.analyzed,
    })
}
