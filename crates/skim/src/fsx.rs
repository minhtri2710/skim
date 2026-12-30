//! File system calls with the error text the reference runtime printed: `CODE: description, syscall 'path'`.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Whether the text of an error, as message makes it, says that a file or a directory on its way is not there.
pub fn is_gone(message: &str) -> bool {
    message.starts_with("ENOENT: ") || message.starts_with("ENOTDIR: ")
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

/// The path with its existing ancestors' symlinks resolved, so a path that does not exist yet still compares.
pub fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut p = path.to_path_buf();
    loop {
        if let Ok(r) = std::fs::canonicalize(&p) {
            return rest.into_iter().rev().fold(r, |acc, c| acc.join(c));
        }
        match (p.file_name().map(|n| n.to_os_string()), p.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                p = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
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

/// ctimeMs: the last change of the file's content or status, which no user call can set back.
pub fn ctime_ms(m: &std::fs::Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt;
    m.ctime() as f64 * 1000.0 + m.ctime_nsec() as f64 / 1e6
}

/// A name no other call of this process (or, with the pid, another process) gets again.
pub fn unique_suffix() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Replaces the file at path with what fill writes: into a new file of the same directory, which is renamed over the
/// path only when fill and the sync succeed, so a reader sees the old file or the whole new one, and a failure leaves
/// the old file untouched and no temporary file behind. A symbolic link at path is replaced, not followed; the mode
/// of an existing file is kept.
pub fn replace_with(
    path: &Path,
    fill: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        unique_suffix()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let done = fill(&mut file).and_then(|()| {
        file.sync_all()?;
        if let Ok(old) = std::fs::symlink_metadata(path)
            && old.is_file()
        {
            file.set_permissions(old.permissions())?;
        }
        std::fs::rename(&tmp, path)
    });
    drop(file);
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// replace_with a byte string.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, |f| f.write_all(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_replacement_is_whole_or_absent_and_a_failure_keeps_the_old_file() {
        let dir = TmpDir::new("atomic");
        let out = dir.join("out.sarif");
        write_atomic(&out, b"first").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"first");
        write_atomic(&out, b"second").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"second");

        let failed = replace_with(&out, |f| {
            f.write_all(b"partial new conte")?;
            Err(io::Error::other("disk full"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"second");
        assert_eq!(
            files(&dir),
            ["out.sarif"],
            "a failed write left a temporary file"
        );

        assert!(write_atomic(&dir.join("missing/out.html"), b"x").is_err());
        assert_eq!(files(&dir), ["out.sarif"]);
    }

    #[test]
    fn a_link_is_replaced_not_followed_and_the_mode_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TmpDir::new("atomic-link");
        let target = dir.join("target.txt");
        std::fs::write(&target, "keep").unwrap();
        let link = dir.join("report.html");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_atomic(&link, b"page").unwrap();
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"keep",
            "the link target was written through"
        );
        assert!(
            !std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        std::fs::set_permissions(&link, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&link, b"page2").unwrap();
        assert_eq!(
            std::fs::metadata(&link).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}
