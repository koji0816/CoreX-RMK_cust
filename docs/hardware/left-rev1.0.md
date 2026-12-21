# CoreX Rev1.0 左基板

[基板を選ぶ](README.md) · [拡大図](left-rev1.0.svg) · [GPIO一覧 CSV](left-rev1.0.csv) · [RMKの定義](../../source/corex-rmk-pair/left/keyboard-raytac.toml) · [初期化コード](../../source/corex-rmk-pair/left/src/main.rs)

**MDBT50Q-1MV2（nRF52840）** の信号接続図です。`U1.番号` はモジュールの実装パッド、`P0.xx` と `P1.xx` はファームで指定するGPIOです。端子番号は基板側のパッド番号で示しています。

![左 Rev1.0 のキー行列、6ピン端子、RGB LED、エンコーダー](left-rev1.0.svg)

## キーとエンコーダー

基板を上から見たときのスイッチ番号です。各行を左から順に並べています。図の電気的な列番号は左端がC0、右端がC5です。C6は直付けエンコーダーの押し込み専用です。

```text
R0   K_0   K_1   K_2   K_3   K_4   K_22
R1   K_6   K_7   K_8   K_9   K_10  K_11
R2   K_12  K_13  K_14  K_15  K_16  K_17
R3   K_18  K_19  K_20  K_24  K_21  K_23
```

- 直付けのA相は `P0.24`、B相は `P0.22`、共通端子はGNDです。A/Bはプルアップ入力です。押し込みは `C6 → S1 → S2 → D106 → R2` です。
- FPC版では直付けのA/BとC6をハイインピーダンスにします。J3の3番をLowにし、4番のプルアップ入力がLowなら押下です。[押し込み処理](../../source/corex-rmk-pair/right/src/encoder_fpc.rs) が5 msの安定を確認し、左基板の `R2/C6` として送信します。

左右を合わせたRMKのキーマップでは、直付け・FPCとも左の押し込みは `R6/C6` です。右基板が[受信時](../../source/corex-rmk-upstream/rmk/src/split/driver.rs)に左の行番号へ[オフセット4](../../source/corex-rmk-pair/right/keyboard-raytac.toml#L230-L234)を加えます。

## モジュール端子

**PORT 2（J4）はトラックボール固定**です。PORT 1（J3）の信号は接続先によって変わります。

| ピン | J3 GPIO | J4 トラックボール |
| --- | --- | --- |
| 1 | P1.09 | P0.26 · nCS |
| 2 | P0.08 | P0.05 · SCLK |
| 3 | P0.06 | P1.00 · MOTION |
| 4 | P0.04 | P1.08 · SDIO |
| 5 | +3V3 | +3V3 |
| 6 | GND | GND |

### PORT 1の信号

| モジュール | 1 | 2 | 3 | 4 |
| --- | --- | --- | --- | --- |
| トラックパッド | RESET | SCL | RDY | SDA |
| FPC | B相 | A相 | 共通 | 押下 |

J3とJ4の5番は基板上で3.3 Vです。FPCエンコーダーの5番はケーブル側で未接続です。トラックパッドはI²Cで通信し、RESETはLowにしてから入力に戻します。

左のトラックボールはPORT 2のみで、MOTIONは `P1.00` です。右でMOTIONに使う `P0.07` は、左ではD22の赤につながります。 [PAW3222の通信設定（nCS・SDIO）](README.md#paw3222)

## LEDと電池電圧

| 部品 | 赤 | 緑 | 青 |
| --- | --- | --- | --- |
| D21 | P0.19 | P0.16 | P0.25 |
| D22 | P0.07 | P0.27 | P0.23 |

D21・D22はアノード共通で、Lowで点灯、Highで消灯します。赤は3.3 kΩ、緑と青は2.2 kΩです。充電表示のD20は充電ICのSTAT端子につながり、GPIOからは制御できません。

電池電圧の測定は `P1.10` をHighにして `P0.03` をADCで読みます。R7は1 MΩ、R8は2 MΩで、分圧前の電圧はADC入力電圧の1.5倍です。

## ZMKのキー行列設定例

標準の7列構成です。ダイオードのカソードが行側なので [ZMKの行列スキャン仕様](https://zmk.dev/docs/config/kscan) に合わせて列を出力、行をプルダウン入力にします。GPIOマクロを読み込んだボード定義に組み込む抜粋です。

```dts
/ {
    kscan0: kscan {
        compatible = "zmk,kscan-gpio-matrix";
        diode-direction = "col2row";
        row-gpios = <&gpio0 14 (GPIO_ACTIVE_HIGH | GPIO_PULL_DOWN)>,
                    <&gpio0 21 (GPIO_ACTIVE_HIGH | GPIO_PULL_DOWN)>,
                    <&gpio0 20 (GPIO_ACTIVE_HIGH | GPIO_PULL_DOWN)>,
                    <&gpio1 5 (GPIO_ACTIVE_HIGH | GPIO_PULL_DOWN)>;
        col-gpios = <&gpio0 13 GPIO_ACTIVE_HIGH>,
                    <&gpio0 15 GPIO_ACTIVE_HIGH>,
                    <&gpio0 17 GPIO_ACTIVE_HIGH>,
                    <&gpio1 7 GPIO_ACTIVE_HIGH>,
                    <&gpio1 6 GPIO_ACTIVE_HIGH>,
                    <&gpio1 13 GPIO_ACTIVE_HIGH>,
                    <&gpio1 2 GPIO_ACTIVE_HIGH>;
    };
};
```

FPCエンコーダーを使う場合は最後の列 `P1.02` を外して6列にし、押し込みを別入力として扱います。左右で同じ行列座標を使うため、分割構成では [matrix transform](https://zmk.dev/docs/config/layout) のオフセットを設定します。RMKと同じ8行×7列の論理座標にする場合、右は行オフセット0、左は4です。

この例はキー行列のみです。ZMKのビルド、実機動作、センサードライバーは未検証です。
