use std::process::Command;

use br_test_support::require_test_db_url;
use br_util_postgres::env::DATABASE_POOL_MAX_CONNECTIONS;
use br_util_postgres::{PostgresError, init_pool};

const PROBE: &str = "BR_TEST_POOL_PROBE";

#[tokio::test]
#[ignore = "helper process of the tests below; does nothing on its own"]
async fn pool_probe() {
    if std::env::var_os(PROBE).is_none() {
        return;
    }
    match init_pool(&require_test_db_url()).await {
        Ok(pool) => println!("probe-max={};", pool.options().get_max_connections()),
        Err(PostgresError::Config(message)) => println!("probe-config={message};"),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

fn probe(value: Option<&str>) -> String {
    let mut command = Command::new(std::env::current_exe().expect("test binary path"));
    command
        .args(["--exact", "pool_probe", "--ignored", "--nocapture"])
        .env(PROBE, "1")
        .env_remove(DATABASE_POOL_MAX_CONNECTIONS);
    if let Some(value) = value {
        command.env(DATABASE_POOL_MAX_CONNECTIONS, value);
    }
    let output = command.output().expect("run the probe process");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "the probe failed: {stdout}");
    stdout
}

#[test]
#[ignore = "requires TEST_DATABASE_URL pointing at a PG 16+"]
fn init_pool_has_a_maximum_of_ten_when_the_variable_is_absent() {
    let stdout = probe(None);

    assert!(stdout.contains("probe-max=10;"), "{stdout}");
}

#[test]
#[ignore = "requires TEST_DATABASE_URL pointing at a PG 16+"]
fn init_pool_takes_its_maximum_from_the_environment() {
    let stdout = probe(Some("4"));

    assert!(stdout.contains("probe-max=4;"), "{stdout}");
}

#[test]
#[ignore = "requires TEST_DATABASE_URL pointing at a PG 16+"]
fn init_pool_refuses_to_start_on_a_value_it_cannot_honour() {
    for value in ["", "0", "1", "many"] {
        let stdout = probe(Some(value));

        assert!(
            stdout.contains("probe-config=DATABASE_POOL_MAX_CONNECTIONS"),
            "{value:?}: {stdout}"
        );
    }
}
