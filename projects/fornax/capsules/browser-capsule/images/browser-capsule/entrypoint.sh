#!/bin/sh
set -eu

: "${BROWSER_CAPSULE_VIEWPORT:=1280x800}"
window_size="$(printf '%s' "$BROWSER_CAPSULE_VIEWPORT" | tr 'x' ',')"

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
