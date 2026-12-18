//! First-party tools. Only registered IDs may re-enter the desktop binary.
use crate::{engine, project::map, storage::read};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

pub mod refresh;
mod repair;
pub mod review;
mod widths;
pub use engine::confirm;

pub const IDS: [&str; 5] = [
    "database_name_repair",
    "install_mojibake_rtp",
    "rm2k3_save_refresh",
    "text_word_counter",
    "translation_issue_review",
];

pub struct Args(HashMap<String, String>);
impl Args {
    pub fn parse(id: &str, mut args: impl Iterator<Item = String>) -> Result<Self> {
        let allowed: &[&str] = match id {
            "database_name_repair" => &["--project", "--rpgrewriter", "--easyrpg"],
            "install_mojibake_rtp" => &["--project", "--rtp-collection"],
            "rm2k3_save_refresh" => &[
                "--project",
                "--save",
                "--apply",
                "--dry-run",
                "--no-backup",
                "--restore-backup",
                "--acknowledge-reset",
            ],
            "text_word_counter" => &["--mode", "--original-json", "--translated-json"],
            "translation_issue_review" => &[
                "--initial-input",
                "--translated-dir",
                "--game-path",
                "--initial-fallback-csv",
                "--font-language",
            ],
            _ => anyhow::bail!("未知工具：{id}"),
        };
        let mut fields = HashMap::new();
        while let Some(item) = args.next() {
            let (key, inline) = item
                .split_once('=')
                .map_or((item.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
            if id == "translation_issue_review"
                && !item.starts_with('-')
                && !fields.contains_key("--initial-input")
            {
                fields.insert("--initial-input".into(), item);
                continue;
            }
            ensure!(allowed.contains(&key), "不支持的参数：{key}");
            let value = if matches!(
                key,
                "--apply" | "--dry-run" | "--no-backup" | "--acknowledge-reset"
            ) {
                ensure!(inline.is_none(), "{key} 不接受参数值");
                String::new()
            } else {
                inline
                    .or_else(|| args.next())
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .with_context(|| format!("{key} 缺少参数值"))?
            };
            ensure!(
                fields.insert(key.into(), value).is_none(),
                "重复参数：{key}"
            );
        }
        Ok(Self(fields))
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).map(String::as_str)
    }
    pub fn path(&self, k: &str) -> Result<PathBuf> {
        Ok(PathBuf::from(
            self.get(k).with_context(|| format!("缺少参数：{k}"))?,
        ))
    }
    pub fn flag(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
}

pub fn run(id: &str, args: &Args) -> Result<()> {
    let game = args.path("--project")?.canonicalize()?;
    ensure!(game.is_dir(), "游戏目录不存在：{}", game.display());
    match id {
        "database_name_repair" => repair::run(
            &game,
            &args.path("--rpgrewriter")?.canonicalize()?,
            &args.path("--easyrpg")?.canonicalize()?,
        ),
        "install_mojibake_rtp" => {
            println!("正在安装乱码版本的 RTP...");
            engine::install_packs(&game, &args.path("--rtp-collection")?, ["2000fix"])?;
            println!("乱码 RTP 安装完成：仅补充缺失文件，未覆盖已有文件。");
            Ok(())
        }
        _ => anyhow::bail!("未知工具：{id}"),
    }
}
pub fn count(args: &Args) -> i32 {
    let (label, key, flag, missing) = match args.get("--mode") {
        Some("original") => ("原文", "text_to_translate", "--original-json", 2),
        Some("translated") => ("译文", "text", "--translated-json", 3),
        _ => {
            eprintln!("--mode 必须是 original 或 translated");
            return 2;
        }
    };
    let Ok(path) = args.path(flag) else {
        eprintln!("缺少{label} JSON 文件参数：{flag}");
        return missing;
    };
    if !path.is_file() {
        eprintln!("缺少{label} JSON 文件：{}", path.display());
        return missing;
    }
    let data: Value = match read(&path).and_then(|v| Ok(serde_json::from_str(&v)?)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{label} JSON 无法读取：{}\n{e}", path.display());
            return 4;
        }
    };
    if !data.is_object() {
        eprintln!("{label} JSON 根节点不是对象：{}", path.display());
        return 5;
    }
    let (mut files, mut total, mut words, mut chars, mut space, mut paragraphs, mut lines) =
        (0usize, 0, 0, 0, 0, 0, 0);
    for (_, entries) in map(&data) {
        let before = total;
        for text in map(entries).filter_map(|(_, row)| row[key].as_str()) {
            total += 1;
            let (mut latin, mut cr, mut last_break, mut nonblank) = (false, false, true, false);
            for c in text.chars() {
                chars += 1;
                if c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}') {
                    space += 1;
                } else {
                    nonblank = true;
                }
                let ascii = c.is_ascii_alphanumeric() || c == '_';
                words += usize::from(
                    (ascii && !latin)
                        || matches!(c,'\u{3400}'..='\u{9fff}'|'\u{3040}'..='\u{30ff}'|'\u{ac00}'..='\u{d7af}'),
                );
                latin = ascii;
                last_break = matches!(
                    c,
                    '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'
                        ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
                );
                lines += usize::from(last_break && !(cr && c == '\n'));
                cr = c == '\r';
            }
            paragraphs += usize::from(nonblank);
            lines += usize::from(!last_break);
        }
        files += usize::from(before != total);
    }
    println!("{label}文件数：{files}\n{label}条目数：{total}\n{label}字数：{words}\n{label}字符数（不计空格）：{}\n{label}字符数（计空格）：{chars}\n{label}段落数：{paragraphs}\n{label}显式行数：{lines}",chars-space);
    0
}

#[cfg(windows)]
pub fn choose_json(save_as: Option<&Path>) -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = vec![0u16; 32768];
    if let Some(path) = save_as {
        for (slot, c) in buf
            .iter_mut()
            .take(32767)
            .zip(path.to_string_lossy().encode_utf16())
        {
            *slot = c;
        }
    }
    let filter: Vec<_> = "JSON files\0*.json\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let ext: Vec<_> = "json\0".encode_utf16().collect();
    let mut info = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFile: buf.as_mut_ptr(),
        nMaxFile: buf.len() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrDefExt: ext.as_ptr(),
        Flags: OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if save_as.is_some() {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    // All buffers stay alive through the synchronous common dialog.
    let ok = unsafe {
        if save_as.is_some() {
            GetSaveFileNameW(&mut info)
        } else {
            GetOpenFileNameW(&mut info)
        }
    };
    (ok != 0).then(|| {
        PathBuf::from(String::from_utf16_lossy(
            &buf[..buf.iter().position(|v| *v == 0).unwrap_or(buf.len())],
        ))
    })
}
#[cfg(not(windows))]
pub fn choose_json(_: Option<&Path>) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
pub fn message(title: &str, text: &str, question: bool) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let wide = |v: &str| v.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let style = if question {
        MB_YESNOCANCEL | MB_DEFBUTTON3
    } else {
        MB_OK
    };
    // MessageBoxW reads both null-terminated strings synchronously.
    match unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide(title).as_ptr(),
            style | MB_SETFOREGROUND,
        )
    } {
        IDYES | IDOK => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}
#[cfg(not(windows))]
pub fn message(_: &str, text: &str, _: bool) -> Option<bool> {
    eprintln!("{text}");
    None
}
