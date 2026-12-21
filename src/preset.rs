//! プリセット (~/.config/canmon/presets/<name>.toml)
//! 接続先・ビットレート・フィルタ・送信ジョブを保存する。名前が `default` なら引数なしで自動的に読み込まれる。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_NAME: &str = "default";

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Preset {
    /// SocketCAN インターフェース名
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// slcan CANable のシリアルデバイス
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canable: Option<String>,
    /// RobStride 公式 USB-CAN アダプタのシリアルデバイス
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub robstride_usb: Option<String>,
    /// そのシリアル速度 [bps] (既定 921600)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_baud: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    /// デコードに使うプロトコル定義名 (例: odrive, robstride:rs03)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// 登録デバイス ("プロトコル名:アドレス" 例: odrive:1)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<String>,
    /// 送信ジョブ (`ID#DATA[@ms]`)。起動時は停止状態で読み込む。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tx: Vec<String>,
}

fn dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME が未設定です")?).join(".config"),
    };
    Ok(base.join("canmon").join("presets"))
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("プリセット名は英数字・-・_ のみ使えます: {name:?}");
    }
    Ok(())
}

fn path(name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(dir()?.join(format!("{name}.toml")))
}

pub fn exists(name: &str) -> bool {
    path(name).map(|p| p.is_file()).unwrap_or(false)
}

pub fn load(name: &str) -> Result<Preset> {
    let p = path(name)?;
    let text = std::fs::read_to_string(&p).with_context(|| format!("プリセット {name:?} を読めません ({})", p.display()))?;
    toml::from_str(&text).with_context(|| format!("プリセット {name:?} の書式エラー ({})", p.display()))
}

pub fn save(name: &str, preset: &Preset) -> Result<PathBuf> {
    let p = path(name)?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, toml::to_string_pretty(preset)?)?;
    Ok(p)
}

pub fn list() -> Result<Vec<String>> {
    let d = dir()?;
    let mut v: Vec<String> = match std::fs::read_dir(&d) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect(),
        Err(_) => vec![],
    };
    v.sort();
    Ok(v)
}
