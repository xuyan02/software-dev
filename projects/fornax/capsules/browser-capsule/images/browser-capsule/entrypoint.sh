#!/bin/sh
set -eu

# This fallback is the image's default viewport; `src/lib.rs` passes the same value with
# `-e BROWSER_CAPSULE_VIEWPORT=...` for a library-created capsule, so the two have to be
# changed together.
: "${BROWSER_CAPSULE_VIEWPORT:=1280x800}"
window_size="$(printf '%s' "$BROWSER_CAPSULE_VIEWPORT" | tr 'x' ',')"

# Port contract with the host library: `src/lib.rs` publishes
# `-p 127.0.0.1:<host_port>:9223`, and Chromium only listens on the container's loopback
# `127.0.0.1:9222`, so this relay is what makes the published port reach it. The number
# 9223 is the container port the host side depends on; changing it here without changing
# `src/lib.rs` makes `wait_for_cdp` time out without a port-mismatch message. The relay is
# also the place a token check belongs (see the crate docs: the CDP port cannot
# authenticate by itself).
socat TCP-LISTEN:9223,fork,reuseaddr TCP:127.0.0.1:9222 &

# No `--remote-allow-origins`: the host-side client (`src/cdp.rs`) connects with
# tokio-tungstenite, which sends no `Origin` header, so Chromium's Origin check does
# not apply to it. A wildcard would instead let a page rendered in this container
# open the DevTools WebSocket from its own origin and drive the browser-level CDP
# (new targets, navigate, evaluate, read cookies) while it is supposed to be
# operated only through the UI API this crate exposes.
exec chromium \
    --headless=new \
    --no-sandbox \
    --disable-gpu \
    --disable-dev-shm-usage \
    --no-first-run \
    --no-default-browser-check \
    --remote-debugging-address=127.0.0.1 \
    --remote-debugging-port=9222 \
    --force-device-scale-factor=1 \
    --user-data-dir=/tmp/chromium \
    --window-size="$window_size" \
    about:blank
