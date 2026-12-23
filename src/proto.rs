//! 独自のプロトコル定義 (TOML) によるフレームデコーダ。
//!
//! DBCと違い、ID内のビットフィールド (通信タイプ・ノードIDなど) も扱える。
//! 書式は `defs/README.md` を参照。

use crate::can::Frame;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;

mod compile;
mod encode;
mod load;
mod schema;
#[cfg(test)]
mod tests;

pub use compile::parse;
pub use encode::FieldSpec;
pub use load::load_all;

#[derive(Clone, Copy, PartialEq)]
enum Ty {
    U,
    I,
    F,
    Bool,
}

enum Conv {
    Lin { scale: f64, offset: f64 },
    Range { min: f64, max: f64 },
}

struct Sig {
    name: String,
    from_id: bool,
    be: bool,
    start: u32,
    len: u32,
    ty: Ty,
    conv: Conv,
    unit: String,
    values: BTreeMap<i64, String>,
    flags: Vec<(u32, String)>,
    hex: bool,
}

#[derive(Clone, Copy)]
enum DevRef {
    Id(usize),
    Sig(usize),
}

struct Msg {
    name: String,
    device: Option<DevRef>,
    dev_name: Option<String>,
    status: bool,
    description: String,
    when: Vec<(usize, Vec<(i64, i64)>)>, // (id_fields の添字, 許容する値の範囲の集合)
    data_pat: Vec<Option<u8>>,
    dlc: Option<usize>,
    sigs: Vec<Sig>,
}

pub struct Action {
    pub name: String,
    /// "ping" | "poll" | "command"
    pub kind: String,
    pub description: String,
    pub period_ms: Option<u64>,
    /// 実行前に確認が必要な操作の警告文
    pub confirm: Option<String>,
    msg: usize,
    address: Option<String>,
    set: Vec<(String, String)>,
    params: Option<Vec<String>>,
    rtr: bool,
    dlc: Option<usize>,
}

pub struct Proto {
    /// 表示名。モデル付きは "robstride:rs03"
    pub name: String,
    pub description: String,
    pub actions: Vec<Action>,
    ext: Option<bool>,
    default_dlc: Option<usize>,
    id_fields: Vec<(String, u32, u32)>, // (名前, 下位ビット, 幅)
    msgs: Vec<Msg>,
}

pub struct Decoded {
    pub name: String,
    pub description: String,
    /// `when` に使われていないIDフィールド (ノードIDなど)
    pub ids: Vec<(String, String)>,
    pub fields: Vec<(String, String)>,
    /// デバイスアドレス (定義の device / address から)
    pub addr: Option<i64>,
    /// デバイスからの状態報告か
    pub status: bool,
}

impl Decoded {
    pub fn summary(&self) -> String {
        let mut s = self.name.clone();
        if !self.ids.is_empty() {
            s += " [";
            s += &self.ids.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
            s += "]";
        }
        for (k, v) in &self.fields {
            s += &format!("  {k}={v}");
        }
        s
    }
}

// ---------------------------------------------------------------- ビット操作

fn mask(len: u32) -> u64 {
    if len >= 64 { u64::MAX } else { (1u64 << len) - 1 }
}

/// データ部から `len` ビットを取り出す
fn get_bits(data: &[u8], start: u32, len: u32, be: bool) -> Option<u64> {
    if len == 0 || len > 64 || (start + len) as usize > data.len() * 8 {
        return None;
    }
    let mut v = 0u64;
    if be {
        for i in start..start + len {
            let bit = (data[(i / 8) as usize] >> (7 - i % 8)) & 1;
            v = (v << 1) | bit as u64;
        }
    } else {
        for k in 0..len {
            let i = start + k;
            let bit = (data[(i / 8) as usize] >> (i % 8)) & 1;
            v |= (bit as u64) << k;
        }
    }
    Some(v)
}

fn sign_extend(v: u64, len: u32) -> i64 {
    if len >= 64 {
        v as i64
    } else if v >> (len - 1) & 1 == 1 {
        (v | !mask(len)) as i64
    } else {
        v as i64
    }
}

// ---------------------------------------------------------------- デコード

/// 編集フォーム用: 再エンコードで同じ値に戻る精度で表示する
fn fmt_exact(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let s = format!("{v:.9}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    match s.parse::<f64>() {
        Ok(back) if (back - v).abs() <= v.abs() * 1e-7 => s,
        _ => format!("{v:e}"),
    }
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e12 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl Proto {
    fn id_value(&self, id: u32, idx: usize) -> i64 {
        let (_, lo, w) = &self.id_fields[idx];
        ((id as u64 >> lo) & mask(*w)) as i64
    }

    fn match_msg(&self, f: &Frame) -> Option<&Msg> {
        self.match_idx(f).map(|i| &self.msgs[i])
    }

    fn match_idx(&self, f: &Frame) -> Option<usize> {
        if f.rtr || f.err || self.ext.is_some_and(|e| e != f.ext) {
            return None;
        }
        self.msgs.iter().position(|m| {
            m.dlc.is_none_or(|d| d == f.dlc)
                && m.when.iter().all(|(i, rs)| {
                    let v = self.id_value(f.id, *i);
                    rs.iter().any(|(a, b)| (*a..=*b).contains(&v))
                })
                && f.data.len() >= m.data_pat.len()
                && m.data_pat.iter().zip(&f.data).all(|(p, b)| p.is_none_or(|p| p == *b))
        })
    }

    pub fn decode(&self, f: &Frame) -> Option<Decoded> {
        let m = self.match_msg(f)?;
        let ids = self
            .id_fields
            .iter()
            .enumerate()
            .filter(|(i, _)| !m.when.iter().any(|(w, _)| w == i))
            .map(|(i, (n, ..))| (n.clone(), self.id_value(f.id, i).to_string()))
            .collect();
        let fields = m.sigs.iter().map(|s| (s.name.clone(), s.render(f))).collect();
        let addr = m.device.and_then(|d| match d {
            DevRef::Id(i) => Some(self.id_value(f.id, i)),
            DevRef::Sig(i) => m.sigs[i].raw(f).map(|r| r as i64),
        });
        Some(Decoded { name: m.name.clone(), description: m.description.clone(), ids, fields, addr, status: m.status })
    }

    /// 既存フレームから、送信フォーム (`form()`) と同じ並びの値を復元する (編集用)
    pub fn decode_form(&self, f: &Frame) -> Option<(usize, Vec<String>)> {
        let mi = self.match_idx(f)?;
        let m = &self.msgs[mi];
        let mut vals: Vec<String> = self.editable_ids(m).into_iter().map(|i| self.id_value(f.id, i).to_string()).collect();
        for s in &m.sigs {
            let v = s.render_opt(f, true);
            vals.push(if v == "-" { s.default_text() } else { v });
        }
        Some((mi, vals))
    }
}

impl Sig {
    fn raw(&self, f: &Frame) -> Option<u64> {
        if self.from_id {
            Some((f.id as u64 >> self.start) & mask(self.len))
        } else {
            get_bits(&f.data, self.start, self.len, self.be)
        }
    }

    fn render(&self, f: &Frame) -> String {
        self.render_opt(f, false)
    }

    /// exact=true: 編集フォーム用 (単位なし・高精度・そのまま再入力できる表記)
    fn render_opt(&self, f: &Frame, exact: bool) -> String {
        let Some(raw) = self.raw(f) else { return "-".into() };
        if self.ty == Ty::Bool {
            return (raw != 0).to_string();
        }
        if self.ty == Ty::F {
            let v = if self.len == 32 { f32::from_bits(raw as u32) as f64 } else { f64::from_bits(raw) };
            let v = self.lin(v);
            return if exact { fmt_exact(v) } else { self.with_unit(fmt_num(v)) };
        }
        let int = if self.ty == Ty::I { sign_extend(raw, self.len) } else { raw as i64 };
        if !self.flags.is_empty() {
            let names: Vec<&str> = self.flags.iter().filter(|(b, _)| raw >> b & 1 == 1).map(|(_, n)| n.as_str()).collect();
            let known: u64 = self.flags.iter().fold(0, |a, (b, _)| a | 1 << b);
            let mut parts: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            if raw & !known != 0 {
                parts.push(if exact { format!("0x{:X}", raw & !known) } else { format!("0x{:X}?", raw & !known) });
            }
            return if parts.is_empty() { "OK".into() } else { parts.join("|") };
        }
        if let Some(n) = self.values.get(&int) {
            return if exact { n.clone() } else { format!("{n}({int})") };
        }
        if self.hex {
            return format!("0x{raw:0w$X}", w = self.len.div_ceil(4) as usize);
        }
        let phys = match &self.conv {
            Conv::Range { min, max } => self.range_phys(*min, *max, raw),
            Conv::Lin { scale, offset } => int as f64 * scale + offset,
        };
        if !self.values.is_empty() {
            return if exact { int.to_string() } else { format!("?({int})") };
        }
        if exact && let Conv::Range { min, max } = &self.conv {
            return self.shortest_range_text(*min, *max, raw, phys);
        }
        if exact { fmt_exact(phys) } else { self.with_unit(fmt_num(phys)) }
    }

    /// 範囲型で 0 を含む場合の「0 に当たる生値」。対称な範囲なら 0x8000 (16bit) / 0x800 (12bit)。
    fn zero_raw(&self, min: f64, max: f64) -> Option<u64> {
        let m = mask(self.len);
        (min < 0.0 && max > 0.0).then(|| ((-min) / (max - min) * m as f64).round() as u64)
    }

    /// 範囲型の 生値 → 物理値。0 を含む範囲では、0 の生値 (中央) をちょうど 0 にして、
    /// そこから上下それぞれの端 (max / min) へ直線で割り当てる。
    /// (メーカーの式 min + raw/mask*(max-min) とは、中央付近で最大 半LSB だけ違うが、端は一致する)
    fn range_phys(&self, min: f64, max: f64, raw: u64) -> f64 {
        let m = mask(self.len);
        match self.zero_raw(min, max) {
            Some(z) if raw >= z => (raw - z) as f64 / (m - z) as f64 * max,
            Some(z) => (z - raw) as f64 / z as f64 * min,
            None => min + (raw as f64) / (m as f64) * (max - min),
        }
    }

    /// 範囲型の物理値 → 生値 (range_phys の逆)
    fn range_raw(&self, min: f64, max: f64, x: f64) -> u64 {
        let m = mask(self.len);
        let raw = match self.zero_raw(min, max) {
            Some(z) if x >= 0.0 => z as f64 + x / max * (m - z) as f64,
            Some(z) => z as f64 - x / min * z as f64,
            None => (x - min) / (max - min) * m as f64,
        };
        raw.round() as u64 & m
    }

    /// 同じ生値に戻る、いちばん短い小数表記 (編集フォームで 1.2345678901234e-4 のような表記にしない)
    fn shortest_range_text(&self, min: f64, max: f64, raw: u64, phys: f64) -> String {
        for d in 0..=12usize {
            let s = format!("{phys:.d$}");
            if let Ok(x) = s.parse::<f64>()
                && x >= min
                && x <= max
                && self.range_raw(min, max, x) == raw
            {
                let t = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
                return if t == "-0" { "0".into() } else { t };
            }
        }
        fmt_exact(phys)
    }

    fn lin(&self, v: f64) -> f64 {
        match &self.conv {
            Conv::Lin { scale, offset } => v * scale + offset,
            Conv::Range { .. } => v,
        }
    }

    fn with_unit(&self, s: String) -> String {
        if self.unit.is_empty() { s } else { format!("{s} {}", self.unit) }
    }
}
