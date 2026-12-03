//! The server runs in a child process (this test binary re-executed with
//! `CHILD_ENV` set) and the parent sends it a real SIGTERM, so an early exit
//! of the server cannot pass for a clean shutdown. The child prints its
//! markers on stderr: libtest owns its stdout and may leave a line open.
#![cfg(unix)]

use std::{io::ErrorKind, net::SocketAddr, process::Stdio, time::Duration};

use axum::{Router, routing::get};
use symfony_server::{serve, shutdown_signal};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::Notify,
    time::{sleep, timeout},
};

const CHILD_ENV: &str = "SYMFONY_SERVER_SIGTERM_CHILD";
const WAIT: Duration = Duration::from_secs(5);

/// Child side: serves `/slow`, whose handler prints `entered` and answers
/// once a line arrives on stdin, until SIGTERM.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by sigterm_stops_accepting_then_finishes_requests_in_flight"]
async fn sigterm_child_server() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let release = std::sync::Arc::new(Notify::new());
    tokio::spawn({
        let release = release.clone();
        async move {
            let mut line = String::new();
            BufReader::new(tokio::io::stdin())
                .read_line(&mut line)
                .await
                .unwrap();
            release.notify_one();
        }
    });
    let app = Router::new().route(
        "/slow",
        get(move || async move {
            eprintln!("entered");
            release.notified().await;
            "finished"
        }),
    );
    let shutdown = shutdown_signal().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    eprintln!("listening={}", listener.local_addr().unwrap());
    serve(listener, app, shutdown).await.unwrap();
    eprintln!("stopped");
}

async fn get_slow(addr: SocketAddr) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_stops_accepting_then_finishes_requests_in_flight() {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sigterm_child_server",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        // A single test thread makes libtest print `test name ... ` with no
        // newline before the test runs.
        .env("RUST_TEST_THREADS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut next_line = async |prefix: &str| {
        timeout(WAIT, async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Some(rest) = line.strip_prefix(prefix) {
                    return rest.to_owned();
                }
            }
            panic!("the child exited before printing {prefix:?}");
        })
        .await
        .unwrap_or_else(|_| panic!("the child never printed {prefix:?}"))
    };

    let addr: SocketAddr = next_line("listening=").await.parse().unwrap();
    let in_flight = tokio::spawn(get_slow(addr));
    next_line("entered").await;

    let pid = child.id().unwrap().to_string();
    let kill = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(kill.success());

    let refused = timeout(WAIT, async {
        loop {
            match TcpStream::connect(addr).await {
                Ok(_) => sleep(Duration::from_millis(10)).await,
                Err(error) => break error.kind(),
            }
        }
    })
    .await
    .expect("the server still accepts connections after SIGTERM");
    assert_eq!(refused, ErrorKind::ConnectionRefused);
    assert!(!in_flight.is_finished(), "the request in flight was cut");

    stdin.write_all(b"release\n").await.unwrap();
    let response = timeout(WAIT, in_flight).await.unwrap().unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with("finished"), "{response}");
    next_line("stopped").await;
    let status = timeout(WAIT, child.wait()).await.unwrap().unwrap();
    assert!(status.success(), "{status}");
}
