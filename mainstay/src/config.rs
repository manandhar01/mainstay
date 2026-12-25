//! Reading settings from the environment. An error names the setting and never shows its
//! value: it goes to the log, and a key pasted into the wrong line must not.

use serde::de::DeserializeOwned;

use crate::secret::Secret;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("{0} is required")]
    Missing(String),
    #[error("{0} can't be read: its value has the wrong form (not shown here)")]
    WrongForm(String),
    /// Several are wrong in the same way, so which one can't be told.
    #[error("a setting can't be read: its value has the wrong form (not shown here)")]
    SomeWrongForm,
    #[error("{name} must be at least {min} characters")]
    TooShort { name: &'static str, min: usize },
}

/// Reads settings into the app's own struct; `DATABASE_URL` fills `database_url`. Pass
/// `std::env::vars()`.
pub fn from_vars<T: DeserializeOwned>(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Result<T, ConfigError> {
    let vars: Vec<_> = vars.into_iter().collect();
    let error = match envy::from_iter::<_, T>(vars.iter().cloned()) {
        Ok(settings) => return Ok(settings),
        Err(envy::Error::MissingValue(name)) => {
            return Err(ConfigError::Missing(name.to_uppercase()));
        }
        // Its text quotes the value.
        Err(e) => e,
    };
    // The one to blame is the one without which this error goes away or changes.
    let wrong = vars.iter().find(|(name, _)| {
        let others = vars.iter().filter(|(n, _)| n != name).cloned();
        envy::from_iter::<_, T>(others).err().as_ref() != Some(&error)
    });
    Err(match wrong {
        Some((name, _)) => ConfigError::WrongForm(name.to_uppercase()),
        None => ConfigError::SomeWrongForm,
    })
}

/// Refuses a secret short enough to guess.
pub fn min_length(name: &'static str, secret: &Secret, min: usize) -> Result<(), ConfigError> {
    if secret.expose().chars().count() < min {
        return Err(ConfigError::TooShort { name, min });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Settings {
        database_url: Secret,
        #[serde(default)]
        port: u16,
        #[serde(default)]
        size: u32,
    }

    fn read(vars: &[(&str, &str)]) -> Result<Settings, ConfigError> {
        from_vars(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())))
    }

    #[test]
    fn reads_settings() {
        let s = read(&[("DATABASE_URL", "x"), ("PORT", "80"), ("OTHER", "?")]).unwrap();
        assert_eq!((s.database_url.expose(), s.port), ("x", 80));
    }

    #[test]
    fn a_missing_one_is_named() {
        let e = read(&[("PORT", "80")]).unwrap_err();
        assert_eq!(e.to_string(), "DATABASE_URL is required");
    }

    #[test]
    fn a_wrong_one_is_named_without_its_value() {
        let e = read(&[("DATABASE_URL", "x"), ("PORT", "hunter2")]).unwrap_err();
        assert!(e.to_string().starts_with("PORT can't be read"), "{e}");
        assert!(!format!("{e} {e:?}").contains("hunter2"));
    }

    #[test]
    fn two_wrong_ones_show_no_value() {
        let vars = [
            ("DATABASE_URL", "x"),
            ("PORT", "hunter2"),
            ("SIZE", "hunter3"),
        ];
        let e = read(&vars).unwrap_err();
        assert!(
            e.to_string().contains("PORT") || e.to_string().contains("SIZE"),
            "{e}"
        );
        assert!(!format!("{e} {e:?}").contains("hunter"));
    }

    #[test]
    fn a_short_secret_is_refused() {
        let e = min_length("JWT_SECRET", &Secret::new("hunter2"), 32).unwrap_err();
        assert_eq!(e.to_string(), "JWT_SECRET must be at least 32 characters");
        assert!(min_length("JWT_SECRET", &Secret::new("x".repeat(32)), 32).is_ok());
    }
}
