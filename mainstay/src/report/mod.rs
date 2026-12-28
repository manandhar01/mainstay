//! Reporting errors and panics to a server that speaks Sentry's protocol.
//!
//! What the app logs as an error becomes an event, with the warnings before it, and so does
//! a panic. [`Settings`] has what the app gives, [`start`] turns it on, and [`layer`] joins
//! it to the app's log. Without a DSN all of it is off.
//!
//! ```
//! use mainstay::report::{self, Settings};
//! use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
//!
//! fn main() -> Result<(), report::DsnError> {
//!     // First, on the main thread, and kept until the program ends: dropping it sends
//!     // what is queued.
//!     let reporting = report::start(&Settings {
//!         name: "REPORT_DSN",
//!         dsn: None, // from the app's settings
//!         release: Some("1.4.2"),
//!         environment: Some("home"),
//!         private_fields: &["salary", "pan"],
//!     })?;
//!     tracing_subscriber::registry()
//!         .with(tracing_subscriber::fmt::layer())
//!         .with(reporting.is_some().then(report::layer))
//!         .init();
//!     // … the app
//!     Ok(())
//! }
//! ```
//!
//! With `#[tokio::main]` the guard goes only after everything else in `main`; an app that
//! builds its own runtime drops the guard after it.
//!
//! # The request
//!
//! Two layers of [`sentry`]'s own put the request's method and address on each event. The app
//! adds them outside of all others, in this order:
//!
//! ```
//! # #[cfg(feature = "server")] {
//! use mainstay::report::sentry::integrations::tower::{NewSentryLayer, SentryHttpLayer};
//!
//! # let app: axum::Router = axum::Router::new();
//! let app = app
//!     .layer(SentryHttpLayer::new())
//!     .layer(NewSentryLayer::new_from_top());
//! # let _: axum::Router = app;
//! # }
//! ```
//!
//! They do nothing while reporting is off. Work that a handler spawns keeps the request with
//! `tokio::spawn(work.bind_hub(Hub::current()))`, from [`sentry::SentryFutureExt`].
//!
//! # What never leaves
//!
//! - The user, and of a request the cookies, body, query string, headers and environment.
//! - Email addresses, in any text.
//! - The value of a private field, at any depth, in the fields of a log line, tags, extra,
//!   contexts and breadcrumbs. Private are names with `email`, `name`, `phone`, `mobile`,
//!   `code`, `otp`, `password`, `token`, `secret`, `cookie`, `session`, `authorization`,
//!   `address`, `body` or `keyword` in them, `to` and `ip` as whole names, and what the app
//!   adds in [`Settings::private_fields`].
//!
//! **Everything else goes out as it is**: the text of a log line and of an error, a path, and
//! **a panic's message**. So log an error with [`cause::of`](crate::cause::of), put a person's
//! data in fields and not in the text, and don't let a panic quote any. The machine's name goes
//! along too.
//!
//! An app tests its own fields with `mainstay_test::report::sent`.

use std::{
    borrow::Cow,
    fmt,
    str::FromStr,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use rustls::crypto::{CryptoProvider, ring};
/// The crate this is built on. An app uses it from here and doesn't name it among its own
/// dependencies: with two versions of it, the app's hub isn't the one that [`start`] sets up,
/// and what the app reports there is lost without a word.
pub use sentry;
use sentry::{
    Client, ClientOptions, Hub,
    integrations::{
        backtrace::{AttachStacktraceIntegration, ProcessStacktraceIntegration},
        contexts::ContextIntegration,
        panic::PanicIntegration,
        tracing::{BreadcrumbLayer, ErrorLayer},
    },
    transports::DefaultTransportFactory,
    types::{Dsn, ParseDsnError},
};
use tracing::Level;
use tracing_subscriber::{Layer, filter::filter_fn, registry::LookupSpan};

mod scrub;

/// How long the end of the program waits for reports still on their way.
const LAST_REPORTS: Duration = Duration::from_secs(2);

/// Where reports go and what they say of the app. An empty text, or one of only spaces, is as
/// good as none.
#[derive(Clone, Copy)]
pub struct Settings<'a> {
    /// What the app calls the DSN's setting, so that an error can name it.
    pub name: &'static str,
    /// The server's address with the key, such as `https://key@reports.example.com/1`. None
    /// is off.
    pub dsn: Option<&'a str>,
    /// The build.
    pub release: Option<&'a str>,
    /// Which of the app's installations this is.
    pub environment: Option<&'a str>,
    /// Names of the app's own fields whose values never leave, besides the common ones, which
    /// always count: see the [module](self). Upper and lower case are the same.
    ///
    /// A name matches anywhere in a field's: `salary` also `net_salary` and `salaryPaid`. One
    /// of up to three letters would match inside other words, so it matches only as a word of
    /// its own: `pan` is in `pan_number`, `userPan` and `pan2`, not in `company`. An empty one
    /// matches nothing.
    pub private_fields: &'a [&'a str],
}

/// Without the DSN, which has a key in it: an app may print its settings to its log.
impl fmt::Debug for Settings<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = f.debug_struct("Settings");
        shown.field("name", &self.name);
        shown.field("release", &self.release);
        shown.field("environment", &self.environment);
        shown.field("private_fields", &self.private_fields);
        shown.finish_non_exhaustive()
    }
}

impl Settings<'_> {
    /// What [`start`] gives to Sentry's client. Only for a test that needs the client itself;
    /// `mainstay_test::report::sent` does for most.
    pub fn options(&self) -> Result<ClientOptions, DsnError> {
        let mut options = ClientOptions::default();
        options.dsn = dsn(self.name, self.dsn)?;
        options.release = set(self.release).map(|text| Cow::Owned(text.into()));
        options.environment = set(self.environment).map(|text| Cow::Owned(text.into()));
        options.send_default_pii = false;
        options.max_breadcrumbs = 30;
        options.shutdown_timeout = LAST_REPORTS;
        let private = scrub::Private::new(self.private_fields);
        options.before_send = Some(Arc::new(move |event| Some(private.scrub(event))));
        // What `sentry::init` adds by itself. It would also fill the gaps from variables such
        // as SENTRY_RELEASE, and let SSL_VERIFY turn off the check of the server's certificate.
        options.default_integrations = false;
        options.integrations = vec![
            Arc::new(AttachStacktraceIntegration),
            Arc::new(ContextIntegration::default()),
            Arc::new(PanicIntegration::default()),
            Arc::new(ProcessStacktraceIntegration),
        ];
        options.transport = Some(Arc::new(DefaultTransportFactory));
        Ok(options)
    }
}

/// It names the setting and never shows its value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{name} isn't a valid DSN: {why}")]
pub struct DsnError {
    name: &'static str,
    why: &'static str,
}

fn set(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Reads a DSN, and does nothing else: for an app's check of its settings. `None` if it is
/// blank.
pub fn dsn(name: &'static str, value: Option<&str>) -> Result<Option<Dsn>, DsnError> {
    let read = set(value).map(Dsn::from_str).transpose();
    read.map_err(|e| DsnError {
        name,
        why: match e {
            ParseDsnError::InvalidUrl => "it isn't an address",
            ParseDsnError::InvalidScheme => "it doesn't begin with http:// or https://",
            ParseDsnError::NoUsername => "it has no key before an @",
            ParseDsnError::NoProjectId | ParseDsnError::InvalidProjectId(_) => {
                "it has no project at its end"
            }
        },
    })
}

/// Reporting is on while this is kept. Dropping it sends what is queued, for at most 2
/// seconds.
#[must_use = "dropping it ends reporting"]
pub struct Reporting(Arc<Client>);

impl Drop for Reporting {
    fn drop(&mut self) {
        let client = self.0.clone();
        let (done, finished) = mpsc::channel();
        // Sentry's own limit covers only what is queued: after it, the client waits for the
        // report being sent, for ever if the server never answers. So it gets a thread, which
        // ends with the program.
        let closing = thread::Builder::new().spawn(move || {
            client.close(Some(LAST_REPORTS));
            let _ = done.send(());
        });
        if closing.is_ok() {
            let _ = finished.recv_timeout(LAST_REPORTS);
        }
    }
}

/// Turns on reporting, panics included. `None` without a DSN. Keep the answer for the life of
/// the program, and call it on the main thread before others are started: they take over what
/// is set up there.
///
/// If the app hasn't chosen how the program does TLS, it is done with ring from then on. A
/// proxy named in the usual variables, such as `HTTPS_PROXY`, is used; no other variable is
/// read.
pub fn start(settings: &Settings<'_>) -> Result<Option<Reporting>, DsnError> {
    let options = settings.options()?;
    if options.dsn.is_none() {
        return Ok(None);
    }
    // Sentry's HTTP client takes the program's own, and panics without one.
    if CryptoProvider::get_default().is_none() {
        // Deprecated only for its lack of a post-quantum key exchange. The other choice needs
        // a C compiler for every build. An error means that another thread was faster.
        #[allow(deprecated)]
        let _ = ring::default_provider().install_default();
    }
    let client = Arc::new(Client::from(options));
    Hub::current().bind_client(Some(client.clone()));
    Ok(Some(Reporting(client)))
}

/// Joins reporting to the app's log: errors are events, warnings go along with the next one,
/// and the rest stays in the log.
///
/// What tower-http logs of a failed response or a caught panic is left out: the handler has
/// logged the cause, and the panic has been reported.
pub fn layer<S>() -> impl Layer<S>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    let again = |target: &str| {
        ["tower_http::trace", "tower_http::catch_panic"]
            .iter()
            .any(|module| target.starts_with(module))
    };
    let errors = filter_fn(move |line| *line.level() == Level::ERROR && !again(line.target()));
    let warnings = filter_fn(|line| *line.level() == Level::WARN);
    ErrorLayer::new()
        .with_filter(errors)
        .and_then(BreadcrumbLayer::new().with_filter(warnings))
}
