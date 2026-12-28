//! Takes out of an event what could tell of a person.

use sentry::protocol::{Context, Event, Map, Request, Value};

const SCRUBBED: &str = "[scrubbed]";

/// Who someone is, how to reach them, what they typed, and secrets. Each matches anywhere in
/// a field's name.
const COMMON: [&str; 15] = [
    "email",
    "name",
    "phone",
    "mobile",
    "code",
    "otp",
    "password",
    "token",
    "secret",
    "cookie",
    "session",
    "authorization",
    "address",
    "body",
    "keyword",
];

/// These would match in too many: they count only as the whole name.
const COMMON_WHOLE: [&str; 2] = ["to", "ip"];

/// An app's name of up to this many letters matches only as a word of its own.
const SHORT: usize = 3;

/// Whose values never leave.
pub(super) struct Private {
    anywhere: Vec<String>,
    words: Vec<String>,
}

impl Private {
    /// The common ones and the app's.
    pub(super) fn new(names: &[&str]) -> Self {
        let own = names.iter().map(|name| name.trim().to_lowercase());
        let own = own.filter(|name| !name.is_empty());
        let (words, long) = own.partition(|name: &String| name.chars().count() <= SHORT);
        let mut anywhere: Vec<String> = long;
        anywhere.extend(COMMON.map(String::from));
        Self { anywhere, words }
    }

    fn is(&self, field: &str) -> bool {
        let lower = field.to_lowercase();
        // A field of a span comes as `span:field`.
        let last = lower.rsplit([':', '.']).next().unwrap_or_default();
        COMMON_WHOLE.contains(&last)
            || self.anywhere.iter().any(|name| lower.contains(name))
            || self.words.iter().any(|name| has_word(field, name))
    }

    /// Strips an event down to what helps to fix the bug.
    pub(super) fn scrub(&self, mut event: Event<'static>) -> Event<'static> {
        event.user = None;
        if let Some(request) = event.request.as_mut() {
            scrub_request(request);
        }
        let texts = [
            &mut event.message,
            &mut event.transaction,
            &mut event.culprit,
        ];
        for text in texts.into_iter().flatten() {
            *text = scrub_text(text);
        }
        let of_group = event.fingerprint.iter();
        event.fingerprint = of_group.map(|text| scrub_text(text).into()).collect();
        if let Some(entry) = event.logentry.as_mut() {
            entry.message = scrub_text(&entry.message);
            entry.params.iter_mut().for_each(|v| self.scrub_value(v));
        }
        for exception in event.exception.iter_mut() {
            // Taken from the error's `Debug`, which can begin with its text.
            exception.ty = scrub_text(&exception.ty);
            exception.value = exception.value.as_deref().map(scrub_text);
        }
        for (field, value) in event.tags.iter_mut() {
            *value = if self.is(field) {
                SCRUBBED.into()
            } else {
                scrub_text(value)
            };
        }
        self.scrub_map(&mut event.extra);
        for (name, context) in event.contexts.iter_mut() {
            match context {
                // The two that every line of the log has are named by Sentry, not by the app.
                Context::Other(map) if self.is(name) && !name.starts_with("Rust Tracing ") => {
                    map.values_mut().for_each(|value| *value = SCRUBBED.into());
                }
                Context::Other(map) => self.scrub_map(map),
                Context::Trace(trace) => self.scrub_map(&mut trace.data),
                Context::Response(response) => {
                    response.cookies = None;
                    response.headers.clear();
                    response.data = None;
                }
                _ => {}
            }
        }
        for crumb in event.breadcrumbs.iter_mut() {
            crumb.message = crumb.message.as_deref().map(scrub_text);
            self.scrub_map(&mut crumb.data);
        }
        event
    }

    fn scrub_map(&self, map: &mut Map<String, Value>) {
        for (field, value) in map.iter_mut() {
            self.scrub_field(field, value);
        }
    }

    fn scrub_field(&self, field: &str, value: &mut Value) {
        if self.is(field) {
            *value = SCRUBBED.into();
        } else {
            self.scrub_value(value);
        }
    }

    fn scrub_value(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = scrub_text(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.scrub_value(item)),
            Value::Object(map) => {
                for (field, value) in map.iter_mut() {
                    self.scrub_field(field, value);
                }
            }
            _ => {}
        }
    }
}

fn scrub_request(request: &mut Request) {
    request.cookies = None;
    request.data = None;
    request.query_string = None;
    request.headers.clear();
    request.env.clear();
    if let Some(url) = request.url.as_mut() {
        url.set_query(None);
        url.set_fragment(None);
        let path: Vec<_> = url.path().split('/').map(scrub_text).collect();
        url.set_path(&path.join("/"));
    }
}

/// Whether `name`, in lowercase, stands in `field` with no letter around it, or with a change
/// of case there, as in `userPan`.
fn has_word(field: &str, name: &str) -> bool {
    let field: Vec<char> = field.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let same = |(a, b): (&char, &char)| a.to_lowercase().eq(b.to_lowercase());
    let apart = |a: char, b: char| {
        !a.is_alphabetic() || !b.is_alphabetic() || (a.is_lowercase() && b.is_uppercase())
    };
    let mut places = field.windows(name.len()).enumerate();
    places.any(|(start, part)| {
        let end = start + part.len();
        part.iter().zip(&name).all(same)
            && (start == 0 || apart(field[start - 1], field[start]))
            && (end == field.len() || apart(field[end - 1], field[end]))
    })
}

/// Replaces what looks like an email address with `[email]`.
fn scrub_text(text: &str) -> String {
    let ends = |c: char| c.is_whitespace() || "()<>\"',=".contains(c);
    let part = |part: &str| {
        let word = part.trim_end_matches(ends);
        if is_email(word) {
            format!("[email]{}", &part[word.len()..])
        } else {
            part.to_owned()
        }
    };
    text.split_inclusive(ends).map(part).collect()
}

/// Also as it stands in an address, where `@` is `%40`.
fn is_email(word: &str) -> bool {
    ["@", "%40"].iter().any(|at| {
        let mut places = word.match_indices(at);
        places.any(|(place, _)| place > 0 && word[place..].contains('.'))
    })
}

#[cfg(test)]
mod tests {
    use sentry::protocol::{Breadcrumb, Exception, LogEntry, Request, ResponseContext, User};
    use serde_json::json;

    use super::*;

    fn private(names: &[&str], field: &str) -> bool {
        Private::new(names).is(field)
    }

    #[test]
    fn emails_are_replaced_in_text() {
        for (text, scrubbed) in [
            (
                "Key (email)=(me@example.com) already exists",
                "Key (email)=([email]) already exists",
            ),
            ("send to me@example.com, now", "send to [email], now"),
            ("Me <me@example.com>", "Me <[email]>"),
            (r#"{"a":"me@example.com"}"#, r#"{"a":"[email]"}"#),
            ("@me@example.com", "[email]"),
            ("me%40example.com", "[email]"),
            ("no @handle or a@b here", "no @handle or a@b here"),
            ("50% of @ 1.5", "50% of @ 1.5"),
        ] {
            assert_eq!(scrub_text(text), scrubbed);
        }
    }

    #[test]
    fn common_fields_are_private() {
        for field in COMMON.into_iter().chain([
            "to",
            "ip",
            "To",
            "handler:to",
            "user.ip",
            "user_email",
            "full_name",
            "userName",
            "MOBILE",
            "session_id",
            "ip_address",
        ]) {
            assert!(private(&[], field), "{field}");
        }
        for field in [
            "error",
            "path",
            "status",
            "kind",
            "job",
            "description_id",
            "total",
            "tomorrow",
            "ship",
            "date",
            "",
        ] {
            assert!(!private(&[], field), "{field}");
        }
    }

    #[test]
    fn an_apps_names_are_added_and_remove_nothing() {
        let names = ["Salary", "bank_id", "e", ""];
        for field in ["salary", "netSalary", "NET_SALARY", "my_bank_id"] {
            assert!(private(&names, field), "{field}");
            assert!(!private(&[], field), "{field}");
        }
        for field in COMMON.into_iter().chain(["to", "ip"]) {
            assert!(private(&names, field), "{field}");
        }
        assert!(!private(&names, "bank"));
    }

    #[test]
    fn an_empty_name_matches_nothing() {
        for names in [&[""][..], &["  ", "\t\n"]] {
            for field in ["error", "a b", "", " "] {
                assert!(!private(names, field), "{field:?}");
            }
        }
        assert!(private(&[" salary "], "salary"));
    }

    #[test]
    fn a_short_name_matches_whole_words() {
        for field in [
            "pan",
            "PAN",
            "pan_number",
            "old_pan",
            "old-pan",
            "panNumber",
            "userPan",
            "userPAN",
            "pan2",
            "company.pan",
        ] {
            assert!(private(&["Pan"], field), "{field}");
        }
        for field in ["company", "panel", "expand", "Japan", "spanId"] {
            assert!(!private(&["pan"], field), "{field}");
        }
        // Alone these two match only as whole names; an app can ask for more.
        assert!(!private(&[], "client_ip"));
        assert!(private(&["ip"], "client_ip"));
        assert!(!private(&["ip"], "description"));
        // As few letters, but more bytes.
        assert!(private(&["नाम"], "नाम"));
    }

    #[test]
    fn events_lose_personal_data() {
        let other = |value| match value {
            Value::Object(map) => map.into_iter().collect::<Map<_, _>>(),
            _ => unreachable!(),
        };
        let contexts = [
            ("job", json!({"salary": 1200, "kind": "monthly"})),
            ("Address", json!({"street": "marker"})),
            ("Rust Tracing Fields", json!({"to": "marker", "id": 7})),
        ];
        let event = Event {
            user: Some(User {
                username: Some("marker".into()),
                ..Default::default()
            }),
            request: Some(Request {
                url: "https://app.example/invites/me@example.com/me%40example.com?q=marker#marker"
                    .parse()
                    .ok(),
                method: Some("GET".into()),
                cookies: Some("marker".into()),
                query_string: Some("q=marker".into()),
                data: Some("marker".into()),
                headers: [("X-Any".to_owned(), "marker".to_owned())].into(),
                env: [("ANY".to_owned(), "marker".to_owned())].into(),
            }),
            message: Some("failed for me@example.com".into()),
            logentry: Some(LogEntry {
                message: "failed for me@example.com".into(),
                params: vec![json!("me@example.com"), json!({"phone": "marker"})],
            }),
            transaction: Some("me@example.com".into()),
            culprit: Some("me@example.com".into()),
            fingerprint: vec!["me@example.com".into(), "bills".into()].into(),
            exception: vec![Exception {
                // What stands first in the `Debug` of an error that is only a text.
                ty: "\"me@example.com".into(),
                value: Some("duplicate key (email)=(me@example.com)".into()),
                ..Default::default()
            }]
            .into(),
            tags: [
                ("salary".to_owned(), "marker".to_owned()),
                ("about".to_owned(), "me@example.com".to_owned()),
                ("job".to_owned(), "bills".to_owned()),
            ]
            .into(),
            extra: other(json!({
                "to": "marker",
                "error": "mail for me@example.com bounced",
                "nested": {"salary": 1200, "kind": "x", "list": [{"Phone": "marker"}, "me@example.com"]},
            })),
            contexts: contexts
                .into_iter()
                .map(|(name, value)| (name.to_owned(), Context::Other(other(value))))
                .chain([(
                    "response".to_owned(),
                    ResponseContext {
                        cookies: Some("marker".into()),
                        headers: [("X-Any".to_owned(), "marker".to_owned())].into(),
                        data: Some(json!("marker")),
                        status_code: Some(500),
                        ..Default::default()
                    }
                    .into(),
                )])
                .collect(),
            breadcrumbs: vec![Breadcrumb {
                message: Some("no answer for me@example.com".into()),
                data: other(json!({"net_salary": 1200, "deep": {"otp": "marker"}, "try": 2})),
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        let e = Private::new(&["salary"]).scrub(event);

        let all = serde_json::to_string(&e).unwrap();
        for private in ["marker", "me@", "me%40", "1200"] {
            assert!(!all.contains(private), "{private}: {all}");
        }
        // What helps to find the bug stays.
        assert!(e.user.is_none());
        let request = e.request.unwrap();
        assert_eq!(request.method.as_deref(), Some("GET"));
        assert_eq!(
            request.url.unwrap().as_str(),
            "https://app.example/invites/[email]/[email]"
        );
        assert_eq!(e.message.as_deref(), Some("failed for [email]"));
        assert_eq!(
            e.exception[0].value.as_deref(),
            Some("duplicate key (email)=([email])")
        );
        assert_eq!(e.fingerprint[1], "bills");
        assert_eq!(e.tags["salary"], SCRUBBED);
        assert_eq!(e.tags["job"], "bills");
        assert_eq!(e.extra["error"], json!("mail for [email] bounced"));
        assert_eq!(
            e.extra["nested"],
            json!({"salary": SCRUBBED, "kind": "x", "list": [{"Phone": SCRUBBED}, "[email]"]})
        );
        let context = |name: &str| serde_json::to_value(&e.contexts[name]).unwrap();
        assert_eq!(context("job")["kind"], json!("monthly"));
        assert_eq!(context("Rust Tracing Fields")["id"], json!(7));
        assert_eq!(context("response")["status_code"], json!(500));
        assert_eq!(e.breadcrumbs[0].data["try"], json!(2));
    }
}
