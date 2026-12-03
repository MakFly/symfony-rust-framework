//! Acceptance tests of US-10.3 (DEV-SFR-59).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use symfony_clock::{Clock, MockClock, Modify, NativeClock};

const DAY: Duration = Duration::from_secs(86_400);

fn start() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

#[tokio::test]
async fn mock_clock_sleep_advances_time_without_waiting() {
    let clock = MockClock::new(start());
    let wall = Instant::now();
    clock.sleep(DAY).await;
    assert_eq!(clock.now(), start() + DAY);
    assert!(wall.elapsed() < Duration::from_secs(1));
}

#[test]
fn mock_clock_sleep_dropped_unpolled_leaves_time_unchanged() {
    let clock = MockClock::new(start());
    drop(clock.sleep(DAY));
    assert_eq!(clock.now(), start());
}

#[test]
fn mock_clock_modify_moves_time_without_waiting() {
    let clock = MockClock::new(start());
    let wall = Instant::now();
    clock.modify(Modify::Add(DAY));
    assert_eq!(clock.now(), start() + DAY);
    clock.modify(Modify::Sub(Duration::from_secs(3_600)));
    assert_eq!(clock.now(), start() + DAY - Duration::from_secs(3_600));
    assert!(wall.elapsed() < Duration::from_secs(1));
}

#[test]
fn native_clock_follows_the_system_time() {
    let before = SystemTime::now();
    let now = NativeClock.now();
    assert!(before <= now && now <= SystemTime::now());
}

#[tokio::test]
async fn native_clock_sleep_yields_the_worker_and_stops_when_dropped() {
    let delay = Duration::from_millis(200);
    let wall = Instant::now();
    tokio::join!(NativeClock.sleep(delay), NativeClock.sleep(delay));
    let both = wall.elapsed();
    assert!(
        delay <= both && both < delay * 2,
        "two concurrent sleeps took {both:?}"
    );

    let wall = Instant::now();
    drop(NativeClock.sleep(DAY));
    assert!(wall.elapsed() < Duration::from_secs(1));
}

/// Calls that read the current time. Split so this file does not match.
const TIME_READS: [[&str; 2]; 7] = [
    ["SystemTime", "::now"],
    ["Instant", "::now"],
    ["Utc", "::now"],
    ["Local", "::now"],
    ["Timestamp", "::now"],
    ["Zoned", "::now"],
    // tracing-subscriber's timers read the system time themselves.
    ["fmt::", "time::"],
];

/// Files outside this crate allowed to read the time directly, with why.
const ALLOWED: [(&str, &str); 1] = [(
    "symfony-server/tests/probes.rs",
    "measures the wall time a test takes, not the application's time",
)];

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

#[test]
fn framework_reads_the_time_only_through_the_clock() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    let mut offenders = Vec::new();
    for file in files {
        let relative = file.strip_prefix(crates).unwrap();
        let relative = relative.to_str().unwrap().replace('\\', "/");
        if relative.starts_with("symfony-clock/")
            || ALLOWED.iter().any(|(allowed, _)| *allowed == relative)
        {
            continue;
        }
        let source = std::fs::read_to_string(&file).unwrap();
        for (number, line) in source.lines().enumerate() {
            if TIME_READS.iter().any(|read| line.contains(&read.concat())) {
                offenders.push(format!(
                    "framework/{relative}:{}: {}",
                    number + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "read the time through symfony_clock::Clock, or add the file to ALLOWED with a reason:\n{}",
        offenders.join("\n")
    );
}
