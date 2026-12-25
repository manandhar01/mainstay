//! Serving the built web app, and the security headers for every answer.

use std::{io, path::Path};

use axum::{
    Router,
    extract::Request,
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

/// A built web app, from [`spa`].
pub struct Spa {
    /// Use as the app's `fallback_service`.
    pub router: Router,
    /// The inline scripts of its `index.html`, for [`Headers::script_hashes`].
    pub script_hashes: Vec<String>,
}

/// Serves the web app built into `dir`. Files under `/assets/` have a hash in their name
/// and are kept by browsers for good; everything else is checked on each load, or a phone
/// could run an old version after a deploy. An address that is no file gets `index.html`,
/// for the app's own router, except under `/assets/`: there it is a 404, since a browser
/// would otherwise take the page for a script.
///
/// An error means `index.html` can't be read.
pub fn spa(dir: &Path) -> io::Result<Spa> {
    let index = dir.join("index.html");
    let script_hashes = inline_script_hashes(&std::fs::read_to_string(&index)?);
    let assets = ServeDir::new(dir.join("assets")).append_index_html_on_directories(false);
    let router = Router::new()
        .nest_service("/assets", assets)
        .fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)))
        .layer(middleware::from_fn(cache));
    Ok(Spa {
        router,
        script_hashes,
    })
}

async fn cache(req: Request, next: Next) -> Response {
    let hashed = req.uri().path().starts_with("/assets/");
    let mut res = next.run(req).await;
    let found = res.status().is_success() || res.status() == StatusCode::NOT_MODIFIED;
    let value = if hashed && found {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    res.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static(value));
    res
}

/// `'sha256-…'` for each inline `<script>`, so the policy can forbid all others.
fn inline_script_hashes(html: &str) -> Vec<String> {
    let mut hashes = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        rest = &rest[start..];
        let Some(tag_end) = rest.find('>') else { break };
        let (tag, body) = (&rest[..tag_end], &rest[tag_end + 1..]);
        let Some(close) = body.find("</script>") else {
            break;
        };
        if !tag.contains(" src=") && !body[..close].trim().is_empty() {
            let digest = Sha256::digest(&body.as_bytes()[..close]);
            hashes.push(format!("'sha256-{}'", STANDARD.encode(digest)));
        }
        rest = &body[close..];
    }
    hashes
}

/// Security headers for every answer: no sniffing of types, no framing, little sent to
/// other sites, and a content policy that allows only the app's own files. Add other
/// sources by name. A header a handler sets itself is kept.
#[derive(Debug, Clone, Default)]
pub struct Headers {
    script: String,
    style: String,
    connect: String,
    frame: String,
    img: String,
    hsts: bool,
}

fn add(list: &mut String, source: &str) {
    list.push(' ');
    list.push_str(source);
}

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    /// The web app's inline scripts, from [`Spa`].
    pub fn script_hashes(mut self, hashes: &[String]) -> Self {
        for hash in hashes {
            add(&mut self.script, hash);
        }
        self
    }

    pub fn script(mut self, source: &str) -> Self {
        add(&mut self.script, source);
        self
    }

    pub fn style(mut self, source: &str) -> Self {
        add(&mut self.style, source);
        self
    }

    pub fn connect(mut self, source: &str) -> Self {
        add(&mut self.connect, source);
        self
    }

    pub fn frame(mut self, source: &str) -> Self {
        add(&mut self.frame, source);
        self
    }

    pub fn img(mut self, source: &str) -> Self {
        add(&mut self.img, source);
        self
    }

    /// Tells browsers to use only HTTPS for a year. Only for an app that is always
    /// behind it: it can't be taken back.
    pub fn hsts(mut self, on: bool) -> Self {
        self.hsts = on;
        self
    }

    fn policy(&self) -> String {
        let Self {
            script,
            style,
            connect,
            frame,
            img,
            ..
        } = self;
        // Styles stay 'unsafe-inline': dialog libraries add a <style> to lock scrolling.
        // blob: is for previews of files.
        format!(
            "default-src 'self'; script-src 'self'{script}; \
             style-src 'self' 'unsafe-inline'{style}; img-src 'self' data: blob:{img}; \
             font-src 'self' data:; connect-src 'self'{connect}; \
             frame-src 'self' blob:{frame}; worker-src 'self'; manifest-src 'self'; \
             object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'"
        )
    }

    /// Adds the headers to every answer of `router`, its 404s included. Routes merged in
    /// afterwards don't get them.
    ///
    /// # Panics
    /// If a source that was added can't be in a header.
    pub fn apply<S: Clone + Send + Sync + 'static>(self, router: Router<S>) -> Router<S> {
        let set = |name: HeaderName, value: &str| {
            let value = HeaderValue::from_str(value).expect("sources are plain text");
            SetResponseHeaderLayer::if_not_present(name, value)
        };
        let router = router
            .layer(set(header::CONTENT_SECURITY_POLICY, &self.policy()))
            .layer(set(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
            .layer(set(header::X_FRAME_OPTIONS, "DENY"))
            .layer(set(
                header::REFERRER_POLICY,
                "strict-origin-when-cross-origin",
            ));
        if self.hsts {
            router.layer(set(header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"))
        } else {
            router
        }
    }
}
