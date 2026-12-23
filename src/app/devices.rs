//! Devices タブ: デバイスの検出・管理とアクションの実行。

use super::*;

impl App {
    // ---------------------------------------------------------------- Devices

    /// 登録済みデバイスが使う全プロトコルと、選択中のプロトコル (自動検出用) でデコードを試す
    pub(super) fn track_device(&mut self, f: &Frame) {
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
    pub(super) fn family(&self, pi: usize) -> &str {
        self.protos[pi].name.split(':').next().unwrap_or("")
    }

    /// 同じファミリー (機種違いを含む) で同じアドレスのデバイスが、`except` 以外にあるか。
    /// 機種違いは同じバス上の同じアドレスに共存できない (同一の物理デバイス) ので、重複扱いにする。
    pub(super) fn family_dev(&self, pi: usize, addr: i64, except: Option<(usize, i64)>) -> Option<(usize, i64)> {
        let fam = self.family(pi);
        self.devices.keys().copied().find(|k| k.1 == addr && Some(*k) != except && self.family(k.0) == fam)
    }

    /// 戻り値: デバイスのプロトコルを切り替えた (このフレームの処理はここで終わり)
    pub(super) fn track_with(&mut self, pi: usize, f: &Frame) -> bool {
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
    pub(super) fn retarget_device(&mut self, key: (usize, i64), pi: usize, reset: bool) {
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
    pub(super) fn auto_model(&mut self, pi: usize, addr: i64, d: &crate::proto::Decoded) -> bool {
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

    pub(super) fn action_tag(&self, pi: usize, addr: i64, name: &str) -> String {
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
        if let Some(warn) = act.confirm.clone()
            && self.act_confirm != Some((pi, addr, ai)) {
                self.status = format!("⚠ {}: {warn}  → 実行するならもう一度 Enter (他のキーで取消)", act.name);
                self.act_confirm = Some((pi, addr, ai));
                return;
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
}
