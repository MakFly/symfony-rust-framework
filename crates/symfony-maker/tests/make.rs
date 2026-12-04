//! End to end: the generators run on copies of `tests/fixtures/project`,
//! a project with the skeleton's layout, which is then built and run.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use symfony_maker::{MakeError, make_controller, make_entity, make_service};

fn framework() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("maker-target")
}

/// A fresh copy of the fixture project named `name`, its `symfony`
/// dependency pointing at this framework, with the framework's lock file
/// so Cargo resolves the same versions.
fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("remove the previous copy");
    }
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project"),
        &dir,
    );
    let manifest = dir.join("Cargo.toml");
    let symfony = framework().join("crates/symfony");
    let content = read(&manifest).replace("{symfony}", &symfony.display().to_string());
    fs::write(&manifest, content).expect("write Cargo.toml");
    fs::copy(framework().join("Cargo.lock"), dir.join("Cargo.lock")).expect("copy Cargo.lock");
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the copy");
    for entry in fs::read_dir(from).expect("read the fixture") {
        let entry = entry.expect("read the fixture");
        let destination = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &destination);
        } else {
            fs::copy(entry.path(), destination).expect("copy a fixture file");
        }
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn assert_success(output: &Output, what: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{what} must succeed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// The project after `make:controller ProductController`, `make:service
/// Mailer` and `make:entity Product --field title --field price:f64`,
/// built once: its directory and its `bin/console`.
fn generated() -> &'static (PathBuf, PathBuf) {
    static GENERATED: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    GENERATED.get_or_init(|| {
        let dir = project("maker-generated");
        make_controller(&dir, "ProductController").expect("make:controller");
        make_service(&dir, "Mailer").expect("make:service");
        make_entity(
            &dir,
            "Product",
            &["title".to_owned(), "price:f64".to_owned()],
        )
        .expect("make:entity");
        let output = Command::new(std::env::var("CARGO").expect("cargo test sets CARGO"))
            .args(["build", "--quiet", "--color", "never", "--manifest-path"])
            .arg(dir.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(target_dir())
            .output()
            .expect("run cargo build");
        assert_success(&output, "building the generated project");
        let console = target_dir().join("debug/console");
        (dir, console)
    })
}

/// Runs the generated project's `bin/console` on `project`.
fn console(project: &Path, args: &[&str]) -> Output {
    Command::new(&generated().1)
        .args(args)
        .env("CARGO_MANIFEST_DIR", project)
        .output()
        .expect("run bin/console")
}

#[test]
fn generated_project_compiles() {
    let (dir, _) = generated();
    assert!(dir.join("src/Controller/product.rs").is_file());
    assert!(dir.join("src/Service/mailer.rs").is_file());
    assert!(dir.join("src/Entity/product.rs").is_file());
    assert!(dir.join("src/Repository/product_repository.rs").is_file());
}

#[test]
fn generated_controller_is_routed() {
    let (dir, _) = generated();
    let routes = assert_success(&console(dir, &["debug:router"]), "debug:router");
    assert!(routes.contains("product_index"), "{routes}");
    assert!(routes.contains("/product"), "{routes}");
}

#[test]
fn generated_service_and_repository_are_autowired() {
    let (dir, _) = generated();
    let services = assert_success(&console(dir, &["debug:container"]), "debug:container");
    assert!(services.contains("Mailer"), "{services}");
    assert!(services.contains("ProductRepository"), "{services}");
}

#[test]
fn console_has_the_make_commands() {
    let (dir, _) = generated();
    let help = assert_success(&console(dir, &["--help"]), "--help");
    for command in ["make:controller", "make:service", "make:entity"] {
        assert!(help.contains(&format!("  {command} ")), "{help}");
    }
}

#[test]
fn make_command_writes_into_the_project_it_runs_on() {
    let dir = project("maker-console");
    let stdout = assert_success(
        &console(&dir, &["make:service", "AuditLog"]),
        "make:service AuditLog",
    );
    assert!(
        stdout.starts_with(" created: src/Service/audit_log.rs\n updated: src/Service/mod.rs\n"),
        "{stdout}"
    );
    assert!(read(&dir.join("src/Service/mod.rs")).contains("pub use audit_log::AuditLog;"));
}

#[test]
fn make_command_prints_why_it_failed() {
    let dir = project("maker-console-error");
    let output = console(&dir, &["make:controller", "2fa"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[ERROR] `2fa` is not a valid name"),
        "{stderr}"
    );
}

#[test]
fn an_existing_file_is_not_overwritten() {
    let dir = project("maker-exists");
    make_service(&dir, "Mailer").expect("first make:service");
    fs::write(dir.join("src/Service/mailer.rs"), "// mine\n").expect("edit the service");
    assert_eq!(
        make_service(&dir, "mailer"),
        Err(MakeError::Exists("src/Service/mailer.rs".to_owned()))
    );
    assert_eq!(read(&dir.join("src/Service/mailer.rs")), "// mine\n");
}

#[test]
fn a_failing_command_changes_no_file() {
    let dir = project("maker-atomic");
    fs::remove_file(dir.join("src/Repository/mod.rs")).expect("remove src/Repository/mod.rs");
    let entities = read(&dir.join("src/Entity/mod.rs"));
    assert_eq!(
        make_entity(&dir, "Product", &[]),
        Err(MakeError::Missing("src/Repository/mod.rs".to_owned()))
    );
    assert!(!dir.join("src/Entity/product.rs").exists());
    assert_eq!(read(&dir.join("src/Entity/mod.rs")), entities);
}

#[test]
fn a_route_is_listed_once() {
    let dir = project("maker-route-once");
    fs::write(
        dir.join("config/routes.rs"),
        read(&dir.join("config/routes.rs")).replace(
            "controller::home::index",
            "controller::home::index, controller::product::index",
        ),
    )
    .expect("list the route");
    assert_eq!(
        make_controller(&dir, "Product"),
        Err(MakeError::AlreadyRouted(
            "controller::product::index".to_owned()
        ))
    );
    assert!(!dir.join("src/Controller/product.rs").exists());
}

/// The commands write into the sources: a build without debug assertions,
/// as a release build, has none of them.
#[test]
fn a_build_without_debug_assertions_has_no_make_command() {
    let dir = project("maker-no-debug");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("maker-target-no-debug");
    let output = Command::new(std::env::var("CARGO").expect("cargo test sets CARGO"))
        .args(["run", "--quiet", "--color", "never", "--config"])
        .arg("profile.dev.debug-assertions=false")
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(target)
        .args(["--", "--help"])
        .output()
        .expect("run cargo run");
    let help = assert_success(&output, "console --help without debug assertions");
    assert!(help.contains("  serve "), "{help}");
    assert!(!help.contains("make:"), "{help}");
}
