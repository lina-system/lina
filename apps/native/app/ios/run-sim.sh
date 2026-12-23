#!/bin/sh
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
# Installs the app of build-sim.sh on a booted simulator and starts it. Run from apps/native/:
#   app/ios/run-sim.sh <device> [--conversation <id>]
set -eu

device="${1:?usage: run-sim.sh <device> [--conversation <id>]}"
shift
app="${CARGO_TARGET_DIR:-target}/aarch64-apple-ios-sim/debug/LINA Proto.app"
xcrun simctl bootstatus "$device" -b
xcrun simctl install "$device" "$app"
xcrun simctl launch --terminate-running-process "$device" system.lina.proto.ios "$@"
