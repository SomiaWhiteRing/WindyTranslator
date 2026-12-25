use crate::{api, project::*, storage::*};
use aho_corasick::{AhoCorasick, MatchKind};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

pub(super) const HEADERS: [&[&str]; 2] = [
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

// Keep the last bundled version separate from the editable copy. Without a
// baseline we cannot distinguish an older value from a deliberate user edit.
pub fn sync_base(files: &[PathBuf; 2], modules: &Path) -> Result<()> {
    let mut changes = BTreeMap::new();
    for (page, file) in files.iter().enumerate() {
        let name = file.file_name().unwrap();
        let template = modules.join("dict").join(name);
        if !template.try_exists()? {
            continue;
        }
        let snapshot = file.parent().unwrap().join(".templates").join(name);
        let latest = fs::read(template)?;
        if !file.try_exists()? {
            changes.insert(file.clone(), latest.clone());
        } else if snapshot.try_exists()? {
            let previous = fs::read(&snapshot)?;
            if previous == latest {
                continue;
            }
            let mut local = parse(&fs::read(file)?, page)?;
            let old = parse(&previous, page)?;
            let new = parse(&latest, page)?;
            if merge_template(&mut local, &old, &new) {
                changes.insert(file.clone(), csv_data(&local, page)?);
            }
        }
        changes.insert(snapshot, latest);
    }
    commit(changes)
}

fn merge_template(local: &mut Table, old: &Table, new: &Table) -> bool {
    let before: HashMap<_, _> = old.iter().map(|r| (&r[0], r)).collect();
    let after: HashMap<_, _> = new.iter().map(|r| (&r[0], r)).collect();
    let mut changed = false;
    local.retain_mut(|row| {
        let Some(&prev) = before.get(&row[0]) else {
            return true;
        };
        let Some(&next) = after.get(&row[0]) else {
            // Keep a retired term if the user has customized it.
            let customized = row != prev;
            changed |= !customized;
            return customized;
        };
        for ((field, from), to) in row.iter_mut().zip(prev).zip(next) {
            if field == from && from != to {
                field.clone_from(to);
                changed = true;
            }
        }
        true
    });
    let mut seen: HashSet<_> = local.iter().map(|r| r[0].clone()).collect();
    for row in new {
        if !before.contains_key(&row[0]) && seen.insert(row[0].clone()) {
            local.push(row.clone());
            changed = true;
        }
    }
    changed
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
fn merge(rows: &mut Table, extra: Table) {
    let mut names = rows.iter().map(|r| r[0].clone()).collect::<HashSet<_>>();
    rows.extend(
        extra
            .into_iter()
            .filter(|r| !r[0].is_empty() && names.insert(r[0].clone())),
    );
}

fn correct_translations(data: &mut [Table; 2], base: &[Table; 2]) -> Result<()> {
    let translations = base.each_ref().map(|rows| {
        rows.iter()
            .map(|r| (r[0].trim(), r[1].trim()))
            .filter(|(key, value)| !key.is_empty() && !value.is_empty())
            .collect::<HashMap<_, _>>()
    });
    let mut replacements = HashMap::<String, String>::new();
    for (page, rows) in data.iter_mut().enumerate() {
        for row in rows {
            let key = row[0].trim();
            let old = row[1].trim().to_owned();
            if let Some(&name) = translations[page]
                .get(key)
                .or_else(|| translations[1 - page].get(key))
            {
                row[1] = name.to_owned();
            }
            if !old.is_empty() {
                let new = row[1].trim();
                // An old name shared by different targets is ambiguous in prose.
                let target = replacements
                    .entry(old.clone())
                    .or_insert_with(|| new.to_owned());
                if target.as_str() != new {
                    *target = old;
                }
            }
        }
    }
    if replacements.iter().all(|(old, new)| old == new) {
        return Ok(());
    }
    // Match once, protecting longer names (including already corrected ones)
    // from substring replacement. Never rewrite keys, aliases or translations.
    for row in data.iter().flatten() {
        let name = row[1].trim();
        if !name.is_empty() {
            replacements
                .entry(name.to_owned())
                .or_insert_with(|| name.to_owned());
        }
    }
    let (names, values): (Vec<_>, Vec<_>) = replacements.into_iter().unzip();
    let matcher = AhoCorasick::builder()
        .match_kind(MatchKind::LeftmostLongest)
        .build(names)?;
    for (rows, start) in data.iter_mut().zip([5, 3]) {
        for field in rows.iter_mut().flat_map(|row| &mut row[start..]) {
            *field = matcher.replace_all(field, &values);
        }
    }
    Ok(())
}

fn frequent_terms<'a>(p: &Project, terms: Vec<&'a str>) -> Result<HashSet<&'a str>> {
    if terms.is_empty() {
        return Ok(HashSet::new());
    }
    let matcher = AhoCorasick::new(&terms)?;
    let mut counts = vec![0; terms.len()];
    let mut ends = vec![0; terms.len()];
    let mut offset = 0;
    let mut frequent = HashSet::new();
    for file in p.catalog.names(false) {
        let doc = document(&p.catalog, false, file)?;
        for (key, meta) in map(&doc) {
            if !meta["picture_ref"].is_null() {
                continue;
            }
            let text = meta["text_to_translate"].as_str().unwrap_or(key);
            // Count nested terms independently, but not self-overlaps of one term.
            for hit in matcher.find_overlapping_iter(text) {
                let i = hit.pattern().as_usize();
                if counts[i] < 3 && offset + hit.start() >= ends[i] {
                    ends[i] = offset + hit.end();
                    counts[i] += 1;
                    if counts[i] == 3 {
                        frequent.insert(terms[i]);
                    }
                }
            }
            offset += text.len();
        }
    }
    Ok(frequent)
}

pub fn apply(data: &mut [Table; 2], base: &[Table; 2], project: Option<&Project>) -> Result<()> {
    correct_translations(data, base)?;
    let Some(p) = project else {
        return Ok(());
    };
    let mut available: HashSet<_> = data
        .iter()
        .flatten()
        .map(|row| row[0].trim().to_owned())
        .collect();
    let terms = base
        .iter()
        .flatten()
        .map(|row| row[0].trim())
        .filter(|name| !name.is_empty() && !available.contains(*name))
        .collect();
    let frequent = frequent_terms(p, terms)?;
    // Only new aliases need their principal name. Resolve chains regardless
    // of CSV order, leaving orphaned and cyclic aliases out.
    loop {
        let before = available.len();
        for (page, rows) in base.iter().enumerate() {
            for row in rows {
                let name = row[0].trim();
                let parent = row[2].trim();
                if frequent.contains(name)
                    && (page != 0 || parent.is_empty() || available.contains(parent))
                    && available.insert(name.to_owned())
                {
                    data[page].push(row.clone());
                }
            }
        }
        if before == available.len() {
            return Ok(());
        }
    }
}

pub fn generate(p: &Project, config: &Value, base: Option<&[Table; 2]>) -> Result<()> {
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
    if let Some(base) = base {
        apply(&mut data, base, Some(p))?;
        store(&files, &data)?;
    }
    Ok(())
}
