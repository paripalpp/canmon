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
    Demo,
}

impl Bus {
    /// 実行中にビットレートを変更する。slcanは C→S→O で再設定、SocketCANは `ip link` (要権限)。
    pub fn set_bitrate(&self, iface: &str, bps: u32) -> Result<()> {
        match self {
            Bus::Demo => anyhow::bail!("デモ信号ではビットレートを設定できません"),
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
}

/// 受信スレッドを起動する。
pub fn spawn(src: Source, start: Instant) -> Result<(Receiver<Event>, Bus)> {
    let (tx, rx) = channel();
    match src {
        Source::Canable(path, bitrate) => spawn_slcan(&path, bitrate, start, tx).map(|bus| (rx, bus)),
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
    let mut sigs = vec![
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
    if bps % 1_000_000 == 0 {
        format!("{}M", bps / 1_000_000)
    } else if bps % 1_000 == 0 {
        format!("{}k", bps / 1_000)
    } else {
        format!("{bps}")
    }
}
