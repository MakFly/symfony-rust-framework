//! Changes to the project's sources, prepared in memory and written only
//! when all of them are valid: a command that fails leaves the project as
//! it was.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use crate::{MakeError, Report};

/// The files a command creates and updates, relative to the project.
pub(crate) struct Changes {
    project: PathBuf,
    files: Vec<Change>,
}

struct Change {
    path: String,
    content: String,
    created: bool,
    /// Formatted with rustfmt once written. Never a `mod.rs`: rustfmt
    /// formats the modules a file declares too.
    format: bool,
}

impl Changes {
    pub(crate) fn new(project: &Path) -> Self {
        Self {
            project: project.to_owned(),
            files: Vec::new(),
        }
    }

    pub(crate) fn create(&mut self, path: &str, content: String) -> Result<(), MakeError> {
        if self.project.join(path).exists() {
            return Err(MakeError::Exists(path.to_owned()));
        }
        self.files.push(Change {
            path: path.to_owned(),
            content,
            created: true,
            format: true,
        });
        Ok(())
    }

    /// Adds `pub mod` and `pub use` lines to the module file `path`.
    pub(crate) fn declare(&mut self, path: &str, lines: &[String]) -> Result<(), MakeError> {
        let source = self.read(path)?;
        self.files.push(Change {
            path: path.to_owned(),
            content: insert_declarations(&source, lines),
            created: false,
            format: false,
        });
        Ok(())
    }

    /// Adds `handler` to the `routes![...]` list of `path`.
    pub(crate) fn route(&mut self, path: &str, handler: &str) -> Result<(), MakeError> {
        let source = self.read(path)?;
        self.files.push(Change {
            path: path.to_owned(),
            content: add_route(&source, handler)?,
            created: false,
            format: true,
        });
        Ok(())
    }

    fn read(&self, path: &str) -> Result<String, MakeError> {
        let full = self.project.join(path);
        if !full.is_file() {
            return Err(MakeError::Missing(path.to_owned()));
        }
        fs::read_to_string(&full).map_err(|source| MakeError::Io {
            path: path.to_owned(),
            source,
        })
    }

    /// Writes every file, then runs rustfmt on those it formats.
    pub(crate) fn write(self, next: String) -> Result<Report, MakeError> {
        for change in &self.files {
            fs::write(self.project.join(&change.path), &change.content).map_err(|source| {
                MakeError::Io {
                    path: change.path.clone(),
                    source,
                }
            })?;
        }
        let formatted: Vec<PathBuf> = self
            .files
            .iter()
            .filter(|change| change.format)
            .map(|change| self.project.join(&change.path))
            .collect();
        format(&formatted);
        let (created, updated) = self.files.into_iter().partition::<Vec<_>, _>(|c| c.created);
        Ok(Report {
            created: created.into_iter().map(|change| change.path).collect(),
            updated: updated.into_iter().map(|change| change.path).collect(),
            next,
        })
    }
}

/// Runs rustfmt on `files` if it is installed; without it, they keep the
/// layout of their template.
fn format(files: &[PathBuf]) {
    if files.is_empty() {
        return;
    }
    let _ = Process::new("rustfmt")
        .args(["--edition", "2024"])
        .args(files)
        .status();
}

/// Puts each of `lines` (a `pub mod` or a `pub use`) among the module's
/// lines of the same kind, at the place `cargo fmt` sorts it to; after its
/// last declaration if it has none of that kind, or after its leading `//!`
/// documentation if it has no declaration.
pub(crate) fn insert_declarations(source: &str, lines: &[String]) -> String {
    let mut all: Vec<String> = source.lines().map(str::to_owned).collect();
    for line in lines {
        let kind = if line.starts_with("pub mod ") {
            "pub mod "
        } else {
            "pub use "
        };
        if let Some(last) = all.iter().rposition(|l| l.starts_with(kind)) {
            let first = all[..=last]
                .iter()
                .rposition(|l| !l.starts_with(kind))
                .map_or(0, |i| i + 1);
            let at = (first..=last)
                .find(|&i| all[i].as_str() > line.as_str())
                .unwrap_or(last + 1);
            all.insert(at, line.clone());
        } else if let Some(last) = all
            .iter()
            .rposition(|l| l.starts_with("pub mod ") || l.starts_with("pub use "))
        {
            all.insert(last + 1, line.clone());
        } else {
            let docs = all.iter().take_while(|l| l.starts_with("//!")).count();
            let mut block = Vec::new();
            if docs > 0 {
                block.push(String::new());
            }
            block.push(line.clone());
            if all.get(docs).is_some_and(|l| !l.is_empty()) {
                block.push(String::new());
            }
            all.splice(docs..docs, block);
        }
    }
    all.join("\n") + "\n"
}

/// Appends `handler` to the `routes![...]` list.
pub(crate) fn add_route(source: &str, handler: &str) -> Result<String, MakeError> {
    let start = source.find("routes![").ok_or(MakeError::NoRouteList)? + "routes![".len();
    let end = start + source[start..].find(']').ok_or(MakeError::NoRouteList)?;
    let list = source[start..end].trim_end().trim_end_matches(',');
    if list.split(',').any(|route| route.trim() == handler) {
        return Err(MakeError::AlreadyRouted(handler.to_owned()));
    }
    let separator = if list.trim().is_empty() { "" } else { ", " };
    Ok(format!(
        "{}{list}{separator}{handler}{}",
        &source[..start],
        &source[end..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_owned()).collect()
    }

    #[test]
    fn a_declaration_is_sorted_among_its_kind() {
        let source = "pub mod a;\npub mod c;\n\npub use c::C;\n\nstruct S;\n";
        assert_eq!(
            insert_declarations(source, &lines(&["pub mod b;", "pub use b::B;"])),
            "pub mod a;\npub mod b;\npub mod c;\n\npub use b::B;\npub use c::C;\n\nstruct S;\n"
        );
    }

    #[test]
    fn a_first_declaration_of_its_kind_follows_the_others() {
        assert_eq!(
            insert_declarations("pub mod a;\n\nstruct S;\n", &lines(&["pub use a::A;"])),
            "pub mod a;\npub use a::A;\n\nstruct S;\n"
        );
    }

    #[test]
    fn a_first_declaration_follows_the_module_docs() {
        assert_eq!(
            insert_declarations("//! Doc.\n", &lines(&["pub mod a;"])),
            "//! Doc.\n\npub mod a;\n"
        );
        assert_eq!(
            insert_declarations("//! Doc.\n\nuse x;\n", &lines(&["pub mod a;"])),
            "//! Doc.\n\npub mod a;\n\nuse x;\n"
        );
    }

    #[test]
    fn a_route_is_appended_to_the_list() {
        assert_eq!(
            add_route("routes![a::b]", "c::d").unwrap(),
            "routes![a::b, c::d]"
        );
        assert_eq!(
            add_route("routes![\n    a::b,\n]", "c::d").unwrap(),
            "routes![\n    a::b, c::d]"
        );
        assert_eq!(add_route("routes![]", "c::d").unwrap(), "routes![c::d]");
    }

    #[test]
    fn a_route_is_listed_once() {
        assert_eq!(
            add_route("routes![c::d]", "c::d"),
            Err(MakeError::AlreadyRouted("c::d".to_owned()))
        );
        assert_eq!(
            add_route("fn routes() {}", "c::d"),
            Err(MakeError::NoRouteList)
        );
    }
}
