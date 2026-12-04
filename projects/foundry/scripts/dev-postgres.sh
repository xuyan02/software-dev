#!/usr/bin/env bash
# Start/stop the user-local PostgreSQL used for Foundry development.
#
# The database was installed under ~/.local/share/foundry because it does not
# require root. It listens only on 127.0.0.1:5432.
#
# Usage:
#   scripts/dev-postgres.sh start|stop|status|url
#
# Connection string:
#   postgres://foundry:foundry@127.0.0.1:5432/foundry

set -euo pipefail

BASE="${FOUNDRY_PG_BASE:-$HOME/.local/share/foundry}"
PREFIX="${FOUNDRY_PG_PREFIX:-$BASE/postgres}"
DATA="${FOUNDRY_PG_DATA:-$BASE/pgdata}"
SOCK="${FOUNDRY_PG_SOCKET:-$BASE/pgsock}"
LOG="${FOUNDRY_PG_LOG:-$BASE/postgres.log}"
PORT="${FOUNDRY_PG_PORT:-5432}"

# One version per prefix is the normal layout, but a prefix can hold several
# (the distro package plus a local install).  Pasting every glob match into one
# variable produced "<path1> <path2>", and the `-x` test then rejected an
# installed PostgreSQL; the list is built first, then one version is chosen.
#
# Which one is chosen is decided by the data directory, not by the prefix: a
# cluster is readable only by the major version that initialised it, and
# `$DATA/PG_VERSION` is the only record of which one that is. "The newest" is
# the right answer only when there is no cluster yet.
find_pg_bin() {
    local versions=()
    local dir want
    for dir in "$PREFIX"/usr/lib/postgresql/*/bin; do
        [ -x "$dir/pg_ctl" ] && versions+=("$dir")
    done
    if [ "${#versions[@]}" -eq 0 ]; then
        return 0
    fi
    if [ -f "$DATA/PG_VERSION" ]; then
        want="$(cat "$DATA/PG_VERSION" 2>/dev/null || true)"
        if [ -n "$want" ]; then
            for dir in "${versions[@]}"; do
                if [ "$(basename "$(dirname "$dir")")" = "$want" ]; then
                    printf '%s\n' "$dir"
                    return 0
                fi
            done
            # A cluster can only be read by the major version that initialised it, so
            # "the newest binaries in the prefix" is the wrong answer here: it would start
            # (or ask about) the cluster with an incompatible server. Refuse instead of
            # silently falling back.
            echo "error: $DATA holds a PostgreSQL $want cluster and $PREFIX has no $want binaries" >&2
            echo "error: set FOUNDRY_PG_PREFIX to a prefix that has PostgreSQL $want" >&2
            return 1
        fi
    fi
    printf '%s\n' "${versions[@]}" | sort -V | tail -n 1
}

PGBIN="$(find_pg_bin)" || exit 1
# Also accept a prefix that already points at the bin directory.
if [ -z "$PGBIN" ] && [ -x "$PREFIX/bin/pg_ctl" ]; then
    PGBIN="$PREFIX/bin"
fi
if [ -z "$PGBIN" ] || [ ! -x "$PGBIN/pg_ctl" ]; then
    echo "PostgreSQL is not installed under $PREFIX" >&2
    exit 1
fi

start() {
    mkdir -p "$SOCK"
    if "$PGBIN/pg_ctl" -D "$DATA" status >/dev/null 2>&1; then
        echo "PostgreSQL is already running on 127.0.0.1:$PORT"
        return
    fi
    "$PGBIN/pg_ctl" -D "$DATA" -l "$LOG" \
        -o "-p $PORT -k $SOCK -c listen_addresses=127.0.0.1" start
}

stop() {
    if "$PGBIN/pg_ctl" -D "$DATA" status >/dev/null 2>&1; then
        "$PGBIN/pg_ctl" -D "$DATA" stop -m fast
    else
        echo "PostgreSQL is not running"
    fi
}

status() {
    "$PGBIN/pg_ctl" -D "$DATA" status || true
}

case "${1:-start}" in
    start) start ;;
    stop) stop ;;
    status) status ;;
    url) echo "postgres://foundry:foundry@127.0.0.1:$PORT/foundry" ;;
    *)
        echo "usage: $0 start|stop|status|url" >&2
        exit 2
        ;;
esac
