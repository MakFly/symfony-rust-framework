//! Acceptance tests of US-11.6 (DEV-SFR-80): channels, handlers, processors
//! and recipes. The compile-time check of channels is frozen in
//! `tests/fixtures.rs`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;
use symfony_clock::{Clock, MockClock, Modify, NativeClock};
use symfony_log::{
    Channels, Extensions, FingersCrossed, Formatter, Handler, Level, Logger, Monolog, Processor,
    Record, Stream, UidProcessor, filter,
};
use tracing::Span;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::Registry;

/// In-memory log output shared between the handler and the test.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Buffer {
    fn lines(&self) -> Vec<String> {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn json(&self) -> Vec<Value> {
        self.lines()
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn messages(&self) -> Vec<String> {
        self.json()
            .iter()
            .map(|record| record["message"].as_str().unwrap().to_owned())
            .collect()
    }

    fn stream(&self) -> Stream {
        Stream::writer(self.clone())
    }
}

impl io::Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs `body` under `monolog`, with `LOG_LEVEL` set to `level` or unset,
/// timestamped by `clock`; the outputs are flushed when it returns.
fn run_with(monolog: Monolog, level: Option<&str>, clock: Arc<dyn Clock>, body: impl FnOnce()) {
    let level = level.map(str::to_owned);
    let filter = filter(|_| level.ok_or(std::env::VarError::NotPresent)).unwrap();
    let (layer, guard) = monolog.layer(filter, clock).unwrap();
    tracing::subscriber::with_default(Registry::default().with(layer), body);
    drop(guard);
}

fn run(monolog: Monolog, body: impl FnOnce()) {
    run_with(monolog, None, Arc::new(NativeClock), body);
}

/// A request, as the kernel opens one.
fn request() -> Span {
    symfony_log::request_span()
}

fn json(buffer: &Buffer) -> Handler {
    Handler::stream(buffer.stream()).formatter(Formatter::Json)
}

/// A fresh directory for the files of one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn every_line_carries_its_channel() {
    let buffer = Buffer::default();
    let mailer = Logger::from("mailer");
    run(Monolog::new().handler(json(&buffer)), || {
        symfony_log::info!(mailer, to = "a@example.com", "mail sent");
        symfony_log::error!(mailer, "mail refused");
        tracing::info!("no channel");
    });
    let records = buffer.json();
    let channels: Vec<&str> = records
        .iter()
        .map(|record| record["channel"].as_str().unwrap())
        .collect();
    assert_eq!(channels, ["mailer", "mailer", "app"]);
    assert_eq!(records[0]["to"], "a@example.com");
    assert_eq!(records[1]["level"], "ERROR");
    assert_eq!(mailer.channel(), "mailer");
}

#[test]
fn stream_handler_writes_to_a_file() {
    let dir = temp_dir("stream");
    let path = dir.join("logs/dev.log");
    run(
        Monolog::new().handler(Handler::stream(Stream::File(path.clone()))),
        || tracing::info!("to the file"),
    );
    let written = fs::read_to_string(&path).unwrap();
    assert!(
        written.ends_with(" app.INFO monolog: to the file\n"),
        "{written}"
    );
}

/// Set in the child process of the stdout and stderr test.
const STREAMS_CHILD: &str = "SYMFONY_LOG_STREAMS_CHILD";

#[test]
fn stream_handlers_write_to_the_process_stdout_and_stderr() {
    if std::env::var_os(STREAMS_CHILD).is_some() {
        let (out, err) = (Logger::from("out"), Logger::from("err"));
        run(
            Monolog::new()
                .handler(Handler::stream(Stream::Stdout).channels(Channels::only(["out"])))
                .handler(Handler::stream(Stream::Stderr).channels(Channels::only(["err"]))),
            || {
                symfony_log::info!(out, "to stdout");
                symfony_log::info!(err, "to stderr");
            },
        );
        return;
    }
    // The handlers write to the process streams, which only another
    // process can read: this test binary, running this test alone.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "stream_handlers_write_to_the_process_stdout_and_stderr",
        ])
        .env(STREAMS_CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stdout.contains(" out.INFO monolog: to stdout\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("to stderr"), "{stdout}");
    assert!(
        stderr.contains(" err.INFO monolog: to stderr\n"),
        "{stderr}"
    );
    assert!(!stderr.contains("to stdout"), "{stderr}");
}

#[test]
fn unwritable_log_file_is_reported_at_startup() {
    let dir = temp_dir("unwritable");
    fs::create_dir_all(&dir).unwrap();
    // A directory where the file should be.
    let error = Monolog::new()
        .handler(Handler::stream(Stream::File(dir.clone())))
        .layer::<Registry>(
            filter(|_| Ok("info".to_owned())).unwrap(),
            Arc::new(NativeClock),
        )
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        format!("cannot open the log file {}", dir.display())
    );
}

#[test]
fn rotating_file_writes_one_file_per_day_and_keeps_max_files() {
    let dir = temp_dir("rotating");
    // 2023-11-14T22:13:20Z.
    let clock = Arc::new(MockClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let day = || clock.modify(Modify::Add(Duration::from_secs(86_400)));
    // A file of an unrelated name is never deleted.
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("other.log"), "").unwrap();
    run_with(
        Monolog::new().handler(Handler::rotating_file(dir.join("prod.log"), 2)),
        None,
        clock.clone(),
        || {
            tracing::info!("day 1");
            day();
            tracing::info!("day 2");
            day();
            tracing::info!("day 3");
            tracing::info!("day 3 again");
            day();
            tracing::info!("day 4");
        },
    );
    assert_eq!(
        file_names(&dir),
        ["other.log", "prod-2023-11-16.log", "prod-2023-11-17.log"]
    );
    let day_3 = fs::read_to_string(dir.join("prod-2023-11-16.log")).unwrap();
    let lines: Vec<&str> = day_3.lines().collect();
    assert_eq!(lines.len(), 2, "{day_3}");
    assert!(lines[0].starts_with("2023-11-16T22:13:20.000000Z app.INFO "));
    assert!(lines[1].ends_with("day 3 again"));
}

#[test]
fn fingers_crossed_writes_a_request_only_once_it_logs_an_error() {
    let buffer = Buffer::default();
    let handler = Handler::fingers_crossed(FingersCrossed::new(Level::ERROR, json(&buffer)));
    run(Monolog::new().handler(handler), || {
        request().in_scope(|| {
            tracing::debug!("quiet request");
            tracing::warn!("still quiet");
        });
        request().in_scope(|| {
            tracing::debug!("before the error");
            tracing::error!("the error");
            tracing::info!("after the error");
        });
        // A new request starts with an empty, inactive buffer.
        request().in_scope(|| tracing::info!("next request"));
    });
    assert_eq!(
        buffer.messages(),
        ["before the error", "the error", "after the error"]
    );
}

#[test]
fn requests_stay_isolated_when_log_level_hides_their_spans() {
    let buffer = Buffer::default();
    let handler = Handler::fingers_crossed(FingersCrossed::new(Level::ERROR, json(&buffer)));
    // Only this crate's events: no filter directive enables the request
    // span, which the layer records anyway.
    run_with(
        Monolog::new().handler(handler).processor(UidProcessor),
        Some("off,monolog=debug"),
        Arc::new(NativeClock),
        || {
            request().in_scope(|| tracing::info!("other request"));
            request().in_scope(|| {
                tracing::info!("before the error");
                tracing::error!("the error");
            });
            request().in_scope(|| tracing::info!("next request"));
        },
    );
    let records = buffer.json();
    let messages: Vec<&str> = records
        .iter()
        .map(|record| record["message"].as_str().unwrap())
        .collect();
    assert_eq!(messages, ["before the error", "the error"]);
}

#[test]
fn span_directive_on_the_request_span_enables_its_events() {
    let buffer = Buffer::default();
    let handler = Handler::fingers_crossed(FingersCrossed::new(Level::ERROR, json(&buffer)));
    run_with(
        Monolog::new().handler(handler),
        Some("off,[request]=debug"),
        Arc::new(NativeClock),
        || {
            tracing::error!("outside any request");
            request().in_scope(|| {
                tracing::debug!("before the error");
                tracing::error!("the error");
            });
        },
    );
    assert_eq!(buffer.messages(), ["before the error", "the error"]);
}

#[test]
fn requests_under_one_parent_span_keep_their_own_state() {
    let buffer = Buffer::default();
    let handler = Handler::fingers_crossed(FingersCrossed::new(Level::ERROR, json(&buffer)));
    run(
        Monolog::new().handler(handler).processor(UidProcessor),
        || {
            let _worker = tracing::info_span!("worker").entered();
            request().in_scope(|| tracing::info!("quiet request"));
            request().in_scope(|| {
                tracing::info!("before the error");
                tracing::error!("the error");
            });
            request().in_scope(|| tracing::error!("another error"));
        },
    );
    let records = buffer.json();
    let messages: Vec<&str> = records
        .iter()
        .map(|record| record["message"].as_str().unwrap())
        .collect();
    assert_eq!(messages, ["before the error", "the error", "another error"]);
    let uid = |index: usize| records[index]["extra"]["uid"].clone();
    assert_eq!(uid(0), uid(1));
    assert_ne!(uid(1), uid(2));
}

#[test]
fn fingers_crossed_is_not_triggered_by_excluded_http_codes() {
    let buffer = Buffer::default();
    let handler = Handler::fingers_crossed(
        FingersCrossed::new(Level::ERROR, json(&buffer)).excluded_http_codes([404, 405]),
    );
    run(Monolog::new().handler(handler), || {
        request().in_scope(|| {
            tracing::info!("looking up");
            tracing::error!(status = 404_u16, "not found");
        });
        request().in_scope(|| {
            tracing::info!("handling");
            tracing::error!(status = 500_u16, "server error");
        });
    });
    assert_eq!(buffer.messages(), ["handling", "server error"]);
}

#[test]
fn fingers_crossed_buffer_size_keeps_the_last_records() {
    let buffer = Buffer::default();
    let handler =
        Handler::fingers_crossed(FingersCrossed::new(Level::ERROR, json(&buffer)).buffer_size(2));
    run(Monolog::new().handler(handler), || {
        request().in_scope(|| {
            for step in ["one", "two", "three"] {
                tracing::info!("{step}");
            }
            tracing::error!("failed");
        });
    });
    assert_eq!(buffer.messages(), ["two", "three", "failed"]);
}

#[test]
fn handlers_filter_records_by_channel_and_level() {
    let (all_but_event, mailer_only) = (Buffer::default(), Buffer::default());
    let event = Logger::from("event");
    let mailer = Logger::from("mailer");
    run(
        Monolog::new()
            .handler(json(&all_but_event).channels(Channels::except(["event"])))
            .handler(
                json(&mailer_only)
                    .channels(Channels::only(["mailer"]))
                    .level(Level::WARN),
            ),
        || {
            symfony_log::debug!(event, "dispatched");
            symfony_log::info!(mailer, "queued");
            symfony_log::warn!(mailer, "slow");
            tracing::info!("app");
        },
    );
    assert_eq!(all_but_event.messages(), ["queued", "slow", "app"]);
    assert_eq!(mailer_only.messages(), ["slow"]);
}

#[test]
fn uid_processor_gives_each_request_its_own_id() {
    let buffer = Buffer::default();
    run(
        Monolog::new()
            .handler(json(&buffer))
            .processor(UidProcessor),
        || {
            for _ in 0..2 {
                request().in_scope(|| {
                    tracing::info!("first");
                    tracing::info!("second");
                });
            }
        },
    );
    let uids: Vec<String> = buffer
        .json()
        .iter()
        .map(|record| record["extra"]["uid"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(uids.len(), 4);
    assert_eq!(uids[0].len(), 7, "{uids:?}");
    assert!(uids[0].chars().all(|c| c.is_ascii_hexdigit()), "{uids:?}");
    assert_eq!(uids[0], uids[1]);
    assert_eq!(uids[2], uids[3]);
    assert_ne!(uids[0], uids[2]);
}

/// Adds the application's version, and counts the records of the request.
struct AppProcessor;

#[derive(Clone)]
struct Count(u64);

impl Processor for AppProcessor {
    fn process(&self, record: &mut Record, request: &mut Extensions) {
        let count = request.get_or_insert_with(|| Count(0));
        count.0 += 1;
        record.extra.insert("version".into(), "1.2.0".into());
        record.extra.insert("nth".into(), count.0.into());
        if record.level == Level::WARN {
            record
                .extra
                .insert("user".into(), record.field("user").cloned().into());
        }
    }
}

#[test]
fn custom_processor_adds_extra_data_to_every_line() {
    let (lines, records) = (Buffer::default(), Buffer::default());
    run(
        Monolog::new()
            .handler(Handler::stream(lines.stream()))
            .handler(json(&records))
            .processor(AppProcessor),
        || {
            request().in_scope(|| {
                tracing::info!("first");
                tracing::warn!(user = 42, "second");
            });
        },
    );
    let records = records.json();
    assert_eq!(records[0]["extra"]["version"], "1.2.0");
    assert_eq!(records[0]["extra"]["nth"], 1);
    assert_eq!(records[1]["extra"]["nth"], 2);
    assert_eq!(records[1]["extra"]["user"], 42);
    assert!(
        lines.lines()[1]
            .ends_with("second user=42 extra.nth=2 extra.user=42 extra.version=\"1.2.0\""),
        "{:?}",
        lines.lines()
    );
}

#[test]
fn dev_recipe_writes_readable_lines_from_debug() {
    let buffer = Buffer::default();
    let event = Logger::from("event");
    run(Monolog::dev(buffer.stream()), || {
        tracing::debug!(user = 42, "detail");
        symfony_log::info!(event, "dispatched");
    });
    let lines = buffer.lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let (timestamp, rest) = lines[0].split_once(' ').unwrap();
    assert!(timestamp.ends_with('Z'), "{}", lines[0]);
    assert_eq!(rest, "app.DEBUG monolog: detail user=42");
}

#[test]
fn prod_recipe_writes_json_behind_fingers_crossed() {
    let buffer = Buffer::default();
    run(Monolog::prod(buffer.stream()), || {
        request().in_scope(|| tracing::info!("healthy request"));
        request().in_scope(|| {
            tracing::debug!("query");
            tracing::error!(status = 404_u16, "no such page");
        });
        request().in_scope(|| {
            tracing::debug!("query");
            tracing::error!("database down");
        });
    });
    let records = buffer.json();
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["message"], "query");
    assert_eq!(records[0]["level"], "DEBUG");
    assert_eq!(records[1]["message"], "database down");
}

#[test]
fn test_recipe_writes_lines_of_failed_requests_only() {
    let buffer = Buffer::default();
    run(Monolog::test(buffer.stream()), || {
        request().in_scope(|| tracing::info!("passing"));
        request().in_scope(|| {
            tracing::debug!("setup");
            tracing::error!("failing");
        });
    });
    let lines = buffer.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].ends_with(" app.DEBUG monolog: setup"), "{lines:?}");
}

#[test]
fn log_level_still_filters_the_recipes() {
    for recipe in [Monolog::dev as fn(Stream) -> Monolog, Monolog::prod] {
        let buffer = Buffer::default();
        run_with(
            recipe(buffer.stream()),
            Some("warn"),
            Arc::new(NativeClock),
            || {
                request().in_scope(|| {
                    tracing::debug!("hidden");
                    tracing::warn!("shown");
                    tracing::error!("failed");
                });
            },
        );
        let lines = buffer.lines();
        assert!(
            lines.iter().all(|line| !line.contains("hidden")),
            "{lines:?}"
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
    }
}
