//! Census of the frozen compile-fail cases (US-10.5, DEV-SFR-61).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use symfony_guarantees::{Case, EXTRAS, GUARANTEES, MINIMUM};
use syn::{Item, Lit};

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

/// `framework/<name>`, the crate whose tests run the case.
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

/// String literal arguments of every `<call>("...")` in `tokens`, nested
/// groups included. Comments are not tokens, so a commented-out call is not
/// seen.
fn calls_in(tokens: TokenStream, call: &str, found: &mut Vec<String>) {
    let mut previous_is_call = false;
    for token in tokens {
        if let TokenTree::Group(group) = &token {
            if previous_is_call
                && group.delimiter() == Delimiter::Parenthesis
                && let Some(TokenTree::Literal(literal)) = group.stream().into_iter().next()
                && let Ok(Lit::Str(text)) = syn::parse_str::<Lit>(&literal.to_string())
            {
                found.push(text.value());
            }
            calls_in(group.stream(), call, found);
        }
        previous_is_call = matches!(&token, TokenTree::Ident(ident) if ident == call);
    }
}

/// String arguments of every `<call>("...")` inside a live test function
/// (`#[test]`, `#[tokio::test]`, ...) of `source`. A test that holds such a
/// call and carries `#[ignore]` is an error naming the test: its cases would
/// look run while nothing checks them.
fn runner_calls(source: &str, call: &str) -> Result<Vec<String>, String> {
    let file = syn::parse_file(source).map_err(|error| error.to_string())?;
    let mut found = Vec::new();
    for item in file.items {
        let Item::Fn(function) = item else { continue };
        let is_test = function.attrs.iter().any(|attr| {
            attr.path()
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "test")
        });
        if !is_test {
            continue;
        }
        let mut calls = Vec::new();
        calls_in(function.block.to_token_stream(), call, &mut calls);
        if !calls.is_empty() && function.attrs.iter().any(|a| a.path().is_ident("ignore")) {
            return Err(format!(
                "test `{}` runs {calls:?} but is #[ignore]d",
                function.sig.ident
            ));
        }
        found.extend(calls);
    }
    Ok(found)
}

/// String arguments of every live `<call>("...")` in the crate's test files.
fn call_arguments(krate: &Path, call: &str) -> Vec<String> {
    let mut found = Vec::new();
    let tests = root().join(krate).join("tests");
    for entry in fs::read_dir(&tests).expect("read the crate's tests dir") {
        let file = entry.expect("tests dir entry").path();
        if file.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let source = fs::read_to_string(&file).expect("read a test file");
        match runner_calls(&source, call) {
            Ok(calls) => found.extend(calls),
            Err(error) => panic!("{}: {error}", file.display()),
        }
    }
    found
}

#[test]
fn commented_out_runner_call_is_not_counted() {
    let source = r#"
        #[test]
        fn ui() {
            // trybuild::TestCases::new().compile_fail("tests/ui/line.rs");
            /* assert_frozen("block"); */
            trybuild::TestCases::new().compile_fail("tests/ui/live.rs");
        }
    "#;
    assert_eq!(
        runner_calls(source, "compile_fail"),
        Ok(vec!["tests/ui/live.rs".to_owned()])
    );
    assert_eq!(runner_calls(source, "assert_frozen"), Ok(vec![]));
}

#[test]
fn ignored_runner_test_fails_the_census() {
    let source = r#"
        #[test]
        #[ignore = "flaky"]
        fn ui() {
            trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
        }
    "#;
    assert_eq!(
        runner_calls(source, "compile_fail"),
        Err(r#"test `ui` runs ["tests/ui/*.rs"] but is #[ignore]d"#.to_owned())
    );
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
    for krate in fs::read_dir(root().join("framework")).expect("read framework/") {
        let tests = krate.expect("framework/ entry").path().join("tests");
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
