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

fn chunks(text: &str, limit: usize, overlap: usize) -> Vec<&str> {
    let mut parts = vec![];
    let mut left = text;
    while let Some((end, _)) = left.char_indices().nth(limit) {
        let end = left[..end].rfind('\n').map(|p| p + 1).unwrap_or(end);
        let block = &left[..end];
        parts.push(block);
        let tail = block
            .trim_end_matches('\n')
            .rmatch_indices('\n')
            .nth(overlap.saturating_sub(1))
            .map(|(i, _)| i + 1);
        left = &left[if overlap > 0 {
            tail.filter(|i| *i >= end / 2).unwrap_or(end)
        } else {
            end
        }..];
    }
    if !left.is_empty() {
        parts.push(left)
    }
    parts
}

fn retryable_dictionary_error(e: &anyhow::Error) -> bool {
    e.downcast_ref::<api::ChatStatus>()
        .is_some_and(|r| !r.quota && matches!(r.status, 408 | 429 | 500..=599))
}
struct LeafRows<'a> {
    block: &'a str,
    depth: usize,
    result: Result<Table>,
}
fn split_context(block: &str) -> Option<(&str, &str)> {
    // Match the old whole-line bisection, never cut a record in half.
    let boundaries = block
        .match_indices('\n')
        .map(|(i, _)| i + 1)
        .filter(|i| *i < block.len())
        .collect::<Vec<_>>();
    let lines = boundaries.len() + 1;
    if lines < 2 {
        return None;
    }
    Some(block.split_at(boundaries[lines / 2 - 1]))
}
fn request_rows<'a>(
    client: &ureq::Agent,
    cfg: &Value,
    page: usize,
    template: &str,
    block: &'a str,
    retries: usize,
    depth: usize,
) -> Vec<LeafRows<'a>> {
    let leaf = |result| {
        vec![LeafRows {
            block,
            depth,
            result,
        }]
    };
    let prompt = template.replace("{game_text}", block);
    for attempt in 0..=retries {
        let raw = match api::chat(client, cfg, "", &prompt) {
            Ok(raw) => raw,
            Err(e) => {
                if e.downcast_ref::<api::ChatStatus>()
                    .is_some_and(|r| r.context_limit)
                    && depth < 5
                {
                    if let Some((left, right)) = split_context(block) {
                        return [left, right]
                            .into_iter()
                            .flat_map(|child| {
                                request_rows(client, cfg, page, template, child, retries, depth + 1)
                            })
                            .collect();
                    }
                }
                if attempt == retries || !retryable_dictionary_error(&e) {
                    return leaf(Err(e));
                }
                std::thread::sleep(std::time::Duration::from_secs(1 << attempt.min(3)));
                continue;
            }
        };
        let parsed = (|| -> Result<Table> {
            // Editor files may have legacy short rows. Generated CSV must follow the prompt.
            let mut csv = csv::ReaderBuilder::new()
                .has_headers(false)
                .flexible(true)
                .trim(csv::Trim::All)
                .from_reader(api::stripped(&raw).as_bytes());
            let mut rows = vec![];
            for rec in csv.records() {
                let rec = rec.context("字典 CSV 无效")?;
                if rec.len() == HEADERS[page].len() && !matches!(&rec[0], "" | "原文") {
                    rows.push(rec.iter().map(str::to_owned).collect())
                }
            }
            Ok(rows)
        })();
        return leaf(parsed);
    }
    unreachable!()
}

pub fn generate(
    p: &Project,
    config: &Value,
    base: Option<&[Table; 2]>,
    modules: &Path,
) -> Result<()> {
    use rayon::prelude::*;
    let _lock = p.paths.lock()?;
    let files = paths(config, &p.paths.work, false)?;
    let mut data = load(&files)?;
    let cfg = &config["world_dict_config"];
    let client = api::agent(120);
    let defaults = defaults_for(p, modules)?;
    let opts = &cfg["dict_pipeline"];
    let num = |k: &str, d: usize| opts[k].as_u64().map(|v| v as usize).unwrap_or(d);
    let max = num("max_prompt_chars", 500000).max(256);
    let overlap = num("chunk_overlap_lines", 10);
    let mut text = String::new();
    let mut any = false;
    for name in p.catalog.names(false) {
        let doc = document(&p.catalog, false, name)?;
        for (key, m) in map(&doc) {
            if !m["picture_ref"].is_null() || m["original_marker"] == "WOLFLogic" {
                continue;
            }
            let v = s(&m["text_to_translate"]);
            if v.trim().is_empty() {
                continue;
            }
            any = true;
            if defaults.contains_key(key) || defaults.contains_key(v) {
                continue;
            }
            text.push_str(&format!(
                "[MARKER: {}] [FACE: {}] {}\n",
                s(&m["original_marker"]),
                s(&m["speaker_id"]),
                v
            ));
        }
    }
    ensure!(any, "未找到游戏文本");
    for (page, key) in ["character_prompt_template", "entity_prompt_template"]
        .iter()
        .enumerate()
    {
        if text.is_empty() {
            break;
        }
        let raw = csv_data(&data[0], 0)?;
        let mut reference = std::str::from_utf8(&raw)?.trim_start_matches('\u{feff}');
        if let Some((idx, _)) = reference
            .char_indices()
            .nth(num("max_reference_chars", 120000).min(max / 3))
        {
            reference = &reference[..reference[..idx].rfind('\n').unwrap_or(0)];
        }
        let template = s(&cfg[key]).replace("{character_reference_csv_content}", reference);
        let blocks = chunks(
            &text,
            max.saturating_sub(template.chars().count()).max(128),
            overlap,
        );
        let parallel = num("chunk_concurrency", 3).clamp(1, 32).min(blocks.len());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(parallel)
            .build()?;
        let nested: Vec<_> = pool.install(|| {
            blocks
                .par_iter()
                .map(|&block| {
                    request_rows(
                        &client,
                        cfg,
                        page,
                        &template,
                        block,
                        num("max_retries_per_chunk", 3).min(8),
                        0,
                    )
                })
                .collect()
        });
        let mut results = nested.into_iter().flatten().collect::<Vec<_>>();
        for _ in 0..num("failed_chunk_retry_rounds", 1).min(4) {
            let mut recovered = vec![];
            for leaf in results {
                // Retry only failed leaves. Preserve their source order and
                // retain every successful sibling without another paid call.
                if leaf.result.as_ref().is_err_and(retryable_dictionary_error) {
                    recovered.extend(request_rows(
                        &client,
                        cfg,
                        page,
                        &template,
                        leaf.block,
                        num("max_retries_per_chunk", 3).min(8),
                        leaf.depth,
                    ));
                } else {
                    recovered.push(leaf)
                }
            }
            results = recovered;
        }
        let mut best = indexmap::IndexMap::<String, Vec<String>>::new();
        let score = |r: &Vec<String>| {
            (
                r.iter().filter(|v| !v.is_empty()).count(),
                r.iter().map(|v| v.chars().count()).sum::<usize>(),
            )
        };
        let partial =
            opts["allow_partial_results"] != false && results.iter().any(|r| r.result.is_ok());
        let chunked = blocks.len() > 1 || results.iter().any(|r| r.depth > 0);
        for leaf in results {
            if partial && leaf.result.is_err() {
                continue;
            }
            for row in leaf.result? {
                let term = &row[0];
                if chunked
                    && (term.chars().count() < 2
                        || term.starts_with('[') && term.ends_with(']')
                        || text
                            .matches(term)
                            .take(num("min_term_frequency", 2))
                            .count()
                            < num("min_term_frequency", 2))
                {
                    continue;
                }
                let key = fold(term);
                if best.get(&key).is_none_or(|prev| score(&row) > score(prev)) {
                    best.insert(key, row);
                }
            }
        }
        merge(&mut data[page], best.into_values().collect());
        store(&files, &data)?;
    }
    if let Some(base) = base {
        apply(&mut data, base, Some(p))?
    }
    store(&files, &data)
}
pub(super) fn defaults_for(p: &Project, modules: &Path) -> Result<HashMap<String, String>> {
    let path = modules.join("dict/default_database_dictionary.csv");
    if p.paths.engine == Engine::Wolf || !path.is_file() {
        return Ok(HashMap::new());
    }
    Ok(parse(&fs::read(path)?, 1)?
        .into_iter()
        .filter(|r| !r[0].trim().is_empty())
        .map(|r| (r[0].trim().to_owned(), r[1].trim().to_owned()))
        .collect())
}
