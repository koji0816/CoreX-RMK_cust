#!/usr/bin/env python3
"""Generate Vial presets by the right half's firmware identity."""
import argparse
import copy
import json
import re
import tomllib
from pathlib import Path

from default_keymap import generate, rmk_action
from verify_release import verify

ROOT = Path(__file__).resolve().parents[1]
BOARD = ROOT / 'source/corex-rmk-pair/right'
DIST = ROOT / 'firmware'
PRESETS = {
    'CoreX-default.vil': (b'CoreXRY1', ('trackball', 'encoder')),
    'CoreX-trackpad-default.vil': (b'CoreXP81', ('trackpad',)),
    'CoreX-trackpoint-default.vil': (b'CoreXTP1', ('trackpoint',)),
}


def positions(config):
    cells = [tuple(map(int, cell)) for cell in re.findall(r'\((\d+),(\d+)(?:,[RL*])?\)', config['layout']['map'])]
    if len(cells) != 56 or set(cells) != {(r, c) for r in range(8) for c in range(7)}:
        raise ValueError('Invalid physical matrix mapping')
    return cells


def generate_corex():
    source = generate()
    result = copy.deepcopy(source)
    old = positions(tomllib.loads((BOARD / 'keyboard.toml').read_text()))
    new = positions(tomllib.loads((BOARD / 'keyboard-raytac.toml').read_text()))
    for layer, keys in enumerate(source['layout']):
        for (r, c), (nr, nc) in zip(old, new):
            result['layout'][layer][nr][nc] = keys[r][c]
    result['uid'] = int.from_bytes(PRESETS['CoreX-default.vil'][0], 'little')

    # Sharing a layout across UIDs is safe only while all four production
    # matrix definitions yield the same key and encoder assignments.
    for name in ('raytac', 'raytac-encoder', 'minew', 'minew-encoder'):
        config = tomllib.loads((BOARD / f'keyboard-{name}.toml').read_text())
        order = positions(config)
        if config['keymap']['layers'] != len(result['layout']):
            raise ValueError(f'{name}: layer count changed')
        for layer, (keys, encoders, defaults) in enumerate(zip(
                result['layout'], result['encoder_layout'], config['keymap']['layer'], strict=True)):
            actions = [rmk_action(keys[r][c]) for r, c in order]
            # Vial stores CCW then CW, and RMK stores CW then CCW.
            turns = [[rmk_action(cw), rmk_action(ccw)] for ccw, cw in encoders]
            if actions != defaults['keys'].split() or turns != defaults['encoders']:
                raise ValueError(f'{name}: preset differs from firmware defaults on layer {layer}')
    return result


def check_uids():
    expected = {module: uid for uid, modules in PRESETS.values() for module in modules}
    checked = set()
    manifest = json.loads((DIST / 'manifest.json').read_text())
    for image in manifest['images']:
        if 'right' not in image['side']:
            continue
        binary = verify(image, DIST / image['filename'])
        matches = [uid for uid, _ in PRESETS.values() if uid in binary]
        if matches != [expected[image['module']]]:
            raise ValueError(f"Vial preset UID mismatch for {image['filename']}")
        checked.add(image['module'])
    if checked != expected.keys():
        raise ValueError('Missing right firmware for a preset')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    preset = generate_corex()
    if args.check:
        check_uids()
    for name, (uid, _) in PRESETS.items():
        path = DIST / 'keymaps' / name
        preset['uid'] = int.from_bytes(uid, 'little')
        text = json.dumps(preset, ensure_ascii=False, indent=2) + '\n'
        if args.check:
            if not path.is_file() or path.read_text() != text:
                parser.exit(1, f'{name} differs. Run python3 tools/corex_defaults.py\n')
        else:
            path.write_text(text)
        print(f"{'PASS' if args.check else 'Generated'} {name} ({uid.decode()})")


if __name__ == '__main__':
    main()
