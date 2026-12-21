//! One bounded, checksummed text format for the files skim writes to be read back later: a header line
//! "skim-<kind> <version>", "key=value" lines, and a last line "sha256=<hex of everything before it>". Reading checks
//! the size before anything else, then the header, every line, the checksum and that each key is known and present
//! once, so a truncated, edited, oversized or foreign file is refused instead of half-read.

use std::io::Read;
use std::path::Path;

use skim_core::model::sha256;

pub const VERSION: u32 = 1;

/// The text of an artifact: fields in the given order. A key or value holding a newline, or a key holding "=", is a
/// bug in the caller.
pub fn encode(kind: &str, fields: &[(&str, String)]) -> String {
    let mut text = format!("skim-{kind} {VERSION}\n");
    for (k, v) in fields {
        assert!(
            !k.contains(['=', '\n']) && !v.contains('\n'),
            "artifact field {k:?}"
        );
        text.push_str(&format!("{k}={v}\n"));
    }
    let sum = sha256(&text);
    text.push_str(&format!("sha256={sum}\n"));
    text
}

/// The fields of an artifact of this kind, each of keys exactly once, in the order of keys.
pub fn decode(kind: &str, bytes: &[u8], max: usize, keys: &[&str]) -> Result<Vec<String>, String> {
    if bytes.len() > max {
        return Err(format!("larger than {max} bytes"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8".to_string())?;
    let body_end = text
        .trim_end_matches('\n')
        .rfind('\n')
        .map(|i| i + 1)
        .ok_or("no checksum line")?;
    let (body, last) = text.split_at(body_end);
    if last != format!("sha256={}\n", sha256(body)) {
        return Err("checksum does not match: the file was changed or cut".into());
    }
    let mut lines = body.lines();
    let header = lines.next().unwrap_or_default();
    if header != format!("skim-{kind} {VERSION}") {
        return Err(format!(
            "not a skim-{kind} {VERSION} artifact (header {:?})",
            header.chars().take(40).collect::<String>()
        ));
    }
    let mut values: Vec<Option<String>> = vec![None; keys.len()];
    for line in lines {
        let (k, v) = line.split_once('=').ok_or_else(|| {
            format!(
                "line without '=': {:?}",
                line.chars().take(40).collect::<String>()
            )
        })?;
        let i = keys
            .iter()
            .position(|x| *x == k)
            .ok_or_else(|| format!("unknown field {k:?}"))?;
        if values[i].replace(v.to_string()).is_some() {
            return Err(format!("field {k:?} given twice"));
        }
    }
    keys.iter()
        .zip(values)
        .map(|(k, v)| v.ok_or_else(|| format!("missing field {k:?}")))
        .collect()
}

/// Reads at most max + 1 bytes of the file, so an oversized one is refused without reading it whole.
pub fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let file =
        std::fs::File::open(path).map_err(|e| crate::fsx::message(&e, "open", Some(path)))?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| crate::fsx::message(&e, "read", Some(path)))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [&str; 2] = ["a", "b"];

    fn sample() -> String {
        encode("t", &[("a", "1".into()), ("b", "x=y".into())])
    }

    #[test]
    fn a_written_artifact_reads_back_and_any_change_is_refused() {
        let text = sample();
        assert_eq!(
            decode("t", text.as_bytes(), 1024, &KEYS).unwrap(),
            ["1", "x=y"]
        );
        for (bad, why) in [
            (text.replace("a=1", "a=2"), "checksum does not match"),
            (
                text[..text.len() - 5].to_string(),
                "checksum does not match",
            ),
            (String::new(), "no checksum line"),
            (
                encode("other", &[("a", "1".into()), ("b", "2".into())]),
                "not a skim-t 1 artifact",
            ),
            (encode("t", &[("a", "1".into())]), "missing field \"b\""),
            (
                encode(
                    "t",
                    &[("a", "1".into()), ("a", "2".into()), ("b", "3".into())],
                ),
                "field \"a\" given twice",
            ),
            (
                encode(
                    "t",
                    &[("a", "1".into()), ("b", "2".into()), ("c", "3".into())],
                ),
                "unknown field \"c\"",
            ),
        ] {
            let e = decode("t", bad.as_bytes(), 1024, &KEYS).unwrap_err();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        assert_eq!(
            decode("t", text.as_bytes(), text.len() - 1, &KEYS).unwrap_err(),
            format!("larger than {} bytes", text.len() - 1)
        );
        assert_eq!(
            decode("t", &[0xff, b'\n'], 1024, &KEYS).unwrap_err(),
            "not UTF-8"
        );
    }

    #[test]
    fn an_oversized_file_is_read_only_up_to_the_bound() {
        let dir = crate::tmpdir::TmpDir::new("artifact-bound");
        let path = dir.join("big");
        std::fs::write(&path, vec![b'x'; 10_000]).unwrap();
        let bytes = read_bounded(&path, 100).unwrap();
        assert_eq!(bytes.len(), 101);
        assert!(
            decode("t", &bytes, 100, &KEYS)
                .unwrap_err()
                .starts_with("larger than")
        );
    }
}
