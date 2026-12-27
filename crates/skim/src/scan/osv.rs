//! OSV client and cache (src/scan/osv.ts): package queries in batches, full vulnerability records, severity and
//! fixed versions. Network use is confined to query_packages and fetch_vulns, which only the audit command calls.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::lockfiles::Ecosystem;
use crate::store::SKIM_DIR;
use skim_core::js::{self, Object, Value};
use skim_core::model::sha256;

const OSV_URL: &str = "https://api.osv.dev";
/// OSV accepts at most 1000 queries per batch.
const BATCH: usize = 1000;
/// Most pages asked for in one batch: a server that never ends its paging is an error.
const MAX_PAGES: usize = 100;
const TIMEOUT: Duration = Duration::from_millis(30_000);

#[derive(Clone, Debug, PartialEq)]
pub struct PackageQuery {
    pub ecosystem: Ecosystem,
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryResult {
    pub query: PackageQuery,
    /// Sorted OSV ids affecting this version.
    pub ids: Vec<String>,
    pub fetched_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CachedVuln {
    /// The OSV record, validated against the fields skim reads and otherwise kept as received.
    pub vuln: Value,
    pub fetched_at: String,
}

/// Network calls made by one audit run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OsvStats {
    pub batch_requests: usize,
    pub vuln_requests: usize,
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

fn get_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    get(v, key).and_then(Value::as_str)
}

fn get_arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    get(v, key).and_then(Value::as_array).unwrap_or(&[])
}

/// Cache under <root>/.skim/osv: vulns/<id>.json and queries/<sha256(ecosystem, name, version)>.json.
pub struct OsvCache {
    pub dir: PathBuf,
}

fn query_key(q: &PackageQuery) -> String {
    sha256(&format!(
        "{}\0{}\0{}",
        q.ecosystem.osv_name(),
        q.name,
        q.version
    ))
}

fn safe_id(id: &str) -> String {
    skim_core::re!(r"[^\w.-]").replace_all(id, "_")
}

impl OsvCache {
    pub fn new(root: &str) -> Self {
        OsvCache {
            dir: Path::new(root).join(SKIM_DIR).join("osv"),
        }
    }

    fn read(&self, path: &Path) -> Option<Value> {
        // a torn or foreign file is a cache miss
        js::parse_json(&std::fs::read_to_string(path).ok()?).ok()
    }

    fn write(&self, path: &Path, value: &Value) -> Result<(), String> {
        let parent = path.parent().ok_or("cache path has no parent")?;
        crate::fsx::mkdir_all(parent)?;
        let data = format!("{}\n", value.to_json());
        crate::fsx::write_atomic(path, data.as_bytes())
            .map_err(|e| crate::fsx::message(&e, "write", Some(path)))
    }

    pub fn query(&self, q: &PackageQuery) -> Option<QueryResult> {
        let v = self.read(
            &self
                .dir
                .join("queries")
                .join(format!("{}.json", query_key(q))),
        )?;
        let ids = get(&v, "ids")?
            .as_array()?
            .iter()
            .map(|i| i.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        Some(QueryResult {
            query: q.clone(),
            ids,
            fetched_at: get_str(&v, "fetchedAt")?.to_string(),
        })
    }

    pub fn put_query(&self, r: &QueryResult) -> Result<(), String> {
        let mut o = Object::new();
        o.insert("ecosystem".into(), Value::str(r.query.ecosystem.osv_name()));
        o.insert("name".into(), Value::str(r.query.name.clone()));
        o.insert("version".into(), Value::str(r.query.version.clone()));
        o.insert(
            "ids".into(),
            Value::Array(r.ids.iter().cloned().map(Value::String).collect()),
        );
        o.insert("fetchedAt".into(), Value::str(r.fetched_at.clone()));
        self.write(
            &self
                .dir
                .join("queries")
                .join(format!("{}.json", query_key(&r.query))),
            &Value::Object(o),
        )
    }

    pub fn vuln(&self, id: &str) -> Option<CachedVuln> {
        let v = self.read(&self.dir.join("vulns").join(format!("{}.json", safe_id(id))))?;
        let vuln = get(&v, "vuln")?.clone();
        // ids that differ only in replaced characters share a file name
        if get_str(&vuln, "id")? != id {
            return None;
        }
        Some(CachedVuln {
            vuln,
            fetched_at: get_str(&v, "fetchedAt")?.to_string(),
        })
    }

    pub fn put_vuln(&self, v: &CachedVuln) -> Result<(), String> {
        let id = get_str(&v.vuln, "id").ok_or("OSV record without an id")?;
        let mut o = Object::new();
        o.insert("vuln".into(), v.vuln.clone());
        o.insert("fetchedAt".into(), Value::str(v.fetched_at.clone()));
        self.write(
            &self.dir.join("vulns").join(format!("{}.json", safe_id(id))),
            &Value::Object(o),
        )
    }
}

/// The OSV base URL: SKIM_OSV_URL (mirrors) or the public API.
pub fn base_url() -> String {
    let url = std::env::var("SKIM_OSV_URL")
        .ok()
        .map(|u| js::trim(&u).to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| OSV_URL.to_string());
    url.trim_end_matches('/').to_string()
}

/// Validates an OSV server root with the same policy as System-1 and embeddings:
/// http(s) without credentials/query/fragment, and plain http only on loopback.
pub fn validate_base_url(input: &str) -> Result<String, String> {
    let trimmed = js::trim(input);
    let (root, _) =
        crate::url::server_root(trimmed).map_err(|why| format!("SKIM_OSV_URL {why}"))?;
    Ok(root)
}

fn request(method: &str, url: &str, body: Option<String>) -> Result<Value, String> {
    let headers: Vec<(&str, String)> = if body.is_some() {
        vec![("content-type", "application/json".to_string())]
    } else {
        Vec::new()
    };
    let res = crate::http::send(method, url, &headers, body.as_deref(), TIMEOUT)
        .map_err(|e| format!("OSV request to {url} failed: {e}"))?;
    if !(200..300).contains(&res.status) {
        return Err(format!(
            "OSV request to {url} failed with HTTP {} ({} byte body not shown)",
            res.status,
            res.body.len()
        ));
    }
    js::parse_json(&res.body).map_err(|_| {
        format!(
            "OSV response from {url} is not JSON ({} byte body not shown)",
            res.body.len()
        )
    })
}

fn now_iso() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64);
    js::iso_date(ms)
}

fn cache_key(q: &PackageQuery) -> String {
    format!("{}\0{}\0{}", q.ecosystem.osv_name(), q.name, q.version)
}

/// One batch result row: {vulns?: [{id}], next_page_token?}.
fn batch_row(v: &Value) -> Option<(Vec<String>, Option<String>)> {
    v.as_object()?;
    let ids = match get(v, "vulns") {
        None => Vec::new(),
        Some(a) => a
            .as_array()?
            .iter()
            .map(|x| get_str(x, "id").map(str::to_string))
            .collect::<Option<Vec<_>>>()?,
    };
    let token = match get(v, "next_page_token") {
        None => None,
        Some(t) => Some(t.as_str()?.to_string()),
    };
    Some((ids, token))
}

/// Vulnerability ids for each package: cached query results unless refresh, the rest through
/// POST /v1/querybatch (1000 per batch, following next_page_token), stored in the cache.
pub fn query_packages(
    base: &str,
    cache: &OsvCache,
    packages: &[PackageQuery],
    refresh: bool,
    stats: &mut OsvStats,
) -> Result<Vec<QueryResult>, String> {
    let base = validate_base_url(base)?;
    let mut out: HashMap<String, QueryResult> = HashMap::new();
    let mut todo: Vec<&PackageQuery> = Vec::new();
    for q in packages {
        let k = cache_key(q);
        if out.contains_key(&k) || todo.iter().any(|t| cache_key(t) == k) {
            continue;
        }
        match if refresh { None } else { cache.query(q) } {
            Some(hit) => {
                out.insert(k, hit);
            }
            None => todo.push(q),
        }
    }
    for chunk in todo.chunks(BATCH) {
        struct Pending<'a> {
            q: &'a PackageQuery,
            ids: BTreeSet<String>,
            token: Option<String>,
        }
        let mut pending: Vec<Pending> = chunk
            .iter()
            .map(|q| Pending {
                q,
                ids: BTreeSet::new(),
                token: None,
            })
            .collect();
        let mut pages = 0;
        while let Some(first) = pending.first() {
            if pages == MAX_PAGES {
                return Err(format!(
                    "OSV server {base} sent more than {MAX_PAGES} pages for {}@{}",
                    first.q.name, first.q.version
                ));
            }
            pages += 1;
            stats.batch_requests += 1;
            let queries: Vec<Value> = pending
                .iter()
                .map(|p| {
                    let mut pkg = Object::new();
                    pkg.insert("ecosystem".into(), Value::str(p.q.ecosystem.osv_name()));
                    pkg.insert("name".into(), Value::str(p.q.name.clone()));
                    let mut o = Object::new();
                    o.insert("package".into(), Value::Object(pkg));
                    o.insert("version".into(), Value::str(p.q.version.clone()));
                    if let Some(t) = &p.token {
                        o.insert("page_token".into(), Value::str(t.clone()));
                    }
                    Value::Object(o)
                })
                .collect();
            let mut body = Object::new();
            body.insert("queries".into(), Value::Array(queries));
            let response = request(
                "POST",
                &format!("{base}/v1/querybatch"),
                Some(Value::Object(body).to_json()),
            )?;
            let rows: Option<Vec<_>> = get(&response, "results")
                .and_then(Value::as_array)
                .and_then(|r| r.iter().map(batch_row).collect());
            let rows = rows
                .filter(|r| r.len() == pending.len())
                .ok_or_else(|| format!("unexpected OSV querybatch response from {base}"))?;
            let fetched_at = now_iso();
            let mut again = Vec::new();
            for (mut p, (ids, token)) in pending.into_iter().zip(rows) {
                p.ids.extend(ids);
                if let Some(t) = token {
                    if p.token.as_ref() == Some(&t) {
                        return Err(format!(
                            "OSV server {base} repeated a page token for {}@{}",
                            p.q.name, p.q.version
                        ));
                    }
                    p.token = Some(t);
                    again.push(p);
                } else {
                    let result = QueryResult {
                        query: p.q.clone(),
                        ids: p.ids.iter().cloned().collect(),
                        fetched_at: fetched_at.clone(),
                    };
                    cache.put_query(&result)?;
                    out.insert(cache_key(p.q), result);
                }
            }
            pending = again;
        }
    }
    Ok(packages
        .iter()
        .map(|q| out[&cache_key(q)].clone())
        .collect())
}

fn string_field(v: &Value, key: &str) -> bool {
    get(v, key).is_none_or(|x| x.as_str().is_some())
}

/// The fields of the OSV record skim reads, each of the type the schema requires when present.
fn valid_vuln(v: &Value) -> bool {
    if get_str(v, "id").is_none()
        || !["summary", "details", "modified"]
            .iter()
            .all(|k| string_field(v, k))
    {
        return false;
    }
    let strings = |x: &Value| {
        x.as_array()
            .is_some_and(|a| a.iter().all(|s| s.as_str().is_some()))
    };
    if get(v, "aliases").is_some_and(|a| !strings(a))
        || get(v, "database_specific").is_some_and(|d| d.as_object().is_none())
    {
        return false;
    }
    if let Some(sev) = get(v, "severity")
        && !sev.as_array().is_some_and(|a| {
            a.iter()
                .all(|s| get_str(s, "type").is_some() && get_str(s, "score").is_some())
        })
    {
        return false;
    }
    let Some(affected) = get(v, "affected") else {
        return true;
    };
    affected.as_array().is_some_and(|a| {
        a.iter().all(|x| {
            x.as_object().is_some()
                && get(x, "package").is_none_or(|p| {
                    p.as_object().is_some()
                        && string_field(p, "ecosystem")
                        && string_field(p, "name")
                })
                && get(x, "versions").is_none_or(strings)
                && get(x, "ranges").is_none_or(|r| {
                    r.as_array().is_some_and(|r| {
                        r.iter().all(|r| {
                            get_str(r, "type").is_some()
                                && get(r, "events").and_then(Value::as_array).is_some_and(|e| {
                                    e.iter().all(|e| {
                                        e.as_object().is_some_and(|o| {
                                            o.iter().all(|(_, v)| v.as_str().is_some())
                                        })
                                    })
                                })
                        })
                    })
                })
        })
    })
}

/// Full records for the ids: cached unless refresh, else GET /v1/vulns/<id>.
pub fn fetch_vulns(
    base: &str,
    cache: &OsvCache,
    ids: &[String],
    refresh: bool,
    stats: &mut OsvStats,
) -> Result<HashMap<String, CachedVuln>, String> {
    let base = validate_base_url(base)?;
    let mut out = HashMap::new();
    let unique: BTreeSet<&String> = ids.iter().collect();
    let mut sorted: Vec<&String> = unique.into_iter().collect();
    sorted.sort_by(|a, b| js::cmp_utf16(a, b));
    for id in sorted {
        if let Some(hit) = if refresh { None } else { cache.vuln(id) } {
            out.insert(id.clone(), hit);
            continue;
        }
        stats.vuln_requests += 1;
        let record = request(
            "GET",
            &format!("{base}/v1/vulns/{}", encode_uri_component(id)),
            None,
        )?;
        if !valid_vuln(&record) {
            return Err(format!("unexpected OSV record for {id} from {base}"));
        }
        if let Some(other) = get_str(&record, "id").filter(|other| other != id) {
            return Err(format!(
                "OSV server {base} answered {id} with the record {other}"
            ));
        }
        let v = CachedVuln {
            vuln: record,
            fetched_at: now_iso(),
        };
        cache.put_vuln(&v)?;
        out.insert(id.clone(), v);
    }
    Ok(out)
}

/// encodeURIComponent.
fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------- severity

/// CVSS v3.x base score of a vector, or None when it is not a complete v3 vector.
pub fn cvss3_score(vector: &str) -> Option<f64> {
    if !skim_core::re!(r"^CVSS:3\.[01]/").test(vector) {
        return None;
    }
    let m: HashMap<&str, &str> = vector
        .split('/')
        .skip(1)
        .filter_map(|p| p.split_once(':'))
        .collect();
    let pick = |k: &str, table: &[(&str, f64)]| -> Option<f64> {
        let v = m.get(k)?;
        table.iter().find(|(n, _)| n == v).map(|(_, x)| *x)
    };
    let scope = m.get("S").copied();
    let changed = scope == Some("C");
    if scope != Some("U") && !changed {
        return None;
    }
    let pr = pick(
        "PR",
        &[
            ("N", 0.85),
            ("L", if changed { 0.68 } else { 0.62 }),
            ("H", if changed { 0.5 } else { 0.27 }),
        ],
    )?;
    let av = pick("AV", &[("N", 0.85), ("A", 0.62), ("L", 0.55), ("P", 0.2)])?;
    let ac = pick("AC", &[("L", 0.77), ("H", 0.44)])?;
    let ui = pick("UI", &[("N", 0.85), ("R", 0.62)])?;
    let cia = [("H", 0.56), ("L", 0.22), ("N", 0.0)];
    let (c, i, a) = (pick("C", &cia)?, pick("I", &cia)?, pick("A", &cia)?);
    let iss = 1.0 - (1.0 - c) * (1.0 - i) * (1.0 - a);
    let impact = if changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powi(15)
    } else {
        6.42 * iss
    };
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploit = 8.22 * av * ac * pr * ui;
    let raw = (if changed {
        1.08 * (impact + exploit)
    } else {
        impact + exploit
    })
    .min(10.0);
    Some((js::math_round(raw * 100000.0) / 10000.0).ceil() / 10.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Critical,
    High,
    Moderate,
    Low,
    Unknown,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Critical => "critical",
            Level::High => "high",
            Level::Moderate => "moderate",
            Level::Low => "low",
            Level::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VulnSeverity {
    pub level: Level,
    pub source: String,
}

/// Severity from database_specific.severity (GitHub, PyPA), else the CVSS v3 vector.
pub fn severity_of(v: &Value) -> VulnSeverity {
    if let Some(db) = get(v, "database_specific").and_then(|d| get_str(d, "severity")) {
        let source = format!("database_specific.severity {db}");
        match js::to_lower(db).as_str() {
            "critical" => {
                return VulnSeverity {
                    level: Level::Critical,
                    source,
                };
            }
            "high" => {
                return VulnSeverity {
                    level: Level::High,
                    source,
                };
            }
            "low" => {
                return VulnSeverity {
                    level: Level::Low,
                    source,
                };
            }
            "moderate" | "medium" => {
                return VulnSeverity {
                    level: Level::Moderate,
                    source,
                };
            }
            _ => {}
        }
    }
    for s in get_arr(v, "severity") {
        let (Some(ty), Some(vector)) = (get_str(s, "type"), get_str(s, "score")) else {
            continue;
        };
        let score = if ty.starts_with("CVSS_V3") {
            cvss3_score(vector)
        } else {
            None
        };
        let Some(score) = score else { continue };
        let level = if score >= 9.0 {
            Level::Critical
        } else if score >= 7.0 {
            Level::High
        } else if score >= 4.0 {
            Level::Moderate
        } else {
            Level::Low
        };
        return VulnSeverity {
            level,
            source: format!("CVSS {score:.1}"),
        };
    }
    VulnSeverity {
        level: Level::Unknown,
        source: "no severity in the OSV record".into(),
    }
}

/// Versions that fix the vulnerability for this package, from the affected ranges.
pub fn fixed_versions(v: &Value, q: &PackageQuery) -> Vec<String> {
    let same = |a: Option<&str>, b: &str| js::to_lower(a.unwrap_or("")) == js::to_lower(b);
    let mut out: BTreeSet<String> = BTreeSet::new();
    for a in get_arr(v, "affected") {
        let pkg = get(a, "package");
        if !same(
            pkg.and_then(|p| get_str(p, "ecosystem")),
            q.ecosystem.osv_name(),
        ) || !same(pkg.and_then(|p| get_str(p, "name")), &q.name)
        {
            continue;
        }
        for r in get_arr(a, "ranges") {
            for e in get_arr(r, "events") {
                if let Some(f) = get_str(e, "fixed").filter(|f| !f.is_empty()) {
                    out.insert(f.to_string());
                }
            }
        }
    }
    let mut v: Vec<String> = out.into_iter().collect();
    js::sort_strings(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testserver::serve;
    use crate::tmpdir::TmpDir;

    fn q(name: &str, version: &str) -> PackageQuery {
        PackageQuery {
            ecosystem: Ecosystem::Npm,
            name: name.into(),
            version: version.into(),
        }
    }

    #[test]
    fn cvss_scores_match_the_spec_examples() {
        assert_eq!(
            cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
            Some(9.8)
        );
        assert_eq!(
            cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N"),
            Some(6.1)
        );
        assert_eq!(
            cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N"),
            Some(0.0)
        );
        assert_eq!(cvss3_score("CVSS:3.1/AV:N/AC:L"), None);
        assert_eq!(cvss3_score("AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"), None);
    }

    #[test]
    fn severity_prefers_the_database_label_then_cvss() {
        let v = js::parse_json(r#"{"id":"X","database_specific":{"severity":"MODERATE"},"severity":[{"type":"CVSS_V3","score":"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"}]}"#).unwrap();
        assert_eq!(
            severity_of(&v),
            VulnSeverity {
                level: Level::Moderate,
                source: "database_specific.severity MODERATE".into()
            }
        );
        let v = js::parse_json(r#"{"id":"X","severity":[{"type":"CVSS_V3","score":"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"}]}"#).unwrap();
        assert_eq!(
            severity_of(&v),
            VulnSeverity {
                level: Level::Critical,
                source: "CVSS 9.8".into()
            }
        );
        assert_eq!(
            severity_of(&js::parse_json(r#"{"id":"X"}"#).unwrap()).level,
            Level::Unknown
        );
    }

    #[test]
    fn fixed_versions_are_per_package_and_sorted() {
        let v = js::parse_json(r#"{"id":"X","affected":[{"package":{"ecosystem":"npm","name":"A"},"ranges":[{"type":"SEMVER","events":[{"introduced":"0"},{"fixed":"2.0.0"},{"fixed":"1.5.0"}]}]},{"package":{"ecosystem":"npm","name":"b"},"ranges":[{"type":"SEMVER","events":[{"fixed":"9.9.9"}]}]}]}"#).unwrap();
        assert_eq!(fixed_versions(&v, &q("a", "1.0.0")), ["1.5.0", "2.0.0"]);
    }

    #[test]
    fn batches_follow_pages_cache_results_and_refresh_asks_again() {
        let mock = serve(|method, path, body| match (method, path) {
            ("POST", "/v1/querybatch") => {
                let b = js::parse_json(body).unwrap();
                let queries = get_arr(&b, "queries");
                let rows: Vec<String> = queries
                    .iter()
                    .map(|q| {
                        let name = get_str(get(q, "package").unwrap(), "name").unwrap();
                        match (name, get_str(q, "page_token")) {
                            ("vulnerable", None) => {
                                r#"{"vulns":[{"id":"GHSA-b"}],"next_page_token":"t2"}"#.to_string()
                            }
                            ("vulnerable", Some(_)) => {
                                r#"{"vulns":[{"id":"GHSA-a"},{"id":"GHSA-b"}]}"#.to_string()
                            }
                            _ => "{}".to_string(),
                        }
                    })
                    .collect();
                (200, format!(r#"{{"results":[{}]}}"#, rows.join(",")))
            }
            ("GET", p) if p.starts_with("/v1/vulns/GHSA-") => (
                200,
                format!(r#"{{"id":"{}","summary":"s"}}"#, &p["/v1/vulns/".len()..]),
            ),
            _ => (404, "no".into()),
        });
        let base = mock.url.clone();
        let dir = TmpDir::new("osv-batch");
        let root = dir.str().to_string();
        let cache = OsvCache::new(&root);
        let pkgs = [
            q("vulnerable", "1.0.0"),
            q("clean", "2.0.0"),
            q("vulnerable", "1.0.0"),
        ];
        let mut stats = OsvStats::default();
        let res = query_packages(&base, &cache, &pkgs, false, &mut stats).unwrap();
        assert_eq!(
            res.iter().map(|r| r.ids.clone()).collect::<Vec<_>>(),
            [
                vec!["GHSA-a".to_string(), "GHSA-b".to_string()],
                vec![],
                vec!["GHSA-a".to_string(), "GHSA-b".to_string()]
            ]
        );
        assert_eq!(stats.batch_requests, 2);
        let ids: Vec<String> = res.iter().flat_map(|r| r.ids.clone()).collect();
        let vulns = fetch_vulns(&base, &cache, &ids, false, &mut stats).unwrap();
        assert_eq!((vulns.len(), stats.vuln_requests), (2, 2));
        // a second run is served from the cache without requests
        let mut again = OsvStats::default();
        query_packages(&base, &cache, &pkgs, false, &mut again).unwrap();
        fetch_vulns(&base, &cache, &ids, false, &mut again).unwrap();
        assert_eq!(again, OsvStats::default());
        // refresh asks again
        let mut refreshed = OsvStats::default();
        query_packages(&base, &cache, &pkgs, true, &mut refreshed).unwrap();
        assert_eq!(refreshed.batch_requests, 2);
        // an unknown vulnerability is an HTTP error that names the status without echoing body
        let err =
            fetch_vulns(&base, &cache, &["CVE-0".to_string()], false, &mut again).unwrap_err();
        assert!(
            err.contains("failed with HTTP 404 (2 byte body not shown)"),
            "{err}"
        );
        assert!(!err.contains(": no"), "{err}");
    }

    #[test]
    fn base_url_policy_and_error_body_redaction() {
        assert_eq!(
            validate_base_url("https://api.osv.dev/").unwrap(),
            "https://api.osv.dev"
        );
        assert_eq!(
            validate_base_url("http://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            validate_base_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert!(validate_base_url("http://osv.example.com").is_err());
        assert!(validate_base_url("https://user:pass@api.osv.dev").is_err());
        assert!(validate_base_url("https://api.osv.dev?q=1").is_err());
        assert!(validate_base_url("https://api.osv.dev#frag").is_err());
        assert!(validate_base_url("file:///etc/passwd").is_err());

        let mock = serve(|_method, path, _body| match path {
            "/v1/vulns/ERR-1" => (500, "SECRET_HTML_CANARY".into()),
            "/v1/vulns/BAD-1" => (200, "<html>NOT_JSON_CANARY</html>".into()),
            _ => (404, "not found".into()),
        });
        let dir = TmpDir::new("osv-err");
        let cache = OsvCache::new(dir.str());
        let mut stats = OsvStats::default();

        let err500 =
            fetch_vulns(&mock.url, &cache, &["ERR-1".to_string()], false, &mut stats).unwrap_err();
        assert!(err500.contains("HTTP 500"), "{err500}");
        assert!(!err500.contains("SECRET_HTML_CANARY"), "{err500}");

        let err_json =
            fetch_vulns(&mock.url, &cache, &["BAD-1".to_string()], false, &mut stats).unwrap_err();
        assert!(err_json.contains("is not JSON"), "{err_json}");
        assert!(!err_json.contains("NOT_JSON_CANARY"), "{err_json}");

        let rejected = query_packages(
            "http://osv.example.com",
            &cache,
            &[q("pkg", "1.0.0")],
            false,
            &mut stats,
        )
        .unwrap_err();
        assert!(rejected.contains("SKIM_OSV_URL"), "{rejected}");
    }

    #[test]
    fn paging_that_does_not_end_is_an_error_and_nothing_is_cached() {
        for (repeat, want) in [
            (true, "repeated a page token"),
            (false, "more than 100 pages"),
        ] {
            let calls = std::sync::atomic::AtomicUsize::new(0);
            // ends after 300 pages, so a client without a bound returns instead of hanging the test
            let mock = serve(move |_, _, _| {
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let row = match n {
                    300.. => "{}".to_string(),
                    _ if repeat => r#"{"vulns":[{"id":"A"}],"next_page_token":"t"}"#.to_string(),
                    _ => format!(r#"{{"next_page_token":"t{n}"}}"#),
                };
                (200, format!(r#"{{"results":[{row}]}}"#))
            });
            let dir = TmpDir::new("osv-pages");
            let cache = OsvCache::new(dir.str());
            let p = q("pkg", "1.0.0");
            let err = query_packages(
                &mock.url,
                &cache,
                std::slice::from_ref(&p),
                false,
                &mut OsvStats::default(),
            )
            .unwrap_err();
            assert!(err.contains(want) && err.contains("pkg@1.0.0"), "{err}");
            assert_eq!(cache.query(&p), None);
        }
    }

    #[test]
    fn a_record_with_another_id_is_refused_from_the_server_and_the_cache() {
        let mock = serve(|_, _, _| (200, r#"{"id":"GHSA-other"}"#.into()));
        let dir = TmpDir::new("osv-id");
        let cache = OsvCache::new(dir.str());
        let ids = ["GHSA-asked".to_string()];
        let err =
            fetch_vulns(&mock.url, &cache, &ids, false, &mut OsvStats::default()).unwrap_err();
        assert!(
            err.contains("GHSA-asked") && err.contains("GHSA-other"),
            "{err}"
        );
        // "A/1" and "A_1" share a cache file name
        cache
            .put_vuln(&CachedVuln {
                vuln: js::parse_json(r#"{"id":"A/1"}"#).unwrap(),
                fetched_at: "t".into(),
            })
            .unwrap();
        assert!(cache.vuln("A/1").is_some());
        assert_eq!(cache.vuln("A_1"), None);
    }
}
