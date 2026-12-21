# 書き込みと設定

1. 更新前に [CoreX Studio](https://corex-studio.pages.dev/) で設定をバックアップします。マクロやタップダンスはVialでも控えます。
2. 書き込む側をUSBでつなぎ、RESETを素早く2回押します。
3. 表示されたドライブに、その側のUF2を1つコピーします。再起動するとドライブが消えます。
4. 左右の電源を入れ、右側をUSBでつないでキーとモジュールの動作を確認します。左側が反応しない場合は、[接続ガイド](https://corex-studio.pages.dev/tutorial)で左右を登録してください。

左右ともCoreXで使う **v0.11.17は実機確認前**です。左右それぞれにv0.11.17を書き込むと、右側のUSB接続から左右のトラックボールとトラックパッドを個別に設定できます。エンコーダーの回転と押し込みはキーマップで変更します。

[組み立てガイド](https://corex-studio.pages.dev/assembly) · [CoreX Studio](https://corex-studio.pages.dev/) · [Vial](https://vial.rocks/) · [初期配列](../firmware/keymaps/README.md)



## KeyCheckでキーを点検する

初期配列では、[ブラウザー版KeyCheck](https://yuchamichami.github.io/key_check/)を開いて右をUSB接続するだけで、右のL6は短押しでF13、トラボ裏のスイッチはSpaceとして反応します。特別な点検モードやUSB接続の許可は不要です。L6を長押しすると、従来どおり接続操作のレイヤー6を使えます。

トラボ裏が未割り当てかF14のままなら、右の更新だけでSpaceになります。設定の全初期化や左への書き込みは不要です。自分で別のキーを割り当てた場合は、その設定を保持します。L6など他の保存済み配列は変更しません。

割り当てと無関係に物理キーを読み取りたい場合は、ChromeまたはEdgeの「CoreXを接続」も使えます。この方法だけは本体ごとに接続許可が必要です。点検中はStudioとVialを閉じてください。
