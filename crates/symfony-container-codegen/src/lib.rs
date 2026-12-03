//! Build-script side of the container: service discovery and graph checks, trait aliases, tags, decorators, autowired values, bundles, service metadata (US-3.1 to US-3.7, DEV-SFR-13 to DEV-SFR-19); facade re-exports and test overrides (US-1.0, DEV-SFR-78); log channels (US-11.6, DEV-SFR-80).
//!
//! Discovery uses Cargo `links` metadata (decision of the US-3.0 spike,
//! DEV-SFR-12):
//! - a provider crate (framework component, bundle) declares
//!   `links = "<unique name>"` and calls [`export_services`] from its build
//!   script. It scans its own sources for `#[service]` structs (and their
//!   `#[decorates]` and `#[autowire]` fields; an `#[autowire(default)]`
//!   field is the service's own state, built with `Default::default()`, and
//!   no dependency), `#[parameters]` structs, trait
//!   declarations (and their `#[autoconfigure_tag]`),
//!   `impl Trait for Type` blocks (and their `#[as_alias]` and `#[tag]`) and
//!   `channels!("mailer", ...)` invocations (the log channels it declares,
//!   Symfony's `monolog.channels`), writes a manifest in
//!   `OUT_DIR` and prints `cargo::metadata=services=<path>`,
//!   `package=<package>` and `crate=<library name>`;
//! - Cargo hands those values to the build script of every direct dependent
//!   as `DEP_<LINKS>_SERVICES`, `DEP_<LINKS>_PACKAGE` and `DEP_<LINKS>_CRATE`.
//!   The application calls [`generate_container`] from its build script: it
//!   scans its own sources, reads every manifest and writes
//!   `OUT_DIR/container.rs`, which the application includes at its crate
//!   root with `include!(concat!(env!("OUT_DIR"), "/container.rs"));`;
//! - a facade crate (`symfony`, DEV-SFR-78) calls
//!   [`export_services_reexporting`] instead: its manifest also holds those
//!   of its provider dependencies, their paths rewritten to the modules that
//!   re-export them, so an application depending on the facade alone sees
//!   their services. Generated code and the attribute macros then name the
//!   components through the facade ([`component_path`]), and the generated
//!   `Container::build_with` takes `symfony_container::Overrides` of trait
//!   objects for tests.
//!
//! An invalid declaration or build environment stops the build script with
//! `cargo::error=`; an invalid graph (a dependency nobody provides, a cycle,
//! two services with the same name, a shared service depending on a
//! request-scoped one, an `Arc<dyn Trait>` field with no implementation or
//! several and none marked `#[as_alias]`, a `#[decorates]` of a trait no
//! service implements, a parameter no `#[parameters]` struct declares or
//! that two declare, a `#[autowire(channel = "name")]` logger whose channel
//! no `channels!` declares) becomes a `compile_error!` in the generated
//! container. The channel `app` is always declared. A channel logger is
//! built with `From::from("name")`, so its field type implements
//! `From<&'static str>` (`symfony_log::Logger`); a `channels!` invocation is
//! found by its last path segment, whatever crate the macro comes from.
//!
//! The generated code defines `Container` (shared services, built once by
//! `Container::build(&Environment)`, which first reads the parameters and
//! every `#[autowire(env = ...)]` value, request-scoped ones included) and
//! `RequestScope` (request-scoped services, built at most once per scope),
//! both looked up by type through `symfony_container::Provide<T>`, and
//! `Container::definitions()`, the metadata `debug:container` lists.
//!
//! Limits:
//! - the scanner starts at `src/lib.rs` (or `src/main.rs` when there is no
//!   library) and follows `mod` declarations: inline modules, `x.rs`,
//!   `x/mod.rs` and `#[path]`. It evaluates `#[cfg]` and `#![cfg]` on
//!   structs, modules and `use` items from the `CARGO_CFG_*` variables,
//!   plus the cfgs a build script enables itself and passes to
//!   [`generate_container_with_cfg`] or [`export_services_with_cfg`]. The
//!   library and its unit tests share one build-script run, so one container
//!   cannot follow `cfg(test)`: a service whose presence depends on `test`
//!   is an error, and a `use` that depends on it is ignored. `cfg_attr` and
//!   items produced by macros are not seen;
//! - only direct dependencies are seen: a service of a crate the application
//!   does not depend on directly is reported as provided by no service;
//! - dependencies are matched by the last segment of the type name, since a
//!   build script cannot resolve `use` paths in general. `use ... as Alias`
//!   in the service's own module (and `use self::Alias as Other`) applies to
//!   a bare type name, and `Arc<Self>` is followed; a `type` alias is not.
//!   Two services with the same name are rejected. Traits and the two sides
//!   of `impl Trait for Type` are matched the same way, and the generated
//!   code names a trait by its module path, so a trait used as
//!   `Arc<dyn Trait>`, `Tagged<dyn Trait>` or with `#[as_alias]` must be
//!   reachable from its crate root like a service. A tag is the name of a
//!   trait, so `Tagged<dyn Trait>` on a trait that is not declared is an
//!   error rather than an empty collection;
//! - every scanned file is watched as written and resolved, so editing a
//!   file or a symlink on its way reruns the build script. Cargo compares
//!   modification times: pointing a symlink at a file older than the last
//!   build is not seen until that file is touched or the crate is cleaned;
//! - generated code names a service by its module path, so the struct and
//!   its modules must be visible from the crate root (public for providers);
//! - only the application validates the graph: a provider whose service
//!   depends on a type nobody provides compiles on its own, and the error
//!   shows up in the first application that builds a container with it;
//! - a provider or `symfony-container` itself renamed in the dependencies
//!   (directly, or in `[workspace.dependencies]` and inherited with
//!   `workspace = true`) is rejected with an error naming the package and the
//!   key, because the generated code names them by their library name.
//!   A `[target.<cfg or triple>.dependencies]` table of another target is
//!   skipped. The workspace root is `package.workspace` when set, else the
//!   nearest parent `Cargo.toml` with a `[workspace]` table. A crate without a build script
//!   that renames `symfony-container` gets rustc's unresolved path error;
//! - when a provider's manifest is deleted while Cargo still holds the
//!   provider as fresh, the application's build script stops with an error
//!   naming the manifest and `cargo clean -p <provider>`. Making the provider
//!   rerun instead would need `rerun-if-changed` on a file that its own build
//!   script writes, so the provider would rerun on every build.

mod cargo_toml;
mod cfg;
mod declaration;
mod graph;
mod scan;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{env, fs};

pub use declaration::{
    FieldKind, Scope, ServiceField, parameter_names, parse_as_alias_args,
    parse_autoconfigure_tag_args, parse_decorates_args, parse_parameters_args, parse_service_args,
    parse_tag_args, service_fields,
};

use cargo_toml::Document;
use cfg::Cfg;
use scan::{
    ChannelsInfo, Declarations, Dependency, ImplInfo, ParametersInfo, ServiceInfo, TraitInfo,
};

/// Called by a provider crate's build script: exports its services to the
/// build scripts of the crates that depend on it.
pub fn export_services() {
    export_services_with_cfg(&[]);
}

/// [`export_services`] for a build script that also enables `cfgs` with
/// `cargo::rustc-cfg=...`: a build script does not see its own `rustc-cfg`,
/// so it passes them here (`"has_tls"`, `"backend=\"tls\""`).
pub fn export_services_with_cfg(cfgs: &[&str]) {
    if let Err(error) = try_export_services(cfgs, None) {
        println!("cargo::error={error}");
    }
}

/// [`export_services`] for a facade crate that re-exports provider
/// dependencies as modules (`pub use symfony_clock as clock;`): their
/// manifests are exported with its own, each path rewritten from
/// `symfony_clock::...` to `<facade>::clock::...`, so an application that
/// depends on the facade alone receives their services, named through the
/// facade. `modules` maps each provider's library name to its module. A
/// provider dependency missing from `modules` is an error; an entry whose
/// dependency is absent (an optional feature that is off) is skipped.
pub fn export_services_reexporting(modules: &[(&str, &str)]) {
    if let Err(error) = try_export_services(&[], Some(modules)) {
        println!("cargo::error={error}");
    }
}

/// The path generated code names the framework component `package`
/// (`symfony-routing`) by, in the crate being compiled: `::symfony::routing`
/// when that crate depends on the `symfony` facade, which re-exports every
/// component, else `::symfony_routing` (the component itself, or a crate
/// depending on it). Normal dependencies decide; dev dependencies count
/// only when the normal ones name neither `symfony` nor the component;
/// build dependencies do not count. Target conditions are not evaluated: a
/// dependency under `[target.<cfg>.dependencies]` counts on every target,
/// so `symfony` only under a target table is used even where that target
/// is not built. Read
/// from `CARGO_MANIFEST_DIR` and `CARGO_PKG_NAME`, which Cargo also sets
/// while rustc expands proc macros, so the attribute macros call it too. A
/// manifest that cannot be read gives the component's own name, and rustc
/// reports the path it cannot resolve.
pub fn component_path(package: &str) -> String {
    let manifest = env::var("CARGO_MANIFEST_DIR")
        .ok()
        .and_then(|dir| cargo_toml(&Path::new(&dir).join("Cargo.toml")).ok());
    match (manifest, env::var("CARGO_PKG_NAME")) {
        (Some(manifest), Ok(own)) => component_path_in(&manifest, &own, package),
        _ => format!("::{}", package.replace('-', "_")),
    }
}

/// The facade package, which re-exports `symfony-<module>` as `symfony::<module>`.
const FACADE: &str = "symfony";

/// [`component_path`] for the crate `own` with this manifest. Normal
/// dependencies decide, since the library and the binaries see only them;
/// dev dependencies only fill in a crate that uses `symfony` or the
/// component in its tests alone. The facade wins over the component, so a
/// component declared for some targets only is never named.
fn component_path_in(manifest: &Document, own: &str, package: &str) -> String {
    let direct = format!("::{}", package.replace('-', "_"));
    let Some(module) = package.strip_prefix("symfony-") else {
        return direct;
    };
    let through_facade = format!("::{FACADE}::{}", module.replace('-', "_"));
    if own == package {
        return direct;
    }
    let names = |dependencies: Vec<cargo_toml::Dependency>| -> Vec<String> {
        dependencies
            .into_iter()
            .map(|dependency| dependency.package.unwrap_or(dependency.key))
            .collect()
    };
    for table in [
        names(manifest.dependencies()),
        names(manifest.dev_dependencies()),
    ] {
        if table.iter().any(|name| name == FACADE) {
            return through_facade;
        }
        if table.iter().any(|name| name == package) {
            return direct;
        }
    }
    direct
}

/// Called by the application's build script: writes `OUT_DIR/container.rs`.
pub fn generate_container() {
    generate_container_with_cfg(&[]);
}

/// [`generate_container`] for a build script that also enables `cfgs` with
/// `cargo::rustc-cfg=...` (see [`export_services_with_cfg`]).
pub fn generate_container_with_cfg(cfgs: &[&str]) {
    if let Err(error) = try_generate_container(cfgs) {
        println!("cargo::error={error}");
    }
}

/// `reexports`: see [`export_services_reexporting`].
fn try_export_services(cfgs: &[&str], reexports: Option<&[(&str, &str)]>) -> Result<(), String> {
    let extra = parse_cfgs(cfgs)?;
    let cfg = |name: &str, value: Option<&str>| is_set(&extra, name, value);
    let package = env_var("CARGO_PKG_NAME")?;
    // A running build script does not get `CARGO_CRATE_NAME` (it is only
    // set while rustc compiles a crate), so the library name comes from
    // `[lib] name`, else from the package name.
    let manifest = cargo_toml(&manifest_path()?)?;
    check_runtime_name(&manifest, &cfg)?;
    let crate_name = manifest
        .string(&["lib", "name"])
        .map_or_else(|| package.replace('-', "_"), str::to_owned);
    let mut found = scan_current_crate(&crate_name, &cfg)?;
    if let Some(modules) = reexports {
        for provider in providers()? {
            let module = modules
                .iter()
                .find(|(crate_name, _)| *crate_name == provider.crate_name)
                .map(|(_, module)| *module)
                .ok_or_else(|| {
                    format!(
                        "`{}` exports services but `{package}` does not re-export it: add `(\"{}\", \"<module>\")` to the modules given to `export_services_reexporting`",
                        provider.package, provider.crate_name
                    )
                })?;
            let mut reexported = read_manifest(&provider)?;
            let from = format!("{}::", provider.crate_name);
            let to = format!("{crate_name}::{module}::");
            let paths = reexported
                .services
                .iter_mut()
                .map(|service| &mut service.path)
                .chain(
                    reexported
                        .traits
                        .iter_mut()
                        .map(|declared| &mut declared.path),
                )
                .chain(
                    reexported
                        .parameters
                        .iter_mut()
                        .map(|parameters| &mut parameters.path),
                );
            for path in paths {
                if let Some(rest) = path.strip_prefix(&from) {
                    *path = format!("{to}{rest}");
                }
            }
            found.append(&mut reexported);
        }
    }
    let path = Path::new(&env_var("OUT_DIR")?).join("services.manifest");
    let text = manifest_text(&found);
    fs::write(&path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    println!("cargo::metadata=services={}", path.display());
    println!("cargo::metadata=package={package}");
    println!("cargo::metadata=crate={crate_name}");
    Ok(())
}

/// The declarations a provider exports; its manifest is watched.
fn read_manifest(provider: &Provider) -> Result<Declarations, String> {
    println!("cargo::rerun-if-changed={}", provider.manifest);
    let text = fs::read_to_string(&provider.manifest).map_err(|error| match error.kind() {
        ErrorKind::NotFound => format!(
            "the service manifest of `{}` is missing ({}); run `cargo clean -p {}`",
            provider.package, provider.manifest, provider.package
        ),
        _ => format!("cannot read {}: {error}", provider.manifest),
    })?;
    let mut found = Declarations::default();
    for line in text.lines() {
        parse_manifest_line(line, &mut found).ok_or_else(|| {
            format!(
                "malformed line in {}: {line:?}; run `cargo clean -p {}`",
                provider.manifest, provider.package
            )
        })?;
    }
    Ok(found)
}

fn try_generate_container(cfgs: &[&str]) -> Result<(), String> {
    let extra = parse_cfgs(cfgs)?;
    let cfg = |name: &str, value: Option<&str>| is_set(&extra, name, value);
    let mut found = scan_current_crate("crate", &cfg)?;
    let manifest = cargo_toml(&manifest_path()?)?;
    check_runtime_name(&manifest, &cfg)?;
    let mut workspace = None;
    for provider in providers()? {
        if let Some(error) = rename_error(
            &manifest,
            &mut workspace,
            &provider.package,
            &provider.crate_name,
            &cfg,
        )? {
            return Err(error);
        }
        found.append(&mut read_manifest(&provider)?);
    }
    let runtime = component_path_in(&manifest, &env_var("CARGO_PKG_NAME")?, "symfony-container");
    let path = Path::new(&env_var("OUT_DIR")?).join("container.rs");
    fs::write(&path, graph::render(&found, &runtime))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// A direct dependency that exports services.
struct Provider {
    package: String,
    crate_name: String,
    manifest: String,
}

fn providers() -> Result<Vec<Provider>, String> {
    let mut providers = Vec::new();
    // `vars_os`: an unrelated variable that is not UTF-8 must not stop the build.
    for (key, value) in env::vars_os() {
        let Some(links) = key
            .to_str()
            .and_then(|key| key.strip_prefix("DEP_"))
            .and_then(|key| key.strip_suffix("_SERVICES"))
        else {
            continue;
        };
        let manifest = value
            .into_string()
            .map_err(|_| format!("`DEP_{links}_SERVICES` is not valid UTF-8"))?;
        providers.push(Provider {
            package: env_var(&format!("DEP_{links}_PACKAGE"))?,
            crate_name: env_var(&format!("DEP_{links}_CRATE"))?,
            manifest,
        });
    }
    providers.sort_by(|a, b| a.package.cmp(&b.package));
    Ok(providers)
}

/// `#[service]` and the generated code name the runtime `::symfony_container`.
fn check_runtime_name(manifest: &Document, cfg: Cfg) -> Result<(), String> {
    match rename_error(
        manifest,
        &mut None,
        "symfony-container",
        "symfony_container",
        cfg,
    )? {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// The error for a dependency key that renames `package`, whose library is
/// `crate_name`, if there is one. `workspace` caches the workspace root
/// manifest, read on first need. Dependencies of another target are skipped.
fn rename_error(
    manifest: &Document,
    workspace: &mut Option<Document>,
    package_name: &str,
    crate_name: &str,
    cfg: Cfg,
) -> Result<Option<String>, String> {
    for dependency in manifest.dependencies() {
        if let Some(target) = &dependency.target
            && !target_active(target, cfg)?
        {
            continue;
        }
        let (package, inherited) = if dependency.workspace {
            if workspace.is_none() {
                let manifest_dir = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
                *workspace = Some(workspace_root(&manifest_dir, manifest)?);
            }
            let package = workspace.as_ref().and_then(|root| {
                root.workspace_dependencies()
                    .into_iter()
                    .find(|entry| entry.key == dependency.key)
                    .and_then(|entry| entry.package)
            });
            (package, true)
        } else {
            (dependency.package, false)
        };
        // Without `package`, the extern name is the library name already.
        if package.as_deref() != Some(package_name)
            || dependency.key.replace('-', "_") == crate_name
        {
            continue;
        }
        let place = if inherited {
            "in `[workspace.dependencies]` and inherited with `workspace = true`"
        } else {
            "in Cargo.toml"
        };
        return Ok(Some(format!(
            "`{package_name}` is renamed to `{}` {place}; the generated code names it by its library name `{crate_name}`, so remove the rename",
            dependency.key
        )));
    }
    Ok(None)
}

/// The workspace root manifest: the one `package.workspace` points to, else
/// the nearest `Cargo.toml` with a `[workspace]` table, from the package up.
fn workspace_root(manifest_dir: &Path, manifest: &Document) -> Result<Document, String> {
    if let Some(root) = manifest.string(&["package", "workspace"]) {
        let path = manifest_dir.join(root).join("Cargo.toml");
        println!("cargo::rerun-if-changed={}", path.display());
        return cargo_toml(&path);
    }
    for dir in manifest_dir.ancestors() {
        let path = dir.join("Cargo.toml");
        if !path.is_file() {
            continue;
        }
        let document = cargo_toml(&path)?;
        if document.is_workspace_root() {
            println!("cargo::rerun-if-changed={}", path.display());
            return Ok(document);
        }
    }
    Err(format!(
        "a dependency of {} uses `workspace = true`, but no parent Cargo.toml declares `[workspace]`",
        manifest_dir.display()
    ))
}

/// Whether a `[target.<target>.dependencies]` table applies to this build:
/// `<target>` is `cfg(...)` or a target triple.
fn target_active(target: &str, cfg: Cfg) -> Result<bool, String> {
    let Some(predicate) = target
        .strip_prefix("cfg(")
        .and_then(|t| t.strip_suffix(')'))
    else {
        return Ok(env::var("TARGET").is_ok_and(|triple| triple == target));
    };
    let tokens = predicate
        .parse()
        .map_err(|error| format!("`[target.'{target}']`: {error}"))?;
    let predicate =
        cfg::parse(tokens).map_err(|error| format!("`[target.'{target}']`: {error}"))?;
    // Cargo never sets `test` for target tables.
    Ok(predicate.holds(cfg))
}

fn scan_current_crate(crate_path: &str, cfg: Cfg) -> Result<Declarations, String> {
    let manifest_dir = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
    let package = env_var("CARGO_PKG_NAME")?;
    let lib = manifest_dir.join("src/lib.rs");
    let root = if lib.is_file() {
        lib
    } else {
        manifest_dir.join("src/main.rs")
    };
    // The directory catches new module files. Every scanned file is also
    // listed, as written and resolved, so a file outside `src` (`#[path]`)
    // and a symlink on the way are watched too.
    println!("cargo::rerun-if-changed=Cargo.toml");
    println!("cargo::rerun-if-changed=src");
    let (found, files) = scan::scan_crate(&manifest_dir, &package, &root, crate_path, cfg)?;
    for file in &files {
        println!("cargo::rerun-if-changed={}", file.display());
    }
    Ok(found)
}

/// `cfgs` given to `*_with_cfg`: `name` or `name="value"`.
fn parse_cfgs(cfgs: &[&str]) -> Result<Vec<(String, Option<String>)>, String> {
    cfgs.iter()
        .map(|cfg| match cfg.split_once('=') {
            None => Ok((cfg.trim().to_owned(), None)),
            Some((name, value)) => {
                let value = value.trim();
                let value = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .ok_or_else(|| {
                        format!("cfg `{cfg}`: the value must be quoted, as in `name=\"value\"`")
                    })?;
                Ok((name.trim().to_owned(), Some(value.to_owned())))
            }
        })
        .collect()
}

/// Whether a configuration option is set for the crate being built: given
/// in `extra`, or in the `CARGO_CFG_<NAME>` variable Cargo gives build
/// scripts (`CARGO_CFG_FEATURE` lists features by their exact names).
fn is_set(extra: &[(String, Option<String>)], name: &str, value: Option<&str>) -> bool {
    if extra
        .iter()
        .any(|(n, v)| n == name && v.as_deref() == value)
    {
        return true;
    }
    let set = env::var(format!("CARGO_CFG_{}", name.to_uppercase()));
    match value {
        None => set.is_ok(),
        Some(value) => set.is_ok_and(|values| values.split(',').any(|v| v == value)),
    }
}

fn manifest_path() -> Result<PathBuf, String> {
    Ok(PathBuf::from(env_var("CARGO_MANIFEST_DIR")?).join("Cargo.toml"))
}

fn cargo_toml(path: &Path) -> Result<Document, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    cargo_toml::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// The manifest a provider exports: one tab-separated record per line,
/// its kind first.
fn manifest_text(found: &Declarations) -> String {
    let mut text = String::new();
    for service in &found.services {
        let dependencies: Vec<String> = service
            .dependencies
            .iter()
            .map(|dependency| match dependency {
                Dependency::Service(name) => format!("service:{name}"),
                Dependency::Trait(name) => format!("trait:{name}"),
                Dependency::Tagged(name) => format!("tagged:{name}"),
                Dependency::Env(name) => format!("env:{name}"),
                Dependency::Param(name) => format!("param:{name}"),
                Dependency::Channel(name) => format!("channel:{name}"),
            })
            .collect();
        text += &format!(
            "service\t{}\t{}\t{}\t{}\t{}\n",
            service.path,
            service.location,
            service.scope.as_str(),
            dependencies.join(","),
            service.decorates.as_ref().map_or_else(
                || "-".to_owned(),
                |(name, priority)| format!("{name}:{priority}")
            )
        );
    }
    for declared in &found.traits {
        text += &format!(
            "trait\t{}\t{}\t{}\n",
            declared.path,
            declared.location,
            if declared.autoconfigure {
                "autoconfigure"
            } else {
                "-"
            }
        );
    }
    for found in &found.impls {
        text += &format!(
            "impl\t{}\t{}\t{}\t{}\t{}\n",
            found.trait_name,
            found.self_name,
            found.location,
            if found.alias { "alias" } else { "-" },
            found
                .tag
                .map_or_else(|| "-".to_owned(), |priority| priority.to_string())
        );
    }
    for parameters in &found.parameters {
        text += &format!(
            "parameters\t{}\t{}\t{}\n",
            parameters.path,
            parameters.location,
            parameters.fields.join(",")
        );
    }
    for channels in &found.channels {
        text += &format!(
            "channels\t{}\t{}\n",
            channels.location,
            channels.names.join(",")
        );
    }
    text
}

/// Reads one line of [`manifest_text`] into `found`.
fn parse_manifest_line(line: &str, found: &mut Declarations) -> Option<()> {
    let fields: Vec<&str> = line.split('\t').collect();
    match fields.as_slice() {
        ["service", path, location, scope, dependencies, decorates] => {
            found.services.push(ServiceInfo {
                path: (*path).to_owned(),
                location: (*location).to_owned(),
                scope: Scope::from_manifest(scope)?,
                dependencies: dependencies
                    .split(',')
                    .filter(|d| !d.is_empty())
                    .map(|dependency| match dependency.split_once(':')? {
                        ("service", name) => Some(Dependency::Service(name.to_owned())),
                        ("trait", name) => Some(Dependency::Trait(name.to_owned())),
                        ("tagged", name) => Some(Dependency::Tagged(name.to_owned())),
                        ("env", name) => Some(Dependency::Env(name.to_owned())),
                        ("param", name) => Some(Dependency::Param(name.to_owned())),
                        ("channel", name) => Some(Dependency::Channel(name.to_owned())),
                        _ => None,
                    })
                    .collect::<Option<_>>()?,
                decorates: match *decorates {
                    "-" => None,
                    decorates => {
                        let (name, priority) = decorates.split_once(':')?;
                        Some((name.to_owned(), priority.parse().ok()?))
                    }
                },
            });
        }
        ["trait", path, location, autoconfigure] => found.traits.push(TraitInfo {
            path: (*path).to_owned(),
            location: (*location).to_owned(),
            autoconfigure: match *autoconfigure {
                "autoconfigure" => true,
                "-" => false,
                _ => return None,
            },
        }),
        ["impl", trait_name, self_name, location, alias, tag] => found.impls.push(ImplInfo {
            trait_name: (*trait_name).to_owned(),
            self_name: (*self_name).to_owned(),
            location: (*location).to_owned(),
            alias: match *alias {
                "alias" => true,
                "-" => false,
                _ => return None,
            },
            tag: match *tag {
                "-" => None,
                priority => Some(priority.parse().ok()?),
            },
        }),
        ["parameters", path, location, fields] => found.parameters.push(ParametersInfo {
            path: (*path).to_owned(),
            location: (*location).to_owned(),
            fields: fields
                .split(',')
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect(),
        }),
        ["channels", location, names] => found.channels.push(ChannelsInfo {
            location: (*location).to_owned(),
            names: names
                .split(',')
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect(),
        }),
        _ => return None,
    }
    Some(())
}

fn env_var(key: &str) -> Result<String, String> {
    env::var(key).map_err(|_| format!("Cargo did not set `{key}` as UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rename(
        app: &str,
        workspace: Option<&str>,
        package: &str,
        crate_name: &str,
    ) -> Option<String> {
        let app = cargo_toml::parse(app).unwrap();
        let mut workspace = workspace.map(|text| cargo_toml::parse(text).unwrap());
        // Only `target_feature = "sse4.2"` is set.
        let cfg =
            |name: &str, value: Option<&str>| (name, value) == ("target_feature", Some("sse4.2"));
        rename_error(&app, &mut workspace, package, crate_name, &cfg).unwrap()
    }

    #[test]
    fn rename_for_another_target_is_ignored() {
        let app = "[dependencies]\nsymfony-container = { path = \"../c\" }\n\
                   [target.'cfg(windows)'.dependencies]\ndi = { package = \"symfony-container\", path = \"../c\" }\n\
                   [target.x86_64-pc-windows-msvc.dependencies]\ndi = { package = \"symfony-container\" }\n";
        assert_eq!(
            rename(app, None, "symfony-container", "symfony_container"),
            None
        );
    }

    #[test]
    fn components_are_named_through_the_facade_only_without_a_direct_dependency() {
        let path = |manifest: &str, own: &str| {
            component_path_in(
                &cargo_toml::parse(manifest).unwrap(),
                own,
                "symfony-http-kernel",
            )
        };
        let facade = "[dependencies]\nsymfony = { path = \"../symfony\" }\n";
        assert_eq!(path(facade, "app"), "::symfony::http_kernel");
        let both = "[dependencies]\nsymfony.workspace = true\nsymfony-http-kernel = \"0\"\n";
        assert_eq!(path(both, "app"), "::symfony::http_kernel");
        // A component declared for another target only is not reachable on
        // this one: the facade, which re-exports it, is named instead.
        let other_target = "[dependencies]\nsymfony = { path = \"../symfony\" }\n\
                            [target.'cfg(windows)'.dependencies]\nsymfony-http-kernel = \"0\"\n";
        assert_eq!(path(other_target, "app"), "::symfony::http_kernel");
        let component =
            "[dependencies]\nsymfony-http-kernel = \"0\"\n[dev-dependencies]\nsymfony = \"0\"\n";
        assert_eq!(path(component, "app"), "::symfony_http_kernel");
        assert_eq!(path(facade, "symfony-http-kernel"), "::symfony_http_kernel");
        assert_eq!(path("[dependencies]\n", "app"), "::symfony_http_kernel");
        let dev = "[dev-dependencies]\nsymfony = { path = \"../symfony\" }\n";
        assert_eq!(path(dev, "app"), "::symfony::http_kernel");
        let build = "[build-dependencies]\nsymfony = { path = \"../symfony\" }\n";
        assert_eq!(path(build, "app"), "::symfony_http_kernel");
        // The library sees normal dependencies only: a component in the dev
        // dependencies does not override the facade.
        let component_for_tests = "[dependencies]\nsymfony = { path = \"../symfony\" }\n\
                                   [dev-dependencies]\nsymfony-http-kernel = { path = \"../k\" }\n";
        assert_eq!(path(component_for_tests, "app"), "::symfony::http_kernel");
    }

    #[test]
    fn cfgs_passed_by_the_build_script_are_set() {
        let extra = parse_cfgs(&["has_tls", "backend=\"rustls\""]).unwrap();
        assert!(is_set(&extra, "has_tls", None));
        assert!(is_set(&extra, "backend", Some("rustls")));
        assert!(!is_set(&extra, "backend", Some("native")));
        assert_eq!(
            parse_cfgs(&["backend=rustls"]).unwrap_err(),
            "cfg `backend=rustls`: the value must be quoted, as in `name=\"value\"`"
        );
    }

    #[test]
    fn renamed_provider_is_found_by_its_key() {
        let message = "`my-bundle` is renamed to `mailer` in Cargo.toml; the generated code names it by its library name `my_bundle`, so remove the rename";
        for app in [
            "[dependencies]\nmailer = { package = \"my-bundle\", path = \"../b\" }\n",
            "[dependencies.mailer]\npackage = \"my-bundle\"\n",
            "[target.'cfg(target_feature = \"sse4.2\")'.dependencies.mailer]\npackage = \"my-bundle\"\n",
        ] {
            assert_eq!(
                rename(app, None, "my-bundle", "my_bundle").as_deref(),
                Some(message),
                "{app}"
            );
        }
    }

    #[test]
    fn dependency_keyed_package_that_renames_a_provider_is_reported() {
        let app = "[dependencies]\npackage = { package = \"my-bundle\", path = \"../b\" }\n";
        assert_eq!(
            rename(app, None, "my-bundle", "my_bundle").as_deref(),
            Some(
                "`my-bundle` is renamed to `package` in Cargo.toml; the generated code names it by its library name `my_bundle`, so remove the rename"
            )
        );
    }

    #[test]
    fn rename_inherited_from_the_workspace_is_reported() {
        let workspace = "[workspace]\nmembers = [\"app\"]\n[workspace.dependencies]\nmailer = { package = \"my-bundle\", path = \"b\" }\n";
        assert_eq!(
            rename(
                "[dependencies]\nmailer.workspace = true\n",
                Some(workspace),
                "my-bundle",
                "my_bundle"
            )
            .as_deref(),
            Some(
                "`my-bundle` is renamed to `mailer` in `[workspace.dependencies]` and inherited with `workspace = true`; the generated code names it by its library name `my_bundle`, so remove the rename"
            )
        );
        let plain = "[workspace]\n[workspace.dependencies]\nmy-bundle = { path = \"b\" }\n";
        assert_eq!(
            rename(
                "[dependencies]\nmy-bundle = { workspace = true }\n",
                Some(plain),
                "my-bundle",
                "my_bundle"
            ),
            None
        );
    }

    #[test]
    fn keys_that_keep_the_library_name_are_no_rename() {
        for app in [
            "[dependencies]\n\"my-bundle\" = { package = \"my-bundle\", path = \"../b\" }\n",
            "[dependencies]\nmy_bundle = { package = \"my-bundle\" }\n",
            "[dependencies]\n# mailer = { package = \"my-bundle\" }\nmy-bundle = { path = \"../b\" }\n",
            "[dev-dependencies]\nmailer = { package = \"my-bundle\" }\n",
        ] {
            assert_eq!(rename(app, None, "my-bundle", "my_bundle"), None, "{app}");
        }
        // `[lib] name = "bundle"`: the key `bundle` is the library name.
        assert_eq!(
            rename(
                "[dependencies]\nbundle = { package = \"my-bundle\" }\n",
                None,
                "my-bundle",
                "bundle"
            ),
            None
        );
    }

    #[test]
    fn manifest_lines_round_trip_and_reject_garbage() {
        let found = Declarations {
            services: vec![ServiceInfo {
                path: "bundle::log::Logger".to_owned(),
                location: "bundle/src/log.rs:3".to_owned(),
                scope: Scope::Request,
                dependencies: vec![
                    Dependency::Service("Clock".to_owned()),
                    Dependency::Trait("Format".to_owned()),
                    Dependency::Tagged("Format".to_owned()),
                    Dependency::Env("LOG_LEVEL".to_owned()),
                    Dependency::Param("channel".to_owned()),
                    Dependency::Channel("mailer".to_owned()),
                ],
                decorates: Some(("Format".to_owned(), -7)),
            }],
            traits: vec![TraitInfo {
                path: "bundle::Format".to_owned(),
                location: "bundle/src/lib.rs:1".to_owned(),
                autoconfigure: true,
            }],
            impls: vec![ImplInfo {
                trait_name: "Format".to_owned(),
                self_name: "Plain".to_owned(),
                location: "bundle/src/lib.rs:9".to_owned(),
                alias: true,
                tag: Some(-2),
            }],
            parameters: vec![ParametersInfo {
                path: "bundle::Parameters".to_owned(),
                location: "bundle/src/lib.rs:12".to_owned(),
                fields: vec!["channel".to_owned(), "r#type".to_owned()],
            }],
            channels: vec![ChannelsInfo {
                location: "bundle/src/lib.rs:20".to_owned(),
                names: vec!["mailer".to_owned(), "payment".to_owned()],
            }],
        };
        let mut read = Declarations::default();
        for line in manifest_text(&found).lines() {
            parse_manifest_line(line, &mut read).unwrap();
        }
        assert_eq!(read, found);
        let mut ignored = Declarations::default();
        for garbage in [
            "service\tbundle::log::Logger\tbundle/src/log.rs:3\t",
            "service\ta\tb\tsession\t",
            "service\ta\tb\tshared\tarc:Clock\t-",
            "service\ta\tb\tshared\t\tFormat",
            "impl\tFormat\tPlain\tbundle/src/lib.rs:9\tyes\t-",
            "impl\tFormat\tPlain\tbundle/src/lib.rs:9\talias\thigh",
            "bundle::log::Logger\tbundle/src/log.rs:3\tshared\t",
        ] {
            assert!(
                parse_manifest_line(garbage, &mut ignored).is_none(),
                "{garbage}"
            );
        }
    }

    #[test]
    fn workspace_root_follows_package_workspace() {
        let dir = env::temp_dir().join(format!(
            "symfony-container-codegen-root-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("root")).unwrap();
        fs::create_dir_all(dir.join("member")).unwrap();
        fs::write(
            dir.join("root/Cargo.toml"),
            "[workspace]\nmembers = [\"../member\"]\n[workspace.dependencies]\nmailer = { package = \"my-bundle\", path = \"b\" }\n",
        )
        .unwrap();
        let member =
            cargo_toml::parse("[package]\nname = \"app\"\nworkspace = \"../root\"\n").unwrap();
        let root = workspace_root(&dir.join("member"), &member).unwrap();
        assert_eq!(
            root.workspace_dependencies()[0].package.as_deref(),
            Some("my-bundle")
        );
    }
}
