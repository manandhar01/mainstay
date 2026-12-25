//! Fields where "left out" and `null` mean different things on an update.

use serde::{Deserialize, Deserializer};

/// Use with `#[serde(default, deserialize_with = "present")]` on an `Option<Option<T>>`:
/// left out is `None` (keep it), `null` is `Some(None)` (clear it), a value is
/// `Some(Some(v))`.
pub fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Change {
        #[serde(default, deserialize_with = "present")]
        a: Option<Option<i32>>,
    }

    #[test]
    fn left_out_null_and_value_differ() {
        let read = |s: &str| serde_json::from_str::<Change>(s).unwrap().a;
        assert_eq!(read("{}"), None);
        assert_eq!(read(r#"{"a":null}"#), Some(None));
        assert_eq!(read(r#"{"a":1}"#), Some(Some(1)));
    }
}
