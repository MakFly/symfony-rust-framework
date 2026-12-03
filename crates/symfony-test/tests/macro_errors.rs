//! Frozen compile errors of `#[symfony_test::test]`.

#[test]
fn macro_errors() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
