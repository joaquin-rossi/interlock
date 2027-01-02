//! Extracts the public interface of Java packages.

mod classes;
mod compare;
mod compiled;
mod consts;
mod interface;
mod model;
mod project;
mod write;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};

use classes::Library;
pub use compare::{Change, Grade, Report};
use interface::Interface;
use model::Api;
use project::{Header, Project};

const SUFFIX: &str = ".java.ilock";

#[derive(Debug)]
pub struct Output {
    /// The contents of each `.ilock` file, by its path relative to the source folder.
    pub files: BTreeMap<PathBuf, String>,
    pub warnings: Vec<String>,
}

/// Generates the `.ilock` file of every package in `source`.
pub fn emit(source: &Path, classpath: &[PathBuf], java_home: &Path) -> Result<Output> {
    let library = Library::open(java_home, classpath)?;
    let sources = project::read_sources(source, ".java", |text| text)?;
    if sources.is_empty() {
        bail!("no .java files in {}", source.display());
    }
    let project = Project::new(&sources, &library, false)?;
    let mut interface = Interface::new(&project)?;
    let packages = interface.packages()?;

    let mut warnings = Vec::new();
    let mut files = BTreeMap::new();
    for (path, module) in project.module_declarations()? {
        let mut path = path.strip_prefix(source)?.as_os_str().to_owned();
        path.push(".ilock");
        files.insert(path.into(), write::module(&module));
    }
    let (headers, none) = (project.packages()?, Header::default());
    for (name, items) in &packages {
        if name.is_empty() {
            warnings.push(
                "types without a package are skipped, because no package can use them".into(),
            );
            continue;
        }
        let path = PathBuf::from(name.replace('.', "/") + SUFFIX);
        files.insert(
            path,
            write::package(name, headers.get(name).unwrap_or(&none), items),
        );
    }
    Ok(Output { files, warnings })
}

/// Compares two folders of `.ilock` files.
pub fn diff(
    old: &Path,
    new: &Path,
    old_classpath: &[PathBuf],
    new_classpath: &[PathBuf],
    java_home: &Path,
) -> Result<Report> {
    let old_library = Library::open(java_home, old_classpath)?;
    let new_library = Library::open(java_home, new_classpath)?;
    let old = Api::read(old, &old_library)
        .with_context(|| format!("cannot read the old version, {}", old.display()))?;
    let new = Api::read(new, &new_library)
        .with_context(|| format!("cannot read the new version, {}", new.display()))?;
    compare::compare(&old, &new)
}

/// Writes the files into `source`, and removes the ones for packages that no longer need one.
pub fn write_files(source: &Path, files: &BTreeMap<PathBuf, String>) -> Result<()> {
    let mut old = Vec::new();
    project::find_files(source, SUFFIX, &mut old)?;
    for path in old {
        if !path
            .strip_prefix(source)
            .is_ok_and(|path| files.contains_key(path))
        {
            std::fs::remove_file(&path)
                .with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    for (path, text) in files {
        let path = source.join(path);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(())
}

/// The JDK in `JAVA_HOME`, or else the one that `java` runs.
pub fn java_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("JAVA_HOME").filter(|home| !home.is_empty()) {
        return Ok(home.into());
    }
    let hint = "a JDK is needed: set JAVA_HOME, or put java on the PATH";
    let output = Command::new("java")
        .args(["-XshowSettings:properties", "-version"])
        .output()
        .context(hint)?;
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .map(PathBuf::from)
        .context(hint)
}
