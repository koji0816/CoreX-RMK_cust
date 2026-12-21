# CoreX Rev1.1 · FPCエンコーダー

[全ブランチ](https://github.com/yuchamichami/CoreX-RMK/tree/main) · [基板のピン配置](docs/rev1.1.md) · [回路図](docs/hardware/right-rev1.1.md) · [ビルド環境](docs/BUILDING.md) · [配布UF2](https://github.com/yuchamichami/CoreX-RMK/tree/main/firmware/rev1.1)

**PORT 2はトラックボール固定です。** PORT 1にFPCエンコーダーを接続します。直付け側のA/BとC6を無効にし、押し込みはPORT 1から読みます。

## 左右ともCoreXで使う場合

```sh
./tools/build-target.sh right
```

左側は [Rev1.0のFPCエンコーダーブランチ](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.0/port1-encoder-fpc) からビルドします。

引数を省略すると右用をビルドします。出力先は `build/firmware/` です。右用のファイル名は `CoreX-Right-rev1.1-v0.11.17-encoder.uf2` です。

v0.11.17は実機確認前です。左がCornix純正の場合は[純正左との組み合わせ](https://github.com/yuchamichami/CoreX-RMK/tree/main/firmware/rev1.1#stock)を確認してください。

## 実装を読む

- [右の基板定義](source/corex-rmk-pair/right/keyboard-minew-encoder.toml) · [右の初期化](source/corex-rmk-pair/right/src/main.rs)
- [回転と押し込みの読み取り](source/corex-rmk-pair/right/src/encoder_fpc.rs)
- [左右通信](source/corex-rmk-upstream/rmk/src/split/modules.rs) · [右での受信処理](source/corex-rmk-pair/right/src/left_modules.rs)

[テスト](docs/BUILDING.md#テストの範囲) · [ライセンス](licenses/THIRD_PARTY_NOTICES.md)
