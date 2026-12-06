#!/usr/bin/env bash
#
# Self-test for `scripts/check-deny-coverage.sh`.
#
# The check is only worth its exit code if it reads the dependency shapes it claims to read (the
# reader note in `scripts/check-deny-coverage.sh` lists them, and says what a shape outside that
# list costs): it derives the workspace-internal closure from the member manifests, and an edge it
# cannot read is an edge the layer lists are never compared against - the gate stays green while a
# reversed edge passes.
#
# One fixture per shape, each independent, so a failure names the shape that broke instead of a
# link in a chain: `plain` writes the edge as `dep.workspace = true`, `target` writes it inside
# `[target.'cfg(unix)'.dependencies]`, and `table` writes it as `[dependencies.dep]`. Each fixture
# is a three-member workspace whose `app` depends on `dep` and cannot reach `other`, and each is
# run twice, with `app` always denying `other`: `other` is unreachable, and a layer must name every
# member it cannot reach, so it stays denied; naming a member the layer *can* reach is an error as
# well, so a reader that invents an edge to `other` fails too:
#
#   - `dep` denied by `app` -> exit 1 and `layer app denies dep` (the edge was read, and the
#     layer list was compared against it);
#   - `dep` not denied       -> exit 0 (the same edge is not reported as a missing entry either).
#
# A reader that loses the shape fails both runs: the edge is then not read at all.
#
# The fixtures are temporary directories with hand-written manifests: no dependency is resolved,
# no lock file is read. This script and the check it runs need `bash`, `awk`, `sort`, `mktemp`,
# `mkdir`, `cat`, `rm` and `dirname`; `scripts/check-all.sh` points here instead of repeating a
# list that can drift. The fixtures are removed on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/scripts/check-deny-coverage.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# A three-member workspace: `app` depends on `dep` in the shape named by `$2`, and `other` is a
# member nothing reaches. The members are listed one per line because the check reads them from
# the `members = [ ... ]` lines.
fixture() {
  local dir="$1" shape="$2"
  mkdir -p "$dir/app" "$dir/dep" "$dir/other"
  cat >"$dir/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"

members = [
    "app",
    "dep",
    "other",
]

[workspace.dependencies]
dep = { path = "dep" }
EOF
  cat >"$dir/dep/Cargo.toml" <<'EOF'
[package]
name = "dep"
version = "0.0.0"
EOF
  cat >"$dir/other/Cargo.toml" <<'EOF'
[package]
name = "other"
version = "0.0.0"
EOF
  {
    printf '[package]\nname = "app"\nversion = "0.0.0"\n\n'
    case "$shape" in
      plain) printf '[dependencies]\ndep.workspace = true\n' ;;
      target) printf "[target.'cfg(unix)'.dependencies]\ndep.workspace = true\n" ;;
      table) printf '[dependencies.dep]\nworkspace = true\n' ;;
      *)
        echo "FAIL: unknown shape: $shape" >&2
        return 1
        ;;
    esac
  } >"$dir/app/Cargo.toml"
}

# The layer lists for one run: `app` is the only layer, it always denies `other` (which it cannot
# reach), and it denies `dep` when `$2` is `yes`.
fixture_deny() {
  local file="$1" deny_dep="$2"
  {
    echo "crates = ["
    echo '  { name = "app", deny = ['
    echo '      { name = "other" },'
    if [[ "$deny_dep" == yes ]]; then
      echo '      { name = "dep" },'
    fi
    echo '  ] },'
    echo "]"
  } >"$file"
}

# One run of the check against `$1`, expected to exit `$3` and to print `$4` as a substring of its
# output when that is not empty. `$2` says whether the fixture's `app` denies `dep`, and `$5` names
# the case in the failure message.
check_case() {
  local dir="$1" deny_dep="$2" want_rc="$3" want_text="$4" label="$5"
  local out rc=0
  fixture_deny "$dir/deny.toml" "$deny_dep"
  out="$("$CHECK" "$dir" 2>&1)" || rc=$?
  if [[ "$rc" -ne "$want_rc" ]]; then
    echo "FAIL: $label: expected exit $want_rc, got $rc" >&2
    printf '%s\n' "$out" >&2
    return 1
  fi
  if [[ -n "$want_text" && "$out" != *"$want_text"* ]]; then
    echo "FAIL: $label: output does not contain: $want_text" >&2
    printf '%s\n' "$out" >&2
    return 1
  fi
  echo "ok: $label"
}

status=0
for shape in plain target table; do
  fixture "$tmp/$shape" "$shape"
  check_case "$tmp/$shape" no 0 "" \
    "$shape: the edge is read and not denied" || status=1
  check_case "$tmp/$shape" yes 1 "layer app denies dep, which it depends on" \
    "$shape: the edge is compared against the layer list" || status=1
done

if (( status != 0 )); then
  echo "error: scripts/check-deny-coverage.sh no longer reads the shapes this self-test pins" >&2
  exit 1
fi

echo "scripts/check-deny-coverage.sh: plain, target-table and table-form dependencies are read"
