//! 描画

use crate::app::{App, InputKind, Mode, Tab};
use crate::can::Frame;
use ratatui::{
    Frame as Term,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Cell, Paragraph, Row, Table, TableState, Tabs},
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
        Layout::vertical([Constraint::Length(3), Constraint::Min(3), Constraint::Length(2)]).areas(t.area());

    draw_head(t, app, head);
    match app.tab {
        Tab::Trace => draw_trace(t, app, body),
        Tab::Messages => draw_msgs(t, app, body),
        Tab::Transmit => draw_tx(t, app, body),
    }
    draw_foot(t, app, foot);
}

fn draw_head(t: &mut Term, app: &App, area: Rect) {
    let [tabs, info] = Layout::horizontal([Constraint::Length(36), Constraint::Min(10)]).areas(area);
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
                    spans.push(Span::styled(format!("{k}="), Style::new().fg(Color::DarkGray)));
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
                ("○ off", Style::new().fg(Color::DarkGray))
            };
            Row::new(vec![
                Cell::from(j.text.clone()),
                Cell::from(per),
                Cell::from(state).style(style),
                Cell::from(j.sent.to_string()),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [Constraint::Min(30), Constraint::Length(10), Constraint::Length(8), Constraint::Length(8)],
    )
    .header(header(&["Frame (ID#DATA[@ms])", "Period", "State", "Sent"]))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(Block::bordered().title(" Transmit  (a:追加  Enter:1回送信  Space:周期ON/OFF  d:削除) "));
    let mut st = TableState::default().with_selected(if app.tx_jobs.is_empty() { None } else { Some(app.tx_sel) });
    t.render_stateful_widget(table, area, &mut st);
}

fn draw_foot(t: &mut Term, app: &App, area: Rect) {
    let [l1, l2] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
    match &app.mode {
        Mode::Input(kind, buf) => {
            let label = match kind {
                InputKind::Filter => "filter (例: 100-1FF,!123 / 空で解除) > ",
                InputKind::TxAdd => "tx (例: 123#DEADBEEF@100) > ",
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
            t.render_widget(Paragraph::new("Enter:確定  Esc:キャンセル").dark_gray(), l2);
        }
        Mode::Normal => {
            t.render_widget(Paragraph::new(app.status.clone()).fg(Color::Yellow), l1);
            t.render_widget(
                Paragraph::new(
                    "Tab/1-3:画面  p:停止  c:クリア  /:フィルタ  s:ログ保存  b:ビットレート  w:プリセット保存  x:送信  ↑↓:移動  q:終了",
                )
                .dark_gray(),
                l2,
            );
        }
    }
}
