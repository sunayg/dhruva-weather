#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the weather plugin as a WebAssembly component (release, wasm32-wasip2)
# and copies it to <target dir>/plugins/weather.wasm, where the kit tests read
# it. The target dir is $CARGO_TARGET_DIR, or ./target.
# Local runs: JOBS=2 dhruva-build scripts/build-plugin.sh
# Needs: rustup target add wasm32-wasip2
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --target wasm32-wasip2 -p weather-plugin

target="${CARGO_TARGET_DIR:-target}"
mkdir -p "$target/plugins"
cp "$target/wasm32-wasip2/release/weather_plugin.wasm" "$target/plugins/weather.wasm"
echo "built $target/plugins/weather.wasm"
