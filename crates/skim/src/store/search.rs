//! Ranked symbol search: the words the search table indexes and a query matches, the doc comment above a
//! declaration, and the call-graph prior that orders symbols of equal text relevance.

/// Most distinct words of a query the text match uses.
pub const MAX_QUERY_WORDS: usize = 32;
/// Most characters of comment text read above a declaration, and most words of it indexed.
const MAX_DOC_CHARS: usize = 2000;
const MAX_DOC_WORDS: usize = 300;
/// Most lines read above a declaration for its comment and below its header for a Python docstring.
const MAX_DOC_LINES: usize = 60;
/// Prior: PageRank with this damping and iteration count, uniform teleport and dangling rank.
pub const DAMPING: f64 = 0.85;
pub const ITERATIONS: usize = 50;

/// Latin letters with diacritics (Vietnamese and Western European ones included) by the base letter they fold to,
/// case kept: the precomposed forms Unicode decomposes into a base and combining marks, and đ, ø, ł, which it does
/// not (SQLite's remove_diacritics folds neither).
const FOLDS: [(&str, char); 50] = [
    ("ÀÁÂÃÄÅĀĂĄǍǞǠǺȀȂȦḀẠẢẤẦẨẪẬẮẰẲẴẶ", 'A'),
    ("ḂḄḆ", 'B'),
    ("ÇĆĈĊČḈ", 'C'),
    ("ĎḊḌḎḐḒĐ", 'D'),
    ("ÈÉÊËĒĔĖĘĚȄȆȨḔḖḘḚḜẸẺẼẾỀỂỄỆ", 'E'),
    ("Ḟ", 'F'),
    ("ĜĞĠĢǦǴḠ", 'G'),
    ("ĤȞḢḤḦḨḪ", 'H'),
    ("ÌÍÎÏĨĪĬĮİǏȈȊḬḮỈỊ", 'I'),
    ("Ĵ", 'J'),
    ("ĶǨḰḲḴ", 'K'),
    ("ĹĻĽḶḸḺḼŁ", 'L'),
    ("ḾṀṂ", 'M'),
    ("ÑŃŅŇǸṄṆṈṊ", 'N'),
    ("ÒÓÔÕÖŌŎŐƠǑǪǬȌȎȪȬȮȰṌṎṐṒỌỎỐỒỔỖỘỚỜỞỠỢØ", 'O'),
    ("ṔṖ", 'P'),
    ("ŔŖŘȐȒṘṚṜṞ", 'R'),
    ("ŚŜŞŠȘṠṢṤṦṨ", 'S'),
    ("ŢŤȚṪṬṮṰ", 'T'),
    ("ÙÚÛÜŨŪŬŮŰŲƯǓǕǗǙǛȔȖṲṴṶṸṺỤỦỨỪỬỮỰ", 'U'),
    ("ṼṾ", 'V'),
    ("ŴẀẂẄẆẈ", 'W'),
    ("ẊẌ", 'X'),
    ("ÝŶŸȲẎỲỴỶỸ", 'Y'),
    ("ŹŻŽẐẒẔ", 'Z'),
    ("àáâãäåāăąǎǟǡǻȁȃȧḁạảấầẩẫậắằẳẵặ", 'a'),
    ("ḃḅḇ", 'b'),
    ("çćĉċčḉ", 'c'),
    ("ďḋḍḏḑḓđ", 'd'),
    ("èéêëēĕėęěȅȇȩḕḗḙḛḝẹẻẽếềểễệ", 'e'),
    ("ḟ", 'f'),
    ("ĝğġģǧǵḡ", 'g'),
    ("ĥȟḣḥḧḩḫẖ", 'h'),
    ("ìíîïĩīĭįǐȉȋḭḯỉị", 'i'),
    ("ĵǰ", 'j'),
    ("ķǩḱḳḵ", 'k'),
    ("ĺļľḷḹḻḽł", 'l'),
    ("ḿṁṃ", 'm'),
    ("ñńņňǹṅṇṉṋ", 'n'),
    ("òóôõöōŏőơǒǫǭȍȏȫȭȯȱṍṏṑṓọỏốồổỗộớờởỡợø", 'o'),
    ("ṕṗ", 'p'),
    ("ŕŗřȑȓṙṛṝṟ", 'r'),
    ("śŝşšșṡṣṥṧṩ", 's'),
    ("ţťțṫṭṯṱẗ", 't'),
    ("ùúûüũūŭůűųưǔǖǘǚǜȕȗṳṵṷṹṻụủứừửữự", 'u'),
    ("ṽṿ", 'v'),
    ("ŵẁẃẅẇẉẘ", 'w'),
    ("ẋẍ", 'x'),
    ("ýÿŷȳẏẙỳỵỷỹ", 'y'),
    ("źżžẑẓẕ", 'z'),
];

/// The text with the diacritics of Latin letters stripped (FOLDS) and combining diacritical marks (U+0300-U+036F)
/// dropped, case kept: "calcular_interés" and "Đơn hàng" fold to "calcular_interes" and "Don hang". Other text is
/// unchanged.
pub fn fold(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_ascii() {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(
        text.chars()
            .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
            .map(|c| {
                if c.is_ascii() {
                    return c;
                }
                FOLDS
                    .iter()
                    .find(|(letters, _)| letters.contains(c))
                    .map_or(c, |(_, base)| *base)
            })
            .collect(),
    )
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ac00}'..='\u{d7af}')
}

/// Lowercased words of text: runs of letters and digits, split at case changes (camelCase, HTTPServer) and each CJK
/// character a word of its own, so "getSignedURL", "get_signed_url" and "get signed url" have the same words.
pub fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut run: Vec<char> = Vec::new();
    for c in text.chars() {
        if c.is_alphanumeric() && !is_cjk(c) {
            run.push(c);
            continue;
        }
        split_case(&run, &mut out);
        run.clear();
        if is_cjk(c) {
            out.push(c.to_lowercase().collect());
        }
    }
    split_case(&run, &mut out);
    out
}

fn split_case(run: &[char], out: &mut Vec<String>) {
    let lower = |w: &[char]| w.iter().flat_map(|c| c.to_lowercase()).collect::<String>();
    let mut start = 0;
    for i in 1..run.len() {
        let (prev, c) = (run[i - 1], run[i]);
        let next_lower = run.get(i + 1).is_some_and(|n| n.is_lowercase());
        if c.is_uppercase()
            && (prev.is_lowercase() || prev.is_numeric() || (prev.is_uppercase() && next_lower))
        {
            out.push(lower(&run[start..i]));
            start = i;
        }
    }
    if start < run.len() {
        out.push(lower(&run[start..]));
    }
}

/// The FTS5 query of a search: its distinct words, each a quoted string. Quoting keeps every word a term, so no query
/// text is FTS5 syntax. A query without whitespace names one identifier, so all its words must match ("watchProbe0"
/// is not "watchProbe1"); words separated by whitespace are a description, any of which may match. None when the
/// query has no words.
pub fn match_expression(query: &str) -> Option<String> {
    let join = if query.trim().contains(char::is_whitespace) {
        " OR "
    } else {
        " AND "
    };
    let distinct = query_words(query);
    (!distinct.is_empty()).then(|| {
        distinct
            .iter()
            .map(|w| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(join)
    })
}

/// The columns of a symbol's search row: name (its words and the whole lowercased name), scope (the words of its
/// container and file), signature and doc words.
pub fn text_row(id: &str, name: &str, file: &str, signature: &str, doc: &str) -> [String; 4] {
    let qualified = id.split_once('#').map_or("", |(_, q)| q);
    let container = qualified.rsplit_once('.').map_or("", |(c, _)| c);
    let mut name_words = words(name);
    let whole = skim_core::js::to_lower(name);
    if !name_words.contains(&whole) && !whole.is_empty() {
        name_words.push(whole);
    }
    let mut scope = words(container);
    scope.extend(words(file));
    [
        name_words.join(" "),
        scope.join(" "),
        words(signature).join(" "),
        words(doc)
            .into_iter()
            .take(MAX_DOC_WORDS)
            .collect::<Vec<_>>()
            .join(" "),
    ]
}

/// The comment of a declaration on lines start_line..=end_line (1-based) of a file: the comment lines directly above
/// it, past attribute and decorator lines, and for Python the docstring after its header. Bounded; "" when none.
pub fn doc_comment(lines: &[&str], start_line: i64, end_line: i64, lang: &str) -> String {
    let hash = matches!(lang, "python" | "ruby" | "bash" | "php");
    let comment = |t: &str| {
        t.starts_with("//")
            || t.starts_with("/*")
            || t.starts_with('*')
            || t.ends_with("*/")
            || (hash && t.starts_with('#'))
            || (lang == "sql" && t.starts_with("--"))
    };
    let attribute = |t: &str| t.starts_with('@') || t.starts_with("#[");
    let mut above: Vec<&str> = Vec::new();
    let mut chars = 0;
    let mut i = start_line - 1;
    while i >= 1 && above.len() < MAX_DOC_LINES && chars < MAX_DOC_CHARS {
        let t = lines.get(i as usize - 1).map_or("", |l| l.trim());
        if comment(t) {
            above.push(t);
            chars += t.len();
        } else if !(above.is_empty() && attribute(t)) {
            break;
        }
        i -= 1;
    }
    above.reverse();
    let python = if lang == "python" {
        docstring(lines, start_line, end_line)
    } else {
        String::new()
    };
    if !python.is_empty() {
        above.push(&python);
    }
    let mut doc = above.join("\n");
    let mut end = doc.len().min(MAX_DOC_CHARS);
    while !doc.is_char_boundary(end) {
        end -= 1;
    }
    doc.truncate(end);
    doc
}

/// The docstring after the header of a Python def or class on lines start_line..=end_line.
fn docstring(lines: &[&str], start_line: i64, end_line: i64) -> String {
    let from = (start_line.max(1) - 1) as usize;
    let to = (end_line.max(start_line) as usize)
        .min(lines.len())
        .min(from + MAX_DOC_LINES);
    let Some(header) = (from..to).find(|&j| lines[j].trim_end().ends_with(':')) else {
        return String::new();
    };
    let Some(first) = lines.get(header + 1).map(|l| l.trim()) else {
        return String::new();
    };
    let Some(quote) = ["\"\"\"", "'''", "\"", "'"]
        .into_iter()
        .find(|q| first.starts_with(q))
    else {
        return String::new();
    };
    // the string literal ends at its closing delimiter: what follows it on that line (a comment, code) and the lines
    // after it are not documentation; a single-quoted literal is one line
    if let Some(end) = closing(&first[quote.len()..], quote) {
        return first[..quote.len() + end].to_string();
    }
    let mut out = vec![first];
    if quote.len() == 3 {
        for l in lines.iter().take(to).skip(header + 2) {
            let l = l.trim();
            if let Some(end) = closing(l, quote) {
                out.push(&l[..end]);
                break;
            }
            out.push(l);
        }
    }
    out.join("\n")
}

/// The byte offset just past the first unescaped quote in s, or None when s does not close the literal.
fn closing(s: &str, quote: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
        } else if b[i..].starts_with(quote.as_bytes()) {
            return Some(i + quote.len());
        } else {
            i += 1;
        }
    }
    None
}

/// How a document matched a query (rank_documents).
#[derive(Clone, Debug, PartialEq)]
pub struct DocMatch {
    /// BM25 relevance with the column weights, higher is better.
    pub score: f64,
    /// The columns a query word is in.
    pub columns: [bool; 4],
    /// The query words found in the document, in query order.
    pub words: Vec<String>,
    /// How many of them are in the key columns (the first key_columns).
    pub key_words: usize,
}

/// BM25 over a small set of four-column documents (the words of each column, as `words` gives them), with the
/// tokenizer of symbol_text, in a private in-memory FTS5 table: for each document, how it matches the query (any of its
/// first MAX_QUERY_WORDS distinct words; a word of three or more characters also matches as a prefix, so "auth" finds
/// "authorize"), or None. 5 + 2 * MAX_QUERY_WORDS queries at most, whatever the documents; the second value counts them.
pub fn rank_documents(
    docs: &[[String; 4]],
    weights: [f64; 4],
    key_columns: usize,
    query: &str,
) -> rusqlite::Result<(Vec<Option<DocMatch>>, usize)> {
    let mut out: Vec<Option<DocMatch>> = vec![None; docs.len()];
    let terms: Vec<String> = query_words(query);
    if terms.is_empty() || docs.is_empty() {
        return Ok((out, 0));
    }
    let term = |w: &str| {
        if w.chars().count() >= 3 {
            format!("\"{w}\"*")
        } else {
            format!("\"{w}\"")
        }
    };
    let any = terms
        .iter()
        .map(|w| term(w))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut queries = 1;
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE VIRTUAL TABLE d USING fts5(c0, c1, c2, c3, tokenize = 'porter unicode61 remove_diacritics 2')",
    )?;
    {
        let mut st =
            db.prepare("INSERT INTO d (rowid, c0, c1, c2, c3) VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for (i, d) in docs.iter().enumerate() {
            st.execute(rusqlite::params![i as i64, d[0], d[1], d[2], d[3]])?;
        }
    }
    let [a, b, c, e] = weights;
    let mut st = db.prepare(&format!(
        "SELECT rowid, bm25(d, {a}, {b}, {c}, {e}) FROM d WHERE d MATCH ?1"
    ))?;
    let mut rows = st.query([&any])?;
    while let Some(r) = rows.next()? {
        let i = r.get::<_, i64>(0)? as usize;
        out[i] = Some(DocMatch {
            score: -r.get::<_, f64>(1)?,
            columns: [false; 4],
            words: Vec::new(),
            key_words: 0,
        });
    }
    let mut st = db.prepare("SELECT rowid FROM d WHERE d MATCH ?1")?;
    for col in 0..4 {
        queries += 1;
        for i in st
            .query_map([format!("c{col} : ({any})")], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
        {
            if let Some(m) = &mut out[i as usize] {
                m.columns[col] = true;
            }
        }
    }
    for w in &terms {
        queries += 1;
        for i in st
            .query_map([term(w)], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
        {
            if let Some(m) = &mut out[i as usize] {
                m.words.push(w.clone());
            }
        }
        queries += 1;
        let keys = (0..key_columns.min(4))
            .map(|k| format!("c{k}"))
            .collect::<Vec<_>>()
            .join(" ");
        for i in st
            .query_map([format!("{{{keys}}} : {}", term(w))], |r| {
                r.get::<_, i64>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        {
            if let Some(m) = &mut out[i as usize] {
                m.key_words += 1;
            }
        }
    }
    Ok((out, queries))
}

/// The distinct words of a query, at most MAX_QUERY_WORDS, in order.
pub fn query_words(query: &str) -> Vec<String> {
    let mut distinct: Vec<String> = Vec::new();
    for w in words(query) {
        if distinct.len() == MAX_QUERY_WORDS {
            break;
        }
        if !distinct.contains(&w) {
            distinct.push(w);
        }
    }
    distinct
}

/// round(ln(PageRank * n), 3) of n nodes over the distinct directed edges other than self-loops: a node of average
/// rank has prior 0.
/// The result depends only on the nodes' order and the edge set, so an index that stores the same facts has the same priors.
pub fn priors(n: usize, edges: &[(usize, usize)]) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(from, to) in edges {
        if from != to {
            out[from].push(to);
        }
    }
    for o in &mut out {
        o.sort_unstable();
        o.dedup();
    }
    let size = n as f64;
    let mut rank = vec![1.0 / size; n];
    for _ in 0..ITERATIONS {
        let dangling: f64 = (0..n).filter(|&i| out[i].is_empty()).map(|i| rank[i]).sum();
        let base = (1.0 - DAMPING) / size + DAMPING * dangling / size;
        let mut next = vec![base; n];
        for (i, o) in out.iter().enumerate() {
            if o.is_empty() {
                continue;
            }
            let share = DAMPING * rank[i] / o.len() as f64;
            for &to in o {
                next[to] += share;
            }
        }
        rank = next;
    }
    rank.iter()
        .map(|r| ((r * size).ln() * 1000.0).round() / 1000.0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_identifiers_unicode_and_punctuation_alike() {
        assert_eq!(words("getSignedURL"), ["get", "signed", "url"]);
        assert_eq!(words("HTTPServer2Go"), ["http", "server2", "go"]);
        assert_eq!(words("get_signed_url"), words("get signed-url!"));
        assert_eq!(words("xóaTệp"), ["xóa", "tệp"]);
        assert_eq!(words("tính_tổng"), ["tính", "tổng"]);
        assert_eq!(words("PDFに変換"), ["pdf", "に", "変", "換"]);
        assert_eq!(
            words("\"a\" AND (b*) ^c NEAR/2 col:d -e"),
            ["a", "and", "b", "c", "near", "2", "col", "d", "e"]
        );
        assert!(words("* ? [ % _ -- \"").is_empty());
    }

    #[test]
    fn fold_strips_latin_diacritics_only() {
        for (text, want) in [
            ("calcular_interés", "calcular_interes"),
            ("Đơn_hàng_đã_đặt", "Don_hang_da_dat"),
            ("tính_tổng_ưu_tiên", "tinh_tong_uu_tien"),
            ("año_niño_ÁÉÍÓÚÜÑ", "ano_nino_AEIOUUN"),
            ("Größe_øł", "Große_ol"),
            ("e\u{301}xito", "exito"),
            ("月次報告", "月次報告"),
            ("plain_ascii", "plain_ascii"),
        ] {
            assert_eq!(fold(text), want, "{text}");
        }
        assert!(matches!(fold("ascii"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn match_expressions_quote_distinct_words_and_ignore_syntax() {
        assert_eq!(
            match_expression("Delete delete \"object\" OR*").as_deref(),
            Some("\"delete\" OR \"object\" OR \"or\"")
        );
        assert_eq!(
            match_expression(" watchProbe0 ").as_deref(),
            Some("\"watch\" AND \"probe0\"")
        );
        assert_eq!(match_expression("*:^-"), None);
        let many: String = (0..100).map(|i| format!("w{i} ")).collect();
        assert_eq!(
            match_expression(&many).unwrap().matches(" OR ").count(),
            MAX_QUERY_WORDS - 1
        );
    }

    #[test]
    fn doc_comments_take_the_attached_comment_past_attributes_and_python_docstrings() {
        let ts = [
            "// unrelated",
            "",
            "/**",
            " * Ping half.",
            " */",
            "@Decorated()",
            "export function ping() {}",
        ];
        assert_eq!(
            doc_comment(&ts, 7, 7, "typescript"),
            "/**\n* Ping half.\n*/"
        );
        let rs = ["/// Drops the oldest.", "#[inline]", "pub fn evict() {}"];
        assert_eq!(doc_comment(&rs, 3, 3, "rust"), "/// Drops the oldest.");
        let c = ["#include <x.h>", "int main() {}"];
        assert_eq!(doc_comment(&c, 2, 2, "c"), "");
        let py = [
            "# helper",
            "def f(a,",
            "      b):",
            "    \"\"\"Sum a",
            "    and b.\"\"\"",
            "    return a",
        ];
        assert_eq!(
            doc_comment(&py, 2, 6, "python"),
            "# helper\n\"\"\"Sum a\nand b.\"\"\""
        );
        // the literal ends at its closing quotes: a trailing comment and the body after it are not the doc
        let commented = [
            "def k():",
            "    \"\"\"Real doc.\"\"\"  # trailing remark",
            "    bodyonlyterm = 1",
            "    return bodyonlyterm",
        ];
        assert_eq!(
            doc_comment(&commented, 1, 4, "python"),
            "\"\"\"Real doc.\"\"\""
        );
        let closed_late = [
            "def m():",
            "    '''Spans \\''' two",
            "    lines.''' ; tail = 1",
            "    after = 2",
        ];
        assert_eq!(
            doc_comment(&closed_late, 1, 4, "python"),
            "'''Spans \\''' two\nlines.'''"
        );
        let single = ["def n():", "    \"one line\"  # note", "    more = 1"];
        assert_eq!(doc_comment(&single, 1, 3, "python"), "\"one line\"");
        let body = ["def g():", "    return \"\"\"not a doc\"\"\""];
        assert_eq!(doc_comment(&body, 1, 2, "python"), "");
        // a header outside the symbol is not its header
        let var = ["X = 1", "def h():", "    \"doc of h\""];
        assert_eq!(doc_comment(&var, 1, 1, "python"), "");
        assert!(doc_comment(&["x"; 10], 1, 1, "go").is_empty());
    }

    #[test]
    fn priors_follow_callers_and_are_stable_on_cycles_and_ties() {
        assert!(priors(0, &[]).is_empty());
        assert_eq!(priors(3, &[]), [0.0, 0.0, 0.0]);
        // 0 and 1 call each other (a cycle), 2 calls 1: 1 ranks first, 2 last
        let p = priors(3, &[(0, 1), (1, 0), (2, 1)]);
        assert!(p[1] > p[0] && p[0] > p[2], "{p:?}");
        // a symmetric cycle ties
        let q = priors(2, &[(0, 1), (1, 0)]);
        assert_eq!(q[0], q[1]);
        // duplicates and self-loops change nothing
        assert_eq!(priors(3, &[(2, 1), (0, 1), (1, 0), (2, 1), (2, 2)]), p);
    }
}
