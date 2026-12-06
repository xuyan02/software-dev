Tests that need a real process or port belong in this directory.

Adapter-level integration tests live next to the crate they cover, as Cargo intends:

- Postgres repository, optimistic concurrency, event persistence, migrations:
  `crates/adapters/postgres/tests/store.rs`. It talks to a real database and is skipped unless
  `TEST_DATABASE_URL` is set; `scripts/dev-postgres.sh` starts one.
- HTTP surface, routing and authorisation: `crates/api-http/tests/http.rs`.
- Merge request rules without the HTTP layer: `crates/api-http/tests/merge_requests.rs`
  (belongs in `crates/app/tests/`, next to the service it tests).
- Application services and the in-memory adapter: `#[cfg(test)]` modules in `crates/app` and
  `crates/adapters/memory`.

There is no separate black-box suite here yet. Add one only when a test needs a real process,
port or external service that cannot be stood up inside a crate's `tests/`.
