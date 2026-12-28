//! Which TLS a program uses is the app's choice. One test in a program of its own, since
//! that choice is made once in each.

use std::sync::Arc;

use mainstay::report::{self, Settings};
use rustls::crypto::{CryptoProvider, ring};

#[test]
#[allow(deprecated)]
fn an_apps_own_choice_of_tls_stays() {
    ring::default_provider().install_default().unwrap();
    let before = CryptoProvider::get_default().unwrap().clone();
    let started = report::start(&Settings {
        name: "REPORT_DSN",
        // Nothing listens there, and nothing is reported.
        dsn: Some("http://key@127.0.0.1:9/1"),
        release: None,
        environment: None,
        private_fields: &[],
    });
    assert!(started.unwrap().is_some());
    let after = CryptoProvider::get_default().unwrap();
    assert!(Arc::ptr_eq(&before, after));
}
