# CoreX Rev1.1

[開発用ブランチ一覧](https://github.com/yuchamichami/CoreX-RMK/tree/main) · [ビルド環境](BUILDING.md) · [配布ファイル](../firmware/rev1.1/)

[ファーム移植用の回路図](hardware/)

## 右基板

| 接続先 | 主な端子 | 基板定義 |
| --- | --- | --- |
| PORT 2 トラックボール | SDIO P0.08 / MOTION P0.07 | [標準](../source/corex-rmk-pair/right/keyboard-minew.toml) |
| PORT 1 FPCエンコーダー | A P1.08 / B P1.09 | [FPC用](../source/corex-rmk-pair/right/keyboard-minew-encoder.toml) |
| はんだ付けエンコーダー | A / B は P0.24 / P0.25、押し込みは列6の P1.00 | [標準](../source/corex-rmk-pair/right/keyboard-minew.toml) |

[右側の初期化](../source/corex-rmk-pair/right/src/main.rs) では、基板に合わせてPORT 1とPORT 2のピンを切り替えます。Rev1.0とRev1.1では P0.08 と P1.08 の役割が入れ替わります。

[トラックパッドの処理](../source/corex-rmk-pair/right/src/iqs_p8/) はPORT 1を使います。

### 右用のビルド

```sh
tools/build-modules.sh Right-rev1.1 trackball
tools/build-modules.sh Right-rev1.1 trackpad
tools/build-modules.sh Right-rev1.1 encoder
```

はんだ付けエンコーダーには `trackball`、FPC接続には `encoder` を使います。トラックパッドとFPCエンコーダーは同じPORT 1を使います。

左側は [CoreX Rev1.0](rev1.0.md#左基板) またはCornix純正基板です。Rev1.1のターゲットは右用だけです。
