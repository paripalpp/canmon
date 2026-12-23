mod app;
mod can;
mod fw;
mod preset;
mod proto;
mod ui;

use anyhow::Result;
use app::{App, BuildStage, Filter, InputKind, Mode, Tab};
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

/// Cangaroo風のTUI CANモニタ
#[derive(Parser)]
#[command(version)]
struct Args {
    /// SocketCANインターフェース名 (例: can0, vcan0)。省略するとプリセット、それも無ければデモ信号。
    #[arg(conflicts_with_all = ["canable", "robstride_usb"])]
    interface: Option<String>,

    /// slcanファームの CANable をシリアルデバイスで直接指定 (例: --canable=/dev/ttyACM0)
    #[arg(long, value_name = "DEVICE", conflicts_with = "robstride_usb")]
    canable: Option<String>,

    /// RobStride 公式 USB-CAN アダプタをシリアルデバイスで指定 (例: --robstride-usb=/dev/ttyUSB0)
    #[arg(long, value_name = "DEVICE")]
    robstride_usb: Option<String>,

    /// --robstride-usb のシリアル速度 [bps] (既定 921600)
    #[arg(long, value_name = "BPS")]
    serial_baud: Option<u32>,

    /// --canable 使用時のビットレート [bps] (既定: プリセット、無ければ500000)
    #[arg(long)]
    bitrate: Option<u32>,

    /// プリセットを読み込む。省略時は "default" プリセットがあればそれを使う
    #[arg(short, long, value_name = "NAME")]
    preset: Option<String>,

    /// "default" プリセットを自動で読み込まない
    #[arg(long, conflicts_with = "preset")]
    no_preset: bool,

    /// デコードに使うプロトコル定義 (例: odrive, robstride:rs03, vesc, damiao)。TUIでは d キー
    #[arg(long, value_name = "NAME")]
    protocol: Option<String>,

    /// 追加のプロトコル定義ファイル (TOML)。複数指定可
    #[arg(long, value_name = "FILE")]
    defs: Vec<std::path::PathBuf>,

    /// 利用可能なプロトコル定義を一覧表示して終了
    #[arg(long)]
    list_protocols: bool,

    /// 保存済みプリセットを一覧表示して終了
    #[arg(long)]
    list_presets: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.list_presets {
        for n in preset::list()? {
            println!("{n}{}", if n == preset::DEFAULT_NAME { "  (自動読み込み)" } else { "" });
        }
        return Ok(());
    }

    let (protos, warns) = proto::load_all(&args.defs);
    if args.list_protocols {
        for p in &protos {
            println!("{:<18} {}", p.name, p.description);
        }
        for w in warns {
            eprintln!("警告: {w}");
        }
        return Ok(());
    }

    // 明示指定は必ず読めること。default は存在すれば自動適用。
    let (pname, pre) = match (&args.preset, args.no_preset) {
        (Some(n), _) => (Some(n.clone()), preset::load(n)?),
        (None, false) if preset::exists(preset::DEFAULT_NAME) => {
            (Some(preset::DEFAULT_NAME.to_string()), preset::load(preset::DEFAULT_NAME)?)
        }
        _ => (None, preset::Preset::default()),
    };

    // 接続先: コマンドライン > プリセット > デモ
    let cli_src = args.canable.is_some() || args.interface.is_some() || args.robstride_usb.is_some();
    let (canable, interface, robstride_usb) = if cli_src {
        (args.canable.clone(), args.interface.clone(), args.robstride_usb.clone())
    } else {
        (pre.canable.clone(), pre.interface.clone(), pre.robstride_usb.clone())
    };
    let serial_baud = args.serial_baud.or(pre.serial_baud);
    let bitrate = args.bitrate.or(pre.bitrate);

    let start = Instant::now();
    let (src, name) = match (&canable, &interface) {
        _ if robstride_usb.is_some() => {
            let dev = robstride_usb.clone().unwrap();
            (can::Source::At(dev.clone(), serial_baud.unwrap_or(921_600)), dev)
        }
        (Some(dev), _) => (can::Source::Canable(dev.clone(), bitrate.unwrap_or(500_000)), dev.clone()),
        (None, Some(i)) => (can::Source::Socket(i.clone()), i.clone()),
        (None, None) => (can::Source::Demo, "demo".into()),
    };
    let (rx, bus) = can::spawn(src, start)?;
    let mut app = App::new(name, bus, rx, start);
    app.bitrate = match (&canable, &interface) {
        _ if robstride_usb.is_some() => bitrate,
        (Some(_), _) => Some(bitrate.unwrap_or(500_000)),
        (None, Some(i)) => can::socket_bitrate(i),
        _ => None,
    };
    // AT形式アダプタは接続時に指定ビットレートを送る (指定が無ければアダプタの現在値のまま)
    if robstride_usb.is_some()
        && let Some(b) = bitrate
        && let Err(e) = app.bus.set_bitrate(&app.iface, b)
    {
        app.bitrate = None;
        app.status = format!("ビットレート設定失敗: {e}");
    }
    app.conn = preset::Preset { interface, canable, robstride_usb, serial_baud, bitrate, ..Default::default() };
    app.preset_name = pname;
    app.protos = protos;

    if let Some(p) = args.protocol.as_ref().or(pre.protocol.as_ref()) {
        app.set_protocol(p);
    }
    if let Some(w) = warns.first() {
        app.status = format!("定義ファイルの警告: {w}");
    }
    if let Some(f) = &pre.filter {
        match Filter::parse(f) {
            Ok(f) => app.filter = f,
            Err(e) => app.status = format!("プリセットのフィルタが不正: {e}"),
        }
    }
    for d in &pre.devices {
        app.add_device(d);
    }
    for t in &pre.tx {
        app.add_tx(t);
    }
    if let Some(n) = &app.preset_name
        && app.status.starts_with("下部")
    {
        app.status = format!("プリセット {n} を読み込みました");
    }

    let mut term = ratatui::init();
    let res = run(&mut term, &mut app);
    ratatui::restore();
    res
}

fn run(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let mut drawn = Instant::now() - Duration::from_secs(1);
    while !app.quit {
        app.tick();
        // FW更新中は ACK を待つたびに画面更新で止まらないよう、描画を間引いて高速にループする
        let busy = app.fw_running();
        if !busy || drawn.elapsed() >= Duration::from_millis(80) {
            term.draw(|f| ui::draw(f, app))?;
            drawn = Instant::now();
        }
        if event::poll(Duration::from_millis(if busy { 1 } else { 30 }))?
            && let Event::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
        {
            on_key(app, k);
        }
    }
    Ok(())
}

fn on_key(app: &mut App, k: KeyEvent) {
    if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
        app.quit = true;
        return;
    }

    if k.code != KeyCode::Enter && app.act_confirm.take().is_some() {
        app.status = "取り消しました".into();
    }

    if app.builder.is_some() {
        on_builder_key(app, k);
        return;
    }

    if matches!(app.mode, Mode::Input(..)) {
        on_input_key(app, k);
        return;
    }

    // タブ固有のキーを先に処理し、残りを共通のキーにする
    let handled = match app.tab {
        Tab::Devices => on_devices_key(app, k.code),
        Tab::Transmit => on_transmit_key(app, k.code),
        Tab::Fw => on_fw_key(app, k.code),
        Tab::Trace | Tab::Messages => false,
    };
    if !handled {
        on_global_key(app, k.code);
    }
}

/// 下部の1行入力中のキー
fn on_input_key(app: &mut App, k: KeyEvent) {
    let Mode::Input(kind, buf) = &mut app.mode else { return };
    let kind = *kind;
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Backspace => {
            buf.pop();
        }
        KeyCode::Char(c) => buf.push(c),
        KeyCode::Tab if kind == InputKind::FwFile => {
            let (done, cands) = fw::complete_path(buf);
            *buf = done;
            app.status = candidates_text(&cands);
        }
        KeyCode::Enter => {
            let text = std::mem::take(buf);
            app.mode = Mode::Normal;
            submit_input(app, kind, &text);
        }
        _ => {}
    }
}

/// パス補完の候補一覧 (多いときは先頭だけ)
fn candidates_text(cands: &[String]) -> String {
    const MAX: usize = 12;
    let shown: Vec<&str> = cands.iter().take(MAX).map(String::as_str).collect();
    let more = if cands.len() > MAX { format!("  … 他{}件", cands.len() - MAX) } else { String::new() };
    format!("{}{more}", shown.join("  "))
}

fn submit_input(app: &mut App, kind: InputKind, text: &str) {
    match kind {
        InputKind::Filter => match Filter::parse(text) {
            Ok(f) => {
                app.status = if f.is_empty() { "フィルタ解除".into() } else { format!("フィルタ: {}", f.raw) };
                app.filter = f;
                app.scroll_back = 0;
            }
            Err(e) => app.status = format!("フィルタ書式エラー: {e}"),
        },
        InputKind::TxAdd => app.add_tx(text),
        InputKind::TxEdit => app.replace_tx(app.tx_sel, text),
        InputKind::DevAdd => app.add_device(text),
        InputKind::DevProto => app.set_device_protocol(text),
        InputKind::FwFile => {
            app.status.clear();
            app.fw_path = text.trim().to_string();
            app.fw_confirm = false;
        }
        InputKind::FwTarget | InputKind::FwHost => match App::parse_id8(text) {
            Some(v) => {
                if kind == InputKind::FwTarget {
                    app.fw_target = v;
                } else {
                    app.fw_host = v;
                }
                app.fw_confirm = false;
            }
            None => app.status = "0..255 (または 0x00..0xFF) で入力してください".into(),
        },
        InputKind::Protocol => app.set_protocol(text),
        InputKind::Bitrate => app.set_bitrate(text),
        InputKind::SavePreset => app.save_preset(text.trim()),
    }
}

fn input(app: &mut App, kind: InputKind, init: impl Into<String>) {
    app.mode = Mode::Input(kind, init.into());
}

/// FW Update タブ固有のキー。処理したら true
fn on_fw_key(app: &mut App, code: KeyCode) -> bool {
    let running = app.fw_running();
    match code {
        KeyCode::Esc if running => {
            let unwritten = app.fw.as_ref().is_some_and(|o| o.phase.before_start());
            app.fw_abort();
            app.status = if unwritten {
                "FW更新を中止しました (まだ何も書き込んでいません)".into()
            } else {
                "FW更新を中止しました (相手は更新途中の状態のままです。再度更新してください)".into()
            };
        }
        KeyCode::Esc => {
            app.fw_confirm = false;
            app.status.clear();
        }
        KeyCode::Char('f') if !running => input(app, InputKind::FwFile, app.fw_path.clone()),
        KeyCode::Char('i') if !running => input(app, InputKind::FwTarget, app.fw_target.to_string()),
        KeyCode::Char('H') if !running => input(app, InputKind::FwHost, format!("0x{:X}", app.fw_host)),
        KeyCode::Enter if !running => {
            if app.fw_confirm {
                app.fw_start();
            } else if app.fw_path.trim().is_empty() {
                app.status = "ファームウェアのファイルを指定してください (f)".into();
            } else {
                app.fw_confirm = true;
            }
        }
        _ => return false,
    }
    true
}

/// Devices タブ固有のキー。処理したら true
fn on_devices_key(app: &mut App, code: KeyCode) -> bool {
    match code {
        KeyCode::Enter if app.dev_focus_actions => app.action_start(),
        KeyCode::Enter => app.dev_focus_actions = true,
        KeyCode::Char(' ') => app.action_toggle_periodic(),
        KeyCode::Char('f') => app.dev_focus_actions = !app.dev_focus_actions,
        KeyCode::Char('n') => {
            let init = app.active_proto().map(|p| format!("{}:", p.name)).unwrap_or_default();
            input(app, InputKind::DevAdd, init);
        }
        KeyCode::Char('t') => {
            if let Some(d) = app.sel_device() {
                let init = app.protos[d.proto].name.clone();
                input(app, InputKind::DevProto, init);
            }
        }
        KeyCode::Delete => app.remove_device(),
        _ => return false,
    }
    true
}

/// Transmit タブ固有のキー。処理したら true
fn on_transmit_key(app: &mut App, code: KeyCode) -> bool {
    match code {
        KeyCode::Enter => app.send_job(app.tx_sel),
        KeyCode::Char(' ') => app.toggle_cyclic(),
        KeyCode::Char('d') => app.delete_job(),
        KeyCode::Char('e') => app.edit_job(),
        _ => return false,
    }
    true
}

/// どのタブでも使えるキー
fn on_global_key(app: &mut App, code: KeyCode) {
    const PAGE: i64 = 20;
    match code {
        KeyCode::Char('q') if app.fw_running() => {
            app.status = "FW更新中は終了できません。中止するなら FW Update タブで Esc".into();
        }
        KeyCode::Char('q') => app.quit = true,
        KeyCode::Tab | KeyCode::Right => switch_tab(app, 1),
        KeyCode::BackTab | KeyCode::Left => switch_tab(app, -1),
        KeyCode::Char(c @ '1'..='5') => app.tab = Tab::ALL[c as usize - '1' as usize],
        KeyCode::Char('p') => {
            app.paused = !app.paused;
            app.status = if app.paused { "停止中 (受信は破棄されます)".into() } else { "再開".into() };
        }
        KeyCode::Char('c') => app.clear(),
        KeyCode::Char('s') => app.save_log(),
        // Transmit の d は削除 (on_transmit_key が先に処理する)
        KeyCode::Char('P' | 'd') => {
            let init = app.active_proto().map(|p| p.name.clone()).unwrap_or_default();
            input(app, InputKind::Protocol, init);
        }
        KeyCode::Char('m') => app.open_builder(),
        KeyCode::Char('b') => input(app, InputKind::Bitrate, app.bitrate.map(|b| b.to_string()).unwrap_or_default()),
        KeyCode::Char('w') => input(app, InputKind::SavePreset, app.preset_name.clone().unwrap_or_else(|| preset::DEFAULT_NAME.into())),
        KeyCode::Char('/') => input(app, InputKind::Filter, app.filter.raw.clone()),
        KeyCode::Char('x' | 'a') => {
            app.tab = Tab::Transmit;
            input(app, InputKind::TxAdd, "");
        }
        KeyCode::Up | KeyCode::Char('k') => nav(app, -1),
        KeyCode::Down | KeyCode::Char('j') => nav(app, 1),
        KeyCode::PageUp => nav(app, -PAGE),
        KeyCode::PageDown => nav(app, PAGE),
        KeyCode::Home => nav(app, i64::MIN / 2),
        KeyCode::End => nav(app, i64::MAX / 2),
        _ => {}
    }
}

fn on_builder_key(app: &mut App, k: KeyEvent) {
    let nmsgs = app.builder.as_ref().map(|b| app.protos[b.proto].message_list().len()).unwrap_or(0);
    let Some(b) = app.builder.as_mut() else { return };
    match b.stage {
        BuildStage::Pick => match k.code {
            KeyCode::Esc | KeyCode::Char('q') => app.builder = None,
            KeyCode::Up | KeyCode::Char('k') => b.pick = b.pick.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => b.pick = (b.pick + 1).min(nmsgs.saturating_sub(1)),
            KeyCode::PageUp => b.pick = b.pick.saturating_sub(10),
            KeyCode::PageDown => b.pick = (b.pick + 10).min(nmsgs.saturating_sub(1)),
            KeyCode::Home => b.pick = 0,
            KeyCode::End => b.pick = nmsgs.saturating_sub(1),
            KeyCode::Enter => app.builder_select(),
            _ => {}
        },
        BuildStage::Form => {
            let rows = b.specs.len() + 1; // 最後は周期
            match k.code {
                KeyCode::Esc if b.edit.is_some() || b.action.is_some() => app.builder = None,
                KeyCode::Esc => b.stage = BuildStage::Pick,
                KeyCode::Up | KeyCode::BackTab => b.sel = (b.sel + rows - 1) % rows,
                KeyCode::Down | KeyCode::Tab => b.sel = (b.sel + 1) % rows,
                KeyCode::Enter => app.builder_commit(),
                KeyCode::Backspace => {
                    if b.sel == b.specs.len() {
                        b.period.pop();
                    } else {
                        b.vals[b.sel].pop();
                        b.touched[b.sel] = true;
                    }
                }
                KeyCode::Char(c) => {
                    if b.sel == b.specs.len() {
                        b.period.push(c);
                    } else {
                        if !b.touched[b.sel] {
                            b.vals[b.sel].clear();
                            b.touched[b.sel] = true;
                        }
                        b.vals[b.sel].push(c);
                    }
                }
                _ => {}
            }
        }
    }
}

fn switch_tab(app: &mut App, dir: i32) {
    let n = Tab::ALL.len() as i32;
    let i = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0) as i32;
    app.tab = Tab::ALL[((i + dir).rem_euclid(n)) as usize];
}

/// delta>0 は下 (新しい方) へ。
fn nav(app: &mut App, delta: i64) {
    let apply = |v: usize, max: usize| (v as i64 + delta).clamp(0, max as i64) as usize;
    match app.tab {
        // Traceは「末尾から何行前か」なので符号が逆
        Tab::Trace => {
            let max = app.filtered_len();
            app.scroll_back = (app.scroll_back as i64 - delta).clamp(0, max as i64) as usize;
        }
        Tab::Messages => app.msg_sel = apply(app.msg_sel, app.msgs.len().saturating_sub(1)),
        Tab::Transmit => app.tx_sel = apply(app.tx_sel, app.tx_jobs.len().saturating_sub(1)),
        Tab::Fw => {}
        Tab::Devices => {
            if app.dev_focus_actions {
                let n = app.sel_device().map(|d| app.protos[d.proto].actions.len()).unwrap_or(0);
                app.act_sel = apply(app.act_sel, n.saturating_sub(1));
            } else {
                app.dev_sel = apply(app.dev_sel, app.devices.len().saturating_sub(1));
            }
        }
    }
}
