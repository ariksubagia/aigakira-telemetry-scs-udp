#!/bin/sh
# Builds the Windows DLL and Linux .so and stages them in dist/ as:
#   dist/aigakira-telemetry-scs-udp.dll
#   dist/aigakira-telemetry-scs-udp.so
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"
cd "$ROOT"

cargo build --release --target x86_64-pc-windows-gnu
cargo build --release

mkdir -p dist
rm -f dist/aigakira_telemetry_ets2_udp.dll dist/aigakira_telemetry_ets2_udp.so
install -m755 target/x86_64-pc-windows-gnu/release/aigakira_telemetry_scs_udp.dll dist/aigakira-telemetry-scs-udp.dll
install -m755 target/release/libaigakira_telemetry_scs_udp.so dist/aigakira-telemetry-scs-udp.so

ls -lh dist/aigakira-telemetry-scs-udp.dll dist/aigakira-telemetry-scs-udp.so
