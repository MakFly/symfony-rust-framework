//! Finds the `#[service]` structs of a crate by walking its module tree from
//! the crate root, the way rustc resolves `mod` declarations.

use std::fs;
use std::path::{Path, PathBuf};

use syn::ext::IdentExt;
use syn::{Attribute, Item, ItemStruct, Meta};

use crate::declaration::{Scope, parse_service_args, service_dependencies, type_name};

/// One `#[service]` struct.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ServiceInfo {
    /// Path from the crate that declares it: `crate::log::Logger`,
    /// `bundle::log::Logger`.
    pub path: String,
    /// Declaration site: `<package>/src/log.rs:<line>`.
    pub location: String,
    pub scope: Scope,
    /// Last path segment of each `Arc<T>` field type.
    pub dependencies: Vec<String>,
}

impl ServiceInfo {
    /// The type name dependencies are matched on.
    pub(crate) fn name(&self) -> &str {
        self.path.rsplit("::").next().unwrap_or(&self.path)
    }
}

/// Scans the crate rooted at `root` (a `src/lib.rs` or `src/main.rs`).
/// `crate_path` prefixes every service path. Returns the services and every
/// file read.
pub(crate) fn scan_crate(
    manifest_dir: &Path,
    package: &str,
    root: &Path,
    crate_path: &str,
) -> Result<(Vec<ServiceInfo>, Vec<PathBuf>), String> {
    let mut walker = Walker {
        manifest_dir,
        package,
        services: Vec::new(),
        files: Vec::new(),
    };
    let dir = root.parent().unwrap_or(manifest_dir).to_path_buf();
    walker.file(root, crate_path, dir)?;
    Ok((walker.services, walker.files))
}

struct Walker<'a> {
    manifest_dir: &'a Path,
    package: &'a str,
    services: Vec<ServiceInfo>,
    files: Vec<PathBuf>,
}

/// Where a list of items sits.
struct Context<'a> {
    /// `<package>/<path relative to the manifest>`, for locations.
    label: &'a str,
    /// Rust path of the module.
    module: &'a str,
    /// Directory of the source file, base of `#[path]` outside inline modules.
    file_dir: &'a Path,
    /// Directory of child module files, base of `#[path]` in inline modules.
    child_dir: PathBuf,
    inline: bool,
}

impl Walker<'_> {
    /// Scans a module file. `child_dir` is where its `mod x;` files live:
    /// the file's own directory for `lib.rs`, `main.rs`, `mod.rs` and files
    /// loaded with `#[path]`; `<dir>/<name>` for `<dir>/<name>.rs`.
    fn file(&mut self, file: &Path, module: &str, child_dir: PathBuf) -> Result<(), String> {
        let relative = file.strip_prefix(self.manifest_dir).unwrap_or(file);
        let label = format!("{}/{}", self.package, relative.display());
        let source = fs::read_to_string(file)
            .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        let ast = syn::parse_file(&source).map_err(|error| located(&label, &error))?;
        self.files.push(file.to_path_buf());
        let file_dir = file.parent().unwrap_or(self.manifest_dir);
        self.items(
            &ast.items,
            &Context {
                label: &label,
                module,
                file_dir,
                child_dir,
                inline: false,
            },
        )
    }

    fn items(&mut self, items: &[Item], context: &Context) -> Result<(), String> {
        for item in items {
            match item {
                Item::Struct(item) => {
                    if let Some(attr) = service_attr(&item.attrs) {
                        let service = service(item, attr, context)
                            .map_err(|error| located(context.label, &error))?;
                        self.services.push(service);
                    }
                }
                Item::Mod(item) => {
                    let name = item.ident.unraw().to_string();
                    let module = format!("{}::{}", context.module, item.ident);
                    if let Some((_, items)) = &item.content {
                        self.items(
                            items,
                            &Context {
                                module: &module,
                                child_dir: context.child_dir.join(&name),
                                inline: true,
                                ..*context
                            },
                        )?;
                        continue;
                    }
                    let (file, child_dir) = match path_attr(&item.attrs) {
                        Some(path) => {
                            let base = if context.inline {
                                &context.child_dir
                            } else {
                                context.file_dir
                            };
                            let file = base.join(path);
                            let dir = file.parent().unwrap_or(base).to_path_buf();
                            (file, dir)
                        }
                        None => {
                            let dir = context.child_dir.join(&name);
                            let flat = context.child_dir.join(format!("{name}.rs"));
                            let file = if flat.exists() {
                                flat
                            } else {
                                dir.join("mod.rs")
                            };
                            (file, dir)
                        }
                    };
                    // A missing module file is rustc's error to report, or a
                    // module disabled by `#[cfg]` whose file was never written.
                    if file.exists() {
                        self.file(&file, &module, child_dir)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn service(item: &ItemStruct, attr: &Attribute, context: &Context) -> syn::Result<ServiceInfo> {
    let scope = match &attr.meta {
        Meta::Path(_) => Scope::Shared,
        Meta::List(list) => parse_service_args(list.tokens.clone())?,
        Meta::NameValue(meta) => {
            return Err(syn::Error::new_spanned(
                meta,
                "expected `#[service]` or `#[service(scope = \"request\")]`",
            ));
        }
    };
    let dependencies = service_dependencies(item)?
        .into_iter()
        .map(|(_, ty)| type_name(ty))
        .collect();
    Ok(ServiceInfo {
        path: format!("{}::{}", context.module, item.ident),
        location: format!("{}:{}", context.label, item.ident.span().start().line),
        scope,
        dependencies,
    })
}

/// The `#[service]` attribute, whatever path it is imported under.
fn service_attr(attrs: &[Attribute]) -> Option<&Attribute> {
    attrs.iter().find(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "service")
    })
}

/// The value of `#[path = "..."]`.
fn path_attr(attrs: &[Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        Meta::NameValue(meta) if meta.path.is_ident("path") => match &meta.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(path),
                ..
            }) => Some(path.value()),
            _ => None,
        },
        _ => None,
    })
}

fn located(label: &str, error: &syn::Error) -> String {
    format!("{label}:{}: {error}", error.span().start().line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A crate written into a fresh directory under the system temp dir.
    fn write_crate(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("symfony-container-codegen-scan")
            .join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (path, source) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
        }
        dir
    }

    fn scan(dir: &Path) -> Result<Vec<ServiceInfo>, String> {
        scan_crate(dir, "app", &dir.join("src/lib.rs"), "crate").map(|(services, _)| services)
    }

    fn found(path: &str, location: &str, scope: Scope, deps: &[&str]) -> ServiceInfo {
        ServiceInfo {
            path: path.to_owned(),
            location: location.to_owned(),
            scope,
            dependencies: deps.iter().map(|d| (*d).to_owned()).collect(),
        }
    }

    #[test]
    fn file_inline_and_path_modules_are_followed() {
        let dir = write_crate(
            "modules",
            &[
                (
                    "src/lib.rs",
                    "pub mod log;\npub mod http {\n    pub mod session;\n}\n#[path = \"extra/other.rs\"]\npub mod other;\n#[service]\npub struct Root;\n",
                ),
                (
                    "src/log.rs",
                    "pub mod format;\n#[service]\npub struct Logger;\n",
                ),
                (
                    "src/log/format/mod.rs",
                    "#[symfony_container::service]\npub struct Formatter { logger: Arc<super::Logger> }\n",
                ),
                (
                    "src/http/session.rs",
                    "#[service(scope = \"request\")]\npub struct Session;\n",
                ),
                ("src/extra/other.rs", "mod near;\n"),
                ("src/extra/near.rs", "#[service]\npub struct Near;\n"),
            ],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [
                found(
                    "crate::log::format::Formatter",
                    "app/src/log/format/mod.rs:2",
                    Scope::Shared,
                    &["Logger"]
                ),
                found("crate::log::Logger", "app/src/log.rs:3", Scope::Shared, &[]),
                found(
                    "crate::http::session::Session",
                    "app/src/http/session.rs:2",
                    Scope::Request,
                    &[]
                ),
                found(
                    "crate::other::near::Near",
                    "app/src/extra/near.rs:2",
                    Scope::Shared,
                    &[]
                ),
                found("crate::Root", "app/src/lib.rs:8", Scope::Shared, &[]),
            ]
        );
    }

    #[test]
    fn invalid_service_names_its_file_and_line() {
        let dir = write_crate(
            "invalid",
            &[
                ("src/lib.rs", "mod reports;\n"),
                (
                    "src/reports.rs",
                    "\n#[service]\npub struct Reporter {\n    logger: Logger,\n}\n",
                ),
            ],
        );
        assert_eq!(
            scan(&dir).unwrap_err(),
            "app/src/reports.rs:4: fields of `Reporter` must be `Arc<T>` where `T` is a service"
        );
    }

    #[test]
    fn missing_module_file_is_left_to_rustc() {
        let dir = write_crate(
            "missing",
            &[("src/lib.rs", "#[cfg(feature = \"x\")]\nmod x;\n")],
        );
        assert_eq!(scan(&dir).unwrap(), []);
    }
}
