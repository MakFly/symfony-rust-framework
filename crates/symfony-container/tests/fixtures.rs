//! End-to-end checks of the generated container on the crates of the
//! `tests/fixtures` workspace (see its `Cargo.toml`).
//!
//! trybuild cannot run a build script per case, so a crate that must not
//! compile is a fixture checked with Cargo, its normalized stderr compared to
//! the `expected.stderr` frozen next to it. The scope tests run the fixture
//! app's own tests, which use a generated container.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

/// One Cargo run at a time: concurrent runs on one target dir would print
/// lock messages into the frozen stderr.
static CARGO: Mutex<()> = Mutex::new(());

/// Target dir of the fixtures that only read the bundle's manifest.
const SHARED: &str = "container-fixtures";
/// Target dir of the test that deletes the bundle's manifest, so a run
/// interrupted mid-test cannot leave the other fixtures without it.
const MANIFEST_DELETION: &str = "container-fixtures-manifest-deletion";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn target_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// Runs Cargo on the fixtures with a known layout: the target dir and the
/// build dir (where `OUT_DIR` lives) are both set on the command line, which
/// wins over `CARGO_TARGET_DIR`, `CARGO_BUILD_BUILD_DIR` and any
/// `.cargo/config.toml`. `harness` goes to the test binary, after `--`.
fn cargo(target: &str, args: &[&str], harness: &[&str]) -> Output {
    let target_dir = target_dir(target);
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
    if !harness.is_empty() {
        command.arg("--").args(harness);
    }
    command.output().expect("run cargo on the fixtures")
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    CARGO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn check(target: &str, fixture: &str) -> Output {
    cargo(
        target,
        &[
            "check",
            "-p",
            &format!("symfony-container-fixture-{fixture}"),
        ],
        &[],
    )
}

/// Runs `cargo check` on a fixture that must fail; returns the normalized stderr.
fn check_fails(target: &str, fixture: &str) -> String {
    let output = check(target, fixture);
    assert!(
        !output.status.success(),
        "fixture `{fixture}` must not compile"
    );
    normalize(
        target,
        &String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    )
}

fn assert_check_succeeds(target: &str, fixture: &str) {
    let output = check(target, fixture);
    assert!(
        output.status.success(),
        "fixture `{fixture}` must compile:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Replaces each `<target dir>/.../out` path with `$OUT_DIR`.
fn normalize(target: &str, stderr: &str) -> String {
    let target = target_dir(target).display().to_string();
    stderr
        .lines()
        .map(|line| {
            let normalized = line.find(&target).and_then(|start| {
                let end = start + line[start..].find("/out/")?;
                Some(format!("{}$OUT_DIR{}", &line[..start], &line[end + 4..]))
            });
            normalized.unwrap_or_else(|| line.to_owned()) + "\n"
        })
        .collect()
}

/// Compares the fixture's stderr with its `expected.stderr`; with
/// `SYMFONY_FIXTURES_BLESS=1` (exactly), writes the stderr there instead.
/// Any other value compares, so `SYMFONY_FIXTURES_BLESS=0` cannot accept a
/// wrong diagnostic.
fn assert_frozen(fixture: &str) {
    let _lock = lock();
    let path = fixtures().join(fixture).join("expected.stderr");
    let actual = check_fails(SHARED, fixture);
    if std::env::var_os("SYMFONY_FIXTURES_BLESS").is_some_and(|value| value == "1") {
        fs::write(&path, actual).expect("write expected.stderr");
        return;
    }
    let expected = fs::read_to_string(path).expect("read expected.stderr");
    assert_eq!(actual, expected);
}

/// Runs one test of the fixture app's test target `file`, which builds a
/// real container.
fn assert_app_test_passes(file: &str, test: &str) {
    let _lock = lock();
    let output = cargo(
        SHARED,
        &[
            "test",
            "-p",
            "symfony-container-fixture-app",
            "--test",
            file,
        ],
        &["--exact", test],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "fixture app test `{test}` must run and pass:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn dependency_without_service_names_the_type_and_the_requesting_service() {
    assert_frozen("missing-dependency");
}

#[test]
fn cycle_fails_with_its_path() {
    assert_frozen("cycle");
}

#[test]
fn services_are_shared_by_default() {
    assert_app_test_passes("scopes", "services_are_shared_by_default");
}

#[test]
fn request_scoped_service_is_built_once_per_scope() {
    assert_app_test_passes("scopes", "request_scoped_service_is_built_once_per_scope");
}

#[test]
fn trait_object_is_resolved_by_get() {
    assert_app_test_passes("scopes", "trait_object_is_resolved_by_get");
}

#[test]
fn trait_argument_receives_the_as_alias_implementation() {
    assert_app_test_passes(
        "aliases",
        "trait_argument_receives_the_as_alias_implementation",
    );
}

#[test]
fn two_implementations_without_as_alias_fail_and_list_both() {
    assert_frozen("ambiguous-alias");
}

#[test]
fn tagged_collection_holds_tagged_services_by_descending_priority() {
    assert_app_test_passes(
        "tags",
        "tagged_collection_holds_tagged_services_by_descending_priority",
    );
}

#[test]
fn tag_without_service_is_an_empty_collection() {
    assert_app_test_passes("tags", "tag_without_service_is_an_empty_collection");
}

#[test]
fn decorator_receives_the_original_and_replaces_it_everywhere() {
    assert_app_test_passes(
        "decorators",
        "decorator_receives_the_original_and_replaces_it_everywhere",
    );
}

#[test]
fn decorators_stack_by_priority() {
    assert_app_test_passes("decorators", "decorators_stack_by_priority");
}

#[test]
fn tagged_collection_holds_the_decorated_service() {
    assert_app_test_passes(
        "decorators",
        "tagged_collection_holds_the_decorated_service",
    );
}

#[test]
fn decorating_a_missing_service_fails() {
    assert_frozen("decorates-missing");
}

#[test]
fn values_are_converted_to_the_argument_type() {
    assert_app_test_passes("autowire", "values_are_converted_to_the_argument_type");
}

#[test]
fn impossible_conversion_stops_startup_and_names_the_variable() {
    assert_app_test_passes(
        "autowire",
        "impossible_conversion_stops_startup_and_names_the_variable",
    );
}

#[test]
fn unknown_parameter_fails() {
    assert_frozen("unknown-parameter");
}

#[test]
fn parameter_declared_twice_fails_and_names_both() {
    assert_frozen("duplicate-parameter");
}

#[test]
fn bundle_services_are_wired_without_registration() {
    assert_app_test_passes("bundle", "bundle_services_are_wired_without_registration");
}

#[test]
fn definitions_describe_type_scope_tags_aliases_and_decorators() {
    assert_app_test_passes(
        "debug",
        "definitions_describe_type_scope_tags_aliases_and_decorators",
    );
}

#[test]
fn bundle_services_appear_in_debug_container() {
    assert_app_test_passes("debug", "bundle_services_appear_in_debug_container");
}

#[test]
fn request_service_is_not_provided_by_the_container() {
    assert_frozen("request-service-from-container");
}

#[test]
fn shared_service_depending_on_a_request_service_fails() {
    assert_frozen("scope-widening");
}

#[test]
fn service_depending_on_cfg_test_fails() {
    assert_frozen("cfg-test-service");
}

#[test]
fn service_named_through_a_test_only_alias_fails() {
    assert_frozen("cfg-test-alias");
}

#[test]
fn cfg_enabled_by_the_build_script_itself_is_seen() {
    let _lock = lock();
    assert_check_succeeds(SHARED, "own-cfg");
}

#[test]
fn services_with_the_same_name_fail() {
    assert_frozen("name-conflict");
}

#[test]
fn field_that_is_not_arc_fails_in_the_build_script() {
    assert_frozen("invalid-field");
}

#[test]
fn tuple_struct_fails_in_the_build_script() {
    assert_frozen("tuple-struct");
}

#[test]
fn renamed_provider_fails() {
    assert_frozen("renamed-provider");
}

#[test]
fn provider_renamed_under_the_key_package_fails() {
    assert_frozen("renamed-provider-key-package");
}

#[test]
fn renamed_runtime_fails() {
    assert_frozen("renamed-runtime");
}

#[test]
fn provider_renamed_in_workspace_dependencies_fails() {
    assert_frozen("renamed-workspace-provider");
}

/// Every `services.manifest` written by the bundle's build script under `dir`.
fn bundle_manifests(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read the fixture target dir") {
        let path = entry.expect("target dir entry").path();
        if path.is_dir() {
            bundle_manifests(&path, found);
        } else if path.ends_with("out/services.manifest")
            && path
                .to_string_lossy()
                .contains("symfony-container-fixture-bundle")
        {
            found.push(path);
        }
    }
}

#[test]
fn deleted_provider_manifest_names_the_manifest_and_the_fix() {
    let _lock = lock();
    let clean = || {
        let output = cargo(
            MANIFEST_DELETION,
            &["clean", "-p", "symfony-container-fixture-bundle"],
            &[],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    // Start from a known state, even after a run interrupted mid-test.
    clean();
    assert_check_succeeds(MANIFEST_DELETION, "app");

    let mut manifests = Vec::new();
    bundle_manifests(&target_dir(MANIFEST_DELETION), &mut manifests);
    assert!(
        !manifests.is_empty(),
        "the bundle manifest must exist before the deletion"
    );
    for manifest in manifests {
        fs::remove_file(manifest).expect("delete the bundle manifest");
    }
    assert_eq!(
        check_fails(MANIFEST_DELETION, "app"),
        "error: symfony-container-fixture-app@0.0.0: the service manifest of \
         `symfony-container-fixture-bundle` is missing ($OUT_DIR/services.manifest); \
         run `cargo clean -p symfony-container-fixture-bundle`\n\
         error: build script logged errors\n"
    );

    // The advertised fix restores the build.
    clean();
    assert_check_succeeds(MANIFEST_DELETION, "app");
}
