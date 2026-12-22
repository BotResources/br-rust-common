use std::env::VarError;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::time::{Duration, Instant};

use br_test_support::{require_test_db_url, unique_suffix};
use sqlx::{Connection, PgConnection, PgPool};

use super::*;

fn resolve_value(value: &str) -> Result<PoolSettings, PostgresError> {
    PoolSettings::resolve(|_| Ok(value.to_owned()))
}

#[test]
fn an_absent_variable_gives_the_defaults() {
    let settings = PoolSettings::resolve(|_| Err(VarError::NotPresent)).expect("defaults");
    let options = settings.options();

    assert_eq!(options.get_max_connections(), 10);
    assert_eq!(options.get_min_connections(), 2);
    assert_eq!(options.get_idle_timeout(), Some(Duration::from_secs(60)));
    assert_eq!(options.get_acquire_timeout(), Duration::from_secs(8));
}

#[test]
fn the_variable_sets_the_maximum_over_the_whole_range() {
    for (value, expected) in [("2", 2), ("3", 3), ("40", 40), ("1000", 1000)] {
        let settings = resolve_value(value).expect("accepted value");

        assert_eq!(settings.options().get_max_connections(), expected);
    }
}

#[test]
fn only_the_documented_variable_is_read() {
    let settings = PoolSettings::resolve(|name| {
        assert_eq!(name, "DATABASE_POOL_MAX_CONNECTIONS");
        Ok("7".to_owned())
    })
    .expect("accepted value");

    assert_eq!(settings.options().get_max_connections(), 7);
}

#[test]
fn a_refused_value_is_a_config_error_and_never_the_default() {
    for value in [
        "",
        " ",
        " 20",
        "20 ",
        "0",
        "1",
        "-5",
        "+5",
        "1001",
        "4294967295",
        "2.5",
        "ten",
        "4294967296",
    ] {
        let outcome = resolve_value(value);

        assert!(
            matches!(&outcome, Err(PostgresError::Config(message))
                if message.contains("DATABASE_POOL_MAX_CONNECTIONS")),
            "{value:?} was not refused"
        );
    }
}

#[test]
fn a_value_that_is_not_unicode_is_a_config_error() {
    let outcome =
        PoolSettings::resolve(|_| Err(VarError::NotUnicode(OsString::from_vec(vec![0x31, 0xff]))));

    assert!(matches!(outcome, Err(PostgresError::Config(_))));
}

async fn server_connections(observer: &mut PgConnection, application: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE application_name = $1")
        .bind(application)
        .fetch_one(observer)
        .await
        .expect("count server connections")
}

async fn wait_for_size(
    pool: &PgPool,
    observer: &mut PgConnection,
    application: &str,
    expected: u32,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let server = server_connections(observer, application).await;
        if pool.size() == expected && server == i64::from(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected} connections, pool has {}, server has {server}",
            pool.size()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing at a PG 16+"]
async fn unused_connections_are_closed_down_to_the_minimum() {
    let url = require_test_db_url();
    let application = format!("br_test_{}", unique_suffix());
    let separator = if url.contains('?') { '&' } else { '?' };
    let settings = PoolSettings {
        max_connections: 6,
        idle_timeout: Duration::from_secs(1),
    };
    let mut observer = PgConnection::connect(&url).await.expect("observer");
    let pool = settings
        .options()
        .connect(&format!("{url}{separator}application_name={application}"))
        .await
        .expect("pool");

    let mut held = Vec::new();
    for _ in 0..6 {
        held.push(pool.acquire().await.expect("acquire up to the maximum"));
    }
    assert!(pool.try_acquire().is_none());
    wait_for_size(&pool, &mut observer, &application, 6).await;
    drop(held);

    wait_for_size(&pool, &mut observer, &application, 2).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_for_size(&pool, &mut observer, &application, 2).await;

    pool.close().await;
}
