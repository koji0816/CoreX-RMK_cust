# ファーム移植用の回路図

ZMKへの移植やRMKのカスタマイズに使う信号だけを、KiCadの配線から抜き出しました。各ページにキー行列、LED、エンコーダー、6ピン端子の回路図とZMKの設定例があります。

| 基板 | MCUモジュール | ピン一覧 |
| --- | --- | --- |
| [右 Rev1.0](right-rev1.0.md) | Raytac MDBT50Q-1MV2 | [CSV](right-rev1.0.csv) |
| [右 Rev1.1](right-rev1.1.md) | Minew MS88SF3-1Y40AIR | [CSV](right-rev1.1.csv) |
| [左 Rev1.0](left-rev1.0.md) | Raytac MDBT50Q-1MV2 | [CSV](left-rev1.0.csv) |

## 右基板でRevごとに変わるGPIO

| 信号 | Rev1.0 | Rev1.1 |
| --- | --- | --- |
| キー列 C0 / C5 | P1.12 / P1.11 | P1.11 / P1.12 |
| 直付けの押し込み C6 | P1.02 | P1.00 |
| 直付けのB相 | P0.22 | P0.25 |
| RGB 1 赤 / 青 | P0.16 / P0.25 | P0.02 / P0.22 |
| PORT 1 の2番 | P0.08 | P1.08 |
| PORT 2 の4番 | P1.08 | P0.08 |

**PORT 2はトラックボール用です。** PORT 1の2番はトラックパッドのSCL、FPCエンコーダーのA相、追加トラックボールのSCLKに使います。Revを取り違えると、キー入力ができてもトラックボールの通信が成立しないことがあります。

左基板のGPIOは右と異なります。左の定義は左用ファイルの `split.peripheral` を参照してください。右用ファイルの `split.peripheral` には純正左の定義が入っています。

## PAW3222

トラックボールは PORT 2（J4）に接続します。右のトラックボール版では PORT 1（J3）にも追加できます。どちらも1番が nCS、2番が SCLK、3番が MOTION、4番が SDIO です。

SDIOは送受信共用です。CoreXのRMK版では、読み出しアドレスを送信した後にSDIOをプルなしの入力に切り替え、次の時間を置いてから受信クロックを出します。

| 処理 | Rev1.0（左右） | Rev1.1（右） |
| --- | --- | --- |
| nCS | Lowを維持 | レジスターごとにLowにし、通信後に解放 |
| SDIOを入力に切り替えた後の待ち時間 | 4 µs | 10 µs |
| SDIOを読むタイミング | SCLKをHighに戻した後 | SCLKがLowの間 |
| 起動時のID確認 | 直接読み出す | リセット後に50 ms待って読み出す |

Rev1.1のnCSはLowだけを駆動し、解放時は内部プルアップを使います。nCSがGNDに固定されたモジュールでも出力が衝突しないよう、Highを直接駆動しません。通信後はnCSを解放して100 µs待ちます。

[GPIOの設定とID確認](../../source/corex-rmk-pair/right/src/paw3222.rs) · [レジスターの送受信](../../source/corex-rmk-pair/right/src/paw_wire.rs)

## 図の読み方

- 縦線が列（C）、横線が行（R）です。黒丸がある箇所で導通します。交差するだけの線は接続されません。
- GPIOの表記はポート番号とピン番号です。たとえば P1.08 はZMKでは `&gpio1 8` です。U1のパッド番号とは区別してください。
- FPC接続ではエンコーダーの脚が直付け用の穴に触れることがあります。二重に駆動しないように、直付け側のA/BとC6を入力のプルなしにして、PORT 1だけで読み取ります。

電源回路、USB、アンテナなどの製造用配線は省略しています。Cornix純正左は対象外です。

[開発ブランチ一覧](https://github.com/yuchamichami/CoreX-RMK#開発ブランチ) · [ビルド手順](../BUILDING.md) · [ZMKのエンコーダー設定](https://zmk.dev/docs/config/encoders)
