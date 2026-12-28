//! The error reports an app would have sent, to test that its private fields stay home.

use std::sync::{Arc, Mutex, PoisonError};

use mainstay::report::{
    self, Settings,
    sentry::{
        Client, Envelope, Hub, Transport, TransportFactory, TransportOptions, protocol::Event,
    },
};
use tracing_subscriber::layer::SubscriberExt;

#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<Event<'static>>>>);

impl Transport for Kept {
    fn send_envelope(&self, envelope: Envelope) {
        let mut events = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        events.extend(envelope.event().cloned());
    }
}

impl TransportFactory for Kept {
    fn create_transport_with_options(&self, _: TransportOptions) -> Arc<dyn Transport> {
        Arc::new(self.clone())
    }
}

/// Runs `work` with reporting on, as [`report::start`] sets it up from the app's own
/// settings, and gives back what would have been sent: scrubbed, panics included. Nothing
/// is sent, whatever the DSN, and a blank one will do.
///
/// ```
/// use mainstay::report::Settings;
///
/// let settings = Settings {
///     name: "REPORT_DSN",
///     dsn: None,
///     release: None,
///     environment: None,
///     private_fields: &["salary"],
/// };
/// let sent = mainstay_test::report::sent(&settings, || {
///     tracing::error!(salary = 1200, "paying failed");
/// });
/// assert_eq!(sent[0].message.as_deref(), Some("paying failed"));
/// assert!(!format!("{sent:?}").contains("1200"));
/// ```
///
/// It sees only this thread. So for async work use a plain `#[test]`, and in `work` a
/// current-thread Tokio runtime. A panic that `work` doesn't catch fails the test, as usual.
///
/// # Panics
/// If the DSN is set and wrong.
pub fn sent(settings: &Settings<'_>, work: impl FnOnce()) -> Vec<Event<'static>> {
    let mut options = settings.options().unwrap_or_else(|e| panic!("{e}"));
    let kept = Kept::default();
    options.transport = Some(Arc::new(kept.clone()));
    if options.dsn.is_none() {
        // Without one the client is off.
        options.dsn = "https://key@reports.invalid/1".parse().ok();
    }
    let hub = Hub::new(Some(Arc::new(Client::from(options))), Arc::default());
    let log = tracing_subscriber::registry().with(report::layer());
    Hub::run(Arc::new(hub), || {
        tracing::subscriber::with_default(log, work)
    });
    std::mem::take(&mut *kept.0.lock().unwrap_or_else(PoisonError::into_inner))
}
