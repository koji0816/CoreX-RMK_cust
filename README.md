# CoreX Rev1.0 · トラックボール

[全ブランチ](https://github.com/yuchamichami/CoreX-RMK/tree/main) · [基板のピン配置](docs/rev1.0.md) · [回路図](docs/hardware/right-rev1.0.md) · [ビルド環境](docs/BUILDING.md) · [配布UF2](https://github.com/yuchamichami/CoreX-RMK/tree/main/firmware/rev1.0)

**PORT 2はトラックボール固定です。** PORT 1は空きのまま使えます。右では2個目のトラックボールも接続できます。左のトラックボールはPORT 2だけで動作します。

## 左右ともCoreXで使う場合

```sh
./tools/build-target.sh right
./tools/build-target.sh left
```

引数を省略すると右用をビルドします。出力先は `build/firmware/` です。右用のファイル名は `CoreX-Right-rev1.0-v0.11.18-trackball.uf2` です。

v0.11.18は実機確認前です。左がCornix純正の場合は[純正左との組み合わせ](https://github.com/yuchamichami/CoreX-RMK/tree/main/firmware/rev1.0#stock)を確認してください。

## 実装を読む

- [右の基板定義](source/corex-rmk-pair/right/keyboard-raytac.toml) · [右の初期化](source/corex-rmk-pair/right/src/main.rs)
- [PAW3222の初期化と読み取り](source/corex-rmk-pair/right/src/paw3222.rs)
- [読み取り周期](source/corex-rmk-pair/right/src/paw3222_schedule.rs)
- [ポインターとスクロールの切り替え](source/corex-rmk-pair/right/src/pointing_mode.rs)
- [左の基板定義](source/corex-rmk-pair/left/keyboard-raytac.toml) · [左の初期化](source/corex-rmk-pair/left/src/main.rs)
- [左右通信](source/corex-rmk-upstream/rmk/src/split/modules.rs) · [右での受信処理](source/corex-rmk-pair/right/src/left_modules.rs)

[テスト](docs/BUILDING.md#テストの範囲) · [ライセンス](licenses/THIRD_PARTY_NOTICES.md)
