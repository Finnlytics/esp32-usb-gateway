#!/usr/bin/env bash
# Build the firmware and copy the merged image (bootloader, partitions, app) to
# firmware/dist, where the desktop app picks it up.
#   ./firmware/build.sh            build only
#   ./firmware/build.sh --upload /dev/cu.usbserial-XXXX   build and flash
set -euo pipefail
cd "$(dirname "$0")"
FQBN="esp32:esp32:esp32:PartitionScheme=huge_app"
arduino-cli compile --fqbn "$FQBN" --output-dir build esp32-usb-gateway
mkdir -p dist
cp build/esp32-usb-gateway.ino.merged.bin dist/esp32-usb-gateway.bin
echo "dist/esp32-usb-gateway.bin"
if [[ "${1:-}" == "--upload" ]]; then
  arduino-cli upload --fqbn "$FQBN" --input-dir build -p "$2" esp32-usb-gateway
fi
