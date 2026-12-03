//! Census of the frozen compile-fail cases (US-10.5, DEV-SFR-61).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use symfony_guarantees::{Case, EXTRAS, GUARANTEES, MINIMUM};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The case's source and its frozen message, relative to the workspace root.
fn files(case: Case) -> (PathBuf, PathBuf) {
    match case {
        Case::Ui(rs) => (PathBuf::from(rs), Path::new(rs).with_extension("stderr")),
        Case::Fixture(dir) => (
            Path::new(dir).join("Cargo.toml"),
            Path::new(dir).join("expected.stderr"),
        ),
    }
}

fn path(case: Case) -> &'static str {
    match case {
        Case::Ui(path) | Case::Fixture(path) => path,
    }
}

/// `crates/<name>`, the crate whose tests run the case.
fn owning_crate(case: Case) -> PathBuf {
    Path::new(path(case)).iter().take(2).collect()
}

fn all_cases() -> Vec<Case> {
    GUARANTEES
        .iter()
        .map(|g| g.case)
        .chain(EXTRAS.iter().map(|e| e.case))
        .collect()
}

fn non_empty(path: &Path) -> bool {
    fs::read_to_string(root().join(path)).is_ok_and(|text| !text.trim().is_empty())
}

#[test]
fn every_listed_case_exists_with_a_non_empty_frozen_message() {
    for case in all_cases() {
        let (source, frozen) = files(case);
        assert!(non_empty(&source), "{case:?}: missing or empty {source:?}");
        assert!(non_empty(&frozen), "{case:?}: missing or empty {frozen:?}");
    }
}

/// String arguments of every `<call>("...")` in the crate's test files.
fn call_arguments(krate: &Path, call: &str) -> Vec<String> {
    let mut found = Vec::new();
    let tests = root().join(krate).join("tests");
    for entry in fs::read_dir(&tests).expect("read the crate's tests dir") {
        let file = entry.expect("tests dir entry").path();
        if file.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let source = fs::read_to_string(&file).expect("read a test file");
        let needle = format!("{call}(\"");
        for (start, _) in source.match_indices(&needle) {
            let rest = &source[start + needle.len()..];
            found.push(rest[..rest.find('"').expect("closing quote")].to_owned());
        }
    }
    found
}

/// trybuild globs as the drivers write them: an exact file or `dir/*.rs`.
fn glob_matches(pattern: &str, file: &str) -> bool {
    match pattern.strip_suffix("*.rs") {
        Some(dir) => file
            .strip_prefix(dir)
            .is_some_and(|name| !name.contains('/') && name.ends_with(".rs")),
        None => pattern == file,
    }
}

#[test]
fn every_listed_case_is_run_by_a_test_of_its_crate() {
    for case in all_cases() {
        let krate = owning_crate(case);
        let local = Path::new(path(case))
            .strip_prefix(&krate)
            .expect("case inside its crate")
            .to_str()
            .expect("UTF-8 path");
        let run = match case {
            Case::Ui(_) => call_arguments(&krate, "compile_fail")
                .iter()
                .any(|pattern| glob_matches(pattern, local)),
            Case::Fixture(_) => {
                let name = local.strip_prefix("tests/fixtures/").expect("fixture dir");
                call_arguments(&krate, "assert_frozen")
                    .iter()
                    .any(|fixture| fixture == name)
            }
        };
        assert!(run, "{case:?}: no test of {krate:?} runs it");
    }
}

#[test]
fn at_least_twelve_compile_time_guarantees_are_listed() {
    let distinct: BTreeSet<Case> = GUARANTEES.iter().map(|g| g.case).collect();
    assert_eq!(
        distinct.len(),
        GUARANTEES.len(),
        "a case proves one guarantee"
    );
    assert!(
        GUARANTEES.len() >= MINIMUM,
        "{} compile-time guarantees listed, the PRD asks for at least {MINIMUM}",
        GUARANTEES.len()
    );
}

/// Every frozen message under `dir`: `x.stderr` beside `x.rs` is a trybuild
/// case, `expected.stderr` marks a fixture crate.
fn frozen_cases(dir: &Path, found: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).expect("read a dir") {
        let file = entry.expect("dir entry").path();
        if file.is_dir() {
            frozen_cases(&file, found);
        } else if file.extension().is_some_and(|ext| ext == "stderr") {
            let relative = file.strip_prefix(root()).expect("under the root");
            let case = if file.ends_with("expected.stderr") {
                relative.parent().expect("fixture dir").to_owned()
            } else {
                relative.with_extension("rs")
            };
            found.insert(case.to_str().expect("UTF-8 path").to_owned());
        }
    }
}

#[test]
fn every_frozen_case_is_listed_once_as_a_guarantee_or_an_extra() {
    let mut on_disk = BTreeSet::new();
    for krate in fs::read_dir(root().join("crates")).expect("read crates/") {
        let tests = krate.expect("crates/ entry").path().join("tests");
        if tests.is_dir() {
            frozen_cases(&tests, &mut on_disk);
        }
    }

    let mut listed = BTreeSet::new();
    for case in all_cases() {
        assert!(
            listed.insert(path(case).to_owned()),
            "{case:?} is listed twice"
        );
    }

    let unlisted: Vec<_> = on_disk.difference(&listed).collect();
    assert!(
        unlisted.is_empty(),
        "frozen cases missing from symfony_guarantees::GUARANTEES or EXTRAS: {unlisted:?}"
    );
    let stale: Vec<_> = listed.difference(&on_disk).collect();
    assert!(
        stale.is_empty(),
        "listed cases with no frozen message: {stale:?}"
    );
}
