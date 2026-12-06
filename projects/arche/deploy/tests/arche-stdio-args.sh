#!/bin/sh
# What `foundry-arche-stdio` makes of `SSH_ORIGINAL_COMMAND`.
#
# The wrapper decides which repository a session may open by taking everything after
# `arche serve --stdio --root ` from `SSH_ORIGINAL_COMMAND` byte for byte and comparing
# it with the repository the key is for (`deploy/README.md`, the "client" section;
# `docs/design.md` §14.4). That is a contract with `arche-client`, which hands the path
# over as one argument and quotes nothing - a path holding a quote or anything else a
# shell would act on is refused on the client (`crates/arche-client/src/transport/ssh.rs`,
# `remote_root_arg`) - so no sshd is needed to pin it: the rules are fed the strings a
# session would carry.
#
# The rules live in the installed wrapper itself (`install.sh` copies only that file), so
# this case sources those exact lines rather than a copy of them: the `# >>> ...` and
# `# <<< ...` markers in `foundry-arche-stdio` delimit the block, and a change to the
# parsing is a change to what this case runs. Only `sh` and the usual text tools are
# needed; nothing here starts a server, a shell or a repository.
#
# Run it with:
#
#   sh projects/arche/deploy/tests/arche-stdio-args.sh
#
# What each case pins:
#
# - the ordinary request: `arche serve --stdio --root /srv/arche/project-a` names the
#   repository `project-a` of that root, which is what the session then opens;
# - a repository root and a repository name with a space in them: `install.sh` accepts
#   that root, the wrapper does not split the value, so this is the same repository;
# - a glob in the path: not expanded against the service account's working directory,
#   so `*` is a repository named `*`, not whatever the account can see;
# - a quoted path: `'/srv/arche/project-a'` is refused (exit 77). This is not a shape
#   the client ever sends - it quotes nothing - and the wrapper does not strip quotes,
#   so the case says so out loud instead of leaving it as an untested corner;
# - a path that would be another command (`;`) and a command substitution (backticks):
#   refused, and nothing of them is executed;
# - a command that is not the one served (`arche serve --stdio` without `--root`), and a
#   `--root` with nothing after it: refused as unsupported (exit 64).
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
wrapper=$here/../foundry-arche-stdio
work=${TMPDIR:-/tmp}/arche-stdio-args.$$
mkdir -p "$work"
trap 'rm -rf "$work"' 0

rules=$work/rules
sed -n '/^# >>> The checks the deploy test runs/,/^# <<< end of the checks the deploy test runs/p' \
    "$wrapper" > "$rules"
if [ ! -s "$rules" ] || ! grep -q '^arche_stdio_repository()' "$rules"; then
    printf 'not ok: the parsing block was not found in %s\n' "$wrapper" >&2
    exit 1
fi
# The sourced block defines the wrapper's own `loggable`, `warn` and
# `arche_stdio_repository`; sourcing is what makes this case run the shipped rules.
. "$rules"

failures=0
checks=0
fail() {
    printf 'not ok: %s\n' "$*" >&2
    failures=$((failures + 1))
}

# check <description> <SSH_ORIGINAL_COMMAND> <repos-root> <allowed-repo> \
#       <expected-status> <expected-stdout> [expected-stderr-fragment]
check() {
    description=$1
    command=$2
    repos_root=$3
    allowed_repo=$4
    expected_status=$5
    expected_stdout=$6
    expected_stderr=${7:-}
    checks=$((checks + 1))
    status=0
    err=$work/stderr
    out=$(arche_stdio_repository "$command" "$repos_root" "$allowed_repo" 2>"$err") \
        || status=$?
    if [ "$status" -ne "$expected_status" ]; then
        fail "$description: exit $status, expected $expected_status ($(cat "$err"))"
    fi
    if [ "$out" != "$expected_stdout" ]; then
        fail "$description: printed '$out', expected '$expected_stdout'"
    fi
    if [ -n "$expected_stderr" ] && ! grep -qF -- "$expected_stderr" "$err"; then
        fail "$description: stderr does not name '$expected_stderr' ($(cat "$err"))"
    fi
}

# The path the client sends, for the ordinary repository.
check "the ordinary request" \
    "arche serve --stdio --root /srv/arche/project-a" \
    "/srv/arche" "project-a" 0 "project-a"

# What install.sh accepts and what the wrapper must not re-split: a space in the repos
# root and in the repository's own name.
check "a repository root with a space" \
    "arche serve --stdio --root /srv/arche root/project a" \
    "/srv/arche root" "project a" 0 "project a"

# Another repository under the root is another key's repository.
check "a repository this key is not for" \
    "arche serve --stdio --root /srv/arche/project-b" \
    "/srv/arche" "project-a" 77 "" \
    "repository not allowed: /srv/arche/project-b"

# A path outside the root names no repository of this root at all.
check "a path outside the repository root" \
    "arche serve --stdio --root /srv/other/project-a" \
    "/srv/arche" "project-a" 77 "" \
    "repository not allowed: /srv/other/project-a"

# The value is compared, never expanded: `*` stays a name, even with a directory of that
# shape in the working directory the service account runs in.
mkdir -p "$work/project-a"
checks=$((checks + 1))
status=0
glob=$(cd "$work" && arche_stdio_repository "arche serve --stdio --root /srv/arche/*" \
    "/srv/arche" "project-a" 2>"$work/stderr") || status=$?
if [ "$status" -ne 77 ] || [ "$glob" != "" ]; then
    fail "a glob in the path: exit $status, printed '$glob', expected exit 77 and nothing"
fi

# The shape the client never sends: the wrapper compares bytes and does not strip
# quotes, so a quoted path is not the repository it looks like. deploy/README.md and
# docs/design.md §14.4 say the client quotes nothing; this case keeps that statement
# from turning into an assumption about the wrapper.
check "a quoted path (a shape the client never sends)" \
    "arche serve --stdio --root '/srv/arche/project-a'" \
    "/srv/arche" "project-a" 77 "" \
    "repository not allowed: '/srv/arche/project-a'"

# A path carrying a second command: the value is compared, never executed.
pwned=$work/pwned
check "a path carrying a command" \
    "arche serve --stdio --root /srv/arche/project-a;touch $pwned" \
    "/srv/arche" "project-a" 77 "" "repository not allowed"
if [ -e "$pwned" ]; then
    checks=$((checks + 1))
    fail "the ';' in the path was executed: $pwned exists"
fi

# A command substitution in the path: likewise not run.
check "a path carrying a command substitution" \
    "arche serve --stdio --root \`touch $pwned\`" \
    "/srv/arche" "project-a" 77 "" "repository not allowed"
if [ -e "$pwned" ]; then
    checks=$((checks + 1))
    fail "the backticks in the path were executed: $pwned exists"
fi

# The account runs one command. Anything else is refused before the repository check,
# and the message carries the command the far end sent.
check "a command that is not the one served" \
    "arche serve --stdio" \
    "/srv/arche" "project-a" 64 "" \
    "unsupported command: arche serve --stdio"

check "a --root with nothing after it" \
    "arche serve --stdio --root " \
    "/srv/arche" "project-a" 64 "" "unsupported command"

if [ "$failures" -ne 0 ]; then
    printf '%d of %d checks failed\n' "$failures" "$checks" >&2
    exit 1
fi
printf 'ok: %d checks against the parsing in %s\n' "$checks" "$wrapper"
