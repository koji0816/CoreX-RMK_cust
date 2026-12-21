#!/usr/bin/env python3
"""Create a firmware download with the matching instructions and license notices."""
import json
import re
from pathlib import Path
from urllib.parse import quote, unquote, urlsplit
from zipfile import ZipFile, ZIP_DEFLATED

from verify_release import verify

ROOT = Path(__file__).resolve().parents[1]
manifest = json.loads((ROOT / 'firmware/manifest.json').read_text())
files = []
for image in manifest['images']:
    path = ROOT / 'firmware' / image['filename']
    verify(image, path)
    files.append(path)
files += [ROOT / name for name in ['firmware/manifest.json', 'firmware/SHA256SUMS',
          'README.md', 'docs/usage.md', 'docs/install.md', 'firmware/README.md', 'firmware/rev1.0/README.md', 'firmware/rev1.1/README.md', 'firmware/keymaps/README.md',
          'firmware/keymaps/CoreX-default.vil', 'firmware/keymaps/CoreX-trackpad-default.vil',
          'firmware/keymaps/CoreX-trackpoint-default.vil']]
files += [p for p in (ROOT / 'licenses').rglob('*') if p.is_file()]
included = {path.resolve() for path in files}


def documentation(path):
    # A binary download has no source tree. Keep local guide links and direct
    # development/source references to the public source tree instead.
    def resolve(match):
        label, link = match.groups()
        url = urlsplit(link)
        if url.scheme or url.netloc or not url.path:
            return match.group(0)
        target = (path.parent / unquote(url.path)).resolve()
        relative = target.relative_to(ROOT).as_posix()
        if not target.exists():
            raise ValueError('Broken document link: ' + relative)
        if target in included or (target.is_dir() and any(p.is_relative_to(target) for p in included)):
            return match.group(0)
        kind = 'tree' if target.is_dir() else 'blob'
        address = f'https://github.com/yuchamichami/CoreX-RMK/{kind}/main/{quote(relative)}'
        return f'[{label}]({address}' + (f'#{url.fragment}' if url.fragment else '') + ')'
    return re.sub(r'\[([^\]]+)\]\(([^)]+)\)', resolve, path.read_text())
out = ROOT / 'build/downloads' / f"CoreX-firmware-{manifest['release']}.zip"
out.parent.mkdir(parents=True, exist_ok=True)
with ZipFile(out, 'w', ZIP_DEFLATED) as archive:
    for path in sorted(files):
        if path.suffix == '.md' and (not path.is_relative_to(ROOT / 'licenses') or path.name == 'THIRD_PARTY_NOTICES.md'):
            archive.writestr(path.relative_to(ROOT).as_posix(), documentation(path))
        else:
            archive.write(path, path.relative_to(ROOT))
    archive.writestr('START-HERE.txt', '''CoreX firmware / Cornix TB

まず firmware/README.md で右側の基板を選んでください。
次に左側の基板とモジュールを確認してください。書き込み手順は docs/install.md にあります。
左右ともCoreXの構成（v0.11.18）は実機確認前です。
初期配列に戻す場合は、firmware/keymaps/README.md で右用UF2に合うファイルを選んでください。

ファームのソースコード、ライセンス中の参照ファイル:
https://github.com/yuchamichami/CoreX-RMK
''')
print(out)
