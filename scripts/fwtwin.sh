#!/bin/sh
# Real-FAT32 host twin: real FatStorage + StorageWrapper + MountControllerTask +
# TrackCacheTask + MainMenuTask/browser + settings persistence on a mkfs.vfat image.
#   sh scripts/fwtwin.sh
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v mkfs.vfat >/dev/null 2>&1 && [ ! -x /usr/sbin/mkfs.vfat ]; then
    echo "FAIL: mkfs.vfat not found (install dosfstools or set MKFS_VFAT)" >&2
    exit 1
fi

W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT INT TERM
export PICO1541_FWTWIN_DIR="$W"
if [ -z "${MKFS_VFAT:-}" ]; then
    if command -v mkfs.vfat >/dev/null 2>&1; then
        MKFS_VFAT=$(command -v mkfs.vfat)
    else
        MKFS_VFAT=/usr/sbin/mkfs.vfat
    fi
    export MKFS_VFAT
fi

cargo test --package pico1541-manager --test fwtwin_test -- --ignored --nocapture
cargo test --package pico1541-common --test sound_tests test_sound_output_sanity_motor_stepper_and_idle -- --exact
cargo test --package pico1541-emulator --test device_id
echo "FWTWIN PASS"
