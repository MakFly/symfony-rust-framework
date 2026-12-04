//! End-to-end checks of the facade on the crates of the `tests/fixtures`
//! workspace (see its `Cargo.toml`): `app` depends on `symfony` alone.
//!
//! The pattern is the one of `symfony-container/tests/fixtures.rs`: Cargo
//! runs on the fixtures with a target dir under this crate's
//! `CARGO_TARGET_TMPDIR`, and the fixtures' own tests are run one by one.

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
    cargo_with_env(args, rest, &[])
}

/// [`cargo`] with `vars` set in the environment of Cargo and what it runs.
fn cargo_with_env(args: &[&str], rest: &[&str], vars: &[(&str, &Path)]) -> Output {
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
        .arg(&target_dir)
        .envs(vars.iter().copied());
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

/// The container generated for `app`, under `debug/build`: in
/// `facade-app-<hash>/out/` (Cargo before 1.100) or in
/// `facade-app/<hash>/out/` (from 1.100), not the profiler app's.
fn generated_container(dir: &Path) -> Option<PathBuf> {
    let is_app = |name: &str| name == "facade-app" || name.starts_with("facade-app-");
    find_container(&dir.join("build"), false, &is_app)
}

fn find_container(dir: &Path, in_app: bool, is_app: &dyn Fn(&str) -> bool) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        let name = path.file_name()?.to_string_lossy().into_owned();
        if path.is_dir() {
            if let Some(found) = find_container(&path, in_app || is_app(&name), is_app) {
                return Some(found);
            }
        } else if in_app && name == "container.rs" {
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
        "::std::sync::Arc<::symfony::stopwatch::Stopwatch>",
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
fn channel_logger_is_injected_and_tags_its_lines() {
    assert_app_test_passes("channel_logger_is_injected_and_tags_its_lines");
}

#[test]
fn each_request_has_its_own_fingers_crossed_buffer() {
    assert_app_test_passes("each_request_has_its_own_fingers_crossed_buffer");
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

#[test]
fn stopwatch_is_autowired_through_symfony() {
    assert_app_test_passes("stopwatch_is_autowired_and_reads_the_container_clock");
}

#[test]
fn debug_kernel_times_each_request_in_a_stopwatch_section() {
    assert_app_test_passes("debug_request_is_timed_in_a_section");
    assert_app_test_passes("request_outside_debug_is_not_timed");
}

/// Runs one test of the profiler app's `tests/profiler.rs`.
fn assert_profiler_app_test_passes(test: &str) {
    let output = cargo(
        &["test", "-p", "facade-profiler-app", "--test", "profiler"],
        &["--exact", test],
    );
    let stdout = assert_success(&output, test);
    assert!(
        stdout.contains("1 passed"),
        "`{test}` did not run:\n{stdout}"
    );
}

/// Replaces this crate's directory with `$SYMFONY`, and the line and column
/// numbers rustc shows (`lib.rs:87:29`, the `87 |` gutter) with `LL` and
/// `CC`, so editing `src/lib.rs` does not change the frozen message.
fn normalize(stderr: &str) -> String {
    let stderr = stderr.replace(env!("CARGO_MANIFEST_DIR"), "$SYMFONY");
    stderr
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let digits = trimmed.len()
                - trimmed
                    .trim_start_matches(|c: char| c.is_ascii_digit())
                    .len();
            let line = if digits > 0 && trimmed[digits..].starts_with(" |") {
                format!("LL{}", &trimmed[digits..])
            } else if trimmed.starts_with('|') {
                format!("   {trimmed}")
            } else if trimmed.starts_with("-->") {
                format!("  {trimmed}")
            } else {
                line.to_owned()
            };
            match line.find(".rs:") {
                Some(at) if line.trim_start().starts_with("-->") => {
                    format!("{}.rs:LL:CC\n", &line[..at])
                }
                _ => line + "\n",
            }
        })
        .collect()
}

/// Checks a fixture that must not compile against its `expected.stderr`;
/// with `SYMFONY_FIXTURES_BLESS=1` (exactly), writes it instead.
fn assert_frozen(fixture: &str) {
    let output = cargo(&["check", "-p", &format!("facade-{fixture}")], &[]);
    assert!(
        !output.status.success(),
        "fixture `{fixture}` must not compile"
    );
    let actual = normalize(&String::from_utf8_lossy(&output.stderr));
    let path = fixtures().join(fixture).join("expected.stderr");
    if std::env::var_os("SYMFONY_FIXTURES_BLESS").is_some_and(|value| value == "1") {
        fs::write(&path, actual).expect("write expected.stderr");
        return;
    }
    assert_eq!(actual, read(&path));
}

/// DEV-SFR-81 criterion 1, DEV-SFR-78 criterion 2: `profiler` is an
/// optional feature, off by default, and without it `symfony::profiler`
/// does not exist.
#[test]
fn without_the_profiler_feature_symfony_profiler_does_not_exist() {
    assert_frozen("no-profiler");
}

#[test]
fn debug_response_carries_a_debug_token_and_its_profile_is_stored() {
    assert_profiler_app_test_passes("debug_response_carries_a_token_and_its_profile_is_stored");
}

#[test]
fn outside_debug_nothing_is_profiled() {
    assert_profiler_app_test_passes("outside_debug_nothing_is_profiled");
}

#[test]
fn base_collectors_and_an_application_collector_fill_the_profile() {
    assert_profiler_app_test_passes(
        "base_collectors_and_an_application_collector_fill_the_profile",
    );
}

#[test]
fn logger_collector_keeps_the_request_records() {
    assert_profiler_app_test_passes("logger_collector_keeps_the_request_records");
}

#[test]
fn test_client_enables_the_profiler_and_reads_typed_collectors() {
    assert_profiler_app_test_passes("test_client_enables_the_profiler_and_reads_typed_collectors");
}

/// DEV-SFR-81 criterion 4: `bin/console debug:profiler` lists the latest
/// profiles, newest first, and shows one by its token.
#[test]
fn console_lists_the_latest_profiles_and_shows_one_by_token() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("facade-profiler-console");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the cache dir");
    let output = cargo_with_env(
        &["test", "-p", "facade-profiler-app", "--test", "profiler"],
        &[
            "--exact",
            "profiles_two_requests_for_the_console",
            "--nocapture",
        ],
        &[("PROFILER_CACHE_DIR", &dir)],
    );
    let stdout = assert_success(&output, "profiling two requests");
    let tokens: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("token "))
        .collect();
    let [first, second] = tokens[..] else {
        panic!("two profiled requests expected:\n{stdout}");
    };
    let console = |args: &[&str]| {
        let output = cargo_with_env(
            &["run", "-p", "facade-profiler-app"],
            args,
            &[("APP_CACHE_DIR", &dir)],
        );
        assert_success(&output, &format!("`console {}`", args.join(" ")))
    };

    let list = console(&["debug:profiler"]);
    let rows: Vec<&str> = list.lines().collect();
    assert!(rows[0].starts_with("Token "), "{list}");
    assert!(
        rows[1].starts_with(&second.replace(' ', "  500     unknown  GET     ")),
        "{list}"
    );
    assert!(
        rows[2].starts_with(&first.replace(' ', "  200     unknown  GET     ")),
        "{list}"
    );
    assert_eq!(rows.len(), 3, "{list}");

    let token = second.split(' ').next().unwrap();
    let shown = console(&["debug:profiler", token]);
    assert!(
        shown.starts_with(&format!("Token: {token}\nURL: GET /fail\nStatus: 500\n")),
        "{shown}"
    );
    for section in [
        "[exception]",
        "[request]",
        "[router]",
        "[time]",
        "\"the payment was rejected\"",
    ] {
        assert!(shown.contains(section), "no {section} in:\n{shown}");
    }
}

/// Feature sets of `symfony` that must each compile without a warning:
/// every optional brick alone on `runtime`, `profiler` without `monolog`,
/// all of them, and the build script's `build`.
const FEATURE_SETS: &[&str] = &[
    "runtime",
    "runtime,monolog",
    "runtime,stopwatch",
    "profiler",
    "runtime,monolog,stopwatch,profiler",
    "build",
];

#[test]
fn every_feature_set_of_symfony_passes_clippy() {
    let _lock = CARGO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("facade-feature-sets");
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    for features in FEATURE_SETS {
        let output = Command::new(std::env::var("CARGO").expect("cargo test sets CARGO"))
            .args(["clippy", "--locked", "--quiet", "--color", "never", "--lib"])
            .args(["--no-default-features", "--features", features])
            .arg("--manifest-path")
            .arg(&manifest)
            .arg("--target-dir")
            .arg(&target_dir)
            .args(["--", "-D", "warnings"])
            .output()
            .expect("run cargo clippy");
        assert!(
            output.status.success(),
            "features `{features}`:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// DEV-SFR-81 review: SIGTERM right after a debug request, while its
/// profile is still being collected after the response, must not lose the
/// profile: `serve` waits for the kernel's pending `kernel.terminate`.
// An end-to-end outcome check that does not discriminate the fix: Tokio
// waits for the blocking profile write when the runtime drops, so it also
// passes without the drain. `serve_waits_for_its_drain_before_returning`
// in symfony-console is the test that fails without it.
#[cfg(unix)]
#[test]
fn serve_waits_for_the_profile_of_the_last_request_before_exiting() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::process::Stdio;
    use std::time::Duration;

    assert_success(
        &cargo(&["build", "-p", "facade-profiler-app"], &[]),
        "building the profiler app",
    );
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("facade-profiler-sigterm");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the cache dir");
    let mut server = Command::new(target_dir().join("debug/facade-profiler-app"))
        .args(["serve", "--listen", "127.0.0.1:0"])
        .current_dir(&dir)
        .env("APP_ENV", "dev")
        .env("APP_DEBUG", "1")
        .env("APP_CACHE_DIR", &dir)
        .env("PROFILER_SLOW_COLLECT_MS", "1000")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the server");
    let mut stdout = BufReader::new(server.stdout.take().unwrap());
    let mut line = String::new();
    stdout
        .read_line(&mut line)
        .expect("read the listening line");
    let addr = line
        .trim()
        .strip_prefix("Listening on http://")
        .unwrap_or_else(|| panic!("unexpected first line {line:?}"))
        .to_owned();

    let mut stream = TcpStream::connect(&addr).expect("connect");
    stream
        .write_all(b"GET /timed/1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let token = response
        .lines()
        .find_map(|line| line.strip_prefix("x-debug-token: "))
        .unwrap_or_else(|| panic!("no X-Debug-Token in:\n{response}"))
        .trim()
        .to_owned();
    // The profile is now being collected, for a second.
    let kill = Command::new("kill")
        .args(["-TERM", &server.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    // At most 30 s, in 20 ms steps.
    let mut status = None;
    for _ in 0..1500 {
        status = server.try_wait().unwrap();
        if status.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let Some(status) = status else {
        let _ = server.kill();
        panic!("the server did not stop");
    };
    assert!(status.success(), "{status:?}");
    let profile = dir
        .join("dev/profiler")
        .join(&token[4..])
        .join(&token[2..4])
        .join(&token);
    assert!(profile.is_file(), "no profile {}", profile.display());
}

/// The web profiler's tests (US-11.8, DEV-SFR-82), in the profiler app's
/// `tests/web_profiler.rs`: its pages, panels and toolbar on the debug
/// kernel.
#[test]
fn web_profiler_serves_its_pages_panels_and_toolbar() {
    let output = cargo(
        &[
            "test",
            "-p",
            "facade-profiler-app",
            "--test",
            "web_profiler",
        ],
        &[],
    );
    let stdout = assert_success(&output, "web_profiler");
    assert!(
        stdout.contains("5 passed"),
        "the web profiler tests did not run:\n{stdout}"
    );
    let output = cargo(
        &[
            "test",
            "-p",
            "facade-profiler-app",
            "--test",
            "web_profiler_data",
        ],
        &[],
    );
    let stdout = assert_success(&output, "web_profiler_data");
    assert!(
        stdout.contains("1 passed"),
        "the panel data test did not run:\n{stdout}"
    );
}
