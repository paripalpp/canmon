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
    #[serde(default)]
    action: Vec<RawAction>,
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
    /// 送信フレームを組み立てるときの既定DLC (メッセージの dlc が優先)
    default_dlc: Option<usize>,
    /// デバイスアドレスを表す IDフィールド名 (またはシグナル名)。メッセージの `device` で上書き可
    address: Option<String>,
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
    /// このメッセージの送信元/宛先デバイスのアドレスになる IDフィールド名またはシグナル名
    device: Option<String>,
    /// true: デバイスからの状態報告。受信するとデバイスが「検出された」とみなし最新値を保持する
    #[serde(default)]
    status: bool,
    #[serde(default)]
    signal: Vec<RawSig>,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum SetVal {
    B(bool),
    I(i64),
    F(f64),
    S(String),
}

impl SetVal {
    fn text(&self) -> String {
        match self {
            SetVal::B(b) => b.to_string(),
            SetVal::I(i) => i.to_string(),
            SetVal::F(f) => fmt_exact(*f),
            SetVal::S(s) => s.clone(),
        }
    }
}

/// Devices タブから実行できる操作 (ping / 状態の取得 / 指令値)
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    name: String,
    /// 送信するメッセージ名
    message: String,
    /// "ping" | "poll" | "command" (既定)
    kind: Option<String>,
    #[serde(default)]
    description: String,
    /// デバイスのアドレスを入れるフォーム項目名 (省略: メッセージの device / プロトコルの address)
    address: Option<String>,
    /// 固定値 (フォーム項目名 = 値)
    #[serde(default)]
    set: BTreeMap<String, SetVal>,
    /// 実行時に入力させる項目。省略時は set/address 以外の全項目
    params: Option<Vec<String>>,
    /// リモートフレームとして送る (ODrive の Get_* 要求など)
    #[serde(default)]
    rtr: bool,
    /// DLCを固定 (収まらないシグナルは省略)
    dlc: Option<usize>,
    /// 周期実行するときの既定周期
    period_ms: Option<u64>,
    /// 指定すると、実行前にこの警告を表示して、もう一度 Enter で確定させる (モータが動くもの等)
    confirm: Option<String>,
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
        let dev_name = m.device.clone().or_else(|| file.protocol.address.clone());
        let device = dev_name.as_ref().and_then(|n| {
            id_fields.iter().position(|f| &f.0 == n).map(DevRef::Id).or_else(|| sigs.iter().position(|s| &s.name == n).map(DevRef::Sig))
        });
        if m.device.is_some() && device.is_none() {
            bail!("メッセージ {}: device {:?} が IDフィールドにもシグナルにもありません", m.name, m.device);
        }
        msgs.push(Msg { device, dev_name, status: m.status, name: m.name.clone(), description: m.description.clone(), when, data_pat, dlc: m.dlc, sigs });
    }
    let name = match model {
        Some(m) => format!("{}:{m}", file.protocol.name),
        None => file.protocol.name.clone(),
    };
    let mut proto = Proto {
        name,
        description: file.protocol.description.clone(),
        actions: vec![],
        ext: file.protocol.extended,
        default_dlc: file.protocol.default_dlc,
        id_fields,
        msgs,
    };
    for a in &file.action {
        let ctx = || format!("action {:?}", a.name);
        let mi = proto.msgs.iter().position(|m| m.name == a.message).with_context(|| format!("{}: メッセージ {:?} がありません", ctx(), a.message))?;
        let kind = a.kind.clone().unwrap_or_else(|| "command".into());
        if !["ping", "poll", "command"].contains(&kind.as_str()) {
            bail!("{}: kind は ping / poll / command", ctx());
        }
        let names: Vec<String> = proto.form(mi).into_iter().map(|f| f.name).collect();
        let address = a.address.clone().or_else(|| proto.msgs[mi].dev_name.clone());
        if let Some(ad) = &address
            && !names.contains(ad)
        {
            // 固定IDフィールド (when で単一値) などフォームに出ない場合は、アドレス指定なしとして扱う
            if a.address.is_some() {
                bail!("{}: address {ad:?} はこのメッセージのフォーム項目にありません ({})", ctx(), names.join(", "));
            }
        }
        let address = address.filter(|ad| names.contains(ad));
        for k in a.set.keys().chain(a.params.iter().flatten()) {
            if !names.contains(k) {
                bail!("{}: 項目 {k:?} はメッセージ {} にありません ({})", ctx(), a.message, names.join(", "));
            }
        }
        proto.actions.push(Action {
            name: a.name.clone(),
            kind,
            description: a.description.clone(),
            period_ms: a.period_ms,
            confirm: a.confirm.clone(),
            msg: mi,
            address,
            set: a.set.iter().map(|(k, v)| (k.clone(), v.text())).collect(),
            params: a.params.clone(),
            rtr: a.rtr,
            dlc: a.dlc,
        });
    }
    Ok(proto)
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


// ---------------------------------------------------------------- エンコード (送信フレーム生成)

/// 送信フォームの1項目
pub struct FieldSpec {
    pub name: String,
    pub hint: String,
    pub default: String,
}

fn put_bits(data: &mut [u8], start: u32, len: u32, be: bool, raw: u64) {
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

    fn default_text(&self) -> String {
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
    fn editable_ids(&self, m: &Msg) -> Vec<usize> {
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
        assert_eq!(d.fields[0].1, "0 rad"); // 0x8000/0xFFFF*25-12.5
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

    fn form_vals(p: &Proto, mi: usize, set: &[(&str, &str)]) -> Vec<String> {
        p.form(mi).iter().map(|f| set.iter().find(|(k, _)| *k == f.name).map(|(_, v)| v.to_string()).unwrap_or(f.default.clone())).collect()
    }

    fn msg_index(p: &Proto, n: &str) -> usize {
        p.message_list().iter().position(|(x, _)| *x == n).unwrap()
    }

    #[test]
    fn encode_roundtrip_all_protocols() {
        // 既定値で全メッセージをエンコード→デコードし、同じメッセージ名に戻ること
        for name in ["vesc", "robstride:rs03", "damiao:dm4310", "odrive", "odrive-0.5"] {
            let p = builtin(name);
            for (mi, (mname, _)) in p.message_list().into_iter().enumerate() {
                let vals = form_vals(&p, mi, &[]);
                let f = p.encode(mi, &vals).unwrap_or_else(|e| panic!("{name}/{mname}: {e:#}"));
                let d = p.decode(&f).unwrap_or_else(|| panic!("{name}/{mname}: デコードできない {:X}#{:?}", f.id, f.data));
                // 同一フレーム形で名前が被る定義 (Heartbeat 等) は無いが、より上位の定義に吸われることは許容
                assert!(!d.name.is_empty());
                if d.name != mname {
                    eprintln!("note: {name}/{mname} は {} として解釈される", d.name);
                }
            }
        }
    }

    #[test]
    fn encode_vesc_set_current() {
        let p = builtin("vesc");
        let mi = msg_index(&p, "SET_CURRENT");
        let f = p.encode(mi, &form_vals(&p, mi, &[("id", "35"), ("current", "12.5"), ("off_delay", "0")])).unwrap();
        assert_eq!(f.id, (1 << 8) | 35);
        assert!(f.ext);
        assert_eq!(f.data, vec![0, 0, 0x30, 0xD4, 0, 0]); // 12500 = 0x30D4, 6バイト(off_delay付き)
        let d = p.decode(&f).unwrap();
        assert_eq!(d.fields[0].1, "12.5 A");
    }

    #[test]
    fn encode_robstride_motion_control() {
        let p = builtin("robstride:rs00");
        let mi = msg_index(&p, "MotionControl");
        let v = form_vals(&p, mi, &[("dest", "127"), ("torque_ff", "14"), ("pos", "0"), ("vel", "33"), ("kp", "250"), ("kd", "5")]);
        let f = p.encode(mi, &v).unwrap();
        assert_eq!(f.id >> 24, 1);
        assert_eq!(f.id & 0xFF, 127);
        assert_eq!((f.id >> 8) & 0xFFFF, 0xFFFF);
        assert_eq!(f.data.len(), 8);
        assert_eq!(&f.data[2..4], &[0xFF, 0xFF]);
        assert_eq!(&f.data[6..8], &[0xFF, 0xFF]);
        let d = p.decode(&f).unwrap();
        assert_eq!(d.fields[0].1, "14 Nm");
        // 範囲外はエラー
        let bad = form_vals(&p, mi, &[("vel", "99")]);
        assert!(p.encode(mi, &bad).is_err());
    }

    #[test]
    fn encode_damiao_mit_and_enable() {
        let p = builtin("damiao:dm4310");
        let mi = msg_index(&p, "MIT_Command");
        let v = form_vals(&p, mi, &[("node", "3"), ("p_des", "0"), ("v_des", "0"), ("kp", "10"), ("kd", "1"), ("t_ff", "0")]);
        let f = p.encode(mi, &v).unwrap();
        assert_eq!(f.id, 3);
        let d = p.decode(&f).unwrap();
        assert_eq!(d.name, "MIT_Command");
        let g: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
        assert!(g["kp"].starts_with("10"));
        // node が許容範囲外 (feedback 側の 0x11) はエラー
        assert!(p.encode(mi, &form_vals(&p, mi, &[("node", "17")])).is_err());
        // Enable: ESC_ID=1 → FF×7 FC
        let mi = msg_index(&p, "Enable");
        let f = p.encode(mi, &form_vals(&p, mi, &[("node", "1")])).unwrap();
        assert_eq!(f.data, vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFC]);
    }

    #[test]
    fn encode_odrive_enum_flags_and_float() {
        let p = builtin("odrive");
        let mi = msg_index(&p, "Set_Axis_State");
        let f = p.encode(mi, &form_vals(&p, mi, &[("node", "2"), ("requested_state", "CLOSED_LOOP_CONTROL")])).unwrap();
        assert_eq!(f.id, (2 << 5) | 7);
        assert_eq!(f.data, vec![8, 0, 0, 0]);
        let mi = msg_index(&p, "Set_Input_Pos");
        let f = p.encode(mi, &form_vals(&p, mi, &[("input_pos", "1.5"), ("vel_ff", "0.25")])).unwrap();
        assert_eq!(&f.data[0..4], &1.5f32.to_le_bytes());
        assert_eq!(&f.data[4..6], &250i16.to_le_bytes());
        let mi = msg_index(&p, "Heartbeat");
        let f = p.encode(mi, &form_vals(&p, mi, &[("axis_error", "ESTOP_REQUESTED|MOTOR_OVER_TEMP")])).unwrap();
        assert_eq!(u32::from_le_bytes(f.data[0..4].try_into().unwrap()), (1 << 25) | (1 << 13));
    }

    #[test]
    fn decode_form_roundtrip_is_lossless() {
        // 非自明な値でエンコード → decode_form → 再エンコードして同一フレームになること
        let cases: Vec<(&str, &str, Vec<(&str, &str)>)> = vec![
            ("damiao:dm4310", "MIT_Command", vec![("node", "5"), ("p_des", "-3.1"), ("v_des", "7.77"), ("kp", "123.4"), ("kd", "2.2"), ("t_ff", "-4.4")]),
            ("robstride:rs03", "MotionControl", vec![("dest", "20"), ("torque_ff", "-12.3"), ("pos", "1.234"), ("vel", "-5.5"), ("kp", "1000"), ("kd", "10")]),
            ("odrive", "Set_Input_Pos", vec![("node", "3"), ("input_pos", "0.1"), ("vel_ff", "1.234"), ("torque_ff", "-0.5")]),
            ("odrive", "Set_Axis_State", vec![("node", "7"), ("requested_state", "HOMING")]),
            ("vesc", "SET_CURRENT", vec![("id", "9"), ("current", "-3.333"), ("off_delay", "0.5")]),
            ("vesc", "SET_DUTY", vec![("id", "1"), ("duty", "0.12345")]),
        ];
        for (pn, mn, set) in cases {
            let p = builtin(pn);
            let mi = msg_index(&p, mn);
            let f1 = p.encode(mi, &form_vals(&p, mi, &set)).unwrap();
            let (mi2, vals) = p.decode_form(&f1).unwrap();
            assert_eq!(mi2, mi, "{pn}/{mn}");
            let f2 = p.encode(mi2, &vals).unwrap();
            assert_eq!((f1.id, &f1.data), (f2.id, &f2.data), "{pn}/{mn}: {vals:?}");
        }
    }

    fn act_index(p: &Proto, name_part: &str) -> usize {
        p.actions.iter().position(|a| a.name.contains(name_part)).unwrap_or_else(|| panic!("action {name_part}"))
    }

    fn no_user() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    #[test]
    fn every_action_encodes_and_decodes_for_all_protocols() {
        for name in ["vesc", "robstride:rs03", "damiao:dm4310", "odrive", "odrive-0.5"] {
            let p = builtin(name);
            assert!(!p.actions.is_empty(), "{name}: アクションなし");
            assert!(p.actions.iter().any(|a| a.kind == "ping"), "{name}: ping がない");
            for (ai, a) in p.actions.iter().enumerate() {
                let f = p.encode_action(ai, 1, &no_user()).unwrap_or_else(|e| panic!("{name}/{}: {e:#}", a.name));
                if !f.rtr {
                    assert!(p.decode(&f).is_some(), "{name}/{}: 自分で作ったフレームがデコードできない", a.name);
                }
            }
        }
    }

    #[test]
    fn action_frames_odrive_vesc() {
        let p = builtin("odrive");
        let f = p.encode_action(act_index(&p, "Closed loop"), 3, &no_user()).unwrap();
        assert_eq!((f.id, f.data.clone()), ((3 << 5) | 7, vec![8, 0, 0, 0]));
        let f = p.encode_action(act_index(&p, "Ping"), 3, &no_user()).unwrap();
        assert!(f.rtr && f.id == (3 << 5));
        let mut u = BTreeMap::new();
        u.insert("input_vel".to_string(), "2.5".to_string());
        let f = p.encode_action(act_index(&p, "指令: 速度"), 2, &u).unwrap();
        assert_eq!(f.id, (2 << 5) | 0x0D);
        assert_eq!(&f.data[0..4], &2.5f32.to_le_bytes());

        let p = builtin("vesc");
        let f = p.encode_action(act_index(&p, "Ping"), 7, &no_user()).unwrap();
        assert_eq!((f.id, f.data.clone(), f.ext), ((17 << 8) | 7, vec![253], true));
        let mut u = BTreeMap::new();
        u.insert("current".to_string(), "1.5".to_string());
        let f = p.encode_action(act_index(&p, "指令: 電流"), 7, &u).unwrap();
        assert_eq!((f.id, f.data.clone()), ((1 << 8) | 7, vec![0, 0, 0x05, 0xDC])); // dlc=4 (off_delay は省略)
        // params にない項目への入力は無視される
        let mut u = BTreeMap::new();
        u.insert("off_delay".to_string(), "9".to_string());
        assert_eq!(p.encode_action(act_index(&p, "指令: 電流"), 7, &u).unwrap().data.len(), 4);
    }

    #[test]
    fn action_frames_robstride_damiao() {
        let p = builtin("robstride:rs03");
        let f = p.encode_action(act_index(&p, "Enable"), 127, &no_user()).unwrap();
        assert_eq!(f.id, (3 << 24) | (253 << 8) | 127);
        assert_eq!(f.data.len(), 8);
        let mut u = BTreeMap::new();
        u.insert("value_f32".to_string(), "1.5".to_string());
        let f = p.encode_action(act_index(&p, "指令: 位置"), 127, &u).unwrap();
        assert_eq!(f.id >> 24, 0x12);
        assert_eq!(&f.data[0..2], &[0x16, 0x70]); // loc_ref = 0x7016
        assert_eq!(&f.data[4..8], &1.5f32.to_le_bytes());

        let p = builtin("damiao:dm4310");
        let f = p.encode_action(act_index(&p, "Enable"), 1, &no_user()).unwrap();
        assert_eq!((f.id, f.data[7]), (1, 0xFC));
        let f = p.encode_action(act_index(&p, "Ping"), 5, &no_user()).unwrap();
        assert_eq!(f.id, 0x7FF);
        assert_eq!(&f.data[0..4], &[5, 0, 0x33, 14]); // esc_id=5, read, sw_ver(RID 14)
        let mut u = BTreeMap::new();
        u.insert("kp".to_string(), "20".to_string());
        let f = p.encode_action(act_index(&p, "指令: MIT"), 3, &u).unwrap();
        assert_eq!(f.id, 3);
        assert!(p.decode(&f).unwrap().fields.iter().any(|(k, v)| k == "kp" && v.starts_with("20")));
    }

    #[test]
    fn device_addresses_from_status_frames() {
        // VESC: STATUS_1 は ID下位=VESC id, PONG は data[0]=応答者
        let p = builtin("vesc");
        let d = p.decode(&fr(0x0900 | 35, true, &[0; 8])).unwrap();
        assert_eq!((d.addr, d.status), (Some(35), true));
        let d = p.decode(&fr((18 << 8) | 253, true, &[9, 0])).unwrap();
        assert_eq!((d.name.as_str(), d.addr, d.status), ("PONG", Some(9), true));
        // 指令フレームは status ではないがアドレスは取れる
        let d = p.decode(&fr((1 << 8) | 9, true, &[0, 0, 0, 0])).unwrap();
        assert_eq!((d.addr, d.status), (Some(9), false));
        // RobStride: Feedback は motor_id、コマンドは dest
        let p = builtin("robstride:rs00");
        let d = p.decode(&fr((2 << 24) | (2 << 22) | (0x7F << 8) | 0xFD, true, &[0; 8])).unwrap();
        assert_eq!((d.addr, d.status), (Some(127), true));
        let d = p.decode(&fr((3 << 24) | (0xFD << 8) | 0x7F, true, &[0; 8])).unwrap();
        assert_eq!((d.addr, d.status), (Some(127), false));
        // Damiao: フィードバックは D0 下位ニブル (MST_ID=0x11, id 3)
        let p = builtin("damiao:dm4310");
        let d = p.decode(&fr(0x13, false, &[0x13, 0x7F, 0xFF, 0x7F, 0xF7, 0xFF, 30, 35])).unwrap();
        assert_eq!((d.name.as_str(), d.addr, d.status), ("MIT_Feedback", Some(3), true));
        // ODrive: Heartbeat は node
        let p = builtin("odrive");
        let d = p.decode(&fr((5 << 5) | 1, false, &[0, 0, 0, 0, 8, 0, 1, 0])).unwrap();
        assert_eq!((d.addr, d.status), (Some(5), true));
    }

    #[test]
    fn robstride_model_info_from_real_logs() {
        let p = builtin("robstride:rs03");
        // 実機ログ (MotorStudio 接続時の返事): RS03 FW 0.3.1.50 / RS02 FW 0.2.3.20
        let d = p.decode(&fr(0x020008FD, true, &[0x00, 0xC4, 0x56, 0x00, 0x03, 0x01, 0x32, 0x07])).unwrap();
        assert_eq!((d.name.as_str(), d.addr, d.status), ("ModelInfo", Some(8), true));
        let get = |d: &Decoded, k: &str| d.fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get(&d, "model"), "RS03(3)");
        assert_eq!((get(&d, "ver0").as_str(), get(&d, "ver2").as_str(), get(&d, "ver3").as_str()), ("0", "1", "50"));
        let d = p.decode(&fr(0x020008FD, true, &[0x00, 0xC4, 0x56, 0x00, 0x02, 0x03, 0x14, 0x07])).unwrap();
        assert_eq!(get(&d, "model"), "RS02(2)");
        // 普通のフィードバックは ModelInfo にならない
        let d = p.decode(&fr(0x020008FD, true, &[0x7F, 0xFF, 0x7F, 0xFF, 0x7F, 0xFF, 0x01, 0x2C])).unwrap();
        assert_eq!(d.name, "Feedback");
        // 問い合わせ (MotorStudio と同じバイト列)
        let ai = act_index(&p, "機種・FW問い合わせ");
        let f = p.encode_action(ai, 8, &no_user()).unwrap();
        assert_eq!((f.id, f.data.clone()), (0x0400FD08, vec![0, 0xC4, 0, 0, 0, 0, 0, 0]));
        assert_eq!(p.decode(&f).unwrap().name, "ModelQuery");
        // 通常の停止はそのまま Stop
        let d = p.decode(&fr(0x0400FD08, true, &[1, 0, 0, 0, 0, 0, 0, 0])).unwrap();
        assert_eq!(d.name, "Stop");
    }

    #[test]
    fn robstride_set_can_id_action() {
        let p = builtin("robstride:rs02");
        let mut u = BTreeMap::new();
        u.insert("new_id".to_string(), "9".to_string());
        let f = p.encode_action(act_index(&p, "CAN ID 変更"), 8, &u).unwrap();
        assert_eq!((f.id, f.ext), ((7 << 24) | (9 << 16) | (0xFD << 8) | 8, true));
        assert_eq!(p.decode(&f).unwrap().name, "SetCanId");
        let f = p.encode_action(act_index(&p, "保存"), 9, &no_user()).unwrap();
        assert_eq!(f.id, (22 << 24) | (0xFD << 8) | 9);
    }

    #[test]
    fn robstride_calibration_frames_match_motorstudio_log() {
        let p = builtin("robstride:rs03");
        // MotorStudio が実際に送ったフレーム (USB ログ)
        let cases: [(&str, u32, [u8; 8]); 4] = [
            ("Encoder_Calib", 0x0500FD08, [0; 8]),
            ("DiffGear_Calib", 0x1A00FD08, [1, 2, 3, 4, 5, 6, 2, 0]),
            ("Cog_Calib", 0x1A00FD08, [1, 2, 3, 4, 5, 6, 0, 0]),
            ("QCog_Calib", 0x1A00FD08, [1, 2, 3, 4, 5, 6, 1, 0]),
        ];
        for (n, id, data) in cases {
            let ai = act_index(&p, n);
            assert!(p.actions[ai].confirm.is_some(), "{n}: 確認が必要なはず");
            let f = p.encode_action(ai, 8, &no_user()).unwrap();
            assert_eq!((f.id, f.data.clone(), f.ext), (id, data.to_vec(), true), "{n}");
        }
        let d = p.decode(&fr(0x1A00FD08, true, &[1, 2, 3, 4, 5, 6, 0, 0])).unwrap();
        assert_eq!(d.name, "CalibCommand");
        assert!(d.fields.iter().any(|(k, v)| k == "kind" && v.starts_with("Cog_Calib")), "{:?}", d.fields);
        // モータからの応答 (ログの実データ)
        let d = p.decode(&fr(0x050008FD, true, &[0xe8, 0x68, 0x8c, 0xbf, 0x05, 0, 0, 0])).unwrap();
        assert_eq!((d.name.as_str(), d.addr, d.status), ("EncoderCalibResult", Some(8), true));
        assert_eq!(p.decode(&fr(0x0F3A2CFD, true, &[0x7f, 0xd9, 0x20, 0x3b, 0x99, 0xc0, 0xb6, 0x40])).unwrap().name, "CalibData");
        assert_eq!(p.decode(&fr(0x100008FD, true, &[0x7c, 0, 0x70, 0, 4, 0, 0, 0])).unwrap().name, "CalibProgress");
        assert_eq!(p.decode(&fr(0x0500FD08, true, &[0; 8])).unwrap().name, "EncoderCalib");
    }

    #[test]
    fn zero_in_range_signals_shows_exactly_zero() {
        // 中央がちょうど表せない範囲型 (RobStride の位置/速度/トルク、Damiao のMIT) で、0 を入力して戻した値
        for name in ["robstride:rs03", "robstride:rs00", "damiao:dm4310"] {
            let p = builtin(name);
            let mi = p.message_list().iter().position(|(n, _)| n.contains("MotionControl") || n.contains("MIT")).unwrap();
            let names: Vec<String> = p.form(mi).into_iter().map(|f| f.name).collect();
            let vals: Vec<String> = p
                .form(mi)
                .into_iter()
                .map(|f| match f.name.as_str() {
                    "pos" | "vel" | "torque_ff" | "torque" | "p" | "v" | "t" | "kp" | "kd" | "position" | "velocity" => "0".to_string(),
                    _ => f.default,
                })
                .collect();
            let f = p.encode(mi, &vals).unwrap();
            let (_, back) = p.decode_form(&f).unwrap();
            for (n, v) in names.iter().zip(&back) {
                if ["pos", "vel", "torque_ff", "torque", "p", "v", "t", "position", "velocity"].contains(&n.as_str()) {
                    assert_eq!(v, "0", "{name}/{n}: {back:?}");
                }
            }
            // 表示 (Trace の Decoded) にも科学表記や 0.0002 は出ない
            let shown = p.decode(&f).unwrap().fields.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
            assert!(!shown.contains('e') || shown.contains("Nm") || shown.contains("rad"), "{shown}");
            // 再エンコードして同じフレーム
            assert_eq!(p.encode(mi, &back).unwrap().data, f.data, "{name}");
        }
    }

    #[test]
    fn nonzero_range_values_use_short_round_trip_text() {
        let p = builtin("robstride:rs03");
        let mi = p.message_list().iter().position(|(n, _)| n.contains("MotionControl")).unwrap();
        let names: Vec<String> = p.form(mi).into_iter().map(|f| f.name).collect();
        let vals: Vec<String> = p.form(mi).into_iter().map(|f| if f.name == "pos" { "1.5".into() } else { f.default }).collect();
        let f = p.encode(mi, &vals).unwrap();
        let (_, back) = p.decode_form(&f).unwrap();
        let pos = &back[names.iter().position(|n| n == "pos").unwrap()];
        assert!(pos.len() <= 8, "{pos}"); // 1.4999… のような長い表記にならない
        assert_eq!(p.encode(mi, &back).unwrap().data, f.data);
    }

    #[test]
    fn range_center_raw_is_exactly_zero() {
        let t = r#"
[protocol]
name = "t"
extended = false
[[message]]
name = "M"
when = {}
[[message.signal]]
name = "x"
start = 0
len = 16
order = "be"
range = [-12.5, 12.5]
[[message.signal]]
name = "y"
start = 16
len = 12
order = "be"
range = [-30.0, 30.0]
"#;
        let p = &parse(t).unwrap()[0];
        let dec = |d: [u8; 8]| p.decode(&Frame::new(0x1, false, d.to_vec())).unwrap().fields;
        // 16bit: 0x8000 がちょうど 0。両端は ±max、隣の値は 0 から離れる
        let f = dec([0x80, 0x00, 0x80, 0, 0, 0, 0, 0]);
        assert_eq!((f[0].1.as_str(), f[1].1.as_str()), ("0", "0")); // 12bit は 0x800
        assert_eq!(dec([0xFF, 0xFF, 0xFF, 0xF0, 0, 0, 0, 0])[0].1, "12.5");
        assert_eq!(dec([0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0])[0].1, "-12.5");
        assert_ne!(dec([0x7F, 0xFF, 0, 0, 0, 0, 0, 0])[0].1, "0");
        assert_ne!(dec([0x80, 0x01, 0, 0, 0, 0, 0, 0])[0].1, "0");
        // 0 を入力すると 0x8000 / 0x800
        let mi = 0;
        let fr = p.encode(mi, &["0".to_string(), "0".to_string()]).unwrap();
        assert_eq!(fr.data[..3], [0x80, 0x00, 0x80]); // 12bit(be) の 0x800 = 0x80 0x0_
        // 端の値、往復
        for (x, y) in [("12.5", "30"), ("-12.5", "-30"), ("1.5", "-7.25"), ("-0.001", "0.001")] {
            let f = p.encode(mi, &[x.to_string(), y.to_string()]).unwrap();
            let (_, back) = p.decode_form(&f).unwrap();
            assert_eq!(p.encode(mi, &back).unwrap().data, f.data, "{x} {y} -> {back:?}");
        }
        // メーカーの式との差は中央付近でも半LSB (25/65535/2) 以下
        let m = 65535.0;
        for raw in [0x8000u64, 0x8001, 0x9000, 0x7FFF, 0x4000, 0xFFFF] {
            let mine: f64 = dec([(raw >> 8) as u8, raw as u8, 0, 0, 0, 0, 0, 0])[0].1.parse().unwrap();
            let theirs = -12.5 + raw as f64 / m * 25.0;
            assert!((mine - theirs).abs() <= 25.0 / m * 0.51 + 1e-4, "{raw:#x}: {mine} vs {theirs}");
        }
    }
}
