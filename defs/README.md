# プロトコル定義ファイル (TOML)

`defs/*.toml` はバイナリに組み込まれる。`~/.config/canmon/defs/*.toml` と `--defs FILE` で追加・上書きできる
(同名のプロトコルはユーザー定義が優先)。DBCと違い、**ID内のビットフィールド**も扱える。

```toml
[protocol]
name = "myproto"
description = "説明"
extended = true            # true: 拡張IDのみ / false: 標準IDのみ / 省略: 両方
default_dlc = 8            # 送信フレーム生成時の既定DLC (メッセージの dlc が優先。省略時は必要なバイト数)
default_model = "a"        # [model.*] がある場合、モデル省略時に使うもの
[protocol.vars]            # range などで使う変数 (モデルごとに上書き可)
vmax = 30.0
[protocol.id_fields]       # 名前 = "上位ビット:下位ビット" (bit0 = IDのLSB)
type = "28:24"
node = "7:0"
[model.a]                  # --protocol myproto:a で選択
vmax = 20.0

[[message]]
name = "Feedback"
when = { type = 2 }                  # IDフィールド == 値。整数 or "1,5,0x10-0x1F" (列挙/範囲)
match_data = "FF FF ?? FC"           # データ部のパターン (?? はワイルドカード)。省略可
dlc = 8                              # 省略可
# ↑ 上から順に最初に一致したものを採用する。when に使っていないIDフィールドは [node=..] と表示される

[[message.signal]]
name = "angle"
start = 0                  # 下記 order 参照
len = 16
order = "be"               # "le" (既定): start=最下位ビット位置 (bit0 = byte0のLSB)
                           # "be": start=MSBファーストで数えた先頭位置 (bit0 = byte0のMSB)
type = "u"                 # u / i (符号付き) / f (float32/64) / bool
scale = 0.1                # 物理値 = 生値*scale + offset
offset = 0.0
range = [-12.5, "vmax"]    # 符号なし生値を [min,max] に線形マップ (数値 or 変数名、"-vmax" も可)。scale/offset の代わり
unit = "rad"
values = { "0" = "Off", "0x10" = "On" }   # 列挙
flags = { "0" = "OverTemp", "3" = "Stall" }  # ビットフラグ (立っているビット名を | で連結)
format = "hex"             # 16進表示
from = "id"                # IDのビットから取る (start は IDのLSBから数える)
```

## 送信メッセージの生成

TUI の `m` で、定義から送信フレームを作れる。`when` で固定されていないIDフィールド (ノードID・宛先など) と全シグナルが入力項目になり、
`match_data` のバイトは自動で埋まる。物理値→生値は `scale/offset` または `range` の逆変換で、範囲外はエラー。
`order = "be"` のビット詰め (Damiao の12bit等) やID内シグナルにも対応している。

## デバイスとアクション (Devices タブ)

```toml
[protocol]
address = "node"          # デバイスのアドレスになる IDフィールド名 (または シグナル名)

[[message]]
name = "Heartbeat"
status = true             # デバイスからの状態報告。受信するとデバイス一覧に載り、最新値を保持する
device = "motor_id"       # このメッセージだけアドレスの取り方を変える (IDフィールド名/シグナル名)

[[action]]
name = "Closed loop へ"
message = "Set_Axis_State"
kind = "command"          # ping / poll / command
set = { requested_state = "CLOSED_LOOP_CONTROL" }   # 固定値
params = ["input_vel"]    # 実行時に入力する項目。省略時は set/address 以外の全項目。[] なら入力なし
address = "node"          # デバイスのアドレスを入れる項目 (省略時はメッセージの device / protocol の address)
rtr = true                # リモートフレームで送る (ODrive の Get_* 要求など)
dlc = 4                   # DLC固定。収まらないシグナルは省略される
period_ms = 100           # 周期実行 (Space) の既定周期
confirm = "モータが動きます"   # 指定すると、実行前に警告を出して、もう一度 Enter で確定させる
```

## 確認方法

```
canmon --list-protocols              # 読み込めた定義 (壊れた定義は警告)
canmon --defs my.toml --protocol myproto
```
TUI では `d` でプロトコル切替、Messages 画面で行を選ぶと下にシグナルの一覧が出る。

## 組み込み定義の出典と注意

| ファイル | 出典 | 注意 |
|---|---|---|
| vesc.toml | vedderb/bldc の datatypes.h / comm_can.c を直接確認 | STATUS_6 は cmd=58 |
| robstride.toml | 公式 CAN2.0 ユーザーマニュアル + robstride_ros2 | F_CMD の位置・故障値のバイト順は未確定 (ファイル冒頭参照) |
| damiao.toml | DM_Control_Python, openarm_can, マニュアルミラー | ESC_ID/MST_ID の割当を仮定。DM4340 の VMAX は出典で 8/10 が割れる |
| odrive.toml / odrive_0_5.toml | docs.odriverobotics.com | 0.5 と 0.6 でコマンドIDの意味が違う |
