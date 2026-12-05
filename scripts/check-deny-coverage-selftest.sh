#!/usr/bin/env bash
#
# Self-test for `scripts/check-deny-coverage.sh`.
#
# The check is only worth its exit code if it reads every dependency Cargo accepts: it derives
# the workspace-internal closure from the member manifests, and an edge it cannot read is an
# edge the layer lists are never compared against - the gate stays green while a reversed edge
# passes. Cargo writes the same edge in several shapes (`[dependencies]`,
# `[target.'cfg(unix)'.dependencies]`, `[dependencies.<name>]`, ...), so each shape is pinned
# here against a fixture workspace: a shape the parser loses makes a case below stop failing
# (a denied edge is then taken as legal) or makes the covered case fail.
#
# The fixture is a temporary directory with hand-written manifests: no dependency is resolved,
# no lock file is read, and nothing outside `bash` and `awk` runs. It is removed on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/scripts/check-deny-coverage.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fixture() {
  local dir="$1"
  mkdir -p "$dir/top" "$dir/mid" "$dir/leaf" "$dir/side"
  cat >"$dir/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"

members = [
    "top",
    "mid",
    "leaf",
    "side",
]
EOF
  # `top` depends on `side` through a plain `name.workspace = true` line and on `mid` through a
  # target-specific table; `mid` depends on `leaf` through `[dependencies.<name>]` and on `side`
  # through `[build-dependencies.<name>]`. Every shape the parser has to read is in this graph.
  cat >"$dir/top/Cargo.toml" <<'EOF'
[package]
name = "top"
version.workspace = true

[dependencies]
side.workspace = true

[target.'cfg(unix)'.dependencies]
mid.workspace = true
EOF
  cat >"$dir/mid/Cargo.toml" <<'EOF'
[package]
name = "mid"
version.workspace = true

[dependencies.leaf]
path = "../leaf"

[build-dependencies.side]
path = "../side"
EOF
  cat >"$dir/leaf/Cargo.toml" <<'EOF'
[package]
name = "leaf"
version.workspace = true
EOF
  cat >"$dir/side/Cargo.toml" <<'EOF'
[package]
name = "side"
version.workspace = true
EOF
}

# `top` reaches everything, `mid` reaches mid/leaf/side, `leaf` and `side` reach only
# themselves. The two arguments are the entries of the `top` and `mid` layers; `leaf` and
# `side` deny what they cannot see, which is fixed.
deny_toml() {
  local file="$1" top="$2" mid="$3"
  cat >"$file" <<EOF
# Fixture for scripts/check-deny-coverage-selftest.sh: one layer per member, so a missing or an
# extra entry is the only way this file can be inconsistent.
crates = [
  { name = "top", deny = [
$top
  ] },
  { name = "mid", deny = [
$mid
  ] },
  { name = "leaf", deny = [
      { name = "mid" },
      { name = "side" },
      { name = "top" },
  ] },
  { name = "side", deny = [
      { name = "leaf" },
      { name = "mid" },
      { name = "top" },
  ] },
]
EOF
}

# A fresh copy of the fixture, so each case starts from the same graph and its own deny.toml.
case_dir() {
  local dir="$tmp/$1"
  cp -R "$tmp/base" "$dir"
  printf '%s\n' "$dir"
}

# Assert one run of the check: the exit code and, when given, a substring of the output.
expect() {
  local label="$1" want_rc="$2" want_text="$3" dir="$4"
  local out rc=0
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

fixture "$tmp/base"
status=0

covered='      { name = "top" },'
dir="$(case_dir covered)"
deny_toml "$dir/deny.toml" "" "$covered"
expect "plain, target and table dependencies are all read" 0 \
  "every layer names every workspace member it cannot see" "$dir" || status=1

dir="$(case_dir top-denies-mid)"
deny_toml "$dir/deny.toml" '      { name = "mid" },' "$covered"
expect "a [target.'cfg(unix)'.dependencies] edge is an edge" 1 \
  "layer top denies mid, which it depends on" "$dir" || status=1

dir="$(case_dir top-denies-side)"
deny_toml "$dir/deny.toml" '      { name = "side" },' "$covered"
expect "a name.workspace = true edge is an edge" 1 \
  "layer top denies side, which it depends on" "$dir" || status=1

dir="$(case_dir mid-denies-leaf)"
deny_toml "$dir/deny.toml" "" "$covered
      { name = \"leaf\" },"
expect "a [dependencies.<name>] edge is an edge" 1 \
  "layer mid denies leaf, which it depends on" "$dir" || status=1

dir="$(case_dir mid-denies-side)"
deny_toml "$dir/deny.toml" "" "$covered
      { name = \"side\" },"
expect "a [build-dependencies.<name>] edge is an edge" 1 \
  "layer mid denies side, which it depends on" "$dir" || status=1

if (( status != 0 )); then
  echo "error: scripts/check-deny-coverage.sh no longer reads every manifest shape" >&2
  exit 1
fi

echo "scripts/check-deny-coverage.sh: every manifest shape is read"
