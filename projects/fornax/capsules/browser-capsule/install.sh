#!/usr/bin/env bash
#
# One-time host setup for the browser-capsule library.
#
# Run as your normal user (not root). It uses sudo only for package
# installation and /etc/subuid updates. It is idempotent.
set -euo pipefail
cd "$(dirname "$0")"

# Must stay equal to `DEFAULT_IMAGE` in `src/lib.rs`: the crate cannot read this script, so
# the two literals are bound by this comment only.
DEFAULT_IMAGE="localhost/browser-capsule:1"
IMAGE="${IMAGE:-$DEFAULT_IMAGE}"
REBUILD=0
SKIP_PACKAGES=0
SKIP_IMAGE=0
SKIP_SMOKE=0
ENABLE_LINGER=0
# Readiness bound for the smoke test. Must not be shorter than the library's own
# STARTUP_TIMEOUT (30 s, src/lib.rs): the smoke test answers
# "can this capsule work", not "can it work within 15 s".
SMOKE_READY_SECONDS="${SMOKE_READY_SECONDS:-35}"
TMP_DIR="$(mktemp -d)"
SMOKE_CONTAINERS=()
cleanup() {
    for container in "${SMOKE_CONTAINERS[@]}"; do
        podman rm -f "$container" >/dev/null 2>&1 || true
    done
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

usage() {
    cat <<EOF
Usage: ./install.sh [options]

  --image NAME        Browser image tag (default: $DEFAULT_IMAGE)
  --rebuild           Rebuild the image even if it exists
  --skip-packages     Do not install Podman/uidmap
  --skip-image        Do not build the browser image
  --skip-smoke        Do not run the container smoke test
  --linger            Enable systemd lingering for this user
  -h, --help          Show this help

Environment:
  SMOKE_READY_SECONDS=35
                      Readiness bound for the smoke test; at least the library's
                      STARTUP_TIMEOUT (30 s)
  BASE_IMAGE=...      Debian base image; use a registry mirror if Docker Hub is unreachable
  DEBIAN_MIRROR=...   Debian apt mirror host (default: deb.debian.org)
  IMAGE=...           Output image tag (default: $DEFAULT_IMAGE)
EOF
}

require_value() {
    if [[ $# -lt 2 || -z "${2:-}" ]]; then
        echo "option $1 requires a value" >&2
        usage >&2
        exit 2
    fi
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --image) require_value "$@"; IMAGE="$2"; shift 2 ;;
        --rebuild) REBUILD=1; shift ;;
        --skip-packages) SKIP_PACKAGES=1; shift ;;
        --skip-image) SKIP_IMAGE=1; shift ;;
        --skip-smoke) SKIP_SMOKE=1; shift ;;
        --linger) ENABLE_LINGER=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [[ "$(id -u)" -eq 0 ]]; then
    echo "Run install.sh as your normal user, not root. It will use sudo where needed." >&2
    exit 1
fi

USER_NAME="$(id -un)"

echo "==> browser-capsule host setup"
echo "    user:    $USER_NAME"
echo "    image:   $IMAGE"

if ! command -v sudo >/dev/null 2>&1; then
    echo "sudo is required." >&2
    exit 1
fi
sudo -v

if [[ "$SKIP_PACKAGES" -eq 0 ]]; then
    if command -v apt-get >/dev/null 2>&1; then
        echo "==> installing Podman packages"
        sudo apt-get update
        sudo apt-get install -y podman uidmap slirp4netns fuse-overlayfs
        for optional in containernetworking-plugins passt netavark aardvark-dns; do
            if apt-cache show "$optional" >/dev/null 2>&1; then
                sudo apt-get install -y "$optional"
            fi
        done
    elif command -v dnf >/dev/null 2>&1; then
        echo "==> installing Podman packages"
        sudo dnf install -y podman shadow-utils
    else
        echo "Unsupported package manager. Install podman and uidmap manually." >&2
        exit 1
    fi
else
    echo "==> skipping package installation"
fi

if ! command -v podman >/dev/null 2>&1; then
    echo "podman was not found after installation." >&2
    exit 1
fi

has_subid() {
    local file="$1"
    local user="$2"
    [[ -f "$file" ]] && awk -F: -v u="$user" '$1 == u { found = 1 } END { exit !found }' "$file"
}

next_subid_start() {
    local start
    start="$(awk -F: 'BEGIN { max = 100000 } { end = $2 + $3; if (end > max) max = end } END { print max }' \
        /etc/subuid /etc/subgid 2>/dev/null || true)"
    [[ -n "$start" ]] || start=100000
    printf '%s\n' "$start"
}

configure_subids() {
    local user="$1"
    local need_uid=1
    local need_gid=1
    if has_subid /etc/subuid "$user"; then need_uid=0; fi
    if has_subid /etc/subgid "$user"; then need_gid=0; fi
    if [[ "$need_uid" -eq 0 && "$need_gid" -eq 0 ]]; then
        echo "==> subuid/subgid already configured for $user"
        return
    fi
    [[ -e /etc/subuid ]] || sudo touch /etc/subuid
    [[ -e /etc/subgid ]] || sudo touch /etc/subgid
    local start end
    start="$(next_subid_start)"
    end=$((start + 65535))
    if ! [[ "$start" =~ ^[0-9]+$ ]] || (( start < 100000 )); then
        echo "refusing to allocate a suspicious subuid range: $start" >&2
        exit 1
    fi
    echo "==> configuring subuid/subgid for $user: ${start}-${end}"
    local args=()
    if [[ "$need_uid" -eq 1 ]]; then args+=(--add-subuids "${start}-${end}"); fi
    if [[ "$need_gid" -eq 1 ]]; then args+=(--add-subgids "${start}-${end}"); fi
    if ! sudo usermod "${args[@]}" "$user"; then
        cat >&2 <<EOF
Could not update subordinate IDs automatically. Add them manually:

  echo "$user:$start:65536" | sudo tee -a /etc/subuid
  echo "$user:$start:65536" | sudo tee -a /etc/subgid
  podman system migrate

EOF
        exit 1
    fi
}

configure_subids "$USER_NAME"
echo "==> applying mappings (podman system migrate)"
podman system migrate || true

echo "==> verifying rootless Podman"
ROOTLESS="$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null || true)"
if [[ "$ROOTLESS" != "true" ]]; then
    echo "Podman is not running rootless. Diagnostics:" >&2
    podman info >&2 || true
    exit 1
fi
if ! podman unshare cat /proc/self/uid_map >/dev/null 2>&1; then
    echo "podman unshare failed. Check /etc/subuid, /etc/subgid and newuidmap/newgidmap." >&2
    podman unshare cat /proc/self/uid_map >&2 || true
    exit 1
fi
echo "    $(podman --version)"
echo "    rootless: true"

if [[ "$SKIP_IMAGE" -eq 0 ]]; then
    if [[ "$REBUILD" -eq 1 ]] || ! podman image exists "$IMAGE" >/dev/null 2>&1; then
        echo "==> building $IMAGE"
        echo "    (the first build downloads Debian and Chromium packages)"
        # Script-level state uses upper-case names (`IMAGE`, `ROOTLESS`, `PORT`, ...), so a
        # `local`-style lower-case name here read like a function variable while living for
        # the whole run.
        BUILD_ARGS=()
        if [[ -n "${BASE_IMAGE:-}" ]]; then
            BUILD_ARGS+=(--build-arg "BASE_IMAGE=$BASE_IMAGE")
        fi
        if [[ -n "${DEBIAN_MIRROR:-}" ]]; then
            BUILD_ARGS+=(--build-arg "DEBIAN_MIRROR=$DEBIAN_MIRROR")
        fi
        podman build "${BUILD_ARGS[@]}" \
            -t "$IMAGE" \
            -f images/browser-capsule/Containerfile \
            .
    else
        echo "==> image $IMAGE already exists (use --rebuild to rebuild)"
    fi
else
    echo "==> skipping image build"
fi

if [[ "$SKIP_SMOKE" -eq 0 ]]; then
    if ! podman image exists "$IMAGE" >/dev/null 2>&1; then
        echo "==> skipping smoke test: image $IMAGE is missing"
    elif ! command -v curl >/dev/null 2>&1; then
        echo "==> skipping smoke test: curl not found"
    elif ! command -v python3 >/dev/null 2>&1; then
        echo "==> skipping smoke test: python3 not found"
    else
        PORT="$(python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
)"
        NAME="browser-capsule-smoke-$$"
        echo "==> smoke test on 127.0.0.1:$PORT"
        # Same shape as BrowserCapsule::create: the limits the library always passes are part
        # of what this script has to verify. A rootless host without delegated cpu/memory/pids
        # controllers passes every flag below *except* these three, and the first real
        # `create()` then fails inside podman with a cgroup error instead of here.
        CID="$(podman run -d --rm --name "$NAME" \
            --cap-drop ALL \
            --security-opt no-new-privileges \
            --pids-limit 512 \
            --memory 2048m \
            --cpus 2 \
            --shm-size 1g \
            --tmpfs /tmp:rw,size=256m \
            --tmpfs /run:rw,size=64m \
            -p "127.0.0.1:${PORT}:9223" \
            "$IMAGE")"
        SMOKE_CONTAINERS+=("$CID")
        READY=0
        # Same readiness bound as BrowserCapsule::create (STARTUP_TIMEOUT = 30s in
        # src/lib.rs), not a shorter one: a first boot on a cold host has to create the
        # Chromium profile, build the font cache and load fonts-noto-cjk under 2 CPUs.
        # A window shorter than the library's would fail here on hosts where create()
        # succeeds, and "install.sh failed" would stop meaning "the capsule is unusable".
        for _ in $(seq 1 "$((SMOKE_READY_SECONDS * 10))"); do
            if curl -fsS --max-time 1 "http://127.0.0.1:${PORT}/json/version" >/dev/null 2>&1; then
                READY=1
                break
            fi
            sleep 0.1
        done
        if [[ "$READY" -eq 1 ]]; then
            echo "    CDP endpoint OK"
        else
            echo "    CDP endpoint did not become ready; logs:" >&2
            podman logs "$CID" >&2 || true
            exit 1
        fi
        podman rm -f "$CID" >/dev/null 2>&1 || true
    fi
fi

if [[ "$ENABLE_LINGER" -eq 1 ]]; then
    echo "==> enabling systemd lingering for $USER_NAME"
    sudo loginctl enable-linger "$USER_NAME"
fi

cat <<EOF

==> done

Next steps:
  cargo run --bin browsercapsule -- demo --url https://example.com
  cargo run --bin browsercapsule -- demo --image "$IMAGE"    # this image tag

The demo creates a browser container, navigates to the page, sends input, and
removes the container. It saves two screenshots named
browser-capsule-before-<pid>-<nanos>.png and browser-capsule-after-<pid>-<nanos>.png
in the OS temp directory unless --out-dir names another one, and neither
overwrites an existing file. The library entry point is
browser_capsule::BrowserCapsule::create; `demo --image <tag>` and
create_with_image(<tag>) use the tag built by this run.

EOF
if [[ "$IMAGE" != "$DEFAULT_IMAGE" ]]; then
    cat <<EOF
This run built the image tag $IMAGE, not the library default $DEFAULT_IMAGE.
Start the capsule from that tag with
  cargo run --bin browsercapsule -- demo --image "$IMAGE"
or browser_capsule::BrowserCapsule::create_with_image("$IMAGE") - create() uses the
default tag and will report the image as missing.
EOF
fi
