use crate::{api, project::*, storage::*};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

const HEADERS: [&[&str]; 2] = [
    &[
        "原文",
        "译文",
        "对应原名",
        "性别",
        "年龄",
        "性格",
        "口吻",
        "描述",
    ],
    &["原文", "译文", "类别", "描述"],
];
pub fn paths(cfg: &Value, dir: &Path, base: bool) -> Result<[PathBuf; 2]> {
    let w = &cfg["world_dict_config"];
    if base {
        Ok([
            dir.join("dict/base_character_dictionary.csv"),
            dir.join("dict/base_entity_dictionary.csv"),
        ])
    } else {
        Ok([
            child(dir, s(&w["character_dict_filename"]))?,
            child(dir, s(&w["entity_dict_filename"]))?,
        ])
    }
}
pub type Table = Vec<Vec<String>>;
fn parse(bytes: &[u8], page: usize) -> Result<Table> {
    let mut rows = vec![];
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(bytes);
    for record in reader.records() {
        let rec = record?;
        if rec.is_empty() || rec.get(0) == Some("原文") {
            continue;
        }
        let mut row: Vec<String> = rec.iter().map(str::to_owned).collect();
        row.resize(HEADERS[page].len(), String::new());
        rows.push(row);
    }
    Ok(rows)
}
fn csv_data(rows: &Table, page: usize) -> Result<Vec<u8>> {
    let mut out = csv::WriterBuilder::new()
        .quote_style(csv::QuoteStyle::Always)
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![0xef, 0xbb, 0xbf]);
    out.write_record(HEADERS[page])?;
    for row in rows {
        out.write_record(row)?;
    }
    Ok(out.into_inner()?)
}
pub fn load(files: &[PathBuf; 2]) -> Result<[Table; 2]> {
    let mut data = [vec![], vec![]];
    for (i, f) in files.iter().enumerate() {
        if f.is_file() {
            data[i] = parse(&fs::read(f)?, i)?;
        }
    }
    Ok(data)
}
pub fn store(files: &[PathBuf; 2], data: &[Table; 2]) -> Result<()> {
    let mut changes = BTreeMap::new();
    for (i, rows) in data.iter().enumerate() {
        changes.insert(files[i].clone(), csv_data(rows, i)?);
    }
    commit(changes)
}
pub fn open(files: &[PathBuf; 2], title: &str, base: bool) -> Result<Value> {
    let data = load(files)?;
    Ok(json!({"event":"dictionary","title":title,"base":base,"headers":HEADERS,"tables":data}))
}
pub fn merge(rows: &mut Table, extra: Table) {
    let mut names = rows.iter().map(|r| r[0].clone()).collect::<HashSet<_>>();
    rows.extend(
        extra
            .into_iter()
            .filter(|r| !r[0].is_empty() && names.insert(r[0].clone())),
    );
}
pub fn generate(p: &Project, config: &Value) -> Result<()> {
    let _lock = p.paths.lock()?;
    let files = paths(config, &p.paths.work, false)?;
    let mut data = load(&files)?;
    let cfg = &config["world_dict_config"];
    let client = api::agent(120);
    let mut blocks = vec![];
    let mut block = String::new();
    for name in p.catalog.names(false) {
        let doc = document(&p.catalog, false, name)?;
        for (_, m) in map(&doc) {
            if !m["picture_ref"].is_null() {
                continue;
            }
            block.push_str(&format!(
                "[MARKER: {}] [FACE: {}] {}\n",
                s(&m["original_marker"]),
                s(&m["speaker_id"]),
                s(&m["text_to_translate"])
            ));
            if block.len() > 32000 {
                blocks.push(std::mem::take(&mut block));
            }
        }
    }
    if !block.is_empty() {
        blocks.push(block);
    }
    ensure!(!blocks.is_empty(), "未找到游戏文本");
    for (i, key) in ["character_prompt_template", "entity_prompt_template"]
        .iter()
        .enumerate()
    {
        for block in &blocks {
            let prompt = s(&cfg[key])
                .replace(
                    "{character_reference_csv_content}",
                    std::str::from_utf8(&csv_data(&data[0], 0)?)?,
                )
                .replace("{game_text}", block);
            let raw = api::chat(&client, cfg, "", &prompt)?;
            let rows = parse(api::stripped(&raw).as_bytes(), i).context("字典 CSV 无效")?;
            merge(&mut data[i], rows);
            store(&files, &data)?;
        }
    }
    Ok(())
}
