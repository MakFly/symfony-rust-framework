//! Finds the `#[service]` structs of a crate by walking its module tree from
//! the crate root, the way rustc resolves `mod` declarations.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::path::{Path, PathBuf};

use syn::ext::IdentExt;
use syn::{Attribute, Item, ItemStruct, Meta, Type, UseTree};

use crate::cfg::{self, Cfg, Presence};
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
/// `crate_path` prefixes every service path; items whose `#[cfg]` is false
/// for `cfg` are skipped. A service whose presence depends on `cfg(test)` is
/// an error: the library and its unit tests share one build-script run, so
/// one container cannot match both. Returns the services and every file
/// read, as written and with `..` and symlinks resolved.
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
        presence: Presence::ALWAYS,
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
    /// Builds the items being scanned exist in, from the enclosing `#[cfg]`s.
    presence: Presence,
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
        // Both: Cargo then sees a symlink on the way being redirected.
        self.files.push(file.to_path_buf());
        if canonical != file {
            self.files.push(canonical);
        }
        let file_dir = file.parent().unwrap_or(self.manifest_dir);
        let context = Context {
            label: &label,
            module,
            file_dir,
            child_dir,
            inline: false,
        };
        // Inner attributes: `#![cfg(windows)]` at the top of the file.
        let presence = self.presence(&ast.attrs, &context)?;
        self.guarded(presence, |walker| walker.items(&ast.items, &context))
    }

    /// Runs `scan` for an item whose own `#[cfg]`s give `presence`, inside
    /// the enclosing ones. An item in no build is skipped; a service found in
    /// one build only is an error.
    fn guarded(
        &mut self,
        presence: Presence,
        scan: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        let presence = self.presence.and(presence);
        if presence.never() {
            return Ok(());
        }
        let (outer, before) = (self.presence, self.services.len());
        self.presence = presence;
        let result = scan(self);
        self.presence = outer;
        result?;
        match self.services.get(before) {
            Some(service) if presence.depends_on_test() => Err(format!(
                "{}: service `{}` sits under a `#[cfg]` that depends on `test`; the library and its unit tests share one generated container, so declare it outside that `#[cfg]`",
                service.location, service.path
            )),
            _ => Ok(()),
        }
    }

    fn items(&mut self, items: &[Item], context: &Context) -> Result<(), String> {
        let renames = self.use_renames(items, context)?;
        for item in items {
            match item {
                Item::Struct(item) => {
                    let Some((attr, through)) = service_attr(&item.attrs, &renames) else {
                        continue;
                    };
                    // A struct named a service through a conditional alias
                    // is one only where that alias exists.
                    let presence = self.presence(&item.attrs, context)?.and(through);
                    self.guarded(presence, |walker| {
                        let service = service(item, attr, &renames, context)
                            .map_err(|error| located(context.label, &error))?;
                        walker.services.push(service);
                        Ok(())
                    })?;
                }
                Item::Mod(item) => {
                    let presence = self.presence(&item.attrs, context)?;
                    self.guarded(presence, |walker| walker.module(item, context))?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn module(&mut self, item: &syn::ItemMod, context: &Context) -> Result<(), String> {
        let name = item.ident.unraw().to_string();
        let module = format!("{}::{}", context.module, item.ident);
        if let Some((_, items)) = &item.content {
            return self.items(
                items,
                &Context {
                    module: &module,
                    child_dir: context.child_dir.join(&name),
                    inline: true,
                    ..*context
                },
            );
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
        // A missing module file is rustc's error to report.
        if file.exists() {
            self.file(&file, &module, child_dir)?;
        }
        Ok(())
    }

    /// The builds the `#[cfg]` attributes of an item keep it in.
    fn presence(&self, attrs: &[Attribute], context: &Context) -> Result<Presence, String> {
        let mut presence = Presence::ALWAYS;
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("cfg")) {
            let Meta::List(list) = &attr.meta else {
                return Err(located(
                    context.label,
                    &syn::Error::new_spanned(attr, "expected `cfg(...)`"),
                ));
            };
            let predicate =
                cfg::parse(list.tokens.clone()).map_err(|error| located(context.label, &error))?;
            presence = presence.and(predicate.presence(self.cfg));
        }
        Ok(presence)
    }

    /// Every `use ... as alias` among `items` present in some build, with
    /// the builds it is present in.
    fn use_renames(&self, items: &[Item], context: &Context) -> Result<Renames, String> {
        fn walk(tree: &UseTree, local: bool, presence: Presence, renames: &mut Renames) {
            match tree {
                UseTree::Path(path) => {
                    walk(&path.tree, local && path.ident == "self", presence, renames)
                }
                UseTree::Rename(rename) => {
                    let new = Rename {
                        original: rename.ident.unraw().to_string(),
                        local,
                        presence,
                    };
                    match renames.entry(rename.rename.unraw().to_string()) {
                        // The same alias of the same name under other cfgs
                        // (`cfg(test)` and `cfg(not(test))`): present in
                        // every build either is.
                        Entry::Occupied(mut entry)
                            if entry.get().original == new.original
                                && entry.get().local == new.local =>
                        {
                            entry.get_mut().presence = entry.get().presence.or(presence);
                        }
                        Entry::Occupied(mut entry) => {
                            entry.insert(new);
                        }
                        Entry::Vacant(entry) => {
                            entry.insert(new);
                        }
                    }
                }
                UseTree::Group(group) => {
                    for tree in &group.items {
                        walk(tree, local, presence, renames);
                    }
                }
                UseTree::Name(_) | UseTree::Glob(_) => {}
            }
        }
        let mut renames = HashMap::new();
        for item in items {
            if let Item::Use(item) = item {
                let presence = self.presence(&item.attrs, context)?;
                if !presence.never() {
                    walk(
                        &item.tree,
                        item.leading_colon.is_none(),
                        presence,
                        &mut renames,
                    );
                }
            }
        }
        Ok(renames)
    }
}

/// `use original as alias`.
struct Rename {
    original: String,
    /// The original is itself a name of this module (`use self::X as Y`).
    local: bool,
    /// The builds the `use` is present in.
    presence: Presence,
}

type Renames = HashMap<String, Rename>;

/// The name a single-segment type or attribute name stands for, following
/// aliases of aliases (`use self::Outbound as Sender`), and the builds that
/// chain of aliases is present in. `library_only` keeps to aliases present
/// in the library build, the one the generated container is checked against.
fn resolve(name: String, renames: &Renames, library_only: bool) -> (String, Presence) {
    let (mut name, mut presence) = (name, Presence::ALWAYS);
    // Bounded: `use self::A as B; use self::B as A;` does not compile anyway.
    for _ in 0..=renames.len() {
        match renames.get(&name) {
            Some(rename) if !library_only || rename.presence.library => {
                name = rename.original.clone();
                presence = presence.and(rename.presence);
                if !rename.local {
                    break;
                }
            }
            _ => break,
        }
    }
    (name, presence)
}

fn service(
    item: &ItemStruct,
    attr: &Attribute,
    renames: &Renames,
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
        .map(|(_, ty)| match ty {
            // Aliases are names of this module: only a bare name can be one.
            Type::Path(path) if path.qself.is_none() && path.path.segments.len() == 1 => {
                let name = type_name(ty);
                if name == "Self" {
                    item.ident.to_string()
                } else {
                    resolve(name, renames, true).0
                }
            }
            _ => type_name(ty),
        })
        .collect();
    Ok(ServiceInfo {
        path: format!("{}::{}", context.module, item.ident),
        location: format!("{}:{}", context.label, item.ident.span().start().line),
        scope,
        dependencies,
    })
}

/// The `#[service]` attribute, whatever path or alias it is imported under,
/// with the builds the alias it goes through is present in.
fn service_attr<'a>(
    attrs: &'a [Attribute],
    renames: &Renames,
) -> Option<(&'a Attribute, Presence)> {
    attrs.iter().find_map(|attr| {
        let path = attr.path();
        let (name, presence) = match path.segments.len() {
            1 => resolve(path.segments[0].ident.to_string(), renames, false),
            _ => (path.segments.last()?.ident.to_string(), Presence::ALWAYS),
        };
        (name == "service").then_some((attr, presence))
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
            &[(
                "src/lib.rs",
                "mod absent;\n#[service]\npub struct Present;\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [found(
                "crate::Present",
                "app/src/lib.rs:3",
                Scope::Shared,
                &[]
            )]
        );
    }

    #[test]
    fn inner_cfg_of_a_module_file_is_evaluated() {
        let dir = write_crate(
            "inner",
            &[
                ("src/lib.rs", "mod windows;\nmod unix;\n"),
                (
                    "src/windows.rs",
                    "#![cfg(windows)]\n#[service]\npub struct WinClock;\n",
                ),
                (
                    "src/unix.rs",
                    "#![cfg(unix)]\n#[service]\npub struct UnixClock;\n",
                ),
            ],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [found(
                "crate::unix::UnixClock",
                "app/src/unix.rs:3",
                Scope::Shared,
                &[]
            )]
        );
    }

    #[test]
    fn opposite_test_conditions_on_a_service_mean_no_service() {
        let dir = write_crate(
            "cfg-never",
            &[(
                "src/lib.rs",
                "#[cfg(test)]\n#[cfg(not(test))]\n#[service]\npub struct Disabled;\n\
                 #[cfg(test)]\nmod a {\n    #[cfg(not(test))]\n    #[service]\n    pub struct Nested;\n}\n",
            )],
        );
        assert_eq!(scan(&dir).unwrap(), []);
    }

    #[test]
    fn same_alias_under_complementary_cfgs_is_present_in_both_builds() {
        let dir = write_crate(
            "cfg-alias-both",
            &[(
                "src/lib.rs",
                "#[cfg(test)]\nuse symfony_container::service as wired;\n\
                 #[cfg(not(test))]\nuse symfony_container::service as wired;\n#[wired]\npub struct S;\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [found("crate::S", "app/src/lib.rs:6", Scope::Shared, &[])]
        );
    }

    #[test]
    fn service_named_through_a_test_only_alias_is_rejected() {
        let dir = write_crate(
            "cfg-alias",
            &[(
                "src/lib.rs",
                "#[cfg(test)]\nuse symfony_container::service as wired;\n#[cfg(test)]\n#[wired]\npub struct TestOnly;\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap_err(),
            "app/src/lib.rs:5: service `crate::TestOnly` sits under a `#[cfg]` that depends on `test`; the library and its unit tests share one generated container, so declare it outside that `#[cfg]`"
        );
    }

    #[test]
    fn service_that_depends_on_cfg_test_is_rejected() {
        let dir = write_crate(
            "cfg-test",
            &[(
                "src/lib.rs",
                "#[cfg(test)]\nmod tests;\n#[cfg(not(test))]\npub struct Plain;\n\
                 #[cfg(not(test))]\nmod live {\n    #[service]\n    pub struct LiveDb;\n}\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap_err(),
            "app/src/lib.rs:8: service `crate::live::LiveDb` sits under a `#[cfg]` that depends on `test`; the library and its unit tests share one generated container, so declare it outside that `#[cfg]`"
        );
    }

    #[test]
    fn items_disabled_by_cfg_are_skipped() {
        let dir = write_crate(
            "cfg",
            &[(
                "src/lib.rs",
                "#[cfg(all(unix, not(feature = \"off\")))]\n#[service]\npub struct Unix;\n\
                 #[cfg(any(windows, feature = \"off\"))]\n#[service]\npub struct Windows;\n\
                 #[cfg(feature = \"on\")]\nmod on {\n    #[service]\n    pub struct On;\n}\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap(),
            [
                found("crate::Unix", "app/src/lib.rs:3", Scope::Shared, &[]),
                found("crate::on::On", "app/src/lib.rs:10", Scope::Shared, &[]),
            ]
        );
    }

    #[test]
    fn aliases_follow_cfg_chains_and_bare_names_only() {
        let dir = write_crate(
            "alias-rules",
            &[(
                "src/lib.rs",
                "#[cfg(unix)]\nuse backend::Journal as Backend;\n#[cfg(windows)]\nuse backend::EventLog as Backend;\n\
                 use vendor::Audit as Logger;\nuse backend::Mailer as Outbound;\nuse self::Outbound as Sender;\n\
                 #[service]\npub struct App { a: Arc<Backend>, b: Arc<crate::logging::Logger>, c: Arc<Sender> }\n",
            )],
        );
        assert_eq!(
            scan(&dir).unwrap()[0].dependencies,
            ["Journal", "Logger", "Mailer"]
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
    fn files_are_listed_as_written_and_resolved() {
        let dir = write_crate(
            "parent",
            &[
                (
                    "src/lib.rs",
                    "#[path = \"../shared/session.rs\"]\nmod session;\nmod current;\n",
                ),
                ("shared/session.rs", "#[service]\npub struct Session;\n"),
                ("shared/v1.rs", "#[service]\npub struct Cart;\n"),
            ],
        );
        let dir = fs::canonicalize(&dir).unwrap();
        std::os::unix::fs::symlink(dir.join("shared/v1.rs"), dir.join("src/current.rs")).unwrap();
        let (_, files) = scan_files(&dir).unwrap();
        assert_eq!(
            files,
            [
                dir.join("src/lib.rs"),
                dir.join("src/../shared/session.rs"),
                dir.join("shared/session.rs"),
                dir.join("src/current.rs"),
                dir.join("shared/v1.rs"),
            ]
        );
    }
}
