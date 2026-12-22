use std::env::VarError;
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

use crate::env::DATABASE_POOL_MAX_CONNECTIONS;
use crate::error::PostgresError;

const MIN_CONNECTIONS: u32 = 2;
const DEFAULT_MAX_CONNECTIONS: u32 = 10;
const LARGEST_MAX_CONNECTIONS: u32 = 1000;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(8);

pub(crate) struct PoolSettings {
    max_connections: u32,
    idle_timeout: Duration,
}

impl PoolSettings {
    pub(crate) fn resolve(
        lookup: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<Self, PostgresError> {
        let max_connections = match lookup(DATABASE_POOL_MAX_CONNECTIONS) {
            Err(VarError::NotPresent) => DEFAULT_MAX_CONNECTIONS,
            Err(VarError::NotUnicode(value)) => return Err(refused(&value)),
            Ok(value) => parse_maximum(&value).ok_or_else(|| refused(value.as_ref()))?,
        };
        Ok(Self {
            max_connections,
            idle_timeout: IDLE_TIMEOUT,
        })
    }

    pub(crate) fn options(&self) -> PgPoolOptions {
        PgPoolOptions::new()
            .max_connections(self.max_connections)
            .min_connections(MIN_CONNECTIONS)
            .idle_timeout(self.idle_timeout)
            .acquire_timeout(ACQUIRE_TIMEOUT)
    }
}

fn parse_maximum(value: &str) -> Option<u32> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value
        .parse()
        .ok()
        .filter(|max| (MIN_CONNECTIONS..=LARGEST_MAX_CONNECTIONS).contains(max))
}

fn refused(value: &std::ffi::OsStr) -> PostgresError {
    PostgresError::Config(format!(
        "{DATABASE_POOL_MAX_CONNECTIONS} must be an integer from {MIN_CONNECTIONS} to {LARGEST_MAX_CONNECTIONS}, digits only, got {value:?}"
    ))
}

#[cfg(test)]
#[path = "pool_settings_tests.rs"]
mod tests;
