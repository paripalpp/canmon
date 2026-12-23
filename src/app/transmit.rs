//! Transmit タブ: 送信ジョブと、定義から組み立てるビルダー。

use super::*;

impl App {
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

    pub(super) fn user_map(b: &Builder) -> BTreeMap<String, String> {
        b.specs.iter().zip(&b.vals).map(|(s, v)| (s.name.clone(), v.clone())).collect()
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
            if !hex.len().is_multiple_of(2) || hex.len() > 16 || !hex.is_ascii() {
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

    pub(super) fn ingest_tx(&mut self, f: Frame) {
        // 一時停止中でも自分の送信は記録しない (画面を止めるため)
        if !self.paused {
            self.ingest(f);
        }
    }

    pub(super) fn run_cyclic(&mut self, now: f64) {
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
