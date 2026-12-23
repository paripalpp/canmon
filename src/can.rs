//! CANフレーム型とバス抽象 (SocketCAN / デモ)

use anyhow::{Context, Result, anyhow};
use socketcan::{CanFrame, CanSocket, EmbeddedFrame, ExtendedId, Frame as _, Id, Socket, StandardId};
use serialport::SerialPort;
use std::io::{ErrorKind, Read, Write};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Frame {
    /// 起動からの経過秒
    pub ts: f64,
    pub id: u32,
    pub ext: bool,
    pub rtr: bool,
    pub err: bool,
    pub tx: bool,
    pub dlc: usize,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new(id: u32, ext: bool, data: Vec<u8>) -> Self {
        Frame { ts: 0.0, id, ext, rtr: false, err: false, tx: false, dlc: data.len(), data }
    }

    pub fn id_str(&self) -> String {
        if self.ext { format!("{:08X}", self.id) } else { format!("{:03X}", self.id) }
    }

    pub fn data_str(&self) -> String {
        if self.rtr {
            return "remote request".into();
        }
        self.data.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
    }

    pub fn ascii(&self) -> String {
        self.data
            .iter()
            .map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' })
            .collect()
    }

    /// candump -l 形式 `(1234.567890) can0 123#DEADBEEF`
    pub fn candump_line(&self, iface: &str, base_unix: f64) -> String {
        let payload = if self.rtr {
            "R".to_string()
        } else {
            self.data.iter().map(|b| format!("{b:02X}")).collect()
        };
        format!("({:.6}) {} {}#{}", base_unix + self.ts, iface, self.id_str(), payload)
    }
}

pub enum Event {
    Frame(Frame),
    Error(String),
}

pub enum Bus {
    Socket(CanSocket),
    Slcan(Mutex<Box<dyn SerialPort>>),
    /// RobStride 公式 USB-CAN アダプタ ("AT" 形式のバイナリ)
    At(Mutex<Box<dyn SerialPort>>),
    Demo,
}

impl Bus {
    /// 実行中にビットレートを変更する。slcanは C→S→O で再設定、SocketCANは `ip link` (要権限)。
    pub fn set_bitrate(&self, iface: &str, bps: u32) -> Result<()> {
        match self {
            Bus::Demo => anyhow::bail!("デモ信号ではビットレートを設定できません"),
            Bus::At(port) => {
                let cmd = at_bitrate_cmd(bps)?;
                let mut p = port.lock().map_err(|_| anyhow!("シリアルポートのロックに失敗"))?;
                p.write_all(&cmd)?;
                p.flush()?;
                Ok(())
            }
            Bus::Slcan(port) => {
                let code = slcan_speed_code(bps)?;
                let mut p = port.lock().map_err(|_| anyhow!("シリアルポートのロックに失敗"))?;
                for cmd in ["C\r".to_string(), format!("S{code}\r"), "O\r".into()] {
                    p.write_all(cmd.as_bytes())?;
                    p.flush()?;
                    thread::sleep(Duration::from_millis(30));
                }
                Ok(())
            }
            Bus::Socket(_) => {
                let b = bps.to_string();
                for args in [
                    vec!["link", "set", iface, "down"],
                    vec!["link", "set", iface, "type", "can", "bitrate", b.as_str()],
                    vec!["link", "set", iface, "up"],
                ] {
                    let out = std::process::Command::new("ip").args(&args).output().context("ip コマンドを実行できません")?;
                    if !out.status.success() {
                        // 失敗時にインターフェースを落としたままにしない
                        let _ = std::process::Command::new("ip").args(["link", "set", iface, "up"]).output();
                        anyhow::bail!(
                            "ip {} 失敗: {} (root権限/CAP_NET_ADMINが必要)",
                            args.join(" "),
                            String::from_utf8_lossy(&out.stderr).trim()
                        );
                    }
                }
                Ok(())
            }
        }
    }

    pub fn send(&self, f: &Frame) -> Result<()> {
        match self {
            Bus::Demo => Ok(()),
            Bus::At(port) => {
                let mut p = port.lock().map_err(|_| anyhow!("シリアルポートのロックに失敗"))?;
                p.write_all(&encode_at(f)?).context("シリアル送信失敗")?;
                p.flush()?;
                Ok(())
            }
            Bus::Slcan(port) => {
                let mut p = port.lock().map_err(|_| anyhow!("シリアルポートのロックに失敗"))?;
                p.write_all(encode_slcan(f)?.as_bytes()).context("シリアル送信失敗")?;
                Ok(())
            }
            Bus::Socket(s) => {
                let id: Id = if f.ext {
                    ExtendedId::new(f.id).map(Id::Extended)
                } else {
                    StandardId::new(f.id as u16).map(Id::Standard)
                }
                .ok_or_else(|| anyhow!("IDが範囲外です: {:X}", f.id))?;
                let frame = if f.rtr {
                    CanFrame::new_remote(id, f.dlc)
                } else {
                    CanFrame::new(id, &f.data)
                }
                .ok_or_else(|| anyhow!("フレームを作れません"))?;
                s.write_frame(&frame).context("送信失敗")?;
                Ok(())
            }
        }
    }
}

fn from_can(f: &CanFrame, ts: f64) -> Frame {
    let split = |id: Id| match id {
        Id::Standard(s) => (s.as_raw() as u32, false),
        Id::Extended(e) => (e.as_raw(), true),
    };
    match f {
        CanFrame::Data(d) => {
            let (id, ext) = split(d.id());
            Frame { ts, id, ext, rtr: false, err: false, tx: false, dlc: d.dlc(), data: d.data().to_vec() }
        }
        CanFrame::Remote(r) => {
            let (id, ext) = split(r.id());
            Frame { ts, id, ext, rtr: true, err: false, tx: false, dlc: r.dlc(), data: vec![] }
        }
        CanFrame::Error(e) => Frame {
            ts,
            id: e.id_word(),
            ext: true,
            rtr: false,
            err: true,
            tx: false,
            dlc: e.dlc(),
            data: e.data().to_vec(),
        },
    }
}

pub enum Source {
    Demo,
    /// SocketCAN インターフェース名
    Socket(String),
    /// slcan ファームウェアの CANable (シリアルデバイス, ビットレート)
    Canable(String, u32),
    /// RobStride 公式 USB-CAN アダプタ (シリアルデバイス, シリアル速度 [bps])
    At(String, u32),
}

/// 受信スレッドを起動する。
pub fn spawn(src: Source, start: Instant) -> Result<(Receiver<Event>, Bus)> {
    let (tx, rx) = channel();
    match src {
        Source::Canable(path, bitrate) => spawn_slcan(&path, bitrate, start, tx).map(|bus| (rx, bus)),
        Source::At(path, baud) => spawn_at(&path, baud, start, tx).map(|bus| (rx, bus)),
        Source::Socket(name) => {
            let name = name.as_str();
            let rx_sock = CanSocket::open(name).with_context(|| format!("{name} を開けません"))?;
            rx_sock.set_read_timeout(Duration::from_millis(200))?;
            let tx_sock = CanSocket::open(name)?;
            thread::spawn(move || {
                loop {
                    match rx_sock.read_frame() {
                        Ok(f) => {
                            let fr = from_can(&f, start.elapsed().as_secs_f64());
                            if tx.send(Event::Frame(fr)).is_err() {
                                break;
                            }
                        }
                        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                            // 受信側が閉じていたら終了
                            continue;
                        }
                        Err(e) => {
                            let _ = tx.send(Event::Error(format!("受信エラー: {e}")));
                            break;
                        }
                    }
                }
            });
            Ok((rx, Bus::Socket(tx_sock)))
        }
        Source::Demo => {
            thread::spawn(move || demo_generator(tx, start));
            Ok((rx, Bus::Demo))
        }
    }
}

/// 周期の異なる疑似ECUメッセージを流す
fn demo_generator(tx: Sender<Event>, start: Instant) {
    struct Sig {
        id: u32,
        ext: bool,
        period_ms: u64,
        next: u64,
        n: u64,
    }
    let mut sigs = [
        Sig { id: 0x100, ext: false, period_ms: 10, next: 0, n: 0 },
        Sig { id: 0x123, ext: false, period_ms: 20, next: 0, n: 0 },
        Sig { id: 0x200, ext: false, period_ms: 100, next: 0, n: 0 },
        Sig { id: 0x321, ext: false, period_ms: 500, next: 0, n: 0 },
        Sig { id: 0x7E8, ext: false, period_ms: 1500, next: 0, n: 0 },
        Sig { id: 0x18FEF100, ext: true, period_ms: 100, next: 0, n: 0 },
        Sig { id: 0x18FEEE00, ext: true, period_ms: 1000, next: 0, n: 0 },
    ];
    loop {
        let now = start.elapsed().as_millis() as u64;
        for s in sigs.iter_mut() {
            if now < s.next {
                continue;
            }
            s.next = now + s.period_ms;
            s.n += 1;
            let t = s.n as f64 * s.period_ms as f64 / 1000.0;
            let data: Vec<u8> = match s.id {
                0x100 => vec![(s.n & 0xFF) as u8, ((s.n >> 8) & 0xFF) as u8, 0, 0, 0, 0, 0, (s.n % 16) as u8],
                0x123 => {
                    let v = (2048.0 + 2000.0 * (t * 1.5).sin()) as u16;
                    vec![(v >> 8) as u8, v as u8, 0x00, 0xFF]
                }
                0x200 => vec![0x01, 0x02, (s.n % 4) as u8, 0, 0xAA, 0x55],
                0x321 => b"HELLO".iter().chain(&[(b'0' + (s.n % 10) as u8)]).copied().collect(),
                0x7E8 => vec![0x06, 0x41, 0x0C, ((s.n * 7) & 0xFF) as u8, 0x00, 0, 0, 0],
                0x18FEF100 => vec![0xFF, 0xFF, 0x00, (s.n & 0xFF) as u8, 0xFF, 0xFF, 0xFF, 0xFF],
                _ => vec![(60 + (s.n % 30)) as u8, 0x00, 0x00, 0x00],
            };
            let mut f = Frame::new(s.id, s.ext, data);
            f.ts = start.elapsed().as_secs_f64();
            if tx.send(Event::Frame(f)).is_err() {
                return;
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
}

// ---- slcan (CANable 等のシリアルCANアダプタ) ----

fn slcan_speed_code(bitrate: u32) -> Result<u8> {
    Ok(match bitrate {
        10_000 => 0,
        20_000 => 1,
        50_000 => 2,
        100_000 => 3,
        125_000 => 4,
        250_000 => 5,
        500_000 => 6,
        800_000 => 7,
        1_000_000 => 8,
        _ => anyhow::bail!("slcanが対応するビットレートは 10k/20k/50k/100k/125k/250k/500k/800k/1M のみです"),
    })
}

fn encode_slcan(f: &Frame) -> Result<String> {
    let mut s = String::new();
    match (f.ext, f.rtr) {
        (false, false) => s += &format!("t{:03X}{}", f.id, f.data.len()),
        (true, false) => s += &format!("T{:08X}{}", f.id, f.data.len()),
        (false, true) => s += &format!("r{:03X}{}", f.id, f.dlc),
        (true, true) => s += &format!("R{:08X}{}", f.id, f.dlc),
    }
    if !f.rtr {
        for b in &f.data {
            s += &format!("{b:02X}");
        }
    }
    s.push('\r');
    Ok(s)
}

fn parse_slcan(line: &str, ts: f64) -> Option<Frame> {
    let mut c = line.chars();
    let kind = c.next()?;
    let (idlen, ext, rtr) = match kind {
        't' => (3, false, false),
        'T' => (8, true, false),
        'r' => (3, false, true),
        'R' => (8, true, true),
        _ => return None,
    };
    if !line.is_ascii() || line.len() < 1 + idlen + 1 {
        return None;
    }
    let id = u32::from_str_radix(&line[1..1 + idlen], 16).ok()?;
    let dlc = line[1 + idlen..2 + idlen].parse::<usize>().ok().filter(|d| *d <= 8)?;
    let mut data = Vec::new();
    if !rtr {
        let p = &line[2 + idlen..];
        if p.len() < dlc * 2 {
            return None;
        }
        for i in 0..dlc {
            data.push(u8::from_str_radix(&p[i * 2..i * 2 + 2], 16).ok()?);
        }
    }
    Some(Frame { ts, id, ext, rtr, err: false, tx: false, dlc, data })
}

/// AT形式 (RobStride 公式 USB-CAN アダプタ) のフレーム:
/// `41 54 | ID(4バイト, 大エンディアン) | DLC | データ | 0D 0A`
/// ID部は STM32 の CAN_TIxR と同じ並び (拡張: id<<3 | 0x04、標準: id<<21、RTR: 0x02)。
/// 出典: RobStride/CAN-USB-data-conversion の変換ツールのソース (拡張IDのみ。標準IDとRTRは慣例からの推定)。
/// ビットレート設定コマンド: `41 54 3B <コード> 00 0D 0A`
/// コード (使用者の報告): 01=1M 02=500k 03=250k 04=125k 05=5M 06=4M 07=3M 08=2M
/// (5M〜2M は CAN FD のデータ速度と思われる。01,02 以外は実機で未確認)
const AT_BITRATES: [(u32, u8); 8] = [
    (1_000_000, 1),
    (500_000, 2),
    (250_000, 3),
    (125_000, 4),
    (5_000_000, 5),
    (4_000_000, 6),
    (3_000_000, 7),
    (2_000_000, 8),
];

pub fn at_bitrate_cmd(bps: u32) -> Result<Vec<u8>> {
    let Some((_, code)) = AT_BITRATES.iter().find(|(b, _)| *b == bps) else {
        anyhow::bail!("このアダプタで使えるビットレート: 1000000 / 500000 / 250000 / 125000 / 5000000 / 4000000 / 3000000 / 2000000");
    };
    Ok(vec![0x41, 0x54, 0x3B, *code, 0x00, 0x0D, 0x0A])
}

pub fn encode_at(f: &Frame) -> Result<Vec<u8>> {
    if f.data.len() > 8 {
        anyhow::bail!("データが8バイトを超えています");
    }
    let mut reg: u32 = if f.ext {
        if f.id > 0x1FFF_FFFF {
            anyhow::bail!("IDが範囲外です: {:X}", f.id);
        }
        (f.id << 3) | 0x04
    } else {
        if f.id > 0x7FF {
            anyhow::bail!("IDが範囲外です: {:X}", f.id);
        }
        f.id << 21
    };
    if f.rtr {
        reg |= 0x02;
    }
    let dlc = if f.rtr { f.dlc.min(8) } else { f.data.len() };
    let mut v = vec![b'A', b'T'];
    v.extend(reg.to_be_bytes());
    v.push(dlc as u8);
    // RTR でもフレーム長を固定するため、DLC 分のゼロを付ける (アダプタ側の実際の扱いは未確認)
    if f.rtr {
        v.extend(std::iter::repeat_n(0u8, dlc));
    } else {
        v.extend(&f.data);
    }
    v.extend(b"\r\n");
    Ok(v)
}

/// 受信バッファから完成したフレームを取り出す。`AT` で始まらないゴミや壊れた並びは1バイトずつ捨てて再同期する。
pub fn parse_at(buf: &mut Vec<u8>, ts: f64) -> Vec<Frame> {
    let mut out = Vec::new();
    loop {
        // 先頭を "AT" に合わせる
        match buf.windows(2).position(|w| w == b"AT") {
            Some(0) => {}
            Some(p) => {
                buf.drain(..p);
            }
            None => {
                // 末尾の 'A' だけは次の 'T' 待ちで残す
                let keep = usize::from(buf.last() == Some(&b'A'));
                let n = buf.len() - keep;
                buf.drain(..n);
                return out;
            }
        }
        if buf.len() < 7 {
            return out;
        }
        let dlc = buf[6] as usize;
        if dlc > 8 {
            buf.drain(..1);
            continue;
        }
        let total = 7 + dlc + 2;
        if buf.len() < total {
            return out;
        }
        if &buf[7 + dlc..total] != b"\r\n" {
            buf.drain(..1);
            continue;
        }
        let reg = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]);
        let ext = reg & 0x04 != 0;
        let rtr = reg & 0x02 != 0;
        let id = if ext { reg >> 3 } else { reg >> 21 };
        let data = if rtr { vec![] } else { buf[7..7 + dlc].to_vec() };
        out.push(Frame { ts, id, ext, rtr, err: false, tx: false, dlc, data });
        buf.drain(..total);
    }
}

fn spawn_at(path: &str, baud: u32, start: Instant, tx: Sender<Event>) -> Result<Bus> {
    let port = serialport::new(path, baud)
        .timeout(Duration::from_millis(200))
        .open()
        .with_context(|| format!("{path} を開けません (権限は dialout グループ等を確認)"))?;
    port.clear(serialport::ClearBuffer::Input)?;
    let mut reader = port.try_clone().context("シリアルポートを複製できません")?;
    thread::spawn(move || {
        let mut buf = Vec::<u8>::new();
        let mut chunk = [0u8; 512];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => {}
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    for f in parse_at(&mut buf, start.elapsed().as_secs_f64()) {
                        if tx.send(Event::Frame(f)).is_err() {
                            return;
                        }
                    }
                    if buf.len() > 4096 {
                        buf.clear();
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {}
                Err(e) => {
                    let _ = tx.send(Event::Error(format!("シリアル受信エラー: {e}")));
                    return;
                }
            }
        }
    });
    Ok(Bus::At(Mutex::new(port)))
}

fn spawn_slcan(path: &str, bitrate: u32, start: Instant, tx: Sender<Event>) -> Result<Bus> {
    let code = slcan_speed_code(bitrate)?;
    let mut port = serialport::new(path, 115_200)
        .timeout(Duration::from_millis(200))
        .open()
        .with_context(|| format!("{path} を開けません (権限は dialout グループ等を確認)"))?;

    // 初期化: クローズ → ビットレート → タイムスタンプ無効 → オープン
    for cmd in ["C\r".to_string(), format!("S{code}\r"), "Z0\r".into(), "O\r".into()] {
        port.write_all(cmd.as_bytes())?;
        port.flush()?;
        thread::sleep(Duration::from_millis(50));
    }
    port.clear(serialport::ClearBuffer::Input)?;

    let mut reader = port.try_clone().context("シリアルポートを複製できません")?;
    thread::spawn(move || {
        let mut buf = Vec::<u8>::new();
        let mut chunk = [0u8; 256];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => {}
                Ok(n) => {
                    for &b in &chunk[..n] {
                        match b {
                            b'\r' => {
                                if let Ok(line) = std::str::from_utf8(&buf)
                                    && let Some(f) = parse_slcan(line, start.elapsed().as_secs_f64())
                                    && tx.send(Event::Frame(f)).is_err()
                                {
                                    return;
                                }
                                buf.clear();
                            }
                            0x07 => {
                                let _ = tx.send(Event::Error("CANable がエラー(BELL)を返しました".into()));
                                buf.clear();
                            }
                            _ if buf.len() < 64 => buf.push(b),
                            _ => buf.clear(),
                        }
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {}
                Err(e) => {
                    let _ = tx.send(Event::Error(format!("シリアル受信エラー: {e}")));
                    return;
                }
            }
        }
    });
    Ok(Bus::Slcan(Mutex::new(port)))
}

/// SocketCAN インターフェースの現在のビットレート (取得できなければ None。vcan 等)
pub fn socket_bitrate(iface: &str) -> Option<u32> {
    let out = std::process::Command::new("ip").args(["-d", "link", "show", iface]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let rest = text.split("bitrate ").nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

/// "500000" / "500k" / "1M" を bps に
pub fn parse_bitrate(s: &str) -> Result<u32> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mul) = match s.strip_suffix('k') {
        Some(n) => (n, 1_000.0),
        None => match s.strip_suffix('m') {
            Some(n) => (n, 1_000_000.0),
            None => (s.as_str(), 1.0),
        },
    };
    let v: f64 = num.trim().parse().map_err(|_| anyhow!("数値で指定してください (例: 500000, 250k, 1M)"))?;
    let bps = (v * mul).round();
    if !(1_000.0..=10_000_000.0).contains(&bps) {
        anyhow::bail!("ビットレートが範囲外です");
    }
    Ok(bps as u32)
}

pub fn fmt_bitrate(bps: u32) -> String {
    if bps.is_multiple_of(1_000_000) {
        format!("{}M", bps / 1_000_000)
    } else if bps.is_multiple_of(1_000) {
        format!("{}k", bps / 1_000)
    } else {
        format!("{bps}")
    }
}

#[cfg(test)]
mod at_tests {
    use super::*;

    #[test]
    fn at_format_matches_official_tool() {
        // RobStride 公式変換ツールの例: 90 07 E8 0C ↔ 12 00 FD 01 (ID 0x1200FD01)
        let f = Frame::new(0x1200FD01, true, vec![1, 2, 3]);
        assert_eq!(encode_at(&f).unwrap(), [0x41, 0x54, 0x90, 0x07, 0xE8, 0x0C, 3, 1, 2, 3, 0x0D, 0x0A]);
        let mut buf = encode_at(&f).unwrap();
        let got = parse_at(&mut buf, 1.5);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].id, got[0].ext, got[0].rtr, got[0].data.clone(), got[0].ts), (0x1200FD01, true, false, vec![1, 2, 3], 1.5));
        assert!(buf.is_empty());
    }

    #[test]
    fn at_bitrate_commands() {
        assert_eq!(at_bitrate_cmd(1_000_000).unwrap(), [0x41, 0x54, 0x3B, 0x01, 0x00, 0x0D, 0x0A]);
        assert_eq!(at_bitrate_cmd(500_000).unwrap(), [0x41, 0x54, 0x3B, 0x02, 0x00, 0x0D, 0x0A]);
        assert_eq!(at_bitrate_cmd(250_000).unwrap()[3], 3);
        assert_eq!(at_bitrate_cmd(125_000).unwrap()[3], 4);
        assert_eq!(at_bitrate_cmd(2_000_000).unwrap()[3], 8);
        assert!(at_bitrate_cmd(800_000).is_err());
    }

    #[test]
    fn at_parser_resyncs_and_handles_split_input() {
        // データ内に "AT\r\n" を含むフレームと、前後のゴミ
        let a = encode_at(&Frame::new(0x0F00FD7F, true, vec![0x41, 0x54, 0x0D, 0x0A, 0, 0, 0, 0])).unwrap();
        let b = encode_at(&Frame::new(0x123, false, vec![])).unwrap();
        let mut stream = b"OK\r\nxx A".to_vec();
        stream.extend(&a);
        stream.extend([0x00, 0x41]);
        stream.extend(&b);
        let mut buf = Vec::new();
        let mut out = vec![];
        for chunk in stream.chunks(3) {
            buf.extend_from_slice(chunk);
            out.extend(parse_at(&mut buf, 0.0));
        }
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!((out[0].id, out[0].data.len()), (0x0F00FD7F, 8));
        assert_eq!(out[0].data[..4], [0x41, 0x54, 0x0D, 0x0A]);
        assert_eq!((out[1].id, out[1].ext), (0x123, false));

        let mut r = Frame::new(0x7FF, false, vec![]);
        r.rtr = true;
        r.dlc = 4;
        let mut buf = encode_at(&r).unwrap();
        let g = parse_at(&mut buf, 0.0);
        assert_eq!((g[0].rtr, g[0].dlc, g[0].id), (true, 4, 0x7FF));
        assert!(encode_at(&Frame::new(0x2000_0000, true, vec![])).is_err());
    }
}
