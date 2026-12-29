//! Secret scanner (src/scan/secrets.ts): provider formats, generic credential assignments and committed env files.

use super::{ScanHit, basename, entropy, redact};
use percent_encoding::percent_decode_str;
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
            needles: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"],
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
            needles: &["sk_live_", "sk_test_", "rk_live_", "rk_test_"],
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

/// Every match of SECRET_KEY holds one of these words (ASCII, any case). Only decided for lines that are plain.
fn may_be_credential_key(text: &str) -> bool {
    const WORDS: [&str; 8] = [
        "passw", "pwd", "secret", "token", "api", "access", "private", "auth",
    ];
    let lower = text.to_ascii_lowercase();
    WORDS.iter().any(|w| lower.contains(w))
}

/// Whether every character that is not ASCII is one the generic expressions only take as a part of a value: no white
/// space, and none the `i` flag may fold to an ASCII letter. The rest run the expressions.
fn plain(line: &str) -> bool {
    line.is_ascii()
        || line
            .chars()
            .all(|c| c.is_ascii() || !(blank(c) || folds_to_ascii(c)))
}

fn blank(c: char) -> bool {
    js::is_js_whitespace(c) || c.is_whitespace()
}

/// Whether an ASCII letter is in the lower or upper case of a character that is none; a list, as asking Unicode for
/// every letter of a text takes longer than all other tests of a line.
fn folds_to_ascii(c: char) -> bool {
    matches!(c, '\u{df}' | '\u{130}' | '\u{131}' | '\u{149}' | '\u{17f}' | '\u{1f0}' | '\u{212a}' | '\u{1df95}'
        | '\u{1e96}'..='\u{1e9e}' | '\u{fb00}'..='\u{fb06}')
}

/// Whether generic_quoted can match: a value of 16 characters or more without white space stands between two equal
/// quotes, and directly before it an operator and a credential key. Decided for plain lines only, in one pass: the
/// expression itself tries every start of a long line.
fn may_assign_value(line: &str) -> bool {
    let b = line.as_bytes();
    let quote = |c: u8| matches!(c, b'"' | b'\'' | b'`');
    let blank = |c: u8| c.is_ascii_whitespace() || c == 0xb;
    let mut open: Option<usize> = None;
    for (i, &c) in b.iter().enumerate() {
        if blank(c) {
            open = None;
        } else if quote(c) {
            if let Some(from) = open
                && b[from] == c
                && i - from > 16
            {
                let before =
                    line[..from].trim_end_matches(|c: char| c.is_ascii() && blank(c as u8));
                let key = before.trim_end_matches([':', '=', '>']);
                if key.len() < before.len() {
                    let key = key.trim_end_matches(|c: char| c.is_ascii() && blank(c as u8));
                    let key = key.strip_suffix(['"', '\'']).unwrap_or(key);
                    let start = key
                        .char_indices()
                        .rfind(|(_, c)| !(c.is_ascii_alphanumeric() || "_.-".contains(*c)))
                        .map_or(0, |(i, c)| i + c.len_utf8());
                    if may_be_credential_key(&key[start..]) {
                        return true;
                    }
                }
            }
            open = Some(i);
        }
    }
    false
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

/// A part of an env file that is not shown.
#[derive(Debug, PartialEq)]
pub struct EnvPart {
    /// Its bytes: a value with its quotes, a comment without its #.
    pub at: std::ops::Range<usize>,
    /// Whether it is the comment after a value and not the value.
    pub comment: bool,
}

/// Every value of an env file, also of a commented-out line, and each further line of a value over several lines; and
/// the comments after them, which may name an earlier value.
pub fn env_values(text: &str) -> Vec<EnvPart> {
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
        // a further line of a value belongs to it, whatever it begins with
        let commented = open.is_none() && line.starts_with('#');
        let mut from = 0;
        if open.is_none() {
            let re = if commented {
                skim_core::re!(r"^#[#\s]*(?:export\s+)?[\w.-]+\s*=\s*")
            } else {
                skim_core::re!(r"^(?:export\s+)?[\w.-]+\s*[=:]\s*")
            };
            from = match re.exec(line) {
                Some(m) => m.get(0).unwrap_or_default().len(),
                None if commented => continue,
                None => 0,
            };
        }
        let quote = open.or_else(|| {
            line[from..]
                .chars()
                .next()
                .filter(|q| matches!(q, '"' | '\''))
        });
        // where the text in quotes begins, and the end of the quotes on this line
        let inner = from + usize::from(open.is_none() && quote.is_some());
        let closed = quote.map(|q| closing(&line[inner..], q).map(|n| inner + n + 1));
        let end = match closed {
            // the value goes on in the next line
            Some(None) => line.len(),
            Some(Some(end)) if line[end..].trim_start().starts_with('#') => end,
            Some(Some(end)) => comment_start(line, end),
            None => comment_start(line, from),
        };
        let mut push = |a: usize, b: usize, comment: bool| {
            if a < b {
                out.push(EnvPart {
                    at: at + a..at + b,
                    comment,
                });
            }
        };
        push(from, from.max(line[..end].trim_end().len()), false);
        let after = line[end..].trim_start_matches(|c: char| c == '#' || c.is_whitespace());
        push(line.len() - after.len(), line.len(), true);
        open = quote.filter(|_| closed == Some(None) && !commented);
    }
    out
}

/// The offset of the quote that ends a quoted text: the first that no backslash stands before, as in double quotes, or
/// the first at all where each has one.
fn closing(s: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if c == quote && !escaped {
            return Some(i);
        }
        escaped = quote == '"' && c == '\\' && !escaped;
    }
    s.find(quote)
}

/// Where the comment of an unquoted value begins: at a # after white space, as the shell reads it. Another # belongs to
/// the value.
fn comment_start(line: &str, from: usize) -> usize {
    line[from..]
        .match_indices('#')
        .map(|(i, _)| from + i)
        .find(|i| line[..*i].ends_with(char::is_whitespace))
        .unwrap_or(line.len())
}

/// The secrets inside a value of an env file, as they stand and percent-decoded: the password of a URL, or its user name
/// where there is none, the values of its query, and strings under a credential key in escaped JSON; other JSON is
/// scanned as every text. Only what is distinct, so no host, port or word.
pub fn env_parts(value: &str) -> Vec<String> {
    let text = value
        .replace("\\\"", "\"")
        .replace("\\/", "/")
        .replace("\\u0026", "&");
    let mut out = Vec::new();
    let mut take = |raw: &str, password: bool| {
        let decoded = percent_decode_str(raw).decode_utf8().ok();
        let decoded = decoded.filter(|d| distinct(d));
        // an encoded address or path looks random: what it stands for decides, but a password is no address
        if distinct(raw) && (password || decoded.is_some()) {
            out.push(raw.to_string());
        }
        out.extend(decoded.filter(|d| d != raw).map(|d| d.into_owned()));
    };
    for word in text.split(|c: char| c.is_whitespace() || "\"'`<>\\".contains(c)) {
        let word = word.trim_end_matches(['.', ',', ';', ':', ')', ']', '}']);
        for (i, url) in word.split("://").skip(1).enumerate() {
            // a password holds no raw /, ? or #: with one, nothing is taken rather than a wrong part
            let authority = url.split(['/', '?', '#']).next().unwrap_or_default();
            // one inside the query of another ends with its parameter
            let authority = match authority.split_once('&') {
                Some((own, _)) if i > 0 => own,
                _ => authority,
            };
            let Some((userinfo, _host)) = authority.rsplit_once('@') else {
                continue;
            };
            match userinfo.split_once(':') {
                Some((_, password)) if !password.is_empty() => take(password, true),
                Some((user, _)) => take(user, false),
                None => take(userinfo, false),
            }
        }
        let query = word
            .split_once("://")
            .and_then(|(_, url)| url.split_once('?'));
        for param in query.map_or("", |q| q.1).split('&') {
            if let Some((_, v)) = param.split('#').next().unwrap_or_default().split_once('=') {
                take(v, false);
            }
        }
    }
    if text != value && !(plain(&text) && !may_assign_value(&text)) {
        let strings = match_all(generic_quoted(), &text);
        out.extend(
            strings
                .iter()
                .filter_map(|m| m.get(3))
                .filter(|v| distinct(v)),
        );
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
    let pats: Vec<_> = patterns()
        .into_iter()
        .filter(|p| p.needles.iter().any(|n| text.contains(n)))
        .collect();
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
        if plain(line_text)
            && if env_like {
                !may_be_credential_key(line_text)
            } else {
                !may_assign_value(line_text)
            }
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
                    assert_eq!(may_assign_value(&line), held, "{line}");
                    assert_eq!(
                        !match_all(generic_quoted(), &line).is_empty(),
                        held,
                        "{line}"
                    );
                }
            }
        }
        assert!(!may_assign_value(
            "const accessTokenProvider = createProvider(options);"
        ));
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

    #[test]
    fn every_character_with_an_ascii_case_is_listed() {
        for c in ('\u{80}'..=char::MAX).filter(|c| {
            c.to_lowercase()
                .chain(c.to_uppercase())
                .any(|f| f.is_ascii())
        }) {
            assert!(folds_to_ascii(c), "{c:?}");
        }
    }

    /// Lines put together from the parts the expression is made of: where it matches, the filter lets it.
    #[test]
    fn no_line_the_expression_matches_is_passed_over() {
        const PARTS: [&str; 36] = [
            "\u{e9}",
            "\u{1ec7}",
            "\u{a0}",
            "\u{17f}",
            "\u{212a}",
            "\u{1f600}",
            "token",
            "API_key",
            "x",
            "-",
            ".",
            "_",
            "password",
            "\"",
            "'",
            "`",
            " ",
            "\t",
            "\u{b}",
            ":",
            "=",
            ":=",
            "=>",
            "==",
            "Zq7Kx2mWp9Tn4Rv8",
            "Zq7Kx2mWp9Tn4Rv",
            "a",
            ",",
            "(",
            "auth",
            "str",
            "\"Zq7Kx2mWp9Tn4Rv8\"",
            "'Zq7Kx2mWp9Tn4Rv8'",
            " = ",
            ": ",
            "pwd",
        ];
        let mut seed = 7u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        let mut matched = 0;
        for _ in 0..120_000 {
            let line: String = (0..2 + next() % 9)
                .map(|_| PARTS[next() % PARTS.len()])
                .collect();
            if !match_all(generic_quoted(), &line).is_empty() {
                matched += 1;
                assert!(!plain(&line) || may_assign_value(&line), "{line:?}");
            }
        }
        assert!(matched > 500, "{matched}");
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
}

#[cfg(test)]
mod env_tests {
    use super::*;

    #[test]
    fn a_comment_after_an_env_value_is_no_part_of_it() {
        for (text, values, comments) in [
            ("K=ab # note", vec!["ab"], vec!["note"]),
            ("K=ab\t#note", vec!["ab"], vec!["note"]),
            ("export K=\"ab\" # note", vec!["\"ab\""], vec!["note"]),
            ("K='ab' # it's", vec!["'ab'"], vec!["it's"]),
            ("K=\"ab\"#note", vec!["\"ab\""], vec!["note"]),
            ("# K=ab # old", vec!["ab"], vec!["old"]),
            ("K=ab#cd", vec!["ab#cd"], vec![]),
            ("K=#ab", vec!["#ab"], vec![]),
            ("K= # none", vec![], vec!["none"]),
            ("K=\"ab # cd\"", vec!["\"ab # cd\""], vec![]),
            ("K='ab # cd' # note", vec!["'ab # cd'"], vec!["note"]),
            (
                "K=\"a\\\"b # c\" # note",
                vec!["\"a\\\"b # c\""],
                vec!["note"],
            ),
            (
                "K=\"c:\\d\\\" # note\nL=x",
                vec!["\"c:\\d\\\"", "x"],
                vec!["note"],
            ),
            ("K=\"ab\"cd # note", vec!["\"ab\"cd"], vec!["note"]),
            (
                "K=\"ab # 1\n# 2\ncd\" # note\r\nL=x",
                vec!["\"ab # 1", "# 2", "cd\"", "x"],
                vec!["note"],
            ),
            ("K=ab #\n# only words\n", vec!["ab"], vec![]),
            (
                "K=\"ab\n# 1\n  #2\ncd\" # note\nL=x",
                vec!["\"ab", "# 1", "#2", "cd\"", "x"],
                vec!["note"],
            ),
            (
                "K='ab\n# 1\n\t# 2\n# 3'\n# only words\nL=x",
                vec!["'ab", "# 1", "# 2", "# 3'", "x"],
                vec![],
            ),
            // a commented-out value ends with its line
            ("# K=\"ab\n# 1\nL=x", vec!["\"ab", "x"], vec![]),
        ] {
            let parts = env_values(text);
            let of = |comment: bool| -> Vec<&str> {
                let own = parts.iter().filter(|p| p.comment == comment);
                own.map(|p| &text[p.at.clone()]).collect()
            };
            assert_eq!((of(false), of(true)), (values, comments), "{text}");
        }
    }

    #[test]
    fn the_secrets_inside_an_env_value_are_known() {
        const S: &str = "Zq7Kx2mWp9Tn4Rv8Lb3c";
        const E: &str = "Zq7Kx2mW%40p9Tn4Rv8Lb3c";
        const D: &str = "Zq7Kx2mW@p9Tn4Rv8Lb3c";
        for (value, parts) in [
            (format!("postgres://user:{S}@db:5432/app?sslmode=disable"), vec![S]),
            (format!("redis://:{S}@cache:6379/0"), vec![S]),
            (format!("mongodb+srv://u:{S}@c0.ab1cd.mongodb.net/db?retryWrites=true"), vec![S]),
            (format!("mongodb://u:{S}@h1:27017,h2:27017/db"), vec![S]),
            (format!("jdbc:postgresql://h/db?user=a&password={S}"), vec![S]),
            (format!("https://{S}@h/x"), vec![S]),
            (format!("https://{S}:@h/x"), vec![S]),
            (format!("https://h/x?sig={S}&a=1#top"), vec![S]),
            (format!("https://h/x?next=https://u:{S}@h2&sig={D}"), vec![S, "https://u:Zq7Kx2mWp9Tn4Rv8Lb3c@h2", D]),
            (format!("postgres://user:{E}@h/db"), vec![E, D]),
            (format!("was postgres://user:{S}@h/db, (https://h/x?a={S})."), vec![S, S]),
            // a password with a raw @ is whole; with a raw /, ? or # none is known
            (format!("postgres://user:{D}@h/db"), vec![D]),
            (format!("postgres://user:ab/{S}@h/db"), vec![]),
            (format!("postgres://user:ab#{S}@h/db"), vec![]),
            (format!("postgres://user:ab?{S}@h/db"), vec![]),
            // decoded it could be a part of a sentence, so only the text of the URL is known
            ("postgres://u:Zq7Kx2mW%2Cp9Tn4Rv8Lb3c@h/db".into(), vec!["Zq7Kx2mW%2Cp9Tn4Rv8Lb3c"]),
            // no percent sequence, and no UTF-8 after decoding
            ("postgres://u:Zq7Kx2mW%zzp9Tn4Rv8%@h/db".into(), vec!["Zq7Kx2mW%zzp9Tn4Rv8%"]),
            ("postgres://u:Zq7Kx2mW%FFp9Tn4Rv8Lb@h/db".into(), vec!["Zq7Kx2mW%FFp9Tn4Rv8Lb"]),
            (format!(r#"{{\"password\":\"{S}\",\"k\":\"{D}\"}}"#), vec![S]),
            (format!(r#"{{"url":"https:\/\/u:{S}@h\/x?a=1\u0026sig={D}"}}"#), vec![S, D]),
            // hosts, ports, words, addresses, paths, identifiers and names beside a password
            (format!("postgres://{S}:postgres@db-primary.eu-west-1.rds.amazonaws.com:5432/db"), vec![]),
            ("https://app.example.com/a/b-20241231-x?redirect=https%3A%2F%2Fapp.example.com%2Fcb%3Fa%3D1&p=%2Fapi%2Fitems%2Flist".into(), vec![]),
            ("ssh://first.last%40example.com@git.example.com/x".into(), vec![]),
            ("http://localhost:3000,https://app.example.com".into(), vec![]),
            (format!("one,{S}"), vec![]),
            ("://@:?=&://:@".into(), vec![]),
        ] {
            assert_eq!(env_parts(&value), parts, "{value}");
        }
    }

    /// Each word is read once: a megabyte of any of these takes no noticeable time.
    #[test]
    fn a_long_env_value_is_read_in_one_pass() {
        let at = std::time::Instant::now();
        for unit in [
            "://",
            "a://b:c@",
            "?a=b&",
            "%",
            "@",
            ":",
            "\\\"",
            "\\\"token\\\":",
            "\u{e9}://",
        ] {
            env_parts(&unit.repeat(1_000_000 / unit.len()));
        }
        assert!(at.elapsed().as_secs() < 30, "{:?}", at.elapsed());
    }
}
