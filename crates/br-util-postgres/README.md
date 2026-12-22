# br-util-postgres

Postgres helpers shared by every BotResources service that uses sqlx:
pools with TLS validation, the two-role app/owner provisioning, and
post-migration grants.

**Purpose.** Standardize the wiring around Postgres so every service makes
the same secure choices: a deliberate TLS posture for remote hosts and a
low-privilege runtime role.

**When to use.** A service uses sqlx + Postgres and wants the BotResources
wiring (two-role model, TLS validation, automatic GRANTs on future tables).

**RLS-context injection is the service's job, not this crate's.** The shape of
the `app.*` session variables an RLS policy reads (which fields, which names) is
project-specific — it depends on the service's Passport claims and its policy
model. Each service injects its own transaction-local context with
`set_config(..., true)`; this crate provides the pool and role wiring underneath,
not the context shape.

**When not to use.** The service does not use Postgres. There is no blanket TLS
bypass: a host reached over plaintext because it sits on a trusted network
segment is declared, per-host, in `TRUSTED_NETWORK_HOSTS` — every other remote
host requires TLS.

## The deployment model, and what TLS actually buys here

Read this before you reason about TLS — the default mental model ("encrypt
the app→DB link") does **not** match how these services are deployed.

The typical deployment is Kubernetes (K3s) with a **default-deny
`NetworkPolicy` per namespace** (Kyverno-generated) and **CloudNativePG
(CNPG)** running the Postgres cluster **in the service's own namespace**.
App↔DB traffic is therefore intra-namespace, pod-to-pod, on a network
segment that the default-deny policy already isolates from everything else.
The DB host is a CNPG service name — non-loopback, "remote-looking" — but it
sits on that **trusted, isolated segment**, and TLS to it is **deliberately
not used**: there is no untrusted hop between the app and its database for
transport encryption to protect.

So a service running this way **declares that host** via
`TRUSTED_NETWORK_HOSTS`. That is a per-host, conscious opt-out — we are
saying we trust the *network segment*, not that we have verified transport
encryption. It is never a blanket bypass: only the hosts you name are
exempt, and the crate stays secure-by-default for every other host.

**The default for anything else.** Any non-loopback host that is **not**
declared trusted must carry `sslmode=require` (or `verify-ca` /
`verify-full`) in its URL, or `init_pool` / `init_migration_pool` refuse to
connect — **unconditionally, with no environment-gated escape hatch**. The only
way to reach a remote host over plaintext is to declare it in
`TRUSTED_NETWORK_HOSTS`. This is defense-in-depth for genuinely remote
databases — a managed/off-cluster Postgres, a cross-segment link. The crate ships a **rustls TLS backend** (`tls-rustls-ring-webpki`: pure-Rust
rustls + the `ring` provider + bundled webpki CA roots, no system trust store or
OpenSSL), so that requirement is fulfillable at runtime.

### `TRUSTED_NETWORK_HOSTS` matching contract

The match is intentionally literal. An entry exempts a host **only** when it
equals the host extracted from the URL, exactly:

- **Bare hostnames, exact string match.** `cnpg-rw` matches host `cnpg-rw`
  and nothing else. No suffix/subdomain matching, no wildcards.
- **Case-sensitive.** `CNPG-RW` does not match `cnpg-rw`.
- **Port-independent, and an entry must not include a port.** The matcher
  compares against the *host* only (the port is stripped during URL
  parsing). An entry that contains `:port` (e.g. `cnpg-rw:5432`) therefore
  matches **no** host — list the bare hostname.
- **Parsing fails closed.** A DSN whose scheme is not `postgres` or
  `postgresql`, that the URL parser cannot parse, that sqlx cannot parse, or
  that has no explicit host, is a `PostgresError::Config` before any trust
  decision; it is never treated as loopback or trusted. IPv6 hosts compare in
  canonical lower-case form. Empty / whitespace-only list entries are dropped, so the
  trusted list can never contain `""`.
- A loopback DSN that sqlx can parse (`localhost`, `127.0.0.1`, `::1`) is always
  trusted regardless of the list, and short-circuits before the list (and its env read) is touched.

## What's inside

### Connection pools & TLS

| Item | Role |
|---|---|
| `init_pool(url) -> PgPool` | Long-lived runtime pool: at most 10 connections (override with `DATABASE_POOL_MAX_CONNECTIONS`), 2 kept open when possible, idle timeout 60 s, acquire timeout 8 s. Validates TLS before connecting. **Does not run migrations.** |
| `init_migration_pool() -> PgPool` | Short-lived owner pool (max 2). Reads `DATABASE_URL_OWNER` (falls back to `DATABASE_URL`). Use to run migrations, then drop before creating the app pool. |
| `validate_database_tls(url)` | Standalone TLS validator. `sslmode` is resolved by sqlx itself (single source of truth: `sslmode`/`ssl-mode` alias, case-insensitive, last value wins); the host is judged from the URL **authority** only (credentials, path, query and fragment never contribute to it), with the same URL parser as the driver but without the driver's absent-host defaults (`PGHOSTADDR`, `PGHOST`, a local socket directory, `localhost`); a DSN whose scheme is not `postgres`/`postgresql`, that cannot be parsed (by the URL parser or by sqlx itself, loopback hosts included), or whose authority has no explicit host is a `PostgresError::Config` before any trust decision, never loopback; IPv6 hosts compare in canonical lower-case form, `::1` for `[0:0:0:0:0:0:0:1]`; and a URL that overrides the target via a `host=`/`hostaddr=` query parameter is rejected outright (the validator cannot vouch for a host it does not judge). Loopback and `TRUSTED_NETWORK_HOSTS` entries (hosts on a trusted network segment, e.g. an intra-namespace CNPG database) are always allowed; every other remote host must carry `sslmode=require/verify-ca/verify-full` — unconditionally, with no escape hatch. Validation only — the bundled rustls backend is what lets such a connection actually complete. |

### Pool sizing

`init_pool` reads `DATABASE_POOL_MAX_CONNECTIONS` once, when it builds the pool.
An absent variable gives 10. A value must be an integer from 2 to 1000, written
with digits only, with no sign and no surrounding space; anything else, the empty
string included, is a `PostgresError::Config` and no connection is opened. `init_migration_pool` does
not read it.

The idle timeout closes a connection only when **nothing used it** for 60 s. The
pool hands out idle connections in turn (first in, first out), so steady traffic,
even light background queries, touches every connection again before it expires,
and the pool then keeps its size. As a rule of thumb, a pool of `n` connections
shrinks only when the process runs fewer than about `n` queries or transactions
per 60 s. The maximum is the only bound that always holds. The other way a busy
pool loses surplus connections is the sqlx default maximum lifetime of 30 minutes:
a closed connection above the minimum is reopened only when there is demand.

When the idle timeout does apply, the closing is not immediate: sqlx checks the
pool once per period of 60 s, and a connection is usually closed one to two periods
after its last use, sometimes later. sqlx reopens up to the
minimum after each connection that it closes, so a quiet pool reconnects its 2
connections every few minutes. The minimum is an effort, not a guarantee: when the
reopening fails (the server refuses the connection), the pool can fall to 0. The
next request then opens only the connection it needs; sqlx goes back to the minimum
after the next connection that it closes.

Size the maximum for the service. A task that holds one connection and asks the
same pool for a second one (a transaction open while another helper reads through
the pool) needs spare room: when every connection is held by such a task, none
can go on until one gives its connection back, and a wait that reaches the acquire
timeout fails. A connection held for the life of the
process, such as a `PgListener`, permanently uses one of the maximum.

| Thing | Why it is the way it is |
|---|---|
| Maximum 10 by default | Many service processes usually share one Postgres server and its connection limit, so the per-process ceiling must stay small. |
| Minimum 2 | A quiet service keeps a warm connection for the next request and one spare. |
| Idle timeout 60 s | A pool that goes quiet after a burst gives its connections back in minutes, not after the sqlx default of 10 minutes. |
| Largest accepted maximum 1000 | sqlx reserves memory for the maximum when it builds the pool, so a mistyped huge value would kill the process instead of giving an error. |
| Acquire timeout 8 s | A starved pool fails the request with an error instead of hanging. |
| Only the maximum is configurable | It is the number that depends on the service's concurrency. |

### Role provisioning

| Item | Role |
|---|---|
| `ensure_app_role(pool, role_name, password)` | Idempotent `CREATE ROLE … LOGIN` (guarded by an `IF NOT EXISTS` `DO` block) + `ALTER ROLE … PASSWORD`, in one transaction under a per-role advisory lock; safe to call from parallel replicas, with a bounded retry for concurrent callers on other databases of the cluster. Call at startup via the **owner** pool, before `sqlx::migrate`. Validates `role_name` against `^[a-z][a-z0-9_]*$` (≤63 bytes). The role inherits Postgres's no-privilege defaults from `CREATE ROLE … LOGIN` (NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS NOREPLICATION INHERIT) — there is **no** explicit hardening `ALTER`, because on PG 16+ asserting those flags requires SUPERUSER. The clear password never reaches Postgres: the crate computes a SCRAM-SHA-256 verifier (random 16-byte salt, 4096 iterations, the Postgres default) with `postgres-protocol` and sends only `ALTER ROLE … PASSWORD 'SCRAM-SHA-256$4096:<salt>$<StoredKey>:<ServerKey>'`, which Postgres stores as is. Server logs, `pg_stat_statements` and `pg_authid.rolpassword` hold the verifier only. The verifier is checked against the alphabet `[A-Za-z0-9+/=$:-]` before it is put in the single-quoted literal; any other character is a `PostgresError::Config`. An empty password is refused with `PostgresError::Config` before any statement is sent. The salt is new on every call, so calling again with the same password rewrites an equivalent verifier. The stored secret is always SCRAM-SHA-256, whatever `password_encryption` says. Clients without SCRAM support cannot log in as this role. A password containing a NUL byte is refused with `PostgresError::Config`. The `ALTER ROLE` runs as a non-persistent statement, so sqlx does not keep the verifier in its statement cache. The iteration count is fixed at 4096, and a server-side password policy hook such as `passwordcheck` cannot see the plain password. |
| `grant_app_access(pool, app_role)` | Post-migration GRANTs on schema `public` (USAGE, full CRUD on tables, USAGE+SELECT on sequences) **plus** `ALTER DEFAULT PRIVILEGES` so tables created by future migrations are GRANTed automatically. The five statements run in one transaction under one database-wide advisory lock, with the same bounded retry as `ensure_app_role` (6 attempts, short backoff, on `42710` / `23505` / `XX000`); safe to call from parallel replicas, for one role or for several. Must run via the same role that owns subsequent migrations. |

### Migration status (opt-in feature `migrate`)

Answers one question about a live database: **is it exactly at the migration
set embedded in this binary — every up migration applied, checksums matching,
nothing dirty and nothing applied that this binary does not carry?** It is the
report a post-deployment probe needs, and the truth travels with the artifact,
so no migration count is ever hardcoded anywhere.

Off by default: the workspace `sqlx` pin does not enable `migrate`, so a
consumer that does not want the helper compiles none of it. Enable the
`migrate` feature (see *Dependency* below) to get it. Building the `Migrator`
with `sqlx::migrate!()` additionally needs sqlx's own `macros` feature in the
consuming crate — this feature only enables `sqlx/migrate`.

```rust
use br_util_postgres::migrations_status;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

let status = migrations_status(&pool, &MIGRATOR).await?;
if !status.is_current() {
    eprintln!("{status:?}");
    std::process::exit(1);
}
```

| Item | Role |
|---|---|
| `migrations_status(pool, migrator) -> MigrationsStatus` | Reads `_sqlx_migrations` through sqlx's own `Migrate::list_applied_migrations` + `dirty_version` and diffs it against `migrator.iter()` by version and checksum, **counting up migrations only**. **Read-only.** |
| `MigrationsStatus::is_current() -> bool` | The safe default, and the whole gate a probe needs: true when every **embedded up** migration is applied with a matching checksum, nothing is dirty, and the database carries no migration this binary lacks — `pending`, `checksum_mismatch` and `applied_not_embedded` all empty and `dirty` `None`. A database ahead of the binary is **not** current: a service that runs `migrate!().run()` at boot crash-loops there on `VersionMissing`. |
| `MigrationsStatus::embedded_applied() -> bool` | The lenient predicate: same, minus the `applied_not_embedded` clause. It answers "is *this binary's* own migration set in place", and is the right gate **only** for a service whose migrator is built with `set_ignore_missing(true)`, which boots over a database ahead of it. |

`MigrationsStatus` is `#[non_exhaustive]`; every version list is sorted ascending:

| Field | Exact meaning |
|---|---|
| `applied: usize` | How many embedded up migrations have a row in `_sqlx_migrations`. Presence of the row is the whole criterion: a row whose checksum differs still counts as applied, and so does a row with `success = false` — sqlx's `list_applied_migrations` does not filter on `success`, which is why `dirty` is reported separately. `applied + pending.len()` equals the number of embedded **up** migrations. |
| `pending: Vec<i64>` | Embedded up migrations with **no** row in the database — the missing tail. |
| `checksum_mismatch: Vec<i64>` | Embedded up migrations whose row exists but whose stored checksum differs from the embedded one — applied-but-since-edited. |
| `applied_not_embedded: Vec<i64>` | Rows in the database with **no** embedded counterpart — the rollback-in-progress signal: the database has been migrated by a newer image than the one now running (a rollback, or a stale replica). They are never counted as pending, they falsify `is_current()` but not `embedded_applied()`, and they name the exact versions to look at when deciding whether to roll forward again or to re-run with `set_ignore_missing(true)`. |
| `dirty: Option<i64>` | The lowest version whose row has `success = false` — a partially applied migration, and the same gate `Migrator::run` applies before doing anything (it aborts with `MigrateError::Dirty`). On Postgres with sqlx 0.8 this is expected to stay `None`: DDL is transactional, so a failed migration rolls its own row back rather than leaving it unsuccessful. It covers the states that outlive that guarantee — a row written by an older tool, a `no_tx` migration, or a hand-repaired table. |

**Down migrations are ignored.** `migrator.iter()` yields one entry per *file*,
so a reversible migration (`<version>_<name>.up.sql` + `<version>_<name>.down.sql`)
appears twice under the same version. `Migrator::run` never applies the
`.down.sql` half, so neither does this report: entries whose
`MigrationType::is_down_migration()` holds are skipped, and a version is counted,
reported pending, and checksum-compared exactly once, against its up half. A
reversible migration set that is fully applied is therefore `is_current()`. Down
entries still count as *embedded* for `applied_not_embedded`, matching the
`MigrateError::VersionMissing` gate `Migrator::run` applies. Reverting is
`Migrator::undo`, which this crate neither wraps nor observes.

**It never runs, creates, or repairs anything.** No `ensure_migrations_table`,
no `CREATE TABLE`, no `Migrator::run` — this crate does not auto-provision (the
existing `init_pool` contract is the same). A database where
`_sqlx_migrations` does not exist yet is not an error: the missing table
(SQLSTATE `42P01`) is reported as *every embedded migration pending*, and the
table is left absent.

Errors map onto the existing `PostgresError::Db`: a `sqlx::migrate::MigrateError`
is carried as `sqlx::Error::Migrate`. No new error variant.

### Errors

`PostgresError`: `Config(String)`, `InvalidRoleName(String)`,
`Db(#[from] sqlx::Error)`.

## Environment variables

Every name is a constant of the crate that reads it. This crate owns the three
it reads on its own. The `br-rust-common-chart` chart renders and is gated against
`DATABASE_URL_OWNER` and `TRUSTED_NETWORK_HOSTS`; it does not render
`DATABASE_POOL_MAX_CONNECTIONS`, which a deployment sets itself. `DATABASE_URL` is the service's (`br-util-boot`, whose
`BootEnv` reads it and whose constant this crate's migration-pool fallback
uses).

| Variable | Constant | Purpose |
|---|---|---|
| `DATABASE_URL` | `br_util_boot::env::DATABASE_URL` | App runtime pool URL: the service reads it (`BootEnv::database_url`) and passes it to `init_pool`. |
| `DATABASE_URL_OWNER` | `br_util_postgres::env::DATABASE_URL_OWNER` | Migration pool URL (falls back to `DATABASE_URL`). |
| `DATABASE_POOL_MAX_CONNECTIONS` | `br_util_postgres::env::DATABASE_POOL_MAX_CONNECTIONS` | Maximum size of the `init_pool` pool. Absent: 10. From 2 to 1000. See *Pool sizing*. |
| `TRUSTED_NETWORK_HOSTS` | `br_util_postgres::env::TRUSTED_NETWORK_HOSTS` | Comma-separated hostnames on a trusted network segment, exempted from the remote-TLS requirement. Use to declare a DB host that the service reaches over plaintext because the segment is trusted — e.g. an intra-namespace CloudNativePG database behind a default-deny `NetworkPolicy`. A deliberate, per-host opt-out, not a blanket bypass — and the **only** way to reach a remote host without TLS. The legacy `TRUSTED_HOSTS` name is **no longer read** — use this name only. |

## Two-role startup recipe

```rust
use br_util_postgres::{
    ensure_app_role, grant_app_access, init_pool, init_migration_pool,
};

// 1. Owner pool — provisions the runtime role and runs migrations.
let owner = init_migration_pool().await?;
ensure_app_role(&owner, "myservice_app", &app_password).await?;
sqlx::migrate!().run(&owner).await?;
grant_app_access(&owner, "myservice_app").await?;
drop(owner);

// 2. App pool — used for the rest of the process lifetime.
let boot = br_util_boot::BootEnv::from_env()?;
let pool = init_pool(boot.database_url.as_str()).await?;

// 3. Per-request: open a transaction, inject the service's own RLS context
//    via set_config(..., true), query, commit.
let mut tx = pool.begin().await?;
sqlx::query("SELECT set_config('app.current_user_id', $1, true)")
    .bind(actor_id.to_string())
    .execute(&mut *tx)
    .await?;
let rows = sqlx::query("SELECT id FROM orders").fetch_all(&mut *tx).await?;
tx.commit().await?;
```

### Wiring readiness (fail loud if the DB is unreachable)

`init_pool` connects before it returns: an unreachable database is a
`PostgresError::Db`. Mark the service ready only after it, and after any check of
your own (with [`br-util-axum-readiness`](../br-util-axum-readiness)):

```rust
use br_util_axum_readiness::ReadinessHandle;

let readiness = ReadinessHandle::not_ready("connecting to database");
let pool = init_pool(boot.database_url.as_str()).await?; // boot: br_util_boot::BootEnv
readiness.set_ready();
```

Add to `Cargo.toml`:

```toml
[dependencies]
br-util-postgres = { git = "https://github.com/BotResources/br-rust-common", package = "br-util-postgres", tag = "br-util-postgres/v0.2.0", version = "0.2.0" }
# with the migration-status helper:
# br-util-postgres = { git = "...", package = "br-util-postgres", tag = "br-util-postgres/v0.2.0", version = "0.2.0", features = ["migrate"] }
```

## sqlx is part of the public contract

This crate's public API exposes sqlx 0.8 types directly: `init_pool` returns a
`PgPool` and `PostgresError::Db` wraps `sqlx::Error`. A sqlx **major** bump is
therefore a **breaking release of this crate** and a coordinated migration
across consumers — never a silent
dependency bump. Let this crate's pin drive your sqlx version rather than
pinning sqlx independently.

---

Part of [`br-rust-common`](../../README.md) · [Changelog](./CHANGELOG.md) · [botresources.ai](https://botresources.ai)
