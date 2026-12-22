//! CAN 経由のファームウェア更新 (RobStride OTA)。
//!
//! RobStride 公式の OTA.py (RobStride/Product_Information の OTA フォルダ) の手順を、
//! 非ブロッキングのステートマシンにしたもの。I/O はせず、受信フレームと時刻を渡すと
//! 送るべきフレームを返す。画面を止めずに動かせ、実機なしでテストできる。
//!
//! 手順 (すべて拡張ID `mode<<24 | data<<8 | dev`、1回ごとに ACK を待つ):
//! 1. announce (mode 0, data=host, dev=target): モータが dev=0xFE で 64bit MCU UID を返す
//! 2. START (mode 11, data=host, payload=UID)
//! 3. INFO  (mode 12, data=host, payload=サイズ u32 LE + パケット数 u32 LE)
//! 4. ING   (mode 13, data=パケット番号, payload=8バイト, 端数は 0xFF 詰め)
//! 5. END   (mode 14, data=0, payload=パケット数 u32 LE + 0 x4)
//!
//! ACK は同じ mode、ID = `mode<<24 | result<<16 | target<<8 | host`。
//! result は 0x00=成功 / 0xF0=失敗。ING の失敗時は payload 先頭2バイト (u16 LE) が
//! 再送すべきパケット番号 (断点続傳)。

use crate::can::Frame;

pub const MODE_ANNOUNCE: u32 = 0;
pub const MODE_START: u32 = 11;
pub const MODE_INFO: u32 = 12;
pub const MODE_ING: u32 = 13;
pub const MODE_END: u32 = 14;

/// ファームウェアの最大サイズ (OTA.py と同じ)
pub const MAX_BIN: usize = 0x80000;
const RES_OK: u8 = 0x00;
const RES_FAILED: u8 = 0xF0;
/// 1回の応答待ち [s] と、同じフレームを送る最大回数 (OTA.py と同じ)
const TIMEOUT: f64 = 2.0;
const MAX_SENDS: u32 = 3;
/// 進捗なしで再送要求が続いたら諦める回数
const MAX_RESYNC: u32 = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Announce,
    Start,
    Info,
    Data,
    End,
    Done,
    Failed,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Announce => "デバイスID取得",
            Phase::Start => "START",
            Phase::Info => "INFO",
            Phase::Data => "書き込み中",
            Phase::End => "END",
            Phase::Done => "完了",
            Phase::Failed => "失敗",
        }
    }
    pub fn running(self) -> bool {
        !matches!(self, Phase::Done | Phase::Failed)
    }
}

/// 先頭の `~` を HOME に展開する
pub fn expand_tilde(s: &str) -> String {
    if (s == "~" || s.starts_with("~/"))
        && let Some(h) = std::env::var_os("HOME")
    {
        return format!("{}{}", h.to_string_lossy(), &s[1..]);
    }
    s.to_string()
}

/// ファイルパスの Tab 補完。(補完後の文字列, 候補一覧) を返す。
/// 候補が1つなら完成 (ディレクトリなら末尾に `/`)、複数なら共通の先頭部分まで進めて候補を返す。
/// `.` で始まる名前は、入力がその `.` で始まっているときだけ候補にする。
pub fn complete_path(input: &str) -> (String, Vec<String>) {
    let (dir_part, prefix) = match input.rfind('/') {
        Some(i) => (&input[..=i], &input[i + 1..]),
        None => ("", input),
    };
    let real_dir = if dir_part.is_empty() { ".".to_string() } else { expand_tilde(dir_part) };
    let Ok(rd) = std::fs::read_dir(&real_dir) else { return (input.to_string(), vec![]) };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.starts_with(prefix) || (n.starts_with('.') && !prefix.starts_with('.')) {
                return None;
            }
            // ディレクトリ (シンボリックリンク先を含む) には / を付ける
            let is_dir = std::fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false);
            Some(if is_dir { format!("{n}/") } else { n })
        })
        .collect();
    names.sort();
    match names.len() {
        0 => (input.to_string(), vec![]),
        1 => (format!("{dir_part}{}", names[0]), vec![]),
        _ => {
            // 共通の先頭部分
            let first: Vec<char> = names[0].chars().collect();
            let mut n = first.len();
            for s in &names[1..] {
                n = n.min(first.iter().zip(s.chars()).take_while(|(a, b)| **a == *b).count());
            }
            let common: String = first[..n].iter().collect();
            (format!("{dir_part}{common}"), names)
        }
    }
}

fn mk_id(mode: u32, data: u32, dev: u8) -> u32 {
    ((mode & 0x1F) << 24) | ((data & 0xFFFF) << 8) | dev as u32
}

pub fn mode_of(f: &Frame) -> Option<u32> {
    f.ext.then_some((f.id >> 24) & 0x1F)
}

pub struct Ota {
    bin: Vec<u8>,
    pub target: u8,
    pub host: u8,
    pub phase: Phase,
    pub uid: Option<[u8; 8]>,
    pub packs: u32,
    /// 次に送る (または応答待ちの) パケット番号
    pub next: u32,
    last: Option<Frame>,
    sent_at: f64,
    sends: u32,
    resyncs: u32,
    /// 再送した回数 (タイムアウト + 再送要求)
    pub resent: u32,
    pub error: Option<String>,
    pub started: f64,
    pub finished: Option<f64>,
    pub log: Vec<String>,
}

impl Ota {
    pub fn new(bin: Vec<u8>, target: u8, host: u8) -> Result<Self, String> {
        if bin.is_empty() {
            return Err("ファイルが空です".into());
        }
        if bin.len() > MAX_BIN {
            return Err(format!("ファイルが大きすぎます ({} > {} バイト)", bin.len(), MAX_BIN));
        }
        let packs = bin.len().div_ceil(8) as u32;
        Ok(Ota {
            bin,
            target,
            host,
            phase: Phase::Announce,
            uid: None,
            packs,
            next: 0,
            last: None,
            sent_at: 0.0,
            sends: 0,
            resyncs: 0,
            resent: 0,
            error: None,
            started: 0.0,
            finished: None,
            log: Vec::new(),
        })
    }

    pub fn size(&self) -> usize {
        self.bin.len()
    }

    /// 書き込み済み (ACK 済み) のバイト数
    pub fn bytes_done(&self) -> usize {
        match self.phase {
            Phase::Data | Phase::End | Phase::Done => ((self.next as usize) * 8).min(self.bin.len()),
            _ => 0,
        }
    }

    fn note(&mut self, s: impl Into<String>) {
        self.log.push(s.into());
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }

    fn fail(&mut self, now: f64, msg: String) {
        self.note(format!("失敗: {msg}"));
        self.error = Some(msg);
        self.phase = Phase::Failed;
        self.finished = Some(now);
    }

    /// 外部要因 (送信エラー等) で中止する
    pub fn abort(&mut self, now: f64, msg: String) {
        if self.phase.running() {
            self.fail(now, msg);
        }
    }

    fn emit(&mut self, f: Frame, now: f64) -> Vec<Frame> {
        self.last = Some(f.clone());
        self.sent_at = now;
        self.sends = 1;
        vec![f]
    }

    fn frame(&self, mode: u32, data: u32, payload: Vec<u8>) -> Frame {
        Frame::new(mk_id(mode, data, self.target), true, payload)
    }

    fn data_frame(&self, i: u32) -> Frame {
        let s = i as usize * 8;
        let mut p: Vec<u8> = self.bin[s..(s + 8).min(self.bin.len())].to_vec();
        p.resize(8, 0xFF);
        self.frame(MODE_ING, i, p)
    }

    /// 開始。最初に送るフレームを返す。
    pub fn start(&mut self, now: f64) -> Vec<Frame> {
        self.started = now;
        self.note(format!("開始: {} バイト / {} パケット → ID 0x{:02X}", self.bin.len(), self.packs, self.target));
        let f = self.frame(MODE_ANNOUNCE, self.host as u32, vec![0; 8]);
        self.emit(f, now)
    }

    fn ack_of(&self, f: &Frame, mode: u32) -> Option<bool> {
        if f.tx || mode_of(f)? != mode || (f.id & 0xFF) as u8 != self.host || ((f.id >> 8) & 0xFF) as u8 != self.target {
            return None;
        }
        match ((f.id >> 16) & 0xFF) as u8 {
            RES_OK => Some(true),
            RES_FAILED => Some(false),
            _ => None,
        }
    }

    /// 受信フレームを処理して、送るべきフレームを返す。
    pub fn on_frame(&mut self, f: &Frame, now: f64) -> Vec<Frame> {
        match self.phase {
            Phase::Done | Phase::Failed => vec![],
            Phase::Announce => {
                if f.tx || mode_of(f) != Some(MODE_ANNOUNCE) || (f.id & 0xFF) != 0xFE || ((f.id >> 8) & 0xFF) as u8 != self.target || f.data.len() < 8 {
                    return vec![];
                }
                let mut uid = [0u8; 8];
                uid.copy_from_slice(&f.data[..8]);
                self.uid = Some(uid);
                self.note(format!("MCU UID: {}", uid.iter().map(|b| format!("{b:02X}")).collect::<String>()));
                self.phase = Phase::Start;
                let fr = self.frame(MODE_START, self.host as u32, uid.to_vec());
                self.emit(fr, now)
            }
            Phase::Start => match self.ack_of(f, MODE_START) {
                Some(true) => {
                    self.phase = Phase::Info;
                    let mut p = (self.bin.len() as u32).to_le_bytes().to_vec();
                    p.extend(self.packs.to_le_bytes());
                    let fr = self.frame(MODE_INFO, self.host as u32, p);
                    self.emit(fr, now)
                }
                Some(false) => self.fail_v(now, "START を拒否されました (UID 不一致 / OTA 非対応の可能性)"),
                None => vec![],
            },
            Phase::Info => match self.ack_of(f, MODE_INFO) {
                Some(true) => {
                    self.phase = Phase::Data;
                    self.next = 0;
                    self.note("INFO 受理。書き込み開始");
                    let fr = self.data_frame(0);
                    self.emit(fr, now)
                }
                Some(false) => self.fail_v(now, "INFO を拒否されました (サイズ不正の可能性)"),
                None => vec![],
            },
            Phase::Data => match self.ack_of(f, MODE_ING) {
                Some(true) => {
                    self.resyncs = 0;
                    self.next += 1;
                    if self.next >= self.packs {
                        self.phase = Phase::End;
                        self.note("全パケット送信。END");
                        let mut p = self.packs.to_le_bytes().to_vec();
                        p.extend([0; 4]);
                        let fr = self.frame(MODE_END, 0, p);
                        self.emit(fr, now)
                    } else {
                        let fr = self.data_frame(self.next);
                        self.emit(fr, now)
                    }
                }
                Some(false) => {
                    // 失敗応答: payload 先頭2バイトが再送すべきパケット番号
                    if f.data.len() < 2 {
                        return self.fail_v(now, "書き込み失敗 (再送位置なし)");
                    }
                    let idx = u16::from_le_bytes([f.data[0], f.data[1]]) as u32;
                    self.resyncs += 1;
                    if idx >= self.packs || self.resyncs > MAX_RESYNC {
                        return self.fail_v(now, &format!("書き込み失敗 (再送位置 {idx} / 再送要求 {} 回)", self.resyncs));
                    }
                    self.note(format!("再送要求: パケット {idx} から"));
                    self.resent += 1;
                    self.next = idx;
                    let fr = self.data_frame(idx);
                    self.emit(fr, now)
                }
                None => vec![],
            },
            Phase::End => match self.ack_of(f, MODE_END) {
                Some(true) => {
                    self.next = self.packs;
                    self.phase = Phase::Done;
                    self.finished = Some(now);
                    self.note("更新完了 (モータは再起動して新ファームで起動します)");
                    vec![]
                }
                Some(false) => self.fail_v(now, "END を拒否されました (検証エラーの可能性)"),
                None => vec![],
            },
        }
    }

    fn fail_v(&mut self, now: f64, msg: &str) -> Vec<Frame> {
        self.fail(now, msg.to_string());
        vec![]
    }

    /// 時間経過の処理 (応答待ちのタイムアウト → 再送)。毎ループ呼ぶ。
    pub fn on_tick(&mut self, now: f64) -> Vec<Frame> {
        if !self.phase.running() || now - self.sent_at < TIMEOUT {
            return vec![];
        }
        if self.sends >= MAX_SENDS {
            return self.fail_v(now, &format!("{} で応答がありません ({} 回送信)", self.phase.label(), self.sends));
        }
        let Some(f) = self.last.clone() else { return vec![] };
        self.sends += 1;
        self.resent += 1;
        self.sent_at = now;
        self.note(format!("応答なし。再送 ({}/{})", self.sends, MAX_SENDS));
        vec![f]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UID: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    /// 公式スクリプトの相手になるモータの模擬
    struct Motor {
        id: u8,
        host: u8,
        got: Vec<u8>,
        size: u32,
        packs: u32,
        started: bool,
        /// n 番目の ING の ACK を落とす / 失敗を返す
        drop_ack_at: Option<u32>,
        fail_at: Option<u32>,
        fail_done: bool,
    }

    impl Motor {
        fn new(id: u8, host: u8) -> Self {
            Motor { id, host, got: vec![], size: 0, packs: 0, started: false, drop_ack_at: None, fail_at: None, fail_done: false }
        }
        fn ack(&self, mode: u32, res: u8, data: Vec<u8>) -> Vec<Frame> {
            vec![Frame::new((mode << 24) | ((res as u32) << 16) | ((self.id as u32) << 8) | self.host as u32, true, data)]
        }
        fn rx(&mut self, f: &Frame) -> Vec<Frame> {
            let mode = (f.id >> 24) & 0x1F;
            if (f.id & 0xFF) as u8 != self.id {
                return vec![];
            }
            let data = (f.id >> 8) & 0xFFFF;
            match mode {
                MODE_ANNOUNCE => vec![Frame::new(((self.id as u32) << 8) | 0xFE, true, UID.to_vec())],
                MODE_START => {
                    self.started = f.data == UID;
                    self.ack(mode, if self.started { 0 } else { 0xF0 }, vec![])
                }
                MODE_INFO => {
                    self.size = u32::from_le_bytes(f.data[0..4].try_into().unwrap());
                    self.packs = u32::from_le_bytes(f.data[4..8].try_into().unwrap());
                    self.ack(mode, 0, vec![])
                }
                MODE_ING => {
                    let idx = data;
                    let expect = (self.got.len() / 8) as u32;
                    if Some(idx) == self.fail_at && !self.fail_done {
                        self.fail_done = true;
                        return self.ack(mode, 0xF0, (expect as u16).to_le_bytes().to_vec());
                    }
                    if idx != expect {
                        return self.ack(mode, 0xF0, (expect as u16).to_le_bytes().to_vec());
                    }
                    self.got.extend(&f.data);
                    if Some(idx) == self.drop_ack_at {
                        self.drop_ack_at = None;
                        return vec![];
                    }
                    self.ack(mode, 0, vec![])
                }
                MODE_END => {
                    let ok = u32::from_le_bytes(f.data[0..4].try_into().unwrap()) == self.packs && self.got.len() as u32 == self.packs * 8;
                    self.ack(mode, if ok { 0 } else { 0xF0 }, vec![])
                }
                _ => vec![],
            }
        }
    }

    /// 時刻を進めながら ota と motor をつなぐ
    fn run(ota: &mut Ota, m: &mut Motor) -> f64 {
        let mut now = 0.0;
        let mut q: Vec<Frame> = ota.start(now);
        for _ in 0..200_000 {
            if !ota.phase.running() {
                break;
            }
            let mut next = vec![];
            for f in q.drain(..) {
                for r in m.rx(&f) {
                    next.extend(ota.on_frame(&r, now));
                }
            }
            if next.is_empty() {
                now += 0.5; // 応答が無ければ時間を進める
                next = ota.on_tick(now);
            }
            q = next;
        }
        now
    }

    fn image(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + 3) as u8).collect()
    }

    #[test]
    fn full_update_with_unaligned_size() {
        let bin = image(1003); // 8の倍数でない → 最終パケットは 0xFF 詰め
        let mut ota = Ota::new(bin.clone(), 3, 0xFD).unwrap();
        let mut m = Motor::new(3, 0xFD);
        run(&mut ota, &mut m);
        assert_eq!(ota.phase, Phase::Done, "{:?}", ota.error);
        assert_eq!((m.size, m.packs), (1003, 126));
        assert_eq!(&m.got[..1003], &bin[..]);
        assert!(m.got[1003..].iter().all(|b| *b == 0xFF));
        assert_eq!(ota.resent, 0);
    }

    #[test]
    fn frames_match_official_script() {
        let mut ota = Ota::new(vec![0xAA; 10], 0x03, 0xFD).unwrap();
        let f = &ota.start(0.0)[0];
        assert_eq!((f.id, f.ext, f.data.clone()), ((0xFD << 8) | 0x03, true, vec![0; 8]));
        let reply = Frame::new((3 << 8) | 0xFE, true, UID.to_vec());
        let f = &ota.on_frame(&reply, 0.1)[0];
        assert_eq!((f.id, f.data.clone()), ((11 << 24) | (0xFD << 8) | 3, UID.to_vec()));
        let ack = |mode: u32| Frame::new((mode << 24) | (3 << 8) | 0xFD, true, vec![]);
        let f = &ota.on_frame(&ack(11), 0.2)[0];
        assert_eq!((f.id, f.data.clone()), ((12 << 24) | (0xFD << 8) | 3, vec![10, 0, 0, 0, 2, 0, 0, 0]));
        let f = &ota.on_frame(&ack(12), 0.3)[0];
        assert_eq!((f.id, f.data.clone()), ((13 << 24) | 3, vec![0xAA; 8]));
        let f = &ota.on_frame(&ack(13), 0.4)[0];
        assert_eq!((f.id, f.data.clone()), ((13 << 24) | (1 << 8) | 3, vec![0xAA, 0xAA, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]));
        let f = &ota.on_frame(&ack(13), 0.5)[0];
        assert_eq!((f.id, f.data.clone()), ((14 << 24) | 3, vec![2, 0, 0, 0, 0, 0, 0, 0]));
        assert!(ota.on_frame(&ack(14), 0.6).is_empty());
        assert_eq!(ota.phase, Phase::Done);
    }

    #[test]
    fn lost_ack_is_retried() {
        let bin = image(400);
        let mut ota = Ota::new(bin.clone(), 5, 0xFD).unwrap();
        let mut m = Motor::new(5, 0xFD);
        m.drop_ack_at = Some(10);
        run(&mut ota, &mut m);
        assert_eq!(ota.phase, Phase::Done, "{:?}", ota.error);
        assert!(ota.resent >= 1);
        // 再送で同じパケットが2回届いても、モータ側は期待番号でないものを弾いて再同期する
        assert_eq!(&m.got[..400], &bin[..]);
    }

    #[test]
    fn resend_request_resumes_from_given_packet() {
        let bin = image(800);
        let mut ota = Ota::new(bin.clone(), 5, 0xFD).unwrap();
        let mut m = Motor::new(5, 0xFD);
        m.fail_at = Some(20);
        // 20番目で「0 から」ではなく「期待番号」を要求させるため、先に 19 までを受け取った状態にする
        run(&mut ota, &mut m);
        assert_eq!(ota.phase, Phase::Done, "{:?}", ota.error);
        assert_eq!(&m.got[..800], &bin[..]);
        assert!(ota.resent >= 1);
    }

    #[test]
    fn no_reply_fails_after_three_sends() {
        let mut ota = Ota::new(image(16), 3, 0xFD).unwrap();
        ota.start(0.0);
        assert!(ota.on_tick(1.0).is_empty());
        assert_eq!(ota.on_tick(2.1).len(), 1);
        assert_eq!(ota.on_tick(4.2).len(), 1);
        assert!(ota.on_tick(6.3).is_empty());
        assert_eq!(ota.phase, Phase::Failed);
        assert!(ota.error.as_deref().unwrap().contains("応答がありません"));
    }

    #[test]
    fn rejects_wrong_uid_other_motors_and_bad_files() {
        let mut ota = Ota::new(image(16), 3, 0xFD).unwrap();
        ota.start(0.0);
        // 別のモータ (id 4) の UID 応答は無視する
        assert!(ota.on_frame(&Frame::new((4 << 8) | 0xFE, true, UID.to_vec()), 0.1).is_empty());
        assert_eq!(ota.phase, Phase::Announce);
        ota.on_frame(&Frame::new((3 << 8) | 0xFE, true, UID.to_vec()), 0.2);
        // START の拒否で失敗
        assert!(ota.on_frame(&Frame::new((11 << 24) | (0xF0 << 16) | (3 << 8) | 0xFD, true, vec![]), 0.3).is_empty());
        assert_eq!(ota.phase, Phase::Failed);

        assert!(Ota::new(vec![], 1, 0xFD).is_err());
        assert!(Ota::new(vec![0; MAX_BIN + 1], 1, 0xFD).is_err());
        assert!(Ota::new(vec![0; MAX_BIN], 1, 0xFD).is_ok());
    }

    #[test]
    fn endless_resync_gives_up() {
        let mut ota = Ota::new(image(800), 3, 0xFD).unwrap();
        let mut m = Motor::new(3, 0xFD);
        ota.start(0.0);
        for r in m.rx(&ota.start(0.0)[0]) {
            ota.on_frame(&r, 0.0);
        }
        // START/INFO を通した後、毎回 0 番からの再送を要求し続けるモータ
        let ack = |mode: u32, res: u32, d: Vec<u8>| Frame::new((mode << 24) | (res << 16) | (3 << 8) | 0xFD, true, d);
        ota.on_frame(&ack(11, 0, vec![]), 0.0);
        ota.on_frame(&ack(12, 0, vec![]), 0.0);
        for _ in 0..30 {
            ota.on_frame(&ack(13, 0xF0, vec![0, 0]), 0.0);
        }
        assert_eq!(ota.phase, Phase::Failed);
    }

    #[test]
    fn path_completion() {
        let d = std::env::temp_dir().join(format!("canmon_pc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["rs03_0.3.1.50.bin", "rs03_0.3.1.51.bin", "rs00_a.bin", ".hidden.bin"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let p = d.to_string_lossy().to_string();
        // 一意なら完成
        assert_eq!(complete_path(&format!("{p}/rs00")).0, format!("{p}/rs00_a.bin"));
        // ディレクトリには / が付く
        assert_eq!(complete_path(&format!("{p}/su")).0, format!("{p}/sub/"));
        // 複数なら共通部分まで進めて候補を返す
        let (s, c) = complete_path(&format!("{p}/rs03"));
        assert_eq!(s, format!("{p}/rs03_0.3.1.5"));
        assert_eq!(c, vec!["rs03_0.3.1.50.bin", "rs03_0.3.1.51.bin"]);
        // 隠しファイルは . を打つまで出ない
        let (_, c) = complete_path(&format!("{p}/"));
        assert!(c.iter().all(|n| !n.starts_with('.')));
        assert_eq!(complete_path(&format!("{p}/.h")).0, format!("{p}/.hidden.bin"));
        // 一致なし・存在しないディレクトリは変更なし
        assert_eq!(complete_path(&format!("{p}/zzz")).0, format!("{p}/zzz"));
        assert_eq!(complete_path("/no/such/dir/x").0, "/no/such/dir/x");
        let _ = std::fs::remove_dir_all(&d);
    }
}
