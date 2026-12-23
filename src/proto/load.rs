//! 組み込み・ユーザー定義の読み込み。

use super::*;
use std::path::{Path, PathBuf};

pub(super) const BUILTIN: &[(&str, &str)] = &[
    ("robstride", include_str!("../../defs/robstride.toml")),
    ("damiao", include_str!("../../defs/damiao.toml")),
    ("odrive", include_str!("../../defs/odrive.toml")),
    ("odrive-0.5", include_str!("../../defs/odrive_0_5.toml")),
    ("vesc", include_str!("../../defs/vesc.toml")),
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
