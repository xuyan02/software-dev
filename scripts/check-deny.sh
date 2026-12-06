#!/usr/bin/env bash
set -euo pipefail

# `cargo deny check` is part of the gate (`scripts/check-all.sh`, and therefore CI's `check`
# job), and what it decides against is the RustSec advisory database - remote data, not a
# file in this tree. Left to its defaults, cargo-deny re-fetches that database on every run,
# so an unchanged tree can fail on a `GnuTLS recv error (-110)` and pass on the retry (that
# is the failure recorded in the issue this script answers). This wrapper makes the
# database a snapshot under the repository root instead:
#
#   * `.cache/cargo-deny` (gitignored) is the only database read, declared by
#     `[advisories] db-path` in the root `deny.toml`. Every invocation - the root workspace
#     and each `STANDALONE` workspace - goes through this script, so all of them read the
#     same copy: the config is passed explicitly and the workspace is selected with
#     `--manifest-path` instead of relying on config discovery from the caller's directory.
#     (A relative `db-path` is resolved against the working directory, so the script cd's to
#     the repository root itself rather than trusting where it was called from.)
#   * The check itself runs with `--offline`: with the snapshot in place, cargo-deny makes
#     no advisory-db request at all, and the verdict depends on the tree.
#   * Fetching is a separate, explicit step. It runs only when the snapshot is missing
#     (the default mode, which is what the gate uses) or when `--refresh` asks for it, is
#     retried (3 attempts, exponential backoff, every attempt printed), and a failure is
#     reported as `advisory database unavailable: ...` with exit code 3 - never as a policy
#     failure.
#
# Exit codes: 0 = advisories (and the rest of the policy) pass; any other non-zero code
# that is not 3 = a policy failure, reported by cargo-deny itself (0.22.3 uses 4); 3 = the
# database is the problem (missing and unfetchable, or older than
# `[advisories] maximum-db-staleness`), reported by this wrapper.
# `docs/conventions.md` says how to read that difference; keep the two in step.
#
# Ordering: `--offline` also stops cargo from touching the registry, so this has to run
# after the steps that populate the cargo cache. `scripts/check-all.sh` already runs it
# after clippy and tests, in the root workspace and in each standalone workspace.
#
# Refreshing the snapshot is deliberate, not a side effect of running the gate: see
# `--refresh` below and the comment above `[advisories]` in `deny.toml`.

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="$ROOT/deny.toml"
# Must match `[advisories] db-path` in `deny.toml`. The check below turns a silent
# "fetched into one directory, checked against another" into a named failure.
DB_PATH=".cache/cargo-deny"
ATTEMPTS=3
CALLER_DIR="$PWD"

usage() {
  cat <<'EOF'
usage: scripts/check-deny.sh [--refresh | --no-fetch] [--manifest-path <Cargo.toml>]

Runs `cargo deny check` against the pinned advisory-database snapshot in .cache/cargo-deny.

  (default)         use the snapshot; fetch it once if it is missing (3 attempts,
                    exponential backoff - the only path that uses the network)
  --refresh         fetch the database even when a snapshot is present, then check
  --no-fetch        never touch the network: with no snapshot this fails as
                    `advisory database unavailable: ...` (exit code 3)
  --manifest-path   check that manifest's workspace instead of the root workspace

Exit codes: 0 pass, 3 advisory database unavailable or stale, any other non-zero code a
policy failure reported by cargo-deny (0.22.3 uses 4).
EOF
}

die() {
  echo "check-deny: $*" >&2
  exit 2
}

database_problem() {
  echo "check-deny: $*" >&2
  exit 3
}

# The one place the configured db-path is read back, so the two cannot drift apart silently.
config_db_path() {
  sed -n 's/^[[:space:]]*db-path[[:space:]]*=[[:space:]]*"\(.*\)"[[:space:]]*$/\1/p' "$CONFIG" | head -n 1
}

# A populated database is a git checkout of the advisory-db under the path cargo-deny uses
# for its cache (`advisory-db-<hash of the url>`). Anything else - no directory, an
# interrupted clone - counts as missing and is fetched again.
db_present() {
  local dir
  for dir in "$ROOT/$DB_PATH"/advisory-db-*; do
    [ -d "$dir/.git" ] && return 0
  done
  return 1
}

populate() {
  local attempt=1 delay=2
  while [ "$attempt" -le "$ATTEMPTS" ]; do
    echo "check-deny: fetching the advisory database into $DB_PATH (attempt $attempt/$ATTEMPTS)"
    if cargo deny --config "$CONFIG" fetch db; then
      return 0
    fi
    if [ "$attempt" -lt "$ATTEMPTS" ]; then
      echo "check-deny: fetch attempt $attempt/$ATTEMPTS failed; retrying in ${delay}s" >&2
      sleep "$delay"
      delay=$((delay * 2))
    fi
    attempt=$((attempt + 1))
  done
  return 1
}

mode=auto
manifest=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --refresh) mode=refresh ;;
    --no-fetch) mode=no-fetch ;;
    --manifest-path)
      [ "$#" -ge 2 ] || die "--manifest-path needs a Cargo.toml path"
      manifest="$2"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
  shift
done

[ -f "$CONFIG" ] || die "$CONFIG is missing; there is no advisory policy to check against"

declared="$(config_db_path)"
[ "$declared" = "$DB_PATH" ] ||
  die "deny.toml declares db-path = \"$declared\", this script populates \"$DB_PATH\"; fix one of them instead of letting the gate fetch into a directory it does not read"

cd "$ROOT"

if [ -n "$manifest" ] && [ "${manifest#/}" = "$manifest" ]; then
  manifest="$CALLER_DIR/$manifest"
fi
if [ -n "$manifest" ]; then
  [ -f "$manifest" ] || die "--manifest-path $manifest does not exist"
fi

case "$mode" in
  refresh)
    populate || database_problem "advisory database unavailable: could not fetch the RustSec advisory-db into $DB_PATH after $ATTEMPTS attempts (the fetch errors are above); rerun once the network is reachable. This is not a policy failure."
    ;;
  auto)
    if ! db_present; then
      populate || database_problem "advisory database unavailable: $DB_PATH has no snapshot and it could not be fetched after $ATTEMPTS attempts (the fetch errors are above); rerun once the network is reachable, or use a machine/CI cache that already has it. This is not a policy failure."
    fi
    ;;
  no-fetch)
    if ! db_present; then
      database_problem "advisory database unavailable: $DB_PATH has no snapshot and --no-fetch forbids fetching it; run scripts/check-deny.sh without --no-fetch on a machine with network access (or restore the CI cache). This is not a policy failure."
    fi
    ;;
esac

db_present ||
  database_problem "advisory database unavailable: $DB_PATH still has no usable checkout after fetching; remove the directory and rerun. This is not a policy failure."

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

status=0
if [ -n "$manifest" ]; then
  cargo deny --offline --config "$CONFIG" --manifest-path "$manifest" check 2>&1 | tee "$log" || status=$?
else
  cargo deny --offline --config "$CONFIG" check 2>&1 | tee "$log" || status=$?
fi

if [ "$status" -eq 0 ]; then
  exit 0
fi

# cargo-deny reports a database problem through its own errors. Both are named here so a
# database failure and a policy failure do not look alike in the gate's output.
if grep -q "repository is stale" "$log"; then
  stale_line="$(grep -m 1 "repository is stale" "$log")"
  echo "check-deny: advisory database stale: $stale_line - the snapshot in $DB_PATH is older than [advisories] maximum-db-staleness in deny.toml. Refresh it with scripts/check-deny.sh --refresh (one network fetch), then bump the cache key of the .cache/cargo-deny step in .github/workflows/ci.yml and delete the previous cache entry (gh cache delete cargo-deny-advisory-db-v1) so CI fetches the refreshed snapshot instead of restoring the old one. This is not a policy failure." >&2
  exit 3
fi

if grep -q "FETCH_HEAD" "$log"; then
  echo "check-deny: advisory database unavailable: $DB_PATH does not contain a usable git checkout (see the error above); remove the directory and rerun scripts/check-deny.sh. This is not a policy failure." >&2
  exit 3
fi

exit "$status"
