//! What the second mail server writes to the log.
//!
//! One test in a program of its own: another on another thread, without a log, could make
//! `tracing` decide that nobody listens.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use lettre::Message;
use mainstay::mail::{Encryption, Limits, Mailer, Names, Server, Settings, Via};
use mainstay_test::mail_server::{How, MailServer};

/// What is logged on this thread while `work` runs.
async fn logged(work: impl Future<Output = ()>) -> String {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(text);
            Ok(text.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let logging = tracing::subscriber::set_default(subscriber);
    work.await;
    drop(logging);
    let text = log.0.lock().unwrap().clone();
    String::from_utf8(text).unwrap()
}

fn server(stand_in: &MailServer) -> Server {
    let server = Server::new(&Settings {
        host: Some("127.0.0.1"),
        port: stand_in.port,
        encryption: Encryption::None,
        user: None,
        password: None,
        from: Some("app@example.com"),
        names: Names {
            host: "MAIL_HOST",
            encryption: "MAIL_TLS",
            user: "MAIL_USER",
            password: "MAIL_PASSWORD",
            from: "MAIL_FROM",
        },
    });
    server.unwrap().unwrap()
}

#[tokio::test]
async fn it_says_which_server_did_not_take_an_email_in_safe_words() {
    let refuses = How::RefusesReceiver("550 5.1.1 <me@example.com> marker");
    let main = MailServer::start(refuses).await;
    let backup = MailServer::start(How::Works).await;
    let mailer = Mailer::new(server(&main), Some(server(&backup))).with_limits(Limits {
        skip_main: Duration::from_secs(600),
        ..Limits::default()
    });
    let send = async || {
        let sent = mailer.send(Via::Either, |from| {
            let message = Message::builder().from(from.clone());
            Ok(message.to("me@example.com".parse()?).body(String::new())?)
        });
        sent.await.unwrap();
    };
    let says = "didn't take an email, so it went through the";
    // The second time the backup goes first.
    for (which, then) in [("main", "backup"), ("backup", "main")] {
        let log = logged(send()).await;
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("WARN"), "{log}");
        assert!(
            log.contains(&format!("the {which} mail server {says} {then} one")),
            "{log}"
        );
        assert!(log.contains("550 5.1.1 (no such address)"), "{log}");
        assert!(
            !log.contains("marker") && !log.contains("example.com"),
            "{log}"
        );
        main.is_now(How::Works);
        backup.is_now(refuses);
    }
}
