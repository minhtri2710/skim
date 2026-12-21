//! Outbound HTTP targets and route path templates (src/link/urls.ts).

use std::sync::LazyLock;

use skim_core::jsre::JsRegex;

/// An outbound HTTP target: host None when it is not a literal (any service may serve it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpTarget {
    pub host: Option<String>,
    /// Normalized path template.
    pub path: String,
}

static PARAM_SEGMENT: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"\$\{|\{|<|^:\w", "").unwrap());
static QUERY: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("[?#]", "").unwrap());
static UNSAFE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("[\\s\"'`]", "").unwrap());
static ABS: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)(.*)$", "i").unwrap());
static HOST_PARAM: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[${}<>]", "").unwrap());
static LEAD: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(\$\{[^}]*\}|\{[^}]*\})(\/.*)$", "").unwrap());

/// path.split(/[?#]/)[0]
fn before_query(path: &str) -> String {
    match QUERY.exec(path) {
        Some(m) => skim_core::js::slice_utf16(path, 0, m.start()),
        None => path.to_string(),
    }
}

/// "/payments/:id/" and "/payments/{payment_id}" both become "/payments/{}"; query and fragment are dropped.
pub fn normalize_path(path: &str) -> String {
    let head = before_query(path);
    let segs: Vec<&str> = head
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| if PARAM_SEGMENT.test(s) { "{}" } else { s })
        .collect();
    format!("/{}", segs.join("/"))
}

fn target(path: &str, host: Option<String>) -> Option<HttpTarget> {
    let p = before_query(path);
    let p = if p.is_empty() { "/".to_string() } else { p };
    if UNSAFE.test(&p) {
        None
    } else {
        Some(HttpTarget {
            host,
            path: normalize_path(&p),
        })
    }
}

/// Host and path of an http-out target as skim records it; None when the URL is not static enough to tell.
pub fn parse_http_target(text: &str) -> Option<HttpTarget> {
    let t = skim_core::js::trim(text);
    if let Some(m) = ABS.exec(t) {
        let host = m.get(1).unwrap();
        let rest = m.get(2).unwrap();
        let rest = if rest.is_empty() {
            "/".to_string()
        } else {
            rest
        };
        let host = if HOST_PARAM.test(&host) || host.is_empty() {
            None
        } else {
            Some(skim_core::js::to_lower(&host))
        };
        return target(&rest, host);
    }
    if let Some(m) = LEAD.exec(t) {
        return target(&m.get(2).unwrap(), None);
    }
    if t.starts_with('/') {
        target(t, None)
    } else {
        None
    }
}

/// How specifically a route template matches a call path: the number of literal segments, or -1.
pub fn match_path(route: &str, call: &str) -> i64 {
    let r: Vec<&str> = route.split('/').collect();
    let c: Vec<&str> = call.split('/').collect();
    if r.len() != c.len() {
        return -1;
    }
    let mut literal = 0;
    for (a, b) in r.iter().zip(&c) {
        if *a == "{}" {
            continue;
        }
        if a != b {
            return -1;
        }
        if !a.is_empty() {
            literal += 1;
        }
    }
    literal
}
