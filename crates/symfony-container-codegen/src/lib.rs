//! Build-script side of the container: service discovery and graph checks (US-3.1, DEV-SFR-13).
//!
//! Discovery uses Cargo `links` metadata (decision of the US-3.0 spike,
//! DEV-SFR-12):
//! - a provider crate (framework component, bundle) declares
//!   `links = "<unique name>"` and calls [`export_services`] from its build
//!   script. It scans its own sources for `#[service]` structs, writes a
//!   manifest in `OUT_DIR` and prints `cargo::metadata=services=<path>`,
//!   `package=<package>` and `crate=<library name>`;
//! - Cargo hands those values to the build script of every direct dependent
//!   as `DEP_<LINKS>_SERVICES`, `DEP_<LINKS>_PACKAGE` and `DEP_<LINKS>_CRATE`.
//!   The application calls [`generate_container`] from its build script: it
//!   scans its own sources, reads every manifest and writes
//!   `OUT_DIR/container.rs`, which the application includes at its crate
//!   root with `include!(concat!(env!("OUT_DIR"), "/container.rs"));`.
//!
//! An invalid declaration or build environment stops the build script with
//! `cargo::error=`; an invalid graph (a dependency nobody provides, a cycle,
//! two services with the same name, a shared service depending on a
//! request-scoped one) becomes a `compile_error!` in the generated container.
//!
//! The generated code defines `Container` (shared services, built once) and
//! `RequestScope` (request-scoped services, built at most once per scope),
//! both looked up by type through `symfony_container::Provide<T>`.
//!
//! Limits:
//! - the scanner starts at `src/lib.rs` (or `src/main.rs` when there is no
//!   library) and follows `mod` declarations: inline modules, `x.rs`,
//!   `x/mod.rs` and `#[path]`. It evaluates `#[cfg]` on structs and modules
//!   from the `CARGO_CFG_*` and `CARGO_FEATURE_*` variables; `cfg(test)` is
//!   false, since the library and its tests share one build script run, so
//!   a service declared only for tests is not in the container. `cfg_attr`
//!   and items produced by macros are not seen;
//! - only direct dependencies are seen: a service of a crate the application
//!   does not depend on directly is reported as provided by no service;
//! - dependencies are matched by the last segment of the type name, since a
//!   build script cannot resolve `use` paths in general. `use ... as Alias`
//!   in the service's own module and `Arc<Self>` are followed; a `type`
//!   alias is not. Two services with the same name are rejected;
//! - generated code names a service by its module path, so the struct and
//!   its modules must be visible from the crate root (public for providers);
//! - only the application validates the graph: a provider whose service
//!   depends on a type nobody provides compiles on its own, and the error
//!   shows up in the first application that builds a container with it;
//! - a provider or `symfony-container` itself renamed in the dependencies
//!   (directly, or in `[workspace.dependencies]` and inherited with
//!   `workspace = true`) is rejected with an error naming the package and the
//!   key, because the generated code names them by their library name. The
//!   workspace root is `package.workspace` when set, else the nearest parent
//!   `Cargo.toml` with a `[workspace]` table. A crate without a build script
//!   that renames `symfony-container` gets rustc's unresolved path error;
//! - when a provider's manifest is deleted while Cargo still holds the
//!   provider as fresh, the application's build script stops with an error
//!   naming the manifest and `cargo clean -p <provider>`. Making the provider
//!   rerun instead would need `rerun-if-changed` on a file that its own build
//!   script writes, so the provider would rerun on every build.

mod cargo_toml;
mod declaration;
mod graph;
mod scan;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{env, fs};

pub use declaration::{Scope, parse_service_args, service_dependencies};

use cargo_toml::Document;
use scan::ServiceInfo;

/// Called by a provider crate's build script: exports its services to the
/// build scripts of the crates that depend on it.
pub fn export_services() {
    if let Err(error) = try_export_services() {
        println!("cargo::error={error}");
    }
}

/// Called by the application's build script: writes `OUT_DIR/container.rs`.
pub fn generate_container() {
    if let Err(error) = try_generate_container() {
        println!("cargo::error={error}");
    }
}

fn try_export_services() -> Result<(), String> {
    let package = env_var("CARGO_PKG_NAME")?;
    // A running build script does not get `CARGO_CRATE_NAME` (it is only
    // set while rustc compiles a crate), so the library name comes from
    // `[lib] name`, else from the package name.
    let manifest = cargo_toml(&manifest_path()?)?;
    check_runtime_name(&manifest)?;
    let crate_name = manifest
        .string(&["lib", "name"])
        .map_or_else(|| package.replace('-', "_"), str::to_owned);
    let services = scan_current_crate(&crate_name)?;
    let path = Path::new(&env_var("OUT_DIR")?).join("services.manifest");
    let text: String = services
        .iter()
        .map(|s| {
            format!(
                "{}\t{}\t{}\t{}\n",
                s.path,
                s.location,
                s.scope.as_str(),
                s.dependencies.join(",")
            )
        })
        .collect();
    fs::write(&path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    println!("cargo::metadata=services={}", path.display());
    println!("cargo::metadata=package={package}");
    println!("cargo::metadata=crate={crate_name}");
    Ok(())
}

fn try_generate_container() -> Result<(), String> {
    let mut services = scan_current_crate("crate")?;
    let manifest = cargo_toml(&manifest_path()?)?;
    check_runtime_name(&manifest)?;
    let mut workspace = None;
    for provider in providers()? {
        if let Some(error) = rename_error(
            &manifest,
            &mut workspace,
            &provider.package,
            &provider.crate_name,
        )? {
            return Err(error);
        }
        println!("cargo::rerun-if-changed={}", provider.manifest);
        let text = fs::read_to_string(&provider.manifest).map_err(|error| match error.kind() {
            ErrorKind::NotFound => format!(
                "the service manifest of `{}` is missing ({}); run `cargo clean -p {}`",
                provider.package, provider.manifest, provider.package
            ),
            _ => format!("cannot read {}: {error}", provider.manifest),
        })?;
        for line in text.lines() {
            services.push(parse_manifest_line(line).ok_or_else(|| {
                format!(
                    "malformed line in {}: {line:?}; run `cargo clean -p {}`",
                    provider.manifest, provider.package
                )
            })?);
        }
    }
    let path = Path::new(&env_var("OUT_DIR")?).join("container.rs");
    fs::write(&path, graph::render(&services))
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
fn check_runtime_name(manifest: &Document) -> Result<(), String> {
    match rename_error(
        manifest,
        &mut None,
        "symfony-container",
        "symfony_container",
    )? {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// The error for a dependency key that renames `package`, whose library is
/// `crate_name`, if there is one. `workspace` caches the workspace root
/// manifest, read on first need.
fn rename_error(
    manifest: &Document,
    workspace: &mut Option<Document>,
    package_name: &str,
    crate_name: &str,
) -> Result<Option<String>, String> {
    for dependency in manifest.dependencies() {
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

fn scan_current_crate(crate_path: &str) -> Result<Vec<ServiceInfo>, String> {
    let manifest_dir = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
    let package = env_var("CARGO_PKG_NAME")?;
    let lib = manifest_dir.join("src/lib.rs");
    let root = if lib.is_file() {
        lib
    } else {
        manifest_dir.join("src/main.rs")
    };
    // The directory catches new module files; files outside it (`#[path]`)
    // are listed one by one.
    println!("cargo::rerun-if-changed=Cargo.toml");
    println!("cargo::rerun-if-changed=src");
    let (services, files) = scan::scan_crate(&manifest_dir, &package, &root, crate_path, &cfg)?;
    // Scanned files are canonical: compare them with the canonical `src`.
    let src = fs::canonicalize(manifest_dir.join("src"))
        .map_err(|error| format!("cannot resolve {}/src: {error}", manifest_dir.display()))?;
    for file in files.iter().filter(|file| !file.starts_with(&src)) {
        println!("cargo::rerun-if-changed={}", file.display());
    }
    Ok(services)
}

/// Answers a `#[cfg]` predicate for the crate being built, from the
/// `CARGO_CFG_*` and `CARGO_FEATURE_*` variables Cargo gives build scripts.
/// `test` is false: the container is shared by the library and its tests.
fn cfg(name: &str, value: Option<&str>) -> bool {
    match (name, value) {
        ("test", _) => false,
        ("feature", Some(feature)) => env::var_os(format!(
            "CARGO_FEATURE_{}",
            feature.to_uppercase().replace('-', "_")
        ))
        .is_some(),
        (name, value) => {
            let set = env::var(format!("CARGO_CFG_{}", name.to_uppercase()));
            match value {
                None => set.is_ok(),
                Some(value) => set.is_ok_and(|values| values.split(',').any(|v| v == value)),
            }
        }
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

fn parse_manifest_line(line: &str) -> Option<ServiceInfo> {
    let mut parts = line.split('\t');
    let (path, location, scope, dependencies) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some(ServiceInfo {
        path: path.to_owned(),
        location: location.to_owned(),
        scope: Scope::from_manifest(scope)?,
        dependencies: dependencies
            .split(',')
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
            .collect(),
    })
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
        rename_error(&app, &mut workspace, package, crate_name).unwrap()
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
        let service =
            parse_manifest_line("bundle::log::Logger\tbundle/src/log.rs:3\trequest\tClock,Format")
                .unwrap();
        assert_eq!(service.path, "bundle::log::Logger");
        assert_eq!(service.scope, Scope::Request);
        assert_eq!(service.dependencies, ["Clock", "Format"]);
        assert!(parse_manifest_line("bundle::log::Logger\tbundle/src/log.rs:3\t").is_none());
        assert!(parse_manifest_line("a\tb\tsession\t").is_none());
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
