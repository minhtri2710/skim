//! Directory listing of a project's files by package (PackageLayout of src/lang/syntax.ts).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;

use skim_core::js;
use skim_core::jsre::JsRegex;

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

    /// The directory of a JVM source set other than main whose package also sees the main set's package, when that
    /// has files.
    fn main_set_dir(&self, lang: &str, dir: &str, ext: &str) -> Option<String> {
        if !JVM_LANGUAGES.contains(&lang) {
            return None;
        }
        let set = JVM_SOURCE_SET.exec(dir)?;
        if set.get(2).as_deref() == Some("main") {
            return None;
        }
        let main = format!(
            "{}src/main/{}/{}",
            set.get(1).unwrap_or_default(),
            set.get(3).unwrap(),
            set.get(4).unwrap()
        );
        (!self.files_in(&main, ext).is_empty()).then_some(main)
    }

    /// Files of the package in a directory; a JVM source set other than main also sees the main set's package.
    pub fn package_files(&self, lang: &str, dir: &str, ext: &str) -> Vec<String> {
        let own = self.files_in(dir, ext);
        let Some(main) = self.main_set_dir(lang, dir, ext) else {
            return own;
        };
        let mut all = own;
        all.extend(self.files_in(&main, ext));
        js::sort_strings(&mut all);
        all
    }

    /// The package groups a file sees without imports, as (directory, extension, sees test files) with the node
    /// name that stands for each: seeing every file of a group is the same as seeing every sibling, linearly.
    pub fn groups(&self, file: &str, lang: &str) -> Vec<PackageGroup> {
        let Some(ext) = package_ext(lang) else {
            return Vec::new();
        };
        let dir = dir_of(file);
        let tests = lang != "go" || file.ends_with("_test.go");
        let mut dirs = vec![dir.to_string()];
        dirs.extend(self.main_set_dir(lang, dir, ext));
        dirs.into_iter()
            .map(|dir| PackageGroup {
                node: format!("\0package\0{dir}\0{ext}\0{}", u8::from(tests)),
                dir,
                ext,
                tests,
            })
            .collect()
    }

    /// The files a group stands for.
    pub fn group_members(&self, g: &PackageGroup) -> Vec<String> {
        let mut v = self.files_in(&g.dir, g.ext);
        if !g.tests {
            v.retain(|f| !f.ends_with("_test.go"));
        }
        v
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

/// The files of a directory with an extension that some files see as their package, as one graph node.
pub struct PackageGroup {
    /// Not a path: it starts with NUL.
    pub node: String,
    dir: String,
    ext: &'static str,
    tests: bool,
}

/// True when f, a file of the package directory of file, is a package sibling of it (Go non-test files do not see tests).
pub fn is_sibling(file: &str, lang: &str, f: &str) -> bool {
    f != file && (lang != "go" || file.ends_with("_test.go") || !f.ends_with("_test.go"))
}
