//! File system calls with the error text the reference runtime printed: `CODE: description, syscall 'path'`.

use std::io;
use std::path::{Path, PathBuf};

fn describe(errno: i32) -> Option<(&'static str, &'static str)> {
    Some(match errno {
        libc::ENOENT => ("ENOENT", "no such file or directory"),
        libc::EACCES => ("EACCES", "permission denied"),
        libc::EPERM => ("EPERM", "operation not permitted"),
        libc::EISDIR => ("EISDIR", "illegal operation on a directory"),
        libc::ENOTDIR => ("ENOTDIR", "not a directory"),
        libc::EROFS => ("EROFS", "read-only file system"),
        libc::EEXIST => ("EEXIST", "file already exists"),
        libc::ELOOP => ("ELOOP", "too many symbolic links encountered"),
        libc::ENAMETOOLONG => ("ENAMETOOLONG", "name too long"),
        libc::EMFILE => ("EMFILE", "too many open files"),
        libc::ENOSPC => ("ENOSPC", "no space left on device"),
        libc::EIO => ("EIO", "i/o error"),
        libc::EBUSY => ("EBUSY", "resource busy or locked"),
        libc::EINVAL => ("EINVAL", "invalid argument"),
        libc::ENOTEMPTY => ("ENOTEMPTY", "directory not empty"),
        libc::EXDEV => ("EXDEV", "cross-device link not permitted"),
        libc::EAGAIN => ("EAGAIN", "resource temporarily unavailable"),
        _ => return None,
    })
}

/// `CODE: description, syscall 'path'`; without a path `CODE: description, syscall`.
pub fn message(e: &io::Error, syscall: &str, path: Option<&Path>) -> String {
    let (code, desc) = e
        .raw_os_error()
        .and_then(describe)
        .unwrap_or(("EUNKNOWN", "unknown error"));
    match path {
        Some(p) => format!("{code}: {desc}, {syscall} '{}'", p.display()),
        None => format!("{code}: {desc}, {syscall}"),
    }
}

/// readFileSync(path, "utf8"): invalid UTF-8 becomes U+FFFD; a BOM is kept.
pub fn read_utf8(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.raw_os_error() == Some(libc::EISDIR) {
            message(&e, "read", None)
        } else {
            message(&e, "open", Some(path))
        }
    })?;
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// realpathSync(path).
pub fn realpath(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|e| message(&e, "lstat", Some(path)))
}

/// mkdirSync(path, { recursive: true }): the error names the first directory that could not be created.
pub fn mkdir_all(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        mkdir_all(parent)?;
    }
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(e) => Err(message(&e, "mkdir", Some(path))),
    }
}

/// statSync(path).
pub fn stat(path: &Path) -> Result<std::fs::Metadata, String> {
    std::fs::metadata(path).map_err(|e| message(&e, "stat", Some(path)))
}

/// mtimeMs as Node reports it: ms with the sub-ms fraction.
pub fn mtime_ms(m: &std::fs::Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt;
    m.mtime() as f64 * 1000.0 + m.mtime_nsec() as f64 / 1e6
}
