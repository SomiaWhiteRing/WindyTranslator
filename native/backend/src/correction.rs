//! Source corrections are staged until Save. A replaced picture ID is retired
//! across every script reference. Its old translation is retained as a draft.
use super::*;
use crate::raster::{self, Raster};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
pub type Regions = BTreeMap<String, Value>;
pub fn original(p: &Project, file: &str) -> Regions {
    p.album
        .grouped
        .get(file)
        .into_iter()
        .flatten()
        .map(|k| (k.clone(), p.album.layout["assets"][k].clone()))
        .collect()
}
fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && a[1] < b[3] && b[0] < a[2] && b[1] < a[3]
}
pub fn change(
    p: &Project,
    file: &str,
    regions: &Regions,
    op: &str,
    keys: &[String],
    area: Option<[i32; 4]>,
    text: &str,
    cursor: usize,
    modules: &Path,
) -> Result<Regions> {
    let mut result = regions.clone();
    let img = Raster::read(&raster::path(p, file, false)?)?;
    let mut add = vec![];
    let bounds = |key: &String| -> Result<_> {
        Ok(crate::photos::bounds(
            regions.get(key).context("请先选择文字")?,
        ))
    };
    match op {
        "add" => {
            let b = area.context("请先框选文字")?;
            if text.trim().is_empty() {
                let detected = recognition::recognize_scoped(
                    &img,
                    file,
                    modules,
                    p.album.records[file]["local_scan"]
                        .as_bool()
                        .unwrap_or(false),
                )?;
                add.extend(
                    detected
                        .into_iter()
                        .filter(|r| overlap(crate::photos::bounds(r), b)),
                );
                ensure!(!add.is_empty(), "请核对原文");
            } else {
                add.push(recognition::region(&img, file, b, text)?);
            }
        }
        "correct" => {
            let k = keys.first().context("请先选择文字")?;
            let mut row = result.remove(k).context("请先选择文字")?;
            let old = s(&row["text"]);
            ensure!(
                !text.trim().is_empty()
                    && old
                        .lines()
                        .map(|l| l.chars().count())
                        .eq(text.lines().map(|l| l.chars().count())),
                "请保持字数、行数和图案占位符不变。分组有误可拆分或合并"
            );
            ensure!(
                old == raster::strip_colors(old) && row.get("inline_art").is_none(),
                "该文字含有颜色或图案标记，请保留原有样式"
            );
            if old == text {
                return Ok(regions.clone());
            }
            row["text"] = text.into();
            add.push(row);
        }
        "remove" => {
            for k in keys {
                result.remove(k);
            }
        }
        "merge" => {
            ensure!(keys.len() >= 2, "请至少选择两项");
            ensure!(
                !keys
                    .iter()
                    .any(|k| regions.get(k).is_some_and(|v| v["exact_local"] == true)),
                "不能合并已验证独立底纹的自动文字框；请分别校对原文"
            );
            let mut b = bounds(&keys[0])?;
            let mut merged = String::new();
            for k in keys {
                let c = bounds(k)?;
                b = [
                    b[0].min(c[0]),
                    b[1].min(c[1]),
                    b[2].max(c[2]),
                    b[3].max(c[3]),
                ];
                let r = result.remove(k).unwrap();
                merged.push_str(&raster::strip_colors(s(&r["text"])));
            }
            add.push(recognition::region(&img, file, b, &merged)?);
        }
        "split" => {
            let k = keys.first().context("请先选择文字")?;
            ensure!(
                !regions.get(k).is_some_and(|v| v["exact_local"] == true),
                "不能拆分已验证独立底纹的自动文字框；请保留完整源框并校对原文"
            );
            let [l, t, r, b] = bounds(k)?;
            ensure!(
                cursor > 0 && cursor < text.len() && text.is_char_boundary(cursor),
                "请指定拆分位置"
            );
            let (left, right) = text.split_at(cursor);
            let source = result.remove(k).unwrap();
            let width: i32 = list(&source["advances"][0])
                .iter()
                .take(left.chars().count())
                .map(raster::num)
                .sum();
            let mid = l + width * raster::num(&source["scale"]).max(1);
            ensure!(mid > l && mid < r, "请核对拆分位置");
            add.push(recognition::region(&img, file, [l, t, mid, b], left)?);
            add.push(recognition::region(&img, file, [mid, t, r, b], right)?);
        }
        "rescan" | "reset" => {
            add = recognition::recognize_scoped(
                &img,
                file,
                modules,
                p.album.records[file]["local_scan"]
                    .as_bool()
                    .unwrap_or(false),
            )?;
            ensure!(!add.is_empty(), "未识别到文字");
            result.clear();
        }
        _ => bail!("无效的校正操作"),
    }
    let prefix = URL_SAFE_NO_PAD.encode(file);
    let mut i = p.album.decisions[file]["next"].as_u64().unwrap_or(0);
    for row in add {
        let area = crate::photos::bounds(&row);
        ensure!(
            !result
                .values()
                .any(|r| overlap(area, crate::photos::bounds(r))),
            "文字框重叠"
        );
        for b in list(&p.album.decisions[file]["protected"]) {
            ensure!(
                !overlap(area, serde_json::from_value(b.clone())?),
                "原文触及保护区"
            );
        }
        loop {
            let key = format!("{prefix}_{i}");
            i += 1;
            if !regions.contains_key(&key)
                && !result.contains_key(&key)
                && p.album.layout["assets"].get(&key).is_none()
            {
                result.insert(key, row);
                break;
            }
        }
    }
    Ok(result)
}
pub fn publish(p: &Project, name: &str, regions: &Regions) -> Result<()> {
    let _lock = p.paths.lock()?;
    let old = original(p, name);
    let retired: BTreeSet<_> = old
        .keys()
        .filter(|k| !regions.contains_key(*k))
        .cloned()
        .collect();
    let mut added: Vec<_> = regions
        .iter()
        .filter(|(k, _)| !old.contains_key(*k))
        .collect();
    if retired.is_empty() && added.is_empty() {
        return Ok(());
    }
    added.sort_by_key(|(_, r)| (raster::num(&r["y"]), raster::num(&r["x"])));
    let mut package = p.album.layout.clone();
    let mut decisions = p.album.decisions.clone();
    let mut placements = p.album.placements.clone();
    let mut files = BTreeSet::new();
    let mut results = object(&p.paths.output)?;
    let mut source = object(&p.paths.source)?;
    let mut record = decisions[name].clone();
    let mut base = json!({});
    for key in ["source", "grid", "frames", "numbers"] {
        if let Some(v) = p.album.records[name].get(key) {
            base[key] = v.clone();
        }
    }
    record["base"] = base;
    record["edited"] = true.into();
    for id in old.keys() {
        for (file, key) in p.catalog.references(id)? {
            files.insert(file.to_owned());
            if retired.contains(id) {
                if let Some(v) = results
                    .get_mut(file)
                    .and_then(Value::as_object_mut)
                    .and_then(|r| r.remove(key))
                {
                    record["drafts"][id] = json!([old[id]["text"], v["text"]]);
                }
                source[file]
                    .as_object_mut()
                    .context("无效的脚本记录")?
                    .remove(key);
            }
        }
    }
    for id in &retired {
        package["assets"].as_object_mut().unwrap().remove(id);
        placements.as_object_mut().unwrap().remove(id);
    }
    let mut blocks = String::new();
    for (id, r) in &added {
        package["assets"][id] = (*r).clone();
        let text = s(&r["text"]);
        blocks += &format!(
            "#PictureText# {} {id}\n{text}\n##\n",
            text.matches('\n').count() + 1
        );
        if let Some(idx) = id.rsplit('_').next().and_then(|k| k.parse::<u64>().ok()) {
            record["next"] = (idx + 1).max(record["next"].as_u64().unwrap_or(0)).into();
        }
    }
    record["awaiting"] = added
        .iter()
        .map(|(k, _)| Value::from(k.to_string()))
        .collect();
    decisions[name] = record;
    package["picture_types"][name] = "complex".into();
    let mut changes = BTreeMap::new();
    let origin = p.paths.game.join("StringScripts_Origin");
    ensure!(origin.is_dir(), "缺少原始脚本");
    if files.is_empty() {
        files.insert(format!(
            "PictureText/Manual/{}.txt",
            URL_SAFE_NO_PAD.encode(name)
        ));
    }
    let mut owners = BTreeMap::new();
    let mut occurrence_files: Option<BTreeSet<String>> = None;
    for id in old.keys() {
        let refs = p
            .catalog
            .references(id)?
            .into_iter()
            .map(|(n, _)| n.to_owned())
            .collect::<BTreeSet<_>>();
        if let Some(current) = &occurrence_files {
            ensure!(current == &refs, "同一图片的文字引用范围不同，不能合并写回");
        }
        occurrence_files = Some(refs);
    }
    for file in files {
        for dir in [&origin, &p.paths.scripts] {
            let path = child(dir, &file)?;
            let raw = if path.is_file() {
                fs::read_to_string(&path)?
            } else {
                String::new()
            };
            let text = raw.trim_start_matches('\u{feff}');
            let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let mut next = if raw.len() != text.len() {
                "\u{feff}".to_string()
            } else {
                String::new()
            };
            let mut last = 0;
            let mut inserted = false;
            for b in scripts::parse(text, false)? {
                let Some(id) = b.picture else { continue };
                if !old.contains_key(id) {
                    continue;
                }
                next += &text[last..b.span.start];
                if !inserted {
                    next += &blocks.replace('\n', nl);
                    inserted = true;
                }
                if !retired.contains(id) {
                    next += &text[b.span.clone()];
                }
                last = b.span.end;
            }
            next += &text[last..];
            if !inserted {
                ensure!(old.is_empty(), "原始脚本与图片引用不一致");
                next += &blocks.replace('\n', nl);
            }
            if dir == &origin {
                let mut rows = serde_json::Map::new();
                for (i, b) in scripts::parse(next.trim_start_matches('\u{feff}'), false)?
                    .into_iter()
                    .enumerate()
                {
                    let row = rows.entry(&b.key).or_insert_with(|| {
                        let mut prev = source[&file][&b.key].clone();
                        if let Some(obj) = prev.as_object_mut() {
                            obj.remove("source_positions");
                        }
                        prev
                    });
                    if let Some(id) = b.picture {
                        if regions.contains_key(id) {
                            if row.is_null() {
                                *row = json!({"text_to_translate":b.text,"original_marker":"PictureText","speaker_id":"NARRATION","picture_id":id});
                            }
                            row["picture_type"] = "complex".into();
                            if !old.contains_key(id) {
                                if let Some(owner) = owners.get(id) {
                                    row["picture_ref"] = Value::clone(owner);
                                } else {
                                    owners.insert(id.to_owned(), json!([file, b.key]));
                                }
                            }
                        }
                    }
                    if !row.is_null() {
                        let indices = row
                            .as_object_mut()
                            .context("无效译项")?
                            .entry("source_positions")
                            .or_insert(json!([]));
                        indices.as_array_mut().unwrap().push(i.into());
                    }
                }
                rows.retain(|_, r| r.is_object());
                for (k, v) in map(&source[&file]) {
                    if !rows.contains_key(k) {
                        rows.insert(k.clone(), v.clone());
                    }
                }
                source[&file] = rows.into();
            }
            changes.insert(path, next.into_bytes());
        }
    }
    for dir in [&origin, &p.paths.scripts] {
        let folder = dir.join("PictureText");
        changes.insert(folder.join("layout.json"), serde_json::to_vec(&package)?);
        changes.insert(
            folder.join("blocks.json"),
            serde_json::to_vec(&recognition::blocks(&package))?,
        );
        changes.insert(
            folder.join("placements.json"),
            serde_json::to_vec(&placements)?,
        );
    }
    changes.insert(
        p.paths.pictures.join("decisions.json"),
        serde_json::to_vec(&decisions)?,
    );
    changes.insert(p.paths.source.clone(), serde_json::to_vec_pretty(&source)?);
    if p.paths.output.exists() {
        changes.insert(p.paths.output.clone(), serde_json::to_vec_pretty(&results)?);
    }
    commit(changes)
}
