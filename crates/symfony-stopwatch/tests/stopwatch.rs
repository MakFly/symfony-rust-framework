use std::sync::Arc;
use std::time::{Duration, SystemTime};

use symfony_clock::{MockClock, Modify};
use symfony_stopwatch::{Stopwatch, StopwatchError};

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn stopwatch() -> (Arc<MockClock>, Stopwatch) {
    let clock = Arc::new(MockClock::new(SystemTime::UNIX_EPOCH + ms(1_000_000)));
    (clock.clone(), Stopwatch::new(clock))
}

fn names(events: &[symfony_stopwatch::StopwatchEvent]) -> Vec<&str> {
    events.iter().map(|event| event.name()).collect()
}

/// Criterion 1: start, lap and stop give an event with its periods,
/// duration and category.
#[test]
fn start_lap_and_stop_give_an_event_with_periods_duration_and_category() {
    let (clock, stopwatch) = stopwatch();

    stopwatch.start("query", "doctrine");
    assert!(stopwatch.is_started("query"));
    clock.modify(Modify::Add(ms(10)));
    stopwatch.lap("query").unwrap();
    clock.modify(Modify::Add(ms(25)));
    let event = stopwatch.stop("query").unwrap();

    assert!(!stopwatch.is_started("query"));
    assert_eq!(event.name(), "query");
    assert_eq!(event.category(), "doctrine");
    let periods: Vec<_> = event
        .periods()
        .iter()
        .map(|period| (period.start_time(), period.end_time(), period.duration()))
        .collect();
    assert_eq!(periods, [(ms(0), ms(10), ms(10)), (ms(10), ms(35), ms(25))]);
    assert_eq!(event.duration(), ms(35));
    assert_eq!(event.start_time(), ms(0));
    assert_eq!(event.end_time(), ms(35));
    assert_eq!(event.to_string(), "doctrine/query: 35 ms");

    assert_eq!(stopwatch.start("no-category", None).category(), "default");
}

/// Criterion 1: open_section and stop_section group events as in Symfony
/// (its StopwatchTest::testSection and testReopenASection).
#[test]
fn sections_group_events_as_in_symfony() {
    let (clock, stopwatch) = stopwatch();

    stopwatch.open_section(None).unwrap();
    stopwatch.start("foo", "cat");
    clock.modify(Modify::Add(ms(5)));
    stopwatch.stop("foo").unwrap();
    stopwatch.start("bar", "cat");
    stopwatch.stop("bar").unwrap();
    stopwatch.stop_section("1").unwrap();

    stopwatch.open_section(None).unwrap();
    stopwatch.start("foobar", "cat");
    stopwatch.stop("foobar").unwrap();
    stopwatch.stop_section("2").unwrap();

    // The section is an event by itself.
    let first = stopwatch.section_events("1");
    assert_eq!(names(&first), ["__section__", "foo", "bar"]);
    assert_eq!(first[0].duration(), ms(5));
    assert_eq!(
        names(&stopwatch.section_events("2")),
        ["__section__", "foobar"]
    );
    assert!(stopwatch.section_events("unknown").is_empty());

    // The parent times its children with one `__section__.child` event.
    let child = stopwatch.get_event("__section__.child").unwrap();
    assert_eq!(child.category(), "section");
    assert_eq!(child.periods().len(), 2);

    // Reopening goes on with the same section and its events.
    stopwatch.open_section(Some("1")).unwrap();
    clock.modify(Modify::Add(ms(3)));
    stopwatch.start("baz", None);
    stopwatch.stop("baz").unwrap();
    stopwatch.stop_section("1").unwrap();
    let reopened = stopwatch.section_events("1");
    assert_eq!(names(&reopened), ["__section__", "foo", "bar", "baz"]);
    assert_eq!(reopened[0].periods().len(), 2);
    // Section events measure from the moment the section first opened.
    assert_eq!(reopened[3].start_time(), ms(8));

    // Events of a section are not visible from its parent.
    assert_eq!(
        stopwatch.get_event("foo").unwrap_err(),
        StopwatchError::EventNotKnown("foo".into())
    );
}

/// Criterion 1: misuse is an error with Symfony's LogicException message.
#[test]
fn misuse_returns_symfony_errors() {
    let (_clock, stopwatch) = stopwatch();

    let error = stopwatch.get_event("foo").unwrap_err();
    assert_eq!(error.to_string(), "Event \"foo\" is not known.");
    let error = stopwatch.stop("foo").unwrap_err();
    assert_eq!(error.to_string(), "Event \"foo\" is not started.");
    stopwatch.start("foo", None);
    stopwatch.stop("foo").unwrap();
    let error = stopwatch.stop("foo").unwrap_err();
    assert_eq!(
        error.to_string(),
        "stop() called but start() has not been called before."
    );
    let error = stopwatch.open_section(Some("new")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "The section \"new\" has been started at an other level and cannot be opened."
    );
    let error = stopwatch.stop_section("none").unwrap_err();
    assert_eq!(error.to_string(), "There is no started section to stop.");
}

/// Criterion 2: time is read through the clock, so a MockClock gives exact
/// durations and nothing waits; the stopwatch is shared by concurrent tasks.
#[test]
fn the_clock_gives_exact_durations_without_waiting() {
    fn shareable<T: Send + Sync>() {}
    shareable::<Stopwatch>();

    let (clock, stopwatch) = stopwatch();
    stopwatch.start("request", "kernel");
    clock.modify(Modify::Add(Duration::from_secs(3_600)));
    // A running event counts up to the clock's now.
    assert_eq!(
        stopwatch.get_event("request").unwrap().duration(),
        Duration::from_secs(3_600)
    );
    clock.modify(Modify::Add(Duration::from_nanos(1)));
    let event = stopwatch.stop("request").unwrap();
    assert_eq!(
        event.duration(),
        Duration::from_secs(3_600) + Duration::from_nanos(1)
    );

    std::thread::scope(|scope| {
        for task in 0..4 {
            let stopwatch = &stopwatch;
            scope.spawn(move || {
                let name = format!("task-{task}");
                stopwatch.start(&name, None);
                stopwatch.stop(&name).unwrap();
            });
        }
    });
    for task in 0..4 {
        let event = stopwatch.get_event(&format!("task-{task}")).unwrap();
        assert_eq!(event.duration(), Duration::ZERO);
    }
}

/// Concurrent requests share one stopwatch: each scope has its own open
/// sections, so interleaved sections never nest into each other, and a
/// section id is unique within its scope only. Closing a scope removes its
/// sections and returns them.
#[tokio::test]
async fn scopes_keep_concurrent_sections_apart_and_close_them() {
    let (clock, stopwatch) = stopwatch();
    let stopwatch = Arc::new(stopwatch);
    let (scope_a, scope_b) = (stopwatch.open_scope(), stopwatch.open_scope());
    let (a_opened, b_opened) = (tokio::sync::Notify::new(), tokio::sync::Notify::new());
    // Both requests name their section "database".
    let a = scope_a.run(async {
        stopwatch.open_section(None).unwrap();
        stopwatch.start("a", None);
        a_opened.notify_one();
        b_opened.notified().await;
        stopwatch.stop("a").unwrap();
        stopwatch.stop_section("database").unwrap();
        names(&stopwatch.section_events("database")).join(",")
    });
    let b = scope_b.run(async {
        a_opened.notified().await;
        stopwatch.open_section(None).unwrap();
        clock.modify(Modify::Add(ms(2)));
        stopwatch.start("b", None);
        stopwatch.stop("b").unwrap();
        stopwatch.stop_section("database").unwrap();
        b_opened.notify_one();
        names(&stopwatch.section_events("database")).join(",")
    });
    let (seen_a, seen_b) = tokio::join!(a, b);

    assert_eq!(seen_a, "__section__,a");
    assert_eq!(seen_b, "__section__,b");
    // Neither section is a child of the stopwatch's own root.
    assert!(stopwatch.get_event("__section__.child").is_err());
    assert!(stopwatch.sections().is_empty());

    let closed_a = scope_a.close();
    let closed_b = scope_b.close();
    assert_eq!(closed_a.len(), 1);
    assert_eq!(closed_a[0].0, "database");
    assert_eq!(names(&closed_a[0].1), ["__section__", "a"]);
    assert_eq!(closed_b.len(), 1);
    assert_eq!(names(&closed_b[0].1), ["__section__", "b"]);
    assert!(stopwatch.is_empty());
}

/// The future `run` returns borrows the scope: the scope cannot be dropped
/// (and its sections removed) while code still runs in it.
#[tokio::test]
async fn a_scope_outlives_the_code_it_runs() {
    let (_clock, stopwatch) = stopwatch();
    let stopwatch = Arc::new(stopwatch);
    let scope = stopwatch.open_scope();
    let running = scope.run(async {
        stopwatch.open_section(None).unwrap();
        stopwatch.start("work", None);
        stopwatch.stop("work").unwrap();
        stopwatch.stop_section("s").unwrap();
    });
    // `drop(scope)` here does not compile: `running` borrows it (frozen in
    // tests/ui/scope_dropped_while_running.rs).
    running.await;
    assert_eq!(names(&scope.close()[0].1), ["__section__", "work"]);
    assert!(stopwatch.is_empty());
}

#[test]
fn dropping_a_scope_while_its_code_runs_does_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
