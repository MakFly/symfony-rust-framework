//! Generates a project from the skeleton at the repository root (US-1.1,
//! DEV-SFR-2).
//!
//! The real `symfony new` is the external Symfony CLI; this crate provides
//! its Rust half as the `symfony` binary of this repository:
//!
//! ```text
//! cargo run -p symfony-installer -- new mon-api --rust
//! ```
//!
//! The repository root is the skeleton, like `symfony/skeleton`: an
//! application whose `Cargo.toml` is also the workspace of the framework's
//! crates under `framework/`. [`new_project`] copies the application's
//! files ([`SKELETON_ENTRIES`]), without local files, into the target
//! directory, writes its `.env` ([`DOT_ENV`]) and its `AGENTS.md`
//! ([`PROJECT_AGENTS`]), names the package after the directory, keeps the
//! `[workspace]` line of the manifest without the framework's tables, and
//! points the `symfony` dependency at this checkout's `framework/symfony`
//! with an absolute path. Nothing is published
//! to crates.io, so a path dependency is the simplest way for the project to
//! build: no registry, no `[patch]`, and moving the project elsewhere on the
//! machine keeps it building. Both paths are fixed when this crate is
//! compiled, so the binary works from the checkout it was built in.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The repository root, which is the skeleton.
pub const SKELETON_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// What a project gets from the skeleton: the application, not the
/// framework, the repository's own files (`AGENTS.md`, `CLAUDE.md`,
/// `scripts/`) or local ones.
pub const SKELETON_ENTRIES: [&str; 10] = [
    ".agents",
    ".gitignore",
    "Cargo.lock",
    "Cargo.toml",
    "bin",
    "build.rs",
    "config",
    "migrations",
    "src",
    "tests",
];
/// The project's `AGENTS.md`; the repository's own is about the framework.
pub const PROJECT_AGENTS: &str = include_str!("../AGENTS.md");
/// The framework crate the generated project depends on.
const FRAMEWORK_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../symfony");
/// The generated `.env`: `APP_DEBUG` follows `APP_ENV`, so it is not set
/// and `APP_ENV=prod` alone turns debug off.
pub const DOT_ENV: &str = "APP_ENV=dev\n";
/// The skeleton's package name, replaced by the project's.
const SKELETON_NAME: &str = "name = \"skeleton\"";
/// The skeleton's dependency on the framework, relative to the root.
const SKELETON_FRAMEWORK_PATH: &str = "path = \"framework/symfony\"";
/// The manifest's last table: the framework's workspace tables follow it.
const WORKSPACE: &str = "[workspace]";

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error(
        "`{0}` is not a valid package name: use ASCII letters, digits, `-` and `_`, not starting with a digit"
    )]
    InvalidName(String),
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> InstallError + '_ {
    move |source| InstallError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Creates the project `target` from the repository root; see
/// [`new_project_from`].
pub fn new_project(target: &Path) -> Result<(), InstallError> {
    new_project_from(Path::new(SKELETON_DIR), target)
}

/// Creates the project `target` from the skeleton at `skeleton`; its
/// package is named after the last component of `target`, which must not
/// exist yet. Creating `target` is the existence check, so two runs on one
/// path cannot both pass it; on a later failure, this call removes the
/// directory it created.
///
/// Only [`SKELETON_ENTRIES`] are copied, so the root `.env`, `target/` and
/// `var/` never reach a project; below them, `.env.local` and
/// `.env.*.local` are skipped (they may hold secrets). The `.env` is
/// written with [`DOT_ENV`] and `AGENTS.md` with [`PROJECT_AGENTS`].
pub fn new_project_from(skeleton: &Path, target: &Path) -> Result<(), InstallError> {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !is_package_name(&name) {
        return Err(InstallError::InvalidName(name));
    }
    let framework = fs::canonicalize(FRAMEWORK_DIR).map_err(io_error(Path::new(FRAMEWORK_DIR)))?;
    fs::create_dir(target).map_err(|source| match source.kind() {
        io::ErrorKind::AlreadyExists => InstallError::Exists(target.to_owned()),
        _ => io_error(target)(source),
    })?;
    let dot_env = target.join(".env");
    let agents = target.join("AGENTS.md");
    let result = copy_dir(skeleton, target, true)
        .and_then(|()| fs::write(&dot_env, DOT_ENV).map_err(io_error(&dot_env)))
        .and_then(|()| fs::write(&agents, PROJECT_AGENTS).map_err(io_error(&agents)))
        .and_then(|()| rename_package(target, &name, &framework));
    if result.is_err() {
        // Created by this call above, so ours alone.
        let _ = fs::remove_dir_all(target);
    }
    result
}

/// Cargo's rule for a package name.
fn is_package_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A file or directory not copied: at the root, anything but
/// [`SKELETON_ENTRIES`]; below it, `.env.local` and `.env.*.local`, which
/// the skeleton's `.gitignore` ignores (the second pattern covers the
/// first).
fn is_local(name: &str, root: bool) -> bool {
    if root {
        !SKELETON_ENTRIES.contains(&name)
    } else {
        name.starts_with(".env.") && name.ends_with(".local")
    }
}

/// Copies the content of `from` into the existing directory `to`, except
/// local files.
fn copy_dir(from: &Path, to: &Path, root: bool) -> Result<(), InstallError> {
    for entry in fs::read_dir(from).map_err(io_error(from))? {
        let entry = entry.map_err(io_error(from))?;
        if is_local(&entry.file_name().to_string_lossy(), root) {
            continue;
        }
        let source = entry.path();
        let destination = to.join(entry.file_name());
        if entry.file_type().map_err(io_error(&source))?.is_dir() {
            fs::create_dir(&destination).map_err(io_error(&destination))?;
            copy_dir(&source, &destination, false)?;
        } else {
            fs::copy(&source, &destination).map_err(io_error(&source))?;
        }
    }
    Ok(())
}

/// Names the package `name` in `Cargo.toml` and `Cargo.lock`, points the
/// framework dependency at `framework`, and drops the framework's workspace
/// tables after the `[workspace]` line.
fn rename_package(target: &Path, name: &str, framework: &Path) -> Result<(), InstallError> {
    let package = format!("name = \"{name}\"");
    let framework = framework.to_str().ok_or_else(|| InstallError::Io {
        path: framework.to_owned(),
        source: io::Error::new(io::ErrorKind::InvalidData, "the path is not UTF-8"),
    })?;
    let framework = format!(
        "path = \"{}\"",
        framework.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let manifest = target.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(io_error(&manifest))?;
    // Up to the `[workspace]` line and its line ending, LF or CRLF (a
    // Windows checkout).
    let mut end = text.len();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        start += line.len();
        if line.trim_end() == WORKSPACE {
            end = start;
            break;
        }
    }
    let text = &text[..end];
    let text = text
        .replacen(SKELETON_NAME, &package, 1)
        .replace(SKELETON_FRAMEWORK_PATH, &framework);
    fs::write(&manifest, text).map_err(io_error(&manifest))?;
    let lock = target.join("Cargo.lock");
    let text = fs::read_to_string(&lock).map_err(io_error(&lock))?;
    fs::write(&lock, text.replacen(SKELETON_NAME, &package, 1)).map_err(io_error(&lock))
}
