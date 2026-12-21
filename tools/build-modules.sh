#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export COREX_MODULES=1 COREX_RAYTAC_APP_BASE=0x26000 COREX_FIRMWARE_VERSION=0.11.17
export COREX_LABEL="${1:?Left-rev1.0, Right-rev1.0 or Right-rev1.1}"
export COREX_MODULE="${2:?trackball, encoder, trackpad or trackpoint}"
[ "$#" -eq 2 ] || exit 2
case "$1/$2" in
  Right-rev1.0/trackpoint|*/trackball|*/encoder|*/trackpad) ;;
  *) echo "Unsupported module for this board" >&2; exit 2 ;;
esac
case "$1" in
  Left-rev1.0) side=left; COREX_BOARD=raytac-l-rev1 ;;
  Right-rev1.0) side=right; COREX_BOARD=raytac-r-a14
    if [ "$2" = encoder ]; then COREX_BOARD=encoder-fpc-port1; fi ;;
  Right-rev1.1) side=right; COREX_BOARD=minew-r-rev1_1
    if [ "$2" = encoder ]; then COREX_BOARD=minew-encoder-fpc-port1; fi ;;
  *) exit 2 ;;
esac
export COREX_BOARD
export CARGO_TARGET_DIR="$PWD/build/target/$side"
exec tools/build-board.sh "$side"
