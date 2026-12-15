//! WHATWG URL parsing as far as skim needs it: URL.canParse for special (http/https) URLs as the reference runtime
//! answered it, for the zod `z.url({ protocol: /^https?$/ })` check on decision.endpoint.

use icu_normalizer::uts46::Uts46MapperBorrowed;
use icu_properties::CodePointMapData;
use icu_properties::props::{BidiClass, GeneralCategory, JoiningType};

/// Whether `new URL(input)` succeeds for an input whose scheme is special (http, https, ...).
pub fn can_parse(input: &str) -> bool {
    let trimmed = input.trim_matches(|c: char| c <= ' ');
    let s: Vec<char> = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let Some(colon) = s.iter().position(|&c| c == ':') else {
        return false;
    };
    let scheme: String = s[..colon].iter().collect::<String>().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
        return false;
    }
    let mut i = colon + 1;
    while i < s.len() && matches!(s[i], '/' | '\\') {
        i += 1;
    }
    // authority
    let rest = &s[i..];
    let end = rest
        .iter()
        .position(|c| matches!(c, '/' | '?' | '#' | '\\'))
        .unwrap_or(rest.len());
    let authority = &rest[..end];
    let host_port = match authority.iter().rposition(|&c| c == '@') {
        Some(at) => {
            if at + 1 == authority.len() {
                return false;
            }
            &authority[at + 1..]
        }
        None => authority,
    };
    let mut in_brackets = false;
    let mut split = None;
    for (k, &c) in host_port.iter().enumerate() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' if !in_brackets => {
                split = Some(k);
                break;
            }
            _ => {}
        }
    }
    let (host, port) = match split {
        Some(k) => (&host_port[..k], Some(&host_port[k + 1..])),
        None => (host_port, None),
    };
    if host.is_empty() {
        return false;
    }
    if let Some(p) = port {
        if !p.iter().all(char::is_ascii_digit) {
            return false;
        }
        let digits = p.iter().skip_while(|&&c| c == '0').count();
        if digits > 5
            || (!p.is_empty()
                && p.iter()
                    .collect::<String>()
                    .parse::<u32>()
                    .is_ok_and(|n| n > 65535))
        {
            return false;
        }
    }
    parse_host(&host.iter().collect::<String>()).is_some()
}

fn parse_host(input: &str) -> Option<()> {
    if let Some(inner) = input.strip_prefix('[') {
        return parse_ipv6(&inner.strip_suffix(']')?.chars().collect::<Vec<_>>());
    }
    let domain = String::from_utf8_lossy(&percent_decode(input.as_bytes())).into_owned();
    let ascii = domain_to_ascii(&domain)?;
    if ascii.chars().any(|c| {
        c <= '\u{1f}'
            || matches!(
                c,
                ' ' | '#'
                    | '/'
                    | ':'
                    | '<'
                    | '>'
                    | '?'
                    | '@'
                    | '['
                    | '\\'
                    | ']'
                    | '^'
                    | '|'
                    | '%'
                    | '\u{7f}'
            )
    }) {
        return None;
    }
    if ends_in_number(&ascii) {
        return parse_ipv4(&ascii);
    }
    Some(())
}

fn percent_decode(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            let h = |c: u8| (c as char).to_digit(16).unwrap() as u8;
            out.push(h(b[i + 1]) * 16 + h(b[i + 2]));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn ends_in_number(s: &str) -> bool {
    let mut parts: Vec<&str> = s.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let last = parts.last().unwrap();
    (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())) || ipv4_number(last).is_some()
}

fn ipv4_number(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let (radix, digits) = if let Some(r) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, r)
    } else if s.len() >= 2 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let mut n: u64 = 0;
    for c in digits.chars() {
        n = n
            .saturating_mul(radix as u64)
            .saturating_add(c.to_digit(radix).unwrap() as u64);
    }
    Some(n)
}

fn parse_ipv4(s: &str) -> Option<()> {
    let mut parts: Vec<&str> = s.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 4 {
        return None;
    }
    let nums: Vec<u64> = parts
        .iter()
        .map(|p| ipv4_number(p))
        .collect::<Option<_>>()?;
    let (last, init) = nums.split_last().unwrap();
    if init.iter().any(|&n| n > 255) {
        return None;
    }
    (*last < 256u64.pow(5 - nums.len() as u32)).then_some(())
}

fn parse_ipv6(s: &[char]) -> Option<()> {
    let mut pieces = 0usize;
    let mut compress: Option<usize> = None;
    let mut p = 0usize;
    if s.first() == Some(&':') {
        if s.get(1) != Some(&':') {
            return None;
        }
        p = 2;
        pieces += 1;
        compress = Some(pieces);
    }
    while p < s.len() {
        if pieces == 8 {
            return None;
        }
        if s[p] == ':' {
            if compress.is_some() {
                return None;
            }
            p += 1;
            pieces += 1;
            compress = Some(pieces);
            continue;
        }
        let start = p;
        while p < s.len() && p - start < 4 && s[p].is_ascii_hexdigit() {
            p += 1;
        }
        if s.get(p) == Some(&'.') {
            if p == start {
                return None;
            }
            p = start;
            if pieces > 6 {
                return None;
            }
            let mut seen = 0;
            while p < s.len() {
                if seen > 0 {
                    if s[p] == '.' && seen < 4 {
                        p += 1;
                    } else {
                        return None;
                    }
                }
                if !s.get(p).is_some_and(char::is_ascii_digit) {
                    return None;
                }
                let mut v: Option<u32> = None;
                while let Some(d) = s.get(p).and_then(|c| c.to_digit(10)) {
                    v = match v {
                        None => Some(d),
                        Some(0) => return None,
                        Some(x) => Some(x * 10 + d),
                    };
                    if v.unwrap() > 255 {
                        return None;
                    }
                    p += 1;
                }
                seen += 1;
                if seen == 2 || seen == 4 {
                    pieces += 1;
                }
            }
            if seen != 4 {
                return None;
            }
            break;
        } else if s.get(p) == Some(&':') {
            p += 1;
            if p >= s.len() {
                return None;
            }
        } else if p < s.len() {
            return None;
        }
        pieces += 1;
    }
    if compress.is_some() {
        if pieces > 8 {
            return None;
        }
    } else if pieces != 8 {
        return None;
    }
    Some(())
}

/// UTS #46 ToASCII with CheckHyphens=false, CheckBidi=true, CheckJoiners=true, UseSTD3ASCIIRules=false,
/// Transitional_Processing=false, VerifyDnsLength=false; None on any error or an empty result.
fn domain_to_ascii(domain: &str) -> Option<String> {
    if domain.is_ascii()
        && !domain
            .split('.')
            .any(|l| l.len() >= 4 && l[..4].eq_ignore_ascii_case("xn--"))
    {
        let r = domain.to_ascii_lowercase();
        return (!r.is_empty()).then_some(r);
    }
    let m = Uts46MapperBorrowed::new();
    let mapped: String = m.map_normalize(domain.chars()).collect();
    let mut labels: Vec<(Vec<char>, bool)> = Vec::new();
    for label in mapped.split('.') {
        if let Some(rest) = label.strip_prefix("xn--") {
            if !label.is_ascii() {
                return None;
            }
            let decoded = punycode_decode(rest)?;
            if decoded.is_empty() || decoded.iter().all(char::is_ascii) {
                return None;
            }
            labels.push((decoded, true));
        } else {
            labels.push((label.chars().collect(), false));
        }
    }
    let bidi_domain = labels.iter().any(|(l, _)| {
        l.iter().any(|&c| {
            matches!(
                bidi(c),
                BidiClass::RightToLeft | BidiClass::ArabicLetter | BidiClass::ArabicNumber
            )
        })
    });
    let mut out = Vec::new();
    for (label, decoded) in &labels {
        if label.contains(&'\u{fffd}') {
            return None;
        }
        if *decoded {
            let check: Vec<char> = m.normalize_validate(label.iter().copied()).collect();
            if &check != label {
                return None;
            }
        }
        if label.len() >= 4 && label[..4].iter().collect::<String>() == "xn--" {
            return None;
        }
        if label.contains(&'.') {
            return None;
        }
        if label.first().is_some_and(|&c| is_mark(c)) {
            return None;
        }
        if !check_joiners(&m, label) {
            return None;
        }
        if bidi_domain && !check_bidi(label) {
            return None;
        }
        out.push(if label.iter().all(char::is_ascii) {
            label.iter().collect::<String>()
        } else {
            format!("xn--{}", punycode_encode(label)?)
        });
    }
    let r = out.join(".");
    (!r.is_empty()).then_some(r)
}

fn bidi(c: char) -> BidiClass {
    CodePointMapData::<BidiClass>::new().get(c)
}

fn is_mark(c: char) -> bool {
    matches!(
        CodePointMapData::<GeneralCategory>::new().get(c),
        GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
    )
}

fn check_joiners(m: &Uts46MapperBorrowed, label: &[char]) -> bool {
    let jt = |c: char| CodePointMapData::<JoiningType>::new().get(c);
    for (i, &c) in label.iter().enumerate() {
        match c {
            '\u{200d}' => {
                if i == 0 || !m.is_virama(label[i - 1]) {
                    return false;
                }
            }
            '\u{200c}' => {
                if i > 0 && m.is_virama(label[i - 1]) {
                    continue;
                }
                let mut j = i;
                let mut left = false;
                while j > 0 {
                    j -= 1;
                    match jt(label[j]) {
                        JoiningType::Transparent => continue,
                        JoiningType::LeftJoining | JoiningType::DualJoining => left = true,
                        _ => {}
                    }
                    break;
                }
                let mut right = false;
                for &d in &label[i + 1..] {
                    match jt(d) {
                        JoiningType::Transparent => continue,
                        JoiningType::RightJoining | JoiningType::DualJoining => right = true,
                        _ => {}
                    }
                    break;
                }
                if !(left && right) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn check_bidi(label: &[char]) -> bool {
    use BidiClass as B;
    let Some(&first) = label.first() else {
        return true;
    };
    let classes: Vec<BidiClass> = label.iter().map(|&c| bidi(c)).collect();
    let last_non_nsm = classes
        .iter()
        .rev()
        .find(|&&b| b != B::NonspacingMark)
        .copied();
    match bidi(first) {
        B::RightToLeft | B::ArabicLetter => {
            if !classes.iter().all(|&b| {
                matches!(
                    b,
                    B::RightToLeft
                        | B::ArabicLetter
                        | B::ArabicNumber
                        | B::EuropeanNumber
                        | B::EuropeanSeparator
                        | B::CommonSeparator
                        | B::EuropeanTerminator
                        | B::OtherNeutral
                        | B::BoundaryNeutral
                        | B::NonspacingMark
                )
            }) {
                return false;
            }
            if !matches!(
                last_non_nsm,
                Some(B::RightToLeft | B::ArabicLetter | B::EuropeanNumber | B::ArabicNumber)
            ) {
                return false;
            }
            !(classes.contains(&B::EuropeanNumber) && classes.contains(&B::ArabicNumber))
        }
        B::LeftToRight => {
            classes.iter().all(|&b| {
                matches!(
                    b,
                    B::LeftToRight
                        | B::EuropeanNumber
                        | B::EuropeanSeparator
                        | B::CommonSeparator
                        | B::EuropeanTerminator
                        | B::OtherNeutral
                        | B::BoundaryNeutral
                        | B::NonspacingMark
                )
            }) && matches!(last_non_nsm, Some(B::LeftToRight | B::EuropeanNumber))
        }
        _ => false,
    }
}

const BASE: u32 = 36;
const TMIN: u32 = 1;
const TMAX: u32 = 26;
const SKEW: u32 = 38;
const DAMP: u32 = 700;
const INITIAL_BIAS: u32 = 72;
const INITIAL_N: u32 = 128;

fn adapt(mut delta: u32, num_points: u32, first: bool) -> u32 {
    delta /= if first { DAMP } else { 2 };
    delta += delta / num_points;
    let mut k = 0;
    while delta > ((BASE - TMIN) * TMAX) / 2 {
        delta /= BASE - TMIN;
        k += BASE;
    }
    k + (BASE - TMIN + 1) * delta / (delta + SKEW)
}

fn punycode_decode(input: &str) -> Option<Vec<char>> {
    let (basic, ext) = match input.rfind('-') {
        Some(i) => (&input[..i], &input[i + 1..]),
        None => ("", input),
    };
    if !basic.is_ascii() {
        return None;
    }
    let mut out: Vec<char> = basic.chars().collect();
    let (mut n, mut i, mut bias) = (INITIAL_N, 0u32, INITIAL_BIAS);
    let mut it = ext.bytes().peekable();
    while it.peek().is_some() {
        let old_i = i;
        let mut w = 1u32;
        let mut k = BASE;
        loop {
            let b = it.next()?;
            let digit = match b {
                b'a'..=b'z' => b - b'a',
                b'A'..=b'Z' => b - b'A',
                b'0'..=b'9' => b - b'0' + 26,
                _ => return None,
            } as u32;
            i = i.checked_add(digit.checked_mul(w)?)?;
            let t = if k <= bias {
                TMIN
            } else if k >= bias + TMAX {
                TMAX
            } else {
                k - bias
            };
            if digit < t {
                break;
            }
            w = w.checked_mul(BASE - t)?;
            k += BASE;
        }
        let len = out.len() as u32 + 1;
        bias = adapt(i - old_i, len, old_i == 0);
        n = n.checked_add(i / len)?;
        i %= len;
        let c = char::from_u32(n)?;
        out.insert(i as usize, c);
        i += 1;
    }
    Some(out)
}

fn punycode_encode(input: &[char]) -> Option<String> {
    let mut out: String = input.iter().filter(|c| c.is_ascii()).collect();
    let b = out.len() as u32;
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (INITIAL_N, 0u32, INITIAL_BIAS);
    let total = input.len() as u32;
    while h < total {
        let m = input.iter().map(|&c| c as u32).filter(|&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in input {
            let c = c as u32;
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        TMIN
                    } else if k >= bias + TMAX {
                        TMAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    let d = t + (q - t) % (BASE - t);
                    out.push(digit(d));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

fn digit(d: u32) -> char {
    (if d < 26 {
        b'a' + d as u8
    } else {
        b'0' + (d - 26) as u8
    }) as char
}

/// Characters pathToFileURL leaves as they are (everything else is percent-encoded as UTF-8).
fn file_url_kept(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!$&'()*+,-.:;=@_/".contains(&b)
}

/// url.pathToFileURL(path).href on a POSIX system: the resolved absolute path (a trailing slash kept) as a file URL.
pub fn path_to_file_url(path: &str) -> String {
    let mut resolved = crate::npath::resolve(&[path]);
    if path.ends_with('/') && !resolved.ends_with('/') {
        resolved.push('/');
    }
    let mut out = String::from("file://");
    for &b in resolved.as_bytes() {
        if file_url_kept(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_drive_letter(s: &[char]) -> bool {
    s.len() == 2 && s[0].is_ascii_alphabetic() && matches!(s[1], ':' | '|')
}

fn is_single_dot(s: &str) -> bool {
    s == "." || s.eq_ignore_ascii_case("%2e")
}

fn is_double_dot(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        ".." | ".%2e" | "%2e." | "%2e%2e"
    )
}

/// The host of a file URL as the WHATWG parser serializes it ("" for localhost), or None when it is invalid.
fn file_host(input: &str) -> Option<String> {
    parse_host(input)?;
    if input.starts_with('[') {
        return Some(input.to_string());
    }
    let ascii = domain_to_ascii(&String::from_utf8_lossy(&percent_decode(input.as_bytes())))?;
    Some(if ascii == "localhost" {
        String::new()
    } else {
        ascii
    })
}

/// url.fileURLToPath(url) on a POSIX system as the reference runtime answered it: WHATWG parsing of a file URL, then
/// the percent-decoded path ("" when the decoded bytes are not UTF-8).
pub fn file_url_to_path(url: &str) -> Result<String, String> {
    let invalid = || "The URL must be of scheme file".to_string();
    let s: Vec<char> = url
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let colon = s.iter().position(|&c| c == ':').ok_or_else(invalid)?;
    let scheme: String = s[..colon].iter().collect();
    if !scheme.eq_ignore_ascii_case("file") {
        return Err(invalid());
    }
    let rest = &s[colon + 1..];
    let slash = |c: Option<&char>| matches!(c, Some('/' | '\\'));
    let mut host = String::new();
    let mut i = 0;
    if slash(rest.first()) && slash(rest.get(1)) {
        i = 2;
        let end = rest[i..]
            .iter()
            .position(|c| matches!(c, '/' | '\\' | '?' | '#'))
            .map_or(rest.len(), |k| i + k);
        let buffer = &rest[i..end];
        if is_drive_letter(buffer) {
            // the Windows drive letter quirk: not a host but the first path segment
        } else {
            if !buffer.is_empty() {
                host = file_host(&buffer.iter().collect::<String>()).ok_or_else(invalid)?;
            }
            i = end;
            if slash(rest.get(i)) {
                i += 1;
            }
        }
    } else if slash(rest.first()) {
        i = 1;
    }
    let end = rest[i..]
        .iter()
        .position(|c| matches!(c, '?' | '#'))
        .map_or(rest.len(), |k| i + k);
    let raw: Vec<&[char]> = rest[i..end].split(|c| matches!(c, '/' | '\\')).collect();
    let mut path: Vec<String> = Vec::new();
    for (k, seg) in raw.iter().enumerate() {
        let last = k + 1 == raw.len();
        let text: String = seg.iter().collect();
        if is_double_dot(&text) {
            let drive_only = path.len() == 1 && {
                let c: Vec<char> = path[0].chars().collect();
                c.len() == 2 && c[0].is_ascii_alphabetic() && c[1] == ':'
            };
            if !drive_only {
                path.pop();
            }
            if last {
                path.push(String::new());
            }
        } else if is_single_dot(&text) {
            if last {
                path.push(String::new());
            }
        } else if path.is_empty() && is_drive_letter(seg) {
            if !host.is_empty() {
                host.clear();
            }
            path.push(format!("{}:", seg[0]));
        } else {
            path.push(text);
        }
    }
    if !host.is_empty() {
        let os = if std::env::consts::OS == "macos" {
            "darwin"
        } else {
            std::env::consts::OS
        };
        return Err(format!(
            "File URL host must be \"localhost\" or empty on {os}"
        ));
    }
    let pathname = format!("/{}", path.join("/"));
    if pathname.to_ascii_lowercase().contains("%2f") {
        return Err("File URL path must not include encoded / characters".into());
    }
    Ok(String::from_utf8(percent_decode(pathname.as_bytes())).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    const CASES: &str = include_str!("../tests/fixtures/url-canparse.json");

    #[test]
    fn can_parse_matches_reference() {
        let cases = crate::js::parse_json(CASES).unwrap();
        let mut bad = Vec::new();
        let all = cases.as_array().unwrap();
        for c in all {
            let p = c.as_array().unwrap();
            let (input, want) = (p[0].as_str().unwrap(), p[1].as_str().unwrap());
            let lower: String = input
                .trim_matches(crate::js::is_js_whitespace)
                .chars()
                .take(8)
                .collect::<String>()
                .to_ascii_lowercase();
            let got = (lower.starts_with("http://") || lower.starts_with("https://"))
                && super::can_parse(input.trim_matches(crate::js::is_js_whitespace));
            if got != want.starts_with("ok") {
                bad.push(format!("{input:?} want {want}"));
            }
        }
        assert!(
            bad.is_empty(),
            "{} of {} differ:\n{}",
            bad.len(),
            all.len(),
            bad.join("\n")
        );
    }

    #[test]
    fn file_urls_match_reference() {
        let fx = crate::js::parse_json(include_str!("../tests/fixtures/file-url.json")).unwrap();
        let fx = fx.as_object().unwrap();
        let mut bad = Vec::new();
        for c in fx.get("paths").unwrap().as_array().unwrap() {
            let c = c.as_array().unwrap();
            let got = super::path_to_file_url(c[0].as_str().unwrap());
            if got != c[1].as_str().unwrap() {
                bad.push(format!("{:?}: want {:?} got {got:?}", c[0], c[1]));
            }
        }
        for c in fx.get("urls").unwrap().as_array().unwrap() {
            let c = c.as_array().unwrap();
            let want = match c[1].as_str() {
                Some(p) => Ok(p.to_string()),
                None => Err(c[2].as_str().unwrap().to_string()),
            };
            let got = super::file_url_to_path(c[0].as_str().unwrap());
            if got != want {
                bad.push(format!("{:?}: want {want:?} got {got:?}", c[0]));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
