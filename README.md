# canmon

ratatui製のCANモニタ (Cangaroo風)。

```
cargo run --release              # デモ信号
cargo run --release -- can0      # SocketCAN (vcan0 も可)
cargo run --release -- --canable=/dev/ttyACM0 --bitrate=500000   # CANable (slcanファーム) を直接指定
```

仮想CANで試す:
```
sudo modprobe vcan && sudo ip link add vcan0 type vcan && sudo ip link set up vcan0
cangen vcan0 -g 10 -I 123 -L 8      # can-utils
```

## プロトコルのデコード (独自定義)

ID内のビットも含めて解釈する独自のTOML定義で、フレームの意味を表示します。組み込み: `robstride`(`:rs00`〜`:rs06`), `damiao`(`:dm4310` など), `odrive`(0.6.x), `odrive-0.5`, `vesc`。
形式と出典は [defs/README.md](defs/README.md)。

```
canmon can0 --protocol vesc
canmon --canable=/dev/ttyACM0 --protocol robstride:rs03
canmon --list-protocols
```
TUIでは `d` で切替 (空=OFF)。Trace に Decoded 列、Messages では選択行のシグナル一覧が下に出ます。`w` でプリセットに保存されます。

## プリセット

接続先・ビットレート・フィルタ・送信ジョブを `~/.config/canmon/presets/<name>.toml` に保存できます。
TUIで `w` → 名前を入力 (初期値 `default`)。名前が **`default`** なら、引数なしで起動したときに自動で読み込まれます。

```
canmon                      # default プリセットがあれば自動適用
canmon -p bench             # 名前を指定
canmon --no-preset          # default を使わない
canmon --list-presets       # 一覧
canmon can1 -p bench        # コマンドライン指定 (接続先/--bitrate) はプリセットより優先
```
送信ジョブは停止状態で読み込まれます (起動と同時に勝手に送信しません)。

| キー | 動作 |
|---|---|
| Tab / 1-3 | Trace / Messages / Transmit |
| p / c | 一時停止 / クリア |
| / | フィルタ (例 `100-1FF,!123`, 16進) |
| b | ビットレート設定 (`500000` `250k` `1M`) |
| d | デコードするプロトコルを選択 |
| w | プリセット保存 |
| s | candump形式ログ保存 (`canmon-<unix>.log`) |
| a / x | 送信ジョブ追加 `ID#DATA[@周期ms]` (`123#DEADBEEF@100`, リモートは `123#R`) |
| Enter / Space / d | 1回送信 / 周期ON-OFF / 削除 (Transmit画面) |
| ↑↓ PgUp/PgDn Home/End | スクロール (Trace末尾でEnd=追従) |
