#!/usr/bin/env bash
#
# Check that `deny-layers.toml` and the workspace dependency graph cargo reports agree: in
# every layer, the list names exactly the members that layer cannot reach. That file is the
# authoritative declaration of the rule and of why it is separate from `deny.toml`; this
# script keeps the declaration in step with the graph and decides nothing beyond that.
#
# "In step" means:
#
#   1. every layer names every member it cannot reach, and no member it can reach - a listed
#      member that became reachable is a change of direction, not a stale line. Per layer,
#      naming a member is the same decision as not being able to reach it, so a member is
#      accounted for by every layer that cannot see it;
#   2. every name in a list is a member;
#   3. no layer names itself.
#
# One case this leaves alone on purpose: a member reachable from *every* declared layer is
# named by none of them, and that is in step - no layer has a decision to make about a
# member it may see. So "named by some layer" is not a condition of its own and is not
# checked; only the layers that exist are compared, because the set of layers is itself a
# declaration this script does not make.
#
# The point of the two-way comparison is that a graph change cannot pass silently. A new edge
# out of a layer puts the file out of step and fails here, and the only way back to green is
# to edit the declaration on purpose - so the diff of any direction change carries the policy
# edit the review has to see. Whether the new direction is allowed is not something this
# script can decide: it knows no legal edge except "the file says so". That judgement belongs
# to the review (ADR 0001 decision 2), the same split as the migration re-record evidence in
# `docs/conventions.md`.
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

# Two-way comparison, one layer at a time. Neither branch below says which side to change: a
# listed member that became reachable and an unreachable member with no entry are both "the
# declaration and the graph disagree", and settling that is a policy edit in
# `deny-layers.toml`, which the gate can require but cannot make for you.
for layer in "${!layers[@]}"; do
  declare -A reach=()
  while IFS= read -r dep; do
    [[ -n "$dep" ]] && reach["$dep"]=1
  done < <(reachable "$layer")

  for name in "${names[@]}"; do
    [[ "$name" == "$layer" ]] && continue
    if [[ -n "${reach["$name"]:-}" ]]; then
      if [[ -n "${denied["$layer|$name"]:-}" ]]; then
        echo "error: layer $layer depends on $name, but its list denies it; the edge and the declaration disagree - see the policy in deny-layers.toml" >&2
        status=1
      fi
      continue
    fi
    if [[ -z "${denied["$layer|$name"]:-}" ]]; then
      echo "error: layer $layer cannot reach $name but names no entry for it; the declaration and the graph disagree - see the policy in deny-layers.toml" >&2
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

# The success line states the invariant the two-way comparison above enforces: every layer
# names every member it cannot see. The reverse direction - a listed member the layer can
# reach - is what the per-entry errors above reject and needs no separate line here.
echo "deny-layers.toml: every layer names every workspace member it cannot see"
