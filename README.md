# CoreX-RMK

Cornix用の交換基板 CoreX のファームウェアです。右基板がUSB・Bluetooth接続と設定の保存を担当し、左基板は入力を右へ送ります。

[ZMK移植・GPIO回路図](docs/hardware/) · [ビルド手順](docs/BUILDING.md) · [ファームのダウンロード](https://corex-studio.pages.dev/firmware) · [書き込み手順](docs/install.md)

## 開発ブランチ

**PORT 2は全構成でトラックボール用です。** PORT 1に接続するモジュールと右基板のRevでブランチを選んでください。

| PORT 1 | Rev1.0 | Rev1.1 |
| --- | --- | --- |
| 空き／トラックボール | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.0/port1-trackball) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.1/port1-trackball) |
| トラックパッド | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.0/port1-trackpad) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.1/port1-trackpad) |
| FPCエンコーダー | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.0/port1-encoder-fpc) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.1/port1-encoder-fpc) |
| 空き（直付け） | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.0/encoder-soldered) | [Rev1.1](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.1/encoder-soldered) |
| トラックポイント | [Rev1.0](https://github.com/yuchamichami/CoreX-RMK/tree/rev1.0/port1-trackpoint) | 対象外 |

直付けエンコーダーは基板の専用端子を使います。標準のトラックボールと同じUF2です。追加のトラックボールは右だけに接続できます。

右Rev1.1のトラックパッドをビルドする例です。

```sh
git switch rev1.1/port1-trackpad
./tools/build-target.sh
```

左のCoreXは **Rev1.0のみ** です。左側のモジュールに対応するRev1.0ブランチで `./tools/build-target.sh left` を実行します。トラックポイントは右専用です。

## 回路図とビルド設定

| 基板 | 回路図・ZMK設定例 | RMK設定 |
| --- | --- | --- |
| 右 Rev1.0 | [Raytac](docs/hardware/right-rev1.0.md) | [右用](docs/rev1.0.md#右基板) |
| 右 Rev1.1 | [Minew](docs/hardware/right-rev1.1.md) | [右用](docs/rev1.1.md#右基板) |
| 左 Rev1.0 | [Raytac](docs/hardware/left-rev1.0.md) | [左用](docs/rev1.0.md#左基板) |

共通ソースとテストは `main` で管理し、各ブランチに構成別のビルドコマンドと解説を加えています。

## コードの入口

| 変更箇所 | ソース |
| --- | --- |
| 基板ごとのGPIO・周辺機器の初期化 | [右](source/corex-rmk-pair/right/src/main.rs) · [左](source/corex-rmk-pair/left/src/main.rs) |
| 左右間の設定送信と反映確認 | [左右通信](source/corex-rmk-upstream/rmk/src/split/modules.rs) · [右側の入力処理](source/corex-rmk-pair/right/src/left_modules.rs) |
| StudioとVialの通信 | [VIAコマンド処理](source/corex-rmk-upstream/rmk/src/host/via/mod.rs) |
| キー配列・LED | [初期配列](firmware/keymaps/) · [共通処理](source/corex-rmk-pair/shared/) |

[テスト](docs/BUILDING.md#テストの範囲) · [配布ファイル](firmware/) · [変更履歴](docs/CHANGELOG.md) · [ライセンス](licenses/THIRD_PARTY_NOTICES.md)

CoreX StudioのWebアプリと[左右ともCornix純正の構成](https://github.com/yuchamichami/CoreX-Cornix-RMK)は別リポジトリで管理しています。
