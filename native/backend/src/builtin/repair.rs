use super::*;
use crate::{project::commit, scripts};
use encoding_rs::{GBK, SHIFT_JIS};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn category(path: &Path, marker: &str) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let tag = marker.to_ascii_lowercase();
    let numeric = !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_digit());
    Some(match name.as_str() {
        "maptree.txt" if tag == "name" => "地图名称",
        "switches.txt" if numeric => "开关名称",
        "variables.txt" if numeric => "变量名称",
        "troops.txt" if tag == "troopname" => "敌群名称",
        _ if tag == "commoneventname" && path.iter().any(|p| p.eq_ignore_ascii_case("commons")) => {
            "公共事件名称"
        }
        _ if tag == "eventname"
            && path.components().count() == 1
            && name
                .strip_prefix("map")
                .and_then(|t| t.strip_suffix(".txt"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|v| v.is_ascii_digit())) =>
        {
            "地图事件名称"
        }
        _ => return None,
    })
}
fn gbk(value: &str) -> Vec<u8> {
    let (bytes, _, bad) = GBK.encode(value);
    if !bad {
        return bytes.into_owned();
    }
    let mut raw = vec![];
    for ch in value.chars() {
        let mut buf = [0; 4];
        let (v, _, loss) = GBK.encode(ch.encode_utf8(&mut buf));
        if loss {
            raw.push(b'?')
        } else {
            raw.extend_from_slice(&v)
        }
    }
    raw
}
// Python's CP932 decoder consumes only the lead byte on a malformed pair.
// WHATWG Shift_JIS may consume both, losing a valid next character.
fn cp932(raw: &[u8]) -> (String, bool) {
    if let Some(text) = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(raw) {
        return (text.into_owned(), false);
    }
    let mut text = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut bad = false;
    while let Some((&first, tail)) = rest.split_first() {
        rest = tail;
        match first {
            0..=0x80 => text.push(first as char),
            0xa0 => text.push('\u{f8f0}'),
            0xa1..=0xdf => text.push(char::from_u32(0xff61 + u32::from(first - 0xa1)).unwrap()),
            0xfd..=0xff => text.push(char::from_u32(0xf8f1 + u32::from(first - 0xfd)).unwrap()),
            _ => {
                if let Some((&second, remaining)) = tail.split_first() {
                    if let Some(pair) = SHIFT_JIS
                        .decode_without_bom_handling_and_without_replacement(&[first, second])
                    {
                        text.push_str(&pair);
                        rest = remaining;
                        continue;
                    }
                }
                text.push('\u{fffd}');
                bad = true;
            }
        }
    }
    (text, bad)
}
fn kana(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}'))
}
fn scan(
    dir: &Path,
) -> Result<(
    BTreeMap<PathBuf, String>,
    BTreeMap<&'static str, usize>,
    usize,
)> {
    let mut scripts = BTreeMap::new();
    let mut counts = BTreeMap::new();
    let mut losses = 0;
    let mut confirmed = false;
    for path in scripts::files(dir)? {
        let rel = path.strip_prefix(dir)?;
        let src = fs::read_to_string(&path)?;
        let mut edited = String::new();
        let mut field = None;
        for line in src.split_inclusive('\n') {
            let text = line.trim_end_matches(['\r', '\n']);
            if let Some(kind) = field.take().filter(|_| !text.is_empty()) {
                let raw = gbk(text);
                let (fixed, bad) = cp932(&raw);
                if !bad
                    && !kana(text)
                    && !text.contains('\u{fffd}')
                    && kana(&fixed)
                    && !GBK.encode(text).2
                {
                    confirmed = true;
                }
                if bad || gbk(&fixed) != raw {
                    losses += 1
                }
                *counts.entry(kind).or_default() += 1;
                edited.push_str(&fixed);
                edited.push_str(&line[text.len()..]);
            } else {
                // Match the old tool's ^#...# scope, including its treatment of BOMs.
                if let Some((marker, _)) = text.strip_prefix('#').and_then(|s| s.split_once('#')) {
                    field = category(rel, marker);
                }
                edited.push_str(line);
            }
        }
        if edited != src {
            scripts.insert(path, edited);
        }
    }
    if !confirmed {
        counts.clear();
    }
    Ok((scripts, counts, losses))
}
pub fn run(game: &Path, rewriter: &Path, player: &Path) -> Result<()> {
    ensure!(
        game.join("RPG_RT.lmt").is_file() && game.join("RPG_RT.ldb").is_file(),
        "当前项目缺少 RPG_RT.lmt 或 RPG_RT.ldb。"
    );
    println!("正在由魔改版 EasyRPG 检测当前编码（跳过 RPG_RT.ini）...");
    let encoding = engine::detect_with_player(game, player)?;
    println!("正文编码判定：EasyRPG 返回 {encoding}。");
    if encoding != "936" {
        println!("没有需要修正的内部字段。");
        return Ok(());
    }
    let temp = tempfile::Builder::new()
        .prefix(".database_name_repair_")
        .tempdir_in(game.parent().context("游戏目录无父目录")?)?;
    let stage = temp.path();
    let mut originals = BTreeMap::new();
    for item in fs::read_dir(game)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_lowercase();
        if item.file_type()?.is_file()
            && (matches!(name.as_str(), "rpg_rt.ldb" | "rpg_rt.lmt")
                || name.starts_with("map") && name.ends_with(".lmu"))
        {
            let target = stage.join(item.file_name());
            fs::copy(item.path(), &target)?;
            originals.insert(item.path(), Sha256::digest(fs::read(target)?));
        }
    }
    for folder in ["Title", "System", "Music", "Sound"] {
        if game.join(folder).is_dir() {
            scripts::copy_tree(&game.join(folder), &stage.join(folder))?;
        }
    }
    println!("正在按 936 导出内部字段...");
    engine::run_rewriter(
        rewriter,
        stage,
        &[
            "-export",
            "-readcode",
            "936",
            "-filereadcode",
            "936",
            "-miscreadcode",
            "936",
            "-mapnames",
            "Y",
            "-mapeventnames",
            "Y",
            "-switchnames",
            "Y",
            "-variablenames",
            "Y",
            "-commoneventnames",
            "Y",
            "-troopnames",
            "Y",
        ],
        false,
    )?;
    let scripts = stage.join("StringScripts");
    ensure!(scripts.is_dir(), "RPGRewriter 未生成 StringScripts。");
    let (changes, counts, losses) = scan(&scripts)?;
    let count: usize = counts.values().sum();
    if count == 0 {
        println!("没有需要修正的内部字段。");
        return Ok(());
    }
    println!(
        "可修正字段：{}",
        counts
            .iter()
            .map(|(k, n)| format!("{k} {n} 条"))
            .collect::<Vec<_>>()
            .join("；")
    );
    if losses > 0 {
        println!("其中 {losses} 条包含无法用 CP936 表示的字符，写入后可能变为问号。");
    }
    if !confirm(
        "确认修正",
        &format!(
            "将有{count}条内部字段的名称被改写，此操作不可逆且可能会令特殊符号变为问号，是否继续？"
        ),
    ) {
        println!("已取消修正。");
        return Ok(());
    }
    for (path, text) in changes {
        fs::write(path, text)?;
    }
    println!("正在导入修正后的内部字段...");
    engine::run_rewriter(
        rewriter,
        stage,
        &[
            "-import",
            "-readcode",
            "936",
            "-filereadcode",
            "936",
            "-miscreadcode",
            "936",
            "-writecode",
            "936",
            "-filewritecode",
            "936",
            "-miscwritecode",
            "936",
            "-nolimit",
            "1",
        ],
        false,
    )?;
    let mut update = BTreeMap::new();
    for (path, hash) in originals {
        ensure!(
            Sha256::digest(fs::read(&path)?) == hash,
            "扫描后项目文件已变化，已取消覆盖: {}",
            path.display()
        );
        let bytes = fs::read(stage.join(path.file_name().unwrap()))?;
        ensure!(!bytes.is_empty(), "临时文件为空");
        if Sha256::digest(&bytes) != hash {
            update.insert(path, bytes);
        }
    }
    ensure!(!update.is_empty(), "导入未生成可写回的修正文件。");
    let names = update
        .keys()
        .map(|p| p.file_name().unwrap().to_string_lossy())
        .collect::<Vec<_>>()
        .join("、");
    commit(update)?;
    println!("已改写 {count} 条内部字段。\n已直接覆盖：{names}");
    Ok(())
}
