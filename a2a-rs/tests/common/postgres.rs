//! A PostgreSQL database of a test's own, when there is a server to ask.
//!
//! Named by path from the tests that need it (`#[path = "common/postgres.rs"]`)
//! rather than listed in `common/mod.rs`, so a test that wants a database does
//! not also compile the shared handler.

/// The URL of a new, empty database called `name`, on the server
/// `A2A_TEST_POSTGRES_URL` names. `None`, and it says so, when that is unset:
///
/// ```text
/// docker run --rm -e POSTGRES_PASSWORD=a2a -p 5432:5432 postgres:17
/// A2A_TEST_POSTGRES_URL=postgres://postgres:a2a@localhost/postgres \
///   cargo test -p a2a-rs --features full
/// ```
///
/// The name is fixed by the caller, so a run reuses the same databases rather
/// than accumulating them, and it has to be unique to the test that asks: the
/// database is dropped first, whoever is using it. `DROP DATABASE … WITH
/// (FORCE)` needs PostgreSQL 13 or newer.
pub async fn fresh_database(name: &str) -> Option<String> {
    let base = std::env::var("A2A_TEST_POSTGRES_URL")
        .ok()
        .filter(|url| !url.is_empty());
    let Some(base) = base else {
        eprintln!("skipped: set A2A_TEST_POSTGRES_URL to run {name} against PostgreSQL");
        return None;
    };

    let admin = sqlx::postgres::PgPool::connect(&base)
        .await
        .expect("A2A_TEST_POSTGRES_URL is set but unusable");

    // `raw_sql` rather than `query`: CREATE DATABASE cannot run in a
    // transaction block, and the extended protocol sqlx prepares statements
    // with wraps it in one.
    for statement in [
        format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
        format!("CREATE DATABASE \"{name}\""),
    ] {
        // The name is the test's own, not input.
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(&admin)
            .await
            .unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    admin.close().await;

    let mut url = url::Url::parse(&base).expect("A2A_TEST_POSTGRES_URL is not a URL");
    url.set_path(name);
    Some(url.to_string())
}
