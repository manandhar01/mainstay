//! A fresh database for each test, copied from a template that is migrated once.

use std::{
    collections::HashMap,
    str::FromStr,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use sha2::{Digest, Sha256};
use sqlx::{
    AssertSqlSafe, Connection, Executor, PgConnection, PgPool,
    migrate::Migrator,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tokio::sync::{OnceCell, oneshot};

const DEFAULT_URL: &str = "postgres://localhost:5432/postgres";

/// The template of each app and set of migrations this process has prepared.
static TEMPLATES: LazyLock<Mutex<HashMap<String, Arc<OnceCell<String>>>>> =
    LazyLock::new(Mutex::default);

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A migrated database of its own for one test, dropped with this value. Keep it for the
/// whole test.
///
/// It is made on the server that `DATABASE_URL` (or `.env`) names, whose user must be
/// allowed to create databases and to connect to the one called `postgres`. Only databases named `<app>_t_…` and `<app>_tpl_…` are
/// ever dropped.
pub struct TestDb {
    name: String,
    pool: PgPool,
}

impl TestDb {
    /// # Panics
    /// If `app` isn't 1 to 20 lowercase letters and digits, or Postgres refuses.
    pub async fn new(app: &'static str, migrator: &'static Migrator) -> Self {
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        assert!(
            (1..=20).contains(&app.len()) && app.chars().all(plain),
            "the app name must be 1 to 20 lowercase letters and digits"
        );
        let prepared = TEMPLATES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(template_name(app, migrator))
            .or_default()
            .clone();
        let template = prepared.get_or_init(|| prepare(app, migrator)).await;

        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{app}_t_{}_{number}", std::process::id());
        let mut conn = connect().await;
        copy(&mut conn, &name, template).await;
        let _ = conn.close().await;
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect_lazy_with(options().database(&name));
        Self { name, pool }
    }

    pub fn pool(&self) -> PgPool {
        self.pool.clone()
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let name = std::mem::take(&mut self.name);
        // The test's own runtime may be ending: use another, on another thread.
        let _ = std::thread::spawn(move || {
            runtime().block_on(async {
                let mut conn = connect().await;
                drop_database(&mut conn, &name).await;
                let _ = conn.close().await;
            });
        })
        .join();
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// [`enter`], with its connection held until the process ends. That needs a thread: each
/// test has its own runtime, and a connection ends with the one it was made on.
async fn prepare(app: &'static str, migrator: &'static Migrator) -> String {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        runtime().block_on(async {
            let (_conn, template) = enter(app, migrator).await;
            let _ = tx.send(template);
            std::future::pending::<()>().await;
        });
    });
    rx.await.expect("prepare the template database")
}

/// Joins the suites running for this app, and returns the migrated template's name.
///
/// Every running suite holds a shared lock through the connection returned. Only one that
/// can have the lock to itself, so with no other running, drops what earlier runs left.
async fn enter(app: &str, migrator: &Migrator) -> (PgConnection, String) {
    let template = template_name(app, migrator);
    let (running, building) = (lock_key(app, "running"), lock_key(app, "building"));
    let mut conn = connect().await;
    let alone: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(running)
        .fetch_one(&mut conn)
        .await
        .expect("try the lock");
    if alone {
        clean_up(&mut conn, app, &template).await;
    }
    // Taken before the exclusive one is given up, so there is no gap between them.
    lock(&mut conn, "SELECT pg_advisory_lock_shared($1)", running).await;
    if alone {
        lock(&mut conn, "SELECT pg_advisory_unlock($1)", running).await;
    }
    lock(&mut conn, "SELECT pg_advisory_lock($1)", building).await;
    build(&mut conn, &template, migrator).await;
    lock(&mut conn, "SELECT pg_advisory_unlock($1)", building).await;
    (conn, template)
}

async fn clean_up(conn: &mut PgConnection, app: &str, keep: &str) {
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database \
         WHERE (starts_with(datname::text, $1) OR starts_with(datname::text, $2)) \
         AND datname <> $3",
    )
    .bind(format!("{app}_t_"))
    .bind(format!("{app}_tpl_"))
    .bind(keep)
    .fetch_all(&mut *conn)
    .await
    .expect("list old test databases");
    for name in left {
        drop_database(conn, &name).await;
    }
}

async fn build(conn: &mut PgConnection, template: &str, migrator: &Migrator) {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(template)
            .fetch_one(&mut *conn)
            .await
            .expect("look for the template");
    if exists {
        return;
    }
    // Under another name until it is done, so a crash can't leave a half-migrated one.
    let unfinished = format!("{template}_new");
    drop_database(conn, &unfinished).await;
    run(conn, format!(r#"CREATE DATABASE "{unfinished}""#)).await;
    let mut target = PgConnection::connect_with(&options().database(&unfinished))
        .await
        .expect("connect to the template");
    migrator
        .run(&mut target)
        .await
        .expect("migrate the template");
    target.close().await.expect("disconnect from the template");
    run(
        conn,
        format!(r#"ALTER DATABASE "{unfinished}" RENAME TO "{template}""#),
    )
    .await;
}

fn template_name(app: &str, migrator: &Migrator) -> String {
    let mut hash = Sha256::new();
    for m in migrator.iter() {
        hash.update(m.version.to_be_bytes());
        hash.update(&m.checksum);
    }
    format!("{app}_tpl_{}", hex::encode(&hash.finalize()[..8]))
}

fn lock_key(app: &str, what: &str) -> i64 {
    let hash = Sha256::digest(format!("mainstay-test {app} {what}"));
    i64::from_be_bytes(hash[..8].try_into().expect("8 bytes"))
}

fn options() -> PgConnectOptions {
    server(&dotenvy::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_URL.into()))
}

/// The server `url` names, always at its `postgres` database: advisory locks count per
/// database, so runs that name different ones must still meet on one.
fn server(url: &str) -> PgConnectOptions {
    // The error could quote the address, and a password with it.
    let options = PgConnectOptions::from_str(url)
        .unwrap_or_else(|_| panic!("DATABASE_URL isn't a Postgres address"));
    options.database("postgres")
}

async fn connect() -> PgConnection {
    PgConnection::connect_with(&options())
        .await
        .expect("connect to DATABASE_URL")
}

async fn lock(conn: &mut PgConnection, sql: &'static str, key: i64) {
    sqlx::query(sql)
        .bind(key)
        .execute(conn)
        .await
        .expect("use the lock");
}

/// A database is hundreds of small files, and much of a short test's time went into copying
/// them. Where the server can clone them, it does.
async fn copy(conn: &mut PgConnection, name: &str, template: &str) {
    /// Cleared once cloning fails, so the other tests don't each try.
    static CLONES: AtomicBool = AtomicBool::new(true);

    if CLONES.load(Ordering::Relaxed) {
        if copy_files(conn, "clone", name, template).await.is_ok() {
            return;
        }
        CLONES.store(false, Ordering::Relaxed);
    }
    run(
        conn,
        format!(r#"CREATE DATABASE "{name}" TEMPLATE "{template}""#),
    )
    .await;
}

/// Fails before Postgres 18, which has no such setting, and where the server's disk or
/// system can't do it. Nothing is left of the database then.
async fn copy_files(
    conn: &mut PgConnection,
    method: &str,
    name: &str,
    template: &str,
) -> sqlx::Result<()> {
    sqlx::query("SELECT set_config('file_copy_method', $1, false)")
        .bind(method)
        .execute(&mut *conn)
        .await?;
    let sql = format!(r#"CREATE DATABASE "{name}" TEMPLATE "{template}" STRATEGY FILE_COPY"#);
    conn.execute(AssertSqlSafe(sql)).await?;
    Ok(())
}

/// For names made here, which hold only letters, digits and `_`.
async fn run(conn: &mut PgConnection, sql: String) {
    conn.execute(AssertSqlSafe(sql.clone()))
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn drop_database(conn: &mut PgConnection, name: &str) {
    run(
        conn,
        format!(r#"DROP DATABASE IF EXISTS "{name}" WITH (FORCE)"#),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    static MIGRATOR: Migrator = sqlx::migrate!();

    async fn oid(conn: &mut PgConnection, name: &str) -> Option<i64> {
        sqlx::query_scalar("SELECT oid::int8 FROM pg_database WHERE datname = $1")
            .bind(name)
            .fetch_optional(conn)
            .await
            .unwrap()
    }

    async fn create(conn: &mut PgConnection, name: &str) {
        drop_database(conn, name).await;
        run(conn, format!(r#"CREATE DATABASE "{name}""#)).await;
    }

    /// An app name of this run's own, so copies of these tests can run at once.
    fn own(app: &str) -> String {
        format!("{app}{}", std::process::id())
    }

    #[tokio::test]
    async fn a_copy_is_made_with_and_without_cloning() {
        let app = own("mstcopy");
        let mut admin = connect().await;
        let (conn, template) = enter(&app, &MIGRATOR).await;
        let migrations = async |name: &str| -> i64 {
            let mut db = PgConnection::connect_with(&options().database(name))
                .await
                .unwrap();
            let count = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
                .fetch_one(&mut db)
                .await
                .unwrap();
            db.close().await.unwrap();
            count
        };
        let all = MIGRATOR.iter().count() as i64;

        // A server that doesn't know the method refuses, and leaves nothing in the way.
        let name = format!("{app}_t_0_0");
        let refused = copy_files(&mut admin, "no such method", &name, &template).await;
        assert!(refused.is_err());
        assert!(oid(&mut admin, &name).await.is_none());

        copy(&mut admin, &name, &template).await;
        assert_eq!(migrations(&name).await, all);
        drop_database(&mut admin, &name).await;

        // Every later server has the plain method, so this is the path that clones take.
        if copy_files(&mut admin, "copy", &name, &template)
            .await
            .is_ok()
        {
            assert_eq!(migrations(&name).await, all);
        }
        drop_database(&mut admin, &name).await;
        conn.close().await.unwrap();
        drop_database(&mut admin, &template).await;
    }

    /// Postgres keeps such locks per database: runs whose `DATABASE_URL` names different
    /// ones must still meet on one, or they would drop each other's databases.
    #[test]
    fn the_locks_are_always_in_one_database() {
        for url in [
            "postgres://x@localhost/app_dev",
            "postgres://x@localhost/other",
        ] {
            assert_eq!(server(url).get_database(), Some("postgres"));
        }
    }

    #[tokio::test]
    async fn template_is_kept() {
        let app = own("mstkept");
        let (conn, template) = enter(&app, &MIGRATOR).await;
        conn.close().await.unwrap();
        let mut admin = connect().await;
        let first = oid(&mut admin, &template).await;
        assert!(first.is_some());
        let (conn, again) = enter(&app, &MIGRATOR).await;
        assert_eq!(again, template);
        assert_eq!(oid(&mut admin, &template).await, first);
        conn.close().await.unwrap();
        drop_database(&mut admin, &template).await;
    }

    #[tokio::test]
    async fn clean_up_spares_a_running_suite() {
        let app = own("mstrun");
        let left = format!("{app}_t_1_1");
        let mut admin = connect().await;
        let (running, template) = enter(&app, &MIGRATOR).await;
        create(&mut admin, &left).await;
        let (second, _) = enter(&app, &MIGRATOR).await;
        assert!(oid(&mut admin, &left).await.is_some());

        running.close().await.unwrap();
        second.close().await.unwrap();
        let (alone, _) = enter(&app, &MIGRATOR).await;
        assert!(oid(&mut admin, &left).await.is_none());
        alone.close().await.unwrap();
        drop_database(&mut admin, &template).await;
    }

    #[tokio::test]
    async fn clean_up_matches_names_exactly() {
        let app = own("mstx");
        let mut admin = connect().await;
        let others = [format!("{app}at_1"), format!("{app}_tplother")];
        let ours = [format!("{app}_tpl_old"), format!("{app}_t_9_9")];
        for name in others.iter().chain(&ours) {
            create(&mut admin, name).await;
        }
        let (conn, template) = enter(&app, &MIGRATOR).await;
        for name in &others {
            assert!(oid(&mut admin, name).await.is_some(), "{name} is another's");
            drop_database(&mut admin, name).await;
        }
        for name in &ours {
            assert!(oid(&mut admin, name).await.is_none(), "{name} was left");
        }
        assert!(oid(&mut admin, &template).await.is_some());
        conn.close().await.unwrap();
        drop_database(&mut admin, &template).await;
    }
}
