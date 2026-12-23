//! ファームウェア更新 (FW Update タブ) の開始・中止と送受信の仲介。

use super::*;

impl App {
    pub fn fw_running(&self) -> bool {
        self.fw.as_ref().is_some_and(|o| o.phase.running())
    }

    /// 更新中のデータ転送フレーム (ING) か
    pub(super) fn fw_bulk(&self, f: &Frame) -> bool {
        self.fw_running() && crate::fw::mode_of(f) == Some(crate::fw::MODE_ING)
    }

    pub(super) fn fw_feed(&mut self, f: &Frame) {
        let now = self.now();
        let out = self.fw.as_mut().map(|o| o.on_frame(f, now)).unwrap_or_default();
        self.fw_send(out);
    }

    pub(super) fn fw_send(&mut self, frames: Vec<Frame>) {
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
}
