//! Reproducing a static finding later: a fingerprint of it (crate::artifact: rule, location, a hash of its evidence,
//! and what it was found from: the skim version, the git revision, the rules and workspace files and the files its
//! evidence names, each by sha256) and a verification that runs the static checks again and says whether the same
//! finding, with the same evidence, is still found, and what changed since. No source text, message or secret value
//! is kept, and nothing of the target is executed.

use std::collections::BTreeSet;
use std::path::Path;

use crate::artifact;
use crate::config::RULES_FILE;
use crate::error::{Error, Result};
use crate::npath;
use crate::ops::Session;
use crate::rules::check::{CheckPhases, run_check_phases, run_checks};
use crate::slice::graph::CallGraph;
use crate::slice::target::line_target;
use crate::store::SKIM_DIR;
use crate::workspace::WORKSPACE_FILE;
use skim_core::js::Value;
use skim_core::model::{FindingFact, sha256, sha256_bytes};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

const KIND: &str = "finding";
const KEYS: [&str; 9] = [
    "skim", "id", "rule", "location", "evidence", "revision", "config", "sources", "unread",
];
pub const MAX_BYTES: usize = 64 * 1024;
/// The most files a fingerprint names: past it the rest are counted, and their drift is not seen.
const MAX_SOURCES: usize = 64;

#[derive(Debug, PartialEq)]
struct Fingerprint {
    skim: String,
    id: String,
    rule: String,
    file: String,
    lines: (i64, i64),
    evidence: String,
    revision: String,
    config: String,
    /// (path, sha256 or "absent"), sorted by path.
    sources: Vec<(String, String)>,
    /// Files the evidence names past MAX_SOURCES.
    unread: usize,
}

fn evidence_hash(f: &FindingFact) -> String {
    sha256(
        &Value::Array(vec![
            Value::str(&f.rule_id),
            Value::str(&f.message),
            f.evidence.clone(),
        ])
        .to_json(),
    )
}

/// The files a finding rests on: its own and every indexed file its evidence names (a path, a target such as
/// "src/a.ts:12" or "src/a.ts:f", or a symbol id's file).
fn sources_of(session: &Session, f: &FindingFact) -> Result<Vec<String>> {
    fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
        match v {
            Value::String(s) => out.push(s),
            Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
            Value::Object(o) => o.iter().for_each(|(_, x)| strings(x, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    strings(&f.evidence, &mut found);
    let mut files = BTreeSet::from([f.location.file.clone()]);
    for s in found {
        for file in [
            s,
            s.split('#').next().unwrap_or(s),
            s.split(':').next().unwrap_or(s),
        ] {
            if !files.contains(file) && session.store.get_file(file)?.is_some() {
                files.insert(file.to_string());
            }
        }
    }
    Ok(files.into_iter().collect())
}

fn file_hash(session: &Session, logical: &str) -> String {
    session
        .workspace
        .abs_path(logical)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .map_or_else(|| "absent".to_string(), |b| sha256_bytes(&b))
}

fn config_hash(root: &str) -> String {
    let mut text = String::new();
    for name in [RULES_FILE, WORKSPACE_FILE] {
        let content = std::fs::read(npath::join(&[root, name]))
            .map_or_else(|_| "absent".to_string(), |b| sha256_bytes(&b));
        text.push_str(&format!("{name}\0{content}\n"));
    }
    sha256(&text)
}

fn revision(root: &str) -> Result<String> {
    Ok(
        crate::git::try_git(root, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .map_err(|e| Error::Other(e.to_string()))?
            .unwrap_or_else(|| "none".into()),
    )
}

fn current(session: &Session) -> Result<Vec<FindingFact>> {
    let graph = CallGraph::new(&session.store);
    Ok(run_checks(
        &session.workspace,
        &session.store,
        &session.workspace.root,
        &graph,
        None,
    )?)
}

fn current_for_rule(session: &Session, rule_id: &str) -> Result<Vec<FindingFact>> {
    let graph = CallGraph::new(&session.store);
    match CheckPhases::for_rule(rule_id) {
        Some(phases) => Ok(run_check_phases(
            &session.workspace,
            &session.store,
            &session.workspace.root,
            &graph,
            phases,
            None,
        )?),
        None => current(session),
    }
}

fn plain(text: &str, what: &str) -> Result<()> {
    if text.contains(['\t', '\n', '\r']) {
        return Err(Error::Other(format!(
            "{what} {text:?} holds a tab or line break: it cannot be fingerprinted"
        )));
    }
    Ok(())
}

impl Fingerprint {
    fn of(session: &Session, f: &FindingFact, version: &str) -> Result<Fingerprint> {
        let files = sources_of(session, f)?;
        for file in &files {
            plain(file, "file")?;
        }
        plain(&f.rule_id, "rule")?;
        let unread = files.len().saturating_sub(MAX_SOURCES);
        Ok(Fingerprint {
            skim: version.into(),
            id: f.id.clone(),
            rule: f.rule_id.clone(),
            file: f.location.file.clone(),
            lines: (f.location.start_line, f.location.end_line),
            evidence: evidence_hash(f),
            revision: revision(&session.root)?,
            config: config_hash(&session.root),
            sources: files
                .iter()
                .take(MAX_SOURCES)
                .map(|p| (p.clone(), file_hash(session, p)))
                .collect(),
            unread,
        })
    }

    fn encode(&self) -> String {
        artifact::encode(
            KIND,
            &[
                ("skim", self.skim.clone()),
                ("id", self.id.clone()),
                ("rule", self.rule.clone()),
                (
                    "location",
                    format!("{}\t{}\t{}", self.lines.0, self.lines.1, self.file),
                ),
                ("evidence", self.evidence.clone()),
                ("revision", self.revision.clone()),
                ("config", self.config.clone()),
                (
                    "sources",
                    self.sources
                        .iter()
                        .map(|(p, h)| format!("{h} {p}"))
                        .collect::<Vec<_>>()
                        .join("\t"),
                ),
                ("unread", self.unread.to_string()),
            ],
        )
    }

    fn decode(bytes: &[u8]) -> std::result::Result<Fingerprint, String> {
        let v = artifact::decode(KIND, bytes, MAX_BYTES, &KEYS)?;
        let hex = |what: &str, s: &str| {
            if s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                Ok(s.to_string())
            } else {
                Err(format!(
                    "{what} is not a sha256: {:?}",
                    s.chars().take(70).collect::<String>()
                ))
            }
        };
        let id = hex("id", &v[1])?;
        let mut loc = v[3].splitn(3, '\t');
        let (Some(a), Some(b), Some(file)) = (loc.next(), loc.next(), loc.next()) else {
            return Err("location is not start, end and file".into());
        };
        let line = |s: &str| {
            s.parse::<i64>()
                .ok()
                .filter(|n| *n >= 1)
                .ok_or(format!("line {s:?}"))
        };
        let lines = (line(a)?, line(b)?);
        if file.is_empty() || lines.0 > lines.1 {
            return Err("location is not a file and an ordered line range".into());
        }
        let mut sources = Vec::new();
        for entry in v[7].split('\t').filter(|e| !e.is_empty()) {
            let (h, p) = entry
                .split_once(' ')
                .ok_or("a source is not a hash and a path")?;
            if h != "absent" {
                hex("a source hash", h)?;
            }
            sources.push((p.to_string(), h.to_string()));
        }
        if sources.len() > MAX_SOURCES || sources.windows(2).any(|w| w[0].0 >= w[1].0) {
            return Err("sources are not sorted, distinct and at most 64".into());
        }
        let revision = v[5].clone();
        if revision != "none" {
            hex("revision", &revision).or_else(|_| {
                // a SHA-1 repository: 40 hex digits
                (revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| revision.clone())
                    .ok_or(format!("revision {revision:?}"))
            })?;
        }
        Ok(Fingerprint {
            skim: v[0].clone(),
            id,
            rule: v[2].clone(),
            file: file.to_string(),
            lines,
            evidence: hex("evidence", &v[4])?,
            revision,
            config: hex("config", &v[6])?,
            sources,
            unread: v[8].parse().map_err(|_| format!("unread {:?}", v[8]))?,
        })
    }
}

fn pick<'a>(findings: &'a [FindingFact], prefix: &str) -> Result<&'a FindingFact> {
    let prefix = skim_core::js::to_lower(prefix);
    let hits: Vec<&FindingFact> = findings
        .iter()
        .filter(|f| f.id.starts_with(&prefix))
        .collect();
    match hits.as_slice() {
        _ if prefix.len() < 4 => Err(Error::Target(
            "give at least 4 characters of the finding id".into(),
        )),
        [one] => Ok(one),
        [] => Err(Error::Target(format!(
            "no current finding id starts with {prefix}; skim check --all lists them"
        ))),
        many => Err(Error::Target(format!(
            "{} finding ids start with {prefix}; give more characters",
            many.len()
        ))),
    }
}

/// Writes the fingerprint of the current finding whose id starts with prefix to out (default
/// .skim/findings/<id 12>.finding, which discovery skips).
pub fn record(session: &Session, prefix: &str, out: Option<&str>, version: &str) -> Result<Packet> {
    let findings = current(session)?;
    let f = pick(&findings, prefix)?;
    let fp = Fingerprint::of(session, f, version)?;
    let path = out.map_or_else(
        || {
            npath::join(&[
                &session.root,
                SKIM_DIR,
                "findings",
                &format!("{}.finding", &f.id[..12]),
            ])
        },
        String::from,
    );
    if let Some(dir) = Path::new(&path).parent() {
        crate::fsx::mkdir_all(dir)?;
    }
    crate::fsx::write_atomic(Path::new(&path), fp.encode().as_bytes())
        .map_err(|e| Error::Other(crate::fsx::message(&e, "open", Some(Path::new(&path)))))?;
    let at = line_target(&f.location.file, f.location.start_line, f.location.end_line);
    let mut lines = vec![
        format!("{} {at}", f.rule_id),
        format!("id: {}", f.id),
        format!(
            "revision {}, {} source file{}",
            fp.revision,
            fp.sources.len(),
            if fp.sources.len() == 1 { "" } else { "s" }
        ),
        format!("wrote {path}"),
    ];
    if fp.unread > 0 {
        lines.push(format!(
            "{} more files the evidence names are not fingerprinted: their drift is not seen",
            fp.unread
        ));
    }
    Ok(Packet {
        title: format!("reproduce: fingerprint of {}", &f.id[..12]),
        sections: vec![Section::new("Finding", lines)],
        evidence: vec![EvidenceSource::new("rule", 1.0)],
        caveats: vec!["the fingerprint holds hashes, the rule and the location: no source text, message or secret value".into()],
        next: vec![NextStep::new("reproduce", vec![("verify", Value::str(&path))])],
        data: obj(vec![
            ("id", Value::str(&f.id)),
            ("rule", Value::str(&f.rule_id)),
            ("path", Value::str(&path)),
            ("revision", Value::str(&fp.revision)),
            ("sources", Value::Number(fp.sources.len() as f64)),
        ]),
    })
}

/// Verifies a fingerprint against the workspace now. Exit 0 when the finding is reproduced (same id and evidence);
/// 1 when it is different, gone or the check is inconclusive.
pub fn verify(session: &Session, path: &str, version: &str) -> Result<(Packet, i32)> {
    let bytes = artifact::read_bounded(Path::new(path), MAX_BYTES)
        .map_err(|e| Error::Target(format!("{path}: {e}")))?;
    let fp = Fingerprint::decode(&bytes)
        .map_err(|e| Error::Target(format!("{path}: not a usable finding fingerprint: {e}")))?;
    let mut drift: Vec<String> = Vec::new();
    if fp.skim != version {
        drift.push(format!("skim {} -> {version}", fp.skim));
    }
    let rev = revision(&session.root)?;
    if rev != fp.revision {
        drift.push(format!("revision {} -> {rev}", fp.revision));
    }
    if config_hash(&session.root) != fp.config {
        drift.push(format!("config: {RULES_FILE} or {WORKSPACE_FILE} changed"));
    }
    for (p, h) in &fp.sources {
        let now = file_hash(session, p);
        if &now != h {
            drift.push(match (h.as_str(), now.as_str()) {
                ("absent", _) => format!("source {p} added"),
                (_, "absent") => format!("source {p} removed"),
                _ => format!("source {p} changed"),
            });
        }
    }
    let findings = current_for_rule(session, &fp.rule)?;
    let same = findings.iter().find(|f| f.id == fp.id);
    let near: Vec<&FindingFact> = findings
        .iter()
        .filter(|f| f.id != fp.id && f.rule_id == fp.rule && f.location.file == fp.file)
        .collect();
    let indexed = session.store.get_file(&fp.file)?.is_some();
    let (verdict, why) = match same {
        Some(f) if evidence_hash(f) == fp.evidence => (
            "reproduced",
            "the same finding with the same evidence".to_string(),
        ),
        Some(_) => (
            "different",
            "the same finding, with other evidence".to_string(),
        ),
        None if !near.is_empty() => (
            "different",
            format!(
                "not found; {} finding{} of {} in {} now: {}",
                near.len(),
                if near.len() == 1 { "" } else { "s" },
                fp.rule,
                fp.file,
                near.iter()
                    .take(5)
                    .map(|f| format!("{} at line {}", &f.id[..12], f.location.start_line))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        None if !indexed => (
            "inconclusive",
            format!(
                "{} is not analyzed now (removed or excluded): absence proves nothing",
                fp.file
            ),
        ),
        None if drift.is_empty() && fp.unread == 0 => (
            "gone",
            "not found, and nothing it was found from changed".to_string(),
        ),
        None => ("gone", "not found".to_string()),
    };
    let code = i32::from(verdict != "reproduced");
    let mut sections = vec![
        Section::new(
            format!("Verdict: {verdict}"),
            vec![
                format!(
                    "{} {}",
                    fp.rule,
                    line_target(&fp.file, fp.lines.0, fp.lines.1)
                ),
                why.clone(),
            ],
        ),
        Section::new(
            format!("Drift ({})", drift.len()),
            if drift.is_empty() {
                vec!["none: revision, config and every fingerprinted source are as recorded".into()]
            } else {
                drift.clone()
            },
        ),
    ];
    if fp.unread > 0 {
        sections.push(Section::new(
            "Not fingerprinted",
            vec![format!(
                "{} files the evidence named: their drift is not seen",
                fp.unread
            )],
        ));
    }
    Ok((
        Packet {
            title: format!("reproduce: {verdict}"),
            sections,
            evidence: vec![EvidenceSource::new("rule", 1.0)],
            caveats: vec![STATIC_CAVEAT.into()],
            next: vec![NextStep::new("check", vec![("rule", Value::str(&fp.rule))])],
            data: obj(vec![
                ("verdict", Value::str(verdict)),
                ("reason", Value::str(why)),
                ("id", Value::str(&fp.id)),
                (
                    "drift",
                    Value::Array(drift.into_iter().map(Value::String).collect()),
                ),
            ]),
        },
        code,
    ))
}
