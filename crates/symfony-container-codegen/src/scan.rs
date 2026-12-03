//! Finds the `#[service]` structs of a crate by walking its module tree from
//! the crate root, the way rustc resolves `mod` declarations.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::{Attribute, Item, ItemStruct, Meta, UseTree};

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

/// Answers a `#[cfg]` predicate: `(name, None)` for `unix`, `(name,
/// Some(value))` for `feature = "x"`.
pub(crate) type Cfg<'a> = &'a dyn Fn(&str, Option<&str>) -> bool;

/// Scans the crate rooted at `root` (a `src/lib.rs` or `src/main.rs`).
/// `crate_path` prefixes every service path; items whose `#[cfg]` is false
/// for `cfg` are skipped. Returns the services and every file read, with
/// `..` and symlinks resolved.
pub(crate) fn scan_crate(
    manifest_dir: &Path,
    package: &str,
    root: &Path,
    crate_path: &str,
    cfg: Cfg,
) -> Result<(Vec<ServiceInfo>, Vec<PathBuf>), String> {
    let mut walker = Walker {
        manifest_dir,
        package,
        cfg,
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
    cfg: Cfg<'a>,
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
        let canonical = fs::canonicalize(file)
            .map_err(|error| format!("cannot resolve {}: {error}", file.display()))?;
        self.files.push(canonical);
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
        let renames = use_renames(items);
        for item in items {
            match item {
                Item::Struct(item) => {
                    if !self.enabled(&item.attrs, context)? {
                        continue;
                    }
                    if let Some(attr) = service_attr(&item.attrs, &renames) {
                        let service = service(item, attr, &renames, context)
                            .map_err(|error| located(context.label, &error))?;
                        self.services.push(service);
                    }
                }
                Item::Mod(item) => {
                    if !self.enabled(&item.attrs, context)? {
                        continue;
                    }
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

    /// Whether every `#[cfg]` of an item holds.
    fn enabled(&self, attrs: &[Attribute], context: &Context) -> Result<bool, String> {
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("cfg")) {
            let predicate: Meta = attr
                .parse_args()
                .map_err(|error| located(context.label, &error))?;
            if !evaluate(&predicate, self.cfg).map_err(|error| located(context.label, &error))? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Evaluates a `#[cfg]` predicate: `all`, `any`, `not`, `name`, `name = "value"`.
fn evaluate(predicate: &Meta, cfg: Cfg) -> syn::Result<bool> {
    let name = predicate
        .path()
        .get_ident()
        .ok_or_else(|| syn::Error::new_spanned(predicate.path(), "unsupported `cfg` predicate"))?
        .to_string();
    match predicate {
        Meta::Path(_) => Ok(cfg(&name, None)),
        Meta::NameValue(meta) => match &meta.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) => Ok(cfg(&name, Some(&value.value()))),
            value => Err(syn::Error::new_spanned(value, "expected a string")),
        },
        Meta::List(list) => {
            let nested =
                list.parse_args_with(Punctuated::<Meta, syn::Token![,]>::parse_terminated)?;
            let mut results = nested.iter().map(|meta| evaluate(meta, cfg));
            match name.as_str() {
                "all" => results.try_fold(true, |all, result| Ok(all && result?)),
                "any" => results.try_fold(false, |any, result| Ok(any || result?)),
                "not" if nested.len() == 1 => Ok(!evaluate(&nested[0], cfg)?),
                _ => Err(syn::Error::new_spanned(list, "unsupported `cfg` predicate")),
            }
        }
    }
}

/// `alias -> original name` for every `use ... as alias` among `items`.
fn use_renames(items: &[Item]) -> HashMap<String, String> {
    fn walk(tree: &UseTree, renames: &mut HashMap<String, String>) {
        match tree {
            UseTree::Path(path) => walk(&path.tree, renames),
            UseTree::Rename(rename) => {
                renames.insert(rename.rename.to_string(), rename.ident.to_string());
            }
            UseTree::Group(group) => group.items.iter().for_each(|tree| walk(tree, renames)),
            UseTree::Name(_) | UseTree::Glob(_) => {}
        }
    }
    let mut renames = HashMap::new();
    for item in items {
        if let Item::Use(item) = item {
            walk(&item.tree, &mut renames);
        }
    }
    renames
}

fn service(
    item: &ItemStruct,
    attr: &Attribute,
    renames: &HashMap<String, String>,
    context: &Context,
) -> syn::Result<ServiceInfo> {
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
        .map(|(_, ty)| {
            let name = type_name(ty);
            if name == "Self" {
                item.ident.to_string()
            } else {
                renames.get(&name).cloned().unwrap_or(name)
            }
        })
        .collect();
    Ok(ServiceInfo {
        path: format!("{}::{}", context.module, item.ident),
        location: format!("{}:{}", context.label, item.ident.span().start().line),
        scope,
        dependencies,
    })
}

/// The `#[service]` attribute, whatever path or alias it is imported under.
fn service_attr<'a>(
    attrs: &'a [Attribute],
    renames: &HashMap<String, String>,
) -> Option<&'a Attribute> {
    attrs.iter().find(|attr| {
        attr.path().segments.last().is_some_and(|segment| {
            let name = segment.ident.to_string();
            renames.get(&name).unwrap_or(&name) == "service"
        })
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

    /// `unix` and the feature `on` are enabled, nothing else.
    fn cfg(name: &str, value: Option<&str>) -> bool {
        matches!((name, value), ("unix", None) | ("feature", Some("on")))
    }

    fn scan_files(dir: &Path) -> Result<(Vec<ServiceInfo>, Vec<PathBuf>), String> {
        scan_crate(dir, "app", &dir.join("src/lib.rs"), "crate", &cfg)
    }

    fn scan(dir: &Path) -> Result<Vec<ServiceInfo>, String> {
        scan_files(dir).map(|(services, _)| services)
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

    #[test]
    fn items_disabled_by_cfg_are_skipped() {
        let dir = write_crate(
            "cfg",
            &[(
                "src/lib.rs",
                "#[cfg(test)]\nmod tests {\n    #[service]\n    pub struct TestOnly;\n}\n\
                 #[cfg(all(unix, not(feature = \"off\")))]\n#[service]\npub struct Unix;\n\
                 #[cfg(any(windows, feature = \"off\"))]\n#[service]\npub struct Windows;\n\
                 #[cfg(feature = \"on\")]\nmod on {\n    #[service]\n    pub struct On;\n}\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [
                found("crate::Unix", "app/src/lib.rs:8", Scope::Shared, &[]),
                found("crate::on::On", "app/src/lib.rs:15", Scope::Shared, &[]),
            ]
        );
    }

    #[test]
    fn use_aliases_and_self_name_the_original_service() {
        let dir = write_crate(
            "aliases",
            &[(
                "src/lib.rs",
                "use bundle::{Mailer as Outbound, log::Logger};\nuse symfony_container::service as wired;\n\
                 #[wired]\npub struct Reporter { a: Arc<Outbound>, b: Arc<Logger>, c: Arc<Self> }\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [found(
                "crate::Reporter",
                "app/src/lib.rs:4",
                Scope::Shared,
                &["Mailer", "Logger", "Reporter"]
            )]
        );
    }

    #[test]
    fn files_reached_through_parent_dirs_are_resolved() {
        let dir = write_crate(
            "parent",
            &[
                (
                    "src/lib.rs",
                    "#[path = \"../shared/session.rs\"]\nmod session;\n",
                ),
                ("shared/session.rs", "#[service]\npub struct Session;\n"),
            ],
        );
        let (_, files) = scan_files(&dir).unwrap();
        let dir = fs::canonicalize(&dir).unwrap();
        assert_eq!(
            files,
            [dir.join("src/lib.rs"), dir.join("shared/session.rs")]
        );
    }
}
