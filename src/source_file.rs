//! Location of documents: local files or files of a package.

use std::collections::BTreeMap;
use std::fmt::{Debug, Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An FSM with all files it needs, e.g. scripts and the documents of invoked FSMs.\
/// The files are only kept in memory. Names are relative paths with "/" as separator.
pub struct FsmPackage {
    main: String,
    files: BTreeMap<String, String>,
}

impl Debug for FsmPackage {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsmPackage")
            .field("main", &self.main)
            .field("files", &self.files.keys())
            .finish()
    }
}

impl FsmPackage {
    /// main - Name of the file with the FSM to start.\
    /// files - Names and contents.
    pub fn new(
        main: &str,
        files: impl IntoIterator<Item = (String, String)>,
    ) -> Result<FsmPackage, String> {
        let mut package = FsmPackage {
            main: Self::get_file_name(main)?,
            files: BTreeMap::new(),
        };
        for (name, content) in files {
            let file_name = Self::get_file_name(&name)?;
            if package.files.insert(file_name, content).is_some() {
                return Err(format!("The package contains '{}' twice", name));
            }
        }
        if !package.files.contains_key(&package.main) {
            return Err(format!("The package doesn't contain '{}'", main));
        }
        Ok(package)
    }

    fn get_file_name(name: &str) -> Result<String, String> {
        if name.starts_with(['/', '\\']) || name.contains(':') {
            return Err(format!("'{}' is not a relative path", name));
        }
        Self::join("", name)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("'{}' is not a path inside the package", name))
    }

    /// Returns None if the result is outside the package.
    fn join(folder: &str, path: &str) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        for part in folder.split('/').chain(path.split(['/', '\\'])) {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                _ => parts.push(part),
            }
        }
        Some(parts.join("/"))
    }

    /// Name of the file with the FSM to start.
    pub fn main(&self) -> &str {
        &self.main
    }

    /// Names of all files.
    pub fn file_names(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(|name| name.as_str())
    }
}

/// A file that was found, see [resolve](SourceFile::resolve).
#[derive(Clone, Debug)]
pub enum SourceFile {
    Local(PathBuf),
    /// Package and name of the file.
    Package(Arc<FsmPackage>, String),
}

impl Display for SourceFile {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceFile::Local(path) => write!(f, "{}", path.display()),
            SourceFile::Package(_, name) => write!(f, "{}", name),
        }
    }
}

impl SourceFile {
    /// The file with the FSM to start.
    pub fn main_of(package: Arc<FsmPackage>) -> SourceFile {
        let name = package.main.clone();
        SourceFile::Package(package, name)
    }

    /// Different for a local file and a package file with the same path.
    #[cfg(feature = "xml")]
    pub(crate) fn unique_name(&self) -> String {
        match self {
            SourceFile::Local(path) => format!("file:{}", path.display()),
            SourceFile::Package(_, name) => format!("package:{}", name),
        }
    }

    /// True for a serialized FSM.
    #[cfg(feature = "xml")]
    pub(crate) fn is_binary(&self) -> bool {
        self.to_string().to_ascii_lowercase().ends_with(".rfsm")
    }

    pub fn read(&self) -> Result<String, String> {
        match self {
            SourceFile::Local(path) => {
                fs::read_to_string(path).map_err(|e| format!("Failed to read {:?}. {}", path, e))
            }
            SourceFile::Package(package, name) => package
                .files
                .get(name)
                .cloned()
                .ok_or_else(|| format!("The package doesn't contain '{}'", name)),
        }
    }

    /// Finds a file. The search order is:
    /// 1. Relative to the file that contains the path.
    /// 2. The working directory, if "search_working_directory" is set, if there is no such file or
    ///    if it's part of a package.
    /// 3. The include paths.
    /// 4. The path is absolute.
    pub fn resolve(
        path: &str,
        containing_file: Option<&SourceFile>,
        search_working_directory: bool,
        include_paths: &[PathBuf],
    ) -> Result<SourceFile, String> {
        Self::find(
            path,
            containing_file,
            search_working_directory,
            include_paths,
            Path::exists,
        )
        .ok_or_else(|| format!("Can not resolve {:?}", path))
    }

    /// See [resolve](Self::resolve). Uses only files that are accepted by "is_usable".
    pub(crate) fn find(
        path: &str,
        containing_file: Option<&SourceFile>,
        search_working_directory: bool,
        include_paths: &[PathBuf],
        is_usable: impl Fn(&Path) -> bool,
    ) -> Option<SourceFile> {
        // The path of a URL like "file:a.scxml" starts with "/".
        let relative = path.trim_start_matches(['\\', '/']);
        let mut folders: Vec<&Path> = Vec::new();
        match containing_file {
            Some(SourceFile::Package(package, name)) => {
                let folder = name.rsplit_once('/').map_or("", |(folder, _)| folder);
                if let Some(file) = FsmPackage::join(folder, relative) {
                    if package.files.contains_key(&file) {
                        return Some(SourceFile::Package(package.clone(), file));
                    }
                }
                folders.push(Path::new(""));
            }
            Some(SourceFile::Local(file)) => {
                folders.extend(file.parent());
                if search_working_directory {
                    folders.push(Path::new(""));
                }
            }
            None => folders.push(Path::new("")),
        }
        folders.extend(include_paths.iter().map(|p| p.as_path()));

        folders
            .iter()
            .map(|folder| folder.join(relative))
            .find(|file| is_usable(file))
            .or_else(|| {
                let absolute = Path::new(path);
                (absolute.has_root() && is_usable(absolute)).then(|| absolute.to_path_buf())
            })
            .map(SourceFile::Local)
    }
}

/// Name of an FSM in addresses if it was read from a file: The file name without the extension.
pub(crate) fn name_of_file(uri: &str) -> &str {
    let path = uri.split(['?', '#']).next().unwrap_or_default();
    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
    match file.rsplit_once('.') {
        Some((name, _)) if !name.is_empty() => name,
        _ => file,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(main: &str, names: &[&str]) -> Result<FsmPackage, String> {
        FsmPackage::new(main, names.iter().map(|n| (n.to_string(), n.to_string())))
    }

    #[test]
    fn package_names_are_relative_paths() {
        let p = package("./a\\main.scxml", &["a/main.scxml", "b/../c.js"]).unwrap();
        assert_eq!(p.main(), "a/main.scxml");
        assert_eq!(p.file_names().collect::<Vec<_>>(), ["a/main.scxml", "c.js"]);
        for name in [
            "",
            ".",
            "..",
            "../a",
            "a/../../b",
            "/a",
            "\\a",
            "C:/a",
            "C:a",
        ] {
            assert!(package("m", &["m", name]).is_err(), "{}", name);
        }
        assert!(package("m", &["m", "./m"]).is_err());
        assert!(package("m", &["n"]).is_err());
    }

    #[test]
    fn package_files_are_found_first() {
        let names = ["sub/main.scxml", "sub/a.js", "a.js", "README.md"];
        let p = Arc::new(package("sub/main.scxml", &names).unwrap());
        let main = SourceFile::main_of(p);
        let find = |path: &str| SourceFile::resolve(path, Some(&main), false, &[]);
        for (path, expected) in [
            ("a.js", "sub/a.js"),
            ("/a.js", "sub/a.js"),
            ("../a.js", "a.js"),
            ("../README.md", "README.md"),
        ] {
            let file = find(path).unwrap();
            assert!(matches!(file, SourceFile::Package(..)), "{}", path);
            assert_eq!(file.read().unwrap(), expected);
        }
        // Other files can still be used.
        assert!(matches!(find("Cargo.toml"), Ok(SourceFile::Local(_))));
        assert!(find("missing.js").is_err());
    }

    #[test]
    fn files_have_names() {
        for (uri, name) in [
            ("light.scxml", "light"),
            ("a/b\\light.v2.rfsm", "light.v2"),
            ("https://host/x/light.scxml?a=b.c", "light"),
            ("light", "light"),
            (".scxml", ".scxml"),
        ] {
            assert_eq!(name_of_file(uri), name);
        }
    }
}
