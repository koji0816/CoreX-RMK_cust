#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
[ "$#" -le 1 ] || exit 2
case "${1:-right}" in
  right) exec ./tools/build-modules.sh Right-rev1.0 trackpad ;;
  left) exec ./tools/build-modules.sh Left-rev1.0 trackpad ;;
  *) echo "Usage: ./tools/build-target.sh [right|left]" >&2; exit 2 ;;
esac
