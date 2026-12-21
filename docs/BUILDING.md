# ビルドと検証

[Rev1.0の構成表](rev1.0.md) · [Rev1.1の構成表](rev1.1.md)

## ビルド環境を用意する

Git、Python 3.11以降、rustup を使います。Ubuntuでは先に次のパッケージをインストールします。

```sh
sudo apt-get update
sudo apt-get install git python3 build-essential pkg-config libclang-dev gcc-arm-none-eabi libnewlib-arm-none-eabi
```

ほかのOSでも、Cコンパイラ、pkg-config、libclang、Arm組み込み向けGCC（`arm-none-eabi-gcc`）とNewlibが必要です。ファームのビルドにCoreX Studioは不要です。

```sh
rustup toolchain install 1.95.0 --profile minimal --target thumbv7em-none-eabihf --component llvm-tools-preview
rustup run 1.95.0 cargo install flip-link --version 0.1.12 --locked
git clone https://github.com/yuchamichami/CoreX-RMK.git
cd CoreX-RMK
```

macOSで左右CoreX用をビルドする場合は、Apple Siliconでも配布版と同じx86_64版のRustを使います。Apple SiliconではRosettaが必要です。Rustのソース（`rust-src`）も同じ版を入れてください。以下を実行してから、対象の基板を選んでください。

```sh
brew install osx-cross/arm/arm-none-eabi-binutils
brew install osx-cross/arm/arm-none-eabi-gcc@8
export PATH="$(brew --prefix osx-cross/arm/arm-none-eabi-gcc@8)/bin:$PATH"
arm-none-eabi-gcc --version
rustup toolchain install 1.95.0-x86_64-apple-darwin --profile minimal --target thumbv7em-none-eabihf --component llvm-tools-preview --component rust-src --force-non-host
```

以下のコマンドはリポジトリのルートで実行します。初回はCargoが依存パッケージをダウンロードします。Vial定義の圧縮に使うliblzmaはソースから静的にビルドします。

## 対象を選ぶ

以下は**左右ともCoreX**で使う場合の手順です。左がCornix純正なら、[純正左と組み合わせる配布版](../firmware/)を選んでください。

`main` では `./tools/build-modules.sh` に基板とモジュールを指定します。例として、右Rev1.1のトラックボールと左Rev1.0のトラックパッドをビルドします。

```sh
./tools/build-modules.sh Right-rev1.1 trackball
./tools/build-modules.sh Left-rev1.0 trackpad
```

[構成別ブランチ](https://github.com/yuchamichami/CoreX-RMK#開発ブランチ)には、基板とモジュールを指定済みの `./tools/build-target.sh` があります。対応する左右と実行例は各ブランチのREADMEを参照してください。

出力先は `build/firmware/` です。ファイル名には左右、基板Rev、ファームの版、モジュールが入ります。左右CoreX用のv0.11.18は実機確認前です。右基板がVialに返すファームウェアのバージョン値は `2834` です。機種を識別するUIDと対応する初期配列は[右用UF2別の表](../firmware/keymaps/)を参照してください。

## 配布版と照合する

配布版の照合環境はApple SiliconのmacOS、Arm GCC 8.5.0（Homebrewの `osx-cross/arm/arm-none-eabi-gcc@8` 8.5.0_2）、上記のRustとflip-linkです。コンパイラの異なる環境ではビルドできてもバイト列が変わることがあります。

左右CoreX用の10本をまとめてビルドし、リポジトリ内の配布ファイルと照合します。純正左を使う構成の8本は配布ファイルの検査のみです。

```sh
./tools/build-paired.sh
```

1本だけ確認する場合は、ビルドしたUF2を指定します。同じフォルダの `.bin` も検査します。

```sh
./tools/build-modules.sh Right-rev1.1 trackpad
python3 tools/verify_release.py --require-identical --module-build build/firmware/CoreX-Right-rev1.1-v0.11.18-trackpad.uf2
```

v0.11.18から、左右のビルド設定と依存関係を [source/Cargo.toml](../source/Cargo.toml) と [source/Cargo.lock](../source/Cargo.lock) にまとめました。Cargoが同梱のRMKとHALをワークスペースからの相対パスで識別するため、保存先を変えても同じ条件でビルドできます。CIでは配布済みのUF2と再ビルドしたUF2を比較し、1バイトでも異なると失敗します。

## 従来の構成をビルドする

[Studioの配布版](https://corex-studio.pages.dev/firmware)と開発中のビルドは別に管理します。以下は開発用のコマンドです。

| 基板 | PORT 1の用途 | コマンド |
| --- | --- | --- |
| rev1.0 | FPCエンコーダー（開発時の既定） | `./tools/build.sh right s140v6` |
| rev1.0 | トラックボール、または直付けエンコーダーを使う構成 | `./tools/build.sh soldered-right s140v6` |
| rev1.1 | トラックボール（開発時の既定） | `./tools/build-minew.sh s140v6 trackball` |
| rev1.1 | FPCエンコーダー | `./tools/build-minew.sh s140v6 encoder-fpc` |

全行ともPORT 2はトラックボールです。FPCエンコーダーとトラックパッド、トラックポイントはPORT 1を共用するため、同時には使えません。

左基板は種類を確認してから選びます。CoreX左は `left`、Cornix純正左は `stock-left` です。

```sh
./tools/build.sh left s140v6
./tools/build.sh stock-left
```

`./tools/build.sh` の第1引数は `right`・`soldered-right`・`encoder-right`・`left`・`stock-left`・`all`、第2引数は `s140v6`・`s140v7`・`both` です。省略時は右側の両SoftDevice版を生成します。純正左は専用の開始アドレスを使い、第2引数の影響を受けません。

出力は `build/firmware/` です。`python3 tools/package_release.py` は5種類すべてのビルドを検証してからUF2・チェックサム・manifestを `build/development/` にコピーします。書き込み可能範囲、割り込みベクタ、圧縮Vial定義、設定スキーマを照合します。設定ツール用の識別情報 `configuration_profile` も、コンパイル済み定義とファームの行列から生成します。PCに接続された本体への書き込みは行いません。

通常はリポジトリ内のキャッシュを使います。`CARGO_TARGET_DIR` を指定してビルドした場合、配布検証には標準の `build/target/` に揃えて再ビルドしてください。

## 互換性

保存設定のスキーマは `0xA805CEFB` です。Vial定義には実基板に合わせた5セルの位置補正があり、Studioも同じ対応表で読み書きします。

`tools/git-metadata/git` は、保存互換性に影響するRMKの基準commit識別値を固定します。実ソースは同梱の修正版です。詳細は [THIRD_PARTY_NOTICES.md](../licenses/THIRD_PARTY_NOTICES.md) を参照してください。

`keyboard.toml` はStudioの共通座標と純正左の基準も兼ねるため残しています。Rev1.0右はFPCエンコーダーに `keyboard-raytac-encoder.toml`、直付けに `keyboard-raytac.toml` を使います。基板定義とCargoの機能を合わせるため、上記の `tools/` 内のスクリプトからビルドしてください。

## 左右登録の実装

v0.11.4以降は、未登録の相手を探索する受付を明示的な操作から60秒間だけ開きます。電源ONやRESETは受付を開きません。保存済みの相手への再接続は従来どおり行います。

右の固定キー判定は [pairing_keys.rs](../source/corex-rmk-pair/right/src/pairing_keys.rs) と [pairing_keys_logic.rs](../source/corex-rmk-pair/right/src/pairing_keys_logic.rs)、左の固定キー判定はRMKの [split/ble/input.rs](../source/corex-rmk-upstream/rmk/src/split/ble/input.rs) が担当します。右のスキャン位置は `[1,5]` と `[3,4]`、Studio/Vial上の表示位置では `[1,5]` と `[3,3]` です。初期配列のHとSpace隣の親指キーに当たり、キーコードやレイヤーの割り当てには依存しません。左はローカル位置 `[0,0]` と `[0,5]` のTab・Tです。

右の長押し成立後は、2キーを離した際の再起動・ブートローダ移行・全設定初期化・User操作を抑止します。通常のキーと修飾キーのreleaseは処理します。長押し成立前のキー入力や、押した時点で実行済みの任意マクロを取り消す仕組みではありません。

受付・保存・入力準備の状態を左右通信からLEDへ通知します。受付中は2灯とも青く点滅、登録と保存の完了後は緑に2秒点灯、期限切れ・登録失敗時は黄色く3回点滅して消灯します。LEDの青い点滅は独立した固定回数の演出ではなく、実際の受付状態に追従します。

## テストの範囲

`tools/test.sh` はポインター、ジェスチャー、左右通信、設定処理などのホストテストと配布UF2の検証を実行します。共有状態のあるRMKテストは1テストずつ別プロセスで実行します。固定キーの5秒判定、追加キーによる取消し、受付の期限、登録・保存結果とLEDの状態遷移も検証します。左右CoreXの通信テストは `COREX_MODULES=1 ./tools/test_ble.sh` で実行します。実機での電源再投入、Bluetooth再接続、入力、電池消費の確認は別途必要です。
