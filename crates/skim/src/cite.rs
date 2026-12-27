//! The one reader of source text for answers. A file's lines are shown only from one read of it that stays inside its
//! project and, for an indexed file, whose sha256 equals the content hash of the index snapshot the answer's facts come
//! from: a file changed since (or while) it was indexed is stale, never shown as if it were the indexed text.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::rc::Rc;

use crate::error::{Error, Result};
use crate::nav::files::MAX_TEXT_BYTES;
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::model::{SymbolFact, sha256};
use skim_core::output::packet::{Basis, Citation};

/// One verified read of a file: its text, its lines and what they were read from. lines are the index's line
/// coordinates: a text ending in a newline has an empty last line, which a symbol's range may end on.
pub struct Text {
    pub text: String,
    pub lines: Vec<String>,
    pub basis: Basis,
}

impl Text {
    /// The lines a file view shows: without the empty line after a final newline.
    pub fn content_lines(&self) -> &[String] {
        match self.lines.split_last() {
            Some((last, rest)) if last.is_empty() && !rest.is_empty() => rest,
            _ => &self.lines,
        }
    }
}

/// The error of a file whose text is not the one the index snapshot holds.
pub fn stale(file: &str, why: &str) -> Error {
    Error::Stale(format!(
        "status: stale: {file} {why}; nothing from it is shown: run the command again"
    ))
}

/// Verified source text of one workspace for one read snapshot of its index; each file is verified once.
pub struct Sources<'a> {
    ws: &'a Workspace,
    store: &'a Store,
    generation: OnceCell<u64>,
    read: RefCell<HashMap<String, Rc<Text>>>,
}

impl<'a> Sources<'a> {
    pub fn new(ws: &'a Workspace, store: &'a Store) -> Self {
        Sources {
            ws,
            store,
            generation: OnceCell::new(),
            read: RefCell::default(),
        }
    }

    fn generation(&self) -> Result<u64> {
        if let Some(g) = self.generation.get() {
            return Ok(*g);
        }
        let g = self
            .store
            .meta("generation")?
            .and_then(|g| g.parse().ok())
            .unwrap_or(0);
        Ok(*self.generation.get_or_init(|| g))
    }

    /// The content hash the index holds for a file; None when the file is not indexed.
    pub fn indexed_hash(&self, file: &str) -> Result<Option<String>> {
        Ok(self.store.get_file(file)?.map(|f| f.content_hash))
    }

    /// The bytes of a workspace file, read once from inside its project: a path that resolves outside the project
    /// (a symbolic link out of it) is never read, and the file opened is the resolved one (never a link). Only a
    /// regular file is read; None when it is larger than most bytes.
    fn bytes(&self, file: &str, most: u64) -> Result<Option<Vec<u8>>> {
        let project = self
            .ws
            .project_of(file)
            .ok_or_else(|| Error::Target(format!("no workspace project owns {file}")))?;
        let abs = project.abs_path(&file[project.prefix.len()..]);
        let real = std::fs::canonicalize(&abs).map_err(|_| stale(file, "cannot be read"))?;
        if !real.starts_with(Path::new(&project.root)) {
            return Err(Error::Target(format!(
                "status: unavailable: {file} resolves outside its project: nothing from it is shown"
            )));
        }
        let unreadable = |_| stale(file, "cannot be read");
        // NONBLOCK: opening a FIFO would wait for a writer
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&real)
            .map_err(unreadable)?;
        let meta = f.metadata().map_err(unreadable)?;
        if !meta.is_file() {
            return Err(stale(file, "is not a regular file"));
        }
        if meta.len() > most {
            return Ok(None);
        }
        // the file may grow while it is read
        let mut buf = Vec::new();
        f.take(most.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(unreadable)?;
        Ok((buf.len() as u64 <= most).then_some(buf))
    }

    /// The text of a workspace file as read once, unverified, for a scan that shows nothing of a file before verify()
    /// accepts the same text; None for a binary (contains NUL) or too large file.
    pub fn scan(&self, file: &str) -> Result<Option<String>> {
        if let Some(t) = self.read.borrow().get(file) {
            return Ok(Some(t.text.clone()));
        }
        Ok(self
            .bytes(file, MAX_TEXT_BYTES)?
            .filter(|b| !b.contains(&0))
            .map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// A text read of a file, accepted when the index holds the same text for it (or does not hold the file).
    pub fn verify(&self, file: &str, text: String) -> Result<Rc<Text>> {
        if let Some(t) = self.read.borrow().get(file) {
            return Ok(t.clone());
        }
        let hash = sha256(&text);
        let basis = match self.indexed_hash(file)? {
            Some(want) if want != hash => return Err(stale(file, "changed since it was indexed")),
            Some(_) => Basis::Indexed {
                generation: self.generation()?,
                source_hash: hash,
            },
            None => Basis::Read { source_hash: hash },
        };
        let text = Rc::new(Text {
            lines: lines_of(file, &text),
            text,
            basis,
        });
        self.read
            .borrow_mut()
            .insert(file.to_string(), text.clone());
        Ok(text)
    }

    /// The verified text of any workspace file; None for a binary or too large file.
    pub fn text(&self, file: &str) -> Result<Option<Rc<Text>>> {
        match self.scan(file)? {
            Some(t) => self.verify(file, t).map(Some),
            None => Ok(None),
        }
    }

    /// The text of an indexed file, equal to the text the index holds.
    pub fn indexed(&self, file: &str) -> Result<Rc<Text>> {
        // verified once: a later read of the file could not change the answer
        if let Some(t) = self.read.borrow().get(file)
            && matches!(t.basis, Basis::Indexed { .. })
        {
            return Ok(t.clone());
        }
        if self.indexed_hash(file)?.is_none() {
            return Err(stale(file, "is not in the index"));
        }
        // the index has no size limit, so its files are read whole
        let bytes = self.bytes(file, u64::MAX)?.expect("no limit");
        self.verify(file, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Checks that the verified text of a symbol's file declares it where the index places it: its range lies in the
    /// text and holds its name (a callback named for its line starts on that line). Facts placed elsewhere, from an index
    /// whose file hashes still match, are not the text: nothing of them is shown or supported.
    pub fn declares(&self, symbol: &SymbolFact) -> Result<()> {
        if symbol.name == skim_core::model::MODULE_NAME {
            return Ok(());
        }
        let text = self.indexed(&symbol.file)?;
        let (start, end) = (symbol.range.start_line, symbol.range.end_line);
        let inside = 1 <= start && start <= end && end as usize <= text.lines.len();
        let named = inside
            && match symbol.name.strip_prefix("callback@") {
                Some(line) => line.parse() == Ok(start),
                None => text.lines[start as usize - 1..end as usize]
                    .iter()
                    .any(|l| l.contains(&symbol.name)),
            };
        if named {
            return Ok(());
        }
        Err(Error::Other(format!(
            "status: contradicted: the index places {} at {}:{start}-{end}, where the text does not declare it; nothing of it is shown: re-index",
            crate::slice::target::display_target(&symbol.id),
            symbol.file
        )))
    }

    /// Lines start..=end of an indexed file (end cut to its last line), verified.
    pub fn cite(&self, file: &str, start: usize, end: usize) -> Result<Citation> {
        Ok(citation(file, &*self.indexed(file)?, start, end))
    }

    /// One line of an indexed file, verified; "" past its end.
    pub fn line(&self, file: &str, n: usize) -> Result<String> {
        Ok(self
            .indexed(file)?
            .lines
            .get(n.wrapping_sub(1))
            .cloned()
            .unwrap_or_default())
    }
}

/// The lines of a file's text in the coordinates its index facts use: the TypeScript compiler, which reads TS and JS,
/// ends a line at every ECMAScript line terminator (\n, \r\n, a lone \r, U+2028, U+2029); tree-sitter and the other
/// readers end one at \n (with the \r before it).
pub fn lines_of(file: &str, text: &str) -> Vec<String> {
    if !crate::lang::is_typescript_family(crate::lang::language_of(file)) {
        return skim_core::re!(r"\r?\n")
            .split(text)
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
    }
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(['\n', '\r', '\u{2028}', '\u{2029}']) {
        out.push(rest[..i].to_string());
        let c = rest[i..].chars().next().expect("a terminator");
        let len = if rest[i..].starts_with("\r\n") {
            2
        } else {
            c.len_utf8()
        };
        rest = &rest[i + len..];
    }
    out.push(rest.to_string());
    out
}

/// Lines start..=end of a verified text (end cut to its last line) as a citation.
pub fn citation(file: &str, text: &Text, start: usize, end: usize) -> Citation {
    let start = start.max(1);
    let end = end.min(text.lines.len());
    let lines = if start <= end {
        text.lines[start - 1..end].to_vec()
    } else {
        Vec::new()
    };
    Citation::new(file, start, lines, text.basis.clone())
}

#[cfg(test)]
#[path = "cite/tests.rs"]
mod tests;
