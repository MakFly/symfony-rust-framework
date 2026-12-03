//! Sends a real SIGTERM to this test process, so it stays the only test in
//! this binary.
#![cfg(unix)]

use std::{io::ErrorKind, net::SocketAddr, sync::Arc, time::Duration};

use axum::{Router, routing::get};
use symfony_server::{serve, shutdown_signal};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(5);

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
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let app = Router::new().route(
        "/slow",
        get({
            let (entered, release) = (entered.clone(), release.clone());
            move || async move {
                entered.notify_one();
                release.notified().await;
                "finished"
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve(listener, app, shutdown_signal().unwrap()));

    let in_flight = tokio::spawn(get_slow(addr));
    timeout(WAIT, entered.notified())
        .await
        .expect("the slow request never reached its handler");

    let kill = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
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
    assert!(
        !server.is_finished(),
        "the server stopped before its request"
    );

    release.notify_one();
    let response = timeout(WAIT, in_flight).await.unwrap().unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with("finished"), "{response}");
    timeout(WAIT, server).await.unwrap().unwrap().unwrap();
}
