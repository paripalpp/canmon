//! 独自のプロトコル定義 (TOML) によるフレームデコーダ。
//!
//! DBCと違い、ID内のビットフィールド (通信タイプ・ノードIDなど) も扱える。
//! 書式は `defs/README.md` を参照。

use crate::can::Frame;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- 定義ファイルの形

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    protocol: RawMeta,
    /// モデル別の変数上書き: [model.rs03] vel_max = 20.0
    #[serde(default)]
    model: BTreeMap<String, BTreeMap<String, f64>>,
    #[serde(default)]
    message: Vec<RawMsg>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMeta {
    name: String,
    #[serde(default)]
    description: String,
    /// true: 拡張IDのみ / false: 標準IDのみ / 省略: 両方
    extended: Option<bool>,
    /// 名前 = "上位ビット:下位ビット"
    #[serde(default)]
    id_fields: BTreeMap<String, String>,
    #[serde(default)]
    vars: BTreeMap<String, f64>,
    /// モデルを指定しなかったときに使うモデル
    default_model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMsg {
    name: String,
    #[serde(default)]
    description: String,
    /// IDフィールド == 値 (すべて満たすとき一致)。値は整数、または "1,2,0x10-0x1F" のような列挙/範囲の文字列
    #[serde(default)]
    when: BTreeMap<String, When>,
    /// データ部のパターン。16進バイト列で "??" はワイルドカード (例: "FF FF FF FF FF FF FF FC")
    match_data: Option<String>,
    dlc: Option<usize>,
    #[serde(default)]
    signal: Vec<RawSig>,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum When {
    I(i64),
    S(String),
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum Num {
    F(f64),
    S(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSig {
    name: String,
    /// "data" (既定) または "id"
    from: Option<String>,
    start: u32,
    len: u32,
    /// "le" (既定): startは最下位ビットの位置 (bit0=byte0のLSB)。
    /// "be": startはバイト列をMSBファースト(bit0=byte0のMSB)で数えた先頭位置。
    order: Option<String>,
    /// "u" (既定) / "i" / "f" / "bool"
    #[serde(rename = "type")]
    ty: Option<String>,
    scale: Option<f64>,
    offset: Option<f64>,
    /// 符号なし生値を [min, max] に線形マップ (数値、または変数名。"-vmax" も可)
    range: Option<[Num; 2]>,
    #[serde(default)]
    unit: String,
    /// 値→名前 (列挙)
    #[serde(default)]
    values: BTreeMap<String, String>,
    /// ビット位置→名前 (ビットフラグ)
    #[serde(default)]
    flags: BTreeMap<String, String>,
    /// "hex" で16進表示
    format: Option<String>,
}

// ---------------------------------------------------------------- コンパイル済み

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

struct Msg {
    name: String,
    description: String,
    when: Vec<(usize, Vec<(i64, i64)>)>, // (id_fields の添字, 許容する値の範囲の集合)
    data_pat: Vec<Option<u8>>,
    dlc: Option<usize>,
    sigs: Vec<Sig>,
}

pub struct Proto {
    /// 表示名。モデル付きは "robstride:rs03"
    pub name: String,
    pub description: String,
    ext: Option<bool>,
    id_fields: Vec<(String, u32, u32)>, // (名前, 下位ビット, 幅)
    msgs: Vec<Msg>,
}

pub struct Decoded {
    pub name: String,
    pub description: String,
    /// `when` に使われていないIDフィールド (ノードIDなど)
    pub ids: Vec<(String, String)>,
    pub fields: Vec<(String, String)>,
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

fn parse_int(s: &str) -> Result<i64> {
    let s = s.trim();
    Ok(match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => i64::from_str_radix(h, 16)?,
        None => s.parse()?,
    })
}

fn parse_when(w: &When) -> Result<Vec<(i64, i64)>> {
    match w {
        When::I(v) => Ok(vec![(*v, *v)]),
        When::S(s) => s
            .split(',')
            .map(|item| match item.split_once('-') {
                Some((a, b)) => Ok((parse_int(a)?, parse_int(b)?)),
                None => parse_int(item).map(|v| (v, v)),
            })
            .collect(),
    }
}

fn parse_range(s: &str) -> Result<(u32, u32)> {
    let (hi, lo) = s.split_once(':').with_context(|| format!("ビット範囲は \"hi:lo\" で書いてください: {s}"))?;
    let (hi, lo): (u32, u32) = (hi.trim().parse()?, lo.trim().parse()?);
    if hi < lo || hi > 28 {
        bail!("IDのビット範囲が不正です: {s}");
    }
    Ok((lo, hi - lo + 1))
}

// ---------------------------------------------------------------- コンパイル

fn resolve(n: &Num, vars: &BTreeMap<String, f64>) -> Result<f64> {
    match n {
        Num::F(f) => Ok(*f),
        Num::S(s) => {
            let (neg, name) = match s.strip_prefix('-') {
                Some(r) => (true, r),
                None => (false, s.as_str()),
            };
            let v = *vars.get(name).with_context(|| format!("未定義の変数: {name}"))?;
            Ok(if neg { -v } else { v })
        }
    }
}

fn compile(file: &RawFile, model: Option<&str>) -> Result<Proto> {
    let mut vars = file.protocol.vars.clone();
    if let Some(m) = model {
        for (k, v) in &file.model[m] {
            vars.insert(k.clone(), *v);
        }
    }
    let mut id_fields = Vec::new();
    for (name, r) in &file.protocol.id_fields {
        let (lo, w) = parse_range(r).with_context(|| format!("id_fields.{name}"))?;
        id_fields.push((name.clone(), lo, w));
    }
    let mut msgs = Vec::new();
    for m in &file.message {
        let ctx = || format!("メッセージ {}", m.name);
        let mut when = Vec::new();
        for (k, v) in &m.when {
            let idx = id_fields.iter().position(|f| &f.0 == k).with_context(|| format!("{}: when に未定義のIDフィールド {k}", m.name))?;
            when.push((idx, parse_when(v).with_context(|| format!("{}: when.{k}", m.name))?));
        }
        let data_pat = match &m.match_data {
            None => vec![],
            Some(t) => t
                .split_whitespace()
                .map(|b| if b == "??" { Ok(None) } else { u8::from_str_radix(b, 16).map(Some) })
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("{}: match_data は16進バイトか ?? で書いてください", m.name))?,
        };
        let mut sigs = Vec::new();
        for s in &m.signal {
            let sctx = || format!("{} / シグナル {}", m.name, s.name);
            let ty = match s.ty.as_deref().unwrap_or("u") {
                "u" => Ty::U,
                "i" => Ty::I,
                "f" => Ty::F,
                "bool" => Ty::Bool,
                t => bail!("{}: 不明な type {t}", sctx()),
            };
            if ty == Ty::F && s.len != 32 && s.len != 64 {
                bail!("{}: float は len=32 か 64", sctx());
            }
            if s.len == 0 || s.len > 64 {
                bail!("{}: len は 1..64", sctx());
            }
            let conv = match &s.range {
                Some([a, b]) => Conv::Range { min: resolve(a, &vars).with_context(sctx)?, max: resolve(b, &vars).with_context(sctx)? },
                None => Conv::Lin { scale: s.scale.unwrap_or(1.0), offset: s.offset.unwrap_or(0.0) },
            };
            let mut values = BTreeMap::new();
            for (k, v) in &s.values {
                let key = match k.strip_prefix("0x") {
                    Some(h) => i64::from_str_radix(h, 16),
                    None => k.parse(),
                }
                .with_context(|| format!("{}: values のキーが数値ではありません: {k}", sctx()))?;
                values.insert(key, v.clone());
            }
            let mut flags = Vec::new();
            for (k, v) in &s.flags {
                flags.push((k.parse::<u32>().with_context(|| format!("{}: flags のキーはビット番号", sctx()))?, v.clone()));
            }
            flags.sort_by_key(|f| f.0);
            let order = s.order.as_deref().unwrap_or("le");
            if order != "le" && order != "be" {
                bail!("{}: order は le か be", sctx());
            }
            let from_id = match s.from.as_deref().unwrap_or("data") {
                "data" => false,
                "id" => true,
                x => bail!("{}: from は data か id: {x}", sctx()),
            };
            sigs.push(Sig {
                name: s.name.clone(),
                from_id,
                be: order == "be",
                start: s.start,
                len: s.len,
                ty,
                conv,
                unit: s.unit.clone(),
                values,
                flags,
                hex: s.format.as_deref() == Some("hex"),
            });
        }
        let _ = ctx;
        msgs.push(Msg { name: m.name.clone(), description: m.description.clone(), when, data_pat, dlc: m.dlc, sigs });
    }
    let name = match model {
        Some(m) => format!("{}:{m}", file.protocol.name),
        None => file.protocol.name.clone(),
    };
    Ok(Proto { name, description: file.protocol.description.clone(), ext: file.protocol.extended, id_fields, msgs })
}

/// 定義テキストから、モデルごとに展開した Proto 群を作る。
/// モデルがあれば default_model (無ければ先頭) を先頭に並べる。
pub fn parse(text: &str) -> Result<Vec<Proto>> {
    let file: RawFile = toml::from_str(text)?;
    if file.model.is_empty() {
        return Ok(vec![compile(&file, None)?]);
    }
    let mut names: Vec<&String> = file.model.keys().collect();
    if let Some(d) = &file.protocol.default_model {
        if !file.model.contains_key(d) {
            bail!("default_model {d:?} が [model.*] にありません");
        }
        names.sort_by_key(|n| *n != d);
    }
    names.into_iter().map(|m| compile(&file, Some(m))).collect()
}

// ---------------------------------------------------------------- デコード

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
        if f.rtr || f.err || self.ext.is_some_and(|e| e != f.ext) {
            return None;
        }
        self.msgs.iter().find(|m| {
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
        Some(Decoded { name: m.name.clone(), description: m.description.clone(), ids, fields })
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
        let Some(raw) = self.raw(f) else { return "-".into() };
        if self.ty == Ty::Bool {
            return (raw != 0).to_string();
        }
        if self.ty == Ty::F {
            let v = if self.len == 32 { f32::from_bits(raw as u32) as f64 } else { f64::from_bits(raw) };
            return self.with_unit(fmt_num(self.lin(v)));
        }
        let int = if self.ty == Ty::I { sign_extend(raw, self.len) } else { raw as i64 };
        if !self.flags.is_empty() {
            let names: Vec<&str> = self.flags.iter().filter(|(b, _)| raw >> b & 1 == 1).map(|(_, n)| n.as_str()).collect();
            let known: u64 = self.flags.iter().fold(0, |a, (b, _)| a | 1 << b);
            let mut parts: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            if raw & !known != 0 {
                parts.push(format!("0x{:X}?", raw & !known));
            }
            return if parts.is_empty() { "OK".into() } else { parts.join("|") };
        }
        if let Some(n) = self.values.get(&int) {
            return format!("{n}({int})");
        }
        if self.hex {
            return format!("0x{raw:0w$X}", w = self.len.div_ceil(4) as usize);
        }
        let phys = match &self.conv {
            Conv::Range { min, max } => min + (raw as f64) / (mask(self.len) as f64) * (max - min),
            Conv::Lin { scale, offset } => int as f64 * scale + offset,
        };
        if !self.values.is_empty() {
            return format!("?({int})");
        }
        self.with_unit(fmt_num(phys))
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

// ---------------------------------------------------------------- 読み込み

const BUILTIN: &[(&str, &str)] = &[
    ("robstride", include_str!("../defs/robstride.toml")),
    ("damiao", include_str!("../defs/damiao.toml")),
    ("odrive", include_str!("../defs/odrive.toml")),
    ("odrive-0.5", include_str!("../defs/odrive_0_5.toml")),
    ("vesc", include_str!("../defs/vesc.toml")),
];

pub fn user_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(base.join("canmon").join("defs"))
}

fn load_file(p: &Path) -> Result<Vec<Proto>> {
    let text = std::fs::read_to_string(p).with_context(|| format!("{} を読めません", p.display()))?;
    parse(&text).with_context(|| format!("{} の定義エラー", p.display()))
}

/// 組み込み + ユーザー定義 (~/.config/canmon/defs/*.toml) + 追加ファイルを読む。
/// 壊れた定義は警告として返し、他は使えるようにする。同名はユーザー定義が優先。
pub fn load_all(extra: &[PathBuf]) -> (Vec<Proto>, Vec<String>) {
    let mut all: Vec<Proto> = Vec::new();
    let mut warn = Vec::new();
    let add = |ps: Vec<Proto>, all: &mut Vec<Proto>| {
        for p in ps {
            all.retain(|q| q.name != p.name);
            all.push(p);
        }
    };
    for (n, text) in BUILTIN {
        match parse(text) {
            Ok(ps) => add(ps, &mut all),
            Err(e) => warn.push(format!("組み込み定義 {n}: {e:#}")),
        }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(d) = user_dir()
        && let Ok(rd) = std::fs::read_dir(d)
    {
        let mut v: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")).collect();
        v.sort();
        files.extend(v);
    }
    files.extend(extra.iter().cloned());
    for p in files {
        match load_file(&p) {
            Ok(ps) => add(ps, &mut all),
            Err(e) => warn.push(format!("{e:#}")),
        }
    }
    (all, warn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_le_be() {
        let d = [0x12, 0x34, 0x56, 0x78];
        assert_eq!(get_bits(&d, 0, 16, false), Some(0x3412));
        assert_eq!(get_bits(&d, 0, 16, true), Some(0x1234));
        assert_eq!(get_bits(&d, 4, 8, false), Some(0x41)); // 0x3412 >> 4 & 0xFF
        assert_eq!(get_bits(&d, 12, 12, true), Some(0x456)); // damiao型の跨ぎ
        assert_eq!(get_bits(&d, 24, 16, true), None);
    }

    #[test]
    fn sign() {
        assert_eq!(sign_extend(0xFFFF, 16), -1);
        assert_eq!(sign_extend(0x7FFF, 16), 32767);
        assert_eq!(sign_extend(0x80, 8), -128);
    }

    #[test]
    fn id_fields_and_range() {
        let t = r#"
[protocol]
name = "t"
extended = true
[protocol.id_fields]
type = "28:24"
node = "7:0"
[[message]]
name = "M"
when = { type = 2 }
[[message.signal]]
name = "x"
start = 0
len = 16
order = "be"
range = [-12.5, 12.5]
unit = "rad"
[[message.signal]]
name = "idpart"
from = "id"
start = 8
len = 16
"#;
        let p = &parse(t).unwrap()[0];
        let mut f = Frame::new((2 << 24) | (0xABCD << 8) | 0x7F, true, vec![0x80, 0x00]);
        f.dlc = 2;
        let d = p.decode(&f).unwrap();
        assert_eq!(d.ids, vec![("node".to_string(), "127".to_string())]);
        assert_eq!(d.fields[0].1, "0.0002 rad"); // 0x8000/0xFFFF*25-12.5
        assert_eq!(d.fields[1].1, "43981"); // 0xABCD
        f.id = (3 << 24) | 0x7F;
        assert!(p.decode(&f).is_none());
    }

    #[test]
    fn when_ranges_and_data_pattern() {
        let t = r#"
[protocol]
name = "t"
[protocol.id_fields]
id = "10:0"
[[message]]
name = "Enable"
when = { id = "1-15" }
match_data = "FF FF ?? FC"
[[message]]
name = "Other"
when = { id = "1,0x20-0x2F" }
"#;
        let p = &parse(t).unwrap()[0];
        let f = |id, d: &[u8]| Frame::new(id, false, d.to_vec());
        assert_eq!(p.decode(&f(3, &[0xFF, 0xFF, 0x12, 0xFC])).unwrap().name, "Enable");
        assert_eq!(p.decode(&f(1, &[0xFF, 0xFF, 0x12, 0xFD])).unwrap().name, "Other");
        assert_eq!(p.decode(&f(0x25, &[])).unwrap().name, "Other");
        assert!(p.decode(&f(0x30, &[])).is_none());
    }

    fn builtin(name: &str) -> Proto {
        let mut all = vec![];
        for (_, t) in BUILTIN {
            all.extend(parse(t).unwrap());
        }
        all.into_iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no {name}"))
    }

    fn fr(id: u32, ext: bool, d: &[u8]) -> Frame {
        Frame::new(id, ext, d.to_vec())
    }

    #[test]
    fn all_builtin_definitions_parse() {
        for (n, t) in BUILTIN {
            let ps = parse(t).unwrap_or_else(|e| panic!("{n}: {e:#}"));
            assert!(!ps.is_empty());
            assert!(ps.iter().all(|p| !p.msgs.is_empty()), "{n}: メッセージ無し");
        }
    }

    #[test]
    fn vesc_status1() {
        let p = builtin("vesc");
        // erpm=1000, current=12.3A, duty=0.5, controller id 0x23
        let d = p.decode(&fr(0x0900 | 0x23, true, &[0, 0, 0x03, 0xE8, 0x00, 0x7B, 0x01, 0xF4])).unwrap();
        assert_eq!(d.name, "STATUS_1");
        assert_eq!(d.ids, vec![("id".to_string(), "35".to_string())]);
        assert_eq!(d.fields[0].1, "1000 erpm");
        assert_eq!(d.fields[1].1, "12.3 A");
        assert_eq!(d.fields[2].1, "0.5");
        // STATUS_6 は cmd=58
        assert_eq!(p.decode(&fr(58 << 8, true, &[0; 8])).unwrap().name, "STATUS_6");
        // 負の電流
        let d = p.decode(&fr(0x0900, true, &[0, 0, 0, 0, 0xFF, 0x85, 0, 0])).unwrap();
        assert_eq!(d.fields[1].1, "-12.3 A");
    }

    #[test]
    fn robstride_manual_read_example() {
        let p = builtin("robstride:rs03");
        // マニュアル例: モータ0x7F, ホスト0xFD の loc_kp(0x701E) 読出し応答, 値 30.0
        let id = (0x11 << 24) | (0x007F << 8) | 0xFD;
        let d = p.decode(&fr(id, true, &[0x1E, 0x70, 0, 0, 0, 0, 0xF0, 0x41])).unwrap();
        assert_eq!(d.name, "ReadParam");
        let f: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
        assert_eq!(f["index"], "loc_kp(28702)");
        assert_eq!(f["value_f32"], "30");
        assert_eq!(f["src_id"], "127");
        assert_eq!(f["status"], "OK(0)");
    }

    #[test]
    fn robstride_feedback_and_model_ranges() {
        // type2, mode=Run(2) faults=0, motor 0x7F, host 0xFD
        let id = (2 << 24) | (2 << 22) | (0x7F << 8) | 0xFD;
        // angle=中点, vel=最大(0xFFFF), torque=0, temp=253 -> 25.3C
        let data = [0x80, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0xFD];
        for (m, vmax) in [("rs00", "33"), ("rs03", "20")] {
            let d = builtin(&format!("robstride:{m}")).decode(&fr(id, true, &data)).unwrap();
            let f: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
            assert_eq!(f["mode"], "Run(2)");
            assert_eq!(f["faults"], "OK");
            assert_eq!(f["velocity"], format!("{vmax} rad/s"));
            assert_eq!(f["temp"], "25.3 degC");
            assert_eq!(f["motor_id"], "127");
        }
    }

    #[test]
    fn robstride_motion_control_torque_in_id() {
        let p = builtin("robstride:rs00");
        let id = (1 << 24) | (0xFFFF << 8) | 0x01; // torque = +tor_max
        let d = p.decode(&fr(id, true, &[0xFF, 0xFF, 0x80, 0x00, 0x00, 0x00, 0xFF, 0xFF])).unwrap();
        assert_eq!(d.name, "MotionControl");
        assert_eq!(d.fields[0].1, "14 Nm");
        assert_eq!(d.fields[1].1, "12.5664 rad");
        assert_eq!(d.fields[3].1, "0"); // kp=0
        assert_eq!(d.fields[4].1, "5"); // kd=kd_max
    }

    #[test]
    fn damiao_mit_feedback_and_special() {
        let p = builtin("damiao:dm4310");
        // MST_ID=0x11: state=Enabled(1), id_lo=1, pos 中点, vel 0x7FF, torque 0x7FF, T_MOS 30, T_rotor 35
        let d = p.decode(&fr(0x11, false, &[0x11, 0x7F, 0xFF, 0x7F, 0xF7, 0xFF, 30, 35])).unwrap();
        assert_eq!(d.name, "MIT_Feedback");
        let f: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
        assert_eq!(f["state"], "Enabled(1)");
        assert_eq!(f["t_mos"], "30 degC");
        assert_eq!(f["t_rotor"], "35 degC");
        assert!(f["pos"].starts_with("0 ") || f["pos"].starts_with("-0.0"));
        // ESC_ID=1 宛の enable
        assert_eq!(p.decode(&fr(0x01, false, &[0xFF; 7].iter().chain(&[0xFC]).copied().collect::<Vec<_>>())).unwrap().name, "Enable");
        // 位置速度モード 0x101
        assert_eq!(p.decode(&fr(0x101, false, &[0; 8])).unwrap().name, "PosVel_Command");
        // レジスタ読出し要求 0x7FF: esc_id=1, read, RID 21 (PMAX)
        let d = p.decode(&fr(0x7FF, false, &[0x01, 0x00, 0x33, 21, 0, 0, 0, 0])).unwrap();
        assert_eq!(d.name, "Register_Request");
        assert_eq!(d.fields[1].1, "read(51)");
        assert_eq!(d.fields[2].1, "PMAX(21)");
        // 応答 (MST_ID=0x11): PMAX = 12.5f
        let d = p.decode(&fr(0x11, false, &[0x01, 0x00, 0x33, 21, 0x00, 0x00, 0x48, 0x41])).unwrap();
        assert_eq!(d.name, "Register_Read_Reply");
        assert_eq!(d.fields[4].1, "12.5");
    }

    #[test]
    fn odrive_versions() {
        let p6 = builtin("odrive");
        // node 1, Heartbeat: error=0, state=CLOSED_LOOP(8), result=SUCCESS
        let d = p6.decode(&fr((1 << 5) | 1, false, &[0, 0, 0, 0, 8, 0, 1, 0])).unwrap();
        assert_eq!(d.name, "Heartbeat");
        assert_eq!(d.ids, vec![("node".to_string(), "1".to_string())]);
        assert_eq!(d.fields[0].1, "OK");
        assert_eq!(d.fields[1].1, "CLOSED_LOOP_CONTROL(8)");
        assert_eq!(d.fields[3].1, "true");
        // エラー: ESTOP_REQUESTED(bit25) | MOTOR_OVER_TEMP(bit13)
        let e: u32 = (1 << 25) | (1 << 13);
        let mut data = e.to_le_bytes().to_vec();
        data.extend([1, 0, 0, 0]);
        let d = p6.decode(&fr(1, false, &data)).unwrap();
        assert_eq!(d.fields[0].1, "MOTOR_OVER_TEMP|ESTOP_REQUESTED");
        // Get_Encoder_Estimates: pos=1.5 rev, vel=-2 rev/s
        let mut d9 = 1.5f32.to_le_bytes().to_vec();
        d9.extend((-2.0f32).to_le_bytes());
        let d = p6.decode(&fr((2 << 5) | 9, false, &d9)).unwrap();
        assert_eq!(d.fields[0].1, "1.5 rev");
        assert_eq!(d.fields[1].1, "-2 rev/s");
        // 0x15 は 0.6 では Get_Temperature、0.5 では Get_Sensorless_Estimates
        assert_eq!(p6.decode(&fr(0x15, false, &[0; 8])).unwrap().name, "Get_Temperature");
        assert_eq!(builtin("odrive-0.5").decode(&fr(0x15, false, &[0; 8])).unwrap().name, "Get_Sensorless_Estimates");
    }
}
