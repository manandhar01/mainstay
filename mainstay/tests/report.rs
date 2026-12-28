//! What would be sent of an app's errors and panics, and what stays home. The person is
//! made up.

use std::{
    convert::Infallible,
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, body::Body, http::Request, routing::get};
use mainstay::{
    cause,
    report::{
        self, Settings,
        sentry::{
            integrations::tower::{NewSentryLayer, SentryHttpLayer},
            protocol::{Context, Event, Level, Map, Value},
        },
    },
    workers::Workers,
};
use mainstay_test::report::sent;
use tower::ServiceExt;
use tower_http::catch_panic::CatchPanicLayer;

const KEY: &str = "0123456789abcdef";

fn settings() -> Settings<'static> {
    Settings {
        name: "REPORT_DSN",
        dsn: Some("https://0123456789abcdef@reports.example/1"),
        release: Some("api-1.web-2"),
        environment: Some("home"),
        private_fields: &["Salary"],
    }
}

fn run<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(work)
}

fn fields(event: &Event<'_>) -> Map<String, Value> {
    match &event.contexts["Rust Tracing Fields"] {
        Context::Other(fields) => fields.clone(),
        other => panic!("{other:?}"),
    }
}

/// This is what the server groups by, so it may not change by accident.
#[test]
fn an_error_is_an_event_in_a_known_form() {
    let events = sent(&settings(), || {
        tracing::error!(target: "app::bills", tries = 3, tags.job = "bills", error = "timeout", "sending failed");
    });
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert_eq!(e.message.as_deref(), Some("sending failed"));
    assert_eq!(e.logger.as_deref(), Some("app::bills"));
    assert_eq!(e.level, Level::Error);
    assert!(e.logentry.is_none() && e.exception.is_empty() && e.extra.is_empty());
    assert_eq!(e.tags, [("job".to_owned(), "bills".to_owned())].into());
    assert_eq!(
        fields(e),
        [
            ("error".to_owned(), "timeout".into()),
            ("tries".to_owned(), 3.into())
        ]
        .into()
    );
    assert_eq!(e.release.as_deref(), Some("api-1.web-2"));
    assert_eq!(e.environment.as_deref(), Some("home"));
}

#[test]
fn a_warning_goes_along_and_the_rest_stays_in_the_log() {
    let events = sent(&settings(), || {
        tracing::info!(code = 123456, "code made");
        tracing::debug!("marker");
        tracing::warn!(
            to = "me@example.com",
            tries = 2,
            "no answer for me@example.com"
        );
        tracing::error!(to = "me@example.com", salary = 1200, "sending failed");
        tracing::error!(target: "tower_http::trace::on_failure", "response failed");
    });
    assert_eq!(events.len(), 1, "{events:#?}");
    let text = serde_json::to_string(&events[0]).unwrap();
    for private in ["me@example.com", "123456", "marker", "1200", KEY] {
        assert!(!text.contains(private), "{private}: {text}");
    }
    assert_eq!(fields(&events[0])["salary"], "[scrubbed]");
    let crumbs = &events[0].breadcrumbs;
    assert_eq!(crumbs.len(), 1, "{text}");
    assert_eq!(crumbs[0].message.as_deref(), Some("no answer for [email]"));
    assert_eq!(crumbs[0].data["tries"], 2);
}

/// An error that is given whole, not as a text.
#[test]
fn an_errors_own_text_loses_its_emails() {
    let events = sent(&settings(), || {
        let error = anyhow::anyhow!("me@example.com").context("no answer from me@example.com");
        let error: &(dyn Error + 'static) = error.as_ref();
        tracing::error!(error, "sending failed");
    });
    let text = serde_json::to_string(&events[0]).unwrap();
    assert!(!text.contains("me@example.com"), "{text}");
    assert!(text.contains("no answer from [email]"), "{text}");
}

#[test]
fn a_blank_dsn_will_do_for_a_test() {
    for dsn in [None, Some(""), Some("  ")] {
        let settings = Settings { dsn, ..settings() };
        let events = sent(&settings, || tracing::error!("sending failed"));
        assert_eq!(events.len(), 1);
    }
}

#[test]
fn blanks_are_as_good_as_none() {
    for blank in [None, Some(""), Some("  ")] {
        let options = Settings {
            dsn: blank,
            release: blank,
            environment: blank,
            ..settings()
        }
        .options()
        .unwrap();
        assert!(options.dsn.is_none());
        assert!(options.release.is_none() && options.environment.is_none());
        assert!(!options.send_default_pii);
    }
}

#[test]
fn a_wrong_dsn_is_named_and_not_shown() {
    for wrong in [
        "marker",
        "ftp://marker@reports.example/1",
        "https://reports.example/marker",
        "https://marker@reports.example",
        "https://marker@reports.example/",
        "https://marker:marker@reports.example:99999/1",
    ] {
        let error = report::dsn("REPORT_DSN", Some(wrong)).unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(text.contains("REPORT_DSN"), "{text}");
            let shown = text.contains("marker") || text.contains("reports.example");
            assert!(!shown, "{text}");
        }
        assert!(error.source().is_none());
        // The log may say it, also with a context around it.
        let text = error.to_string();
        let error = anyhow::Error::new(error);
        assert_eq!(cause::of(&error), text);
        let error = error.context("reading the settings");
        assert_eq!(cause::of(&error), format!("reading the settings: {text}"));
    }
    let settings = Settings {
        dsn: Some("marker"),
        ..settings()
    };
    assert!(settings.options().is_err() && report::start(&settings).is_err());
    assert!(!format!("{settings:?}").contains("marker"));
    let right = report::dsn("REPORT_DSN", Some(" http://key@127.0.0.1:9000/2 "));
    assert_eq!(right.unwrap().unwrap().host(), "127.0.0.1");
}

/// The app answers and runs on, so nothing else would tell.
#[test]
fn a_caught_panic_is_reported_once() {
    let events = sent(&settings(), || {
        let app = Router::new()
            .route(
                "/bills/{id}",
                get(async || -> &'static str { panic!("disk on fire for me@example.com") }),
            )
            .layer(CatchPanicLayer::new())
            .layer(SentryHttpLayer::new())
            .layer(NewSentryLayer::<Request<Body>>::new_from_top());
        let request = Request::get("/bills/7?q=marker")
            .header("host", "app.example")
            .header("x-any", "marker")
            .body(Body::empty());
        let answer: Result<_, Infallible> = run(app.oneshot(request.unwrap()));
        assert_eq!(answer.unwrap().status(), 500);
    });
    assert_eq!(events.len(), 1, "{events:#?}");
    let e = &events[0];
    assert_eq!(e.level, Level::Fatal);
    assert!(e.message.is_none() && e.logentry.is_none() && e.logger.is_none());
    assert_eq!(e.exception.len(), 1);
    assert_eq!(e.exception[0].ty, "panic");
    assert_eq!(
        e.exception[0].value.as_deref(),
        Some("disk on fire for [email]")
    );
    let request = e.request.as_ref().unwrap();
    assert_eq!(request.method.as_deref(), Some("GET"));
    let url = request.url.as_ref().unwrap();
    assert_eq!(url.as_str(), "http://app.example/bills/7");
    assert!(request.headers.is_empty(), "{request:?}");
}

/// Once from the panic itself; the line about starting again adds nothing.
#[test]
fn a_worker_that_panics_is_reported_once() {
    let runs = Arc::new(AtomicUsize::new(0));
    let events = sent(&settings(), || {
        run(async {
            let mut workers = Workers::new();
            let runs = runs.clone();
            workers.spawn("bills", move |_| {
                let first = runs.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        panic!("disk on fire");
                    }
                    Ok(())
                }
            });
            // Past the pause before it starts again.
            tokio::time::sleep(Duration::from_secs(5)).await;
            workers.stop(Duration::from_secs(1)).await;
        });
    });
    assert_eq!(runs.load(Ordering::SeqCst), 2, "it started again");
    assert_eq!(events.len(), 1, "{events:#?}");
    assert_eq!(
        events[0].exception[0].value.as_deref(),
        Some("disk on fire")
    );
}
