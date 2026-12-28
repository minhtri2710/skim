//! Secret scanner (src/scan/secrets.ts): provider formats, generic credential assignments and committed env files.

use super::{ScanHit, basename, entropy, redact};
use skim_core::js::{self, Object, Value};
use skim_core::jsre::{Captures, JsRegex};

struct SecretPattern {
    id: &'static str,
    name: &'static str,
    re: &'static JsRegex,
    /// A match contains one of these literals, so a line without any cannot match (exact prefilter).
    needles: &'static [&'static str],
    /// Capture group holding the secret; 0 for the whole match.
    group: usize,
    confidence: f64,
}

fn patterns() -> [SecretPattern; 9] {
    [
        SecretPattern {
            id: "aws-access-key",
            name: "AWS access key id",
            needles: &["AKIA", "ASIA", "ABIA", "ACCA"],
            re: skim_core::re!(r"\b((?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16})\b"),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "github-token",
            name: "GitHub token",
            needles: &["gh", "github_pat_"],
            re: skim_core::re!(r"\b(gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{82})\b"),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "gitlab-token",
            name: "GitLab token",
            needles: &["glpat-"],
            re: skim_core::re!(r"\b(glpat-[A-Za-z0-9_-]{20})\b"),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "slack-token",
            name: "Slack token or webhook",
            needles: &["xox", "hooks.slack.com"],
            re: skim_core::re!(
                r"\b(xox[abprs]-[A-Za-z0-9-]{10,}|https:\/\/hooks\.slack\.com\/services\/T[A-Z0-9]+\/B[A-Z0-9]+\/[A-Za-z0-9]{16,})"
            ),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "stripe-key",
            name: "Stripe secret key",
            needles: &["sk_", "rk_"],
            re: skim_core::re!(r"\b((?:sk|rk)_(?:live|test)_[0-9a-zA-Z]{24,})\b"),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "openai-key",
            name: "OpenAI API key",
            needles: &["T3BlbkFJ"],
            re: skim_core::re!(
                r"\b(sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}T3BlbkFJ[A-Za-z0-9_-]{20,})\b"
            ),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "google-api-key",
            name: "Google API key",
            needles: &["AIza"],
            re: skim_core::re!(r"\b(AIza[0-9A-Za-z_-]{35})(?![0-9A-Za-z_-])"),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "private-key",
            name: "private key block",
            needles: &["-----BEGIN"],
            re: skim_core::re!(
                r"(-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY(?: BLOCK)?-----)"
            ),
            group: 1,
            confidence: 1.0,
        },
        SecretPattern {
            id: "jwt",
            name: "JSON Web Token",
            needles: &["eyJ"],
            re: skim_core::re!(
                r"\b(eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})"
            ),
            group: 1,
            confidence: 0.9,
        },
    ]
}

const SECRET_KEY: &str = r"[\w.-]*(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|client[_-]?secret|auth)[\w.-]*";

/// key = "value" or key: 'value' in code and config.
fn generic_quoted() -> &'static JsRegex {
    static R: std::sync::LazyLock<JsRegex> = std::sync::LazyLock::new(|| {
        JsRegex::new(
            &format!(r#"["']?({SECRET_KEY})["']?\s*(?::=|=>|[:=])\s*(["'`])([^"'`\s]{{16,}})\2"#),
            "gi",
        )
        .unwrap()
    });
    &R
}

/// KEY=value in env, properties and ini files, where values are unquoted.
fn generic_bare() -> &'static JsRegex {
    static R: std::sync::LazyLock<JsRegex> = std::sync::LazyLock::new(|| {
        JsRegex::new(
            &format!(r#"^\s*(?:export\s+)?({SECRET_KEY})\s*[:=]\s*["']?([^"'\s#]{{16,}})"#),
            "gi",
        )
        .unwrap()
    });
    &R
}

/// Every match of SECRET_KEY holds one of these words (ASCII, any case). Only decided for ASCII lines: the `i` flag
/// may fold some non-ASCII letters, so other lines always run the regexes.
fn may_hold_credential_key(line: &str) -> bool {
    const WORDS: [&str; 8] = [
        "passw", "pwd", "secret", "token", "api", "access", "private", "auth",
    ];
    let lower = line.to_ascii_lowercase();
    WORDS.iter().any(|w| lower.contains(w))
}

/// A value of generic_quoted stands whole between two quotes: 16 characters or more, no white space. Decided for ASCII
/// lines only, like may_hold_credential_key.
fn may_quote_value(line: &str) -> bool {
    line.split(['"', '\'', '`'])
        .skip(1)
        .any(|p| p.len() >= 16 && !p.contains(|c: char| c.is_ascii_whitespace() || c == '\u{b}'))
}

const MIN_ENTROPY: f64 = 3.5;

/// "/oauth2/v2/token", "//orders/api/items?limit=20", "orders:8080/api/items": a path from the root or after a host with
/// a port, in which every part is a word (also camelCase, each capital before two small letters) with at most 2 digits
/// after it, or a number of at most 4. A key of random characters has other parts.
fn is_url_path(value: &str) -> bool {
    let rooted = value.starts_with('/')
        || value.split_once('/').is_some_and(|(host, _)| {
            host.split_once(':').is_some_and(|(name, port)| {
                !name.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
            })
        });
    let word = |part: &str| {
        let letters = part.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = part.len() - letters.len();
        let b = letters.as_bytes();
        let lower = |i: usize| b.get(i).is_some_and(u8::is_ascii_lowercase);
        digits <= if b.is_empty() { 4 } else { 2 }
            && b.iter().all(u8::is_ascii_alphabetic)
            && (0..b.len()).all(|i| lower(i) || lower(i + 1) && lower(i + 2))
    };
    rooted
        && value
            .split(['/', '?', '&', '=', '.', '-', '_', ':'])
            .all(word)
}

/// Values a credential-named key holds that are not credentials: endpoints, addresses, file paths and identifier words.
fn not_a_credential(value: &str) -> bool {
    skim_core::re!(r"[()[\]{}\\|<>;,\s]|^\$|^%\(").test(value)
        || skim_core::re!(r"^[a-z][a-z0-9+.-]*:\/\/(?![^/@\s]*:[^/@\s]*@)", "i").test(value)
        || is_url_path(value)
        || skim_core::re!(r"^[^@\s]+@[\w-]+(\.[\w-]+)+$").test(value)
        || skim_core::re!(
            r"^(?:\.{1,2}\/)?(?:[\w@.-]+\/)+[\w@-][\w@.-]*\.[A-Za-z][A-Za-z0-9]{0,5}$"
        )
        .test(value)
        || skim_core::re!(r"^(?:[A-Za-z]+(?:[_.-][A-Za-z]+)+|[A-Z]?[a-z]+(?:[A-Z][a-z]*)+)$")
            .test(value)
}

/// Whether a value is unlike any word, path or address, so that it is known wherever it stands.
pub fn distinct(value: &str) -> bool {
    js::utf16_len(value) >= 16 && entropy(value) >= MIN_ENTROPY && !not_a_credential(value)
}

/// The byte range of every value of an env file, with its quotes: also of a commented-out one, and each further line of
/// a value over several lines.
pub fn env_values(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut open: Option<char> = None;
    let mut start = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim();
        let at = start + (raw.len() - raw.trim_start().len());
        start += raw.len();
        if line.is_empty() {
            continue;
        }
        if let Some(q) = open {
            out.push(at..at + line.len());
            if line.contains(q) {
                open = None;
            }
            continue;
        }
        let re = if line.starts_with('#') {
            skim_core::re!(r"^#[#\s]*(?:export\s+)?[\w.-]+\s*=\s*")
        } else {
            skim_core::re!(r"^(?:export\s+)?[\w.-]+\s*[=:]\s*")
        };
        let key = re.exec(line).map(|m| m.get(0).unwrap_or_default().len());
        let from = match key {
            Some(n) => n,
            None if line.starts_with('#') => continue,
            None => 0,
        };
        let value = &line[from..];
        if value.is_empty() {
            continue;
        }
        out.push(at + from..at + line.len());
        open = value.chars().next().filter(|q| {
            matches!(q, '"' | '\'') && !line.starts_with('#') && !value[1..].contains(*q)
        });
    }
    out
}

pub fn is_env_file(file: &str) -> bool {
    let name = basename(file);
    skim_core::re!(r"^\.env(\..+)?$").test(name)
        && !skim_core::re!(r"\.(example|sample|template|dist|defaults)$").test(name)
}

pub struct SecretOptions<'a> {
    pub severity: String,
    pub allow: &'a [JsRegex],
}

/// Every match of a global regex (String.prototype.matchAll).
pub fn match_all(re: &JsRegex, text: &str) -> Vec<Captures> {
    let len = js::utf16_len(text);
    let mut out = Vec::new();
    let mut at = 0;
    while at <= len {
        let Some(m) = re.exec_at(text, at) else { break };
        at = if m.end() == m.start() {
            m.end() + 1
        } else {
            m.end()
        };
        out.push(m);
    }
    out
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn index_of(hay: &[u16], needle: &[u16], last: bool) -> usize {
    if needle.is_empty() {
        return if last { hay.len() } else { 0 };
    }
    let mut it = (0..=hay.len().saturating_sub(needle.len()))
        .filter(|i| hay[*i..*i + needle.len()] == *needle);
    if last {
        it.next_back().unwrap_or(0)
    } else {
        it.next().unwrap_or(0)
    }
}

/// Number(x.toFixed(2)) for a non-negative x.
fn to_fixed2(x: f64) -> f64 {
    let eighths = x * 8.0;
    if eighths.fract() == 0.0 && (eighths as i64) % 2 == 1 {
        return (x * 100.0).ceil() / 100.0;
    }
    format!("{x:.2}").parse().unwrap()
}

fn hit(
    file: &str,
    line: i64,
    col: i64,
    id: &str,
    name: &str,
    value: &str,
    opts: &SecretOptions,
    confidence: f64,
    extra: Vec<(&str, Value)>,
) -> ScanHit {
    let shown = redact(value);
    let mut evidence = Object::new();
    evidence.insert("kind".into(), Value::str(name));
    evidence.insert("redacted".into(), Value::str(shown.clone()));
    evidence.insert("length".into(), Value::Number(js::utf16_len(value) as f64));
    for (k, v) in extra {
        evidence.insert(k.into(), v);
    }
    ScanHit {
        rule_id: format!("secrets:{id}"),
        severity: opts.severity.clone(),
        file: file.to_string(),
        line,
        col,
        message: format!(
            "{name} {shown} in {file}:{line}; rotate it and load it from the environment or a secret store"
        ),
        evidence,
        confidence,
        detail: None,
    }
}

/// Secret findings in one text file; values matching an allow regex (known test values) are skipped.
pub fn scan_secrets(file: &str, text: &str, opts: &SecretOptions) -> Vec<ScanHit> {
    let mut out = Vec::new();
    let env_like =
        skim_core::re!(r"^\.env(\..+)?$|\.(properties|ini|cfg|conf)$").test(basename(file));
    let allowed = |v: &str| opts.allow.iter().any(|re| re.test(v));
    let pats = patterns();
    let mut rest = Some(text);
    let mut i = 0;
    while let Some(at) = rest {
        let (line_text, more) = match at.split_once('\n') {
            Some((l, more)) => (l.strip_suffix('\r').unwrap_or(l), Some(more)),
            None => (at, None),
        };
        rest = more;
        i += 1;
        let line = i;
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for p in &pats {
            if !p.needles.iter().any(|n| line_text.contains(n)) {
                continue;
            }
            for m in match_all(p.re, line_text) {
                let value = m.get(p.group).unwrap_or_default();
                let whole = units(&m.get(0).unwrap_or_default());
                let start = m.start() + index_of(&whole, &units(&value), false);
                if allowed(&value) {
                    continue;
                }
                taken.push((start, start + js::utf16_len(&value)));
                out.push(hit(
                    file,
                    line,
                    start as i64 + 1,
                    p.id,
                    p.name,
                    &value,
                    opts,
                    p.confidence,
                    vec![],
                ));
            }
        }
        if line_text.is_ascii()
            && (!may_hold_credential_key(line_text) || !env_like && !may_quote_value(line_text))
        {
            continue;
        }
        let quoted = generic_quoted();
        let generic: Vec<&JsRegex> = if env_like {
            vec![quoted, generic_bare()]
        } else {
            vec![quoted]
        };
        for re in generic {
            let is_quoted = std::ptr::eq(re, quoted);
            for m in match_all(re, line_text) {
                let value = m.get(if is_quoted { 3 } else { 2 }).unwrap_or_default();
                let whole = units(&m.get(0).unwrap_or_default());
                let start = m.start() + index_of(&whole, &units(&value), true);
                let len = js::utf16_len(&value);
                if taken.iter().any(|(a, b)| start < *b && *a < start + len) {
                    continue;
                }
                if allowed(&value) || entropy(&value) < MIN_ENTROPY || not_a_credential(&value) {
                    continue;
                }
                taken.push((start, start + len));
                let key = m.get(1).unwrap_or_default();
                let extra = vec![
                    ("key", Value::str(key.clone())),
                    ("entropy", Value::Number(to_fixed2(entropy(&value)))),
                ];
                out.push(hit(
                    file,
                    line,
                    start as i64 + 1,
                    "generic",
                    &format!("hard-coded credential in {key}"),
                    &value,
                    opts,
                    0.7,
                    extra,
                ));
            }
        }
    }
    out
}

/// A committed env file is a secret leak even when its values are not recognized.
pub fn env_file_hit(file: &str, severity: &str) -> ScanHit {
    let mut evidence = Object::new();
    evidence.insert("kind".into(), Value::str("env file committed to git"));
    ScanHit {
        rule_id: "secrets:env-file".into(),
        severity: severity.to_string(),
        file: file.to_string(),
        line: 1,
        col: 1,
        message: format!(
            "{file} is committed to git; env files hold credentials and belong in .gitignore (commit a .env.example instead)"
        ),
        evidence,
        confidence: 1.0,
        detail: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter may only pass over a line the expression cannot match.
    #[test]
    fn a_line_without_a_long_quoted_value_is_passed_over_and_no_other() {
        let (a, b) = ("Zq7Kx2mWp9Tn4Rv8", "Zq7Kx2mWp9Tn4Rv");
        for q in ['"', '\'', '`'] {
            for (value, held) in [(a, true), (b, false), ("Zq7Kx2mW p9Tn4Rv8", false)] {
                for line in [
                    format!("apiToken = {q}{value}{q}"),
                    format!("\"apiToken\": {q}{value}{q},"),
                    format!("f({q}x{q}, token={q}{value}{q})"),
                ] {
                    assert_eq!(may_quote_value(&line), held, "{line}");
                    assert_eq!(
                        !match_all(generic_quoted(), &line).is_empty(),
                        held,
                        "{line}"
                    );
                }
            }
        }
        assert!(!may_quote_value(
            "const accessTokenProvider = createProvider(options);"
        ));
    }

    #[test]
    fn lines_end_at_a_line_feed_with_or_without_a_carriage_return() {
        let opts = SecretOptions {
            severity: "error".into(),
            allow: &[],
        };
        let text = "a\r\n\napiToken = \"Zq7Kx2mWp9Tn4Rv8Lb3c\"\r\nb";
        let found = scan_secrets("a.ts", text, &opts);
        assert_eq!(
            found.iter().map(|h| (h.line, h.col)).collect::<Vec<_>>(),
            [(3, 13)]
        );
    }

    #[test]
    fn an_endpoint_under_a_credential_key_is_no_credential() {
        for v in [
            "/api/orders/latest-items/v2",
            "/oauth2/v2.0/token/refresh",
            "/api/orders/7?limit=20&sort=created",
            "//orders:8080/api/orderItems/list",
            "orders:8080/api/orders/list",
        ] {
            assert!(not_a_credential(v), "{v}");
        }
        for v in [
            "/Zq7Kx2mWp9Tn4Rv8Lb3c",
            "/api/x?key=Zq7Kx2mWp9Tn4Rv8Lb3c",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "user:pa55/w0rd/Kx2m",
        ] {
            assert!(!not_a_credential(v), "{v}");
        }
        // keys of random base64: next to none is read as a path
        const B: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut seed = 11u64;
        let paths = (0..1_000_000)
            .filter(|_| {
                let key: String = (0..20)
                    .map(|_| {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        B[(seed >> 58) as usize] as char
                    })
                    .collect();
                is_url_path(&key)
            })
            .count();
        assert!(paths < 5, "{paths}");
    }
}
