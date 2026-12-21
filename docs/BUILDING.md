# ビルドと検証

[Rev1.0の構成表](rev1.0.md) · [Rev1.1の構成表](rev1.1.md)

Rust 1.95.0、Python 3.11以降、`flip-link` 0.1.12を使用します。CoreX Studioは別リポジトリで管理し、ファームのビルドには不要です。

```sh
rustup toolchain install 1.95.0 --profile minimal
rustup target add thumbv7em-none-eabihf --toolchain 1.95.0
rustup component add llvm-tools-preview --toolchain 1.95.0
cargo install flip-link --version 0.1.12 --locked
tools/build-modules.sh Right-rev1.1 trackpad
./tools/test.sh
```

初回はCargo依存関係のダウンロードが必要です。Cコンパイラ、pkg-config、libclangに加えて、暗号ライブラリのビルドにArm組み込み向けGCC（`arm-none-eabi-gcc`）が必要です。Ubuntuでは次を先にインストールします。

```sh
sudo apt-get install build-essential pkg-config libclang-dev gcc-arm-none-eabi libnewlib-arm-none-eabi
```

Vial定義の圧縮に使うliblzmaはソースから静的にビルドし、ホストと異なるCPU用のシステムライブラリを誤ってリンクしないようにしています。

## 対象を選ぶ

左右CoreX用のv0.11.17は、各モジュールのブランチで `./tools/build-target.sh` を実行するか、mainから直接ビルドします。たとえば右Rev1.1のトラックボールと左Rev1.0のトラックパッドなら、次の2本を使います。

```sh
tools/build-modules.sh Right-rev1.1 trackball
tools/build-modules.sh Left-rev1.0 trackpad
```

出力先は `build/firmware/` です。ファイル名には左右、基板Rev、ファームの版、モジュールが入ります。左右CoreX用のv0.11.17は実機確認前です。右のVial識別値は2833で、トラックボールとエンコーダーは `CoreXRY1`、トラックパッドは `CoreXP81`、トラックポイントは `CoreXTP1` を使います。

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

`build.sh` の第1引数は `right`・`soldered-right`・`encoder-right`・`left`・`stock-left`・`all`、第2引数は `s140v6`・`s140v7`・`both` です。省略時は右側の両SoftDevice版を生成します。純正左は専用の開始アドレスを使い、第2引数の影響を受けません。

出力は `build/firmware/` です。`package_release.py` は5種類すべてのビルドを検証してからUF2・チェックサム・manifestを `build/development/` にコピーします。書き込み可能範囲、割り込みベクタ、圧縮Vial定義、設定スキーマを照合します。設定ツール用の識別情報 `configuration_profile` も、コンパイル済み定義とファームの行列から生成します。PCに接続された本体への書き込みは行いません。

通常はリポジトリ内のキャッシュを使います。`CARGO_TARGET_DIR` を指定してビルドした場合、配布検証には標準の `build/target/` に揃えて再ビルドしてください。

## 互換性

保存設定のスキーマは `0xA805CEFB` です。Vial定義には実基板に合わせた5セルの位置補正があり、Studioも同じ対応表で読み書きします。

`tools/git-metadata/git` は、保存互換性に影響するRMKの基準commit識別値を固定します。実ソースは同梱の修正版です。詳細は [THIRD_PARTY_NOTICES.md](../licenses/THIRD_PARTY_NOTICES.md) を参照してください。

`keyboard.toml` はStudioの共通座標と純正左の基準も兼ねるため残しています。rev1.0右の標準は `keyboard-raytac-encoder.toml`、直付け用は `keyboard-raytac.toml` を使用します。ルートの `build.sh` を使い、右をfeatureなしで直接ビルドしないでください。

## 左右登録の実装

v0.11.4では、未登録の相手を探索する受付を明示的な操作から60秒間だけ開きます。電源ONやRESETは受付を開きません。保存済みの相手への再接続は従来どおり行います。

右の固定キー判定は `right/src/pairing_keys.rs` と `pairing_keys_logic.rs`、左の固定キー判定はRMKの `split/ble/input.rs` が担当します。右のスキャン位置は `[1,5]` と `[3,4]`、Studio/Vial上の表示位置では `[1,5]` と `[3,3]` です。初期配列のHとSpace隣の親指キーに当たり、キーコードやレイヤーの割り当てには依存しません。左はローカル位置 `[0,0]` と `[0,5]` のTab・Tです。

右の長押し成立後は、2キーを離した際の再起動・ブートローダ移行・全設定初期化・User操作を抑止します。通常のキーと修飾キーのreleaseは処理します。長押し成立前のキー入力や、押した時点で実行済みの任意マクロを取り消す仕組みではありません。

受付・保存・入力準備の状態を左右通信からLEDへ通知します。受付中は2灯とも青く点滅、登録と保存の完了後は緑に2秒点灯、期限切れ・登録失敗時は黄色く3回点滅して消灯します。LEDの青い点滅は独立した固定回数の演出ではなく、実際の受付状態に追従します。

## テストの範囲

`tools/test.sh` はポインター、ジェスチャー、左右通信、設定処理などのホストテストと配布UF2の検証を実行します。共有状態のあるRMKテストは1テストずつ別プロセスで実行します。固定キーの5秒判定、追加キーによる取消し、受付の期限、登録・保存結果とLEDの状態遷移も検証します。左右CoreXの通信テストは `COREX_MODULES=1 ./tools/test_ble.sh` で実行します。実機での電源再投入、Bluetooth再接続、入力、電池消費の確認は別途必要です。
