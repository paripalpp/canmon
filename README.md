# canmon

ratatui製のCANモニタ (Cangaroo風)。フレームの表示・送信に加えて、プロトコル定義に基づくデコード、デバイスごとの操作 (ping / 状態取得 / 指令値)、RobStride 向けのキャリブレーションとファームウェア更新ができます。

- **モニタ**: Trace (時系列) / Messages (IDごとの集計) / フィルタ / 一時停止 / ログ保存
- **プロトコルのデコード**: 独自のTOML定義で、ID内のビットも含めて解釈 (robstride, damiao, odrive, vesc)
- **送信**: 手入力、または定義から値を入力して組み立て。周期送信、編集、プリセット保存
- **Devices**: 接続中のデバイスの検出、フィードバック表示、アクション実行
- **RobStride**: 機種・FW の判別、ID 変更、キャリブレーション、CAN 経由のファームウェア更新

## 目次

1. [インストールと起動](#インストールと起動)
2. [画面とキー操作](#画面とキー操作)
3. [プリセット](#プリセット)
4. [プロトコルのデコード](#プロトコルのデコード-独自定義)
5. [Devices タブ](#devices-タブ)
6. [RobStride 向けの機能](#robstride-向けの機能)
7. [通信キャプチャツール](#通信キャプチャツール)
8. [実機での確認状況](#実機での確認状況)

## インストールと起動

```
cargo install --path .           # ~/.cargo/bin/canmon に入る (プロトコル定義は実行ファイルに組み込み済み)
cargo run --release -- <引数>    # インストールせずに実行する場合
```

| 接続先 | 起動 |
|---|---|
| デモ信号 | `canmon` |
| SocketCAN (`vcan0` も可) | `canmon can0` |
| CANable (slcanファーム) | `canmon --canable=/dev/ttyACM0 --bitrate=500000` |
| RobStride 公式 USB-CAN アダプタ | `canmon --robstride-usb=/dev/ttyUSB0` (シリアル速度は `--serial-baud`、既定 921600) |

仮想CANで試す:
```
sudo modprobe vcan && sudo ip link add vcan0 type vcan && sudo ip link set up vcan0
cangen vcan0 -g 10 -I 123 -L 8      # can-utils
```

その他のオプション: `--protocol <名前>` (デコードに使うプロトコル)、`--defs FILE` (追加の定義ファイル)、`--list-protocols`、`-p/--preset`、`--no-preset`、`--list-presets`。

## 画面とキー操作

画面は 5 つのタブです: **Trace** / **Messages** / **Devices** / **Transmit** / **FW Update**。

| キー | 動作 |
|---|---|
| ← → / Tab / 1-5 | タブの切替 (← → は循環) |
| ↑↓ PgUp/PgDn Home/End | 移動・スクロール (Trace末尾でEnd=追従) |
| p / c | 一時停止 / クリア |
| / | フィルタ (例 `100-1FF,!123`, 16進) |
| b | ビットレート設定 (`500000` `250k` `1M`) |
| d / P | デコードするプロトコルを選択 (Transmit画面では d が削除なので P) |
| w | プリセット保存 |
| s | candump形式ログ保存 (`canmon-<unix>.log`) |
| m | 定義から送信フレームを作成 ([後述](#定義から送信メッセージを作る)) |
| a / x | 送信ジョブ追加 `ID#DATA[@周期ms]` (`123#DEADBEEF@100`, リモートは `123#R`) |
| e | 選択中の送信ジョブを編集 (定義に合えばフォーム、合わなければ文字列) |
| Enter / Space / d | 1回送信 / 周期ON-OFF / 削除 (Transmit画面) |
| q | 終了 (FW更新中は無効) |

Devices と FW Update のキーは、それぞれの節にあります。

## プリセット

接続先・ビットレート・フィルタ・送信ジョブ・デバイスを `~/.config/canmon/presets/<name>.toml` に保存できます。
TUIで `w` → 名前を入力 (初期値 `default`)。名前が **`default`** なら、引数なしで起動したときに自動で読み込まれます。

```
canmon                      # default プリセットがあれば自動適用
canmon -p bench             # 名前を指定
canmon --no-preset          # default を使わない
canmon --list-presets       # 一覧
canmon can1 -p bench        # コマンドライン指定 (接続先/--bitrate) はプリセットより優先
```
送信ジョブは停止状態で読み込まれます (起動と同時に勝手に送信しません)。

## プロトコルのデコード (独自定義)

ID内のビットも含めて解釈する独自のTOML定義で、フレームの意味を表示します。組み込み: `robstride`(`:rs00`〜`:rs06`), `damiao`(`:dm4310` など), `odrive`(0.6.x), `odrive-0.5`, `vesc`。
形式と出典は [defs/README.md](defs/README.md)。自分の定義は `~/.config/canmon/defs/*.toml` に置くか `--defs FILE` で指定します (組み込みと同名なら上書き)。

```
canmon can0 --protocol vesc
canmon --canable=/dev/ttyACM0 --protocol robstride:rs03
canmon --list-protocols
```
TUIでは `d` で切替 (空=OFF)。Trace に Decoded 列、Messages では選択行のシグナル一覧が下に出ます。`w` でプリセットに保存されます。

0 をまたぐ範囲の値 (RobStride の位置・速度・トルク、Damiao の MIT など) は、中央の生値 (0x8000) をちょうど 0 として扱います。メーカーの式とは中央付近で最大半 LSB だけ表示値が違います (両端は一致)。

### 定義から送信メッセージを作る

`d` でプロトコルを選んだ状態で `m` を押すと、そのプロトコルのメッセージ一覧が出ます。選ぶと各フィールドの入力フォームになり、物理値（`12.5`、`-1.2`）・列挙名（`CLOSED_LOOP_CONTROL`）・フラグ（`A|B`）を入れるだけで、ID と データ部へのビット配置、スケール変換を自動で行います。下のプレビューに `ID#DATA` とデコード結果が出ます。`Enter` で Transmit のジョブに追加され、`period[ms]` を入れれば周期送信にもなります。範囲外の値はエラー表示になります。

### 送信ジョブの編集

Transmit 画面で行を選んで `e`。有効なプロトコルの定義に合うフレームなら、作成時と同じフォームに値が復元されます（プリセットから読み込んだジョブも可）。定義に合わない手入力のジョブは `ID#DATA[@ms]` の文字列を直接編集します。更新しても、周期送信の ON/OFF と送信回数は引き継がれます（周期を空にした場合は OFF）。

## Devices タブ

`d` でプロトコルを選ぶと、定義の「状態報告 (`status = true`)」を受信したデバイスが自動で一覧に並びます（ODrive の node、VESC の controller id、RobStride の motor id、Damiao の id など）。デバイスごとに最新のフィードバックがデコードされて並びます。

**プロトコルはデバイスごとに持てます。** 自動検出されたデバイスは選択中のプロトコルを使います。`n` で `odrive:1` / `vesc:35` / `robstride:rs03:0x7F`（プロトコル名:アドレス）の形で追加すれば、種類の違うデバイスを同じバスで同時に扱えます（アドレス単体なら選択中のプロトコル）。同じ種類 (例: `robstride:rs02` と `robstride:rs03`) で同じアドレスは、同じデバイスとして扱い、重複して並びません。

| キー | 動作 |
|---|---|
| ↑↓ | 一覧 / アクションの選択 |
| Enter / f | 一覧 → アクションへ移動 / (アクション上で) 実行・値入力 |
| n / t / Del | デバイスの追加 / プロトコル変更 / 削除 |
| Space | アクションの周期実行 ON/OFF |

デバイスは `w` でプリセットに保存され、次回起動時に復元されます。

下のアクション一覧は、定義 (`[[action]]`) に基づく操作です。

| 種別 | 内容 | 操作 |
|---|---|---|
| `ping` | 疎通確認。応答までの時間を表示 | `Enter` |
| `poll` | 状態の取得 (ODrive の RTR 要求、RobStride の自動レポートなど) | `Enter`=1回 / `Space`=周期実行 |
| `cmd` | 指令値 (位置・速度・トルク・モード切替など) | `Enter` で値を入力 (周期を入れると送り続ける) |

周期実行は Transmit タブのジョブとして並ぶので、そこで確認・停止・編集できます。指令値を再度 `Enter` で開くと、実行中の値が初期値として入るので、そのまま調整できます。モータが動く操作など、定義で `confirm` が指定されたアクションは、警告が出て、もう一度 `Enter` で実行します (他のキーで取消)。

## RobStride 向けの機能

### 公式 USB-CAN アダプタ

`--robstride-usb=/dev/ttyUSB0` で指定します (シリアル速度は `--serial-baud`、既定 921600)。フレームは `41 54 | (拡張ID<<3 | 0x04) 4バイト大エンディアン | DLC | データ | 0D 0A` の形式で、RobStride 公式の変換ツール (CAN-USB-data-conversion) のソースを元にしています。プリセットにも保存されます。

- `b` キーまたは `--bitrate` で CAN のビットレートを変えられます。`41 54 3B <コード> 00 0D 0A` を送る方式で、コードは 01=1M / 02=500k / 03=250k / 04=125k / 05=5M / 06=4M / 07=3M / 08=2M です (使用者の報告。5M〜2M は CAN FD のデータ速度と思われますが、canmon 自体は CAN 2.0 専用です)。`--bitrate` を省略するとアダプタの現在の設定のままで、画面上のビットレートは `-` と表示されます。
- 標準ID (11bit) と RTR の扱いは慣例からの推定です。RobStride の操作は拡張IDのみなので影響しません。

### 機種・FW の判別

Devices タブのアクション「機種・FW問い合わせ」(停止コマンドの byte1=0xC4、MotorStudio が接続時に送るもの) を実行すると、モータが `ModelInfo` で返します。FW バージョンは `0.<機種>.x.y` の形で、2番目の数字が機種番号です (RS02 の `0.2.3.20`、RS03 の `0.3.1.50` を実機ログで確認。RS00 は公式FW名から、RS01・RS04〜06 は番号順の推定)。**動作中のモータは停止します。**

応答を受けると、そのデバイスのプロトコルが機種に合わせて自動で切り替わります (例: `robstride:rs03` → `robstride:rs02`。値の範囲が機種ごとに違うため、受信済みの値は捨てられます)。MotorStudio が接続したときの応答が見えた場合も同じです。

### ID の変更

Devices タブのアクション「設定: CAN ID 変更」(`new_id` を入力) で行います。変更後は新しい ID で応答するので、Devices に新しいデバイスとして現れます (古いエントリは `Del` で削除)。電源を入れ直すと元に戻る場合は「保存: パラメータ」も実行してください。

### キャリブレーション

Devices タブのアクション「キャリブ: Encoder_Calib / DiffGear_Calib / Cog_Calib / QCog_Calib」で、MotorStudio と同じ操作を送れます。公式マニュアルに記載のないコマンドで、MotorStudio の通信ログから再現したものです (Encoder_Calib は type5、他の3つは type26 + 種類コード: DiffGear=2 / Cog=0 / QCog=1)。**モータが動くので、`Enter` を押すと警告が出て、もう一度 `Enter` で実行します。** 無負荷にして固定してから行ってください。

| 操作 | 所要時間の目安 | 備考 |
|---|---|---|
| Encoder_Calib | 約35秒 | 終了後にモータが再起動。進行中は大量のデータ (type15/16) が流れる |
| DiffGear_Calib | 約6秒 | 再起動する |
| Cog_Calib | 約140秒 | 説明書 4.2.10 の手順 (`iq_test`=1 で再起動) が前提 |
| QCog_Calib | 3〜5分 | 終了時に再起動 |

### FW Update タブ (ファームウェア更新)

CAN 経由で RobStride モータのファームウェアを書き換えます。手順は公式の OTA.py（RobStride/Product_Information の OTA フォルダ）に従っています（UID 取得 → START → INFO → 8バイトずつ転送 → END。各段で ACK 待ち、タイムアウトは 2 秒×3 回、再送要求にも対応）。CAN 2.0 のみで、CAN FD 版 (FDOTA.py) には対応していません。

| キー | 内容 |
|---|---|
| `f` | ファームウェア (.bin、最大 512KB) のパス。入力中に `Tab` でパス補完 (`~` 使用可。候補が複数なら共通部分まで進めて一覧を表示) |
| `i` / `H` | 更新するモータの ID / ホスト ID (既定 0xFD) |
| `Enter` | 更新開始 (確認の表示が出るので、もう一度 `Enter`) |
| `Esc` | 更新の中止 (中止するとモータは更新途中の状態になるので、再度更新が必要) |

更新中は周期送信を止め、`q` での終了も無効になります。データ転送フレームは Trace / Messages に載せません。ビットレートは機種に合わせて (通常 1Mbps)。**書き換えに失敗するとモータが起動しなくなることがあります。**

## 通信キャプチャツール

`tools/` に、純正ソフト (MotorStudio など) とアダプタの通信を記録・デコードするスクリプトがあります (未知のコマンドの解析用)。

- `tools/usbmon_tap.py` (Linux): カーネルの usbmon で USB の転送を読み取ります。純正ソフトの動作に影響しません。`sudo modprobe usbmon` と debugfs のマウントのあと、`sudo python3 tools/usbmon_tap.py --log tap.log` を実行してから、純正ソフトで操作します。
- `tools/serial_tap.py`: 仮想シリアルポートを挟んで中継しながら記録します (pyserial が必要)。ポート一覧を udev で作るソフトからは、仮想ポートが見えないことがあります。

RobStride の AT 形式 (`41 54 …`) をデコードして、通信タイプ名も付けて表示します。

## 実機での確認状況

| 項目 | 状況 |
|---|---|
| CANable (slcan) での送受信 | 確認済み |
| RobStride 公式 USB-CAN アダプタ (受信・送信・ビットレート 1M/500k) | 確認済み |
| RobStride の機種・FW の読み取り (RS02 / RS03) | 確認済み |
| RobStride のキャリブレーション 4 種 (RS02 / RS03) | 確認済み (MotorStudio と同じ動き) |
| ビットレート 250k 以下・5M〜2M (USB-CAN アダプタ) | 未確認 (使用者の報告に基づく) |
| RobStride の ID 変更 / 機種による自動切替 / FW Update | 未確認 (擬似デバイスでのテストのみ) |
| damiao / odrive / vesc の定義 | 未確認 (公式資料・ソースに基づく。VESC はソースで確認) |
