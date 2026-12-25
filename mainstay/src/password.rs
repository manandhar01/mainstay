//! Password hashing with Argon2id, a few at a time.

use std::sync::{Arc, LazyLock};

use argon2::{
    Argon2, Params,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use tokio::sync::Semaphore;

/// Each hash takes about 19 MiB and a processor core: a burst waits its turn instead of
/// taking all of both.
const AT_ONCE: usize = 4;

static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(AT_ONCE)));

const STAND_IN: &str = "stand-in for an account that doesn't exist";

static STAND_IN_HASH: LazyLock<Option<String>> = LazyLock::new(|| argon2id(STAND_IN).ok());

/// What bcrypt reads of a password; it ignores the rest.
#[cfg(feature = "bcrypt")]
const BCRYPT_READS: usize = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Wrong,
    Right,
    /// Right, but stored in an old form. [`hash`] the password and save it, unless it was
    /// changed meanwhile: `UPDATE … SET password = $new WHERE id = $id AND password = $old`.
    RightRehash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    #[error("the stored password hash can't be read")]
    Unreadable,
    #[error("hashing a password failed")]
    Failed,
}

/// The password as an Argon2id hash, for storing.
pub async fn hash(password: &str) -> Result<String, PasswordError> {
    let password = password.to_string();
    run(&SLOTS, move || argon2id(&password)).await?
}

/// Checks a password. For an account that doesn't exist pass `None`: it does the same
/// work and answers [`Verdict::Wrong`], so the time taken doesn't tell which emails have
/// an account.
pub async fn verify(password: &str, stored: Option<&str>) -> Result<Verdict, PasswordError> {
    let password = password.to_string();
    let stored = stored.map(str::to_string);
    run(&SLOTS, move || match stored {
        Some(stored) => check(&password, &stored),
        None => {
            if let Some(stand_in) = &*STAND_IN_HASH {
                check(&password, stand_in)?;
            }
            Ok(Verdict::Wrong)
        }
    })
    .await?
}

/// Whether the password matches any of the hashes, such as those used before. One that
/// can't be read doesn't match.
pub async fn matches_any(password: &str, stored: &[String]) -> Result<bool, PasswordError> {
    let password = password.to_string();
    let stored = stored.to_vec();
    run(&SLOTS, move || {
        stored
            .iter()
            .any(|s| check(&password, s).is_ok_and(|v| v != Verdict::Wrong))
    })
    .await
}

/// Runs slow work in one of `slots`. The work itself holds the slot, so it stays taken
/// until the work ends, even if whoever asked has gone.
async fn run<T: Send + 'static>(
    slots: &Arc<Semaphore>,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, PasswordError> {
    let slot = slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| PasswordError::Failed)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work()
    })
    .await
    .map_err(|_| PasswordError::Failed)
}

fn argon2id(password: &str) -> Result<String, PasswordError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|_| PasswordError::Failed)
}

fn check(password: &str, stored: &str) -> Result<Verdict, PasswordError> {
    #[cfg(feature = "bcrypt")]
    if stored.starts_with("$2") {
        let right = ::bcrypt::verify(password, stored).map_err(|_| PasswordError::Unreadable)?;
        return Ok(match right {
            false => Verdict::Wrong,
            true if password.len() > BCRYPT_READS => Verdict::Right,
            true => Verdict::RightRehash,
        });
    }
    let stored = PasswordHash::new(stored).map_err(|_| PasswordError::Unreadable)?;
    let params = Params::try_from(&stored).map_err(|_| PasswordError::Unreadable)?;
    if Argon2::default()
        .verify_password(password.as_bytes(), &stored)
        .is_err()
    {
        return Ok(Verdict::Wrong);
    }
    let now = Params::default();
    let weaker = stored.algorithm.as_str() != "argon2id"
        || params.m_cost() < now.m_cost()
        || params.t_cost() < now.t_cost();
    Ok(if weaker {
        Verdict::RightRehash
    } else {
        Verdict::Right
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weak_hash(password: &str) -> String {
        use argon2::password_hash::PasswordHasher;
        let params = argon2::Params::new(8, 1, 1, None).unwrap();
        let hash = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password(password.as_bytes())
            .unwrap()
            .to_string();
        assert!(hash.starts_with("$argon2id$v=19$m=8,t=1,p=1$"));
        hash
    }

    #[tokio::test]
    async fn round_trip() {
        let h = hash("correct horse").await.unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert_eq!(
            verify("correct horse", Some(&h)).await.unwrap(),
            Verdict::Right
        );
        assert_eq!(verify("wrong", Some(&h)).await.unwrap(), Verdict::Wrong);
        assert_eq!(verify("anything", None).await.unwrap(), Verdict::Wrong);
    }

    #[tokio::test]
    async fn the_stand_in_password_opens_nothing() {
        assert_eq!(verify(STAND_IN, None).await.unwrap(), Verdict::Wrong);
    }

    #[tokio::test]
    async fn weaker_argon2_asks_for_rehash() {
        let h = weak_hash("secret");
        assert_eq!(
            verify("secret", Some(&h)).await.unwrap(),
            Verdict::RightRehash
        );
        assert_eq!(verify("wrong", Some(&h)).await.unwrap(), Verdict::Wrong);
    }

    #[tokio::test]
    async fn unreadable_hash_is_an_error_that_doesnt_show_it() {
        let e = verify("secret", Some("junk-value")).await.unwrap_err();
        assert!(matches!(e, PasswordError::Unreadable));
        assert!(!format!("{e} {e:?}").contains("junk"));
    }

    #[tokio::test]
    async fn matches_any_skips_unreadable() {
        let good = hash("secret").await.unwrap();
        let hashes = ["junk".to_string(), good];
        assert!(matches_any("secret", &hashes).await.unwrap());
        assert!(!matches_any("other", &hashes).await.unwrap());
        assert!(!matches_any("secret", &[]).await.unwrap());
    }

    #[cfg(feature = "bcrypt")]
    #[tokio::test]
    async fn bcrypt_is_read_and_asks_for_rehash() {
        let h = ::bcrypt::hash("secret", 4).unwrap();
        assert!(h.starts_with("$2b$"));
        assert_eq!(
            verify("secret", Some(&h)).await.unwrap(),
            Verdict::RightRehash
        );
        assert_eq!(verify("wrong", Some(&h)).await.unwrap(), Verdict::Wrong);
        let old_form = h.replacen("$2b$", "$2a$", 1);
        assert_eq!(
            verify("secret", Some(&old_form)).await.unwrap(),
            Verdict::RightRehash
        );
    }

    /// bcrypt never looked past byte 72, so what follows was never proven.
    #[cfg(feature = "bcrypt")]
    #[tokio::test]
    async fn long_bcrypt_password_isnt_upgraded() {
        let long = "x".repeat(80);
        let h = ::bcrypt::hash(&long, 4).unwrap();
        assert_eq!(verify(&long, Some(&h)).await.unwrap(), Verdict::Right);
        assert_eq!(
            verify(&long[..72], Some(&h)).await.unwrap(),
            Verdict::RightRehash
        );
    }

    #[cfg(not(feature = "bcrypt"))]
    #[tokio::test]
    async fn bcrypt_needs_its_feature() {
        let e = verify("x", Some("$2b$04$abcdefghijklmnopqrstuu")).await;
        assert!(matches!(e, Err(PasswordError::Unreadable)));
    }

    /// Else the time taken would tell which emails have an account.
    #[tokio::test]
    async fn no_account_takes_as_long_as_a_wrong_password() {
        let h = hash("secret").await.unwrap();
        let fastest = async |stored: Option<&str>| {
            let mut best = std::time::Duration::MAX;
            for _ in 0..5 {
                let started = std::time::Instant::now();
                verify("wrong", stored).await.unwrap();
                best = best.min(started.elapsed());
            }
            best
        };
        let (wrong, none) = (fastest(Some(&h)).await, fastest(None).await);
        assert!(none > wrong / 3, "{none:?} against {wrong:?}");
    }

    #[tokio::test]
    async fn only_four_run_at_once() {
        let short = std::time::Duration::from_millis(300);
        let h = hash("secret").await.unwrap();
        let hashes = [h.clone()];
        let four = SLOTS.clone().acquire_many_owned(4).await.unwrap();
        let (a, b, c) = tokio::join!(
            tokio::time::timeout(short, hash("x")),
            tokio::time::timeout(short, verify("x", Some(&h))),
            tokio::time::timeout(short, matches_any("x", &hashes)),
        );
        assert!(a.is_err() && b.is_err() && c.is_err(), "ran without a slot");
        drop(four);
        assert!(hash("x").await.is_ok());
    }

    /// A client that disconnects drops its request, but the hashing goes on: its slot
    /// must stay taken until it ends.
    #[tokio::test]
    async fn a_dropped_request_keeps_its_slot() {
        static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
        let (started, has_started) = tokio::sync::oneshot::channel();
        let (finish, wait) = std::sync::mpsc::channel::<()>();
        let request = tokio::spawn(run(&SLOTS, move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        }));
        has_started.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert_eq!(SLOTS.available_permits(), 0);
        finish.send(()).unwrap();
        run(&SLOTS, || ()).await.unwrap();
    }
}
