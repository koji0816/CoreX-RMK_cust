#!/usr/bin/env python3
"""Check all CoreX distribution UF2s without accessing any device."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import lzma
from configuration_contract import configuration_contract


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify(image, path):
    raw = path.read_bytes()
    require(hashlib.sha256(raw).hexdigest() == image['uf2_sha256'], 'UF2 SHA-256 mismatch')
    require(len(raw) > 0 and len(raw) % 512 == 0, 'Invalid UF2 length')
    targets = {'right': (0x26000, 0xB0000), 'left': (0x1000, 0xA0000),
               'minew-right-26000': (0x26000, 0xB0000),
               'raytac-right-26000': (0x26000, 0xB0000),
               'raytac-right-27000': (0x27000, 0xB0000),
               'raytac-left-26000': (0x26000, 0xA0000),
               'raytac-left-27000': (0x27000, 0xA0000)}
    require(image['side'] in targets, 'Unknown firmware target')
    base, limit = targets[image['side']]
    count = len(raw) // 512
    require(base + count * 256 <= limit, 'Application overlaps protected flash')
    parts = []
    for index in range(count):
        block = raw[index * 512:(index + 1) * 512]
        expected = (0x0A324655, 0x9E5D5157, 0x2000,
                    base + index * 256, 256, index, count, 0xADA52840)
        require(struct.unpack_from('<8I', block) == expected, 'UF2 block header mismatch')
        require(struct.unpack_from('<I', block, 508)[0] == 0x0AB16F30, 'UF2 end marker mismatch')
        parts.append(block[32:288])
    payload = b''.join(parts)
    binary = payload[:image['binary_bytes']]
    require(not any(payload[image['binary_bytes']:]), 'Unexpected nonzero UF2 padding')
    require(hashlib.sha256(binary).hexdigest() == image['binary_sha256'], 'Binary SHA-256 mismatch')
    stack, reset = struct.unpack_from('<II', binary)
    require(0x20000008 <= stack <= 0x20040000 and stack % 8 == 0, 'Invalid RAM vector')
    require(reset & 1 and base <= (reset & ~1) < base + len(binary), 'Invalid reset vector')
    for pattern in [b'/Users/', b'/home/', b'/Volumes/', b'\\Users\\']:
        require(pattern not in payload, 'Private build path found in firmware payload')
    return binary


def verify_rebuilt_schema(root, target, manifest, required=False):
    build_dir = target / 'thumbv7em-none-eabihf/release/build'
    metadata_files = [p for p in build_dir.glob('rmk-*/output')
                      if re.fullmatch(r'rmk-[0-9a-f]+', p.parent.name)]
    constants_files = list(build_dir.glob('rmk-types-*/out/constants.rs'))
    if not metadata_files or not constants_files:
        require(not required, 'Missing rebuilt storage metadata; use --target-dir for the build cache')
        print('SKIP rebuilt schema: Cargo metadata unavailable (use --target-dir for an external cache)')
        return
    metadata = max(metadata_files, key=lambda p: p.stat().st_mtime).read_text()
    constants = max(constants_files, key=lambda p: p.stat().st_mtime).read_text()
    commit = re.search(r'^cargo:rustc-env=RMK_COMMIT=(.*)$', metadata, re.M)
    features = re.search(r'^cargo:rustc-env=RMK_FEATURES=(.*)$', metadata, re.M)
    require(commit is not None and features is not None, 'Missing RMK build metadata')
    require(commit.group(1) == manifest['rmk_base_commit'], 'Rebuilt RMK commit changed the schema')
    require(features.group(1) == manifest['rmk_features'], 'Rebuilt RMK features changed the schema')
    cargo = (root / 'source/corex-rmk-upstream/rmk/Cargo.toml').read_text()
    version = re.search(r'^version = "([^"]+)"$', cargo, re.M)
    require(version is not None, 'Missing RMK version')
    framing = b''
    for name in ['MACRO_SPACE_SIZE', 'COMBO_SIZE', 'MORSE_SIZE']:
        value = re.search(r'pub const ' + name + r': usize = (\d+);', constants)
        require(value is not None, 'Missing storage capacity: ' + name)
        framing += struct.pack('<I', int(value.group(1)))
    value = 0x811C9DC5
    for byte in version.group(1).encode() + commit.group(1).encode() + features.group(1).encode() + framing:
        value = ((value ^ byte) * 0x01000193) & 0xFFFFFFFF
    require(value == int(manifest['storage_schema_hash'], 16), 'Rebuilt storage schema mismatch')
    print('PASS rebuilt storage schema: 0x%08X' % value)


def verify_modules(root, dist, manifest, sums, args):
    require(not (root / 'studio').exists(), 'Studio source belongs in its private repository')
    expected = {('Cornix', 'stock-left', 'left', 'common')}
    for rev in ('rev1.0', 'rev1.1'):
        for module in ('trackball', 'encoder', 'trackpad', 'trackpoint'):
            if module == 'trackpoint' and rev == 'rev1.1':
                continue
            for assembly in ('stock-left', 'corex-pair'):
                target = 'minew-right-26000' if rev == 'rev1.1' else 'raytac-right-26000'
                expected.add((rev, assembly, target, module))
            if rev == 'rev1.0' and module != 'trackpoint':
                expected.add((rev, 'corex-pair', 'raytac-left-26000', module))
    paths = {str(p.relative_to(dist)) for p in dist.rglob('*.uf2') if 'archive' not in p.relative_to(dist).parts}
    require(len(paths) == len(manifest['images']) == len(expected) and paths == set(sums),
            'Distribution file list mismatch')
    builds = {p.name: p for p in args.module_build or []}
    require(len(builds) == len(args.module_build or []), 'Duplicate rebuild request')
    checked = 0
    for image in manifest['images']:
        rev, assembly, side, module = variant = tuple(image[k] for k in ('revision', 'assembly', 'side', 'module'))
        require(variant in expected, 'Unexpected or duplicate target: ' + str(variant))
        expected.remove(variant)
        name, version = image['filename'], image['application_version']
        half = 'Right' if 'right' in side else 'Left'
        filename = (f'cornix-left/Cornix-Stock-Left-v{version}.uf2' if side == 'left' else
                    f'{rev}/{assembly}/CoreX-{half}-{rev}-v{version}-{module}.uf2')
        require(name == filename and sums.get(name) == image['uf2_sha256'], 'Wrong path or checksum: ' + name)
        if args.side not in ('both', side):
            continue
        binary = verify(image, dist / name)
        if half == 'Right':
            verify_identity(binary, module, assembly, version)
        print('PASS distribution ' + name)
        checked += 1
        if assembly != 'corex-pair':
            continue
        path = builds.pop(Path(name).name, None)
        if path is None and (args.rebuilt or (args.require_identical and not args.module_build)):
            path = root / 'build/firmware' / Path(name).name
        if path is None:
            continue
        data = path.with_suffix('.bin').read_bytes()
        rebuilt = dict(image, binary_bytes=len(data), binary_sha256=hashlib.sha256(data).hexdigest(),
                       uf2_sha256=hashlib.sha256(path.read_bytes()).hexdigest())
        verify(rebuilt, path)
        if half == 'Right':
            verify_identity(data, module, assembly, version)
        if args.require_identical:
            require(rebuilt['uf2_sha256'] == image['uf2_sha256'] and data == binary,
                    f"Nonidentical rebuild: {name} (UF2 {rebuilt['uf2_sha256']}, expected {image['uf2_sha256']})")
        verify_rebuilt_schema(root, (args.target_dir or root / 'build/target') / half.lower(), manifest, required=True)
        print('PASS module build ' + path.name)
    require(checked and not builds and not expected, 'Unmatched side, module or rebuild')


def verify_identity(binary, module, assembly, version):
    uid = {'trackpad': b'CoreXP81', 'trackpoint': b'CoreXTP1'}.get(module, b'CoreXRY1')
    require(uid in binary, 'Unexpected Vial ID')
    if assembly == 'corex-pair':
        major, minor, patch = map(int, version.split('.'))
        via_version = str((major << 16) | (minor << 8) | patch).encode('ascii')
        require(via_version in binary, 'Missing paired firmware version')
    offset = binary.index(b'\xfd7zXZ\0')
    decoder = lzma.LZMADecompressor()
    decoder.decompress(binary[offset:])
    require(decoder.eof, 'Incomplete Vial data')
    definition = binary[offset:len(binary) - len(decoder.unused_data)]
    expected = ('86ad36c0377a96c2acaa0045da3ef2961e02c29e04fe31177278ff117056818b' if module == 'trackpoint'
                else 'c07519690d5c9ae5d41496d3b2f4046962259de8b169f5bacb3e755245f26a49')
    require(hashlib.sha256(definition).hexdigest() == expected, 'Unexpected Vial definition')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--side', choices=['minew-right-26000', 'raytac-right-26000', 'raytac-right-27000', 'raytac-left-26000', 'raytac-left-27000', 'left', 'both'], default='both',
                        help='side to verify (default: both)')
    parser.add_argument('--rebuilt', action='store_true', help='also validate build/firmware structure, bounds, paths and available schema metadata')
    parser.add_argument('--require-identical', action='store_true', help='check exact bytes for all paired images, or only the files named by --module-build')
    parser.add_argument('--target-dir', type=Path, help='Cargo target cache for checking rebuilt schema')
    parser.add_argument('--development', action='store_true', help='check the legacy five-image development package')
    parser.add_argument('--module-build', type=Path, action='append', help='also verify a rebuilt CoreX pair UF2 and its .bin')
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    dist = root / ('build/development' if args.development else 'firmware')
    manifest = json.loads((dist / 'manifest.json').read_text())
    sums = dict(line.split(None, 1)[::-1] for line in (dist / 'SHA256SUMS').read_text().splitlines())
    try:
        if not args.development:
            verify_modules(root, dist, manifest, sums, args)
            return
        require(not args.module_build, 'Use --module-build separately from --development')
        require('configuration_profile' in manifest, 'Missing public configuration identity')
        require(not (root / 'studio').exists(), 'Studio source belongs in its private repository')
        require(len(manifest['images']) == 5 and {image['side'] for image in manifest['images']} == {'left', 'raytac-right-26000', 'raytac-right-27000', 'raytac-left-26000', 'raytac-left-27000'}, 'Missing or duplicate board variant')
        for image in manifest['images']:
            if args.side != 'both' and image['side'] != args.side:
                continue
            require(sums.get(image['filename']) == image['uf2_sha256'], 'Checksum manifest mismatch')
            binary = verify(image, dist / image['filename'])
            if image['side'].startswith('raytac-right'):
                offset = binary.find(b'\xfd7zXZ\0')
                require(offset >= 0, 'Missing compressed configuration definition')
                decoder = lzma.LZMADecompressor()
                decoder.decompress(binary[offset:])
                require(decoder.eof, 'Incomplete configuration definition')
                definition = binary[offset:len(binary) - len(decoder.unused_data)]
                require(configuration_contract(definition, b'CoreXRY1') == manifest['configuration_profile'],
                        'Manifest configuration identity differs from firmware')
            print('PASS distribution ' + image['side'] + ': ' + image['filename'])
            if args.rebuilt or args.require_identical:
                rebuilt_path = root / 'build/firmware' / image['filename']
                rebuilt_bin = root / 'build/firmware' / Path(image['filename']).with_suffix('.bin')
                rebuilt = dict(image, binary_bytes=rebuilt_bin.stat().st_size,
                               binary_sha256=hashlib.sha256(rebuilt_bin.read_bytes()).hexdigest(),
                               uf2_sha256=hashlib.sha256(rebuilt_path.read_bytes()).hexdigest())
                verify(rebuilt, rebuilt_path)
                same = rebuilt['uf2_sha256'] == image['uf2_sha256']
                print('PASS rebuilt ' + image['side'] + ' structure/range/privacy; distribution hash ' +
                      ('matches' if same else 'differs (checkout/toolchain metadata may change layout)'))
                if args.require_identical:
                    require(same, 'Rebuilt image is not byte-identical to the distribution')
        if args.rebuilt or args.require_identical:
            target = args.target_dir or Path(os.environ.get('CARGO_TARGET_DIR', str(root / 'build/target')))
            for half in ['right', 'left', 'stock-left']:
                verify_rebuilt_schema(root, target / half, manifest, required=args.require_identical)
    except (ValueError, OSError) as error:
        parser.exit(1, 'FAIL: ' + str(error) + '\n')


if __name__ == '__main__':
    main()
