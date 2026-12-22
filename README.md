# canmon

ratatui製のCANモニタ (Cangaroo風)。

```
cargo run --release              # デモ信号
cargo run --release -- can0      # SocketCAN (vcan0 も可)
cargo run --release -- --canable=/dev/ttyACM0 --bitrate=500000   # CANable (slcanファーム) を直接指定
cargo run --release -- --robstride-usb=/dev/ttyUSB0                # RobStride 公式 USB-CAN アダプタ (シリアル 921600bps)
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

### 定義から送信メッセージを作る

`d` でプロトコルを選んだ状態で `m` を押すと、そのプロトコルのメッセージ一覧が出ます。選ぶと各フィールドの入力フォームになり、物理値（`12.5`、`-1.2`）・列挙名（`CLOSED_LOOP_CONTROL`）・フラグ（`A|B`）を入れるだけで、ID と データ部へのビット配置、スケール変換を自動で行います。下のプレビューに `ID#DATA` とデコード結果が出ます。`Enter` で Transmit のジョブに追加され、`period[ms]` を入れれば周期送信にもなります。範囲外の値はエラー表示になります。

### 送信ジョブの編集

Transmit 画面で行を選んで `e`。有効なプロトコルの定義に合うフレームなら、作成時と同じフォームに値が復元されます（プリセットから読み込んだジョブも可）。定義に合わない手入力のジョブは `ID#DATA[@ms]` の文字列を直接編集します。更新しても、周期送信の ON/OFF と送信回数は引き継がれます（周期を空にした場合は OFF）。

## Devices タブ

`d` でプロトコルを選ぶと、定義の「状態報告 (`status = true`)」を受信したデバイスが自動で一覧に並びます（ODrive の node、VESC の controller id、RobStride の motor id、Damiao の id など）。デバイスごとに最新のフィードバックがデコードされて並びます。**プロトコルはデバイスごとに持てます。** 自動検出されたデバイスは選択中のプロトコルを使い、`n` で `odrive:1` / `vesc:35` / `robstride:rs03:0x7F`（プロトコル名:アドレス）の形で追加すれば、種類の違うデバイスを同じバスで同時に扱えます（アドレス単体なら選択中のプロトコル）。`t` で選択中デバイスのプロトコルを変更、`Del` で削除です。デバイスは `w` でプリセットに保存され、次回起動時に復元されます。

下のアクション一覧は、定義 (`[[action]]`) に基づく操作です。`f` で一覧を切り替えます。

| 種別 | 内容 | 操作 |
|---|---|---|
| `ping` | 疎通確認。応答までの時間を表示 | `Enter` |
| `poll` | 状態の取得 (ODrive の RTR 要求、RobStride の自動レポートなど) | `Enter`=1回 / `Space`=周期実行 |
| `cmd` | 指令値 (位置・速度・トルク・モード切替など) | `Enter` で値を入力 (周期を入れると送り続ける) |

周期実行は Transmit タブのジョブとして並ぶので、そこで確認・停止・編集できます。指令値を再度 `Enter` で開くと、実行中の値が初期値として入るので、そのまま調整できます。

## RobStride 公式 USB-CAN アダプタ

`--robstride-usb=/dev/ttyUSB0` で指定します (シリアル速度は `--serial-baud`、既定 921600)。フレームは `41 54 | (拡張ID<<3 | 0x04) 4バイト大エンディアン | DLC | データ | 0D 0A` の形式で、RobStride 公式の変換ツール (CAN-USB-data-conversion) のソースを元にしています。プリセットにも保存されます。

- 実機では未検証です。受信だけ先に試すのが安全です (Trace にフレームが出れば形式は合っています)。
- `b` キーまたは `--bitrate` で CAN のビットレートを変えられます。`41 54 3B <コード> 00 0D 0A` を送る方式で、コードは 01=1M / 02=500k / 03=250k / 04=125k / 05=5M / 06=4M / 07=3M / 08=2M です (使用者の報告。**1M と 500k 以外は実機で未確認**。5M〜2M は CAN FD のデータ速度と思われますが、canmon 自体は CAN 2.0 専用です)。`--bitrate` を省略するとアダプタの現在の設定のままで、画面上のビットレートは `-` と表示されます。
- 標準ID (11bit) と RTR の扱いは慣例からの推定です。RobStride の操作は拡張IDのみなので影響しません。

### RobStride の機種・FW の判別

Devices タブのアクション「機種・FW問い合わせ」(停止コマンドの byte1=0xC4、MotorStudio が接続時に送るもの) を実行すると、モータが `ModelInfo` で返します。FW バージョンは `0.<機種>.x.y` の形で、2番目の数字が機種番号です (RS02 の `0.2.3.20`、RS03 の `0.3.1.50` を実機ログで確認。RS00 は公式FW名から、RS01・RS04〜06 は番号順の推定)。**動作中のモータは停止します。** 応答を受けると、そのデバイスのプロトコルが機種に合わせて自動で切り替わります (例: `robstride:rs03` → `robstride:rs02`。値の範囲が機種ごとに違うため、受信済みの値は捨てられます)。MotorStudio が接続したときの応答が見えた場合も同じです。

RobStride の ID 変更は、Devices タブのアクション「設定: CAN ID 変更」(`new_id` を入力) で行います。変更後は新しい ID で応答するので、Devices に新しいデバイスとして現れます (古いエントリは `Del` で削除)。電源を入れ直すと元に戻る場合は「保存: パラメータ」も実行してください。

### RobStride のキャリブレーション

Devices タブのアクション「キャリブ: Encoder_Calib / DiffGear_Calib / Cog_Calib / QCog_Calib」で、MotorStudio と同じ操作を送れます。公式マニュアルに記載のないコマンドで、MotorStudio の通信ログから再現したものです (Encoder_Calib は type5、他の3つは type26 + 種類コード)。**モータが動くので、`Enter` を押すと警告が出て、もう一度 `Enter` で実行します** (他のキーで取消)。

| 操作 | 所要時間の目安 | 備考 |
|---|---|---|
| Encoder_Calib | 約35秒 | 終了後にモータが再起動。進行中は大量のデータ (type15/16) が流れる |
| DiffGear_Calib | 約6秒 | 再起動する |
| Cog_Calib | 約140秒 | 無負荷で。説明書 4.2.10 の手順 (`iq_test`=1 で再起動) が前提 |
| QCog_Calib | 3〜5分 | 終了時に再起動 |

DiffGear / Cog / QCog の対応 (type26 の種類コード 2 / 0 / 1) は、MotorStudio のボタンを押した順番と挙動からの推定で、1 つずつ単独で確かめたものではありません。

## FW Update タブ (RobStride OTA)

CAN 経由で RobStride モータのファームウェアを書き換えます。手順は公式の OTA.py（RobStride/Product_Information の OTA フォルダ）に従っています（UID 取得 → START → INFO → 8バイトずつ転送 → END。各段で ACK 待ち、タイムアウトは 2 秒×3 回、再送要求にも対応）。

| キー | 内容 |
|---|---|
| `f` | ファームウェア (.bin、最大 512KB) のパス。入力中に `Tab` でパス補完 (`~` 使用可。候補が複数なら共通部分まで進めて一覧を表示) |
| `i` / `H` | 更新するモータの ID / ホスト ID (既定 0xFD) |
| `Enter` | 更新開始 (確認の表示が出るので、もう一度 `Enter`) |
| `Esc` | 更新の中止 (中止するとモータは更新途中の状態になるので、再度更新が必要) |

更新中は周期送信を止め、`q` での終了も無効になります。データ転送フレームは Trace / Messages に載せません。ビットレートは機種に合わせて (通常 1Mbps)。**書き換えに失敗するとモータが起動しなくなることがあります。**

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
| ← → / Tab / 1-5 | Trace / Messages / Devices / Transmit / FW Update を切替 (← → は循環) |
| p / c | 一時停止 / クリア |
| / | フィルタ (例 `100-1FF,!123`, 16進) |
| b | ビットレート設定 (`500000` `250k` `1M`) |
| d / P | デコードするプロトコルを選択 (Transmit画面では d が削除なので P) |
| w | プリセット保存 |
| s | candump形式ログ保存 (`canmon-<unix>.log`) |
| m | **定義から送信フレームを作成** (後述) |
| a / x | 送信ジョブ追加 `ID#DATA[@周期ms]` (`123#DEADBEEF@100`, リモートは `123#R`) |
| e | 選択中の送信ジョブを編集 (定義に合えばフォーム、合わなければ文字列) |
| Enter / Space / d | 1回送信 / 周期ON-OFF / 削除 (Transmit画面) |
| ↑↓ PgUp/PgDn Home/End | スクロール (Trace末尾でEnd=追従) |
