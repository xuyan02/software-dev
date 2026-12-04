#!/bin/sh
set -eu

: "${ANDROID_AVD:=capsule}"

# RAM and GPU mode are not passed here: `Containerfile` writes `hw.ramSize` and
# `hw.gpu.mode` into the AVD's config.ini, and a command-line flag would silently
# override it, so the two places could disagree without any visible signal. The AVD
# config is the single source for the emulator's fixed resources.
exec emulator -avd "$ANDROID_AVD" \
    -no-window \
    -no-audio \
    -no-boot-anim \
    -no-snapshot \
    -accel on \
    -port 5554 \
    -camera-back none \
    -camera-front none \
    -no-metrics
