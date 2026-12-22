//! アプリ状態: トレース、メッセージ集計、フィルタ、送信ジョブ

use crate::can::{Bus, Event, Frame};
use anyhow::{Result, bail};
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::Receiver;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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

    pub fn fw_running(&self) -> bool {
        self.fw.as_ref().is_some_and(|o| o.phase.running())
    }

    /// 更新中のデータ転送フレーム (ING) か
    fn fw_bulk(&self, f: &Frame) -> bool {
        self.fw_running() && crate::fw::mode_of(f) == Some(crate::fw::MODE_ING)
    }

    fn fw_feed(&mut self, f: &Frame) {
        let now = self.now();
        let out = self.fw.as_mut().map(|o| o.on_frame(f, now)).unwrap_or_default();
        self.fw_send(out);
    }

    fn fw_send(&mut self, frames: Vec<Frame>) {
        for mut f in frames {
            f.ts = self.now();
            f.tx = true;
            if let Err(e) = self.bus.send(&f) {
                let now = self.now();
                if let Some(o) = self.fw.as_mut() {
                    o.abort(now, format!("送信エラー: {e}"));
                }
                self.status = format!("FW更新を中止: 送信エラー: {e}");
                return;
            }
            if !self.paused && !self.fw_bulk(&f) {
                self.ingest(f);
            }
        }
    }

    /// FW更新を開始する (確認は呼び出し側)
    pub fn fw_start(&mut self) {
        self.fw_confirm = false;
        if self.fw_running() {
            return;
        }
        let path = crate::fw::expand_tilde(self.fw_path.trim());
        if path.is_empty() {
            self.status = "ファームウェアのファイルを指定してください (f)".into();
            return;
        }
        let bin = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.status = format!("{path}: 読めません: {e}");
                return;
            }
        };
        match crate::fw::Ota::new(bin, self.fw_target, self.fw_host) {
            Ok(mut o) => {
                let now = self.now();
                let first = o.start(now);
                self.fw = Some(o);
                self.fw_send(first);
                self.status = "FW更新を開始しました。電源を切らず、バスを触らないでください".into();
            }
            Err(e) => self.status = e,
        }
    }

    /// 更新を中止する。プロトコルに中止コマンドは無いので、ホストが送るのを止めるだけ。
    pub fn fw_abort(&mut self) {
        let now = self.now();
        if let Some(o) = self.fw.as_mut() {
            o.abort(now, "ユーザーが中止".into());
        }
        self.fw_confirm = false;
    }

    /// "3" / "0x03" を 0..=255 に
    pub fn parse_id8(s: &str) -> Option<u8> {
        let s = s.trim();
        match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(h) => u8::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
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

    pub fn open_builder(&mut self) {
        let Some(pi) = self.active else {
            self.status = "先に d でプロトコルを選んでください (例: odrive, vesc)".into();
            return;
        };
        if self.protos[pi].message_list().is_empty() {
            self.status = "この定義にはメッセージがありません".into();
            return;
        }
        self.tab = Tab::Transmit;
        self.builder = Some(Builder {
            stage: BuildStage::Pick,
            proto: pi,
            pick: 0,
            msg: 0,
            specs: vec![],
            vals: vec![],
            touched: vec![],
            sel: 0,
            period: String::new(),
            edit: None,
            action: None,
            title: None,
        });
    }

    pub fn builder_select(&mut self) {
        let Some(b) = &mut self.builder else { return };
        b.msg = b.pick;
        b.specs = self.protos[b.proto].form(b.msg);
        b.vals = b.specs.iter().map(|s| s.default.clone()).collect();
        b.touched = vec![false; b.specs.len()];
        b.sel = 0;
        b.period.clear();
        b.stage = BuildStage::Form;
    }

    /// 現在のフォーム内容から作れるフレーム (または理由)
    pub fn builder_preview(&self) -> Option<Result<Frame>> {
        let b = self.builder.as_ref()?;
        if !matches!(b.stage, BuildStage::Form) {
            return None;
        }
        Some(match b.action {
            Some((ai, addr)) => self.protos[b.proto].encode_action(ai, addr, &Self::user_map(b)),
            None => self.protos[b.proto].encode(b.msg, &b.vals),
        })
    }

    fn user_map(b: &Builder) -> BTreeMap<String, String> {
        b.specs.iter().zip(&b.vals).map(|(s, v)| (s.name.clone(), v.clone())).collect()
    }

    // ---------------------------------------------------------------- Devices

    /// 登録済みデバイスが使う全プロトコルと、選択中のプロトコル (自動検出用) でデコードを試す
    fn track_device(&mut self, f: &Frame) {
        if self.devices.is_empty() && self.active.is_none() {
            return;
        }
        let mut pis: Vec<usize> = self.devices.keys().map(|k| k.0).collect();
        pis.extend(self.active);
        pis.sort_unstable();
        pis.dedup();
        for pi in pis {
            if self.track_with(pi, f) {
                break;
            }
        }
    }

    /// プロトコルのファミリー名 ("robstride:rs03" → "robstride")
    fn family(&self, pi: usize) -> &str {
        self.protos[pi].name.split(':').next().unwrap_or("")
    }

    /// 同じファミリー (機種違いを含む) で同じアドレスのデバイスが、`except` 以外にあるか。
    /// 機種違いは同じバス上の同じアドレスに共存できない (同一の物理デバイス) ので、重複扱いにする。
    fn family_dev(&self, pi: usize, addr: i64, except: Option<(usize, i64)>) -> Option<(usize, i64)> {
        let fam = self.family(pi);
        self.devices.keys().copied().find(|k| k.1 == addr && Some(*k) != except && self.family(k.0) == fam)
    }

    /// 戻り値: デバイスのプロトコルを切り替えた (このフレームの処理はここで終わり)
    fn track_with(&mut self, pi: usize, f: &Frame) -> bool {
        let Some(d) = self.protos[pi].decode(f) else { return false };
        let Some(addr) = d.addr else { return false };
        let status = d.status && !f.tx;
        let key = (pi, addr);
        if !self.devices.contains_key(&key) {
            // 未登録デバイスは、選択中のプロトコルの状態報告でだけ自動検出する
            // (同じアドレスに別機種で登録済みなら、同じデバイスなので追加しない)
            if !status || self.active != Some(pi) || self.family_dev(pi, addr, None).is_some() {
                return false;
            }
            self.devices.insert(key, Device::new(pi, addr));
        }
        let dev = self.devices.get_mut(&key).unwrap();
        if status {
            dev.last_seen = Some(f.ts);
            dev.rx += 1;
            if let Some(t) = dev.ping_sent.take() {
                dev.ping_rtt_ms = Some(((f.ts - t) * 1000.0).max(0.0));
            }
        }
        let mut fields = d.ids.clone();
        fields.extend(d.fields.iter().cloned());
        match dev.msgs.iter_mut().find(|m| m.name == d.name && m.status == status) {
            Some(m) => {
                m.ts = f.ts;
                m.count += 1;
                m.fields = fields;
            }
            None => dev.msgs.push(DevMsg { name: d.name.clone(), ts: f.ts, count: 1, fields, status }),
        }
        status && self.auto_model(pi, addr, &d)
    }

    /// 追加: "5" (選択中のプロトコル) / "odrive:1" / "robstride:rs03:127" (プロトコル名:アドレス)
    pub fn add_device(&mut self, text: &str) {
        let t = text.trim();
        let (pname, addr_s) = match t.rsplit_once(':') {
            Some((p, a)) => (Some(p), a),
            None => (None, t),
        };
        let Some(pi) = (match pname {
            Some(p) => self.find_proto(p),
            None => self.active,
        }) else {
            self.status = match pname {
                Some(p) => format!("不明なプロトコル {p:?}"),
                None => "プロトコル名を付けてください (例: odrive:1)。または d で選択".into(),
            };
            return;
        };
        let addr_s = addr_s.trim();
        let v = match addr_s.strip_prefix("0x") {
            Some(h) => i64::from_str_radix(h, 16),
            None => addr_s.parse(),
        };
        match v {
            Ok(a) if a >= 0 => {
                if let Some(k) = self.family_dev(pi, a, Some((pi, a))) {
                    self.dev_sel = self.devices.keys().position(|x| *x == k).unwrap_or(0);
                    self.status = format!("アドレス {a} は既に {} で登録されています。変えるなら t でプロトコルを変更してください", self.protos[k.0].name);
                    return;
                }
                self.devices.entry((pi, a)).or_insert_with(|| Device::new(pi, a));
                self.dev_sel = self.devices.keys().position(|k| *k == (pi, a)).unwrap_or(0);
                self.status = format!("デバイス {}:{a} を追加しました。Ping で疎通を確認できます", self.protos[pi].name);
            }
            _ => self.status = "書式: アドレス / プロトコル名:アドレス (例: 5, odrive:1, robstride:rs03:0x7F)".into(),
        }
    }

    /// 選択中デバイスのプロトコルを変更する (アドレスと周期ジョブはそのまま)
    pub fn set_device_protocol(&mut self, name: &str) {
        let Some(key) = self.sel_dev() else { return };
        let Some(pi) = self.find_proto(name) else {
            self.status = format!("不明なプロトコル {:?}。利用可能: {}", name.trim(), self.protos.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
            return;
        };
        if pi == key.0 {
            return;
        }
        if self.family_dev(pi, key.1, Some(key)).is_some() {
            self.status = format!("{}:{} は既にあります", self.protos[pi].name, key.1);
            return;
        }
        self.retarget_device(key, pi, true);
        self.act_sel = 0;
        self.status = format!("デバイス {} のプロトコルを {} にしました", key.1, self.protos[pi].name);
    }

    /// デバイスのプロトコルを付け替える。旧プロトコルのアクションの周期ジョブは意味が変わるので止める。
    /// `reset` が false なら受信済みの状態を引き継ぐ。選択中のデバイスだったなら選択も追従する。
    fn retarget_device(&mut self, key: (usize, i64), pi: usize, reset: bool) {
        let was_sel = self.sel_dev() == Some(key);
        let old = format!("{}:{}:", self.protos[key.0].name, key.1);
        for j in self.tx_jobs.iter_mut().filter(|j| j.tag.as_deref().is_some_and(|t| t.starts_with(&old))) {
            j.active = false;
        }
        let mut dev = self.devices.remove(&key).unwrap_or_else(|| Device::new(pi, key.1));
        dev.proto = pi;
        if reset {
            dev = Device::new(pi, key.1);
        }
        self.devices.insert((pi, key.1), dev);
        if was_sel {
            self.dev_sel = self.devices.keys().position(|k| *k == (pi, key.1)).unwrap_or(0);
        }
    }

    /// ModelInfo (機種・FW応答) の機種名から、同じファミリーの機種別プロトコルへ切り替える。
    /// 切り替えたら true。
    fn auto_model(&mut self, pi: usize, addr: i64, d: &crate::proto::Decoded) -> bool {
        if d.name != "ModelInfo" {
            return false;
        }
        let Some((_, v)) = d.fields.iter().find(|(k, _)| k == "model") else { return false };
        let model = v.split('(').next().unwrap_or("").trim().to_ascii_lowercase();
        let want = format!("{}:{model}", self.family(pi));
        let Some(np) = self.protos.iter().position(|p| p.name == want) else { return false };
        let key = (pi, addr);
        if np == pi || self.family_dev(np, addr, Some(key)).is_some() {
            return false;
        }
        // 機種が変わると値の範囲 (トルク等) が変わるので、受信済みの値は捨てる。ModelInfo は残す
        self.retarget_device(key, np, false);
        if let Some(dev) = self.devices.get_mut(&(np, addr)) {
            dev.msgs.retain(|m| m.name == "ModelInfo");
        }
        self.status = format!("デバイス {addr} を {want} に切り替えました (ModelInfo: {v})");
        true
    }

    pub fn remove_device(&mut self) {
        if let Some(k) = self.sel_dev() {
            self.devices.remove(&k);
            self.dev_sel = self.dev_sel.min(self.devices.len().saturating_sub(1));
        }
    }

    pub fn sel_dev(&self) -> Option<(usize, i64)> {
        self.devices.keys().nth(self.dev_sel).copied()
    }

    pub fn sel_device(&self) -> Option<&Device> {
        self.sel_dev().and_then(|k| self.devices.get(&k))
    }

    fn action_tag(&self, pi: usize, addr: i64, name: &str) -> String {
        format!("{}:{addr}:{name}", self.protos[pi].name)
    }

    /// アクションに対応する周期ジョブ (あれば)
    pub fn action_job(&self, key: (usize, i64), ai: usize) -> Option<&TxJob> {
        let name = &self.protos.get(key.0)?.actions.get(ai)?.name;
        let tag = self.action_tag(key.0, key.1, name);
        self.tx_jobs.iter().find(|j| j.tag.as_deref() == Some(tag.as_str()))
    }

    /// アクション一覧で Enter: 入力項目があればフォーム、無ければ即送信
    pub fn action_start(&mut self) {
        let Some((pi, addr)) = self.sel_dev() else {
            self.status = "デバイスを選択してください (n で手動追加)".into();
            return;
        };
        let ai = self.act_sel;
        let Some(act) = self.protos[pi].actions.get(ai) else { return };
        if let Some(warn) = act.confirm.clone() {
            if self.act_confirm != Some((pi, addr, ai)) {
                self.status = format!("⚠ {}: {warn}  → 実行するならもう一度 Enter (他のキーで取消)", act.name);
                self.act_confirm = Some((pi, addr, ai));
                return;
            }
        }
        self.act_confirm = None;
        let title = format!("{} → {}", act.name, addr);
        let specs = self.protos[pi].action_form(ai);
        if specs.is_empty() {
            self.exec_action(pi, ai, addr, BTreeMap::new(), None);
            return;
        }
        let mut vals: Vec<String> = specs.iter().map(|s| s.default.clone()).collect();
        let mut period = String::new();
        // 実行中/設定済みのジョブがあれば、その値を初期値にする (指令値の調整用)
        if let Some(job) = self.action_job((pi, addr), ai) {
            period = job.period_ms.map(|p| p.to_string()).unwrap_or_default();
            if let Some((mi, old)) = self.protos[pi].decode_form(&job.frame) {
                let names: Vec<String> = self.protos[pi].form(mi).into_iter().map(|f| f.name).collect();
                for (i, s) in specs.iter().enumerate() {
                    if let Some(j) = names.iter().position(|n| n == &s.name) {
                        vals[i] = old[j].clone();
                    }
                }
            }
        }
        self.builder = Some(Builder {
            stage: BuildStage::Form,
            proto: pi,
            pick: 0,
            msg: 0,
            vals,
            touched: vec![false; specs.len()],
            specs,
            sel: 0,
            period,
            edit: None,
            action: Some((ai, addr)),
            title: Some(title),
        });
    }

    /// アクション一覧で Space: 周期実行の ON/OFF (入力項目が無い/poll のみ。既定値で実行)
    pub fn action_toggle_periodic(&mut self) {
        let Some((pi, addr)) = self.sel_dev() else { return };
        let ai = self.act_sel;
        let Some(act) = self.protos[pi].actions.get(ai) else { return };
        let (name, kind, period) = (act.name.clone(), act.kind.clone(), act.period_ms);
        if let Some(i) = self.tx_jobs.iter().position(|j| j.tag.as_deref() == Some(self.action_tag(pi, addr, &name).as_str())) {
            let now = self.now();
            let j = &mut self.tx_jobs[i];
            j.active = !j.active && j.period_ms.is_some();
            j.next_due = now;
            self.status = format!("{name}: 周期実行 {}", if j.active { "ON" } else { "OFF" });
            return;
        }
        let has_params = !self.protos[pi].action_form(ai).is_empty();
        if kind == "command" && has_params {
            self.status = "値を入力して周期を指定するため、Enter でフォームを開いてください".into();
            return;
        }
        self.exec_action(pi, ai, addr, BTreeMap::new(), Some(period.unwrap_or(100)));
    }

    /// アクションを実行する。period があれば周期ジョブ (同じアクションは置き換え)、無ければ1回送信。
    pub fn exec_action(&mut self, pi: usize, ai: usize, addr: i64, user: BTreeMap<String, String>, period: Option<u64>) {
        let frame = match self.protos[pi].encode_action(ai, addr, &user) {
            Ok(f) => f,
            Err(e) => {
                self.status = format!("アクションを実行できません: {e:#}");
                return;
            }
        };
        let (name, kind) = {
            let a = &self.protos[pi].actions[ai];
            (a.name.clone(), a.kind.clone())
        };
        if kind == "ping" {
            let now = self.now();
            let dev = self.devices.entry((pi, addr)).or_insert_with(|| Device::new(pi, addr));
            dev.ping_sent = Some(now);
            dev.ping_rtt_ms = None;
        }
        match period {
            Some(p) => {
                let mut text = Self::frame_text(&frame);
                text += &format!("@{p}");
                match Self::parse_tx(&text) {
                    Ok(mut job) => {
                        job.tag = Some(self.action_tag(pi, addr, &name));
                        job.active = true;
                        job.next_due = self.now();
                        let tag = job.tag.clone();
                        match self.tx_jobs.iter().position(|j| j.tag == tag) {
                            Some(i) => {
                                job.sent = self.tx_jobs[i].sent;
                                self.tx_jobs[i] = job;
                            }
                            None => self.tx_jobs.push(job),
                        }
                        self.status = format!("{name}: {p} ms 周期で実行中 (Transmit タブで確認・停止できます)");
                    }
                    Err(e) => self.status = format!("エラー: {e}"),
                }
            }
            None => {
                let mut f = frame;
                f.ts = self.now();
                f.tx = true;
                match self.bus.send(&f) {
                    Ok(()) => {
                        self.status = format!("{name}: 送信しました ({}#{})", f.id_str(), f.data_str().replace(' ', ""));
                        self.ingest_tx(f);
                    }
                    Err(e) => self.status = format!("送信エラー: {e}"),
                }
            }
        }
    }

    pub fn frame_text(f: &Frame) -> String {
        if f.rtr {
            format!("{}#R", f.id_str())
        } else {
            format!("{}#{}", f.id_str(), f.data.iter().map(|b| format!("{b:02X}")).collect::<String>())
        }
    }

    pub fn builder_commit(&mut self) {
        let Some(Ok(f)) = self.builder_preview() else {
            if let Some(Err(e)) = self.builder_preview() {
                self.status = format!("送信フレームを作れません: {e:#}");
            }
            return;
        };
        let period = self.builder.as_ref().map(|b| b.period.trim().to_string()).unwrap_or_default();
        if !period.is_empty() && period.parse::<u64>().map_or(true, |p| p == 0) {
            self.status = "周期[ms]は正の整数で入力してください".into();
            return;
        }
        if let Some(b) = &self.builder
            && let Some((ai, addr)) = b.action
        {
            let user = Self::user_map(b);
            let period = period.parse::<u64>().ok();
            let pi = b.proto;
            self.builder = None;
            self.exec_action(pi, ai, addr, user, period);
            return;
        }
        let mut text = Self::frame_text(&f);
        if !period.is_empty() {
            text += &format!("@{period}");
        }
        let edit = self.builder.as_ref().and_then(|b| b.edit);
        self.builder = None;
        match edit {
            Some(i) => self.replace_tx(i, &text),
            None => self.add_tx(&text),
        }
    }

    /// 選択中の送信ジョブを編集する。定義に合うフレームはフォームで、合わなければ文字列で。
    pub fn edit_job(&mut self) {
        let Some(job) = self.tx_jobs.get(self.tx_sel) else {
            self.status = "編集できる送信ジョブがありません".into();
            return;
        };
        let (text, frame, period) = (job.text.clone(), job.frame.clone(), job.period_ms);
        if let Some(pi) = self.active
            && let Some((mi, vals)) = self.protos[pi].decode_form(&frame)
        {
            let specs = self.protos[pi].form(mi);
            self.builder = Some(Builder {
                stage: BuildStage::Form,
                proto: pi,
                pick: mi,
                msg: mi,
                touched: vec![false; specs.len()],
                specs,
                vals,
                sel: 0,
                period: period.map(|p| p.to_string()).unwrap_or_default(),
                edit: Some(self.tx_sel),
                action: None,
                title: None,
            });
            return;
        }
        self.mode = Mode::Input(InputKind::TxEdit, text);
    }

    /// 送信ジョブ i を text の内容で置き換える (有効/無効と送信回数は引き継ぐ)
    pub fn replace_tx(&mut self, i: usize, text: &str) {
        match Self::parse_tx(text) {
            Ok(mut job) => {
                if let Some(old) = self.tx_jobs.get(i) {
                    job.active = old.active && job.period_ms.is_some();
                    job.sent = old.sent;
                    job.next_due = old.next_due;
                    self.tx_jobs[i] = job;
                    self.tx_sel = i;
                    self.status = "送信ジョブを更新しました".into();
                }
            }
            Err(e) => self.status = format!("エラー: {e}"),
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

    // ---- 送信 ----

    /// "ID#DATA[@周期ms]" をパース。IDが3桁以下なら標準、それ以外は拡張。DATAに R でリモート。
    pub fn parse_tx(text: &str) -> Result<TxJob> {
        let text = text.trim();
        let (body, period) = match text.split_once('@') {
            Some((b, p)) => (b, Some(p.trim().parse::<u64>().map_err(|_| anyhow::anyhow!("周期は整数ms"))?)),
            None => (text, None),
        };
        let Some((id_s, data_s)) = body.split_once('#') else {
            bail!("書式: ID#DATA[@ms]  例: 123#DEADBEEF@100");
        };
        let id = u32::from_str_radix(id_s.trim(), 16).map_err(|_| anyhow::anyhow!("IDが16進ではありません"))?;
        let ext = id_s.trim().len() > 3 || id > 0x7FF;
        if (ext && id > 0x1FFF_FFFF) || period == Some(0) {
            bail!("ID/周期が範囲外です");
        }
        let data_s = data_s.trim();
        let mut frame;
        if data_s.eq_ignore_ascii_case("R") {
            frame = Frame::new(id, ext, vec![]);
            frame.rtr = true;
        } else {
            let hex: String = data_s.chars().filter(|c| !c.is_whitespace() && *c != '.').collect();
            if hex.len() % 2 != 0 || hex.len() > 16 || !hex.is_ascii() {
                bail!("DATAは最大8バイトの偶数桁16進");
            }
            let data = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| anyhow::anyhow!("DATAが16進ではありません"))?;
            frame = Frame::new(id, ext, data);
        }
        Ok(TxJob { tag: None, text: text.to_string(), frame, period_ms: period, active: false, next_due: 0.0, sent: 0 })
    }

    pub fn add_tx(&mut self, text: &str) {
        match Self::parse_tx(text) {
            Ok(job) => {
                self.tx_jobs.push(job);
                self.tx_sel = self.tx_jobs.len() - 1;
                self.status = "送信ジョブを追加しました (Enter:1回送信, Space:周期ON/OFF)".into();
            }
            Err(e) => self.status = format!("エラー: {e}"),
        }
    }

    pub fn send_job(&mut self, idx: usize) {
        let Some(job) = self.tx_jobs.get_mut(idx) else { return };
        let mut f = job.frame.clone();
        f.ts = self.start.elapsed().as_secs_f64();
        f.tx = true;
        match self.bus.send(&f) {
            Ok(()) => {
                job.sent += 1;
                self.ingest_tx(f);
            }
            Err(e) => {
                job.active = false;
                self.status = format!("送信エラー: {e}");
            }
        }
    }

    fn ingest_tx(&mut self, f: Frame) {
        // 一時停止中でも自分の送信は記録しない (画面を止めるため)
        if !self.paused {
            self.ingest(f);
        }
    }

    fn run_cyclic(&mut self, now: f64) {
        for i in 0..self.tx_jobs.len() {
            let j = &mut self.tx_jobs[i];
            if j.active
                && let Some(p) = j.period_ms
                && now >= j.next_due
            {
                j.next_due = now + p as f64 / 1000.0;
                self.send_job(i);
            }
        }
    }

    pub fn toggle_cyclic(&mut self) {
        let now = self.now();
        let Some(j) = self.tx_jobs.get_mut(self.tx_sel) else { return };
        if j.period_ms.is_none() {
            self.status = "周期がありません。ID#DATA@100 のように @ms を付けてください".into();
            return;
        }
        j.active = !j.active;
        j.next_due = now;
    }

    pub fn delete_job(&mut self) {
        if self.tx_sel < self.tx_jobs.len() {
            self.tx_jobs.remove(self.tx_sel);
            self.tx_sel = self.tx_sel.min(self.tx_jobs.len().saturating_sub(1));
        }
    }
}

impl Device {
    pub fn new(proto: usize, addr: i64) -> Self {
        Device { proto, addr, last_seen: None, rx: 0, msgs: Vec::new(), ping_sent: None, ping_rtt_ms: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn app() -> App {
        let (_tx, rx) = channel();
        let mut a = App::new("t".into(), Bus::Demo, rx, Instant::now());
        a.protos = crate::proto::load_all(&[]).0;
        a
    }

    fn feedback(motor: u8) -> Frame {
        Frame::new((2 << 24) | ((motor as u32) << 8) | 0xFD, true, vec![0x7F, 0xFF, 0x7F, 0xFF, 0x7F, 0xFF, 0x01, 0x2C])
    }

    #[test]
    fn model_variants_do_not_duplicate_a_device() {
        let mut a = app();
        a.set_protocol("robstride:rs03"); // 選択中は rs03
        a.add_device("robstride:rs02:8"); // ID 8 は rs02 として登録
        for _ in 0..3 {
            a.track_device(&feedback(8));
        }
        assert_eq!(a.devices.len(), 1, "{:?}", a.devices.keys().collect::<Vec<_>>());
        let d = a.devices.values().next().unwrap();
        assert_eq!(a.protos[d.proto].name, "robstride:rs02");
        assert_eq!(d.rx, 3);
        // 別のIDは選択中のモデルで自動検出される
        a.track_device(&feedback(9));
        assert_eq!(a.devices.len(), 2);
        // 同じIDを別機種で手動追加しても増えない
        a.add_device("robstride:rs03:8");
        assert_eq!(a.devices.len(), 2);
        // 別ファミリーなら同じアドレスで共存できる
        a.add_device("odrive:8");
        assert_eq!(a.devices.len(), 3);
    }

    #[test]
    fn changing_device_protocol_keeps_single_entry() {
        let mut a = app();
        a.set_protocol("robstride:rs03");
        a.track_device(&feedback(8));
        assert_eq!(a.devices.len(), 1);
        a.set_device_protocol("robstride:rs02");
        for _ in 0..2 {
            a.track_device(&feedback(8));
        }
        assert_eq!(a.devices.len(), 1);
        assert_eq!(a.protos[a.devices.values().next().unwrap().proto].name, "robstride:rs02");
    }

    #[test]
    fn model_info_switches_device_to_the_reported_model() {
        let mut a = app();
        a.set_protocol("robstride:rs03"); // 選択中は rs03 だが、実機は RS02
        let info = |model: u8| Frame::new(0x020008FD, true, vec![0x00, 0xC4, 0x56, 0x00, model, 0x03, 0x14, 0x07]);
        a.track_device(&feedback(8)); // まず rs03 として検出される
        assert_eq!(a.protos[a.devices.values().next().unwrap().proto].name, "robstride:rs03");
        a.track_device(&info(2));
        assert_eq!(a.devices.len(), 1);
        let d = a.devices.values().next().unwrap();
        assert_eq!(a.protos[d.proto].name, "robstride:rs02");
        assert!(d.msgs.iter().all(|m| m.name == "ModelInfo"), "{:?}", d.msgs.iter().map(|m| &m.name).collect::<Vec<_>>());
        assert!(a.status.contains("robstride:rs02"));
        // 切り替え後の同じ ModelInfo や Feedback で重複しない
        a.track_device(&info(2));
        a.track_device(&feedback(8));
        assert_eq!(a.devices.len(), 1);
        // 登録外の ID でも ModelInfo から検出して、その機種で登録される
        let mut b = app();
        b.set_protocol("robstride:rs00");
        b.track_device(&Frame::new(0x020009FD, true, vec![0x00, 0xC4, 0x56, 0x00, 0x03, 0x01, 0x32, 0x07]));
        assert_eq!(b.devices.len(), 1);
        assert_eq!(b.protos[b.devices.values().next().unwrap().proto].name, "robstride:rs03");
    }

    #[test]
    fn dangerous_actions_need_a_second_enter() {
        let mut a = app();
        a.add_device("robstride:rs03:8");
        let pi = a.devices.keys().next().unwrap().0;
        a.act_sel = a.protos[pi].actions.iter().position(|x| x.name.contains("Encoder_Calib")).unwrap();
        a.action_start();
        assert_eq!(a.trace.len(), 0, "1回目は送らない");
        assert!(a.status.contains("もう一度 Enter"), "{}", a.status);
        a.action_start();
        assert_eq!(a.trace.len(), 1, "2回目で送る");
        assert_eq!(a.trace.back().unwrap().id, 0x0500FD08);
        // 確認が不要なアクションは1回で送る
        a.act_sel = a.protos[pi].actions.iter().position(|x| x.kind == "ping").unwrap();
        let n = a.trace.len();
        a.action_start();
        assert_eq!(a.trace.len(), n + 1);
    }
}
