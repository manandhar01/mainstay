//! Whether an app's table is the one that its version of `mainstay` works with.

use sqlx::{PgConnection, PgPool};

/// Where the table is made as it should be. Only ever seen inside one transaction.
const EXPECTED: &str = "mainstay_expected";

/// Compares `table` with the one that `sql` makes, such as `mainstay::outbox::SQL`. Run it in a test
/// on the app's migrated database. The table is looked for in the schema that the connection uses,
/// which is `public` unless the app's tests set another.
///
/// Compared are each column's name, type, nullability and whether it has a default, the
/// constraints and the indexes. The order of the columns, how a default is written (`BIGSERIAL` or
/// an identity) and the names of constraints and indexes may differ, since a table that was there
/// before may have come about another way.
///
/// # Panics
/// If they differ, with what is missing and what is there instead.
pub async fn assert_same(pool: &PgPool, table: &str, sql: &'static str) {
    // Never committed, so nothing of it stays.
    let mut tx = pool.begin().await.expect("begin a transaction");
    // Null if the search path names no schema that exists.
    let schema: Option<String> = sqlx::query_scalar("SELECT current_schema()::text")
        .fetch_one(&mut *tx)
        .await
        .expect("ask for the schema");
    let schema = schema.expect("a schema that exists");
    let there = describe(&mut tx, &schema, table).await;
    assert!(!there.is_empty(), "there is no table {table}");
    for setup in [
        "CREATE SCHEMA mainstay_expected",
        "SET LOCAL search_path TO mainstay_expected",
        "CREATE TABLE sys_users (id BIGINT PRIMARY KEY)",
        sql,
    ] {
        sqlx::raw_sql(setup)
            .execute(&mut *tx)
            .await
            .expect("make the table as it should be");
    }
    let expected = describe(&mut tx, EXPECTED, table).await;
    tx.rollback().await.expect("undo it");
    assert!(!expected.is_empty(), "the SQL makes no table {table}");

    let missing = without(&expected, &there);
    let instead = without(&there, &expected);
    assert!(
        missing.is_empty() && instead.is_empty(),
        "{table} isn't as it should be.\nMissing:\n  {}\nThere, but not expected:\n  {}",
        missing.join("\n  "),
        instead.join("\n  "),
    );
}

/// A line for each column, constraint and index.
async fn describe(conn: &mut PgConnection, schema: &str, table: &str) -> Vec<String> {
    // Postgres leaves a schema's name out when the search path leads there.
    sqlx::query("SELECT set_config('search_path', quote_ident($1), true)")
        .bind(schema)
        .execute(&mut *conn)
        .await
        .expect("set the search path");
    // NOT NULL is with the columns: only newer servers have it as a constraint too.
    sqlx::query_scalar(
        "WITH t AS (SELECT c.oid FROM pg_class c JOIN pg_namespace s ON s.oid = c.relnamespace \
                    WHERE s.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'p')) \
         SELECT concat('column ', a.attname, ' ', format_type(a.atttypid, a.atttypmod), \
                       CASE WHEN a.attnotnull THEN ' NOT NULL' END, \
                       CASE WHEN a.atthasdef OR a.attidentity <> '' THEN ', with a default' END) \
         FROM pg_attribute a JOIN t ON t.oid = a.attrelid WHERE a.attnum > 0 AND NOT a.attisdropped \
         UNION ALL \
         SELECT concat('constraint ', pg_get_constraintdef(k.oid)) \
         FROM pg_constraint k JOIN t ON t.oid = k.conrelid WHERE k.contype <> 'n' \
         UNION ALL \
         SELECT concat(CASE WHEN i.indisunique THEN 'unique ' END, 'index ', \
                       regexp_replace(pg_get_indexdef(i.indexrelid), '^.*? USING ', '')) \
         FROM pg_index i JOIN t ON t.oid = i.indrelid",
    )
    .bind(schema)
    .bind(table)
    .fetch_all(conn)
    .await
    .expect("read what the table is")
}

/// The lines of `all` that `others` hasn't got; one that is there twice counts twice.
fn without(all: &[String], others: &[String]) -> Vec<String> {
    let mut others = others.to_vec();
    let mut left = Vec::new();
    for line in all {
        match others.iter().position(|other| other == line) {
            Some(at) => {
                others.swap_remove(at);
            }
            None => left.push(line.clone()),
        }
    }
    left
}
