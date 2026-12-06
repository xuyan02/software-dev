#!/usr/bin/env bash
set -euo pipefail

# `cargo deny check` is part of the gate (`scripts/check-all.sh`, and therefore CI's `check`
# job), and what it decides against is the RustSec advisory database - remote data, not a
# file in this tree. Left to its defaults, cargo-deny re-fetches that database on every run,
# so an unchanged tree can fail on a `GnuTLS recv error (-110)` and pass on the retry (the
# failure recorded in the issue this script answers). This wrapper makes the database a
# snapshot under the repository root instead:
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
#   * Fetching is a separate, explicit step. It is retried (3 attempts, exponential
#     backoff, every attempt printed) and a database problem is reported as
#     `advisory database unavailable: ...` with exit code 3 - never as a policy failure.
#
# Exit codes: 0 = the policy passes; 4 = a policy failure, printed by cargo-deny itself
# (`error[rejected]: ...`); 3 = the database could not be used, reported by this wrapper.
# `docs/conventions.md` says how to read that difference; keep the two in step.
#
# What this script assumes about cargo-deny, and how each assumption was observed. These are
# a dependency on the pinned release (0.22.3, in `ci.yml` and `bootstrap.sh`), not guesses:
# a change here needs the observation repeated, so each one is named instead of hidden in a
# heuristic.
#
#   1. Layout: `cargo deny fetch db` with `[advisories] db-path = <p>` writes a git
#      checkout of the advisory-db as `<p>/advisory-db-<hash>/` (plus `<p>/db.lock`), the
#      hash being cargo-deny's hash of the database url. Observed by running
#      `cargo deny --config deny.toml fetch db` with 0.22.3 and listing the result.
#   2. A usable snapshot is a checkout whose git HEAD can be read: cargo-deny asks git
#      directly. With no checkout, or with a `.git` that is not a commit, it fails with
#      `[ERROR] failed to get 'FETCH_HEAD' metadata: failed to get HEAD timestamp:
#      ["-C", "<p>/advisory-db-<hash>", "show", "-s", "--format=%cI", "HEAD"]` and exit
#      code 1 (observed both with an empty db-path and with a `.git` that was not a
#      repository). A fetch cannot repair such a checkout either: it fetches into it and
#      fails with `fatal: couldn't find remote ref main` (observed with a `.git` that had no
#      commit). So `find_snapshot` validates with the same command cargo-deny runs, and an
#      unusable checkout is removed before fetching - it is a cache, not a file of this tree.
#   3. An empty checkout is a *passing* gate: cargo-deny checks against the advisories it
#      finds, so a snapshot with no advisories yields `advisories ok` (observed with an empty
#      `crates/` directory and exit code 0). `find_snapshot` therefore also requires one
#      advisory file (`crates/<crate>/RUSTSEC-<id>.md`, the advisory-db's own layout) - a
#      snapshot that would verify nothing is not a usable snapshot.
#   4. Exit codes: 0 = passed; 4 = a check rejected something (observed with a config whose
#      `[licenses] allow` was empty: `error[rejected]`, exit 4); 1 = the run could not be
#      completed, which is what the database cases above produce. The result is read from the
#      exit code alone, so no message text is parsed: a wording change in a cargo-deny
#      release cannot silently turn a database problem into a policy failure, or the reverse.
#   5. Argument placement: `--offline`, `--config` and `--manifest-path` are top-level
#      options of 0.22.3 (see `cargo deny --help`), so they precede `check` / `fetch db`.
#
# Ordering: `--offline` also stops cargo from touching the registry, so this has to run
# after the steps that populate the cargo cache. `scripts/check-all.sh` already runs it
# after clippy and tests, in the root workspace and in each standalone workspace.
#
# Refreshing the snapshot is a deliberate action, not a side effect of running the gate:
# `--refresh` fetches here, and CI starts from a new cache key (see
# `.github/workflows/ci.yml` and the comment above `[advisories]` in `deny.toml`).

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="$ROOT/deny.toml"
# Must match `[advisories] db-path` in `deny.toml`. The check below turns a silent
# "fetched into one directory, checked against another" into a named failure.
DB_PATH=".cache/cargo-deny"
ATTEMPTS=3
CALLER_DIR="$PWD"
SNAPSHOT_DIR=""
SNAPSHOT_HEAD=""

usage() {
  cat <<'EOF'
usage: scripts/check-deny.sh [--refresh | --no-fetch] [--manifest-path <Cargo.toml>]

Runs `cargo deny check` against the advisory-database snapshot in .cache/cargo-deny.

  (default)         use the snapshot; fetch it once if it is missing or unusable
                    (3 attempts, exponential backoff - the only path that uses the network)
  --refresh         fetch the database even when a usable snapshot is present, then check
  --no-fetch        never touch the network: with no usable snapshot this fails as
                    `advisory database unavailable: ...` (exit code 3)
  --manifest-path   check that manifest's workspace instead of the root workspace

Exit codes: 0 pass, 3 advisory database unavailable or the check could not run against it,
4 a policy failure printed by cargo-deny (0.22.3; `error[rejected]: ...`).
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

# A usable snapshot, i.e. assumptions 1-3 above held at once:
#   * it is a checkout of its own - a `.git` entry here, and the repository git resolves to
#     is this directory (without that test, `git -C <dir>` would climb to the enclosing
#     repository and report this project's HEAD as the database's);
#   * its HEAD is a commit, checked with the command cargo-deny itself runs;
#   * it contains advisories, so a check against it verifies something.
# Sets SNAPSHOT_DIR / SNAPSHOT_HEAD ("<short sha> <commit date>") on success, so the gate's
# output names the copy it read.
find_snapshot() {
  local dir head top marker
  for dir in "$ROOT/$DB_PATH"/advisory-db-*; do
    [ -e "$dir/.git" ] || continue
    top="$(git -C "$dir" rev-parse --show-toplevel 2>/dev/null)" || continue
    [ "$top" = "$(cd "$dir" && pwd -P)" ] || continue
    head="$(git -C "$dir" show -s --format='%h %cI' HEAD 2>/dev/null)" || continue
    marker=""
    for marker in "$dir"/crates/*/RUSTSEC-*.md; do
      [ -e "$marker" ] && marker=found && break
    done
    [ "$marker" = found ] || continue
    SNAPSHOT_DIR="$dir"
    SNAPSHOT_HEAD="$head"
    return 0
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

# Only called when no snapshot is usable: cargo-deny's fetch cannot repair a half-written
# checkout (assumption 2), so those checkouts are removed first. Nothing here is a file of
# this tree - it is a cache, and the next step fetches it again.
remove_unusable_snapshots() {
  local dir
  for dir in "$ROOT/$DB_PATH"/advisory-db-*; do
    [ -e "$dir" ] || continue
    echo "check-deny: removing unusable snapshot ${dir#"$ROOT"/} before fetching"
    rm -rf "$dir"
  done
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
command -v cargo-deny >/dev/null ||
  die "cargo-deny is not on PATH; install the pinned release (0.22.3, see ci.yml and scripts/bootstrap.sh)"
# cargo-deny reads the snapshot through git (assumption 2). A missing git is not a database
# problem a fetch could fix, and it must not be mistaken for one and trigger the removal.
command -v git >/dev/null ||
  die "git is not on PATH; cargo-deny reads the advisory database with git, so install it first"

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
    # Refreshing an unusable checkout is the same operation as populating an empty one.
    find_snapshot || remove_unusable_snapshots
    populate || database_problem "advisory database unavailable: could not fetch the RustSec advisory-db into $DB_PATH after $ATTEMPTS attempts (the fetch errors are above); rerun once the network is reachable (or restore the CI cache) - the two things this needs are the network and git. This is not a policy failure."
    find_snapshot || database_problem "advisory database unavailable: $DB_PATH has no usable snapshot after fetching (missing checkout, unreadable git HEAD, or no advisories in it). This is not a policy failure."
    ;;
  auto)
    if ! find_snapshot; then
      remove_unusable_snapshots
      populate || database_problem "advisory database unavailable: $DB_PATH has no usable snapshot and it could not be fetched after $ATTEMPTS attempts (the fetch errors are above); rerun once the network is reachable, or use a machine/CI cache that already has it - the two things this needs are the network and git. This is not a policy failure."
      find_snapshot || database_problem "advisory database unavailable: $DB_PATH has no usable snapshot after fetching (missing checkout, unreadable git HEAD, or no advisories in it). This is not a policy failure."
    fi
    ;;
  no-fetch)
    find_snapshot || database_problem "advisory database unavailable: $DB_PATH has no usable snapshot (missing, damaged, or without advisories) and --no-fetch forbids fetching it; run scripts/check-deny.sh without --no-fetch on a machine with network access (or restore the CI cache). This is not a policy failure."
    ;;
esac

# Named in the gate's output so a log says which copy the verdict came from.
echo "check-deny: advisory database snapshot ${SNAPSHOT_DIR#"$ROOT"/} (HEAD $SNAPSHOT_HEAD)"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

status=0
if [ -n "$manifest" ]; then
  cargo deny --offline --config "$CONFIG" --manifest-path "$manifest" check 2>&1 | tee "$log" || status=$?
else
  cargo deny --offline --config "$CONFIG" check 2>&1 | tee "$log" || status=$?
fi

case "$status" in
  0) exit 0 ;;
  4) exit 4 ;; # a policy failure: cargo-deny printed it (`error[rejected]: ...`)
esac

# Any other non-zero code is not how 0.22.3 reports a rejected policy (assumption 4).
database_problem "advisory database unavailable: the check could not be completed against the snapshot in $DB_PATH (cargo-deny exited $status; its output is above). A policy rejection exits 4, so this is not one: if the snapshot is damaged, remove $DB_PATH and rerun; otherwise check the cargo-deny (0.22.3, pinned in ci.yml and scripts/bootstrap.sh) and git installations."
