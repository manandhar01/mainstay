//! The server over real connections.

use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use axum::{Router, extract::ConnectInfo, routing::get};
use mainstay::serve::{Server, Stop};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};

const SOON: Duration = Duration::from_secs(1);

fn router() -> Router {
    Router::new()
        .route(
            "/who",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        )
        .route(
            "/slow",
            get(|| async {
                sleep(Duration::from_millis(300)).await;
                "done"
            }),
        )
        .route("/never", get(std::future::pending::<()>))
}

async fn start(
    set: impl FnOnce(Server) -> Server,
) -> (SocketAddr, Stop, JoinHandle<std::io::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Stop::new();
    let server = set(Server::new(listener, router())).run(stop.clone());
    (addr, stop, tokio::spawn(server))
}

async fn open(addr: SocketAddr, send: &str) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let _ = s.write_all(send.as_bytes()).await;
    s
}

/// What comes back until the connection closes; a reset counts as closed.
async fn rest(mut s: TcpStream) -> String {
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into()
}

async fn ask(addr: SocketAddr, path: &str) -> String {
    let req = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    rest(open(addr, &req).await).await
}

async fn ends(server: JoinHandle<std::io::Result<()>>, within: Duration) {
    timeout(within, server)
        .await
        .expect("the server ends in time")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn handlers_see_the_caller() {
    let (addr, _stop, _server) = start(|s| s).await;
    let answer = ask(addr, "/who").await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.ends_with("127.0.0.1"), "{answer}");
}

#[tokio::test]
async fn half_sent_headers_are_cut_off() {
    let (addr, _stop, _server) = start(|s| s.header_timeout(Duration::from_millis(200))).await;
    let slow = open(addr, "GET /who HTTP/1.1\r\nHo").await;
    let silent = open(addr, "").await;
    timeout(SOON, rest(slow)).await.expect("closed");
    timeout(SOON, rest(silent)).await.expect("closed");
}

/// HTTP/2 has no header time limit here, so it isn't spoken at all.
#[tokio::test]
async fn http2_is_refused() {
    let (addr, _stop, _server) = start(|s| s).await;
    let conn = open(addr, "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await;
    let answer = timeout(SOON, rest(conn)).await.expect("closed");
    assert!(!answer.contains("200"), "{answer}");
}

#[tokio::test]
async fn connections_are_capped() {
    let (addr, _stop, _server) = start(|s| s.max_connections(1)).await;
    let first = open(addr, "").await;
    sleep(Duration::from_millis(50)).await;
    assert_eq!(timeout(SOON, ask(addr, "/who")).await.unwrap(), "");
    drop(first);
    // The server needs a moment to see that it closed, longer on a busy machine.
    let room = async {
        while !ask(addr, "/who").await.ends_with("127.0.0.1") {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(SOON, room).await.expect("room for another");
}

#[tokio::test]
async fn an_open_request_finishes() {
    let (addr, stop, server) = start(|s| s).await;
    let request = tokio::spawn(async move { ask(addr, "/slow").await });
    sleep(Duration::from_millis(100)).await;
    stop.stop();
    ends(server, SOON).await;
    assert!(request.await.unwrap().ends_with("done"));
}

#[tokio::test]
async fn idle_connections_dont_delay_the_end() {
    let (addr, stop, server) = start(|s| s).await;
    // One kept open after a request, as browsers do.
    let mut kept = open(addr, "GET /who HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut buf = [0; 1024];
    assert!(kept.read(&mut buf).await.unwrap() > 0);
    // One opened ahead of need, which browsers do too.
    let _spare = open(addr, "").await;
    sleep(Duration::from_millis(50)).await;
    stop.stop();
    ends(server, SOON).await;
}

#[tokio::test]
async fn an_endless_request_is_dropped() {
    let (addr, stop, server) = start(|s| s.drain(Duration::from_millis(200))).await;
    let request = tokio::spawn(async move { ask(addr, "/never").await });
    sleep(Duration::from_millis(50)).await;
    stop.stop();
    ends(server, SOON).await;
    assert_eq!(timeout(SOON, request).await.unwrap().unwrap(), "");
}

#[tokio::test]
async fn one_stop_ends_several_servers() {
    let stop = Stop::new();
    let mut servers = Vec::new();
    for _ in 0..2 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        servers.push(tokio::spawn(
            Server::new(listener, router()).run(stop.clone()),
        ));
    }
    assert!(!stop.is_stopped());
    stop.stop();
    assert!(stop.is_stopped());
    // Also for one that asks only now.
    timeout(SOON, stop.stopped()).await.unwrap();
    for server in servers {
        ends(server, SOON).await;
    }
}

/// Runs only as the child of the test below.
#[tokio::test]
#[ignore = "started by a_signal_stops_it"]
async fn child_waits_for_a_signal() {
    let stop = Stop::on_signal().unwrap();
    println!("ready");
    timeout(Duration::from_secs(10), stop.stopped())
        .await
        .expect("a signal");
}

#[test]
fn a_signal_stops_it() {
    for signal in ["-TERM", "-INT"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_waits_for_a_signal",
                "--ignored",
                "--nocapture",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        // Read on in the background, or the child could block on a full pipe.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                if line.contains("ready") {
                    let _ = tx.send(());
                }
            }
        });
        rx.recv_timeout(Duration::from_secs(10)).expect("ready");
        let started = Instant::now();
        let id = child.id().to_string();
        assert!(
            Command::new("kill")
                .args([signal, &id])
                .status()
                .unwrap()
                .success()
        );
        assert!(child.wait().unwrap().success(), "{signal}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
