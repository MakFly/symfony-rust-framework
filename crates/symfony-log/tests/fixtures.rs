//! The compile-time check of log channels (US-11.6, DEV-SFR-80), on the
//! crates of the `tests/fixtures` workspace (see its `Cargo.toml`).
//!
//! The check runs in the application's build script, which trybuild cannot
//! run, so the crate that must not compile is a fixture checked with Cargo,
//! its normalized stderr compared to the `expected.stderr` frozen next to it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// One Cargo run at a time: concurrent runs on one target dir would print
/// lock messages into the frozen stderr.
static CARGO: Mutex<()> = Mutex::new(());

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("log-fixtures")
}

/// Replaces each `<target dir>/.../out` path with `$OUT_DIR`.
fn normalize(stderr: &str) -> String {
    let target = target_dir().display().to_string();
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

/// Runs `cargo check` on the fixture, which must fail, and compares its
/// normalized stderr with its `expected.stderr`; with
/// `SYMFONY_FIXTURES_BLESS=1` (exactly), writes the stderr there instead.
/// The target dir and the build dir (where `OUT_DIR` lives) are both set
/// on the command line, which wins over the environment and any
/// `.cargo/config.toml`.
fn assert_frozen(fixture: &str) {
    let _lock = CARGO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target_dir = target_dir();
    let output = Command::new(std::env::var("CARGO").expect("cargo test sets CARGO"))
        .arg("--config")
        .arg(format!(
            "build.build-dir={:?}",
            target_dir.display().to_string()
        ))
        .args(["check", "-p", &format!("symfony-log-fixture-{fixture}")])
        .args(["--quiet", "--color", "never", "--manifest-path"])
        .arg(fixtures().join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .output()
        .expect("run cargo on the fixtures");
    assert!(
        !output.status.success(),
        "fixture `{fixture}` must not compile"
    );
    let actual = normalize(&String::from_utf8(output.stderr).expect("UTF-8 stderr"));
    let path = fixtures().join(fixture).join("expected.stderr");
    if std::env::var_os("SYMFONY_FIXTURES_BLESS").is_some_and(|value| value == "1") {
        fs::write(&path, actual).expect("write expected.stderr");
        return;
    }
    let expected = fs::read_to_string(path).expect("read expected.stderr");
    assert_eq!(actual, expected);
}

#[test]
fn undeclared_channel_does_not_compile() {
    assert_frozen("undeclared-channel");
}
