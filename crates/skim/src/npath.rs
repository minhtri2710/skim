//! Lexical POSIX paths. Workspace keys may not exist on disk; never follow symlinks here.

use std::path::{Path, PathBuf};

pub fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut segments = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => (),
            ".." if segments.last().is_some_and(|&last| last != "..") => {
                segments.pop();
            }
            ".." if absolute => (),
            _ => segments.push(part),
        }
    }
    if segments.is_empty() {
        return match (absolute, path.ends_with('/')) {
            (true, _) => "/",
            (false, true) => "./",
            _ => ".",
        }
        .into();
    }
    let mut result = segments.join("/");
    if absolute {
        result.insert(0, '/');
    }
    if path.ends_with('/') {
        result.push('/');
    }
    result
}

/// Append logical components, even when a later component starts with '/'.
pub fn join(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts.iter().filter(|s| !s.is_empty()) {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(part);
    }
    normalize(&path)
}

pub fn cwd() -> String {
    std::env::current_dir()
        .expect("cannot determine working directory")
        .to_string_lossy()
        .into_owned()
}

/// Unlike join, resolve restarts at the last absolute component.
pub fn resolve(parts: &[&str]) -> String {
    let mut path: PathBuf = parts.iter().collect();
    if path.is_relative() {
        path = Path::new(&cwd()).join(path);
    }
    let path = path.to_string_lossy();
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        "/".into()
    } else {
        normalize(path)
    }
}

pub fn is_absolute(p: &str) -> bool {
    p.starts_with('/')
}

pub fn relative(from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let from = resolve(&[from]);
    let to = resolve(&[to]);
    let f: Vec<&str> = from.split('/').filter(|s| !s.is_empty()).collect();
    let t: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = std::iter::repeat_n("..", f.len() - common).collect();
    out.extend(&t[common..]);
    out.join("/")
}

pub fn dirname(p: &str) -> String {
    match Path::new(p).parent().and_then(Path::to_str) {
        None if is_absolute(p) => "/".into(),
        None | Some("") => ".".into(),
        Some(dir) => dir.into(),
    }
}

pub fn basename(p: &str) -> String {
    Path::new(p)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub fn extname(p: &str) -> String {
    Path::new(p)
        .extension()
        .map_or_else(String::new, |ext| format!(".{}", ext.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_paths_keep_unresolved_parents_and_trailing_slashes() {
        assert_eq!(normalize("a/./b/../../.."), "..");
        assert_eq!(normalize("../../x/.."), "../..");
        assert_eq!(normalize("/a/../../b/"), "/b/");
        assert_eq!(normalize("./"), "./");
        assert_eq!(normalize("a//b"), "a/b");
        assert_eq!(normalize(r"src/a\b/../日本"), "src/日本");
        assert_eq!(join(&["a", "", "../b", "c/"]), "b/c/");
        assert_eq!(join(&["", ""]), ".");
    }

    #[test]
    fn only_resolve_restarts_at_absolute_paths() {
        assert_eq!(join(&["/r", "/abs", "z"]), "/r/abs/z");
        assert_eq!(resolve(&["/r", "x/../y/"]), "/r/y");
        assert_eq!(resolve(&["/r", "/abs", "z"]), "/abs/z");
        assert_eq!(resolve(&["/r", "../"]), "/");
        assert_eq!(resolve(&["."]), cwd());
    }

    #[test]
    fn relative_paths_compare_whole_segments() {
        assert_eq!(relative("/a/b", "/a/c/d"), "../c/d");
        assert_eq!(relative("/a", "/a"), "");
        assert_eq!(relative("/a/b", "/a"), "..");
        assert_eq!(relative("/a", "/abc"), "../abc");
        assert_eq!(relative("/", "/a/./b/../c"), "a/c");
    }

    #[test]
    fn path_names() {
        assert_eq!(dirname("/a/b/"), "/a");
        assert_eq!(dirname("a"), ".");
        assert_eq!(dirname("/"), "/");
        assert_eq!(basename("/a/b.txt/"), "b.txt");
        assert_eq!(extname(".bashrc"), "");
        assert_eq!(extname("a.b.c"), ".c");
    }
}
