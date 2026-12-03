//! Census of the framework's compile-time guarantees (US-10.5, DEV-SFR-61).
//!
//! Each compile-time promise ("ne compile pas") is proven by a frozen case in
//! the crate that makes it: a `trybuild` case (`tests/ui/**/x.rs` next to its
//! `x.stderr`) or, for errors raised by a build script, a fixture crate whose
//! normalized `cargo check` stderr is compared to its `expected.stderr`. Those
//! cases run with their own crate's tests, so a changed message fails
//! `cargo test --workspace`. This crate holds no runtime code: [`GUARANTEES`]
//! lists every promise and the case that proves it, [`EXTRAS`] lists the
//! other frozen cases (macro input checks, build environment errors), and
//! `tests/census.rs` checks that:
//!
//! - every listed case exists, its source and frozen message are non-empty,
//!   and a test of its crate runs it;
//! - at least [`MINIMUM`] guarantees are listed (the PRD indicator);
//! - every frozen case found under `framework/` is listed exactly once, either
//!   in [`GUARANTEES`] or in [`EXTRAS`], so a new case cannot go unaccounted.
//!
//! To add a guarantee (when a story with a "ne compile pas" criterion lands):
//! 1. freeze the case in its crate, run by a test of that crate: a
//!    `trybuild::TestCases::compile_fail("tests/ui/...")` glob for a
//!    `trybuild` case, an `assert_frozen("<fixture>")` call in
//!    `framework/symfony-container/tests/fixtures.rs` for a build-script fixture;
//! 2. add one [`Guarantee`] below per case, in story order, with the story id,
//!    the promise, where it is stated ([`Basis`]) and the case path relative
//!    to the workspace root;
//! 3. a frozen case that proves no promise (it only checks the macro's own
//!    input or the build environment) goes to [`EXTRAS`] instead.
//!
//! The promise texts summarize the stories' criteria in English: the
//! OpenTrack wording is the reference.

/// Below this many listed guarantees, `cargo test --workspace` fails (PRD
/// indicator of US-10.5).
pub const MINIMUM: usize = 12;

/// A frozen compile-fail case, by its path relative to the workspace root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Case {
    /// A `trybuild` case: the `.rs` file, frozen in the `.stderr` beside it.
    Ui(&'static str),
    /// A build-script fixture crate: its directory, frozen in its
    /// `expected.stderr`.
    Fixture(&'static str),
}

/// Where the promise is stated.
#[derive(Clone, Copy, Debug)]
pub enum Basis {
    /// An acceptance criterion of the story; the text names the commit that
    /// summarizes it.
    Criterion(&'static str),
    /// The documented contract of the crate; the text names the file.
    Contract(&'static str),
}

/// One compile-time promise and the frozen case that proves it.
#[derive(Clone, Copy, Debug)]
pub struct Guarantee {
    /// The story that makes the promise, as `DEV-SFR-<n>`.
    pub story: &'static str,
    /// What does not compile.
    pub promise: &'static str,
    pub basis: Basis,
    pub case: Case,
}

/// A frozen case that proves no promise of its own.
#[derive(Clone, Copy, Debug)]
pub struct Extra {
    pub story: &'static str,
    /// Why it is not a guarantee.
    pub reason: &'static str,
    pub case: Case,
}

const fn guarantee(
    story: &'static str,
    promise: &'static str,
    basis: Basis,
    case: Case,
) -> Guarantee {
    Guarantee {
        story,
        promise,
        basis,
        case,
    }
}

const fn extra(story: &'static str, reason: &'static str, case: Case) -> Extra {
    Extra {
        story,
        reason,
        case,
    }
}

use Basis::{Contract, Criterion};
use Case::{Fixture, Ui};

const CONFIG_DERIVE: &str = "commit 224042c (DEV-SFR-3): config must be typed structs";
const SECRET: &str = "commit 224042c (DEV-SFR-3): Secret values are never printed";
const ROUTE_NAME: &str =
    "commit 4018320 (DEV-SFR-6): a duplicate route name in the route table fails to compile";
const ROUTE_NAME_CRATE: &str =
    "framework/symfony-routing/src/lib.rs: two routes of the same name in one crate do not compile";
const MALFORMED_ROUTE: &str =
    "framework/symfony-routing-macros/src/lib.rs: a malformed route does not compile";
const URL_PARAMS: &str =
    "commit b8c37b9 (DEV-SFR-7): a missing or mistyped path! parameter fails to compile";
const URL_UNKNOWN: &str = "framework/symfony-routing/src/lib.rs: a path! parameter that is not a placeholder does not compile";
const NON_EVENT: &str =
    "commit 383f0fe (DEV-SFR-9): a listener on a non-event type fails to compile";
const GRAPH: &str =
    "commit 9451ac1 (DEV-SFR-13): a missing service, a cycle or a scope widening fails cargo build";
const GRAPH_DOC: &str =
    "framework/symfony-container-codegen/src/lib.rs: an invalid graph becomes a compile_error!";
const NOT_A_SERVICE: &str = "framework/symfony-container-macros/src/lib.rs: a field whose type is not a service fails to compile";
const PROVIDE: &str = "framework/symfony-container/src/lib.rs: get::<T>() only compiles when T is a service they provide";
const AMBIGUOUS_ALIAS: &str = "commit 2bc90d2 (DEV-SFR-14): two implementations of a trait without #[as_alias] fail to compile, listing both";
const MISSING_DECORATED: &str =
    "commit 1a760bf (DEV-SFR-16): decorating a service that does not exist fails to compile";
const NO_PROFILER: &str = "DEV-SFR-81 criterion 1: without the profiler feature the module symfony::profiler does not exist";
const UNKNOWN_PARAMETER: &str =
    "commit 06d6a47 (DEV-SFR-17): an unknown parameter fails to compile";
const UNDECLARED_CHANNEL: &str =
    "commit c33ad97 (DEV-SFR-80): a logger of an undeclared channel does not compile";

/// Every compile-time promise of the merged stories, in story order.
pub const GUARANTEES: &[Guarantee] = &[
    guarantee(
        "DEV-SFR-3",
        "A config field whose type cannot be read from the environment does not compile",
        Criterion(CONFIG_DERIVE),
        Ui("framework/symfony-config/tests/ui/derive_unsupported_type.rs"),
    ),
    guarantee(
        "DEV-SFR-3",
        "A Secret cannot be formatted with Display",
        Criterion(SECRET),
        Ui("framework/symfony-config/tests/ui/secret_display.rs"),
    ),
    guarantee(
        "DEV-SFR-3",
        "A Secret cannot be recorded with tracing's % (Display) sigil",
        Criterion(SECRET),
        Ui("framework/symfony-config/tests/ui/secret_tracing_display.rs"),
    ),
    guarantee(
        "DEV-SFR-6",
        "Two routes with the same name in one route table do not compile",
        Criterion(ROUTE_NAME),
        Ui("framework/symfony-routing/tests/ui/duplicate/same_table.rs"),
    ),
    guarantee(
        "DEV-SFR-6",
        "Two routes with the same name in two route tables of one crate do not compile",
        Contract(ROUTE_NAME_CRATE),
        Ui("framework/symfony-routing/tests/ui/duplicate/two_tables.rs"),
    ),
    guarantee(
        "DEV-SFR-6",
        "A path segment written as `:name` or `*name` does not compile",
        Contract(MALFORMED_ROUTE),
        Ui("framework/symfony-routing/tests/ui/malformed/colon_segment.rs"),
    ),
    guarantee(
        "DEV-SFR-6",
        "A placeholder requirement that is not a valid regex does not compile",
        Contract(MALFORMED_ROUTE),
        Ui("framework/symfony-routing/tests/ui/malformed/invalid_requirement.rs"),
    ),
    guarantee(
        "DEV-SFR-6",
        "Two routes naming a placeholder differently on the same path do not compile",
        Contract(MALFORMED_ROUTE),
        Ui("framework/symfony-routing/tests/ui/malformed/placeholder_name_clash.rs"),
    ),
    guarantee(
        "DEV-SFR-6",
        "The same placeholder clash reached through an optional default does not compile",
        Contract(MALFORMED_ROUTE),
        Ui(
            "framework/symfony-routing/tests/ui/malformed/placeholder_name_clash_through_default.rs",
        ),
    ),
    guarantee(
        "DEV-SFR-6",
        "A route path not starting with `/` does not compile",
        Contract(MALFORMED_ROUTE),
        Ui("framework/symfony-routing/tests/ui/malformed/prefixed_path_without_slash.rs"),
    ),
    guarantee(
        "DEV-SFR-7",
        "A path! or url! call missing a required route parameter does not compile",
        Criterion(URL_PARAMS),
        Ui("framework/symfony-routing/tests/ui/url/missing_parameter.rs"),
    ),
    guarantee(
        "DEV-SFR-7",
        "A path! or url! parameter of another type than the handler extracts does not compile",
        Criterion(URL_PARAMS),
        Ui("framework/symfony-routing/tests/ui/url/wrong_type.rs"),
    ),
    guarantee(
        "DEV-SFR-7",
        "A path! or url! parameter that is not a placeholder of the route does not compile",
        Contract(URL_UNKNOWN),
        Ui("framework/symfony-routing/tests/ui/url/unknown_parameter.rs"),
    ),
    guarantee(
        "DEV-SFR-9",
        "A listener on a type that is not an event does not compile",
        Criterion(NON_EVENT),
        Ui("framework/symfony-http-kernel/tests/ui/listener_on_non_event.rs"),
    ),
    guarantee(
        "DEV-SFR-13",
        "A dependency that no service provides fails the build, naming the type and the requesting service",
        Criterion(GRAPH),
        Fixture("framework/symfony-container/tests/fixtures/missing-dependency"),
    ),
    guarantee(
        "DEV-SFR-13",
        "A dependency cycle fails the build with its path",
        Criterion(GRAPH),
        Fixture("framework/symfony-container/tests/fixtures/cycle"),
    ),
    guarantee(
        "DEV-SFR-13",
        "A shared service depending on a request-scoped one fails the build",
        Criterion(GRAPH),
        Fixture("framework/symfony-container/tests/fixtures/scope-widening"),
    ),
    guarantee(
        "DEV-SFR-13",
        "Two services with the same type name fail the build",
        Contract(GRAPH_DOC),
        Fixture("framework/symfony-container/tests/fixtures/name-conflict"),
    ),
    guarantee(
        "DEV-SFR-13",
        "A service field whose type is not a service does not compile",
        Contract(NOT_A_SERVICE),
        Ui("framework/symfony-container/tests/ui/dependency_not_a_service.rs"),
    ),
    guarantee(
        "DEV-SFR-13",
        "Asking the shared container for a request-scoped service does not compile",
        Contract(PROVIDE),
        Fixture("framework/symfony-container/tests/fixtures/request-service-from-container"),
    ),
    guarantee(
        "DEV-SFR-14",
        "Two implementations of an injected trait without #[as_alias] fail the build, listing both",
        Criterion(AMBIGUOUS_ALIAS),
        Fixture("framework/symfony-container/tests/fixtures/ambiguous-alias"),
    ),
    guarantee(
        "DEV-SFR-16",
        "Decorating a trait that no service implements fails the build",
        Criterion(MISSING_DECORATED),
        Fixture("framework/symfony-container/tests/fixtures/decorates-missing"),
    ),
    guarantee(
        "DEV-SFR-17",
        "Injecting a parameter that no #[parameters] struct declares fails the build",
        Criterion(UNKNOWN_PARAMETER),
        Fixture("framework/symfony-container/tests/fixtures/unknown-parameter"),
    ),
    guarantee(
        "DEV-SFR-80",
        "Injecting the logger of a channel that no channels! declares fails the build",
        Criterion(UNDECLARED_CHANNEL),
        Fixture("framework/symfony-log/tests/fixtures/undeclared-channel"),
    ),
    guarantee(
        "DEV-SFR-81",
        "Without the profiler feature of symfony, symfony::profiler does not exist (also DEV-SFR-78 criterion 2: an optional feature's module does not exist without it)",
        Criterion(NO_PROFILER),
        Fixture("framework/symfony/tests/fixtures/no-profiler"),
    ),
];

const MACRO_INPUT: &str = "checks the attribute's own input, not a promise of the story";
const BUILD_ENV: &str = "checks the build environment of the container, not a promise of the story";
const GRAPH_RULE: &str =
    "checks a documented rule of the container graph that no criterion of the story states";

/// Frozen cases that are not guarantees.
pub const EXTRAS: &[Extra] = &[
    extra(
        "DEV-SFR-3",
        MACRO_INPUT,
        Ui("framework/symfony-config/tests/ui/derive_enum.rs"),
    ),
    extra(
        "DEV-SFR-3",
        MACRO_INPUT,
        Ui("framework/symfony-config/tests/ui/derive_option_default.rs"),
    ),
    extra(
        "DEV-SFR-3",
        MACRO_INPUT,
        Ui("framework/symfony-config/tests/ui/derive_tuple_struct.rs"),
    ),
    extra(
        "DEV-SFR-3",
        MACRO_INPUT,
        Ui("framework/symfony-config/tests/ui/derive_unknown_key.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_event_by_value.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_generic.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_not_async.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_priority_out_of_range.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_returns_value.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_two_arguments.rs"),
    ),
    extra(
        "DEV-SFR-9",
        MACRO_INPUT,
        Ui("framework/symfony-http-kernel/tests/ui/listener_unknown_option.rs"),
    ),
    extra(
        "DEV-SFR-13",
        MACRO_INPUT,
        Ui("framework/symfony-container/tests/ui/generic_service.rs"),
    ),
    extra(
        "DEV-SFR-13",
        MACRO_INPUT,
        Ui("framework/symfony-container/tests/ui/invalid_scope.rs"),
    ),
    extra(
        "DEV-SFR-13",
        MACRO_INPUT,
        Fixture("framework/symfony-container/tests/fixtures/invalid-field"),
    ),
    extra(
        "DEV-SFR-13",
        MACRO_INPUT,
        Fixture("framework/symfony-container/tests/fixtures/tuple-struct"),
    ),
    extra(
        "DEV-SFR-13",
        BUILD_ENV,
        Fixture("framework/symfony-container/tests/fixtures/cfg-test-alias"),
    ),
    extra(
        "DEV-SFR-13",
        BUILD_ENV,
        Fixture("framework/symfony-container/tests/fixtures/cfg-test-service"),
    ),
    extra(
        "DEV-SFR-13",
        BUILD_ENV,
        Fixture("framework/symfony-container/tests/fixtures/renamed-provider"),
    ),
    extra(
        "DEV-SFR-13",
        BUILD_ENV,
        Fixture("framework/symfony-container/tests/fixtures/renamed-provider-key-package"),
    ),
    extra(
        "DEV-SFR-13",
        BUILD_ENV,
        Fixture("framework/symfony-container/tests/fixtures/renamed-runtime"),
    ),
    extra(
        "DEV-SFR-13",
        BUILD_ENV,
        Fixture("framework/symfony-container/tests/fixtures/renamed-workspace-provider"),
    ),
    extra(
        "DEV-SFR-17",
        GRAPH_RULE,
        Fixture("framework/symfony-container/tests/fixtures/duplicate-parameter"),
    ),
    extra(
        "DEV-SFR-57",
        MACRO_INPUT,
        Ui("framework/symfony-test/tests/ui/duplicate_app.rs"),
    ),
    extra(
        "DEV-SFR-57",
        MACRO_INPUT,
        Ui("framework/symfony-test/tests/ui/missing_app.rs"),
    ),
    extra(
        "DEV-SFR-57",
        MACRO_INPUT,
        Ui("framework/symfony-test/tests/ui/sync_fn.rs"),
    ),
    extra(
        "DEV-SFR-57",
        MACRO_INPUT,
        Ui("framework/symfony-test/tests/ui/unknown_argument.rs"),
    ),
    extra(
        "DEV-SFR-57",
        MACRO_INPUT,
        Ui("framework/symfony-test/tests/ui/wrong_arity.rs"),
    ),
    extra(
        "DEV-SFR-79",
        "review of DEV-SFR-79: a stopwatch scope cannot be dropped while code runs in it, not a criterion of the story",
        Ui("framework/symfony-stopwatch/tests/ui/scope_dropped_while_running.rs"),
    ),
];
