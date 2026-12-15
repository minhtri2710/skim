//! One CI gate: blast radius against a base and the findings the change introduces (src/review/ci.ts).

use std::io::Write;
use std::path::Path;

use crate::error::Result;
use crate::ops::{CheckOptions, Session, blast, check, resolve_base};
use crate::output::markdown::render_markdown;
use crate::output::packet::Packet;
use crate::review::review::change_exit_code;
use crate::rules::sarif::{SarifFinding, to_sarif};

pub struct CiOptions<'a> {
    pub base: Option<&'a str>,
    pub sarif_path: Option<&'a Path>,
    pub summary_path: Option<&'a Path>,
    pub version: &'a str,
}

pub struct CiResult {
    pub blast: Packet,
    pub check: Packet,
    /// max(blast exit code, 1 when a new error finding exists).
    pub code: i32,
    pub markdown: String,
}

/// Writes SARIF of the new findings to sarif_path and appends the markdown summary to summary_path (GitHub's
/// $GITHUB_STEP_SUMMARY) when given.
pub fn ci(session: &Session, opts: &CiOptions) -> Result<CiResult> {
    let base = resolve_base(session, opts.base)?;
    let (b, classification) = blast(session, Some(&base), None)?;
    let c = check(
        session,
        &CheckOptions {
            new_since: Some(base.clone()),
            ..Default::default()
        },
    )?;
    let findings = &c.findings;
    let open: Vec<_> = findings
        .iter()
        .filter(|f| f.finding.severity == "error" && f.triage.is_none())
        .map(|f| f.finding.clone())
        .collect();
    let code = change_exit_code(classification.exit_code(), &open);
    let markdown = [
        format!(
            "## skim: {}, {} new finding{}",
            classification.name(),
            findings.len(),
            if findings.len() == 1 { "" } else { "s" }
        ),
        String::new(),
        render_markdown(&b),
        render_markdown(&c.packet),
    ]
    .join("\n");
    if let Some(p) = opts.sarif_path {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let sarif = to_sarif(
            &findings
                .iter()
                .map(SarifFinding::assessed)
                .collect::<Vec<_>>(),
            opts.version,
        )?;
        std::fs::write(p, format!("{}\n", sarif.to_json_pretty())).map_err(|e| e.to_string())?;
    }
    if let Some(p) = opts.summary_path {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(p)
            .map_err(|e| e.to_string())?;
        f.write_all(format!("{markdown}\n").as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(CiResult {
        blast: b,
        check: c.packet,
        code,
        markdown,
    })
}
