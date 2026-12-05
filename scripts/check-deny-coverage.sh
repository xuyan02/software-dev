#!/usr/bin/env bash
#
# Check that `deny-layers.toml` names, in every layer, exactly the workspace members that
# layer may not see. That file is the authoritative description of the rule and of why it
# is separate from `deny.toml`; this script is the check the gate runs on it.
#
# A layer's list is only a decision if it covers what the layer cannot see:
#
#   1. every member is named by some layer, and every name is a member - a package no list
#      mentions is a package no edge into it is checked against;
#   2. every layer names every member it cannot reach (a layer that forgets one has no
#      decision about the reversed edge into it), and no member it can reach (that edge is
#      legal, and naming it would fail the gate on a legitimate dependency);
#   3. no layer names itself.
#
# "Can reach" is the transitive closure of the workspace-internal edges cargo reports for
# each member, not something this script reads out of the manifests. The same edge has
# several legal spellings - `[dependencies.foo]`, `[target.'cfg(unix)'.dependencies]`,
# `foo = { package = "bar" }`, and a rename inherited from `[workspace.dependencies]` - so a
# hand-written reader knows some of them and silently misses the rest, and a reversed edge
# written in a form it does not know is accepted while the gate stays green. So the edges
# come from `cargo metadata` instead: `packages[].dependencies` lists every dependency each
# member declares (normal, dev and build, for every target, optional ones included), with
# the package name in `name` (a manifest rename is only in `rename`) and `path` set for the
# ones inside this workspace - the resolver's own view of the graph.
#
# `python3` is what reads that JSON. It is on the GitHub runner and expected on a
# development machine too; `scripts/bootstrap.sh` checks for it, and the message below names
# it instead of failing with `python3: command not found` in the middle of a gate run.
#
# There is no `--locked` here, and `--no-deps` is why: cargo reads the manifests and does
# not resolve, so this step has no lock to write or to validate (a manifest/lock mismatch is
# what `cargo clippy`/`cargo test --locked` earlier in `scripts/check-all.sh` fail on). The
# check is about the declared graph, which is true before any resolution happens.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v python3 >/dev/null 2>&1; then
  echo "error: python3 is required by scripts/check-deny-coverage.sh (it reads \`cargo metadata\`)" >&2
  exit 1
fi

# One `member<TAB>name` line per workspace member and one `edge<TAB>from<TAB>to` line per
# workspace-internal dependency, straight from cargo.
graph="$(
  cargo metadata --no-deps --format-version 1 | python3 -c '
import json
import sys

try:
    metadata = json.load(sys.stdin)
except json.JSONDecodeError:
    sys.exit("error: cannot read the `cargo metadata` output as JSON")

members = set(metadata["workspace_members"])
for package in metadata["packages"]:
    if package["id"] not in members:
        continue
    print("member\t" + package["name"])
    for dependency in package["dependencies"]:
        if dependency.get("path"):
            print("edge\t" + package["name"] + "\t" + dependency["name"])
'
)"

if [[ -z "$graph" ]]; then
  echo "error: cannot read the workspace dependency graph from cargo metadata" >&2
  exit 1
fi

declare -A member=()
declare -A edge=()
names=()
while IFS=$'\t' read -r kind from to; do
  case "$kind" in
    member)
      if [[ -n "${member["$from"]:-}" ]]; then
        echo "error: two workspace members are named $from" >&2
        exit 1
      fi
      member["$from"]=1
      names+=("$from")
      ;;
    edge) edge["$from|$to"]=1 ;;
  esac
done <<<"$graph"

if (( ${#names[@]} == 0 )); then
  echo "error: cannot read the workspace members from cargo metadata" >&2
  exit 1
fi

is_member() {
  local candidate="${1:-}"
  [[ -n "${member["$candidate"]:-}" ]]
}

# Transitive closure of the workspace-internal edges: the members this package can reach,
# sorted one per line.
reachable() {
  local start="$1"
  local -a frontier=("$start")
  local -a next=()
  local -A seen=()
  local name dep
  seen["$start"]=1
  while (( ${#frontier[@]} > 0 )); do
    next=()
    for name in "${frontier[@]}"; do
      for dep in "${names[@]}"; do
        [[ -n "${edge["$name|$dep"]:-}" ]] || continue
        [[ -n "${seen["$dep"]:-}" ]] && continue
        seen["$dep"]=1
        next+=("$dep")
      done
    done
    frontier=("${next[@]}")
  done
  printf '%s\n' "${!seen[@]}" | sort
}

# One `layer<TAB>entry` line per `{ name = "..." }` inside a layer's `deny = [...]`.
# A layer header has to be one line, `{ name = "...", deny = [`: a list opened without
# a name on the same line is an error here, because a layer this parser cannot read
# would drop its whole list silently and every check below would pass over the
# layers that are left (see the input contract in `deny-layers.toml`).
pairs="$(
  awk '
    /^layers = \[/ { inside = 1; next }
    inside && /^\]/ { exit }
    inside {
      if (match($0, /deny = \[/)) {
        if (match($0, /name = "[^"]*"/)) {
          layer = substr($0, RSTART + 8, RLENGTH - 9)
          # A marker no package name can collide with: the loop below uses it to tell
          # "this line opens a layer" from "this line is an entry", so an entry that names
          # its own layer is caught instead of being mistaken for the layer header.
          print layer "\t@layer"
          next
        }
        # No name on the line that opens the list: the layer header is split across lines
        # (or written in some other shape this parser does not follow). Skipping the line
        # would leave that layer unregistered, its whole list unread, and the gate green.
        print "error: deny-layers.toml opens a `deny = [` without a layer name; write each layer as one line: { name = \"...\", deny = [" > "/dev/stderr"
        exit 1
      }
      if (layer != "" && match($0, /name = "[^"]*"/)) {
        print layer "\t" substr($0, RSTART + 8, RLENGTH - 9)
      }
    }
  ' deny-layers.toml
)" || exit 1

if [[ -z "$pairs" ]]; then
  echo "error: cannot read the layer lists from deny-layers.toml" >&2
  exit 1
fi

declare -A layers=()
declare -A denied=()
status=0

while IFS=$'\t' read -r layer entry; do
  [[ -n "$layer" ]] || continue
  if [[ "$entry" == "@layer" ]]; then
    layers["$layer"]=1
    continue
  fi
  if ! is_member "$layer"; then
    echo "error: deny-layers.toml has a layer for $layer, which is not a workspace member" >&2
    status=1
    continue
  fi
  if [[ "$entry" == "$layer" ]]; then
    echo "error: layer $layer names itself; a layer's list is the members it may not see" >&2
    status=1
    continue
  fi
  if ! is_member "$entry"; then
    echo "error: layer $layer names $entry, which is not a workspace member" >&2
    status=1
    continue
  fi
  if [[ -n "${denied["$layer|$entry"]:-}" ]]; then
    echo "error: layer $layer names $entry twice" >&2
    status=1
    continue
  fi
  denied["$layer|$entry"]=1
done <<<"$pairs"

if (( ${#layers[@]} == 0 )); then
  echo "error: deny-layers.toml declares no layer (entries with a deny list)" >&2
  exit 1
fi

for layer in "${!layers[@]}"; do
  declare -A reach=()
  while IFS= read -r dep; do
    [[ -n "$dep" ]] && reach["$dep"]=1
  done < <(reachable "$layer")

  for name in "${names[@]}"; do
    [[ "$name" == "$layer" ]] && continue
    if [[ -n "${reach["$name"]:-}" ]]; then
      if [[ -n "${denied["$layer|$name"]:-}" ]]; then
        echo "error: layer $layer denies $name, but it depends on it; remove the entry from that layer's list" >&2
        status=1
      fi
      continue
    fi
    if [[ -z "${denied["$layer|$name"]:-}" ]]; then
      echo "error: layer $layer has no entry for workspace member $name; a reversed edge into that layer is not checked" >&2
      status=1
    fi
  done
  unset reach
done

if (( ${#denied[@]} == 0 )); then
  echo "error: deny-layers.toml has no layer entries" >&2
  exit 1
fi

if (( status != 0 )); then
  exit 1
fi

echo "deny-layers.toml: every layer names every workspace member it cannot see"
