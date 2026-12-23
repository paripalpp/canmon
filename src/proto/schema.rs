//! 定義ファイル (TOML) の形。

use serde::Deserialize;
use super::fmt_exact;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawFile {
    pub(super) protocol: RawMeta,
    /// モデル別の変数上書き: [model.rs03] vel_max = 20.0
    #[serde(default)]
    pub(super) model: BTreeMap<String, BTreeMap<String, f64>>,
    #[serde(default)]
    pub(super) message: Vec<RawMsg>,
    #[serde(default)]
    pub(super) action: Vec<RawAction>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawMeta {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    /// true: 拡張IDのみ / false: 標準IDのみ / 省略: 両方
    pub(super) extended: Option<bool>,
    /// 名前 = "上位ビット:下位ビット"
    #[serde(default)]
    pub(super) id_fields: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) vars: BTreeMap<String, f64>,
    /// モデルを指定しなかったときに使うモデル
    pub(super) default_model: Option<String>,
    /// 送信フレームを組み立てるときの既定DLC (メッセージの dlc が優先)
    pub(super) default_dlc: Option<usize>,
    /// デバイスアドレスを表す IDフィールド名 (またはシグナル名)。メッセージの `device` で上書き可
    pub(super) address: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawMsg {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    /// IDフィールド == 値 (すべて満たすとき一致)。値は整数、または "1,2,0x10-0x1F" のような列挙/範囲の文字列
    #[serde(default)]
    pub(super) when: BTreeMap<String, When>,
    /// データ部のパターン。16進バイト列で "??" はワイルドカード (例: "FF FF FF FF FF FF FF FC")
    pub(super) match_data: Option<String>,
    pub(super) dlc: Option<usize>,
    /// このメッセージの送信元/宛先デバイスのアドレスになる IDフィールド名またはシグナル名
    pub(super) device: Option<String>,
    /// true: デバイスからの状態報告。受信するとデバイスが「検出された」とみなし最新値を保持する
    #[serde(default)]
    pub(super) status: bool,
    #[serde(default)]
    pub(super) signal: Vec<RawSig>,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub(super) enum SetVal {
    B(bool),
    I(i64),
    F(f64),
    S(String),
}

impl SetVal {
    pub(super) fn text(&self) -> String {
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
pub(super) struct RawAction {
    pub(super) name: String,
    /// 送信するメッセージ名
    pub(super) message: String,
    /// "ping" | "poll" | "command" (既定)
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) description: String,
    /// デバイスのアドレスを入れるフォーム項目名 (省略: メッセージの device / プロトコルの address)
    pub(super) address: Option<String>,
    /// 固定値 (フォーム項目名 = 値)
    #[serde(default)]
    pub(super) set: BTreeMap<String, SetVal>,
    /// 実行時に入力させる項目。省略時は set/address 以外の全項目
    pub(super) params: Option<Vec<String>>,
    /// リモートフレームとして送る (ODrive の Get_* 要求など)
    #[serde(default)]
    pub(super) rtr: bool,
    /// DLCを固定 (収まらないシグナルは省略)
    pub(super) dlc: Option<usize>,
    /// 周期実行するときの既定周期
    pub(super) period_ms: Option<u64>,
    /// 指定すると、実行前にこの警告を表示して、もう一度 Enter で確定させる (モータが動くもの等)
    pub(super) confirm: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub(super) enum When {
    I(i64),
    S(String),
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub(super) enum Num {
    F(f64),
    S(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSig {
    pub(super) name: String,
    /// "data" (既定) または "id"
    pub(super) from: Option<String>,
    pub(super) start: u32,
    pub(super) len: u32,
    /// "le" (既定): startは最下位ビットの位置 (bit0=byte0のLSB)。
    /// "be": startはバイト列をMSBファースト(bit0=byte0のMSB)で数えた先頭位置。
    pub(super) order: Option<String>,
    /// "u" (既定) / "i" / "f" / "bool"
    #[serde(rename = "type")]
    pub(super) ty: Option<String>,
    pub(super) scale: Option<f64>,
    pub(super) offset: Option<f64>,
    /// 符号なし生値を [min, max] に線形マップ (数値、または変数名。"-vmax" も可)
    pub(super) range: Option<[Num; 2]>,
    #[serde(default)]
    pub(super) unit: String,
    /// 値→名前 (列挙)
    #[serde(default)]
    pub(super) values: BTreeMap<String, String>,
    /// ビット位置→名前 (ビットフラグ)
    #[serde(default)]
    pub(super) flags: BTreeMap<String, String>,
    /// "hex" で16進表示
    pub(super) format: Option<String>,
}

// ---------------------------------------------------------------- コンパイル済み
