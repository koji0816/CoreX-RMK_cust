# CoreX Rev1.0 · FPCエンコーダー

[全ブランチ](https://github.com/yuchamichami/CoreX-RMK/tree/main) · [基板のピン配置](docs/rev1.0.md) · [ビルド環境](BUILDING.md) · [配布UF2](https://github.com/yuchamichami/CoreX-RMK/tree/main/firmware/rev1.0)

PORT 1にFPCケーブルをつなぎます。押し込みを専用の入力として読み取ります。PORT 2はトラックボール用です。

## 左右ともCoreXで使う場合

```sh
./build-target.sh right
./build-target.sh left
```

引数を省略すると右用をビルドします。出力先は `build/firmware/` です。右用のファイル名は `CoreX-Right-rev1.0-v0.11.17-encoder.uf2` です。

v0.11.17は実機確認前です。左がCornix純正の場合は[純正左との組み合わせ](https://github.com/yuchamichami/CoreX-RMK/tree/main/firmware/rev1.0#stock)を確認してください。

## 実装を読む

- [右の基板定義](source/corex-rmk-pair/right/keyboard-raytac-encoder.toml) · [右の初期化](source/corex-rmk-pair/right/src/main.rs)
- [回転と押し込みの読み取り](source/corex-rmk-pair/right/src/encoder_fpc.rs)
- [左の基板定義](source/corex-rmk-pair/left/keyboard-raytac-encoder.toml) · [左の初期化](source/corex-rmk-pair/left/src/main.rs)
- [左右通信](source/corex-rmk-upstream/rmk/src/split/modules.rs) · [右での受信処理](source/corex-rmk-pair/right/src/left_modules.rs)

[テスト](BUILDING.md#テストの範囲) · [ライセンス](THIRD_PARTY_NOTICES.md)
