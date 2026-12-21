# CoreXの初期配列をVialで読み込む

**右に書き込んだUF2のファイル名の末尾**で、初期配列を選びます。左側の基板やモジュールが違っても、右のUF2が同じなら使う配列も同じです。

| 右用UF2の末尾 | 初期配列 | Vial UID |
| --- | --- | --- |
| `-trackball.uf2` または `-encoder.uf2` | [CoreX-default.vil](CoreX-default.vil) | `CoreXRY1` |
| `-trackpad.uf2` | [CoreX-trackpad-default.vil](CoreX-trackpad-default.vil) | `CoreXP81` |
| `-trackpoint.uf2`（Rev1.0のみ） | [CoreX-trackpoint-default.vil](CoreX-trackpoint-default.vil) | `CoreXTP1` |

CoreX StudioでダウンロードしたRev1.0の標準版 `CoreX-Right-rev1.0-v0.11.15.uf2` にはモジュール名が付きません。この場合も [CoreX-default.vil](CoreX-default.vil) を使います。

たとえば右のPORT 1にトラックパッド、PORT 2にトラックボールをつないでいる場合は、トラックパッド用を選びます。エンコーダー用の `-trackball.uf2`（はんだ付け）と `-encoder.uf2`（FPC）には同じ初期配列を使います。

1. 右基板をUSBでつなぎ、[Vial](https://vial.rocks/) の **File → Save current layout** で今の配列を保存します。
2. GitHubから取得する場合は、上の表からファイルを開き、**Download raw file** で保存します。
3. **File → Load saved layout** で保存した初期配列を読み込みます。機種が違うという警告が出たら、読み込みを中止してUF2の末尾を確認してください。

読み込むと、左右のキーとエンコーダーの割り当てに加え、配列内に保存した感度やスクロールなどの設定も初期値に戻ります。マクロ・コンボ・タップダンス・Bluetoothの登録は変更しません。

## 基準にしたファイル

2026-10-09に[メーカーの日本語マニュアル](https://docs.channel.io/jezailfunderjp/ja/articles/Cornix-%E6%97%A5%E6%9C%AC%E8%AA%9E%E3%83%9E%E3%83%8B%E3%83%A5%E3%82%A2%E3%83%AB-c1160246)の「初期キーマップ」から取得した `cornix-default-keymap.vil` を使っています。ファームの版番号は付いていません。

- [メーカー配布の原本](https://cf.channel.io/document/spaces/16010/articles/541498/revisions/942375/usermedia/6958e9940227a7198545)
- [照合用に保存した原本](reference/cornix-default-keymap.vil)
- 原本のSHA-256：`f85dd13d58398ea53e29f3fbab88d07b1f86ba09982e7eaac5d36eb314a327ab`

原本は純正Cornix用です。左右の行列とトラックボールの設定欄が異なるため、CoreXには読み込まないでください。

## CoreXで加えた変更

通常キー、数字・記号、Bluetooth切替、エンコーダーを、純正の物理位置に合わせています。右の内側親指キーはSpace、隣はPC切り替えなどの接続操作を開くキーです。トラックボールに隠れるスイッチも、組立前の点検で使えるよう割り当てています。

- 左親指のL1は短押しで英数、長押しで数字・記号のレイヤー1になります。L4は短押しでかな、長押しで接続先のレイヤー4になります。英数・かなはMac用のキーです。
- 右のL6は短押しでF13、長押しで接続操作のレイヤー6です。トラボ裏のスイッチはSpaceで、マウス・スクロール用レイヤーでも反応します。
- Iは短押しでI、長押しでボールのスクロールになります。
- ボール操作後のJ・K・LによるクリックとAML設定を残しています。
- Vialの感度・Scroll・AML欄を追加しています。
- 既存設定との互換性のため、レイヤー番号を一部置き換えています。純正0→CoreX 0、1→1、2→5、3→4、4→6です。CoreX 2・3はトラボ用です。
- 純正の予備レイヤー5〜9は引き継いでいません。CoreXのレイヤー7〜9はカスタマイズ用です。

純正の空欄は、元どおり「何もしない」キーです。下のレイヤーのキーを使う透明キーには置き換えていません。Bluetooth用の純正レイヤー2と3は同じ内容ですが、別々に編集できるよう分けて残しています。

## L1・L4だけを変更する場合

初期配列を読み込まず、[CoreX Studio](https://corex-studio.pages.dev/) でそれぞれのキーを選びます。「短押し・長押しを変更」から短押しに英数／かな、長押しにレイヤー1／4を割り当てます。

## 開発用の基準データ

`CoreX-Cornix-default.vil` は試作版UIDの共通座標データです。現在のCoreX本体へ読み込まないでください。

`python3 tools/corex_defaults.py --check` で、3種類の初期配列のUIDを配布中の右用UF2と照合できます。キー配列は10レイヤー分の全560セルとエンコーダーの両方向を、Rev1.0・Rev1.1の各基板定義と照合します。

[右用UF2の選び方](../) · [書き込みと設定](../../docs/install.md)
