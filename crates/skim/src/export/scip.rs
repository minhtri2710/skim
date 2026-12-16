//! The SCIP wire format (https://github.com/sourcegraph/scip, scip.proto) written by hand: only the messages and
//! fields skim fills, with proto3 defaults omitted, so the bytes depend on the values alone.

/// scip.SymbolRole bits.
pub const ROLE_DEFINITION: i32 = 1;
pub const ROLE_IMPORT: i32 = 2;
pub const ROLE_WRITE: i32 = 4;
pub const ROLE_READ: i32 = 8;

/// scip.TextEncoding.UTF8 and scip.PositionEncoding.UTF16CodeUnitOffsetFromLineStart.
const TEXT_UTF8: u64 = 1;
const POSITION_UTF16: u64 = 2;

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    fn tag(&mut self, field: u32, wire: u8) {
        self.varint(u64::from(field) << 3 | u64::from(wire));
    }

    fn uint(&mut self, field: u32, v: u64) {
        if v != 0 {
            self.tag(field, 0);
            self.varint(v);
        }
    }

    /// An int32 is sign-extended to 64 bits on the wire.
    fn int(&mut self, field: u32, v: i32) {
        self.uint(field, i64::from(v) as u64);
    }

    fn bytes(&mut self, field: u32, v: &[u8]) {
        self.tag(field, 2);
        self.varint(v.len() as u64);
        self.0.extend_from_slice(v);
    }

    fn string(&mut self, field: u32, v: &str) {
        if !v.is_empty() {
            self.bytes(field, v.as_bytes());
        }
    }

    fn message(&mut self, field: u32, v: &Writer) {
        self.bytes(field, &v.0);
    }

    /// A packed repeated int32.
    fn packed(&mut self, field: u32, v: &[i32]) {
        if v.is_empty() {
            return;
        }
        let mut body = Writer::default();
        for x in v {
            body.varint(i64::from(*x) as u64);
        }
        self.bytes(field, &body.0);
    }
}

pub struct Occurrence {
    /// 0-based [line, start, end] or [start line, start, end line, end], columns in UTF-16 code units.
    pub range: Vec<i32>,
    pub symbol: String,
    pub roles: i32,
    pub enclosing_range: Vec<i32>,
}

pub struct Relationship {
    pub symbol: String,
    pub is_implementation: bool,
}

pub struct SymbolInformation {
    pub symbol: String,
    pub documentation: Vec<String>,
    pub relationships: Vec<Relationship>,
    /// scip.SymbolInformation.Kind
    pub kind: i32,
    pub display_name: String,
    /// The signature text, as the signature_documentation of the symbol.
    pub signature: String,
    pub language: String,
    pub enclosing_symbol: String,
}

pub struct Document {
    pub language: String,
    pub relative_path: String,
    pub occurrences: Vec<Occurrence>,
    pub symbols: Vec<SymbolInformation>,
}

pub struct Index {
    pub tool_name: String,
    pub tool_version: String,
    /// URI of the indexed root.
    pub project_root: String,
    pub documents: Vec<Document>,
}

impl Occurrence {
    fn body(&self) -> Writer {
        let mut m = Writer::default();
        m.packed(1, &self.range);
        m.string(2, &self.symbol);
        m.int(3, self.roles);
        m.packed(7, &self.enclosing_range);
        m
    }
}

impl SymbolInformation {
    fn body(&self) -> Writer {
        let mut m = Writer::default();
        m.string(1, &self.symbol);
        for d in &self.documentation {
            m.string(3, d);
        }
        for r in &self.relationships {
            let mut rel = Writer::default();
            rel.string(1, &r.symbol);
            rel.uint(3, u64::from(r.is_implementation));
            m.message(4, &rel);
        }
        m.int(5, self.kind);
        m.string(6, &self.display_name);
        if !self.signature.is_empty() {
            let mut sig = Writer::default();
            sig.string(4, &self.language);
            sig.string(5, &self.signature);
            m.message(7, &sig);
        }
        m.string(8, &self.enclosing_symbol);
        m
    }
}

impl Document {
    fn body(&self) -> Writer {
        let mut m = Writer::default();
        m.string(1, &self.relative_path);
        for o in &self.occurrences {
            m.message(2, &o.body());
        }
        for s in &self.symbols {
            m.message(3, &s.body());
        }
        m.string(4, &self.language);
        m.uint(6, POSITION_UTF16);
        m
    }
}

impl Index {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        let mut meta = Writer::default();
        let mut tool = Writer::default();
        tool.string(1, &self.tool_name);
        tool.string(2, &self.tool_version);
        meta.message(2, &tool);
        meta.string(3, &self.project_root);
        meta.uint(4, TEXT_UTF8);
        w.message(1, &meta);
        for d in &self.documents {
            w.message(2, &d.body());
        }
        w.0
    }
}
