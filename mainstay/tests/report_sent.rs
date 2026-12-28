//! Reports that really go out, to a stand-in for a server on this machine.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use mainstay::report::{
    self, Reporting, Settings,
    sentry::{Hub, protocol::Value},
};
use tracing_subscriber::layer::SubscriberExt;

fn settings(dsn: Option<&str>) -> Settings<'_> {
    Settings {
        name: "REPORT_DSN",
        dsn,
        release: None,
        environment: None,
        private_fields: &["salary"],
    }
}

/// Keeps the tests from sharing a client.
fn alone(work: impl FnOnce()) {
    let hub = Arc::new(Hub::new(None, Arc::default()));
    Hub::run(hub, work);
}

/// A server that hands over what it is sent, and answers if it should.
fn server(answers: bool) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dsn = format!("http://key@{}/1", listener.local_addr().unwrap());
    let (give, given) = mpsc::channel();
    thread::spawn(move || {
        let mut open = Vec::new();
        for conn in listener.incoming() {
            let mut conn = conn.unwrap();
            let _ = give.send(read(&conn));
            if answers {
                let answer = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
                conn.write_all(answer.as_bytes()).unwrap();
            } else {
                open.push(conn);
            }
        }
    });
    (dsn, given)
}

/// The request's head and body.
fn read(conn: &TcpStream) -> String {
    let mut reader = BufReader::new(conn);
    let mut text = String::new();
    while !text.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut text).unwrap(), 0, "{text}");
    }
    let head = text.to_lowercase();
    let length = head.split("content-length: ").nth(1).unwrap();
    let mut body = vec![0; length.lines().next().unwrap().parse().unwrap()];
    reader.read_exact(&mut body).unwrap();
    text + &String::from_utf8(body).unwrap()
}

fn start(settings: &Settings<'_>) -> Reporting {
    report::start(settings).unwrap().unwrap()
}

fn log(work: impl FnOnce()) {
    let log = tracing_subscriber::registry().with(report::layer());
    tracing::subscriber::with_default(log, work);
}

/// The event in what a server was sent: the last line of its body.
fn event(request: &str) -> Value {
    serde_json::from_str(request.trim_end().lines().last().unwrap()).unwrap()
}

#[test]
fn a_report_arrives() {
    let (dsn, given) = server(true);
    alone(|| {
        let reporting = start(&Settings {
            release: Some(" api-1.web-2 "),
            environment: Some("home"),
            ..settings(Some(&dsn))
        });
        log(|| {
            tracing::warn!(phone = "marker", "no answer for me@example.com");
            tracing::error!(salary = 1200, to = "marker", tries = 3, "sending failed");
        });
        // It sends what is queued.
        drop(reporting);
        let request = given.try_recv().expect("sent before the end");
        assert!(request.starts_with("POST /api/1/envelope/"), "{request}");
        for private in ["marker", "me@example.com", "1200"] {
            assert!(!request.contains(private), "{private}: {request}");
        }
        let event = event(&request);
        assert_eq!(event["message"], "sending failed");
        assert_eq!(event["logger"], "report_sent");
        assert_eq!(event["release"], "api-1.web-2");
        assert_eq!(event["environment"], "home");
        let fields = &event["contexts"]["Rust Tracing Fields"];
        assert_eq!(fields["salary"], "[scrubbed]");
        assert_eq!(fields["to"], "[scrubbed]");
        assert_eq!(fields["tries"], 3);
        let crumb = &event["breadcrumbs"]["values"][0];
        assert_eq!(crumb["message"], "no answer for [email]");
    });
}

#[test]
fn a_server_that_never_answers_does_not_hold_up_the_end() {
    let (dsn, given) = server(false);
    let (done, ended) = mpsc::channel();
    // On a thread, so that a guard that waits for ever fails the test instead.
    thread::spawn(move || {
        alone(|| {
            let reporting = start(&settings(Some(&dsn)));
            log(|| tracing::error!("sending failed"));
            // The server has it and is silent.
            given.recv().unwrap();
            log(|| tracing::error!("sending failed again"));
            let before = Instant::now();
            drop(reporting);
            done.send(before.elapsed()).unwrap();
        });
    });
    let took = ended.recv_timeout(Duration::from_secs(10));
    let took = took.expect("the guard still waits");
    assert!(took >= Duration::from_millis(1900), "{took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn a_blank_dsn_is_off() {
    alone(|| {
        for blank in [None, Some(""), Some(" ")] {
            assert!(report::start(&settings(blank)).unwrap().is_none());
        }
        assert!(Hub::current().client().is_none());
    });
}

/// Sentry's own start would take each of these where the app gives none.
#[test]
fn the_environments_variables_change_nothing() {
    const NAME: &str = "the_environments_variables_change_nothing";
    const INSIDE: &str = "REPORT_TEST_INSIDE";
    if std::env::var_os(INSIDE).is_none() {
        // Only another program can be given variables safely.
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(INSIDE, "1")
            .env("SENTRY_DSN", "https://marker@reports.invalid/1")
            .env("SENTRY_RELEASE", "marker")
            .env("SENTRY_ENVIRONMENT", "marker")
            .env("SSL_VERIFY", "false")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success(), "{done:?}");
        assert!(said.contains("1 passed"), "{said}");
        return;
    }
    let (dsn, given) = server(true);
    alone(|| {
        assert!(report::start(&settings(None)).unwrap().is_none());
        let reporting = start(&settings(Some(&dsn)));
        let client = Hub::current().client().unwrap();
        assert!(!client.options().accept_invalid_certs);
        log(|| tracing::error!("sending failed"));
        drop(reporting);
        let event = event(&given.try_recv().unwrap());
        let of = |name: &str| event.get(name).cloned();
        assert_eq!((of("release"), of("environment")), (None, None));
    });
}
