//! Sending through a stand-in for a mail server, over real connections.

use std::time::{Duration, Instant};

use lettre::{
    Message,
    message::{Body, Mailbox, header::ContentTransferEncoding},
};
use mainstay::{
    mail::{At, Encryption, Failed, Limits, Mailer, Names, Server, Settings, Via},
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
/// Enough to look up a name.
const CONNECTS: Duration = Duration::from_secs(20);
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

/// The refusal is the answer, not the silence after it.
#[tokio::test]
async fn a_refusal_is_kept_when_the_goodbye_is_not_answered() {
    let how = How::RefusesAndFallsSilent("550 5.1.1 marker");
    let stand_in = MailServer::start(how).await;
    let started = Instant::now();
    let sent = server(&stand_in).send(PLENTY, to("me@example.com")).await;
    let failed = sent.unwrap_err();
    let safe = "the mail server answered 550 5.1.1 (no such address)";
    assert_eq!((failed.at(), failed.to_string()), (At::Email, safe.into()));
    assert!(failed.own_words().contains("marker"));
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
    // Nor does the goodbye go over the limit.
    let started = Instant::now();
    let sent = server(&stand_in).send(SHORT, to("me@example.com")).await;
    assert_eq!(sent.unwrap_err().to_string(), safe);
    let took = started.elapsed();
    assert!(took < SHORT + Duration::from_millis(300), "{took:?}");
}

#[tokio::test]
async fn a_name_that_cannot_be_looked_up_is_named_as_such() {
    let host = "nope.invalid";
    let server = at(host, 25, Encryption::Starttls, "app@example.com");
    let failed = server.check(CONNECTS).await.unwrap_err();
    assert_eq!(
        failed.to_string(),
        "the mail server can't be reached: the name in MAIL_HOST can't be looked up"
    );
}

#[tokio::test]
async fn a_server_without_a_way_to_sign_in_is_named_as_such() {
    let stand_in = MailServer::start(How::NoSignIn).await;
    let failed = server(&stand_in).check(PLENTY).await.unwrap_err();
    assert_eq!(failed.at(), At::SignIn);
    let text = failed.to_string();
    assert_eq!(
        text,
        "the mail server offers no way to sign in that we know"
    );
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
    let why = "the mail server takes only addresses in plain letters (ASCII)";
    assert_eq!(failed.to_string(), why);
}

/// Only an email that asks for it is sent as it is; others are encoded.
#[tokio::test]
async fn a_text_that_the_server_has_no_way_to_take_is_not_its_failure() {
    let stand_in = MailServer::start(How::Works).await;
    let make = |from: &Mailbox| {
        let raw = ContentTransferEncoding::EightBit;
        let body = Body::new_with_encoding("आशा".to_string(), raw);
        let message = Message::builder().from(from.clone()).to(ME.parse()?);
        Ok(message.body(body.map_err(|_| anyhow::anyhow!("no body"))?)?)
    };
    let failed = server(&stand_in).send(PLENTY, make).await.unwrap_err();
    assert_eq!(failed.at(), At::Message);
    let why =
        "the mail server takes only emails in plain letters (ASCII), and this one isn't encoded so";
    assert_eq!(failed.to_string(), why);
    assert_eq!(stand_in.begun(), 0);
    server(&stand_in)
        .send(PLENTY, |from| {
            let message = Message::builder().from(from.clone()).to(ME.parse()?);
            Ok(message.subject("आशा").body("आशा".to_string())?)
        })
        .await
        .unwrap();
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
            let why = "the mail server doesn't offer the encryption in MAIL_TLS";
            assert_eq!(failed.to_string(), why);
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

// Two servers

const SKIP_MAIN: Duration = Duration::from_millis(1500);

async fn pair(main: How, backup: How) -> (MailServer, MailServer, Mailer) {
    let (main, backup) = (
        MailServer::start(main).await,
        MailServer::start(backup).await,
    );
    let from = "App <app@mail.example.com>";
    let second = at("127.0.0.1", backup.port, Encryption::None, from);
    let mailer = Mailer::new(server(&main), Some(second)).with_limits(Limits {
        first: SHORT,
        second: SHORT,
        check: SHORT,
        skip_main: SKIP_MAIN,
        ..Limits::default()
    });
    (main, backup, mailer)
}

const ME: &str = "me@example.com";

#[test]
fn the_limits_leave_time_for_both() {
    let limits = Limits::default();
    let seconds = [
        limits.alone,
        limits.first,
        limits.second,
        limits.check,
        limits.skip_main,
    ]
    .map(|limit| limit.as_secs());
    assert_eq!(seconds, [45, 20, 25, 40, 120]);
    assert!(limits.longest_send() <= Duration::from_secs(47));
}

#[tokio::test]
async fn the_backup_takes_what_the_main_server_does_not() {
    let (main, backup, mailer) = pair(How::Works, How::Works).await;
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.emails().len(), backup.connections()), (1, 0));
    main.is_now(How::RefusesReceiver("550 no"));
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.emails().len(), backup.emails().len()), (1, 1));
    // With its own sender.
    assert_eq!(backup.emails()[0].from, "app@mail.example.com");
}

#[tokio::test]
async fn an_email_that_was_taken_does_not_go_out_through_the_other_too() {
    let (main, backup, mailer) = pair(How::SilentAtTheEnd, How::Works).await;
    let sent = timeout(PLENTY, mailer.send(Via::Either, to(ME))).await;
    sent.unwrap().unwrap();
    assert_eq!((main.emails().len(), backup.connections()), (1, 0));
}

#[tokio::test]
async fn a_main_server_that_hangs_leaves_time_for_the_backup() {
    let (_main, backup, mailer) = pair(How::Silent, How::Works).await;
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!(backup.emails().len(), 1);
}

/// In both orders: a longer one for the first would break the promise of `longest_send`.
#[tokio::test]
async fn the_first_that_is_asked_gets_the_first_limit() {
    let limits = Limits {
        alone: PLENTY,
        first: Duration::from_millis(400),
        second: Duration::from_millis(1600),
        ..Limits::default()
    };
    let (main, backup, mailer) = pair(How::Silent, How::Works).await;
    let mailer = mailer.with_limits(limits);
    for (silent, works) in [(&main, &backup), (&backup, &main)] {
        silent.is_now(How::Silent);
        works.is_now(How::Works);
        let started = Instant::now();
        mailer.send(Via::Either, to(ME)).await.unwrap();
        let took = started.elapsed();
        assert!(took >= limits.first && took < limits.second, "{took:?}");
    }
    assert_eq!((main.emails().len(), backup.emails().len()), (1, 1));
}

#[tokio::test]
async fn one_that_is_asked_alone_gets_its_own_limit() {
    let (_main, _backup, mailer) = pair(How::Silent, How::Silent).await;
    let mailer = mailer.with_limits(Limits {
        alone: SHORT,
        first: PLENTY,
        second: PLENTY,
        ..Limits::default()
    });
    for via in [Via::Main, Via::Backup] {
        let started = Instant::now();
        mailer.send(via, to(ME)).await.unwrap_err();
        let took = started.elapsed();
        assert!(took >= SHORT && took < SHORT * 3, "{via:?}: {took:?}");
    }
}

#[tokio::test]
async fn after_a_failure_the_backup_goes_first_for_a_while() {
    let (main, backup, mailer) = pair(How::RefusesSignIn("535 no"), How::Works).await;
    mailer.send(Via::Either, to(ME)).await.unwrap();
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.connections(), backup.emails().len()), (1, 2));
    // The main server still gets what the backup doesn't take.
    main.is_now(How::Works);
    backup.is_now(How::RefusesContent("554 no"));
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.emails().len(), backup.emails().len()), (1, 2));
    // It took one, so it goes first again.
    backup.is_now(How::Works);
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.emails().len(), backup.emails().len()), (2, 2));
    // And after a while without a word from it.
    main.is_now(How::RefusesSignIn("535 no"));
    mailer.send(Via::Either, to(ME)).await.unwrap();
    main.is_now(How::Works);
    tokio::time::sleep(SKIP_MAIN).await;
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.emails().len(), backup.emails().len()), (3, 3));
}

/// How far the main server and the backup came.
fn how_far(error: &mainstay::mail::Error) -> [Option<At>; 2] {
    [error.main(), error.backup()].map(|failed| failed.map(Failed::at))
}

#[tokio::test]
async fn both_refusals_are_kept_apart() {
    let refusals = (
        How::RefusesSignIn("535 5.7.8 marker-one"),
        How::RefusesReceiver("550 5.1.1 marker-two"),
    );
    let (_main, _backup, mailer) = pair(refusals.0, refusals.1).await;
    // The second time the backup goes first; the main server is named first all the same.
    for _ in 0..2 {
        let error = mailer.send(Via::Either, to(ME)).await.unwrap_err();
        let safe = "the mail server answered 535 5.7.8 (wrong user name or password); the backup \
                    too: the mail server answered 550 5.1.1 (no such address)";
        assert_eq!(error.to_string(), safe);
        assert!(!format!("{error:?}").contains("marker"), "{error:?}");
        assert_eq!(how_far(&error), [Some(At::SignIn), Some(At::Email)]);
        let words = error.own_words();
        let (one, two) = words.split_once("; the backup too: ").unwrap();
        assert!(one.contains("marker-one") && two.contains("marker-two"));
        // As the app gets it, through anyhow.
        let passed_on = anyhow::Error::from(error);
        assert!(!format!("{passed_on:#} {passed_on:?}").contains("marker"));
        let found = passed_on.downcast_ref::<mainstay::mail::Error>().unwrap();
        assert_eq!(found.own_words(), words);
    }
}

#[tokio::test]
async fn an_email_that_cannot_be_made_marks_no_server() {
    let (main, backup, mailer) = pair(How::Works, How::Works).await;
    for receiver in ["marker@@example.com", "आशा@example.com"] {
        let error = mailer.send(Via::Either, to(receiver)).await.unwrap_err();
        assert!(!error.to_string().contains("example.com"), "{error}");
        assert_eq!(how_far(&error), [Some(At::Message); 2]);
    }
    assert_eq!((main.begun(), backup.begun()), (0, 0));
    assert_eq!(mailer.check().await.unwrap(), None);
    mailer.send(Via::Either, to(ME)).await.unwrap();
    assert_eq!((main.emails().len(), backup.emails().len()), (1, 0));
}

#[tokio::test]
async fn one_server_by_name_is_the_only_one_asked() {
    let (main, backup, mailer) = pair(How::RefusesSignIn("535 no"), How::Works).await;
    assert!(mailer.has_backup());
    let error = mailer.send(Via::Main, to(ME)).await.unwrap_err();
    assert_eq!(how_far(&error), [Some(At::SignIn), None]);
    assert_eq!((main.connections(), backup.connections()), (1, 0));
    mailer.send(Via::Backup, to(ME)).await.unwrap();
    assert_eq!((main.connections(), backup.connections()), (1, 1));
}

#[tokio::test]
async fn two_at_once_while_the_main_server_fails_arrive_once_each() {
    let (_main, backup, mailer) = pair(How::RefusesSignIn("535 no"), How::Works).await;
    let (one, two) = tokio::join!(
        mailer.send(Via::Either, to("one@example.com")),
        mailer.send(Via::Either, to("two@example.com")),
    );
    one.and(two).unwrap();
    let mut receivers: Vec<_> = backup.emails().into_iter().map(|e| e.to).collect();
    receivers.sort();
    assert_eq!(receivers, ["one@example.com", "two@example.com"]);
}

#[tokio::test]
async fn the_check_names_the_one_that_fails() {
    let (main, backup, mailer) = pair(How::Works, How::Works).await;
    assert_eq!(mailer.check().await.unwrap(), None);
    main.is_now(How::RefusesSignIn("525 5.7.13 marker"));
    let main_says = "the mail server answered 525 5.7.13 (the account is disabled)";
    assert_eq!(
        mailer.check().await.unwrap().unwrap(),
        format!("the main mail server fails, so emails go through the backup: {main_says}")
    );
    // Nor the other way round, when it is the backup.
    main.is_now(How::Works);
    backup.is_now(How::RefusesSignIn("535 marker"));
    let note = mailer.check().await.unwrap().unwrap();
    assert!(note.starts_with("the backup mail server fails: ") && !note.contains("marker"));
    // Both at once: one after the other could take twice the limit.
    main.is_now(How::Silent);
    backup.is_now(How::Silent);
    let started = Instant::now();
    mailer.check().await.unwrap_err();
    let took = started.elapsed();
    assert!(took < SHORT * 2, "{took:?}");
    main.is_now(How::RefusesSignIn("525 5.7.13 marker"));
    let error = mailer.check().await.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("{main_says}; the backup too: no answer from the mail server")
    );
    main.is_now(How::Works);
    assert_eq!(
        mailer.check().await.unwrap().unwrap(),
        "the backup mail server fails: no answer from the mail server"
    );
    assert_eq!((main.begun(), backup.begun()), (0, 0));
}

#[tokio::test]
async fn the_check_says_when_a_server_signs_in_but_took_nothing() {
    let refusal = How::RefusesReceiver("550 marker");
    let (main, backup, mailer) = pair(refusal, refusal).await;
    mailer.send(Via::Either, to(ME)).await.unwrap_err();
    assert_eq!(
        mailer.check().await.unwrap().unwrap(),
        "the main mail server didn't take the last email; the backup mail server didn't take the \
         last email"
    );
    main.is_now(How::Works);
    backup.is_now(How::Works);
    mailer.send(Via::Main, to(ME)).await.unwrap();
    mailer.send(Via::Backup, to(ME)).await.unwrap();
    assert_eq!(mailer.check().await.unwrap(), None);
}

#[tokio::test]
async fn without_a_backup_the_main_server_is_all_there_is() {
    let stand_in = MailServer::start(How::RefusesReceiver("550 marker")).await;
    let mailer = Mailer::new(server(&stand_in), None);
    assert!(!mailer.has_backup());
    let error = mailer.send(Via::Either, to(ME)).await.unwrap_err();
    assert_eq!(error.to_string(), "the mail server answered 550");
    assert!(error.own_words().contains("marker"));
    assert_eq!(how_far(&error), [Some(At::Email), None]);
    // Whether one refusal says something about the server is for the app to judge.
    assert_eq!(mailer.check().await.unwrap(), None);
    let error = mailer.send(Via::Backup, to(ME)).await.unwrap_err();
    assert_eq!(error.to_string(), "there is no backup mail server");
    assert_eq!(how_far(&error), [None, None]);
    stand_in.is_now(How::RefusesSignIn("535 marker"));
    let error = mailer.check().await.unwrap_err();
    assert!(!error.to_string().contains("backup"), "{error}");
}

/// What a time limit around it has to allow for.
#[tokio::test]
async fn no_send_takes_longer_than_the_longest() {
    const MARGIN: Duration = Duration::from_millis(300);
    let limits = Limits {
        alone: SHORT,
        first: SHORT,
        second: SHORT,
        ..Limits::default()
    };
    let late = How::TakesLate(Duration::from_millis(350));
    // In both orders: after the first failure the backup goes first.
    for (main, backup, taken) in [
        (How::Silent, How::Silent, [0, 0]),
        (How::Silent, late, [0, 1]),
        (late, How::Silent, [1, 0]),
    ] {
        let (main, backup, mailer) = pair(main, backup).await;
        let mailer = mailer.with_limits(limits);
        if taken == [1, 0] {
            let how = How::RefusesSignIn("535 no");
            main.is_now(how);
            mailer.send(Via::Either, to(ME)).await.unwrap_err();
            main.is_now(late);
        }
        let started = Instant::now();
        let sent = mailer.send(Via::Either, to(ME)).await;
        let took = started.elapsed();
        assert_eq!(sent.is_ok(), taken != [0, 0]);
        assert_eq!([main.emails().len(), backup.emails().len()], taken);
        assert!(took >= SHORT * 3 / 2, "both were asked: {took:?}");
        assert!(took < limits.longest_send() + MARGIN, "{took:?}");
        // The last one uses all of it but what the server left of its limit.
        if taken != [0, 0] {
            assert!(took > limits.longest_send() - SHORT, "{took:?}");
        }
    }
}

/// Apps keep them behind a trait of their own.
#[tokio::test]
async fn its_futures_can_be_boxed_and_moved_to_another_thread() {
    type Boxed<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;
    let (main, _backup, mailer) = pair(How::Works, How::Works).await;
    let receiver = String::from(ME);
    let make = |from: &Mailbox| {
        Ok(Message::builder()
            .from(from.clone())
            .to(receiver.parse()?)
            .body(String::new())?)
    };
    let sending: Boxed<'_, _> = Box::pin(mailer.send(Via::Either, make));
    sending.await.unwrap();
    let checking: Boxed<'_, _> = Box::pin(mailer.check());
    assert_eq!(checking.await.unwrap(), None);
    assert_eq!(main.emails().len(), 1);
}
