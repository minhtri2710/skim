//! JavaScript RegExp (non-unicode flags: UCS-2 code units) over regress.

use regress::{Flags, Regex};

/// A JS regex literal compiled once: re!("source") or re!("source", "flags").
#[macro_export]
macro_rules! re {
    ($s:expr) => {
        $crate::re!($s, "")
    };
    ($s:expr, $f:expr) => {{
        static R: std::sync::LazyLock<$crate::jsre::JsRegex> =
            std::sync::LazyLock::new(|| $crate::jsre::JsRegex::new($s, $f).unwrap());
        &*R
    }};
}

#[derive(Debug, Clone)]
pub struct JsRegex {
    re: Regex,
}

/// One match: the UTF-16 range of the whole match and of every capture group (None when it did not participate).
pub struct Captures {
    pub groups: Vec<Option<std::ops::Range<usize>>>,
    units: Vec<u16>,
}

impl Captures {
    pub fn get(&self, i: usize) -> Option<String> {
        self.groups
            .get(i)?
            .clone()
            .map(|r| String::from_utf16_lossy(&self.units[r]))
    }
    pub fn start(&self) -> usize {
        self.groups[0].as_ref().unwrap().start
    }
    pub fn end(&self) -> usize {
        self.groups[0].as_ref().unwrap().end
    }
}

/// Borrowed match captures over a shared UTF-16 slice (no per-match copy of the input units).
pub struct MatchCaptures<'a> {
    pub groups: Vec<Option<std::ops::Range<usize>>>,
    units: &'a [u16],
}

impl MatchCaptures<'_> {
    pub fn get(&self, i: usize) -> Option<String> {
        self.groups
            .get(i)?
            .clone()
            .map(|r| String::from_utf16_lossy(&self.units[r]))
    }
    pub fn start(&self) -> usize {
        self.groups[0].as_ref().unwrap().start
    }
    pub fn end(&self) -> usize {
        self.groups[0].as_ref().unwrap().end
    }
}

impl JsRegex {
    /// `new RegExp(source, flags)`; Err for a SyntaxError. Flags: i, m, s, u.
    pub fn new(source: &str, flags: &str) -> Result<Self, String> {
        let mut f = Flags::default();
        for c in flags.chars() {
            match c {
                'i' => f.icase = true,
                'm' => f.multiline = true,
                's' => f.dot_all = true,
                'u' => f.unicode = true,
                'g' | 'y' | 'd' => {}
                _ => {
                    return Err(format!(
                        "Invalid flags supplied to RegExp constructor '{flags}'"
                    ));
                }
            }
        }
        Regex::from_unicode(source.chars().map(|c| c as u32), f)
            .map(|re| JsRegex { re })
            .map_err(|e| e.to_string())
    }

    pub fn is_valid(source: &str) -> bool {
        Self::new(source, "").is_ok()
    }

    pub fn test(&self, text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().collect();
        self.re.find_from_ucs2(&units, 0).next().is_some()
    }

    /// The first match at or after UTF-16 offset `from`.
    pub fn exec_at(&self, text: &str, from: usize) -> Option<Captures> {
        let units: Vec<u16> = text.encode_utf16().collect();
        if from > units.len() {
            return None;
        }
        let m = self.re.find_from_ucs2(&units, from).next()?;
        let groups = std::iter::once(Some(m.range()))
            .chain(m.captures.iter().cloned())
            .collect();
        Some(Captures { groups, units })
    }

    pub fn exec(&self, text: &str) -> Option<Captures> {
        self.exec_at(text, 0)
    }
}

impl JsRegex {
    /// String.prototype.replace with a /g regex and a replacement function of the match.
    pub fn replace_with(
        &self,
        text: &str,
        mut f: impl FnMut(&MatchCaptures<'_>) -> String,
    ) -> String {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut out: Vec<u16> = Vec::with_capacity(units.len());
        let mut last = 0;
        let mut at = 0;
        while at <= units.len() {
            let Some(m) = self.re.find_from_ucs2(&units, at).next() else {
                break;
            };
            let r = m.range();
            let caps = MatchCaptures {
                groups: std::iter::once(Some(r.clone()))
                    .chain(m.captures.iter().cloned())
                    .collect(),
                units: &units,
            };
            out.extend_from_slice(&units[last..r.start]);
            out.extend(f(&caps).encode_utf16());
            last = r.end;
            at = if r.end == r.start { r.end + 1 } else { r.end };
        }
        out.extend_from_slice(&units[last.min(units.len())..]);
        String::from_utf16_lossy(&out)
    }

    /// String.prototype.replace with a /g regex and a literal replacement (no $ patterns).
    pub fn replace_all(&self, text: &str, with: &str) -> String {
        self.replace_with(text, |_| with.to_string())
    }

    /// String.prototype.replace with a non-global regex and a literal replacement (no $ patterns).
    pub fn replace_first(&self, text: &str, with: &str) -> String {
        match self.exec(text) {
            None => text.to_string(),
            Some(m) => {
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut out: Vec<u16> = units[..m.start()].to_vec();
                out.extend(with.encode_utf16());
                out.extend_from_slice(&units[m.end()..]);
                String::from_utf16_lossy(&out)
            }
        }
    }

    /// String.prototype.split(regex): the parts between matches, capture groups interleaved (undefined as None).
    pub fn split(&self, text: &str) -> Vec<Option<String>> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let size = units.len();
        if size == 0 {
            return if self
                .re
                .find_from_ucs2(&units, 0)
                .next()
                .is_some_and(|m| m.range().is_empty())
            {
                vec![]
            } else {
                vec![Some(String::new())]
            };
        }
        let mut out = Vec::new();
        let mut p = 0;
        let mut q = 0;
        while q < size {
            // the leftmost match from q is the first sticky match at or after q
            let Some(m) = self.re.find_from_ucs2(&units, q).next() else {
                break;
            };
            let r = m.range();
            if r.start >= size {
                break;
            }
            q = r.start;
            let e = r.end.min(size);
            if e == p {
                q += 1;
                continue;
            }
            out.push(Some(String::from_utf16_lossy(&units[p..q])));
            for c in m.captures.iter() {
                out.push(c.clone().map(|c| String::from_utf16_lossy(&units[c])));
            }
            p = e;
            q = p;
        }
        out.push(Some(String::from_utf16_lossy(&units[p..])));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::JsRegex;

    /// String.prototype.split with a regex, as Bun returned it.
    #[test]
    fn split_matches_reference() {
        let cases: &[(&str, &str, &[Option<&str>])] = &[
            ("a.b:c", "[.:]", &[Some("a"), Some("b"), Some("c")]),
            ("a::b\\c", r"::|\\", &[Some("a"), Some("b"), Some("c")]),
            ("", "x", &[Some("")]),
            ("", "x*", &[]),
            ("abc", "", &[Some("a"), Some("b"), Some("c")]),
            (
                "a,b,",
                "(,)",
                &[Some("a"), Some(","), Some("b"), Some(","), Some("")],
            ),
            (
                "%s and %(x)s %d",
                r"%(\(\w+\))?[sdifr]",
                &[
                    Some(""),
                    None,
                    Some(" and "),
                    Some("(x)"),
                    Some(" "),
                    None,
                    Some(""),
                ],
            ),
            ("  x  ", r"\s*", &[Some(""), Some("x"), Some("")]),
            ("a\r\nb\nc", r"\r?\n", &[Some("a"), Some("b"), Some("c")]),
        ];
        for (text, re, want) in cases {
            let got = JsRegex::new(re, "").unwrap().split(text);
            let want: Vec<Option<String>> = want.iter().map(|w| w.map(str::to_string)).collect();
            assert_eq!(got, want, "{text:?} split {re}");
        }
    }

    #[test]
    fn replace_with_borrows_units_and_handles_many_matches_linearly() {
        let re = JsRegex::new(r"\$([a-z]+)", "g").unwrap();
        let got = re.replace_with("hi $foo and $bar!", |m| {
            format!("[{}@{}-{}]", m.get(1).unwrap(), m.start(), m.end())
        });
        assert_eq!(got, "hi [foo@3-7] and [bar@12-16]!");

        // Zero-width match advances without looping
        let zw = JsRegex::new("", "g").unwrap();
        assert_eq!(zw.replace_with("ab", |_| "-".into()), "-a-b-");

        // Surrogate pair (UTF-16 length 2) preserves indexes and content
        let emoji = JsRegex::new(r"x", "g").unwrap();
        assert_eq!(
            emoji.replace_with("😀x😀x", |m| format!("{}", m.start())),
            "😀2😀5"
        );

        // Many matches over a large input: previously O(matches * N) due to units.clone() per match
        let n = 10_000;
        let big = "a,".repeat(n);
        let comma = JsRegex::new("a", "g").unwrap();
        let replaced = comma.replace_with(&big, |m| {
            debug_assert_eq!(m.get(0).as_deref(), Some("a"));
            "b".into()
        });
        assert_eq!(replaced, "b,".repeat(n));
    }
}
