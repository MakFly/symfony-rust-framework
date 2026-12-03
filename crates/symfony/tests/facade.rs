//! End-to-end checks of the facade on the crates of the `tests/fixtures`
//! workspace (see its `Cargo.toml`): `app` depends on `symfony` alone.
//!
//! The pattern is the one of `symfony-container/tests/fixtures.rs`: Cargo
//! runs on the fixtures with a target dir under this crate's
//! `CARGO_TARGET_TMPDIR`, a crate that must not compile has its normalized
//! stderr frozen in `expected.stderr`, and the app's own tests are run one
//! by one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

/// One Cargo run at a time: concurrent runs on one target dir would print
/// lock messages into the frozen stderr.
static CARGO: Mutex<()> = Mutex::new(());

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("facade-fixtures")
}

/// Runs Cargo on the fixtures; the target dir and the build dir (where
/// `OUT_DIR` lives) are both set on the command line, which wins over the
/// environment and any `.cargo/config.toml`. `rest` goes after `--`.
fn cargo(args: &[&str], rest: &[&str]) -> Output {
    let _lock = CARGO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target_dir = target_dir();
    let mut command = Command::new(std::env::var("CARGO").expect("cargo test sets CARGO"));
    command
        .arg("--config")
        .arg(format!(
            "build.build-dir={:?}",
            target_dir.display().to_string()
        ))
        .args(args)
        .args(["--quiet", "--color", "never", "--manifest-path"])
        .arg(fixtures().join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir);
    if !rest.is_empty() {
        command.arg("--").args(rest);
    }
    command.output().expect("run cargo on the fixtures")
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

fn assert_app_compiles() {
    assert_success(
        &cargo(&["check", "-p", "facade-app"], &[]),
        "checking `app`",
    );
}

/// Runs one test of the app's `tests/kernel.rs`.
fn assert_app_test_passes(test: &str) {
    let output = cargo(
        &["test", "-p", "facade-app", "--test", "kernel"],
        &["--exact", test],
    );
    let stdout = assert_success(&output, test);
    assert!(
        stdout.contains("1 passed"),
        "`{test}` did not run:\n{stdout}"
    );
}

/// Runs the app's binary, `bin/console`, with `args`; returns its stdout.
fn console(args: &[&str]) -> String {
    let output = cargo(&["run", "-p", "facade-app"], args);
    assert_success(&output, &format!("`console {}`", args.join(" ")))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[test]
fn application_depends_on_symfony_alone() {
    let manifest = read(&fixtures().join("app/Cargo.toml"));
    assert!(
        !manifest.contains("symfony-"),
        "the app's Cargo.toml cites a component crate:\n{manifest}"
    );
    // `app/src/lib.rs` imports every component as a module of `symfony`.
    assert_app_compiles();
}

/// Runs `cargo check` on a fixture that must fail and compares its stderr,
/// this crate's path replaced by `$SYMFONY`, with its `expected.stderr`;
/// with `SYMFONY_FIXTURES_BLESS=1` (exactly), writes the stderr there instead.
fn assert_frozen(fixture: &str) {
    let output = cargo(&["check", "-p", &format!("facade-{fixture}")], &[]);
    assert!(!output.status.success(), "`{fixture}` must not compile");
    let stderr = String::from_utf8(output.stderr)
        .expect("UTF-8 stderr")
        .replace(env!("CARGO_MANIFEST_DIR"), "$SYMFONY");
    let expected = fixtures().join(fixture).join("expected.stderr");
    if std::env::var_os("SYMFONY_FIXTURES_BLESS").is_some_and(|value| value == "1") {
        fs::write(&expected, stderr).expect("write expected.stderr");
        return;
    }
    assert_eq!(stderr, read(&expected));
}

#[test]
fn telemetry_module_exists_only_with_its_feature() {
    // `app` enables `telemetry` and imports `symfony::telemetry`.
    assert_app_compiles();
    assert_frozen("no-telemetry");
}

/// The container generated for `app`.
fn generated_container(dir: &Path) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        let name = path.file_name()?.to_string_lossy().into_owned();
        if path.is_dir() && (name == "build" || name.starts_with("facade-app-") || name == "out") {
            if let Some(found) = generated_container(&path) {
                return Some(found);
            }
        } else if name == "container.rs" {
            return Some(path);
        }
    }
    None
}

#[test]
fn application_container_names_framework_services_through_symfony() {
    assert_app_compiles();
    let path = generated_container(&target_dir().join("debug"))
        .expect("the app's build script wrote container.rs");
    let code = read(&path);
    for expected in [
        "::std::sync::Arc<::symfony::clock::NativeClock>",
        "::std::sync::Arc<dyn ::symfony::clock::Clock>",
        "impl ::symfony::container::Provide<::symfony::console::Commands> for Container",
    ] {
        assert!(code.contains(expected), "no `{expected}` in:\n{code}");
    }
    assert!(
        !code.contains("symfony_"),
        "a component crate is named:\n{code}"
    );
    // `Greeter` receives the framework's `Arc<dyn Clock>`.
    assert_app_test_passes("dyn_clock_is_the_native_clock_by_default");
}

#[test]
fn application_build_script_is_one_line() {
    assert_eq!(
        read(&fixtures().join("app/build.rs")),
        "fn main() {\n    symfony::build();\n}\n"
    );
    assert_app_compiles();
}

#[test]
fn dyn_clock_is_the_native_clock_by_default() {
    assert_app_test_passes("dyn_clock_is_the_native_clock_by_default");
}

#[test]
fn test_client_replaces_the_clock_with_a_mock_clock() {
    assert_app_test_passes("test_client_replaces_the_clock_with_a_mock_clock");
}

#[test]
fn log_layer_timestamps_through_the_container_clock() {
    assert_app_test_passes("log_layer_timestamps_through_the_container_clock");
}

#[test]
fn console_lists_debug_container_and_debug_router() {
    let help = console(&["--help"]);
    for command in ["serve", "debug:container", "debug:router"] {
        assert!(help.contains(&format!("  {command} ")), "{help}");
    }
    assert!(console(&["debug:container"]).contains("NativeClock"));
    assert!(console(&["debug:router"]).contains("/now"));
}

#[test]
fn application_command_is_registered_by_autoconfiguration() {
    assert!(console(&["--help"]).contains("  app:greet "));
    assert!(console(&["app:greet"]).starts_with("Hello at "));
}

#[test]
fn fully_qualified_route_prefix_applies_to_its_routes() {
    assert_app_test_passes("fully_qualified_route_prefix_applies_to_its_routes");
}

#[test]
fn symfony_test_attribute_works_with_symfony_in_dev_dependencies_only() {
    let output = cargo(
        &["test", "-p", "facade-dev-only", "--test", "client"],
        &[
            "--exact",
            "test_attribute_reaches_symfony_from_dev_dependencies",
        ],
    );
    let stdout = assert_success(&output, "the dev-only fixture's test");
    assert!(stdout.contains("1 passed"), "{stdout}");
}

#[test]
fn app_debug_sets_the_server_debug_mode() {
    assert_app_test_passes("app_debug_on_shows_the_error_detail");
    assert_app_test_passes("app_debug_off_hides_the_error_detail");
}
