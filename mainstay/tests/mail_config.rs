//! The settings for email, by the names that every app uses.

use lettre::Message;
use mainstay::{
    mail::{Encryption, MailConfig, SettingsError, Via},
    secret::Secret,
};
use mainstay_test::mail_server::{How, MailServer, PASSWORD, USER};

const HOST: (&str, &str) = ("SMTP_HOST", "smtp.example.com");
const FROM: (&str, &str) = ("MAIL_FROM", "App <app@example.com>");
const BACKUP: (&str, &str) = ("SMTP_BACKUP_HOST", "smtp.example.org");

fn read(vars: &[(&str, &str)]) -> Result<MailConfig, SettingsError> {
    MailConfig::from_vars(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())))
}

#[test]
fn nothing_set_or_only_empty_lines_is_no_mail_server() {
    let empty: Vec<_> = MailConfig::NAMES.iter().map(|name| (*name, " ")).collect();
    for vars in [&[][..], &empty] {
        let config = read(vars).unwrap();
        for server in [&config.main, &config.backup] {
            assert_eq!((server.host.as_deref(), server.port), (None, 587));
            assert_eq!(server.encryption, Encryption::Starttls);
            assert!(server.user.is_none() && server.password.is_none() && server.from.is_none());
        }
        assert!(config.mailer().unwrap().is_none());
    }
}

#[test]
fn each_setting_is_read() {
    let config = read(&[
        HOST,
        ("SMTP_PORT", "465"),
        ("SMTP_TLS", " tls "),
        ("SMTP_USER", "marker-1"),
        ("SMTP_PASS", "hunter2"),
        FROM,
        BACKUP,
        ("SMTP_BACKUP_PORT", "2525"),
        ("SMTP_BACKUP_TLS", "none"),
        ("SMTP_BACKUP_USER", "marker-2"),
        ("SMTP_BACKUP_PASS", "hunter3"),
        ("SMTP_BACKUP_FROM", "App <app@example.org>"),
        ("OTHER", "x"),
    ])
    .unwrap();
    let all = [&config.main, &config.backup].map(|s| {
        (
            s.host.as_deref().unwrap(),
            s.port,
            s.encryption,
            s.user.as_deref().unwrap(),
            s.password.as_ref().map(Secret::expose).unwrap(),
            s.from.as_deref().unwrap(),
        )
    });
    assert_eq!(
        all,
        [
            (HOST.1, 465, Encryption::Tls, "marker-1", "hunter2", FROM.1),
            (
                BACKUP.1,
                2525,
                Encryption::None,
                "marker-2",
                "hunter3",
                "App <app@example.org>"
            ),
        ]
    );
    // An app may print its settings to its log.
    let shown = format!("{config:?}");
    for private in ["hunter", "marker", "example"] {
        assert!(!shown.contains(private), "{shown}");
    }
}

#[test]
fn a_mistake_names_the_setting_and_not_its_value() {
    let cases: [(&[(&str, &str)], &str); 14] = [
        (&[("SMTP_PORT", "zebra")], "SMTP_PORT must be a port"),
        (&[("SMTP_PORT", "0")], "SMTP_PORT must be a port"),
        (
            &[("SMTP_TLS", "zebra")],
            "SMTP_TLS must be starttls, tls or none",
        ),
        (&[("SMTP_BACKUP_PORT", "zebra")], "SMTP_BACKUP_PORT must be"),
        (&[("SMTP_BACKUP_TLS", "zebra")], "SMTP_BACKUP_TLS must be"),
        (&[HOST], "MAIL_FROM is required when SMTP_HOST is set"),
        (&[HOST, ("MAIL_FROM", "zebra")], "MAIL_FROM isn't an email"),
        (
            &[("SMTP_HOST", "smtp://zebra"), FROM],
            "SMTP_HOST must be only",
        ),
        (
            &[HOST, FROM, ("SMTP_USER", "zebra")],
            "SMTP_USER and SMTP_PASS",
        ),
        (
            &[BACKUP, FROM],
            "SMTP_BACKUP_HOST is set, but SMTP_HOST isn't",
        ),
        (
            &[HOST, FROM, ("SMTP_BACKUP_HOST", "zebra:587")],
            "SMTP_BACKUP_HOST must be only",
        ),
        (
            &[HOST, FROM, BACKUP, ("SMTP_BACKUP_PASS", "zebra")],
            "SMTP_BACKUP_USER and SMTP_BACKUP_PASS",
        ),
        (
            &[HOST, FROM, BACKUP, ("SMTP_BACKUP_TLS", "none")],
            "SMTP_BACKUP_TLS=none",
        ),
        (
            &[HOST, FROM, BACKUP, ("SMTP_BACKUP_FROM", "zebra")],
            "SMTP_BACKUP_FROM isn't an email",
        ),
    ];
    for (vars, expected) in cases {
        let error = match read(vars).and_then(|config| config.mailer()) {
            Ok(_) => panic!("{vars:?} was taken"),
            Err(e) => format!("{e} {e:?}"),
        };
        assert!(error.contains(expected), "{expected}: {error}");
        assert!(!error.contains("zebra"), "{error}");
    }
}

/// From its own sender, or from the main one's.
#[tokio::test]
async fn the_mailer_has_both_servers() {
    let main = MailServer::start(How::RefusesContent("451 4.3.0 later")).await;
    let backup = MailServer::start(How::Works).await;
    let ports = [&main, &backup].map(|server| server.port.to_string());
    let mut config = read(&[
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", &ports[0]),
        ("SMTP_TLS", "none"),
        ("SMTP_USER", USER),
        ("SMTP_PASS", PASSWORD),
        FROM,
        ("SMTP_BACKUP_HOST", "127.0.0.1"),
        ("SMTP_BACKUP_PORT", &ports[1]),
        ("SMTP_BACKUP_TLS", "none"),
        ("SMTP_BACKUP_USER", USER),
        ("SMTP_BACKUP_PASS", PASSWORD),
        ("SMTP_BACKUP_FROM", "App <app@example.org>"),
    ])
    .unwrap();
    // As a line that is there but empty, set by hand.
    for own in [Some("App <app@example.org>"), Some(""), None] {
        config.backup.from = own.map(str::to_string);
        let mailer = config.mailer().unwrap().unwrap();
        assert!(mailer.has_backup());
        let sent = mailer.send(Via::Either, |from| {
            Ok(Message::builder()
                .from(from.clone())
                .to("asha@example.com".parse()?)
                .body("Good morning".to_string())?)
        });
        sent.await.unwrap();
    }
    let from: Vec<_> = backup.emails().into_iter().map(|e| e.from).collect();
    assert_eq!(
        from,
        ["app@example.org", "app@example.com", "app@example.com"]
    );
    assert!(main.emails().is_empty());

    config.backup.host = None;
    assert!(!config.mailer().unwrap().unwrap().has_backup());
}
