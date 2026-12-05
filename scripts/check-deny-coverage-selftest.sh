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
# no lock file is read, and no tool beyond `bash` and the usual coreutils (`mktemp`, `cp`,
# `mkdir`, `cat`, `rm`) runs. It is removed on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/scripts/check-deny-coverage.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# The fixture is a chain, one manifest shape per link: `ws` -> `ren` -> `tab` -> `plain` ->
# `target` -> `table` -> `builddep` -> `build`. A link the parser loses breaks the chain (the
# members after it stop being reachable), so the covered case and that link's own case fail.
# The chain alone cannot show a shape read under a name that is not a member (the check drops
# such a name silently), so every link also carries its own case below.
fixture() {
  local dir="$1"
  mkdir -p "$dir"/{ws,ren,tab,plain,target,table,builddep,build}
  cat >"$dir/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"

members = [
    "ws",
    "ren",
    "tab",
    "plain",
    "target",
    "table",
    "builddep",
    "build",
]
EOF
  # Spaces inside the table header and a quoted dependency key.
  cat >"$dir/ws/Cargo.toml" <<'EOF'
[package]
name = "ws"
version.workspace = true

[ dependencies ]
"ren" = { path = "../ren" }
EOF
  # A `package = ...` rename on the dependency's own line.
  cat >"$dir/ren/Cargo.toml" <<'EOF'
[package]
name = "ren"
version.workspace = true

[dependencies]
alias = { package = "tab", path = "../tab" }
EOF
  # The same rename as a table, with spaces inside the dotted header.
  cat >"$dir/tab/Cargo.toml" <<'EOF'
[package]
name = "tab"
version.workspace = true

[ dev-dependencies.tab_alias ]
package = "plain"
path = "../plain"
EOF
  # A plain `name.workspace = true` line.
  cat >"$dir/plain/Cargo.toml" <<'EOF'
[package]
name = "plain"
version.workspace = true

[dependencies]
target.workspace = true
EOF
  # A target-specific dependency table.
  cat >"$dir/target/Cargo.toml" <<'EOF'
[package]
name = "target"
version.workspace = true

[target.'cfg(unix)'.dependencies]
table.workspace = true
EOF
  # The dependency as a table of its own.
  cat >"$dir/table/Cargo.toml" <<'EOF'
[package]
name = "table"
version.workspace = true

[dependencies.builddep]
path = "../builddep"
EOF
  # The same, as a build dependency.
  cat >"$dir/builddep/Cargo.toml" <<'EOF'
[package]
name = "builddep"
version.workspace = true

[build-dependencies.build]
path = "../build"
EOF
  cat >"$dir/build/Cargo.toml" <<'EOF'
[package]
name = "build"
version.workspace = true
EOF
}

# `deny_of` holds one layer per member. The chain means a member reaches the links after it and
# nothing before it, so each layer denies exactly the members earlier in the chain; the check
# has to reproduce that closure from the manifests. Each value is a space-separated list of
# member names (trailing space included), which is why it is left unquoted where it is written.
order=(ws ren tab plain target table builddep build)
declare -A deny_of=()
reset_deny() {
  local i j
  deny_of=()
  for ((i = 0; i < ${#order[@]}; i++)); do
    deny_of[${order[i]}]=""
    for ((j = 0; j < i; j++)); do
      deny_of[${order[i]}]+="${order[j]} "
    done
  done
}

write_deny_toml() {
  local file="$1" layer entry
  {
    echo "# Fixture for scripts/check-deny-coverage-selftest.sh: one layer per member, so a"
    echo "# missing or an extra entry is the only way this file can be inconsistent."
    echo "crates = ["
    for layer in "${order[@]}"; do
      echo "  { name = \"$layer\", deny = ["
      # Unquoted on purpose: the value is a space-separated list of member names.
      # shellcheck disable=SC2086
      for entry in ${deny_of[$layer]}; do
        echo "      { name = \"$entry\" },"
      done
      echo "  ] },"
    done
    echo "]"
  } >"$file"
}

# One case: a fresh copy of the fixture, the default deny lists of the chain with `layer`'s
# list also naming `denied` (when given), then one run of the check expected to exit `want_rc`
# and to print `want_text` when it is not empty.
case_run() {
  local label="$1" layer="$2" denied="$3" want_rc="$4" want_text="$5"
  local dir out rc=0
  dir="$tmp/$label"
  cp -R "$tmp/base" "$dir"
  reset_deny
  if [[ -n "$layer" ]]; then
    deny_of["$layer"]+="$denied "
  fi
  write_deny_toml "$dir/deny.toml"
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

case_run covered "" "" 0 \
  "every layer names every workspace member it cannot see" || status=1
case_run ws-denies-ren ws ren 1 \
  "layer ws denies ren, which it depends on" || status=1
case_run ren-denies-tab ren tab 1 \
  "layer ren denies tab, which it depends on" || status=1
case_run tab-denies-plain tab plain 1 \
  "layer tab denies plain, which it depends on" || status=1
case_run plain-denies-target plain target 1 \
  "layer plain denies target, which it depends on" || status=1
case_run target-denies-table target table 1 \
  "layer target denies table, which it depends on" || status=1
case_run table-denies-builddep table builddep 1 \
  "layer table denies builddep, which it depends on" || status=1
case_run builddep-denies-build builddep build 1 \
  "layer builddep denies build, which it depends on" || status=1

if (( status != 0 )); then
  echo "error: scripts/check-deny-coverage.sh no longer reads every manifest shape" >&2
  exit 1
fi

echo "scripts/check-deny-coverage.sh: every manifest shape is read"
