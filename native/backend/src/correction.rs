//! Source corrections are staged until Save. A replaced picture ID is retired
//! across every script reference. Its old translation is retained as a draft.
use super::*;
use crate::picture_migration::{pipeline, render::FieldRecord};
use crate::raster;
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
    let mut add = vec![];
    let bounds = |key: &String| -> Result<_> {
        Ok(crate::photos::bounds(
            regions.get(key).context("请先选择文字")?,
        ))
    };
    match op {
        "add" => {
            let b = area.context("请先框选文字")?;
            add.extend(pipeline::manual_rows(
                p,
                file,
                modules,
                Some(b),
                &raster::strip_colors(text),
            )?);
        }
        "correct" => {
            let k = keys.first().context("请先选择文字")?;
            let row = result.get(k).context("请先选择文字")?;
            let old = s(&row["text"]);
            ensure!(!text.trim().is_empty(), "请输入已核对的原文");
            if old == text {
                return Ok(regions.clone());
            }
            let b = bounds(k)?;
            match pipeline::manual_rows(p, file, modules, Some(b), &raster::strip_colors(text)) {
                Ok(rows) => add.extend(rows),
                Err(_) => {
                    // Explicit human reading correction of an existing certified
                    // source field. Do not fabricate a different glyph mask.
                    let mut changed = row.clone();
                    ensure!(
                        changed["recognition_schema"] == pipeline::SCHEMA,
                        "旧布局不能人工覆写"
                    );
                    let mut proof: FieldRecord =
                        serde_json::from_value(changed["evidence"].clone())
                            .context("缺少原位证据")?;
                    // Validate the pre-existing field against the *actual*
                    // immutable original, frame, roles and current protection.
                    let conf = object(&p.paths.settings())?;
                    let code = s(&conf["game_paths"][&p.paths.key]["source_encoding"]);
                    ensure!(!code.is_empty() && code != "auto", "缺少源编码");
                    let mut original = raster::Raster::read(&raster::path(p, file, false)?)?;
                    let mut glyphs = raster::Glyphs::new(&p.paths, modules, code, "");
                    let guards = raster::guard_boxes(p, file, k)?;
                    original.draw_guarded(
                        row,
                        old,
                        &Value::Null,
                        &mut glyphs,
                        true,
                        false,
                        &guards,
                    )?;
                    crate::picture_migration::render::override_source_label(&mut proof, text)?;
                    changed["evidence"] = serde_json::to_value(proof)?;
                    changed["text"] = text.into();
                    changed["recognition_origin"] = "manual-label".into();
                    add.push(changed);
                }
            }
            result.remove(k);
        }
        "remove" => {
            for k in keys {
                result.remove(k);
            }
        }
        "merge" => {
            ensure!(keys.len() >= 2, "请至少选择两项");
            let mut rows = keys
                .iter()
                .map(|k| result.get(k).cloned().context("请先选择文字"))
                .collect::<Result<Vec<_>>>()?;
            rows.sort_by_key(|r| {
                let b = crate::photos::bounds(r);
                (b[1], b[0])
            });
            let mut b = crate::photos::bounds(&rows[0]);
            let mut merged = String::new();
            let mut previous = None;
            for row in rows {
                let c = crate::photos::bounds(&row);
                if previous.is_some_and(|y: i32| y.abs_diff(c[1]) > 2) {
                    merged.push('\n')
                }
                merged.push_str(&raster::strip_colors(s(&row["text"])));
                previous = Some(c[1]);
                b = [
                    b[0].min(c[0]),
                    b[1].min(c[1]),
                    b[2].max(c[2]),
                    b[3].max(c[3]),
                ];
            }
            add.extend(pipeline::manual_rows(p, file, modules, Some(b), &merged)?);
            ensure!(add.len() == 1, "两项没有共同的独立文字字段证据");
            for k in keys {
                result.remove(k);
            }
        }
        "split" => {
            let k = keys.first().context("请先选择文字")?;
            let row = result.get(k).context("请先选择文字")?;
            let [l, t, r, b] = bounds(k)?;
            ensure!(
                cursor > 0 && cursor < text.len() && text.is_char_boundary(cursor),
                "请指定拆分位置"
            );
            let (left, right) = text.split_at(cursor);
            let (left, right) = (raster::strip_colors(left), raster::strip_colors(right));
            let proof: FieldRecord =
                serde_json::from_value(row["evidence"].clone()).context("缺少原位字格证据")?;
            let tr = proof.transform;
            let (a, z) = if proof.lines.len() == 1 {
                let line = &proof.lines[0];
                let n = left.chars().count();
                ensure!(
                    n > 0 && n < line.advances.len() && !left.contains(['⟦', '⟧']),
                    "请在完整字格/图案边界拆分"
                );
                let x = line.origin
                    + line
                        .advances
                        .iter()
                        .take(n)
                        .map(|&v| i32::from(v))
                        .sum::<i32>();
                ensure!(x >= 0, "拆分超出原位");
                let mid = i32::try_from(tr.origin_x + x as usize * tr.scale)?;
                ensure!(mid > l && mid < r, "请核对拆分处的原字格");
                ([l, t, mid, b], [mid, t, r, b])
            } else {
                let n = left.trim_end_matches('\n').lines().count();
                ensure!(
                    n > 0
                        && n < proof.lines.len()
                        && (left.ends_with('\n') || right.starts_with('\n')),
                    "多行字段请在原始行边界拆分"
                );
                let mid = i32::try_from(tr.origin_y + proof.lines[n].rect.top * tr.scale)?;
                ensure!(mid > t && mid < b, "行边界不正确");
                ([l, t, r, mid], [l, mid, r, b])
            };
            add.extend(pipeline::manual_rows(
                p,
                file,
                modules,
                Some(a),
                left.trim_end_matches('\n'),
            )?);
            add.extend(pipeline::manual_rows(
                p,
                file,
                modules,
                Some(z),
                right.trim_start_matches('\n'),
            )?);
            ensure!(add.len() == 2, "拆分后必须形成两项各自完整的源字段");
            result.remove(k);
        }
        "rescan" | "reset" => {
            add = pipeline::manual_rows(p, file, modules, None, "")?;
            ensure!(!add.is_empty(), "未识别到完整文字");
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
    let frame_key = |r: &Value| format!("{}|{}", r["grid"], r["frame"]);
    let mut frame_refs = BTreeMap::<String, BTreeSet<String>>::new();
    for (id, row) in &old {
        let refs = p
            .catalog
            .references(id)?
            .into_iter()
            .map(|(n, _)| n.to_owned())
            .collect::<BTreeSet<_>>();
        let key = frame_key(row);
        if let Some(previous) = frame_refs.get(&key) {
            ensure!(
                previous == &refs,
                "同一原帧的文字引用范围不同，必须先确认归属"
            )
        } else {
            frame_refs.insert(key, refs);
        }
    }
    let mut insertions = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut manual_files = BTreeSet::new();
    for (id, r) in &added {
        package["assets"][id] = (*r).clone();
        let key = frame_key(r);
        let text = s(&r["text"]);
        let block = format!(
            "#PictureText# {} {id}\n{text}\n##\n",
            text.matches('\n').count() + 1
        );
        let refs = if let Some(refs) = frame_refs.get(&key).filter(|v| !v.is_empty()) {
            refs.clone()
        } else {
            let file = format!(
                "PictureText/Manual/{}.txt",
                URL_SAFE_NO_PAD.encode(format!("{name}|{key}").as_bytes())
            );
            manual_files.insert(file.clone());
            BTreeSet::from([file])
        };
        for file in refs {
            files.insert(file.clone());
            insertions
                .entry(file)
                .or_default()
                .entry(key.clone())
                .or_default()
                .push_str(&block);
        }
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
    let mut owners = BTreeMap::new();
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
            let mut inserted = BTreeSet::new();
            let additions = insertions.get(&file);
            for block in scripts::parse(text, false)? {
                let Some(id) = block.picture else { continue };
                let Some(previous) = old.get(id) else {
                    continue;
                };
                next += &text[last..block.span.start];
                let key = frame_key(previous);
                if let Some(new) = additions.and_then(|m| m.get(&key)) {
                    if inserted.insert(key) {
                        next += &new.replace('\n', nl);
                    }
                }
                if !retired.contains(id) {
                    next += &text[block.span.clone()];
                }
                last = block.span.end;
            }
            next += &text[last..];
            if let Some(additions) = additions {
                for (key, blocks) in additions {
                    if !inserted.contains(key) {
                        ensure!(
                            manual_files.contains(&file),
                            "原始脚本与相应图片帧引用不一致"
                        );
                        next += &blocks.replace('\n', nl);
                    }
                }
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
    let mut inventory = p.album.records.clone();
    if let Some(candidates) = inventory[name]["candidates"].as_array_mut() {
        for candidate in candidates {
            if !matches!(candidate["status"].as_str(), Some("Pending" | "Unreadable")) {
                continue;
            }
            let Ok(area) = serde_json::from_value::<[i32; 4]>(candidate["bounds"].clone()) else {
                continue;
            };
            let resolved = regions.iter().find(|(_, row)| {
                let b = crate::photos::bounds(row);
                row["source"] == candidate["source"]
                    && b[0] <= area[0]
                    && b[1] <= area[1]
                    && b[2] >= area[2]
                    && b[3] >= area[3]
            });
            if let Some((id, _)) = resolved {
                candidate["resolved_by"] = id.clone().into();
            } else if let Some(obj) = candidate.as_object_mut() {
                obj.remove("resolved_by");
            }
        }
    }
    changes.insert(
        p.paths.pictures.join("inventory.json"),
        serde_json::to_vec(&inventory)?,
    );

    changes.insert(p.paths.source.clone(), serde_json::to_vec_pretty(&source)?);
    if p.paths.output.exists() {
        changes.insert(p.paths.output.clone(), serde_json::to_vec_pretty(&results)?);
    }
    commit(changes)
}
