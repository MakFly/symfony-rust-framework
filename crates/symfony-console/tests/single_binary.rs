use clap::ArgMatches;
use symfony_console::{Application, Command, CommandFuture, ConsoleError};
use tokio::process::Command as Process;

const FIXTURE: &str = env!("CARGO_BIN_EXE_console-fixture");

/// Sends SIGTERM to the fixture, so Unix only.
#[cfg(unix)]
mod serve {
    use std::{net::SocketAddr, process::Stdio, time::Duration};

    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpStream,
        process::Command as Process,
        time::timeout,
    };

    use super::FIXTURE;

    const WAIT: Duration = Duration::from_secs(5);

    async fn http_get(addr: SocketAddr, path: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn serve_and_registered_commands_are_subcommands_of_one_binary() {
        let mut child = Process::new(FIXTURE)
            .args(["serve", "--listen", "127.0.0.1:0"])
            .env_remove("APP_DEBUG")
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let listening = timeout(WAIT, lines.next_line())
            .await
            .expect("serve never printed its address")
            .unwrap()
            .expect("serve exited before listening");
        let addr: SocketAddr = listening
            .strip_prefix("Listening on http://")
            .unwrap_or_else(|| panic!("unexpected first line {listening:?}"))
            .parse()
            .unwrap();

        // The fixture app has its own /health route: the probe shadows it.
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

        let pid = child.id().unwrap().to_string();
        let kill = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap();
        assert!(kill.success());
        let status = timeout(WAIT, child.wait()).await.unwrap().unwrap();
        assert!(status.success(), "{status}");

        let failed = Process::new(FIXTURE)
            .arg("app:fail")
            .env_remove("APP_DEBUG")
            .output()
            .await
            .unwrap();
        assert_eq!(failed.status.code(), Some(1));
    }
}

#[tokio::test]
async fn a_failing_command_prints_its_error_only_with_app_debug() {
    let stderr = async |debug: Option<&str>| {
        let mut process = Process::new(FIXTURE);
        process.arg("app:fail").env_remove("APP_DEBUG");
        if let Some(debug) = debug {
            process.env("APP_DEBUG", debug);
        }
        String::from_utf8(process.output().await.unwrap().stderr).unwrap()
    };

    let hidden = stderr(None).await;
    assert_eq!(
        hidden,
        "command \"app:fail\" failed (set APP_DEBUG=1 to show the error)\n"
    );
    let shown = stderr(Some("1")).await;
    assert!(
        shown.contains("postgres://app:s3cr3t@db refused"),
        "{shown}"
    );
}

struct Named(&'static str);

impl Command for Named {
    fn definition(&self) -> clap::Command {
        clap::Command::new(self.0)
    }

    fn run(self: Box<Self>, _: ArgMatches) -> CommandFuture {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn registering_a_taken_command_name_is_an_error() {
    let error = Application::new("app")
        .register(Named("app:sync"))
        .unwrap()
        .register(Named("app:sync"))
        .err()
        .unwrap();

    assert!(
        matches!(&error, ConsoleError::DuplicateCommand(name) if name == "app:sync"),
        "{error:?}"
    );
}

/// A definition whose name changes when clap builds it.
struct Renamed;

impl Command for Renamed {
    fn definition(&self) -> clap::Command {
        clap::Command::new("app:old").defer(|command| command.name("app:new"))
    }

    fn run(self: Box<Self>, _: ArgMatches) -> CommandFuture {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_command_renamed_by_clap_is_an_error_not_a_panic() {
    let application = Application::new("app").register(Renamed).unwrap();

    let outcome = application.run(["app", "app:old"]).await;

    assert!(
        matches!(&outcome, Err(ConsoleError::UnknownCommand(name)) if name == "app:new"),
        "{outcome:?}"
    );
}
