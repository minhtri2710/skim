//! yaml 2.9.1 errors.js and parse/line-counter.js.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct YamlError {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    pub pos: [usize; 2],
}

/// 1-based line and column of an offset, as LineCounter.linePos computes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinePos {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug, Default)]
pub struct LineCounter {
    pub line_starts: Vec<usize>,
}

impl LineCounter {
    pub fn line_pos(&self, offset: usize) -> LinePos {
        let (mut low, mut high) = (0usize, self.line_starts.len());
        while low < high {
            let mid = (low + high) >> 1;
            if self.line_starts[mid] < offset {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if self.line_starts.get(low) == Some(&offset) {
            return LinePos {
                line: low + 1,
                col: 1,
            };
        }
        if low == 0 {
            return LinePos {
                line: 0,
                col: offset,
            };
        }
        let start = self.line_starts[low - 1];
        LinePos {
            line: low,
            col: offset - start + 1,
        }
    }
}

fn substring(src: &[u16], a: usize, b: Option<usize>) -> Vec<u16> {
    let len = src.len();
    let a = a.min(len);
    let b = b.unwrap_or(len).min(len);
    let (s, e) = if a <= b { (a, b) } else { (b, a) };
    src[s..e].to_vec()
}

fn u(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// prettifyError(src, lc)(error)
pub fn prettify(err: &mut YamlError, src: &[u16], lc: &LineCounter) {
    let lp0 = lc.line_pos(err.pos[0]);
    let lp1 = lc.line_pos(err.pos[1]);
    let LinePos { line, col } = lp0;
    err.message
        .push_str(&format!(" at line {line}, column {col}"));
    let mut ci = col as isize - 1;
    let ls = |i: isize| -> Option<usize> {
        if i < 0 {
            None
        } else {
            lc.line_starts.get(i as usize).copied()
        }
    };
    // substring(undefined, x) treats undefined as 0
    let mut line_str = substring(src, ls(line as isize - 1).unwrap_or(0), ls(line as isize));
    while matches!(line_str.last(), Some(0x0A | 0x0D)) {
        line_str.pop();
    }
    if ci >= 60 && line_str.len() > 80 {
        let trim_start = (ci - 39).min(line_str.len() as isize - 79);
        let mut s = u("…");
        s.extend(substring(&line_str, trim_start.max(0) as usize, None));
        line_str = s;
        ci -= trim_start - 1;
    }
    if line_str.len() > 80 {
        let mut s = substring(&line_str, 0, Some(79));
        s.extend(u("…"));
        line_str = s;
    }
    let head = substring(&line_str, 0, Some(ci.max(0) as usize));
    if line > 1 && head.iter().all(|&c| c == 0x20) {
        let mut prev = substring(
            src,
            ls(line as isize - 2).unwrap_or(0),
            ls(line as isize - 1),
        );
        if prev.len() > 80 {
            prev = substring(&prev, 0, Some(79));
            prev.extend(u("…\n"));
        }
        prev.extend(line_str);
        line_str = prev;
    }
    if line_str.iter().any(|&c| c != 0x20) {
        let mut count: isize = 1;
        if lp1.line == line && lp1.col > col {
            count = 1.max((lp1.col as isize - col as isize).min(80 - ci));
        }
        let pointer = format!(
            "{}{}",
            " ".repeat(ci.max(0) as usize),
            "^".repeat(count.max(0) as usize)
        );
        err.message.push_str(&format!(
            ":\n\n{}\n{pointer}\n",
            String::from_utf16_lossy(&line_str)
        ));
    }
}
