use std::{error::Error, fmt, io};

use lettre::transport::smtp;

use super::Names;

/// What went wrong while a server was talked to.
#[derive(Debug)]
pub(super) enum Problem {
    /// Not in time.
    NoAnswer,
    NoEncryption,
    NoSignIn,
    /// It has no way to take an address, or a text, that isn't ASCII.
    Address,
    Content,
    /// A good answer, but not to what was said.
    OutOfStep(u16),
    Smtp(smtp::Error),
}

impl From<smtp::Error> for Problem {
    fn from(error: smtp::Error) -> Self {
        Self::Smtp(error)
    }
}

/// How far it came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum At {
    /// The email couldn't be made, or not in a way this server can take. Says nothing about
    /// whether the server works.
    Message,
    /// The server wasn't reached, or didn't let us in.
    SignIn,
    /// The server let us in, and then didn't take the email.
    Email,
}

/// Why one mail server didn't take an email, or didn't let us in.
///
/// `Display` and `Debug` are safe for a log: they hold the numbers of the server's answer
/// and words from here.
#[derive(Clone)]
pub struct Failed {
    at: At,
    safe: String,
    own_words: String,
}

impl Failed {
    pub fn at(&self) -> At {
        self.at
    }

    /// The whole error with what the server said, which can quote the receiver, the email or
    /// the password: not for a log.
    pub fn own_words(&self) -> &str {
        &self.own_words
    }

    pub(super) fn safe(&self) -> &str {
        &self.safe
    }

    pub(super) fn making(error: &anyhow::Error) -> Self {
        Self {
            at: At::Message,
            safe: "the email can't be made".into(),
            own_words: format!("{error:#}"),
        }
    }

    pub(super) fn signing_in(problem: &Problem, names: &Names) -> Self {
        Self::new(At::SignIn, problem, names.encryption, |e| {
            unreachable(e, names)
        })
    }

    pub(super) fn sending(problem: &Problem) -> Self {
        // Before the server was asked.
        let at = match problem {
            Problem::Address | Problem::Content => At::Message,
            _ => At::Email,
        };
        Self::new(at, problem, "", |_| "the mail server went away".into())
    }

    fn new(
        at: At,
        problem: &Problem,
        encryption: &str,
        other: impl Fn(&smtp::Error) -> String,
    ) -> Self {
        let ours = |safe: &str| Self {
            at,
            safe: safe.into(),
            own_words: safe.into(),
        };
        let error = match problem {
            Problem::NoAnswer => return ours("no answer from the mail server"),
            Problem::NoEncryption => {
                return ours(&format!(
                    "the mail server doesn't offer the encryption in {encryption}"
                ));
            }
            Problem::NoSignIn => {
                return ours("the mail server offers no way to sign in that we know");
            }
            Problem::Address => {
                return ours("the mail server takes only addresses in plain letters (ASCII)");
            }
            Problem::Content => {
                return ours(
                    "the mail server takes only emails in plain letters (ASCII), and this one \
                     isn't encoded so",
                );
            }
            Problem::OutOfStep(code) => {
                return ours(&format!(
                    "the mail server answered {code}, which doesn't fit what it was told"
                ));
            }
            Problem::Smtp(error) => error,
        };
        let safe = if let Some(code) = error.status() {
            // The cause of such an error is what the server said.
            let said = error.source().map(ToString::to_string).unwrap_or_default();
            answer(at, code.into(), &said)
        } else if error.is_response() {
            "the mail server went away, or gave an answer that can't be read".into()
        } else {
            other(error)
        };
        Self {
            at,
            safe,
            own_words: error.to_string(),
        }
    }
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.safe)
    }
}

impl fmt::Debug for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = f.debug_struct("Failed");
        shown.field("at", &self.at).field("safe", &self.safe);
        shown.finish_non_exhaustive()
    }
}

impl Error for Failed {}

fn unreachable(error: &smtp::Error, names: &Names) -> String {
    let mut cause = error.source();
    while let Some(e) = cause.filter(|e| !e.is::<io::Error>()) {
        cause = e.source();
    }
    let cause = cause.and_then(|e| e.downcast_ref::<io::Error>());
    let tls = cause.and_then(|e| e.get_ref()?.downcast_ref());
    if let Some(rustls::Error::InvalidCertificate(_)) = tls {
        return format!(
            "the certificate of the mail server isn't valid for {}",
            names.host
        );
    }
    match cause {
        // The standard library has no kind for it, only this text.
        Some(e) if e.to_string().starts_with("failed to lookup address") => format!(
            "the mail server can't be reached: the name in {} can't be looked up",
            names.host
        ),
        Some(e) => format!("the mail server can't be reached: {}", e.kind()),
        None => "the mail server can't be reached: tls, or no such address".into(),
    }
}

/// The server's answer by its numbers, with what they mean if that is known.
fn answer(at: At, code: u16, said: &str) -> String {
    let enhanced = enhanced(code, said);
    let mut text = format!("the mail server answered {code}");
    if let Some(enhanced) = enhanced {
        text += &format!(" {enhanced}");
    }
    if let Some(meaning) = meaning(at, code, enhanced) {
        text += &format!(" ({meaning})");
    }
    text
}

/// The enhanced status code (RFC 3463) that an answer begins with. It is shown, so only what
/// can be nothing else counts: three short numbers, the first the same as the answer's.
fn enhanced(code: u16, said: &str) -> Option<&str> {
    let word = said.split_whitespace().next()?;
    let parts: Vec<_> = word.split('.').collect();
    let [class @ ("4" | "5"), subject, detail] = parts[..] else {
        return None;
    };
    let is_number =
        |part: &str| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    let fits = class == (code / 100).to_string() && is_number(subject) && is_number(detail);
    fits.then_some(word)
}

/// The enhanced code says more than the number, so it goes first. A server may use a code
/// for more than one cause; the numbers are always shown beside this.
fn meaning(at: At, code: u16, enhanced: Option<&str>) -> Option<&'static str> {
    let is_temporary = code / 100 == 4;
    let detail = enhanced.and_then(|code| code.split_once('.')).map(|c| c.1);
    let found = match (at, detail, code) {
        // Temporary: many servers use a code such as 4.7.1 for "try again later".
        (At::SignIn, ..) if is_temporary => "it can't sign us in just now",
        (At::Email, Some("2.2"), _) => "the mailbox is full",
        (At::Email, ..) if is_temporary => "not now",
        (At::SignIn, Some("7.8"), _) | (At::SignIn, None, 535) => "wrong user name or password",
        (At::SignIn, Some("7.13"), _) => "the account is disabled",
        (At::SignIn, Some("7.1"), _) | (At::SignIn, None, 525) => {
            "the account or this server's IP address isn't allowed to sign in"
        }
        (At::SignIn, Some("7.9" | "7.11"), _) | (At::SignIn, None, 534 | 538) => {
            "this way of signing in isn't accepted"
        }
        (At::Email, Some("1.1"), _) => "no such address",
        (At::Email, Some("2.1"), _) => "the mailbox is disabled",
        (At::Email, Some("7.1"), _) => "sending it isn't allowed",
        _ => return None,
    };
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_enhanced_code_is_the_first_word_and_nothing_else() {
        for (code, said, found) in [
            (535, "5.7.8 no", Some("5.7.8")),
            (535, "5.7.8", Some("5.7.8")),
            (451, "4.123.456 later", Some("4.123.456")),
            (535, "", None),
            (535, "no 5.7.1", None),
            (535, "5.7.1foo no", None),
            (535, "5.7.1: no", None),
            (535, "5.7 no", None),
            (535, "5.7.1.2 no", None),
            (535, "5.7.1234 no", None),
            (535, "5..1 no", None),
            (535, "5.7.١ no", None),
            (535, "+5.7.1 no", None),
            // Of another kind than the number before it.
            (535, "4.7.1 no", None),
            (250, "2.7.1 yes", None),
        ] {
            assert_eq!(enhanced(code, said), found, "{code} {said}");
        }
    }

    #[test]
    fn common_codes_have_a_meaning_for_the_step() {
        let wrong = "wrong user name or password";
        let not_allowed = "the account or this server's IP address isn't allowed to sign in";
        let not_this_way = "this way of signing in isn't accepted";
        let not_now = "it can't sign us in just now";
        for (at, code, said, means) in [
            (At::SignIn, 535, "5.7.8 marker", Some(wrong)),
            (At::SignIn, 535, "marker", Some(wrong)),
            // For now only, whatever the detail says.
            (At::SignIn, 454, "4.7.8 marker", Some(not_now)),
            (At::SignIn, 454, "4.7.1 marker", Some(not_now)),
            (
                At::SignIn,
                525,
                "5.7.13 marker",
                Some("the account is disabled"),
            ),
            (At::SignIn, 525, "5.7.1 marker", Some(not_allowed)),
            (At::SignIn, 535, "5.7.1 marker", Some(not_allowed)),
            (At::SignIn, 525, "marker", Some(not_allowed)),
            (At::SignIn, 534, "5.7.9 marker", Some(not_this_way)),
            (At::SignIn, 538, "5.7.11 marker", Some(not_this_way)),
            (At::SignIn, 534, "marker", Some(not_this_way)),
            (At::SignIn, 538, "marker", Some(not_this_way)),
            (At::SignIn, 454, "4.7.0 marker", Some(not_now)),
            (At::SignIn, 421, "marker", Some(not_now)),
            (At::SignIn, 535, "5.7.0 marker", None),
            (At::SignIn, 502, "5.7.0 marker", None),
            (At::SignIn, 554, "marker", None),
            (At::Email, 550, "5.1.1 marker", Some("no such address")),
            (
                At::Email,
                550,
                "5.2.1 marker",
                Some("the mailbox is disabled"),
            ),
            (At::Email, 452, "4.2.2 marker", Some("the mailbox is full")),
            (
                At::Email,
                550,
                "5.7.1 marker",
                Some("sending it isn't allowed"),
            ),
            (At::Email, 451, "4.3.0 marker", Some("not now")),
            (At::Email, 451, "4.7.1 marker", Some("not now")),
            (At::Email, 450, "4.1.1 marker", Some("not now")),
            (At::Email, 450, "4.2.1 marker", Some("not now")),
            (At::Email, 451, "marker", Some("not now")),
            (At::Email, 550, "marker", None),
            (At::Email, 535, "5.7.8 marker", None),
        ] {
            let text = answer(at, code, said);
            let end = means.map(|means| format!(" ({means})")).unwrap_or_default();
            assert!(text.ends_with(&end), "{code} {said}: {text}");
            assert_eq!(text.contains('('), means.is_some(), "{code} {said}: {text}");
            assert!(!text.contains("marker"), "{text}");
        }
        assert_eq!(
            answer(At::SignIn, 535, "5.7.8 marker"),
            "the mail server answered 535 5.7.8 (wrong user name or password)"
        );
        assert_eq!(
            answer(At::Email, 554, "marker"),
            "the mail server answered 554"
        );
    }
}
