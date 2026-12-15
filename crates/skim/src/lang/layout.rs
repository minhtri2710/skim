//! Directory listing of a project's files by package (PackageLayout of src/lang/syntax.ts).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::js;
use crate::jsre::JsRegex;

/// Extension of a package's files for languages whose files see their package siblings without imports.
pub fn package_ext(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "go" => ".go",
        "java" => ".java",
        "csharp" => ".cs",
        "kotlin" => ".kt",
        "scala" => ".scala",
        "swift" => ".swift",
        _ => return None,
    })
}

const JVM_LANGUAGES: &[&str] = &["java", "kotlin", "scala"];
static JVM_SOURCE_SET: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(r"^(.*\/)?src\/([^/]+)\/(java|kotlin|scala)\/(.+)$", "").unwrap()
});

pub fn dir_of(file: &str) -> &str {
    file.rfind('/').map_or("", |i| &file[..i])
}

pub struct PackageLayout {
    by_dir: IndexMap<String, Vec<String>>,
    dir_files: RefCell<HashMap<String, Vec<String>>>,
}

impl PackageLayout {
    pub fn new(files: &[String]) -> Self {
        let mut sorted = files.to_vec();
        js::sort_strings(&mut sorted);
        let mut by_dir: IndexMap<String, Vec<String>> = IndexMap::new();
        for f in sorted {
            by_dir.entry(dir_of(&f).to_string()).or_default().push(f);
        }
        PackageLayout {
            by_dir,
            dir_files: RefCell::new(HashMap::new()),
        }
    }

    /// Every directory holding a file, in path order.
    pub fn dirs(&self) -> impl Iterator<Item = &str> {
        self.by_dir.keys().map(String::as_str)
    }

    /// Sorted files of a directory with an extension.
    pub fn files_in(&self, dir: &str, ext: &str) -> Vec<String> {
        let key = format!("{dir}\0{ext}");
        if let Some(v) = self.dir_files.borrow().get(&key) {
            return v.clone();
        }
        let out: Vec<String> = self
            .by_dir
            .get(dir)
            .map(|v| v.iter().filter(|f| f.ends_with(ext)).cloned().collect())
            .unwrap_or_default();
        self.dir_files.borrow_mut().insert(key, out.clone());
        out
    }

    /// Files of the package in a directory; a JVM source set other than main also sees the main set's package.
    pub fn package_files(&self, lang: &str, dir: &str, ext: &str) -> Vec<String> {
        let own = self.files_in(dir, ext);
        let set = if JVM_LANGUAGES.contains(&lang) {
            JVM_SOURCE_SET.exec(dir)
        } else {
            None
        };
        let Some(set) = set else { return own };
        if set.get(2).as_deref() == Some("main") {
            return own;
        }
        let main = self.files_in(
            &format!(
                "{}src/main/{}/{}",
                set.get(1).unwrap_or_default(),
                set.get(3).unwrap(),
                set.get(4).unwrap()
            ),
            ext,
        );
        if main.is_empty() {
            return own;
        }
        let mut all = own;
        all.extend(main);
        js::sort_strings(&mut all);
        all
    }

    /// Sorted files of the file's package it sees without imports.
    pub fn siblings(&self, file: &str, lang: &str) -> Vec<String> {
        let Some(ext) = package_ext(lang) else {
            return Vec::new();
        };
        self.package_files(lang, dir_of(file), ext)
            .into_iter()
            .filter(|f| is_sibling(file, lang, f))
            .collect()
    }
}

/// True when f, a file of the package directory of file, is a package sibling of it (Go non-test files do not see tests).
pub fn is_sibling(file: &str, lang: &str, f: &str) -> bool {
    f != file && (lang != "go" || file.ends_with("_test.go") || !f.ends_with("_test.go"))
}
