//! 描画

use crate::app::{App, InputKind, Mode, Tab};
use crate::can::Frame;
use ratatui::{
    Frame as Term,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Tabs, Wrap},
};

fn id_color(id: u32) -> Color {
    const PAL: [Color; 8] = [
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::Green,
        Color::Yellow,
        Color::Magenta,
    ];
    PAL[(id.wrapping_mul(2654435761) >> 24) as usize % PAL.len()]
}

pub fn draw(t: &mut Term, app: &mut App) {
    let [head, body, foot] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(3), Constraint::Length(3)]).areas(t.area());

    draw_head(t, app, head);
    match app.tab {
        Tab::Trace => draw_trace(t, app, body),
        Tab::Messages => draw_msgs(t, app, body),
        Tab::Devices => draw_devices(t, app, body),
        Tab::Transmit => draw_tx(t, app, body),
        Tab::Fw => draw_fw(t, app, body),
    }
    draw_foot(t, app, foot);
    if app.builder.is_some() {
        draw_builder(t, app, body);
    }
}

fn draw_builder(t: &mut Term, app: &App, area: Rect) {
    let Some(b) = &app.builder else { return };
    let proto = &app.protos[b.proto];
    let w = area.width.saturating_sub(4).min(110);
    let h = area.height.saturating_sub(2).max(8);
    let r = Rect::new(area.x + (area.width.saturating_sub(w)) / 2, area.y + 1, w, h.min(area.height));
    t.render_widget(Clear, r);
    match b.stage {
        crate::app::BuildStage::Pick => {
            let items: Vec<ListItem> = proto
                .message_list()
                .into_iter()
                .map(|(n, d)| {
                    ListItem::new(Line::from(vec![
                        Span::styled(format!("{n:<26}"), Style::new().bold()),
                        Span::styled(d.to_string(), Style::new().dark_gray()),
                    ]))
                })
                .collect();
            let list = List::new(items)
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
                .block(Block::bordered().title(format!(" 送信メッセージを選択 [{}]  ↑↓:選択  Enter:決定  Esc:閉じる ", proto.name)));
            t.render_stateful_widget(list, r, &mut ListState::default().with_selected(Some(b.pick)));
        }
        crate::app::BuildStage::Form => {
            let editing = b.edit.is_some();
            let name = b.title.clone().unwrap_or_else(|| proto.message_list().get(b.msg).map(|x| x.0).unwrap_or("").to_string());
            let [form, prev] = Layout::vertical([Constraint::Min(4), Constraint::Length(4)]).areas(r);
            let mut lines: Vec<Line> = Vec::new();
            let namew = b.specs.iter().map(|s| s.name.len()).max().unwrap_or(6).max(10);
            for (i, s) in b.specs.iter().enumerate() {
                let sel = i == b.sel;
                let st = if sel { Style::new().fg(Color::Black).bg(Color::Yellow).bold() } else { Style::new().bold() };
                let cursor = if sel { "█" } else { "" };
                lines.push(Line::from(vec![
                    Span::raw(if sel { "▶ " } else { "  " }),
                    Span::styled(format!("{:<namew$}", s.name), Style::new().fg(Color::Cyan)),
                    Span::raw(" = "),
                    Span::styled(format!("{}{cursor}", b.vals[i]), st),
                    Span::styled(format!("    {}", s.hint), Style::new().dark_gray()),
                ]));
            }
            let sel = b.sel == b.specs.len();
            lines.push(Line::from(vec![
                Span::raw(if sel { "▶ " } else { "  " }),
                Span::styled(format!("{:<namew$}", "period[ms]"), Style::new().fg(Color::Cyan)),
                Span::raw(" = "),
                Span::styled(format!("{}{}", b.period, if sel { "█" } else { "" }), if sel { Style::new().fg(Color::Black).bg(Color::Yellow).bold() } else { Style::new().bold() }),
                Span::styled("    空=1回だけ送信 / 数値=その周期で送り続ける", Style::new().dark_gray()),
            ]));
            t.render_widget(
                Paragraph::new(lines).block(Block::bordered().title(format!(" {}{name} [{}]  ↑↓/Tab:項目  Enter:{}  Esc:{} ", if editing { "編集: " } else { "" }, proto.name, if editing { "更新" } else if b.action.is_some() { "実行" } else { "ジョブ追加" }, if editing || b.action.is_some() { "キャンセル" } else { "戻る" }))),
                form,
            );
            let pl = match app.builder_preview() {
                Some(Ok(f)) => {
                    let dec = proto.decode(&f).map(|d| d.summary()).unwrap_or_default();
                    vec![
                        Line::from(vec![
                            Span::styled("→ ", Style::new().fg(Color::LightGreen)),
                            Span::styled(format!("{}#{}", f.id_str(), f.data.iter().map(|b| format!("{b:02X}")).collect::<String>()), Style::new().bold()),
                            Span::styled(format!("  ({} / DLC {})", if f.ext { "EXT" } else { "STD" }, f.data.len()), Style::new().dark_gray()),
                        ]),
                        Line::from(Span::styled(dec, Style::new().fg(Color::LightCyan))),
                    ]
                }
                Some(Err(e)) => vec![Line::from(Span::styled(format!("✗ {e:#}"), Style::new().fg(Color::Red)))],
                None => vec![],
            };
            t.render_widget(Paragraph::new(pl).wrap(Wrap { trim: true }).block(Block::bordered().title(" プレビュー ")), prev);
        }
    }
}

fn draw_head(t: &mut Term, app: &App, area: Rect) {
    let [tabs, info] = Layout::horizontal([Constraint::Length(62), Constraint::Min(10)]).areas(area);
    let idx = Tab::ALL.iter().position(|x| *x == app.tab).unwrap_or(0);
    t.render_widget(
        Tabs::new(Tab::ALL.map(|x| x.title()))
            .select(idx)
            .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan).bold())
            .block(Block::bordered().title(" canmon ")),
        tabs,
    );

    let mut spans = vec![
        Span::raw(" if: "),
        Span::styled(app.iface.clone(), Style::new().fg(Color::Cyan).bold()),
        Span::raw(format!("   rx: {}  {:.0} fps   IDs: {}", app.total, app.fps, app.msgs.len())),
    ];
    if let Some(p) = app.active_proto() {
        spans.push(Span::raw("   proto: "));
        spans.push(Span::styled(p.name.clone(), Style::new().fg(Color::LightCyan).bold()));
    }
    let br = app.bitrate.map(crate::can::fmt_bitrate).unwrap_or_else(|| "-".into());
    spans.push(Span::raw("   bitrate: "));
    spans.push(Span::styled(br, Style::new().fg(Color::Cyan).bold()));
    if app.paused {
        spans.push(Span::styled("   [PAUSED]", Style::new().fg(Color::Black).bg(Color::Yellow).bold()));
    }
    if !app.filter.is_empty() {
        spans.push(Span::styled(format!("   filter: {}", app.filter.raw), Style::new().fg(Color::Yellow)));
    }
    t.render_widget(Paragraph::new(Line::from(spans)).block(Block::bordered()), info);
}

fn frame_row(f: &Frame, dec: Option<String>) -> Row<'static> {
    let base = if f.err {
        Style::new().fg(Color::Red)
    } else if f.tx {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new()
    };
    let kind = if f.err {
        "ERR"
    } else if f.rtr {
        "RTR"
    } else if f.ext {
        "EXT"
    } else {
        "STD"
    };
    Row::new(vec![
        Cell::from(format!("{:>10.6}", f.ts)),
        Cell::from(if f.tx { "Tx" } else { "Rx" }),
        Cell::from(f.id_str()).style(Style::new().fg(id_color(f.id)).bold()),
        Cell::from(kind),
        Cell::from(f.dlc.to_string()),
        Cell::from(f.data_str()),
        Cell::from(f.ascii()),
        Cell::from(dec.unwrap_or_default()).style(Style::new().fg(Color::LightCyan)),
    ])
    .style(base)
}

fn header(cols: &[&'static str]) -> Row<'static> {
    Row::new(cols.iter().map(|c| Cell::from(*c)).collect::<Vec<_>>())
        .style(Style::new().add_modifier(Modifier::BOLD).fg(Color::Black).bg(Color::Gray))
}

fn draw_trace(t: &mut Term, app: &mut App, area: Rect) {
    let rows_h = area.height.saturating_sub(3) as usize; // 枠2 + ヘッダ1
    let total = app.filtered_len();
    app.scroll_back = app.scroll_back.min(total.saturating_sub(rows_h));

    let mut rows: Vec<Row> = app
        .trace
        .iter()
        .rev()
        .filter(|f| app.filter.matches(f))
        .skip(app.scroll_back)
        .take(rows_h)
        .map(|f| frame_row(f, app.decode(f).map(|d| d.summary())))
        .collect();
    rows.reverse();

    let title = if app.scroll_back == 0 {
        format!(" Trace ({total}) · following ")
    } else {
        format!(" Trace ({total}) · -{} (End: 追従) ", app.scroll_back)
    };
    let table = Table::new(
        rows,
        [
            Constraint::Length(11),
            Constraint::Length(3),
            Constraint::Length(9),
            Constraint::Length(4),
            Constraint::Length(3),
            Constraint::Length(23),
            Constraint::Length(8),
            Constraint::Min(10),
        ],
    )
    .header(header(&["Time[s]", "Dir", "ID", "Type", "DLC", "Data", "ASCII", "Decoded"]))
    .block(Block::bordered().title(title));
    t.render_widget(table, area);
}

fn draw_msgs(t: &mut Term, app: &mut App, full: Rect) {
    let now = app.now();
    let (area, detail) = if app.active.is_some() {
        let [a, d] = Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(full);
        (a, Some(d))
    } else {
        (full, None)
    };
    let ids: Vec<_> = app.msgs.iter().filter(|(_, s)| app.filter.matches(&s.last)).collect();
    app.msg_sel = app.msg_sel.min(ids.len().saturating_sub(1));

    let rows: Vec<Row> = ids
        .iter()
        .map(|((id, ext), s)| {
            // 直近1秒以内に変化したバイトを強調
            let mut spans = Vec::new();
            for (i, b) in s.last.data.iter().enumerate() {
                let hot = i < 64 && now - s.changed_at[i] < 1.0;
                let st = if hot { Style::new().fg(Color::Black).bg(Color::Yellow) } else { Style::new() };
                spans.push(Span::styled(format!("{b:02X}"), st));
                spans.push(Span::raw(" "));
            }
            let period = s.period_ms.map(|p| format!("{p:.1}")).unwrap_or_else(|| "-".into());
            Row::new(vec![
                Cell::from(s.last.id_str()).style(Style::new().fg(id_color(*id)).bold()),
                Cell::from(if *ext { "EXT" } else { "STD" }),
                Cell::from(s.last.dlc.to_string()),
                Cell::from(s.count.to_string()),
                Cell::from(period),
                Cell::from(Line::from(spans)),
                Cell::from(s.last.ascii()),
                Cell::from(app.decode(&s.last).map(|d| d.name).unwrap_or_default()).style(Style::new().fg(Color::LightCyan)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(4),
            Constraint::Length(3),
            Constraint::Length(9),
            Constraint::Length(10),
            Constraint::Length(26),
            Constraint::Length(8),
            Constraint::Min(10),
        ],
    )
    .header(header(&["ID", "Type", "DLC", "Count", "Cycle[ms]", "Data", "ASCII", "Name"]))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(Block::bordered().title(format!(" Messages ({}) ", ids.len())));
    let mut st = TableState::default().with_selected(Some(app.msg_sel));
    t.render_stateful_widget(table, area, &mut st);

    if let Some(d) = detail {
        let sel = ids.get(app.msg_sel).and_then(|(_, s)| app.decode(&s.last).map(|dec| (dec, s.last.id_str())));
        let pname = app.active_proto().map(|p| p.name.clone()).unwrap_or_default();
        let (title, lines) = match sel {
            Some((dec, idstr)) => {
                let mut spans: Vec<Span> = Vec::new();
                for (k, v) in dec.ids.iter().map(|(k, v)| (k, v)).chain(dec.fields.iter().map(|(k, v)| (k, v))) {
                    spans.push(Span::styled(format!("{k}="), Style::new().dark_gray()));
                    spans.push(Span::styled(v.clone(), Style::new().bold()));
                    spans.push(Span::raw("   "));
                }
                let mut l = vec![Line::from(spans)];
                if !dec.description.is_empty() {
                    l.insert(0, Line::from(Span::styled(dec.description.clone(), Style::new().fg(Color::Gray))));
                }
                (format!(" Decoded [{pname}] {} · {idstr} ", dec.name), l)
            }
            None => (format!(" Decoded [{pname}] "), vec![Line::from("(選択中のIDはこの定義にありません)".dark_gray())]),
        };
        t.render_widget(
            Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: true }).block(Block::bordered().title(title)),
            d,
        );
    }
}

fn draw_fw(t: &mut Term, app: &mut App, area: Rect) {
    let now = app.now();
    let (dim, key) = (Style::new().dark_gray(), Style::new().fg(Color::Cyan).bold());
    let [cfg, prog, log] = Layout::vertical([Constraint::Length(8), Constraint::Length(6), Constraint::Min(3)]).areas(area);

    let file_info = match std::fs::metadata(crate::fw::expand_tilde(app.fw_path.trim())) {
        Ok(m) if m.is_file() => format!("{} バイト", m.len()),
        Ok(_) => "ファイルではありません".into(),
        Err(_) if app.fw_path.trim().is_empty() => "未指定".into(),
        Err(e) => format!("読めません: {e}"),
    };
    let running = app.fw_running();
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" ファイル  ", dim),
            Span::styled(if app.fw_path.is_empty() { "(未指定)".to_string() } else { app.fw_path.clone() }, Style::new().bold()),
            Span::styled(format!("   [{file_info}]"), dim),
        ]),
        Line::from(vec![
            Span::styled(" 対象ID    ", dim),
            Span::styled(format!("{} (0x{:02X})", app.fw_target, app.fw_target), Style::new().bold()),
            Span::styled("     ホストID  ", dim),
            Span::styled(format!("0x{:02X}", app.fw_host), Style::new().bold()),
            Span::styled(format!("     接続: {}", app.iface), dim),
        ]),
        Line::from(""),
    ];
    if running {
        lines.push(Line::from(Span::styled(" 更新中です。電源を切らず、バスに他の通信を流さないでください。Esc で中止 (中止するとモータは更新途中の状態になります)", Style::new().fg(Color::Yellow))));
    } else if app.fw_confirm {
        lines.push(Line::from(Span::styled(
            format!(" ⚠ ID 0x{:02X} のファームウェアを書き換えます。途中で失敗するとモータが起動しなくなることがあります。よければもう一度 Enter、やめるなら Esc", app.fw_target),
            Style::new().fg(Color::Black).bg(Color::Yellow).bold(),
        )));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" f", key),
            Span::styled(":ファイル  ", dim),
            Span::styled("i", key),
            Span::styled(":対象ID  ", dim),
            Span::styled("H", key),
            Span::styled(":ホストID  ", dim),
            Span::styled("Enter", key),
            Span::styled(":更新開始 (確認あり)", dim),
        ]));
    }
    lines.push(Line::from(Span::styled(" RobStride の OTA (CAN 2.0 / 1Mbps 想定)。更新中は周期送信を止め、Trace へはデータ転送を載せません。", dim)));
    t.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(Block::bordered().title(" FW Update · RobStride OTA ")), cfg);

    // --- 進捗
    let mut pl: Vec<Line> = Vec::new();
    match &app.fw {
        None => pl.push(Line::from(Span::styled(" 未実行", dim))),
        Some(o) => {
            let (color, state) = match o.phase {
                crate::fw::Phase::Done => (Color::LightGreen, "完了"),
                crate::fw::Phase::Failed => (Color::LightRed, "失敗"),
                _ => (Color::Cyan, o.phase.label()),
            };
            let end = o.finished.unwrap_or(now);
            let el = (end - o.started).max(0.0);
            let total = o.size();
            let done = o.bytes_done();
            let ratio = if o.phase == crate::fw::Phase::Done { 1.0 } else { done as f64 / total.max(1) as f64 };
            let speed = if el > 0.5 { done as f64 / el } else { 0.0 };
            let eta = if o.phase == crate::fw::Phase::Data && speed > 0.0 { format!("  残り約 {:.0} 秒", (total - done) as f64 / speed) } else { String::new() };
            pl.push(Line::from(vec![
                Span::styled(format!(" {state}"), Style::new().fg(color).bold()),
                Span::raw(format!("   {}/{} バイト  パケット {}/{}", done, total, o.next.min(o.packs), o.packs)),
                Span::styled(format!("   {el:.1}s  {:.1} KB/s{eta}   再送 {}", speed / 1000.0, o.resent), dim),
            ]));
            if let Some(e) = &o.error {
                pl.push(Line::from(Span::styled(format!(" {e}"), Style::new().fg(Color::LightRed))));
            }
            if let Some(u) = o.uid {
                pl.push(Line::from(Span::styled(format!(" MCU UID {}", u.iter().map(|b| format!("{b:02X}")).collect::<String>()), dim)));
            }
            let w = prog.width.saturating_sub(4) as usize;
            let filled = (ratio * w as f64) as usize;
            pl.push(Line::from(vec![
                Span::raw(" "),
                Span::styled("█".repeat(filled.min(w)), Style::new().fg(color)),
                Span::styled("░".repeat(w - filled.min(w)), dim),
                Span::raw(format!(" {:.0}%", ratio * 100.0)),
            ]));
        }
    }
    t.render_widget(Paragraph::new(pl).block(Block::bordered().title(" 進捗 ")), prog);

    // --- ログ (新しいものが下)
    let n = log.height.saturating_sub(2) as usize;
    let items: Vec<Line> = app
        .fw
        .as_ref()
        .map(|o| o.log.iter().rev().take(n).rev().map(|s| Line::from(format!(" {s}"))).collect())
        .unwrap_or_default();
    t.render_widget(Paragraph::new(items).block(Block::bordered().title(" ログ ")), log);
}

fn draw_tx(t: &mut Term, app: &mut App, area: Rect) {
    app.tx_sel = app.tx_sel.min(app.tx_jobs.len().saturating_sub(1));
    let rows: Vec<Row> = app
        .tx_jobs
        .iter()
        .map(|j| {
            let per = j.period_ms.map(|p| format!("{p} ms")).unwrap_or_else(|| "once".into());
            let (state, style) = if j.active {
                ("● RUN", Style::new().fg(Color::LightGreen))
            } else {
                ("○ off", Style::new().dark_gray())
            };
            Row::new(vec![
                Cell::from(j.text.clone()),
                Cell::from(per),
                Cell::from(state).style(style),
                Cell::from(j.sent.to_string()),
                Cell::from(app.decode(&j.frame).map(|d| d.summary()).unwrap_or_default()).style(Style::new().fg(Color::LightCyan)),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [Constraint::Length(30), Constraint::Length(10), Constraint::Length(8), Constraint::Length(8), Constraint::Min(10)],
    )
    .header(header(&["Frame (ID#DATA[@ms])", "Period", "State", "Sent", "Decoded"]))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(Block::bordered().title(" Transmit  (a:手入力  m:定義から作成  e:編集  P:プロトコル  Enter:1回送信  Space:周期ON/OFF  d:削除) "));
    let mut st = TableState::default().with_selected(if app.tx_jobs.is_empty() { None } else { Some(app.tx_sel) });
    t.render_stateful_widget(table, area, &mut st);
}

fn draw_foot(t: &mut Term, app: &App, area: Rect) {
    let [l1, l2] = Layout::vertical([Constraint::Length(1), Constraint::Length(2)]).areas(area);
    match &app.mode {
        Mode::Input(kind, buf) => {
            let label = match kind {
                InputKind::Filter => "filter (例: 100-1FF,!123 / 空で解除) > ",
                InputKind::TxAdd => "tx (例: 123#DEADBEEF@100) > ",
                InputKind::DevAdd => "デバイス (例: 5 / odrive:1 / robstride:rs03:0x7F) > ",
                InputKind::FwFile => "ファームウェア (.bin) のパス > ",
                InputKind::FwTarget => "更新するモータのID (例: 3 / 0x03) > ",
                InputKind::FwHost => "ホストID (既定 0xFD) > ",
                InputKind::DevProto => "このデバイスのプロトコル (例: vesc, odrive, damiao:dm4340) > ",
                InputKind::TxEdit => "tx 編集 (ID#DATA[@ms]) > ",
                InputKind::Protocol => "decode (空=OFF 例: odrive, vesc, damiao, robstride:rs03) > ",
                InputKind::Bitrate => "bitrate [bps] (例: 500000, 250k, 1M) > ",
                InputKind::SavePreset => "プリセット名 (default で自動読込) > ",
            };
            t.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(label, Style::new().fg(Color::Yellow).bold()),
                    Span::raw(buf.clone()),
                    Span::styled("█", Style::new().fg(Color::Yellow)),
                ])),
                l1,
            );
            let hint = if *kind == InputKind::FwFile {
                let cands = if app.status.is_empty() { String::new() } else { format!("\n{}", app.status) };
                format!("Enter:確定  Esc:キャンセル  Tab:パス補完 (~ 使用可){cands}")
            } else {
                "Enter:確定  Esc:キャンセル".to_string()
            };
            t.render_widget(Paragraph::new(hint).wrap(Wrap { trim: true }).dark_gray(), l2);
        }
        Mode::Normal => {
            t.render_widget(Paragraph::new(app.status.clone()).fg(Color::Yellow), l1);
            t.render_widget(
                Paragraph::new(
                    "←→/Tab/1-5:画面  p:停止  c:クリア  /:フィルタ  s:ログ保存  b:ビットレート  d/P:プロトコル  w:プリセット保存  x:手入力送信  m:定義から送信  ↑↓:移動  q:終了",
                )
                .wrap(Wrap { trim: true })
                .dark_gray(),
                l2,
            );
        }
    }
}

fn age_text(now: f64, ts: Option<f64>) -> String {
    match ts {
        Some(t) => {
            let a = (now - t).max(0.0);
            if a < 10.0 { format!("{a:.1}s") } else { format!("{:.0}s", a) }
        }
        None => "-".into(),
    }
}

fn draw_devices(t: &mut Term, app: &mut App, area: Rect) {
    app.dev_sel = app.dev_sel.min(app.devices.len().saturating_sub(1));
    let [main, help] = Layout::vertical([Constraint::Min(8), Constraint::Length(3)]).areas(area);
    let [top, bottom] = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(main);
    let left_w = (area.width as u32 * 45 / 100).clamp(46, 72) as u16;
    let [left, right] = Layout::horizontal([Constraint::Length(left_w), Constraint::Min(20)]).areas(top);

    draw_dev_help(t, app, help);
    draw_dev_list(t, app, left);
    draw_dev_state(t, app, right);
    draw_dev_actions(t, app, bottom);
}

fn focus_style(focused: bool) -> Style {
    Style::new().fg(if focused { Color::Cyan } else { Color::DarkGray })
}

/// 操作説明 (タイトルに詰めると狭い端末で隠れるので、専用の行に出す)
fn draw_dev_help(t: &mut Term, app: &App, help: Rect) {
    let list_focus = !app.dev_focus_actions;
    let (hl, dl) = (Style::new().fg(Color::Cyan).bold(), Style::new().dark_gray());
    let help_lines = vec![
        Line::from(vec![
            Span::styled(" [一覧] ", if list_focus { hl } else { dl }),
            Span::styled("↑↓:選択  Enter/f:アクションへ  n:追加 (例 odrive:1)  t:プロトコル変更  Del:削除", if list_focus { Style::new() } else { dl }),
        ]),
        Line::from(vec![
            Span::styled(" [操作] ", if !list_focus { hl } else { dl }),
            Span::styled("↑↓:選択  Enter:実行/値入力  Space:周期ON/OFF  f:一覧へ", if !list_focus { Style::new() } else { dl }),
        ]),
        Line::from(Span::styled(" ping=疎通確認  poll=状態取得  cmd=指令値 (周期にするとその間隔で送り続けます)", dl)),
    ];
    t.render_widget(Paragraph::new(help_lines), help);
}

fn draw_dev_list(t: &mut Term, app: &App, left: Rect) {
    let now = app.now();
    let list_focus = !app.dev_focus_actions;
    let rows: Vec<Row> = app
        .devices
        .values()
        .map(|d| {
            let alive = d.last_seen.is_some_and(|t| now - t < 2.0);
            let ping = d.ping_rtt_ms.map(|r| format!("{r:.1}ms")).or_else(|| d.ping_sent.map(|_| "…".to_string())).unwrap_or_else(|| "-".into());
            Row::new(vec![
                Cell::from(if alive { "●" } else { "○" }).style(Style::new().fg(if alive { Color::LightGreen } else { Color::DarkGray })),
                Cell::from(app.protos[d.proto].name.clone()).style(Style::new().fg(Color::LightCyan)),
                Cell::from(format!("{} (0x{:X})", d.addr, d.addr)),
                Cell::from(age_text(now, d.last_seen)),
                Cell::from(d.rx.to_string()),
                Cell::from(ping),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(2),
            Constraint::Length(17),
            Constraint::Length(11),
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Min(6),
        ],
    )
    .header(header(&["", "Protocol", "Addr", "Age", "Rx", "Ping"]))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(Block::bordered().border_style(focus_style(list_focus)).title(format!(" Devices ({}) ", app.devices.len())));
    let mut st = TableState::default().with_selected(if app.devices.is_empty() { None } else { Some(app.dev_sel) });
    t.render_stateful_widget(table, left, &mut st);
}

/// 選択中デバイスの受信内容
fn draw_dev_state(t: &mut Term, app: &App, right: Rect) {
    let now = app.now();
    let mut lines: Vec<Line> = Vec::new();
    let sel = app.sel_device();
    let title = match sel {
        Some(d) => format!(" {} · {} (0x{:X}) ", app.protos[d.proto].name, d.addr, d.addr),
        None => " Device ".into(),
    };
    match sel {
        None => {
            lines.push(Line::from(""));
            if app.active.is_some() {
                lines.push(Line::from("  デバイス未検出。状態報告を受信すると自動で一覧に追加されます。".dark_gray()));
            } else {
                lines.push(Line::from("  d でプロトコルを選ぶと、そのプロトコルの状態報告からデバイスを自動検出します。".dark_gray()));
            }
            lines.push(Line::from("  n で「プロトコル名:アドレス」(例 odrive:1, vesc:35) を入力して手動追加もできます。".dark_gray()));
            lines.push(Line::from("  デバイスごとにプロトコルを持つので、種類の違うデバイスを同じバスで扱えます。".dark_gray()));
        }
        Some(d) => {
            if let Some(r) = d.ping_rtt_ms {
                lines.push(Line::from(vec![Span::styled("ping ", Style::new().dark_gray()), Span::styled(format!("応答あり {r:.1} ms"), Style::new().fg(Color::LightGreen).bold())]));
            } else if d.ping_sent.is_some() {
                lines.push(Line::from(Span::styled("ping 応答待ち…", Style::new().fg(Color::Yellow))));
            }
            for pass in [true, false] {
                for m in d.msgs.iter().filter(|m| m.status == pass) {
                    let mut spans = vec![Span::styled(
                        format!("{}{} ({}) ", if pass { "" } else { "▷ " }, m.name, age_text(now, Some(m.ts))),
                        Style::new().fg(if pass { Color::LightCyan } else { Color::Gray }).bold(),
                    )];
                    for (k, v) in &m.fields {
                        spans.push(Span::styled(format!("{k}="), Style::new().dark_gray()));
                        spans.push(Span::raw(format!("{v}  ")));
                    }
                    lines.push(Line::from(spans));
                }
            }
            if d.msgs.is_empty() {
                lines.push(Line::from("  (まだ受信なし。Ping で確認できます)".dark_gray()));
            }
        }
    }
    t.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(Block::bordered().title(title)), right);
}

/// 選択中デバイスのプロトコルのアクション一覧
fn draw_dev_actions(t: &mut Term, app: &mut App, bottom: Rect) {
    let list_focus = !app.dev_focus_actions;
    let Some((pi, addr)) = app.sel_dev() else {
        t.render_widget(
            Paragraph::new("  デバイスを選択 / 追加すると、そのデバイスのプロトコルのアクションが表示されます。".dark_gray())
                .block(Block::bordered().border_style(focus_style(!list_focus)).title(" Actions ")),
            bottom,
        );
        return;
    };
    let proto = &app.protos[pi];
    let rows: Vec<Row> = proto
        .actions
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let params: Vec<String> = proto.action_form(i).into_iter().map(|f| f.name).collect();
            let (kc, kt) = match a.kind.as_str() {
                "ping" => (Color::LightMagenta, "ping"),
                "poll" => (Color::LightBlue, "poll"),
                _ => (Color::LightYellow, "cmd"),
            };
            let run = app.action_job((pi, addr), i).map(|j| match (j.active, j.period_ms) {
                (true, Some(p)) => format!("● {p}ms"),
                _ => "○ stop".to_string(),
            });
            Row::new(vec![
                Cell::from(kt).style(Style::new().fg(kc)),
                Cell::from(a.name.clone()).style(Style::new().bold()),
                Cell::from(if params.is_empty() { "-".to_string() } else { params.join(", ") }),
                Cell::from(run.clone().unwrap_or_default()).style(Style::new().fg(if run.as_deref().is_some_and(|r| r.starts_with('●')) { Color::LightGreen } else { Color::DarkGray })),
                Cell::from(a.description.clone()).style(Style::new().dark_gray()),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [Constraint::Length(5), Constraint::Length(28), Constraint::Length(28), Constraint::Length(10), Constraint::Min(10)],
    )
    .header(header(&["Kind", "Action", "Params", "Periodic", "Description"]))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(Block::bordered().border_style(focus_style(!list_focus)).title(format!(" Actions · {} ", proto.name)));
    app.act_sel = app.act_sel.min(proto.actions.len().saturating_sub(1));
    let mut st = TableState::default().with_selected(if proto.actions.is_empty() { None } else { Some(app.act_sel) });
    t.render_stateful_widget(table, bottom, &mut st);
}
