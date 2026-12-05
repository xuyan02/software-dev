#!/usr/bin/env bash
# Build the image every `shell = true` agent runs in.
#
# The Containerfile copies a prebuilt `arche` into the image, so the binary has
# to be built first (and copied into the build context, which is this
# directory). The tag defaults to `DEFAULT_SHELL_IMAGE`
# (projects/foundry/crates/shared/src/lib.rs); agents fail to start with
# "image ... is missing" when no image carries that tag.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"
IMAGE="${1:-localhost/foundry-shell:1}"
PROFILE="${PROFILE:-release}"
ROOT="$(cd ../../../.. && pwd)"
# cargo puts each profile under `target/<dir>`, where the directory is the
# profile name except for the built-ins: `dev` builds into `debug`, `release`
# into `release`. Anything else (`dist`, `production`) lands in
# `target/<profile>`, so "not release means debug" sent `PROFILE=dist` looking
# for a file the suggested build command creates somewhere else.
case "$PROFILE" in
  dev) ARCH=debug ;;
  release) ARCH=release ;;
  *) ARCH="$PROFILE" ;;
esac

if [ ! -x "$ROOT/target/${ARCH}/arche" ]; then
  echo "error: $ROOT/target/${ARCH}/arche is missing" >&2
  echo "build it first: (cd $ROOT && cargo build --profile $PROFILE -p arche)" >&2
  exit 1
fi

# `arche` is a build artifact and is gitignored; leave no copy behind.
install -m 0755 "$ROOT/target/${ARCH}/arche" ./arche
trap 'rm -f ./arche' EXIT

podman build -t "$IMAGE" .
echo "built $IMAGE"

# `built` only says the layers were accepted. The two things an agent needs
# from this image are the prebuilt `arche` (whose glibc requirement is not
# checked by the build) and a Chromium the harness can launch; both otherwise
# fail on the agent's first tool call. The capsule installers smoke-test their
# images the same way.
if ! podman run --rm "$IMAGE" arche --version >/dev/null; then
  echo "error: arche does not run inside $IMAGE" >&2
  exit 1
fi
if ! podman run --rm "$IMAGE" foundry-browser '[{"type":"goto","url":"about:blank"}]' | grep -q '"screenshots"'; then
  echo "error: foundry-browser cannot launch Chromium inside $IMAGE" >&2
  exit 1
fi

echo "if this is not the default tag, set shell_image = \"$IMAGE\" in ~/.foundry/foundry.toml"
