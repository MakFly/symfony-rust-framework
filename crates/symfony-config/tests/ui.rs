//! Frozen compiler messages for the compile-time promises of US-1.2.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
