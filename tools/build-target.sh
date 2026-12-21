#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
[ "$#" -le 1 ] || exit 2
case "${1:-right}" in
  right) exec ./tools/build-modules.sh Right-rev1.0 trackpoint ;;
  *) echo "Usage: ./tools/build-target.sh [right]" >&2; exit 2 ;;
esac
