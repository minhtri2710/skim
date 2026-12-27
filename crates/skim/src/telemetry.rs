//! Opt-in local usage records, owned by the user and independent of the rebuildable index: one row per CLI command
//! or MCP tool call in <XDG_STATE_HOME, else ~/.local/state>/skim/telemetry.db. Nothing is recorded, and no file or
//! directory is made, until the user runs skim telemetry on, which writes the consent file there. A project cannot
//! grant consent: nothing is read from it, the command is CLI only, and a telemetry directory inside the analyzed root
//! (an .envrc pointing XDG_STATE_HOME into the repo) is refused. A row holds only allowlisted metadata: surface,
//! command name, outcome class, exit code, duration, an output token estimate, a salted pseudonym of the project and
//! the skim version; never arguments, paths, queries, source, messages or secrets. Rows older than 30 days are deleted
//! on every write and inspection. Nothing is sent anywhere. Recording never changes a command's result: a locked or
//! damaged database is an error the caller drops.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use skim_core::js::Value;
use skim_core::model::sha256;
use skim_core::output::packet::{Packet, Section, obj};

use crate::error::{Error, Result};
use crate::fsx::real;

pub const RETENTION_DAYS: i64 = 30;
const DAY_MS: i64 = 86_400_000;
const DB: &str = "telemetry.db";
const CONSENT: &str = "consent";
const CONSENT_KIND: &str = "telemetry-consent";
const CONSENT_KEYS: [&str; 2] = ["id", "since"];
const CONSENT_MAX: usize = 1024;
const SCHEMA: i64 = 1;
/// How long a write waits for another skim holding the database before it gives up (and the row is dropped).
const BUSY: Duration = Duration::from_millis(50);
const RECENT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Cli,
    Mcp,
}

impl Surface {
    fn name(self) -> &'static str {
        match self {
            Surface::Cli => "cli",
            Surface::Mcp => "mcp",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Usage,
    Target,
    Error,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Usage => "usage",
            Outcome::Target => "target",
            Outcome::Error => "error",
        }
    }

    pub fn of(err: &Error) -> Outcome {
        match err {
            Error::Usage(_) => Outcome::Usage,
            Error::Target(_) => Outcome::Target,
            Error::Other(_) | Error::Stale(_) => Outcome::Error,
        }
    }
}

/// One command or tool call. command is a name from the fixed list of the surface (the CLI commands, the MCP tools);
/// anything else is recorded as "other".
#[derive(Clone, Debug)]
pub struct Event {
    pub surface: Surface,
    pub command: &'static str,
    pub outcome: Outcome,
    pub exit: i32,
    pub duration_ms: u64,
    pub tokens: u64,
}

/// The telemetry directory: <XDG_STATE_HOME>/skim, else <HOME>/.local/state/skim; None when neither is absolute.
pub fn dir() -> Option<PathBuf> {
    let absolute = |v: &str| {
        std::env::var_os(v)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|h| h.join(".local").join("state")))
        .map(|b| b.join("skim"))
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn inside(dir: &Path, root: &str) -> bool {
    real(dir).starts_with(real(Path::new(root)))
}

fn command_name(c: &'static str) -> &'static str {
    if !c.is_empty()
        && c.len() <= 32
        && c.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        c
    } else {
        "other"
    }
}

struct Consent {
    id: String,
}

/// The consent in dir, None when there is none. A consent that is a symlink or not a valid artifact is an error.
fn consent(dir: &Path) -> std::result::Result<Option<Consent>, String> {
    let path = dir.join(CONSENT);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(crate::fsx::message(&e, "lstat", Some(&path))),
        Ok(m) if !m.is_file() => return Err(format!("{} is not a regular file", path.display())),
        Ok(_) => {}
    }
    let bytes = crate::artifact::read_bounded(&path, CONSENT_MAX)?;
    let v = crate::artifact::decode(CONSENT_KIND, &bytes, CONSENT_MAX, &CONSENT_KEYS)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if v[0].len() != 32 || !v[0].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{}: the id is not 32 hex digits", path.display()));
    }
    Ok(Some(Consent { id: v[0].clone() }))
}

fn mkdir_private(dir: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| crate::fsx::message(&e, "mkdir", Some(dir)))
}

fn private(path: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| crate::fsx::message(&e, "chmod", Some(path)))
}

/// The database in dir; with create false, None when it does not exist (nothing is made). A symbolic link in its place
/// is an error: neither opened nor given a mode.
fn open(dir: &Path, create: bool) -> std::result::Result<Option<Connection>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(DB);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a regular file: skim telemetry clear removes it",
                path.display()
            ));
        }
        Err(_) if !create => return Ok(None),
        // made private from the start; another skim may have made it since
        Err(_) => match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(crate::fsx::message(&e, "open", Some(&path)));
            }
            _ => {}
        },
    }
    let sql = |e: rusqlite::Error| format!("{}: {e}", path.display());
    let db = Connection::open_with_flags(
        // NOFOLLOW refuses a link anywhere in the path, and the directory may be reached through one
        real(dir).join(DB),
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)?;
    db.busy_timeout(BUSY).map_err(sql)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(sql)?;
    match version {
        0 => db
            .execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS events (
                   ts INTEGER NOT NULL,
                   surface TEXT NOT NULL CHECK (surface IN ('cli', 'mcp')),
                   command TEXT NOT NULL CHECK (length(command) BETWEEN 1 AND 32),
                   outcome TEXT NOT NULL CHECK (outcome IN ('ok', 'usage', 'target', 'error')),
                   exit INTEGER NOT NULL,
                   duration_ms INTEGER NOT NULL,
                   tokens INTEGER NOT NULL,
                   repo TEXT NOT NULL CHECK (length(repo) = 16),
                   version TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS events_ts ON events (ts);
                 PRAGMA user_version = 1;
                 COMMIT;",
            )
            .map_err(sql)?,
        SCHEMA => {}
        v => {
            return Err(format!(
                "{} has schema {v}, not {SCHEMA}: skim telemetry clear removes it",
                path.display()
            ));
        }
    }
    Ok(Some(db))
}

fn prune(db: &Connection, now: i64) -> std::result::Result<usize, String> {
    db.execute(
        "DELETE FROM events WHERE ts < ?1",
        params![now - RETENTION_DAYS * DAY_MS],
    )
    .map_err(|e| e.to_string())
}

/// A pseudonym of the project: stable for one consent, unlinkable to the path without the consent's id.
fn pseudonym(id: &str, root: &str) -> String {
    sha256(&format!(
        "skim-telemetry\n{id}\n{}",
        real(Path::new(root)).display()
    ))[..16]
        .to_string()
}

/// Records the event when the user has consented: Ok(false) and no file touched when not (no consent, no directory,
/// or a directory inside the analyzed root).
pub fn record(
    dir: Option<&Path>,
    root: &str,
    e: &Event,
    now: i64,
) -> std::result::Result<bool, String> {
    let Some(dir) = dir else { return Ok(false) };
    if inside(dir, root) {
        return Ok(false);
    }
    let Some(c) = consent(dir)? else {
        return Ok(false);
    };
    let db = open(dir, true)?.expect("created");
    prune(&db, now)?;
    db.execute(
        "INSERT INTO events (ts, surface, command, outcome, exit, duration_ms, tokens, repo, version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            now,
            e.surface.name(),
            command_name(e.command),
            e.outcome.name(),
            e.exit,
            e.duration_ms as i64,
            e.tokens as i64,
            pseudonym(&c.id, root),
            env!("CARGO_PKG_VERSION"),
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

fn random_id() -> std::result::Result<String, String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("no random id: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn remove(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::Other(crate::fsx::message(&e, "unlink", Some(path)))),
    }
}

fn no_dir<T>() -> Result<T> {
    Err(Error::Other(
        "no telemetry directory: neither XDG_STATE_HOME nor HOME is an absolute path".into(),
    ))
}

/// skim telemetry [status|on|off|clear]: inspect, give or take back consent, delete the records.
pub fn command(sub: &str, dir: Option<&Path>, root: &str, now: i64) -> Result<Packet> {
    match sub {
        "status" => status(dir, root, now),
        "on" => {
            let Some(dir) = dir else { return no_dir() };
            if inside(dir, root) {
                return Err(Error::Usage(format!(
                    "the telemetry directory {} is inside the project {root}: a project cannot hold consent; set XDG_STATE_HOME outside it",
                    dir.display()
                )));
            }
            if consent(dir).map_err(Error::Other)?.is_none() {
                mkdir_private(dir).map_err(Error::Other)?;
                let path = dir.join(CONSENT);
                let text = crate::artifact::encode(
                    CONSENT_KIND,
                    &[
                        ("id", random_id().map_err(Error::Other)?),
                        ("since", now.to_string()),
                    ],
                );
                crate::fsx::write_atomic(&path, text.as_bytes())
                    .map_err(|e| Error::Other(crate::fsx::message(&e, "write", Some(&path))))?;
                private(&path).map_err(Error::Other)?;
            }
            status(Some(dir), root, now)
        }
        "off" => {
            let Some(dir) = dir else { return no_dir() };
            remove(&dir.join(CONSENT))?;
            status(Some(dir), root, now)
        }
        "clear" => {
            let Some(dir) = dir else { return no_dir() };
            let mut removed = 0;
            for f in [
                DB.to_string(),
                format!("{DB}-journal"),
                format!("{DB}-wal"),
                format!("{DB}-shm"),
            ] {
                removed += usize::from(remove(&dir.join(f))?);
            }
            let mut p = status(Some(dir), root, now)?;
            p.title = format!("telemetry: records deleted ({removed} files)");
            Ok(p)
        }
        other => Err(Error::Usage(format!(
            "unknown telemetry action {other}: use status, on, off or clear"
        ))),
    }
}

/// What is recorded and where: consent, the directory, totals per command and the latest rows, after deleting expired
/// ones. Reads and makes nothing when there is no database.
fn status(dir: Option<&Path>, root: &str, now: i64) -> Result<Packet> {
    let Some(dir) = dir else { return no_dir() };
    let (state, on) = match consent(dir) {
        Ok(Some(_)) if inside(dir, root) => (
            "off: the telemetry directory is inside this project".to_string(),
            false,
        ),
        Ok(Some(_)) => ("on".to_string(), true),
        Ok(None) => ("off".to_string(), false),
        Err(e) => (format!("off: {e}"), false),
    };
    let mut sections = vec![Section::new(
        "Telemetry",
        vec![
            format!("state: {state}"),
            format!("directory: {}", dir.display()),
            format!("kept: {RETENTION_DAYS} days; nothing is sent; skim telemetry clear deletes the records"),
            "recorded: surface, command, outcome, exit code, duration, output tokens (estimate), project pseudonym, version".into(),
        ],
    )];
    let mut totals = Vec::new();
    let mut recent = Vec::new();
    if let Some(db) = open(dir, false).map_err(Error::Other)? {
        prune(&db, now).map_err(Error::Other)?;
        let sql = |e: rusqlite::Error| Error::Other(e.to_string());
        let mut q = db
            .prepare(
                "SELECT surface, command, count(*), sum(outcome = 'ok'), CAST(avg(duration_ms) AS INTEGER), sum(tokens)
                 FROM events GROUP BY surface, command ORDER BY count(*) DESC, surface, command",
            )
            .map_err(sql)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(sql)?;
        for r in rows {
            totals.push(r.map_err(sql)?);
        }
        let mut q = db
            .prepare(&format!(
                "SELECT ts, surface, command, outcome, exit, duration_ms, tokens, repo FROM events ORDER BY ts DESC, rowid DESC LIMIT {RECENT}"
            ))
            .map_err(sql)?;
        let rows = q
            .query_map([], |r| {
                Ok(format!(
                    "{} {} {} {} exit {} {} ms {} tokens repo {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?
                ))
            })
            .map_err(sql)?;
        for r in rows {
            recent.push(r.map_err(sql)?);
        }
    }
    let events: i64 = totals.iter().map(|t| t.2).sum();
    if !totals.is_empty() {
        sections.push(Section::new(
            "By command",
            totals
                .iter()
                .map(|(s, c, n, ok, ms, tok)| {
                    format!("{s} {c}: {n} ({ok} ok), avg {ms} ms, {tok} tokens")
                })
                .collect(),
        ));
        sections.push(Section::new("Latest", recent));
    }
    Ok(Packet {
        title: format!(
            "telemetry: {} ({events} records)",
            if on { "on" } else { "off" }
        ),
        sections,
        evidence: vec![],
        caveats: vec![],
        next: vec![],
        data: obj(vec![
            ("enabled", Value::Bool(on)),
            ("directory", Value::str(dir.display().to_string())),
            ("retentionDays", Value::Number(RETENTION_DAYS as f64)),
            ("records", Value::Number(events as f64)),
            (
                "commands",
                Value::Array(
                    totals
                        .iter()
                        .map(|(s, c, n, ok, ms, tok)| {
                            obj(vec![
                                ("surface", Value::str(s.as_str())),
                                ("command", Value::str(c.as_str())),
                                ("count", Value::Number(*n as f64)),
                                ("ok", Value::Number(*ok as f64)),
                                ("avgMs", Value::Number(*ms as f64)),
                                ("tokens", Value::Number(*tok as f64)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    const T0: i64 = 1_800_000_000_000;

    fn event(command: &'static str) -> Event {
        Event {
            surface: Surface::Cli,
            command,
            outcome: Outcome::Ok,
            exit: 0,
            duration_ms: 12,
            tokens: 34,
        }
    }

    fn count(dir: &Path) -> i64 {
        let db = Connection::open(dir.join(DB)).unwrap();
        db.query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    fn setup(label: &str) -> (TmpDir, PathBuf, String) {
        let t = TmpDir::canonical(label);
        let dir = t.join("state/skim");
        let root = t.join("project");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.to_str().unwrap().to_string();
        (t, dir, root)
    }

    #[test]
    fn nothing_is_made_or_recorded_without_consent() {
        let (t, dir, root) = setup("tel-off");
        assert_eq!(record(Some(&dir), &root, &event("check"), T0), Ok(false));
        assert!(!t.join("state").exists());
        let p = command("status", Some(&dir), &root, T0).unwrap();
        assert_eq!(p.title, "telemetry: off (0 records)");
        assert!(!t.join("state").exists());
        assert_eq!(record(None, &root, &event("check"), T0), Ok(false));
    }

    #[test]
    fn records_expire_after_thirty_days_and_clear_and_off_stop_them() {
        let (_t, dir, root) = setup("tel-retention");
        command("on", Some(&dir), &root, T0).unwrap();
        for (i, day) in [0, 10, 29].iter().enumerate() {
            assert_eq!(
                record(
                    Some(&dir),
                    &root,
                    &event(["check", "show", "refs"][i]),
                    T0 + day * DAY_MS
                ),
                Ok(true)
            );
        }
        assert_eq!(count(&dir), 3);
        // a write 31 days on deletes the first (0, 10, 29 -> 10, 29, 31)
        record(Some(&dir), &root, &event("check"), T0 + 31 * DAY_MS).unwrap();
        assert_eq!(count(&dir), 3);
        // a row exactly 30 days old is kept, one a millisecond older is not
        record(Some(&dir), &root, &event("check"), T0 + 40 * DAY_MS).unwrap();
        assert_eq!(count(&dir), 4, "10, 29, 31, 40");
        record(Some(&dir), &root, &event("check"), T0 + 40 * DAY_MS + 1).unwrap();
        assert_eq!(count(&dir), 4, "29, 31, 40, 40+1ms");
        // inspecting deletes expired rows too
        let p = command("status", Some(&dir), &root, T0 + 71 * DAY_MS).unwrap();
        assert_eq!(p.title, "telemetry: on (0 records)");
        assert_eq!(count(&dir), 0);
        record(Some(&dir), &root, &event("check"), T0 + 70 * DAY_MS).unwrap();
        let p = command("clear", Some(&dir), &root, T0 + 70 * DAY_MS).unwrap();
        assert_eq!(p.title, "telemetry: records deleted (1 files)");
        assert!(!dir.join(DB).exists());
        command("off", Some(&dir), &root, T0).unwrap();
        assert_eq!(record(Some(&dir), &root, &event("check"), T0), Ok(false));
        assert!(!dir.join(DB).exists());
    }

    #[test]
    fn a_row_holds_only_allowlisted_values() {
        let (_t, dir, root) = setup("tel-row");
        command("on", Some(&dir), &root, T0).unwrap();
        let leaked: &'static str = Box::leak(format!("show {root}").into_boxed_str());
        record(Some(&dir), &root, &event(leaked), T0).unwrap();
        record(Some(&dir), &root, &event("check"), T0).unwrap();
        let db = Connection::open(dir.join(DB)).unwrap();
        let rows: Vec<(String, String)> = db
            .prepare("SELECT command, repo FROM events ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows[0].0, "other");
        assert_eq!(rows[1].0, "check");
        // the pseudonym is 16 hex digits of a salted hash: no part of the path
        assert!(
            rows[0].1.len() == 16 && rows[0].1.bytes().all(|b| b.is_ascii_hexdigit()),
            "{}",
            rows[0].1
        );
        assert_eq!(rows[0].1, rows[1].1);
        let mode = |p: &Path| {
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions())
                & 0o777
        };
        assert_eq!(
            (mode(&dir), mode(&dir.join(DB)), mode(&dir.join(CONSENT))),
            (0o700, 0o600, 0o600)
        );
    }

    #[test]
    fn a_locked_or_damaged_database_fails_fast_without_panicking() {
        let (_t, dir, root) = setup("tel-lock");
        command("on", Some(&dir), &root, T0).unwrap();
        record(Some(&dir), &root, &event("check"), T0).unwrap();
        let holder = Connection::open(dir.join(DB)).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = std::time::Instant::now();
        assert!(record(Some(&dir), &root, &event("check"), T0).is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        holder.execute_batch("ROLLBACK").unwrap();
        drop(holder);
        std::fs::write(dir.join(DB), b"not a database, not at all, not even close").unwrap();
        assert!(record(Some(&dir), &root, &event("check"), T0).is_err());
        let p = command("clear", Some(&dir), &root, T0).unwrap();
        assert!(p.title.starts_with("telemetry: records deleted"));
        assert_eq!(record(Some(&dir), &root, &event("check"), T0), Ok(true));
    }

    #[test]
    fn a_linked_database_is_refused_and_its_target_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (t, dir, root) = setup("tel-link");
        command("on", Some(&dir), &root, T0).unwrap();
        let target = t.join("target");
        std::os::unix::fs::symlink(&target, dir.join(DB)).unwrap();
        assert!(record(Some(&dir), &root, &event("check"), T0).is_err());
        assert!(!target.exists(), "made through the link");
        std::fs::write(&target, "").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(record(Some(&dir), &root, &event("check"), T0).is_err());
        assert!(command("status", Some(&dir), &root, T0).is_err());
        let m = std::fs::metadata(&target).unwrap();
        assert_eq!((m.len(), m.permissions().mode() & 0o777), (0, 0o644));
        // clear removes the link, not what it points to
        command("clear", Some(&dir), &root, T0).unwrap();
        assert!(target.exists());
        assert_eq!(record(Some(&dir), &root, &event("check"), T0), Ok(true));
    }

    #[test]
    fn a_directory_inside_the_project_or_a_linked_consent_grants_nothing() {
        let (t, _dir, root) = setup("tel-repo");
        let inner = Path::new(&root).join(".state/skim");
        assert!(matches!(
            command("on", Some(&inner), &root, T0),
            Err(Error::Usage(_))
        ));
        // a consent the project ships (copied from a real one) is not honored there either
        let outside = t.join("state/skim");
        command("on", Some(&outside), &root, T0).unwrap();
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::copy(outside.join(CONSENT), inner.join(CONSENT)).unwrap();
        assert_eq!(record(Some(&inner), &root, &event("check"), T0), Ok(false));
        assert!(!inner.join(DB).exists());
        let elsewhere = t.join("other/skim");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(inner.join(CONSENT), elsewhere.join(CONSENT)).unwrap();
        assert!(record(Some(&elsewhere), &root, &event("check"), T0).is_err());
        assert!(!elsewhere.join(DB).exists());
    }
}
