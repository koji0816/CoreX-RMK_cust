# CoreX Rev1.0

[開発用ブランチ一覧](https://github.com/yuchamichami/CoreX-RMK/tree/main) · [ビルド環境](BUILDING.md) · [配布ファイル](../firmware/rev1.0/)

[ファーム移植用の回路図](hardware/)

## 右基板

| 接続先 | 主な端子 | 基板定義 |
| --- | --- | --- |
| PORT 2 トラックボール | SDIO P1.08 / MOTION P0.07 | [標準](../source/corex-rmk-pair/right/keyboard-raytac.toml) |
| PORT 1 FPCエンコーダー | A P0.08 / B P1.09 | [FPC用](../source/corex-rmk-pair/right/keyboard-raytac-encoder.toml) |
| はんだ付けエンコーダー | A / B は P0.24 / P0.22、押し込みは列6の P1.02 | [標準](../source/corex-rmk-pair/right/keyboard-raytac.toml) |

[右側の初期化](../source/corex-rmk-pair/right/src/main.rs) では、基板に合わせてPORT 1とPORT 2のピンを切り替えます。Rev1.0とRev1.1では P0.08 と P1.08 の役割が入れ替わります。

[トラックパッドの処理](../source/corex-rmk-pair/right/src/iqs_p8/) はPORT 1を使います。トラックポイントも同じ端子を使います。

### 右用のビルド

```sh
tools/build-modules.sh Right-rev1.0 trackball
tools/build-modules.sh Right-rev1.0 trackpad
tools/build-modules.sh Right-rev1.0 encoder
tools/build-modules.sh Right-rev1.0 trackpoint
```

はんだ付けエンコーダーには `trackball`、FPC接続には `encoder` を使います。トラックパッドとFPCエンコーダーは同じPORT 1を使います。

## 左基板

[左側の初期化](../source/corex-rmk-pair/left/src/main.rs) ではPORT 2のMOTIONに P1.00 を使います。右と同じ P0.07 は左ではLED用です。

- [標準の基板定義](../source/corex-rmk-pair/left/keyboard-raytac.toml) を使うのはトラックボール、はんだ付けエンコーダー、トラックパッドです。
- [FPC用の基板定義](../source/corex-rmk-pair/left/keyboard-raytac-encoder.toml) では列6のスキャンを止め、押し込みを個別に読みます。

```sh
tools/build-modules.sh Left-rev1.0 trackball
tools/build-modules.sh Left-rev1.0 trackpad
tools/build-modules.sh Left-rev1.0 encoder
```

左トラパの初期設定は1本指カーソル、タップでクリック、2本指スクロールです。設定は右で保存し、左右の再接続時に左へ送信します。
