#!/usr/bin/env bash
#
# Prepare the podman storage the control plane's agentd uses.
#
# `docker compose up` runs agents *inside* the control-plane container through
# rootless podman, so before the first agent starts the two capsule images and
# the `linux-capsule` network have to exist in that container's podman storage.
# The Dockerfile installs podman, uidmap, slirp4netns and fuse-overlayfs and
# writes the subordinate id range; this script produces the images and the
# network. It is idempotent: existing images and networks are reused, and
# FOUNDRY_CAPSULE_REBUILD=1 rebuilds the images.
#
# It is the compose counterpart of `capsules/linux-capsule/install.sh` and
# `deploy/shell/install.sh` (which do the same on a host, plus package
# installation). The repository is mounted read-only at $SRC; every build
# context is assembled under a temporary directory instead of being written
# back into the mount.
set -euo pipefail

SRC="${SRC:-/src/projects/foundry}"
# The repository root, not the foundry directory: `Cargo.lock` lives there (the root
# `Cargo.toml` is the only workspace and `linux-capsule` is one of its members). The compose
# file mounts the repository at /src, so the lock is `/src/Cargo.lock`, not `$SRC/Cargo.lock`.
REPO_ROOT="${REPO_ROOT:-/src}"
SHELL_IMAGE="${FOUNDRY_SHELL_IMAGE:-localhost/foundry-shell:1}"
CAPSULE_IMAGE="${FOUNDRY_DESKTOP_IMAGE:-localhost/linux-capsule:1}"
NETWORK="${FOUNDRY_CAPSULE_NETWORK:-linux-capsule}"
REBUILD="${FOUNDRY_CAPSULE_REBUILD:-0}"
ARCH="${FOUNDRY_ARCH:-arche}"

if ! command -v podman >/dev/null 2>&1; then
    echo "error: podman is not installed in this image; agents cannot start." >&2
    exit 1
fi

echo "==> capsule setup"
echo "    shell image:   $SHELL_IMAGE"
echo "    capsule image: $CAPSULE_IMAGE"
echo "    network:       $NETWORK"

# Rootless podman cannot create a user namespace without a subordinate id
# range; the Dockerfile writes it, so a missing range here means the image was
# built without that step and every `podman run` would fail later.
if ! grep -q "^$(id -un):" /etc/subuid || ! grep -q "^$(id -un):" /etc/subgid; then
    echo "error: no /etc/subuid, /etc/subgid range for $(id -un); rootless podman cannot run." >&2
    exit 1
fi
if ! podman unshare true >/dev/null 2>&1; then
    echo "error: podman cannot create a user namespace (is /dev/fuse mounted and unprivileged userns allowed?)." >&2
    exit 1
fi

# Network.
if podman network exists "$NETWORK" >/dev/null 2>&1; then
    echo "==> network $NETWORK already exists"
else
    podman network create "$NETWORK"
fi
# Podman 3.4.4 writes cniVersion 1.0.0 while the bundled firewall plugin only
# accepts 0.4.0; the first container fails with `CNI network not found`.
NETWORK_FILE="${XDG_CONFIG_HOME:-$HOME/.config}/cni/net.d/${NETWORK}.conflist"
if [ -f "$NETWORK_FILE" ] && grep -q '"cniVersion": "1.0.0"' "$NETWORK_FILE"; then
    sed -i 's/"cniVersion": "1.0.0"/"cniVersion": "0.4.0"/' "$NETWORK_FILE"
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

build_shell_image() {
    # `deploy/shell/Containerfile` copies a prebuilt `arche` from its build
    # context; the runtime image carries the same binary the control plane
    # ships, so the shell never drifts from the server.
    local context="$WORK/shell"
    mkdir -p "$context"
    cp -a "$SRC/deploy/shell/." "$context/"
    install -m 0755 "$(command -v "$ARCH")" "$context/arche"
    podman build -t "$SHELL_IMAGE" "$context"
}

build_capsule_image() {
    # The capsule's Containerfile copies `Cargo.toml`, `Cargo.lock`, `src` and
    # the entrypoint, so the context is assembled here (the repository mount is
    # read-only and has a different layout).
    local context="$WORK/linux-capsule"
    mkdir -p "$context/images/linux-capsule"
    cp "$SRC/capsules/linux-capsule/Cargo.toml" "$context/Cargo.toml"
    # `COPY Cargo.toml Cargo.lock ./` in the Containerfile needs both files in the context,
    # and the lock is the repository's: `$SRC` holds no lock and `cp` under `set -e` stopped
    # the whole `docker compose up` here.
    cp "$REPO_ROOT/Cargo.lock" "$context/Cargo.lock"
    cp -a "$SRC/capsules/linux-capsule/src" "$context/src"
    cp "$SRC/capsules/linux-capsule/images/linux-capsule/Containerfile" \
       "$context/images/linux-capsule/Containerfile"
    cp "$SRC/capsules/linux-capsule/images/linux-capsule/entrypoint.sh" \
       "$context/images/linux-capsule/entrypoint.sh"
    podman build -t "$CAPSULE_IMAGE" -f "$context/images/linux-capsule/Containerfile" "$context"
}

build_if_missing() {
    local image="$1" builder="$2"
    if [ "$REBUILD" = "1" ] || ! podman image exists "$image" >/dev/null 2>&1; then
        echo "==> building $image (the first build downloads base images and compiles)"
        "$builder"
    else
        echo "==> image $image already exists (set FOUNDRY_CAPSULE_REBUILD=1 to rebuild)"
    fi
}

build_if_missing "$CAPSULE_IMAGE" build_capsule_image
build_if_missing "$SHELL_IMAGE" build_shell_image

echo "==> capsule setup complete; agentd can start capsules"
