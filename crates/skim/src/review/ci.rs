//! One CI gate: blast radius against a base and the findings the change introduces (src/review/ci.ts).

use std::io::Write;
use std::path::Path;

use crate::error::Result;
use crate::ops::{CheckOptions, Session, blast, check, resolve_base};
use crate::review::review::change_exit_code;
use crate::rules::sarif::{SarifFinding, to_sarif};
use crate::scan::conceal::Concealer;
use skim_core::output::markdown::render_markdown;
use skim_core::output::packet::Packet;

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
    // Run check --new-since first so the base revision cache is built once with findings=complete;
    // blast then hits the same cached base-<sha>.db instead of materializing and indexing twice.
    let c = check(
        session,
        &CheckOptions {
            new_since: Some(base.clone()),
            ..Default::default()
        },
    )?;
    let (b, classification) = blast(session, Some(&base), None)?;
    let concealer = Concealer::new(session)?;
    let (b, shown) = (concealer.packet(b)?, concealer.packet(c.packet)?);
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
        render_markdown(&shown),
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
        let sarif = concealer.data(&sarif)?;
        crate::fsx::write_atomic(p, format!("{}\n", sarif.to_json_pretty()).as_bytes())
            .map_err(|e| e.to_string())?;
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
        check: shown,
        code,
        markdown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{SKIM_DIR, open_database, open_readonly};
    use crate::tmpdir::TmpDir;
    use std::process::Command;

    fn git(root: &str, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn ci_builds_base_cache_once_with_complete_findings() {
        let tmp = TmpDir::canonical("ci-single-base");
        let root = tmp.to_string_lossy().into_owned();
        git(&root, &["init", "-b", "main"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        std::fs::write(
            tmp.join("tsconfig.json"),
            r#"{"compilerOptions":{"types":[]}}"#,
        )
        .unwrap();
        std::fs::write(tmp.join("a.ts"), "export const a = 1;\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--no-verify", "-m", "chore: base"]);

        // Working tree change on top of base commit.
        std::fs::write(
            tmp.join("a.ts"),
            "export const a = 1;\nexport const b = 2;\n",
        )
        .unwrap();

        let store = open_database(":memory:").unwrap();
        let mut session = Session::new(&root, store).unwrap();
        session.refresh().unwrap();

        let res = ci(
            &session,
            &CiOptions {
                base: Some("HEAD"),
                sarif_path: None,
                summary_path: None,
                version: "0.0.0-test",
            },
        )
        .unwrap();
        assert!(!res.markdown.is_empty());

        // Exactly one base-*.db exists and its findings metadata is "complete".
        let skim_dir = tmp.join(SKIM_DIR);
        let base_dbs: Vec<_> = std::fs::read_dir(&skim_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("base-") && n.ends_with(".db")
            })
            .collect();
        assert_eq!(base_dbs.len(), 1);
        let store = open_readonly(base_dbs[0].path().to_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(store.meta("findings").unwrap().as_deref(), Some("complete"));
    }
}
