#!/bin/bash

set -o errexit
set -o nounset
set -o pipefail
readonly TARGET_HOST="${TARGET_HOST:-pi@raspberrypi}"
readonly TARGET_PATH="${TARGET_PATH:-/home/pi/vcp}"
readonly SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly TARGET=arm-unknown-linux-musleabihf

cd "$SCRIPT_DIR/vcp"
cross build --locked --release --target "$TARGET"
scp "target/$TARGET/release/vcp" "$TARGET_HOST:$TARGET_PATH"
echo "Uploaded to $TARGET_HOST:$TARGET_PATH (service installation is documented in README.md)"