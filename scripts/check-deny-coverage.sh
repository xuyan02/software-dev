#!/usr/bin/env bash
#
# Check that `deny.toml` names, in every layer, exactly the workspace members that layer
# may not see.
#
# `deny.toml` is the only place the dependency direction of each layer is checked, and
# `cargo deny check` can only report an edge whose package it is told about: a member that
# appears nowhere in a layer's list is a hole in the rule while the check stays green.
#
# Two shapes of that hole are checked here, and both come from the same fact - the rule is
# "this layer may not see that package", so the list is only a decision if it covers what
# the layer cannot see:
#
#   1. every member is named by some layer (`cargo deny check` never looks at an unnamed
#      package), and every name is a member;
#   2. every layer names every member it cannot reach. A layer that lists three packages out
#      of twenty-six has no decision about the other twenty-three, and a reversed edge into
#      one of those is accepted by `cargo deny check`. A layer must also *not* name a member
#      it can reach: that edge is legal, and `cargo deny check` would reject the file.
#
# "Can reach" is the transitive closure of the workspace-internal `dependencies`,
# `dev-dependencies` and `build-dependencies` of each member, read from the manifests - which
# is what `cargo deny check` checks against, and why a direct dependency alone is not enough.
#
# `scripts/new-project.sh` writes each new package name into every layer's list, so a
# generated project starts out denied where the others are.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

members="$(
  awk '
    /^members *= *\[/ { inside = 1; next }
    inside && /^\]/ { exit }
    inside && /"/ { gsub(/[",]/, ""); gsub(/^[[:space:]]+|[[:space:]]+$/, ""); if ($0 != "") print }
  ' Cargo.toml
)"

if [[ -z "$members" ]]; then
  echo "error: cannot read the workspace members from Cargo.toml" >&2
  exit 1
fi

# Package name -> manifest, so the dependency graph and the deny lists can be joined by the
# name the layers use.
declare -A manifest_of=()
names=()
for member in $members; do
  manifest="$member/Cargo.toml"
  if [[ ! -f "$manifest" ]]; then
    echo "error: member $member has no Cargo.toml" >&2
    exit 1
  fi
  name="$(awk -F'"' '/^name *=/{print $2; exit}' "$manifest")"
  if [[ -z "$name" ]]; then
    echo "error: cannot read the package name of $manifest" >&2
    exit 1
  fi
  if [[ -n "${manifest_of["$name"]:-}" ]]; then
    echo "error: two members are named $name ($member and ${manifest_of["$name"]})" >&2
    exit 1
  fi
  manifest_of["$name"]="${manifest#"Cargo.toml"}"
  names+=("$name")
done

is_member() {
  local candidate="${1:-}"
  [[ -n "${manifest_of["$candidate"]:-}" ]]
}

# Workspace-internal dependencies of one member: the dependency names it declares, kept only
# where they name another member. `.workspace = true`, `{ workspace = true }` and
# `{ path = ... }` all start the line with the dependency name.
internal_deps() {
  local manifest="$1"
  [[ -n "$manifest" ]] || return 0
  awk '
    /^\[/ {
      in_deps = ($0 ~ /^\[(build-|dev-)?dependencies\]$/)
      next
    }
    in_deps && /^[A-Za-z0-9_-]+[[:space:]]*(\.|=)/ {
      match($0, /^[A-Za-z0-9_-]+/)
      print substr($0, RSTART, RLENGTH)
    }
  ' "$manifest"
}

# Transitive closure of workspace-internal dependencies: the members this package can reach,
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
      while IFS= read -r dep; do
        [[ -n "$dep" ]] || continue
        is_member "$dep" || continue
        [[ -n "${seen["$dep"]:-}" ]] && continue
        seen["$dep"]=1
        next+=("$dep")
      done < <(internal_deps "${manifest_of["$name"]:-}")
    done
    frontier=("${next[@]}")
  done
  printf '%s\n' "${!seen[@]}" | sort
}

# One `layer<TAB>entry` line per `{ name = "..." }` inside a layer's `deny = [...]`.
pairs="$(
  awk '
    /^crates = \[/ { inside = 1; next }
    inside && /^\]/ { exit }
    inside {
      if (match($0, /deny = \[/)) {
        if (match($0, /name = "[^"]*"/)) {
          layer = substr($0, RSTART + 8, RLENGTH - 9)
          print layer "\t" layer
          next
        }
      }
      if (layer != "" && match($0, /name = "[^"]*"/)) {
        print layer "\t" substr($0, RSTART + 8, RLENGTH - 9)
      }
    }
  ' deny.toml
)"

if [[ -z "$pairs" ]]; then
  echo "error: cannot read the [bans] crates lists from deny.toml" >&2
  exit 1
fi

declare -A layers=()
declare -A denied=()
status=0

while IFS=$'\t' read -r layer entry; do
  [[ -n "$layer" ]] || continue
  if [[ "$layer" == "$entry" ]]; then
    layers["$layer"]=1
    continue
  fi
  if ! is_member "$layer"; then
    echo "error: deny.toml has a layer for $layer, which is not a workspace member" >&2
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
  echo "error: deny.toml declares no layer ([bans] crates entries with a deny list)" >&2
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
        echo "error: layer $layer denies $name, which it depends on; cargo deny would reject the edge" >&2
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
  echo "error: deny.toml has no layer entries" >&2
  exit 1
fi

if (( status != 0 )); then
  exit 1
fi

echo "deny.toml: every layer names every workspace member it cannot see"
