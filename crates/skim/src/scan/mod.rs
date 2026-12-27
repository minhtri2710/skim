//! Scanners over file text (src/scan): the shared helpers of src/scan/scan.ts.

pub mod audit;
pub mod iac;
pub mod lockfiles;
pub mod osv;
pub mod run;
pub mod secrets;

use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{FindingFact, Location, finding_id};

/// A scanner match before it becomes a finding.
pub struct ScanHit {
    pub rule_id: String,
    pub severity: String,
    pub file: String,
    pub line: i64,
    /// Column (1-based) of the match; part of the finding id so two matches on one line stay distinct.
    pub col: i64,
    pub message: String,
    /// JSON evidence; must already be redacted.
    pub evidence: Object,
    pub confidence: f64,
    pub detail: Option<String>,
}

pub fn hit_to_finding(h: &ScanHit) -> FindingFact {
    let location = Location {
        file: h.file.clone(),
        start_line: h.line,
        end_line: h.line,
    };
    let mut evidence = h.evidence.clone();
    let mut provenance = Object::new();
    provenance.insert("source".into(), Value::str("scan"));
    provenance.insert("confidence".into(), Value::Number(h.confidence));
    if let Some(d) = h.detail.as_ref().filter(|d| !d.is_empty()) {
        provenance.insert("detail".into(), Value::str(d.clone()));
    }
    evidence.insert("provenance".into(), Value::Object(provenance));
    FindingFact {
        id: finding_id(&h.rule_id, &location, &[format!("col:{}", h.col)]),
        rule_id: h.rule_id.clone(),
        severity: h.severity.clone(),
        message: h.message.clone(),
        location,
        evidence: Value::Object(evidence),
    }
}

/// "AKIA...[20 chars]": the length and the first 4 characters, which a value under 16 characters does not show.
pub fn redact(value: &str) -> String {
    let len = js::utf16_len(value);
    let shown = if len < 16 { 0 } else { 4 };
    format!("{}...[{len} chars]", js::slice_utf16(value, 0, shown))
}

/// A shell command or URL without its credentials: URL userinfo, values of credential-named parameters, variables and
/// options, credential headers and user:password options.
pub fn hide_credentials(text: &str) -> String {
    const VALUE: &str = r#"(?:"[^"]*"|'[^']*'|[^\s"'&#;]+)"#;
    const NAME: &str = "(?:auth|cookie|credential|key|passw|pwd|secret|token)";
    static RES: std::sync::LazyLock<[JsRegex; 5]> = std::sync::LazyLock::new(|| {
        [
            r#"(:\/\/)[^\/?#\s"'`]*(?=@)"#.to_string(),
            // a quoted header ends at its quote, an unquoted one at a space that is not escaped
            format!(r#"(\s(?:-\w*H|--header)[=\s\\$]*(["'])[\w-]*{NAME}[\w-]*\s*:\s*)(?:\\.|(?!\2).)+"#),
            format!(r#"(\s(?:-\w*H|--header)[=\s]*[\w-]*{NAME}[\w-]*:)(?:\\.|[^\s"'\\])+"#),
            format!(
                r#"((?:^|[\s?&#;"'])[\w.-]*(?:(?:auth|credential|passw|pwd|secret|signature|token)[\w.-]*|key|sig)=){VALUE}"#
            ),
            format!(
                r#"(\s(?:(?:-\w*u|--(?:proxy-)?user)[=\s]*(?=\S*:)|--[\w-]*password\s+|--oauth2-bearer\s+)){VALUE}"#
            ),
        ]
        .map(|re| JsRegex::new(&re, "gi").unwrap())
    });
    RES.iter().fold(text.to_string(), |text, re| {
        re.replace_with(&text, |m| {
            format!("{}[redacted]", m.get(1).unwrap_or_default())
        })
    })
}

/// Whether the source a finding points at holds a secret, so neither a model nor a next step may show it: a secret
/// finding, any finding in an env file, or one whose evidence says a value was redacted.
pub fn on_secret(f: &FindingFact) -> bool {
    f.rule_id.starts_with("secrets:")
        || secrets::is_env_file(&f.location.file)
        || f.evidence
            .as_object()
            .is_some_and(|e| e.contains_key("redacted"))
}

/// Shannon entropy in bits per character (code point).
pub fn entropy(s: &str) -> f64 {
    let mut counts: indexmap::IndexMap<char, usize> = indexmap::IndexMap::new();
    for c in s.chars() {
        *counts.entry(c).or_default() += 1;
    }
    let len = js::utf16_len(s) as f64;
    let mut h = 0.0;
    for n in counts.values() {
        let p = *n as f64 / len;
        h -= p * p.log2();
    }
    h
}

pub fn basename(file: &str) -> &str {
    file.rfind('/').map_or(file, |i| &file[i + 1..])
}
