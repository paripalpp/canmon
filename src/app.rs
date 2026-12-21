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
    Transmit,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Trace, Tab::Messages, Tab::Transmit];
    pub fn title(self) -> &'static str {
        match self {
            Tab::Trace => "Trace",
            Tab::Messages => "Messages",
            Tab::Transmit => "Transmit",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Filter,
    TxAdd,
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

pub struct TxJob {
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
}

impl App {
    pub fn new(iface: String, bus: Bus, rx: Receiver<Event>, start: Instant) -> Self {
        let base_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        App {
            iface,
            conn: Default::default(),
            preset_name: None,
            bitrate: None,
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
                    if !self.paused {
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
        self.run_cyclic(now);
    }

    fn ingest(&mut self, f: Frame) {
        self.total += 1;
        self.fps_count += 1;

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
        let found = self
            .protos
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(name))
            .or_else(|| self.protos.iter().position(|p| p.name.split(':').next().is_some_and(|b| b.eq_ignore_ascii_case(name))));
        match found {
            Some(i) => {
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
        Ok(TxJob { text: text.to_string(), frame, period_ms: period, active: false, next_due: 0.0, sent: 0 })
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
