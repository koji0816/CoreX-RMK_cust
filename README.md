# CoreX-RMK

Cornix用の交換基板 CoreX のファームウェアです。右基板がUSB・Bluetooth接続と設定の保存を担当し、左基板は入力を右へ送ります。

[ビルド手順](BUILDING.md) · [ファームのダウンロード](https://corex-studio.pages.dev/firmware) · [書き込み手順](docs/install.md)

## 基板とモジュールでブランチを選ぶ

左右にCoreXを使う構成の開発用です。右基板のRevとモジュールを選ぶと、対応するソースとビルド手順を開けます。

| モジュール | Rev1.0 | Rev1.1 |
| --- | --- | --- |
| トラックボール | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.0/trackball) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.1/trackball) |
| トラックパッド | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.0/trackpad) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.1/trackpad) |
| FPCエンコーダー | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.0/encoder-fpc) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.1/encoder-fpc) |
| はんだ付けエンコーダー | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.0/encoder-soldered) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.1/encoder-soldered) |
| トラックポイント | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/codex/rev1.0/trackpoint) | 対象外 |

ブランチ名は `codex/基板Rev/モジュール` です。例えば右Rev1.1のトラックパッドをビルドするには、リポジトリのルートで次を実行します。

```sh
git switch codex/rev1.1/trackpad
./build-target.sh
```

左のCoreXは **Rev1.0のみ** です。左側のモジュールに対応するRev1.0ブランチで `./build-target.sh left` を実行します。トラックポイントは右専用です。

## 基板ごとのピン配置とビルド設定

[Rev1.0（右・左）](docs/rev1.0.md) · [Rev1.1（右のみ）](docs/rev1.1.md)

共通のソースとテストは `main` で管理します。各ブランチは同じソースに構成別のビルドコマンドと解説を加えたものです。

## コードの入口

| 変更箇所 | ソース |
| --- | --- |
| 基板ごとのGPIO・周辺機器の初期化 | [右](source/corex-rmk-pair/right/src/main.rs) · [左](source/corex-rmk-pair/left/src/main.rs) |
| 左右間の設定送信と反映確認 | [左右通信](source/corex-rmk-upstream/rmk/src/split/modules.rs) · [右側の入力処理](source/corex-rmk-pair/right/src/left_modules.rs) |
| StudioとVialの通信 | [VIAコマンド処理](source/corex-rmk-upstream/rmk/src/host/via/mod.rs) |
| キー配列・LED | [初期配列](keymaps/) · [共通処理](source/corex-rmk-pair/shared/) |

[テスト](BUILDING.md#テストの範囲) · [配布ファイル](firmware/) · [変更履歴](CHANGELOG.md) · [ライセンス](THIRD_PARTY_NOTICES.md)

CoreX StudioのWebアプリと[左右ともCornix純正の構成](https://github.com/yuchamichami/CoreX-Cornix-RMK)は別リポジトリで管理しています。
