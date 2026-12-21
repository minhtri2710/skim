//! Files a Go package embeds: the //go:embed directives name files, directories and glob patterns relative to the
//! directory of the Go file, so what they select is read by the program at run time without an import.

use std::collections::HashSet;

use skim_core::jsre::JsRegex;

/// The patterns of the //go:embed directives of a Go source (quoted or raw-quoted names keep their spaces; a leading
/// "all:" keeps dot and underscore files of an embedded directory).
fn directives(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("//go:embed") else {
            continue;
        };
        if !rest.starts_with([' ', '\t']) {
            continue;
        }
        let mut chars = rest.trim().chars().peekable();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                chars.next();
                continue;
            }
            let mut word = String::new();
            if c == '"' || c == '`' {
                chars.next();
                for x in chars.by_ref() {
                    if x == c {
                        break;
                    }
                    word.push(x);
                }
            } else {
                while let Some(&x) = chars.peek() {
                    if x.is_whitespace() {
                        break;
                    }
                    word.push(x);
                    chars.next();
                }
            }
            let (pattern, all) = match word.strip_prefix("all:") {
                Some(p) => (p.to_string(), true),
                None => (word, false),
            };
            if !pattern.is_empty() {
                out.push((pattern, all));
            }
        }
    }
    out
}

/// One path segment glob (path.Match: "*" and "?" stay inside a segment, "[...]" is a class) as an anchored expression.
fn segment(glob: &str) -> Option<JsRegex> {
    let mut out = String::from("^");
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                let end = chars[i..].iter().position(|c| *c == ']')? + i;
                let class: String = chars[i + 1..end].iter().collect();
                let class = match class.strip_prefix('^') {
                    Some(c) => format!("^{}", c.replace('\\', "\\\\")),
                    None => class.replace('\\', "\\\\"),
                };
                out.push_str(&format!("[{class}]"));
                i = end;
            }
            '\\' if i + 1 < chars.len() => {
                i += 1;
                out.push('\\');
                out.push(chars[i]);
            }
            c if c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '-' => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
        i += 1;
    }
    out.push('$');
    JsRegex::new(&out, "").ok()
}

/// The files among known that the Go file at path embeds. A pattern matches a file, or a directory and then the
/// files below it except those starting with "." or "_" (unless the pattern starts with "all:"); a pattern that
/// leaves the package directory or names no file embeds nothing.
pub fn embedded_files(path: &str, text: &str, known: &HashSet<String>) -> Vec<String> {
    if !text.contains("//go:embed") {
        return Vec::new();
    }
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "",
    };
    let mut out: Vec<String> = Vec::new();
    for (pattern, all) in directives(text) {
        let pattern = pattern.trim_end_matches('/');
        if pattern.starts_with('/')
            || pattern
                .split('/')
                .any(|s| s == ".." || s == "." || s.is_empty())
        {
            continue;
        }
        let Some(globs) = pattern.split('/').map(segment).collect::<Option<Vec<_>>>() else {
            continue;
        };
        for f in known {
            let Some(rel) = f.strip_prefix(dir) else {
                continue;
            };
            let parts: Vec<&str> = rel.split('/').collect();
            if parts.len() < globs.len() || !globs.iter().zip(&parts).all(|(g, p)| g.test(p)) {
                continue;
            }
            let below = &parts[globs.len()..];
            if all
                || !below
                    .iter()
                    .any(|s| s.starts_with('.') || s.starts_with('_'))
            {
                out.push(f.clone());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(files: &[&str]) -> HashSet<String> {
        files.iter().map(|f| f.to_string()).collect()
    }

    #[test]
    fn directories_globs_and_hidden_files_follow_the_embed_rules() {
        let k = known(&[
            "pkg/a.go",
            "pkg/assets/x.ts",
            "pkg/assets/sub/y.ts",
            "pkg/assets/.hidden.ts",
            "pkg/assets/_skip.ts",
            "pkg/other/z.ts",
            "pkg/one.txt",
            "pkg/two.txt",
            "elsewhere/q.ts",
        ]);
        let go = |t: &str| embedded_files("pkg/a.go", t, &k);
        assert_eq!(
            go("//go:embed assets\nvar a embed.FS"),
            ["pkg/assets/sub/y.ts", "pkg/assets/x.ts"]
        );
        assert_eq!(
            go("//go:embed all:assets"),
            [
                "pkg/assets/.hidden.ts",
                "pkg/assets/_skip.ts",
                "pkg/assets/sub/y.ts",
                "pkg/assets/x.ts"
            ]
        );
        assert_eq!(
            go("//go:embed *.txt \"assets/x.ts\""),
            ["pkg/assets/x.ts", "pkg/one.txt", "pkg/two.txt"]
        );
        // a glob that matches a hidden file by name embeds it
        assert_eq!(go("//go:embed assets/.*"), ["pkg/assets/.hidden.ts"]);
        // nothing leaves the directory or names a missing file; a comment that only mentions embed is no directive
        assert!(go("//go:embed ../elsewhere\n//go:embed missing\n// go:embed assets\n//go:embedded assets").is_empty());
        assert!(embedded_files("pkg/a.go", "package pkg", &k).is_empty());
    }
}
