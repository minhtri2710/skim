//! node:path (posix) over strings: normalize, join, resolve, relative, dirname, basename, extname.

fn normalize_string(path: &str, allow_above_root: bool) -> String {
    let b = path.as_bytes();
    let mut res = String::new();
    let mut last_segment_length = 0usize;
    let mut last_slash: isize = -1;
    let mut dots: isize = 0;
    let mut code = 0u8;
    let mut i = 0usize;
    while i <= b.len() {
        if i < b.len() {
            code = b[i];
        } else if code == b'/' {
            break;
        } else {
            code = b'/';
        }
        if code == b'/' {
            if last_slash == i as isize - 1 || dots == 1 {
            } else if dots == 2 {
                if res.len() < 2 || last_segment_length != 2 || !res.ends_with("..") {
                    if res.len() > 2 {
                        match res.rfind('/') {
                            None => {
                                res.clear();
                                last_segment_length = 0;
                            }
                            Some(idx) => {
                                res.truncate(idx);
                                last_segment_length =
                                    res.len() - res.rfind('/').map_or(0, |x| x + 1);
                            }
                        }
                        last_slash = i as isize;
                        dots = 0;
                        i += 1;
                        continue;
                    } else if !res.is_empty() {
                        res.clear();
                        last_segment_length = 0;
                        last_slash = i as isize;
                        dots = 0;
                        i += 1;
                        continue;
                    }
                }
                if allow_above_root {
                    res.push_str(if res.is_empty() { ".." } else { "/.." });
                    last_segment_length = 2;
                }
            } else {
                let seg = &path[(last_slash + 1) as usize..i];
                if !res.is_empty() {
                    res.push('/');
                }
                res.push_str(seg);
                last_segment_length = i - (last_slash + 1) as usize;
            }
            last_slash = i as isize;
            dots = 0;
        } else if code == b'.' && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
        i += 1;
    }
    res
}

pub fn normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let abs = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut p = normalize_string(path, !abs);
    if p.is_empty() {
        if abs {
            return "/".into();
        }
        return if trailing { "./".into() } else { ".".into() };
    }
    if trailing {
        p.push('/');
    }
    if abs { format!("/{p}") } else { p }
}

pub fn join(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".into();
    }
    normalize(&joined)
}

pub fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".into())
}

pub fn resolve(parts: &[&str]) -> String {
    let mut resolved = String::new();
    let mut abs = false;
    for p in parts.iter().rev() {
        if p.is_empty() {
            continue;
        }
        resolved = format!("{p}/{resolved}");
        abs = p.starts_with('/');
        if abs {
            break;
        }
    }
    if !abs {
        let c = cwd();
        resolved = format!("{c}/{resolved}");
        abs = c.starts_with('/');
    }
    let n = normalize_string(&resolved, !abs);
    if abs {
        format!("/{n}")
    } else if n.is_empty() {
        ".".into()
    } else {
        n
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
    if from == to {
        return String::new();
    }
    let f: Vec<&str> = from.split('/').filter(|s| !s.is_empty()).collect();
    let t: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = std::iter::repeat_n("..", f.len() - common).collect();
    out.extend(&t[common..]);
    out.join("/")
}

pub fn dirname(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let b = p.as_bytes();
    let has_root = b[0] == b'/';
    let mut end: isize = -1;
    let mut matched_slash = true;
    for i in (1..b.len()).rev() {
        if b[i] == b'/' {
            if !matched_slash {
                end = i as isize;
                break;
            }
        } else {
            matched_slash = false;
        }
    }
    if end == -1 {
        return if has_root { "/".into() } else { ".".into() };
    }
    if has_root && end == 1 {
        return "//".into();
    }
    p[..end as usize].to_string()
}

pub fn basename(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return String::new();
    }
    t.rsplit('/').next().unwrap_or("").to_string()
}

pub fn extname(p: &str) -> String {
    let base = basename(p);
    match base.rfind('.') {
        Some(0) | None => String::new(),
        Some(i) => base[i..].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_path_semantics() {
        assert_eq!(normalize("a/./b/../../.."), "..");
        assert_eq!(normalize("/a/../../b/"), "/b/");
        assert_eq!(normalize("./"), "./");
        assert_eq!(normalize("a//b"), "a/b");
        assert_eq!(join(&["a", "", "../b", "c/"]), "b/c/");
        assert_eq!(join(&["", ""]), ".");
        assert_eq!(resolve(&["/r", "x/../y/"]), "/r/y");
        assert_eq!(resolve(&["/r", "/abs", "z"]), "/abs/z");
        assert_eq!(relative("/a/b", "/a/c/d"), "../c/d");
        assert_eq!(relative("/a", "/a"), "");
        assert_eq!(relative("/a/b", "/a"), "..");
        assert_eq!(dirname("/a/b/"), "/a");
        assert_eq!(dirname("a"), ".");
        assert_eq!(basename("/a/b.txt/"), "b.txt");
        assert_eq!(extname(".bashrc"), "");
        assert_eq!(extname("a.b.c"), ".c");
    }
}
