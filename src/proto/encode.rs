//! 送信フレームの生成 (フォーム項目とエンコード)。

use super::*;

/// 送信フォームの1項目
pub struct FieldSpec {
    pub name: String,
    pub hint: String,
    pub default: String,
}

pub(super) fn put_bits(data: &mut [u8], start: u32, len: u32, be: bool, raw: u64) {
    for k in 0..len {
        if be {
            let bit = (raw >> (len - 1 - k)) & 1;
            let pos = start + k;
            data[(pos / 8) as usize] |= (bit as u8) << (7 - pos % 8);
        } else {
            let bit = (raw >> k) & 1;
            let pos = start + k;
            data[(pos / 8) as usize] |= (bit as u8) << (pos % 8);
        }
    }
}

/// 入力文字列の先頭の数値を取り出す ("12.5 rad" → 12.5, "0x1F" → 31)
fn parse_number(s: &str) -> Result<f64> {
    let t = s.trim();
    let tok = t.split_whitespace().next().unwrap_or("");
    if let Some(h) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        return Ok(u64::from_str_radix(h, 16).with_context(|| format!("16進数が不正: {tok}"))? as f64);
    }
    tok.parse::<f64>().with_context(|| format!("数値で入力してください: {t:?}"))
}

impl Sig {
    fn hint(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.values.is_empty() {
            let v: Vec<String> = self.values.iter().take(6).map(|(k, n)| format!("{n}={k}")).collect();
            parts.push(format!("{}{}", v.join(" "), if self.values.len() > 6 { " …" } else { "" }));
        } else if !self.flags.is_empty() {
            let v: Vec<&str> = self.flags.iter().take(5).map(|(_, n)| n.as_str()).collect();
            parts.push(format!("flags: {}{} (| 区切り)", v.join("|"), if self.flags.len() > 5 { "…" } else { "" }));
        } else {
            match (&self.conv, self.ty) {
                (_, Ty::Bool) => parts.push("true/false".into()),
                (Conv::Range { min, max }, _) => parts.push(format!("[{}..{}]", fmt_num(*min), fmt_num(*max))),
                (_, Ty::F) => {}
                (Conv::Lin { scale, offset }, t) => {
                    let (lo, hi) = if t == Ty::I {
                        (-(1i128 << (self.len - 1)), (1i128 << (self.len - 1)) - 1)
                    } else {
                        (0, mask(self.len) as i128)
                    };
                    let (a, b) = (lo as f64 * scale + offset, hi as f64 * scale + offset);
                    let (a, b) = if a <= b { (a, b) } else { (b, a) };
                    parts.push(format!("[{}..{}]", fmt_num(a), fmt_num(b)));
                }
            }
        }
        if !self.unit.is_empty() {
            parts.push(self.unit.clone());
        }
        parts.push(format!("{}{}bit", if self.from_id { "ID " } else { "" }, self.len));
        parts.join("  ")
    }

    pub(super) fn default_text(&self) -> String {
        if let Some((_, n)) = self.values.iter().next()
            && !self.values.contains_key(&0)
        {
            return n.clone();
        }
        if self.values.contains_key(&0) { self.values[&0].clone() } else if self.ty == Ty::Bool { "false".into() } else { "0".into() }
    }

    /// 入力文字列を生ビット列にする
    fn encode(&self, text: &str) -> Result<u64> {
        let t = text.trim();
        let m = mask(self.len);
        if self.ty == Ty::Bool {
            return match t.to_ascii_lowercase().as_str() {
                "1" | "true" | "on" | "yes" => Ok(1),
                "0" | "false" | "off" | "no" | "" => Ok(0),
                _ => bail!("true/false で入力してください"),
            };
        }
        if !self.flags.is_empty() {
            let mut raw = 0u64;
            for tok in t.split(|c: char| c == '|' || c == ',' || c.is_whitespace()).filter(|x| !x.is_empty()) {
                if tok.eq_ignore_ascii_case("ok") || tok == "0" {
                    continue;
                }
                match self.flags.iter().find(|(_, n)| n.eq_ignore_ascii_case(tok)) {
                    Some((b, _)) => raw |= 1 << b,
                    None => raw |= parse_number(tok).with_context(|| format!("不明なフラグ名: {tok}"))? as u64 & m,
                }
            }
            return Ok(raw);
        }
        if !self.values.is_empty() {
            let name = t.split('(').next().unwrap_or("").trim();
            if let Some((k, _)) = self.values.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)) {
                return Ok(*k as u64 & m);
            }
        }
        if self.hex || self.ty == Ty::U && !self.values.is_empty() {
            // 16進/列挙は素の整数として扱う
            let v = parse_number(t)?;
            if v.fract() != 0.0 {
                bail!("整数で入力してください");
            }
            if v < 0.0 || v as u128 > m as u128 {
                bail!("範囲外です (0..{m})");
            }
            return Ok(v as u64);
        }
        let x = parse_number(t)?;
        if self.ty == Ty::F {
            let v = match &self.conv {
                Conv::Lin { scale, offset } => (x - offset) / scale,
                Conv::Range { .. } => x,
            };
            return Ok(if self.len == 32 { (v as f32).to_bits() as u64 } else { v.to_bits() });
        }
        match &self.conv {
            Conv::Range { min, max } => {
                if !(*min..=*max).contains(&x) {
                    bail!("範囲外です ({}..{})", fmt_num(*min), fmt_num(*max));
                }
                Ok(self.range_raw(*min, *max, x))
            }
            Conv::Lin { scale, offset } => {
                let r = ((x - offset) / scale).round();
                let (lo, hi) = if self.ty == Ty::I {
                    (-((1i128) << (self.len - 1)), (1i128 << (self.len - 1)) - 1)
                } else {
                    (0, m as i128)
                };
                if (r as i128) < lo || (r as i128) > hi {
                    bail!("範囲外です (生値 {} が {lo}..{hi} に入りません)", r as i128);
                }
                Ok((r as i64 as u64) & m)
            }
        }
    }
}

impl Proto {
    /// アクションの実行時入力項目 (address と set を除いたもの)
    pub fn action_form(&self, ai: usize) -> Vec<FieldSpec> {
        let a = &self.actions[ai];
        if a.rtr {
            return vec![]; // RTR はIDだけで決まる (データ部の項目は無い)
        }
        self.form(a.msg)
            .into_iter()
            .filter(|f| Some(&f.name) != a.address.as_ref() && !a.set.iter().any(|(k, _)| k == &f.name))
            .filter(|f| a.params.as_ref().is_none_or(|p| p.contains(&f.name)))
            .collect()
    }

    /// デバイス `addr` 向けにアクションのフレームを作る。`user` は実行時入力 (項目名 → 値)。
    pub fn encode_action(&self, ai: usize, addr: i64, user: &BTreeMap<String, String>) -> Result<Frame> {
        let a = &self.actions[ai];
        let specs = self.form(a.msg);
        let mut vals: Vec<String> = specs.iter().map(|s| s.default.clone()).collect();
        for (i, s) in specs.iter().enumerate() {
            if Some(&s.name) == a.address.as_ref() {
                vals[i] = addr.to_string();
            } else if let Some((_, v)) = a.set.iter().find(|(k, _)| k == &s.name) {
                vals[i] = v.clone();
            } else if a.params.as_ref().is_none_or(|p| p.contains(&s.name))
                && let Some(u) = user.get(&s.name)
            {
                vals[i] = u.clone();
            }
        }
        self.encode_ex(a.msg, &vals, a.dlc, a.rtr)
    }

    pub fn message_list(&self) -> Vec<(&str, &str)> {
        self.msgs.iter().map(|m| (m.name.as_str(), m.description.as_str())).collect()
    }

    /// `when` で単一値に固定されていない (= 入力が必要な) IDフィールド
    pub(super) fn editable_ids(&self, m: &Msg) -> Vec<usize> {
        (0..self.id_fields.len())
            .filter(|i| !m.when.iter().any(|(w, rs)| w == i && rs.len() == 1 && rs[0].0 == rs[0].1))
            .collect()
    }

    /// 送信フォームの項目 (IDフィールド → シグナルの順)
    pub fn form(&self, mi: usize) -> Vec<FieldSpec> {
        let m = &self.msgs[mi];
        let mut v = Vec::new();
        for i in self.editable_ids(m) {
            let (name, lo, w) = &self.id_fields[i];
            let rs = m.when.iter().find(|(wi, _)| *wi == i).map(|(_, r)| r.clone());
            let (hint, default) = match &rs {
                Some(r) => {
                    let t: Vec<String> = r.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect();
                    (format!("許容: {}  ID bit{}:{}", t.join(","), lo + w - 1, lo), r[0].0.to_string())
                }
                None => (format!("ID bit{}:{}", lo + w - 1, lo), "0".into()),
            };
            v.push(FieldSpec { name: name.clone(), hint, default });
        }
        for s in &m.sigs {
            v.push(FieldSpec { name: s.name.clone(), hint: s.hint(), default: s.default_text() });
        }
        v
    }

    /// フォームの値からフレームを作る。`vals` は `form()` と同じ順。
    pub fn encode(&self, mi: usize, vals: &[String]) -> Result<Frame> {
        self.encode_ex(mi, vals, None, false)
    }

    /// `dlc_override`: DLC固定 (収まらないシグナルは省略)。`rtr`: リモートフレーム (IDのみ使う)
    fn encode_ex(&self, mi: usize, vals: &[String], dlc_override: Option<usize>, rtr: bool) -> Result<Frame> {
        let m = &self.msgs[mi];
        let mut id: u64 = 0;
        let set = |id: &mut u64, i: usize, v: u64| {
            let (_, lo, w) = &self.id_fields[i];
            *id = (*id & !(mask(*w) << lo)) | ((v & mask(*w)) << lo);
        };
        for (i, rs) in &m.when {
            if rs.len() == 1 && rs[0].0 == rs[0].1 {
                set(&mut id, *i, rs[0].0 as u64);
            }
        }
        let eds = self.editable_ids(m);
        let mut k = 0;
        for &i in &eds {
            let (name, _, w) = &self.id_fields[i];
            let v = parse_number(vals.get(k).map(String::as_str).unwrap_or("0")).with_context(|| name.clone())?;
            if v < 0.0 || v as u64 > mask(*w) {
                bail!("{name}: 範囲外です (0..{})", mask(*w));
            }
            if let Some((_, rs)) = m.when.iter().find(|(wi, _)| *wi == i)
                && !rs.iter().any(|(a, b)| (*a as f64..=*b as f64).contains(&v))
            {
                bail!("{name}: この定義では {v} は許容範囲外です");
            }
            set(&mut id, i, v as u64);
            k += 1;
        }
        let need = m.sigs.iter().filter(|s| !s.from_id).map(|s| (s.start + s.len).div_ceil(8) as usize).max().unwrap_or(0).max(m.data_pat.len());
        let dlc = match dlc_override {
            Some(d) => d,
            None => m.dlc.or(self.default_dlc).unwrap_or(need).max(need),
        };
        if dlc > 8 {
            bail!("DLC {dlc} は8を超えます");
        }
        let mut data = vec![0u8; dlc];
        for (i, b) in m.data_pat.iter().enumerate() {
            if let Some(b) = b {
                data[i] = *b;
            }
        }
        for s in &m.sigs {
            let text = vals.get(k).map(String::as_str).unwrap_or("");
            k += 1;
            if !s.from_id && (rtr || (dlc_override.is_some() && (s.start + s.len) as usize > dlc * 8)) {
                continue;
            }
            let raw = s.encode(text).with_context(|| s.name.clone())?;
            if s.from_id {
                id = (id & !(mask(s.len) << s.start)) | ((raw & mask(s.len)) << s.start);
            } else {
                if (s.start + s.len) as usize > dlc * 8 {
                    bail!("{}: データ長 {dlc} に収まりません", s.name);
                }
                put_bits(&mut data, s.start, s.len, s.be, raw);
            }
        }
        let ext = self.ext.unwrap_or(id > 0x7FF);
        if (!ext && id > 0x7FF) || id > 0x1FFF_FFFF {
            bail!("IDが範囲外です: 0x{id:X}");
        }
        if rtr {
            let mut f = Frame::new(id as u32, ext, vec![]);
            f.rtr = true;
            return Ok(f);
        }
        Ok(Frame::new(id as u32, ext, data))
    }
}

// ---------------------------------------------------------------- 読み込み
