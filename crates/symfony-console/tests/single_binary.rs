//! Runs the console as a real process. This test target has its own `main`
//! (`harness = false`): with `FIXTURE_ENV` set it is the application under
//! test, otherwise it runs the tests below, which start it as a child so
//! `run_from_env` reads real process arguments.

use std::{panic::catch_unwind, process::ExitCode, sync::Arc};

use axum::{Router, routing::get};
use clap::ArgMatches;
use symfony_console::{Application, Command, CommandFuture, ServeCommand};
use symfony_server::{CheckFuture, ReadinessCheck};
use tokio::process::Command as Process;

const FIXTURE_ENV: &str = "SYMFONY_CONSOLE_FIXTURE";
const SECRET: &str = "postgres://app:s3cr3t@db refused";

/// A database readiness check that always fails with a secret in its error.
struct DownDatabase;

impl ReadinessCheck for DownDatabase {
    fn name(&self) -> &str {
        "database"
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async { Err(SECRET.into()) })
    }
}

/// `app:fail`: a command that fails with a secret in its error.
struct FailCommand;

impl Command for FailCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("app:fail")
    }

    fn run(&self, _: ArgMatches) -> CommandFuture<'_> {
        Box::pin(async { Err(SECRET.into()) })
    }
}

/// The application under test. Its own `/health` route is shadowed by the
/// probe.
fn fixture() -> ExitCode {
    let app = Router::new()
        .route("/", get(|| async { "home" }))
        .route("/health", get(|| async { "app health" }));
    let application = Application::new("app")
        .register(Arc::new(
            ServeCommand::new(app, vec![Arc::new(DownDatabase)]).with_drain(|| {
                // Work still running once the server stopped, such as the
                // kernel's `kernel.terminate` listeners.
                Box::pin(async {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    eprintln!("drained");
                })
            }),
        ))
        .unwrap()
        .register(Arc::new(FailCommand))
        .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(application.run_from_env())
}

fn console(args: &[&str]) -> Process {
    let mut process = Process::new(std::env::current_exe().unwrap());
    process.args(args).env(FIXTURE_ENV, "1").kill_on_drop(true);
    process
}

fn block_on(test: impl Future<Output = ()>) {
    tokio::runtime::Runtime::new().unwrap().block_on(test);
}

/// Sends SIGTERM to the console, so Unix only.
#[cfg(unix)]
mod serve {
    use std::{process::Stdio, time::Duration};

    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpStream,
        time::{sleep, timeout},
    };

    use super::{block_on, console};

    const WAIT: Duration = Duration::from_secs(5);

    async fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
        timeout(WAIT, async {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response
        })
        .await
        .unwrap_or_else(|_| panic!("GET {path} got no full answer"))
    }

    fn sigterm(child: &tokio::process::Child) {
        let kill = std::process::Command::new("kill")
            .args(["-TERM", &child.id().unwrap().to_string()])
            .status()
            .unwrap();
        assert!(kill.success());
    }

    pub fn serve_and_registered_commands_are_subcommands_of_one_binary() {
        block_on(async {
            let mut child = console(&["serve", "--listen", "127.0.0.1:0"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let listening = timeout(WAIT, lines.next_line())
                .await
                .expect("serve never printed its address")
                .unwrap()
                .expect("serve exited before listening");
            let addr = listening
                .strip_prefix("Listening on http://")
                .unwrap_or_else(|| panic!("unexpected first line {listening:?}"))
                .parse()
                .unwrap();

            let health = http_get(addr, "/health").await;
            assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");
            assert!(health.ends_with(r#"{"status":"ok"}"#), "{health}");
            assert!(http_get(addr, "/").await.ends_with("home"));
            let ready = http_get(addr, "/ready").await;
            assert!(ready.starts_with("HTTP/1.1 503"), "{ready}");
            assert!(
                ready.ends_with(r#"{"failed":["database"],"status":"unavailable"}"#),
                "{ready}"
            );

            sigterm(&child);
            let status = timeout(WAIT, child.wait()).await.unwrap().unwrap();
            assert!(status.success(), "{status}");

            let failed = console(&["app:fail"]).output().await.unwrap();
            assert_eq!(failed.status.code(), Some(1));
        });
    }

    pub fn serve_waits_for_its_drain_before_returning() {
        block_on(async {
            let mut child = console(&["serve", "--listen", "127.0.0.1:0"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            timeout(WAIT, lines.next_line())
                .await
                .expect("serve never printed its address")
                .unwrap()
                .expect("serve exited before listening");
            sigterm(&child);
            let output = timeout(WAIT, child.wait_with_output())
                .await
                .unwrap()
                .unwrap();
            assert!(output.status.success(), "{}", output.status);
            assert_eq!(String::from_utf8(output.stderr).unwrap(), "drained\n");
        });
    }

    pub fn serve_keeps_running_when_stdout_is_closed() {
        block_on(async {
            let mut child = console(&["serve", "--listen", "127.0.0.1:0"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            drop(child.stdout.take());

            sleep(Duration::from_secs(1)).await;
            assert_eq!(child.try_wait().unwrap(), None, "serve exited");
            sigterm(&child);
            let status = timeout(WAIT, child.wait()).await.unwrap().unwrap();
            assert!(status.success(), "{status}");
        });
    }

    /// A project directory with one source file, unique per test.
    fn project(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sfr-watch-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "// v1\n").unwrap();
        dir
    }

    /// `serve --watch` in `project`, with `cargo` standing for cargo, in its
    /// own process group so a signal reaches it and its server like Ctrl-C.
    fn watch(project: &std::path::Path, cargo: &str) -> tokio::process::Child {
        console(&["serve", "--watch", "--listen", "127.0.0.1:0"])
            .env("CARGO_MANIFEST_DIR", project)
            .env("CARGO", cargo)
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Ctrl-C in a terminal: SIGINT to the whole process group.
    fn ctrl_c(child: &tokio::process::Child) {
        let kill = std::process::Command::new("kill")
            .args(["-INT", "--", &format!("-{}", child.id().unwrap())])
            .status()
            .unwrap();
        assert!(kill.success());
    }

    async fn next_address(
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ) -> std::net::SocketAddr {
        let line = timeout(WAIT, lines.next_line())
            .await
            .expect("the server never printed its address")
            .unwrap()
            .expect("the server exited before listening");
        line.strip_prefix("Listening on http://")
            .unwrap_or_else(|| panic!("unexpected line {line:?}"))
            .parse()
            .unwrap()
    }

    pub fn serve_watch_restarts_the_server_after_a_change_and_a_build() {
        let project = project("restart");
        block_on(async {
            let mut child = watch(&project, "true");
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let first = next_address(&mut lines).await;
            assert!(http_get(first, "/").await.ends_with("home"));

            std::fs::write(project.join("src/lib.rs"), "// v2, longer\n").unwrap();
            let second = next_address(&mut lines).await;
            assert!(http_get(second, "/").await.ends_with("home"));
            assert!(
                TcpStream::connect(first).await.is_err(),
                "the old server still listens"
            );

            ctrl_c(&child);
            let status = timeout(WAIT, child.wait()).await.unwrap().unwrap();
            assert!(status.success(), "{status}");
            let rest = timeout(WAIT, lines.next_line()).await;
            assert!(
                matches!(rest, Ok(Ok(None))),
                "the server outlived the watcher: {rest:?}"
            );
        });
        std::fs::remove_dir_all(project).unwrap();
    }

    pub fn serve_watch_keeps_the_old_server_when_the_build_fails() {
        let project = project("failed-build");
        block_on(async {
            let mut child = watch(&project, "false");
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let addr = next_address(&mut lines).await;
            let mut errors = BufReader::new(child.stderr.take().unwrap()).lines();

            std::fs::write(project.join("src/lib.rs"), "// v2, longer\n").unwrap();
            timeout(WAIT, async {
                while let Some(line) = errors.next_line().await.unwrap() {
                    if line == "Build failed, still serving the previous build" {
                        return;
                    }
                }
                panic!("the watcher exited without reporting the failed build");
            })
            .await
            .expect("the watcher never reported the failed build");
            assert!(http_get(addr, "/").await.ends_with("home"));

            ctrl_c(&child);
            let status = timeout(WAIT, child.wait()).await.unwrap().unwrap();
            assert!(status.success(), "{status}");
        });
        std::fs::remove_dir_all(project).unwrap();
    }
}

fn a_failing_command_never_prints_its_error() {
    block_on(async {
        for debug in [None, Some("1")] {
            let mut process = console(&["app:fail"]);
            process.env_remove("APP_DEBUG");
            if let Some(debug) = debug {
                process.env("APP_DEBUG", debug);
            }
            let output = process.output().await.unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert_eq!(
                String::from_utf8(output.stderr).unwrap(),
                "command \"app:fail\" failed\n"
            );
        }
    });
}

/// libtest options that take a value: the next argument, unless written
/// `--option=value`.
const OPTIONS_WITH_VALUE: &[&str] = &[
    "--color",
    "--format",
    "--logfile",
    "--shuffle-seed",
    "--skip",
    "--test-threads",
    "-Z",
];

/// Which tests the libtest arguments select: name filters, `--skip` and
/// `--exact` are honoured, every other option is ignored with its value.
#[derive(Debug, Default, PartialEq)]
struct Selection {
    filters: Vec<String>,
    skips: Vec<String>,
    exact: bool,
}

impl Selection {
    fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut selection = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if OPTIONS_WITH_VALUE.contains(&arg.as_str()) {
                let value = args.next();
                if arg == "--skip" {
                    selection.skips.extend(value);
                }
            } else if let Some(skip) = arg.strip_prefix("--skip=") {
                selection.skips.push(skip.to_owned());
            } else if arg == "--exact" {
                selection.exact = true;
            } else if !arg.starts_with('-') {
                selection.filters.push(arg);
            }
        }
        selection
    }

    fn selects(&self, name: &str) -> bool {
        let matches = |pattern: &String| {
            if self.exact {
                name == pattern
            } else {
                name.contains(pattern.as_str())
            }
        };
        (self.filters.is_empty() || self.filters.iter().any(matches))
            && !self.skips.iter().any(matches)
    }
}

fn the_runner_reads_libtest_options() {
    let parse = |args: &[&str]| Selection::parse(args.iter().map(|arg| arg.to_string()));
    let serve = "serve_keeps_running_when_stdout_is_closed";

    let threads = parse(&["--test-threads", "1", "--nocapture"]);
    assert_eq!(threads, Selection::default());
    assert!(threads.selects(serve));
    assert!(parse(&["--test-threads=1", "serve"]).selects(serve));
    assert!(!parse(&["--test-threads", "1", "fail"]).selects(serve));
    assert!(!parse(&["--skip", "serve"]).selects(serve));
    assert!(!parse(&["--skip=serve"]).selects(serve));
    assert!(!parse(&["--exact", "serve"]).selects(serve));
    assert!(parse(&["--exact", serve]).selects(serve));
}

fn main() -> ExitCode {
    if std::env::var_os(FIXTURE_ENV).is_some() {
        return fixture();
    }
    let tests: &[(&str, fn())] = &[
        #[cfg(unix)]
        (
            "serve_and_registered_commands_are_subcommands_of_one_binary",
            serve::serve_and_registered_commands_are_subcommands_of_one_binary,
        ),
        #[cfg(unix)]
        (
            "serve_waits_for_its_drain_before_returning",
            serve::serve_waits_for_its_drain_before_returning,
        ),
        #[cfg(unix)]
        (
            "serve_keeps_running_when_stdout_is_closed",
            serve::serve_keeps_running_when_stdout_is_closed,
        ),
        #[cfg(unix)]
        (
            "serve_watch_restarts_the_server_after_a_change_and_a_build",
            serve::serve_watch_restarts_the_server_after_a_change_and_a_build,
        ),
        #[cfg(unix)]
        (
            "serve_watch_keeps_the_old_server_when_the_build_fails",
            serve::serve_watch_keeps_the_old_server_when_the_build_fails,
        ),
        (
            "a_failing_command_never_prints_its_error",
            a_failing_command_never_prints_its_error,
        ),
        (
            "the_runner_reads_libtest_options",
            the_runner_reads_libtest_options,
        ),
    ];
    let selection = Selection::parse(std::env::args().skip(1));
    let selected: Vec<_> = tests
        .iter()
        .filter(|(name, _)| selection.selects(name))
        .collect();
    println!("\nrunning {} tests", selected.len());
    let mut failed = 0;
    for (name, test) in &selected {
        let passed = catch_unwind(test).is_ok();
        println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });
        failed += usize::from(!passed);
    }
    let outcome = if failed == 0 { "ok" } else { "FAILED" };
    println!(
        "\ntest result: {outcome}. {} passed; {failed} failed\n",
        selected.len() - failed
    );
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
