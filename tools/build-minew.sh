#!/bin/sh
# Minew rev1.1 right, dual PAW3222 or PORT1 FPC encoder + PORT2 PAW3222. Build only; never flashes or publishes.
set -eu
COREX_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
COREX_VARIANT=${1:-both}
case "$COREX_VARIANT" in s140v6|s140v7|both) ;; *) echo 'Usage: ./tools/build-minew.sh [s140v6|s140v7|both] [trackball|encoder-fpc]' >&2; exit 2 ;; esac
case "${2:-trackball}" in
    trackball) COREX_MINEW_BOARD=minew-r-rev1_1 ;;
    encoder-fpc) COREX_MINEW_BOARD=minew-encoder-fpc-port1 ;;
    *) echo 'Choose trackball or encoder-fpc' >&2; exit 2 ;;
esac
unset KEYBOARD_TOML_PATH
for COREX_SD in s140v6 s140v7; do
    if [ "$COREX_VARIANT" != both ] && [ "$COREX_VARIANT" != "$COREX_SD" ]; then continue; fi
    case "$COREX_SD" in s140v6) COREX_BASE=0x26000 ;; s140v7) COREX_BASE=0x27000 ;; esac
    COREX_BOARD="$COREX_MINEW_BOARD" COREX_RAYTAC_APP_BASE="$COREX_BASE" \
        CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$COREX_ROOT/build/target/minew-right}" \
        "$COREX_ROOT/tools/build-board.sh" right
done
