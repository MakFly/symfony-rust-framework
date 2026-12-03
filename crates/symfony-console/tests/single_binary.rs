//! Sends a real SIGTERM to this test process, so it stays the only test in
//! this binary.
#![cfg(unix)]

use std::{
    net::{SocketAddr, TcpListener as StdTcpListener},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Router, routing::get};
use clap::{Arg, ArgMatches};
use symfony_console::{Application, Command, CommandFuture, ServeCommand};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};

/// A command another crate would register, standing in for
/// `messenger:consume` or `doctrine:migrations:migrate`.
struct RecordCommand(Arc<Mutex<Vec<String>>>);

impl Command for RecordCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("app:record").arg(Arg::new("value").required(true))
    }

    fn run(self: Box<Self>, args: ArgMatches) -> CommandFuture {
        Box::pin(async move {
            let value = args.get_one::<String>("value").unwrap().clone();
            self.0.lock().unwrap().push(value);
            Ok(())
        })
    }
}

fn application(recorded: &Arc<Mutex<Vec<String>>>) -> Application {
    let app = Router::new().route("/", get(|| async { "home" }));
    Application::new("app")
        .register(ServeCommand::new(app))
        .register(RecordCommand(recorded.clone()))
}

async fn status_line(addr: SocketAddr, path: &str) -> Option<String> {
    let mut stream = TcpStream::connect(addr).await.ok()?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await.ok()?;
    response.lines().next().map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_and_registered_commands_are_subcommands_of_one_binary() {
    let recorded = Arc::new(Mutex::new(Vec::new()));

    application(&recorded)
        .run(["app", "app:record", "done"])
        .await
        .unwrap();
    assert_eq!(*recorded.lock().unwrap(), ["done"]);

    let addr = StdTcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let server = tokio::spawn(application(&recorded).run([
        "app".to_owned(),
        "serve".into(),
        "--listen".into(),
        addr.to_string(),
    ]));
    let health = timeout(Duration::from_secs(5), async {
        loop {
            match status_line(addr, "/health").await {
                Some(line) => break line,
                None => sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .expect("serve never answered /health");
    assert_eq!(health, "HTTP/1.1 200 OK");
    assert_eq!(status_line(addr, "/").await.unwrap(), "HTTP/1.1 200 OK");

    let kill = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop on SIGTERM")
        .unwrap()
        .unwrap();
}
