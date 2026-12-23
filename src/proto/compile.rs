//! 定義テキストを `Proto` に変換する。

use super::schema::*;
use super::*;

type IdField = (String, u32, u32); // (名前, 下位ビット, 幅)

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
        vars.extend(file.model[m].iter().map(|(k, v)| (k.clone(), *v)));
    }
    let mut id_fields = Vec::new();
    for (name, r) in &file.protocol.id_fields {
        let (lo, w) = parse_range(r).with_context(|| format!("id_fields.{name}"))?;
        id_fields.push((name.clone(), lo, w));
    }
    let address = file.protocol.address.as_ref();
    let msgs = file.message.iter().map(|m| compile_msg(m, &id_fields, address, &vars)).collect::<Result<Vec<_>>>()?;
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
    // アクションはメッセージのフォーム項目を参照するので、Proto を作ってから追加する
    for a in &file.action {
        let action = compile_action(&proto, a)?;
        proto.actions.push(action);
    }
    Ok(proto)
}

fn compile_msg(m: &RawMsg, id_fields: &[IdField], address: Option<&String>, vars: &BTreeMap<String, f64>) -> Result<Msg> {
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
    let sigs = m.signal.iter().map(|s| compile_signal(&m.name, s, vars)).collect::<Result<Vec<_>>>()?;
    let dev_name = m.device.clone().or_else(|| address.cloned());
    let device = dev_name.as_ref().and_then(|n| {
        id_fields.iter().position(|f| &f.0 == n).map(DevRef::Id).or_else(|| sigs.iter().position(|s| &s.name == n).map(DevRef::Sig))
    });
    if m.device.is_some() && device.is_none() {
        bail!("メッセージ {}: device {:?} が IDフィールドにもシグナルにもありません", m.name, m.device);
    }
    Ok(Msg { device, dev_name, status: m.status, name: m.name.clone(), description: m.description.clone(), when, data_pat, dlc: m.dlc, sigs })
}

fn compile_signal(msg: &str, s: &RawSig, vars: &BTreeMap<String, f64>) -> Result<Sig> {
    let sctx = || format!("{} / シグナル {}", msg, s.name);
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
        Some([a, b]) => Conv::Range { min: resolve(a, vars).with_context(sctx)?, max: resolve(b, vars).with_context(sctx)? },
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
    Ok(Sig {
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
    })
}

fn compile_action(proto: &Proto, a: &RawAction) -> Result<Action> {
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
    Ok(Action {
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
    })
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
