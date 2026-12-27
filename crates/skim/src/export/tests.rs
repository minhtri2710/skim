//! The emitted bytes decoded with an independent reader of the wire format, against the indexed facts.

use std::collections::HashMap;

use crate::nav::nav_tests::indexed;
use crate::ops::Session;
use crate::tmpdir::TmpDir;

#[derive(Debug)]
enum Field {
    Varint(u64),
    Bytes(Vec<u8>),
}

fn fields(mut b: &[u8]) -> Vec<(u32, Field)> {
    let mut out = Vec::new();
    let varint = |b: &mut &[u8]| {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let byte = b[0];
            *b = &b[1..];
            v |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                return v;
            }
        }
    };
    while !b.is_empty() {
        let tag = varint(&mut b);
        let number = (tag >> 3) as u32;
        match tag & 7 {
            0 => out.push((number, Field::Varint(varint(&mut b)))),
            2 => {
                let n = varint(&mut b) as usize;
                out.push((number, Field::Bytes(b[..n].to_vec())));
                b = &b[n..];
            }
            wire => panic!("wire type {wire}"),
        }
    }
    out
}

fn messages(fs: &[(u32, Field)], number: u32) -> Vec<Vec<u8>> {
    fs.iter()
        .filter_map(|(n, f)| match f {
            Field::Bytes(b) if *n == number => Some(b.clone()),
            _ => None,
        })
        .collect()
}

fn text(fs: &[(u32, Field)], number: u32) -> String {
    messages(fs, number)
        .first()
        .map(|b| String::from_utf8(b.clone()).unwrap())
        .unwrap_or_default()
}

fn number(fs: &[(u32, Field)], n: u32) -> u64 {
    fs.iter()
        .find_map(|(k, f)| match f {
            Field::Varint(v) if *k == n => Some(*v),
            _ => None,
        })
        .unwrap_or(0)
}

fn packed(b: &[u8]) -> Vec<i32> {
    let mut b = b;
    let mut out = Vec::new();
    while !b.is_empty() {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let byte = b[0];
            b = &b[1..];
            v |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                break;
            }
        }
        out.push(v as i32);
    }
    out
}

fn session(label: &str) -> (TmpDir, Session) {
    let root = TmpDir::canonical(label);
    for (path, body) in [
        (
            "tsconfig.json",
            "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\"},\"include\":[\"src\"]}\n",
        ),
        (
            "src/lib.ts",
            "export function greet(name: string): string {\n  return \"héllo \" + name;\n}\nexport class Box {\n  open(): void {}\n}\n",
        ),
        (
            "src/main.ts",
            "import { greet, Box } from './lib';\nconst note = \"🙂\"; greet(note);\nnew Box().open();\n",
        ),
    ] {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    let (_ws, store) = indexed(root.str());
    let session = Session::new(root.str(), store).unwrap();
    (root, session)
}

#[test]
fn the_index_decodes_to_metadata_documents_definitions_and_references() {
    let (root, session) = session("scip-decode");
    let bytes = super::scip_index(&session).unwrap();
    let top = fields(&bytes);
    let meta = fields(&messages(&top, 1)[0]);
    assert_eq!(text(&fields(&messages(&meta, 2)[0]), 1), "skim");
    assert_eq!(text(&meta, 3), format!("file://{}", root.str()));
    assert_eq!(number(&meta, 4), 1, "UTF-8 text encoding");

    let docs: HashMap<String, Vec<(u32, Field)>> = messages(&top, 2)
        .iter()
        .map(|d| {
            let f = fields(d);
            (text(&f, 1), f)
        })
        .collect();
    assert!(docs.contains_key("src/lib.ts") && docs.contains_key("src/main.ts"));
    let lib = &docs["src/lib.ts"];
    assert_eq!(text(lib, 4), "TypeScript");
    assert_eq!(number(lib, 6), 2, "UTF-16 positions");

    let occurrences = |d: &Vec<(u32, Field)>| -> Vec<(Vec<i32>, String, u64)> {
        messages(d, 2)
            .iter()
            .map(|o| {
                let f = fields(o);
                (packed(&messages(&f, 1)[0]), text(&f, 2), number(&f, 3))
            })
            .collect()
    };
    let defs: Vec<_> = occurrences(lib).into_iter().filter(|o| o.2 == 1).collect();
    let def = defs
        .iter()
        .find(|o| o.1.ends_with("greet()."))
        .expect("greet is defined");
    // <manager> <package-name> <version>, each "." when empty: the root project has no name
    assert_eq!(def.1, "skim . . . src/`lib.ts`/greet().");
    assert_eq!(def.0[0], 0, "0-based line");
    assert!(defs.iter().any(|o| o.1.ends_with("Box#")));
    assert!(defs.iter().any(|o| o.1.ends_with("Box#open().")));

    let main = occurrences(&docs["src/main.ts"]);
    let refs: Vec<_> = main.iter().filter(|o| o.1.ends_with("greet().")).collect();
    assert!(
        refs.iter().any(|o| o.2 == 2),
        "an import occurrence: {main:?}"
    );
    let call = refs
        .iter()
        .find(|o| o.2 == 8)
        .expect("a read occurrence of the call");
    // the call is on line 2 after a surrogate pair: columns count UTF-16 code units
    assert_eq!(call.0[0], 1);
    let line = "const note = \"🙂\"; greet(note);";
    let want = line[..line.find("greet").unwrap()].encode_utf16().count() as i32;
    assert_eq!(call.0[1], want);

    let symbols = messages(lib, 3);
    let info: Vec<Vec<(u32, Field)>> = symbols.iter().map(|s| fields(s)).collect();
    let greet_info = info
        .iter()
        .find(|i| text(i, 1).ends_with("greet()."))
        .unwrap();
    assert_eq!(text(greet_info, 6), "greet");
    assert_eq!(number(greet_info, 5), 17, "function kind");
    let sig = fields(&messages(greet_info, 7)[0]);
    assert!(
        text(&sig, 5).contains("(name: string) => string"),
        "{}",
        text(&sig, 5)
    );
    let open = info
        .iter()
        .find(|i| text(i, 1).ends_with("Box#open()."))
        .unwrap();
    assert_eq!(
        text(open, 8),
        text(
            info.iter().find(|i| text(i, 1).ends_with("Box#")).unwrap(),
            1
        )
    );
    drop(root);
}

#[test]
fn the_same_facts_give_the_same_bytes() {
    let (_root, session) = session("scip-deterministic");
    assert_eq!(
        super::scip_index(&session).unwrap(),
        super::scip_index(&session).unwrap()
    );
}
