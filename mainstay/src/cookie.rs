//! The session cookie: made and read the same way everywhere, always `HttpOnly`.

use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, header};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
}

/// A cookie's name and rules. `secure` has no default on purpose: only local development
/// over plain HTTP should turn it off.
#[derive(Debug, Clone, Copy)]
pub struct Cookie {
    pub name: &'static str,
    pub path: &'static str,
    pub same_site: SameSite,
    pub secure: bool,
}

/// The value holds a character a cookie can't.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a cookie can't hold this value")]
pub struct InvalidCookie;

impl Cookie {
    /// Its value in a request, unless it is missing or empty.
    pub fn read(&self, headers: &HeaderMap) -> Option<String> {
        // As bytes: browsers send every cookie of the host in one header, and another
        // app's may not be plain text.
        headers
            .get_all(header::COOKIE)
            .iter()
            .flat_map(|v| v.as_bytes().split(|b| *b == b';'))
            .filter_map(|pair| {
                let pair = pair.trim_ascii();
                pair.strip_prefix(self.name.as_bytes())?.strip_prefix(b"=")
            })
            .next()
            .and_then(|value| str::from_utf8(value).ok())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    /// The `Set-Cookie` value.
    pub fn set(&self, value: &str, max_age: Duration) -> Result<HeaderValue, InvalidCookie> {
        let allowed = |c: char| c.is_ascii_graphic() && !matches!(c, ';' | ',' | '"' | '\\');
        if !value.chars().all(allowed) {
            return Err(InvalidCookie);
        }
        let same_site = match self.same_site {
            SameSite::Strict => "Strict",
            SameSite::Lax => "Lax",
        };
        let secure = if self.secure { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{}={value}; Path={}; HttpOnly; SameSite={same_site}; Max-Age={}{secure}",
            self.name,
            self.path,
            max_age.as_secs(),
        ))
        .map_err(|_| InvalidCookie)
    }

    /// The `Set-Cookie` value that removes it.
    ///
    /// # Panics
    /// If the cookie's own name or path can't be in a header.
    pub fn clear(&self) -> HeaderValue {
        self.set("", Duration::ZERO)
            .expect("the cookie's name and path are plain text")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOKIE: Cookie = Cookie {
        name: "s",
        path: "/api",
        same_site: SameSite::Strict,
        secure: true,
    };

    #[test]
    fn set_has_every_attribute() {
        let v = COOKIE.set("tok", Duration::from_secs(60)).unwrap();
        assert_eq!(
            v,
            "s=tok; Path=/api; HttpOnly; SameSite=Strict; Max-Age=60; Secure"
        );
        let lax = Cookie {
            same_site: SameSite::Lax,
            secure: false,
            ..COOKIE
        };
        let v = lax.set("tok", Duration::from_secs(60)).unwrap();
        assert_eq!(v, "s=tok; Path=/api; HttpOnly; SameSite=Lax; Max-Age=60");
    }

    #[test]
    fn clear_ends_it() {
        let v = COOKIE.clear();
        assert_eq!(
            v,
            "s=; Path=/api; HttpOnly; SameSite=Strict; Max-Age=0; Secure"
        );
    }

    #[test]
    fn a_value_cant_add_attributes() {
        for bad in ["a;b", "a\r\nb", "a b", "a,b", "a\"b", "a\\b", "न"] {
            assert!(
                COOKIE.set(bad, Duration::from_secs(1)).is_err(),
                "{bad:?} accepted"
            );
        }
    }

    #[test]
    fn reads_its_own_among_others() {
        let mut headers = HeaderMap::new();
        assert_eq!(COOKIE.read(&headers), None);
        headers.append(header::COOKIE, HeaderValue::from_static("a=1; ss=no"));
        headers.append(header::COOKIE, HeaderValue::from_static("s=abc=; b=2"));
        assert_eq!(COOKIE.read(&headers).as_deref(), Some("abc="));
        // Another app on the same host may have set one that isn't plain text.
        headers.clear();
        let mixed = HeaderValue::from_bytes("x=न; s=tok".as_bytes()).unwrap();
        headers.append(header::COOKIE, mixed);
        assert_eq!(COOKIE.read(&headers).as_deref(), Some("tok"));
        headers.clear();
        headers.append(header::COOKIE, HeaderValue::from_static("s="));
        assert_eq!(COOKIE.read(&headers), None);
    }
}
