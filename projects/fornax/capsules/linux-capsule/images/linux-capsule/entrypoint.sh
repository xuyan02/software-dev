#!/bin/sh
set -eu

mode="${LINUX_CAPSULE_MODE:-desktop}"
case "$mode" in
    desktop | headless) ;;
    *)
        echo "unknown LINUX_CAPSULE_MODE: $mode" >&2
        exit 1
        ;;
esac

# The host waits for this capsule with its own `startup_timeout` (`LinuxCapsuleSpec`) and
# passes the same budget here, so the container does not give up on its desktop before - or
# long after - the host stops waiting for it.
startup_timeout="${LINUX_CAPSULE_STARTUP_TIMEOUT:-30}"
case "$startup_timeout" in
    '' | *[!0-9]*)
        echo "LINUX_CAPSULE_STARTUP_TIMEOUT must be a whole number of seconds: $startup_timeout" >&2
        exit 1
        ;;
esac

sidecar_pid=""
xvfb_pid=""
if [ "$mode" = "desktop" ]; then
    : "${DISPLAY:=:99}"
    : "${LINUX_CAPSULE_SCREEN:=1280x800x24}"

    Xvfb "$DISPLAY" -screen 0 "$LINUX_CAPSULE_SCREEN" -nolisten tcp &
    xvfb_pid=$!

    socket="/tmp/.X11-unix/X${DISPLAY#:}"
    attempts=$((startup_timeout * 10))
    i=0
    while [ ! -S "$socket" ] && [ "$i" -lt "$attempts" ]; do
        i=$((i + 1))
        sleep 0.1
    done
    if [ ! -S "$socket" ]; then
        echo "Xvfb did not create $socket within ${startup_timeout}s" >&2
        kill "$xvfb_pid" 2>/dev/null || true
        exit 1
    fi

    openbox >/dev/null 2>&1 &
    linux-capsule-sidecar &
    sidecar_pid=$!
fi

if [ "$#" -eq 0 ]; then
    if [ -n "$sidecar_pid" ]; then
        # No app supplied: keep the desktop capsule alive for the sidecar.
        wait "$sidecar_pid"
        exit $?
    fi
    exec sleep infinity
fi

stop_all() {
    kill -TERM "$app_pid" 2>/dev/null || true
    if [ -n "$sidecar_pid" ]; then
        kill -TERM "$sidecar_pid" 2>/dev/null || true
    fi
    if [ -n "$xvfb_pid" ]; then
        kill -TERM "$xvfb_pid" 2>/dev/null || true
    fi
}

"$@" &
app_pid=$!
trap 'stop_all; exit 143' TERM INT

# The container lives as long as the app and, in desktop mode, the sidecar. `exec "$@"` left
# the sidecar unsupervised: it could die after `create()` returned, and the capsule kept
# running with a screenshot/input endpoint that no longer answered and nothing to notice it.
while :; do
    if ! kill -0 "$app_pid" 2>/dev/null; then
        status=0
        wait "$app_pid" || status=$?
        exit "$status"
    fi
    if [ -n "$sidecar_pid" ] && ! kill -0 "$sidecar_pid" 2>/dev/null; then
        echo "linux-capsule-sidecar exited; stopping the capsule" >&2
        stop_all
        exit 1
    fi
    sleep 1
done
