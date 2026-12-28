//! Sending through a stand-in for a mail server, over real connections.

use std::time::{Duration, Instant};

use lettre::{Message, message::Mailbox};
use mainstay::{
    mail::{At, Encryption, Names, Server, Settings},
    secret::Secret,
};
use mainstay_test::mail_server::{How, MailServer, PASSWORD, USER};
use tokio::time::timeout;

const MAIN: Names = Names {
    host: "MAIL_HOST",
    encryption: "MAIL_TLS",
    user: "MAIL_USER",
    password: "MAIL_PASSWORD",
    from: "MAIL_FROM",
};

/// Enough for a stand-in that answers.
const PLENTY: Duration = Duration::from_secs(5);
/// Enough for it to take an email, and short to wait for one that doesn't.
const SHORT: Duration = Duration::from_millis(500);

fn at(host: &str, port: u16, encryption: Encryption, from: &str) -> Server {
    let password = Secret::new(PASSWORD);
    let server = Server::new(&Settings {
        host: Some(host),
        port,
        encryption,
        user: Some(USER),
        password: Some(&password),
        from: Some(from),
        names: MAIN,
    });
    server.unwrap().unwrap()
}

fn server(stand_in: &MailServer) -> Server {
    let from = "App <app@example.com>";
    at("127.0.0.1", stand_in.port, Encryption::None, from)
}

fn to(receiver: &'static str) -> impl Fn(&Mailbox) -> anyhow::Result<Message> + Send + Sync {
    move |from| {
        Ok(Message::builder()
            .from(from.clone())
            .to(receiver.parse()?)
            .subject("Hello")
            .body("Good morning".to_string())?)
    }
}

#[tokio::test]
async fn an_email_arrives_with_the_servers_own_sender() {
    let stand_in = MailServer::start(How::Works).await;
    let sent = server(&stand_in).send(PLENTY, to("me@example.com")).await;
    sent.unwrap();
    let [email] = &stand_in.emails()[..] else {
        panic!("one email")
    };
    assert_eq!(
        (email.from.as_str(), email.to.as_str()),
        ("app@example.com", "me@example.com")
    );
    assert!(email.raw.contains("From: App <app@example.com>\n"));
    assert_eq!(stand_in.sign_ins(), 1);
}

#[tokio::test]
async fn a_check_signs_in_and_sends_nothing() {
    let stand_in = MailServer::start(How::Works).await;
    server(&stand_in).check(PLENTY).await.unwrap();
    assert_eq!((stand_in.sign_ins(), stand_in.begun()), (1, 0));
}

#[tokio::test]
async fn a_goodbye_that_is_never_answered_does_not_undo_a_taken_email() {
    let stand_in = MailServer::start(How::SilentAtTheEnd).await;
    let server = server(&stand_in);
    let both = async {
        server.send(SHORT, to("me@example.com")).await.unwrap();
        server.check(SHORT).await.unwrap();
    };
    timeout(PLENTY, both).await.expect("it doesn't wait");
    assert_eq!(stand_in.emails().len(), 1);
}

/// Nobody can know then whether the email was taken.
#[tokio::test]
async fn an_answer_that_does_not_come_in_time_is_a_failure() {
    let stand_in = MailServer::start(How::Works).await;
    for (how, step) in [
        (How::Silent, At::SignIn),
        (How::SilentAfterContent, At::Email),
        (How::HalfAnswer, At::Email),
        (How::Slow(Duration::from_millis(400)), At::SignIn),
    ] {
        stand_in.is_now(how);
        let started = Instant::now();
        let sent = server(&stand_in).send(SHORT, to("me@example.com")).await;
        let failed = sent.unwrap_err();
        assert_eq!(failed.at(), step, "{how:?}");
        assert_eq!(failed.to_string(), "no answer from the mail server");
        let took = started.elapsed();
        assert!(took >= SHORT && took < PLENTY, "{how:?}: {took:?}");
    }
    assert!(stand_in.emails().is_empty());
}

#[tokio::test]
async fn a_server_that_goes_away_did_not_take_the_email() {
    let stand_in = MailServer::start(How::ClosesAfterContent).await;
    let sent = server(&stand_in).send(PLENTY, to("me@example.com")).await;
    let failed = sent.unwrap_err();
    assert_eq!(failed.at(), At::Email);
    assert_eq!(
        failed.to_string(),
        "the mail server went away, or gave an answer that can't be read"
    );
}

/// `localhost` is also `::1` on most machines, where nobody listens.
#[tokio::test]
async fn an_address_that_does_not_answer_gives_way_to_the_next() {
    let stand_in = MailServer::start(How::Works).await;
    let from = "app@example.com";
    let server = at("localhost", stand_in.port, Encryption::None, from);
    server.send(PLENTY, to("me@example.com")).await.unwrap();
}

#[tokio::test]
async fn a_server_that_is_not_there_is_named_as_such() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let server = at("127.0.0.1", port, Encryption::None, "app@example.com");
    let failed = server.check(PLENTY).await.unwrap_err();
    assert_eq!(failed.at(), At::SignIn);
    let text = failed.to_string();
    assert_eq!(text, "the mail server can't be reached: connection refused");
}

/// They can quote the receiver, the email or the password.
#[tokio::test]
async fn the_servers_words_are_only_in_own_words() {
    let stand_in = MailServer::start(How::Works).await;
    for (how, step, safe) in [
        (
            How::RefusesSignIn("535-5.7.8 marker\r\n535 5.7.8 more"),
            At::SignIn,
            "the mail server answered 535 5.7.8 (wrong user name or password)",
        ),
        (
            How::RefusesSignIn("525 5.7.1 marker"),
            At::SignIn,
            "the mail server answered 525 5.7.1 (the account or this server's IP address isn't \
             allowed to sign in)",
        ),
        (
            How::RefusesReceiver("550 5.1.1 <me@example.com> marker"),
            At::Email,
            "the mail server answered 550 5.1.1 (no such address)",
        ),
        (
            How::RefusesContent("554 marker 5.7.1"),
            At::Email,
            "the mail server answered 554",
        ),
    ] {
        stand_in.is_now(how);
        let sent = server(&stand_in).send(PLENTY, to("me@example.com")).await;
        let failed = sent.unwrap_err();
        assert_eq!((failed.at(), failed.to_string()), (step, safe.into()));
        assert!(failed.own_words().contains("marker"), "{how:?}");
        let passed_on = anyhow::Error::from(failed).context("sending");
        for shown in [format!("{passed_on:#}"), format!("{passed_on:?}")] {
            assert!(shown.contains(safe), "{shown}");
            assert!(!shown.contains("marker"), "{shown}");
            assert!(!shown.contains("me@example.com"), "{shown}");
        }
    }
}

#[tokio::test]
async fn a_message_that_cannot_be_made_asks_no_server() {
    let stand_in = MailServer::start(How::Works).await;
    let sent = server(&stand_in)
        .send(PLENTY, to("marker@@example.com"))
        .await;
    let failed = sent.unwrap_err();
    assert_eq!(failed.at(), At::Message);
    assert_eq!(failed.to_string(), "the email can't be made");
    let nothing = server(&stand_in)
        .send(PLENTY, |_| anyhow::bail!("marker"))
        .await;
    let failed = nothing.unwrap_err();
    assert_eq!(failed.own_words(), "marker");
    assert!(!format!("{failed} {failed:?}").contains("marker"));
    assert_eq!(stand_in.connections(), 0);
}

/// It never hears of that address: no fault of the server.
#[tokio::test]
async fn an_address_that_the_server_has_no_way_to_take_is_not_its_failure() {
    let stand_in = MailServer::start(How::Works).await;
    let sent = server(&stand_in).send(PLENTY, to("आशा@example.com")).await;
    let failed = sent.unwrap_err();
    assert_eq!(failed.at(), At::Message);
    assert_eq!(stand_in.begun(), 0);
    assert!(!format!("{failed} {failed:?}").contains("आशा"));
}

/// No password and no email go out in the open.
#[tokio::test]
async fn without_the_encryption_that_is_set_nothing_is_said() {
    let stand_in = MailServer::start(How::Works).await;
    for encryption in [Encryption::Starttls, Encryption::Tls] {
        let server = at("127.0.0.1", stand_in.port, encryption, "app@example.com");
        let sent = server.send(PLENTY, to("me@example.com")).await;
        let failed = sent.unwrap_err();
        assert_eq!(failed.at(), At::SignIn, "{encryption:?}");
        assert_eq!((stand_in.sign_ins(), stand_in.begun()), (0, 0));
        if encryption == Encryption::Starttls {
            assert!(failed.to_string().contains("MAIL_TLS"), "{failed}");
        }
    }
}

/// Whoever answers in place of the mail server gets neither.
#[tokio::test]
async fn a_certificate_that_nobody_vouches_for_is_refused() {
    for (starttls, encryption) in [(true, Encryption::Starttls), (false, Encryption::Tls)] {
        let stand_in = MailServer::start(How::SelfSigned { starttls }).await;
        let server = at("127.0.0.1", stand_in.port, encryption, "app@example.com");
        let failed = server.check(PLENTY).await.unwrap_err();
        assert_eq!(
            (failed.at(), failed.to_string().as_str()),
            (
                At::SignIn,
                "the certificate of the mail server isn't valid for MAIL_HOST"
            )
        );
        assert_eq!((stand_in.connections(), stand_in.sign_ins()), (1, 0));
    }
}
