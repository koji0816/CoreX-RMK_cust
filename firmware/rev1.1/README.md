# 右基板がCoreX Rev1.1の場合

[左がCornix純正](#stock) · [左もCoreX](#pair) · [右基板がRev1.0の方](../rev1.0/)

**右基板の印刷が Rev1.1 であることを確認してください。** 表のリンクからUF2をダウンロードできます。

- トラックボールはPORT 2につなぎます。基板にはんだ付けしたエンコーダーも同じUF2で使えます。
- PORT 1に機器をつなぐ場合は、その機器の行を選びます。トラックボールを併用する場合も、書き込むのは各基板に1ファイルずつです。
- Rev1.1用のトラックポイント版は配布していません。

<a id="stock"></a>

## 左がCornix純正

初回は [左用 UF2（v0.11.14）](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/cornix-left/Cornix-Stock-Left-v0.11.14.uf2) を左側に書き込みます。すでにこの版を使っている場合、左側の更新は不要です。

| 右側で使うモジュール | 右用 Rev1.1 |
| --- | --- |
| トラックボール／はんだ付けエンコーダー | [UF2 · v0.11.16-rc.8](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.1/stock-left/CoreX-Right-rev1.1-v0.11.16-rc.8-trackball.uf2) |
| FPCエンコーダー | [UF2 · v0.11.16](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.1/stock-left/CoreX-Right-rev1.1-v0.11.16-encoder.uf2) |
| トラックパッド | [UF2 · v0.11.16-rc.8](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.1/stock-left/CoreX-Right-rev1.1-v0.11.16-rc.8-trackpad.uf2) |

<a id="pair"></a>

## 左もCoreX Rev1.0

**v0.11.18（実機確認前）** を左右に書き込みます。左右で異なるモジュールを使う場合は、列ごとに該当する行を選んでください。左がCornix純正の場合は[上の表](#stock)を使います。

| モジュール | 左用 Rev1.0 | 右用 Rev1.1 |
| --- | --- | --- |
| トラックボール／はんだ付けエンコーダー | [左用 UF2](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.0/corex-pair/CoreX-Left-rev1.0-v0.11.18-trackball.uf2) | [右用 UF2](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.1/corex-pair/CoreX-Right-rev1.1-v0.11.18-trackball.uf2) |
| FPCエンコーダー | [左用 UF2](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.0/corex-pair/CoreX-Left-rev1.0-v0.11.18-encoder.uf2) | [右用 UF2](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.1/corex-pair/CoreX-Right-rev1.1-v0.11.18-encoder.uf2) |
| トラックパッド | [左用 UF2](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.0/corex-pair/CoreX-Left-rev1.0-v0.11.18-trackpad.uf2) | [右用 UF2](https://raw.githubusercontent.com/yuchamichami/CoreX-RMK/main/firmware/rev1.1/corex-pair/CoreX-Right-rev1.1-v0.11.18-trackpad.uf2) |

左のトラックパッドは、1本指でカーソル移動、タップでクリック、2本指でスクロールが初期設定です。左右を接続してから、右側をUSBでつないで [CoreX Studio](https://corex-studio.pages.dev/) を開いてください。

[書き込みと設定](../../docs/install.md) · [基板を選び直す](../)
