#!/bin/sh
# Rebuild and compare each dual-CoreX image while its Cargo metadata is current.
set -eu
cd "$(dirname "$0")/.."
build_board() {
    board=$1
    shift
    for module do
        ./tools/build-modules.sh "$board" "$module"
        python3 tools/verify_release.py --require-identical --module-build \
            "build/firmware/CoreX-$board-v0.11.18-$module.uf2"
    done
}
if [ "$#" -eq 0 ]; then
    set -- Left-rev1.0 Right-rev1.0 Right-rev1.1
fi
for target do
    case "$target" in
        Left-rev1.0|Right-rev1.1) build_board "$target" trackball encoder trackpad ;;
        Right-rev1.0) build_board "$target" trackball encoder trackpad trackpoint ;;
        *) echo "Unknown board: $target" >&2; exit 2 ;;
    esac
done
