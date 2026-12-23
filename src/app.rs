//! アプリ状態: トレース、メッセージ集計、フィルタ、送信ジョブ

use crate::can::{Bus, Event, Frame};
use anyhow::{Result, bail};
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::Receiver;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

mod devices;
mod ota;
#[cfg(test)]
mod tests;
mod transmit;

pub const TRACE_CAP: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Trace,
    Messages,
    Devices,
    Transmit,
    Fw,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::Trace, Tab::Messages, Tab::Devices, Tab::Transmit, Tab::Fw];
    pub fn title(self) -> &'static str {
        match self {
            Tab::Trace => "Trace",
            Tab::Messages => "Messages",
            Tab::Devices => "Devices",
            Tab::Transmit => "Transmit",
            Tab::Fw => "FW Update",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Filter,
    TxAdd,
    TxEdit,
    DevAdd,
    DevProto,
    FwFile,
    FwTarget,
    FwHost,
    SavePreset,
    Bitrate,
    Protocol,
}

pub enum Mode {
    Normal,
    Input(InputKind, String),
}

/// 1つのIDごとの集計 (Messagesビュー)
pub struct MsgStat {
    pub count: u64,
    pub last: Frame,
    pub prev_data: Vec<u8>,
    /// バイトごとに最後に値が変化した時刻
    pub changed_at: [f64; 64],
    pub period_ms: Option<f64>,
}

/// デバイスが送ってきた (または宛てた) メッセージの最新値
pub struct DevMsg {
    pub name: String,
    pub ts: f64,
    pub count: u64,
    pub fields: Vec<(String, String)>,
    /// true: デバイスからの状態報告 / false: ホストからの指令 (自分の送信を含む)
    pub status: bool,
}

pub struct Device {
    /// このデバイスをデコードするプロトコル (protos の添字)
    pub proto: usize,
    pub addr: i64,
    /// 状態報告を最後に受けた時刻 (手動追加で未受信なら None)
    pub last_seen: Option<f64>,
    pub rx: u64,
    pub msgs: Vec<DevMsg>,
    pub ping_sent: Option<f64>,
    pub ping_rtt_ms: Option<f64>,
}

/// 定義から送信フレームを組み立てるフォーム
pub enum BuildStage {
    Pick,
    Form,
}

pub struct Builder {
    pub stage: BuildStage,
    pub proto: usize,
    pub pick: usize,
    pub msg: usize,
    pub specs: Vec<crate::proto::FieldSpec>,
    pub vals: Vec<String>,
    /// 一度でも編集した項目か (未編集なら最初の入力で既定値を置き換える)
    pub touched: Vec<bool>,
    /// フォーム内の選択行。specs.len() が「周期[ms]」行
    pub sel: usize,
    pub period: String,
    /// Some(i): 既存の送信ジョブ i を編集中 (確定で置き換え)
    pub edit: Option<usize>,
    /// Some((アクション番号, デバイスアドレス)): Devices タブのアクションの入力中
    pub action: Option<(usize, i64)>,
    pub title: Option<String>,
}

pub struct TxJob {
    /// Devices タブのアクション由来のジョブ識別子 ("アドレス:アクション名")
    pub tag: Option<String>,
    pub text: String,
    pub frame: Frame,
    pub period_ms: Option<u64>,
    pub active: bool,
    pub next_due: f64,
    pub sent: u64,
}

#[derive(Default, Clone)]
pub struct Filter {
    pub raw: String,
    include: Vec<(u32, u32)>, // (id_lo, id_hi) 範囲
    exclude: Vec<(u32, u32)>,
}

impl Filter {
    /// 例: "100-1FF, 7E8, !123"  (16進)。空なら全通過。
    pub fn parse(s: &str) -> Result<Filter> {
        let mut f = Filter { raw: s.trim().to_string(), ..Default::default() };
        for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let (neg, tok) = match tok.strip_prefix('!') {
                Some(r) => (true, r.trim()),
                None => (false, tok),
            };
            let hex = |x: &str| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16);
            let range = match tok.split_once('-') {
                Some((a, b)) => (hex(a)?, hex(b)?),
                None => {
                    let v = hex(tok)?;
                    (v, v)
                }
            };
            if range.0 > range.1 {
                bail!("範囲が逆です: {tok}");
            }
            if neg { f.exclude.push(range) } else { f.include.push(range) }
        }
        Ok(f)
    }

    pub fn matches(&self, fr: &Frame) -> bool {
        let inr = |v: &[(u32, u32)]| v.iter().any(|&(a, b)| (a..=b).contains(&fr.id));
        if inr(&self.exclude) {
            return false;
        }
        self.include.is_empty() || inr(&self.include)
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }
}

pub struct App {
    pub iface: String,
    /// 保存用に覚えておく接続設定 (filter/tx は保存時に現在値を詰める)
    pub conn: crate::preset::Preset,
    pub preset_name: Option<String>,
    /// 現在のビットレート (不明なら None)
    pub bitrate: Option<u32>,
    pub builder: Option<Builder>,
    /// キー: (プロトコル, アドレス)。デバイスごとに別のプロトコルを持てる
    pub devices: BTreeMap<(usize, i64), Device>,
    pub dev_sel: usize,
    pub act_sel: usize,
    /// Devices タブで操作対象がアクション一覧か (false: デバイス一覧)
    pub dev_focus_actions: bool,
    /// 確認待ちのアクション (プロトコル, アドレス, アクション番号)。もう一度 Enter で実行
    pub act_confirm: Option<(usize, i64, usize)>,
    pub protos: Vec<crate::proto::Proto>,
    /// 有効なプロトコル定義 (protos の添字)
    pub active: Option<usize>,
    pub bus: Bus,
    pub rx: Receiver<Event>,
    pub start: Instant,
    pub base_unix: f64,

    pub tab: Tab,
    pub mode: Mode,
    pub paused: bool,
    pub filter: Filter,
    pub status: String,

    pub trace: VecDeque<Frame>,
    /// 末尾から何行さかのぼって表示しているか (0 = 追従)
    pub scroll_back: usize,
    pub msgs: BTreeMap<(u32, bool), MsgStat>,
    pub msg_sel: usize,
    pub tx_jobs: Vec<TxJob>,
    pub tx_sel: usize,

    pub total: u64,
    pub fps: f64,
    fps_count: u64,
    fps_t: f64,
    pub quit: bool,
    /// FW Update タブ: ファイル・対象ID・ホストID、実行中の更新
    pub fw_path: String,
    pub fw_target: u8,
    pub fw_host: u8,
    pub fw_confirm: bool,
    pub fw: Option<crate::fw::Ota>,
}

impl App {
    pub fn new(iface: String, bus: Bus, rx: Receiver<Event>, start: Instant) -> Self {
        let base_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        App {
            iface,
            conn: Default::default(),
            preset_name: None,
            bitrate: None,
            builder: None,
            devices: BTreeMap::new(),
            dev_sel: 0,
            act_sel: 0,
            dev_focus_actions: false,
            act_confirm: None,
            protos: Vec::new(),
            active: None,
            bus,
            rx,
            start,
            base_unix,
            tab: Tab::Trace,
            mode: Mode::Normal,
            paused: false,
            filter: Filter::default(),
            status: "下部のキー一覧を参照".into(),
            trace: VecDeque::new(),
            scroll_back: 0,
            msgs: BTreeMap::new(),
            msg_sel: 0,
            tx_jobs: Vec::new(),
            tx_sel: 0,
            total: 0,
            fps: 0.0,
            fps_count: 0,
            fps_t: 0.0,
            quit: false,
            fw_path: String::new(),
            fw_target: 1,
            fw_host: 0xFD,
            fw_confirm: false,
            fw: None,
        }
    }

    pub fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// 受信キューを取り込み、周期送信を実行する。毎ループ呼ぶ。
    pub fn tick(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Frame(f) => {
                    self.fw_feed(&f);
                    // 書き込み中のデータ転送フレームは数万件になるので、Trace/Messages には載せない
                    if !self.paused && !self.fw_bulk(&f) {
                        self.ingest(f);
                    }
                }
                Event::Error(e) => self.status = e,
            }
        }
        let now = self.now();
        if now - self.fps_t >= 1.0 {
            self.fps = self.fps_count as f64 / (now - self.fps_t);
            self.fps_count = 0;
            self.fps_t = now;
        }
        let out = self.fw.as_mut().map(|o| o.on_tick(now)).unwrap_or_default();
        self.fw_send(out);
        if !self.fw_running() {
            self.run_cyclic(now);
        }
    }

    fn ingest(&mut self, f: Frame) {
        self.total += 1;
        self.fps_count += 1;
        self.track_device(&f);

        let key = (f.id, f.ext);
        let st = self.msgs.entry(key).or_insert_with(|| MsgStat {
            count: 0,
            last: f.clone(),
            prev_data: vec![],
            changed_at: [f64::NEG_INFINITY; 64],
            period_ms: None,
        });
        if st.count > 0 {
            let dt = (f.ts - st.last.ts) * 1000.0;
            st.period_ms = Some(match st.period_ms {
                Some(p) => p * 0.8 + dt * 0.2,
                None => dt,
            });
            for (i, b) in f.data.iter().enumerate().take(64) {
                if st.last.data.get(i) != Some(b) {
                    st.changed_at[i] = f.ts;
                }
            }
        }
        st.prev_data = std::mem::take(&mut st.last.data);
        st.count += 1;
        st.last = f.clone();

        if self.trace.len() >= TRACE_CAP {
            self.trace.pop_front();
        }
        // 過去を見ているときは、新着で表示位置が流れないようにする
        if self.scroll_back > 0 && self.filter.matches(&f) {
            self.scroll_back += 1;
        }
        self.trace.push_back(f);
    }

    pub fn clear(&mut self) {
        self.trace.clear();
        self.msgs.clear();
        self.scroll_back = 0;
        self.msg_sel = 0;
        self.total = 0;
        self.status = "クリアしました".into();
    }

    pub fn filtered_len(&self) -> usize {
        if self.filter.is_empty() {
            self.trace.len()
        } else {
            self.trace.iter().filter(|f| self.filter.matches(f)).count()
        }
    }

    pub fn save_log(&mut self) {
        let name = format!("canmon-{}.log", self.base_unix as u64);
        let body: String = self
            .trace
            .iter()
            .filter(|f| !f.err && self.filter.matches(f))
            .map(|f| f.candump_line(&self.iface, self.base_unix) + "\n")
            .collect();
        self.status = match std::fs::write(&name, body) {
            Ok(()) => format!("保存しました: {name}"),
            Err(e) => format!("保存失敗: {e}"),
        };
    }

    pub fn active_proto(&self) -> Option<&crate::proto::Proto> {
        self.active.and_then(|i| self.protos.get(i))
    }

    pub fn decode(&self, f: &Frame) -> Option<crate::proto::Decoded> {
        self.active_proto()?.decode(f)
    }

    /// 名前 ("odrive" / "robstride:rs03") からプロトコルの添字を引く。モデル省略時はその名前の先頭。
    pub fn find_proto(&self, name: &str) -> Option<usize> {
        let name = name.trim();
        self.protos
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(name))
            .or_else(|| self.protos.iter().position(|p| p.name.split(':').next().is_some_and(|b| b.eq_ignore_ascii_case(name))))
    }

    /// 名前 ("odrive" / "robstride:rs03") からプロトコルを選ぶ。空ならOFF。
    /// モデルを省略した場合は、その名前の先頭(=default_model)を使う。
    pub fn set_protocol(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("off") {
            self.active = None;
            self.conn.protocol = None;
            self.status = "デコード OFF".into();
            return;
        }
        match self.find_proto(name) {
            Some(i) => {
                self.act_sel = 0;
                self.active = Some(i);
                let n = self.protos[i].name.clone();
                self.conn.protocol = Some(n.clone());
                self.status = format!("デコード: {n}");
            }
            None => {
                let names: Vec<_> = self.protos.iter().map(|p| p.name.as_str()).collect();
                self.status = format!("不明なプロトコル {name:?}。利用可能: {}", names.join(", "));
            }
        }
    }

    pub fn set_bitrate(&mut self, text: &str) {
        let res = crate::can::parse_bitrate(text).and_then(|bps| self.bus.set_bitrate(&self.iface, bps).map(|_| bps));
        self.status = match res {
            Ok(bps) => {
                self.bitrate = Some(bps);
                self.conn.bitrate = Some(bps);
                format!("ビットレートを {} bps に設定しました", bps)
            }
            Err(e) => format!("ビットレート設定失敗: {e}"),
        };
    }

    pub fn save_preset(&mut self, name: &str) {
        let mut p = self.conn.clone();
        p.filter = (!self.filter.raw.is_empty()).then(|| self.filter.raw.clone());
        p.tx = self.tx_jobs.iter().map(|j| j.text.clone()).collect();
        p.devices = self.devices.values().map(|d| format!("{}:{}", self.protos[d.proto].name, d.addr)).collect();
        self.status = match crate::preset::save(name, &p) {
            Ok(path) => {
                self.preset_name = Some(name.to_string());
                format!("プリセット {name} を保存しました: {}", path.display())
            }
            Err(e) => format!("保存失敗: {e}"),
        };
    }
}

impl Device {
    pub fn new(proto: usize, addr: i64) -> Self {
        Device { proto, addr, last_seen: None, rx: 0, msgs: Vec::new(), ping_sent: None, ping_rtt_ms: None }
    }
}
