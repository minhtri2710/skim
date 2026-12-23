//! Which functions may have one body, told from their text without a parse. The tokens of a function (bodies) are its
//! text without comments, and a comment opens with // or /* in the languages read here. So whatever a string, a regular
//! expression or a template makes of those marks, the visible characters of the tokens are at least those outside every
//! stretch such a mark could open and at most all of them. Two functions whose bounds do not meet, with their names
//! counted or not, are two bodies. Bounds that meet say nothing: the functions are then parsed.

use std::collections::{HashMap, HashSet};

use skim_core::model::{Range, SymbolFact};

use crate::lang::is_typescript_family;

/// How often each visible ASCII character stands in a text. Any other character is left out, on both sides.
type Counts = [i32; 94];

fn count(into: &mut Counts, byte: u8) {
    if let Some(n) = into.get_mut(byte.wrapping_sub(b'!') as usize) {
        *n += 1;
    }
}

pub(crate) struct Extent {
    low: Counts,
    high: Counts,
    /// The declared name: equal bodies have it replaced in both or in neither (bodies::unnamed).
    name: Counts,
}

impl Extent {
    /// Of a function's text; None when it may hold a merge conflict marker, which the TS scanner skips like a comment.
    fn of_text(own: &str, name: &str) -> Option<Extent> {
        let text = own.as_bytes();
        let (mut low, mut high) = ([0; 94], [0; 94]);
        // the next line break and the next */ at or after where they were looked for, and where the stretches end
        let (mut line, mut close, mut until) = (0, 0, 0);
        let find = |from: usize, mark: &str| {
            let rest = text.get(from..).unwrap_or_default();
            let at = rest.windows(mark.len()).position(|w| w == mark.as_bytes());
            at.map_or(text.len(), |i| from + i)
        };
        for (i, &b) in text.iter().enumerate() {
            if b == b'/' {
                match text.get(i + 1) {
                    Some(b'/') => {
                        if line <= i {
                            line = find(i, "\n");
                        }
                        until = until.max(line);
                    }
                    Some(b'*') => {
                        if close < i + 2 {
                            close = find(i + 2, "*/");
                        }
                        until = until.max(close + 2);
                    }
                    _ => {}
                }
            }
            count(&mut high, b);
            if i >= until {
                count(&mut low, b);
            }
        }
        let marker = |b: u8| {
            high[(b - b'!') as usize] >= 7 && text.windows(7).any(|w| w.iter().all(|x| *x == b))
        };
        (!b"<=>|".iter().any(|b| marker(*b))).then(|| Extent::new(low, high, name))
    }

    /// Of the tokens of a parsed body.
    pub(super) fn of_tokens(tokens: &[String], name: &str) -> Extent {
        let mut all = [0; 94];
        // split as bodies::digest joins them, so that equal digests give equal counts
        for t in tokens.iter().flat_map(|t| t.split('\0')) {
            let t = match t.strip_prefix('\u{1}') {
                Some("name") => name,
                Some(_) => continue,
                None => t,
            };
            t.bytes().for_each(|b| count(&mut all, b));
        }
        Extent::new(all, all, name)
    }

    fn new(low: Counts, high: Counts, name: &str) -> Extent {
        let mut n = [0; 94];
        name.bytes().for_each(|b| count(&mut n, b));
        Extent { low, high, name: n }
    }

    fn exact(&self) -> bool {
        self.low == self.high
    }

    /// Whether the bounds of two functions meet, their names left out (named) or not.
    fn meets(&self, o: &Extent, named: bool) -> bool {
        let k = i32::from(named);
        let within = |a: &Extent, b: &Extent| {
            (0..94).all(|c| a.low[c] - k * a.name[c] <= b.high[c] - k * b.name[c])
        };
        within(self, o) && within(o, self)
    }
}

/// Where each line of a text starts, in the coordinates of the index: TypeScript also ends one at a lone \r, U+2028 and
/// U+2029.
pub(crate) fn line_starts(language: Option<&str>, text: &str) -> Vec<usize> {
    let script = is_typescript_family(language);
    let bytes = text.as_bytes();
    let mut starts = vec![0];
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\n' => starts.push(i + 1),
            b'\r' if script && bytes.get(i + 1) != Some(&b'\n') => starts.push(i + 1),
            0xE2 if script && matches!(bytes.get(i + 1..i + 3), Some([0x80, 0xA8 | 0xA9])) => {
                starts.push(i + 3);
            }
            _ => {}
        }
    }
    starts
}

/// The text of a range (1-based lines and UTF-16 columns); None when it does not fit the text, or when finding a column
/// far into a line would cost the length of the line for each function.
fn text_of<'t>(text: &'t str, ascii: bool, starts: &[usize], r: &Range) -> Option<&'t str> {
    const FAR: usize = 4096;
    let at = |line: i64, col: i64| {
        let from = *starts.get(usize::try_from(line - 1).ok()?)?;
        let col = usize::try_from(col - 1).ok()?;
        if ascii {
            return Some(from + col);
        }
        let mut left = Some(col).filter(|c| *c < FAR)?;
        let mut chars = text[from..].chars();
        while left > 0 {
            left = left.checked_sub(chars.next()?.len_utf16())?;
        }
        Some(text.len() - chars.as_str().len())
    };
    text.get(at(r.start_line, r.start_col)?..at(r.end_line, r.end_col)?)
}

/// The text and the extent of each function symbol of a file; None when they are not told from the text (a language
/// whose comments are not // and /*, a range that is not one function's), so that the file is parsed.
pub(crate) fn extents<'t>(
    language: &str,
    text: &'t str,
    functions: &[&SymbolFact],
) -> Option<Vec<(&'t str, Extent)>> {
    // a text with a byte order mark, or with a character bodies marks its tokens with, is left to the parser
    if !(language == "go" || is_typescript_family(Some(language)))
        || text.starts_with('\u{feff}')
        || text.contains(['\0', '\u{1}'])
    {
        return None;
    }
    let mut seen = HashSet::new();
    let starts = line_starts(Some(language), text);
    let ascii = text.is_ascii();
    functions
        .iter()
        .map(|s| {
            if !seen.insert((s.range.start_line, s.range.start_col)) {
                return None;
            }
            let own = text_of(text, ascii, &starts, &s.range)?;
            Some((own, Extent::of_text(own, &s.name)?))
        })
        .collect()
}

/// Characters code is full of and comments seldom hold.
const CODE: [u8; 10] = *b"{}[]=;+&|!";

/// Whether each function may have the body of another.
pub(crate) fn shared(all: &[Extent]) -> Vec<bool> {
    /// Comparisons per function past which parsing every function is faster.
    const MOST: usize = 128;
    let mut out = vec![false; all.len()];
    for named in [false, true] {
        let k = i32::from(named);
        // exact bounds meet only when they are equal
        let mut first: HashMap<Counts, usize> = HashMap::new();
        for (i, e) in all.iter().enumerate().filter(|(_, e)| e.exact()) {
            let mut key = e.low;
            key.iter_mut().zip(e.name).for_each(|(c, n)| *c -= k * n);
            if let Some(o) = first.get(&key) {
                (out[i], out[*o]) = (true, true);
            } else {
                first.insert(key, i);
            }
        }
        // so do bounds that are exact in CODE, there: such functions are compared within their group
        let code = |e: &Extent| {
            let at = CODE.map(|b| (b - b'!') as usize);
            at.iter()
                .all(|c| e.low[*c] == e.high[*c])
                .then(|| at.map(|c| e.low[c] - k * e.name[c]))
        };
        let codes: Vec<Option<[i32; CODE.len()]>> = all.iter().map(code).collect();
        let mut alike: HashMap<[i32; CODE.len()], Vec<usize>> = HashMap::new();
        for (i, c) in codes.iter().enumerate() {
            if let Some(c) = c {
                alike.entry(*c).or_default().push(i);
            }
        }
        // the others are compared by length: of two whose lengths can be equal, the longer least length lies between the
        // least and the greatest of the other
        let length =
            |of: &Counts, i: usize| of.iter().zip(all[i].name).map(|(c, n)| c - k * n).sum();
        let least: Vec<i32> = (0..all.len()).map(|i| length(&all[i].low, i)).collect();
        let mut every: Vec<usize> = (0..all.len()).collect();
        every.sort_by_key(|i| least[*i]);
        let open: Vec<usize> = every
            .iter()
            .copied()
            .filter(|i| codes[*i].is_none())
            .collect();
        let near = |i: usize| {
            let (group, among) = match &codes[i] {
                Some(c) => (alike[c].as_slice(), &open),
                None => (&[][..], &every),
            };
            let most = length(&all[i].high, i);
            let from = among.partition_point(|j| least[*j] < least[i]);
            let to = among.partition_point(|j| least[*j] <= most);
            (group, &among[from..to])
        };
        let loose: Vec<usize> = (0..all.len()).filter(|i| !all[*i].exact()).collect();
        let work = |i: &usize| {
            let (group, among) = near(*i);
            group.len() + among.len()
        };
        if loose.iter().map(work).sum::<usize>() > all.len() * MOST {
            return vec![true; all.len()];
        }
        for i in loose {
            let (group, among) = near(i);
            for &j in group.iter().chain(among) {
                if i != j && !(out[i] && out[j]) && all[i].meets(&all[j], named) {
                    (out[i], out[j]) = (true, true);
                }
            }
        }
    }
    out
}
