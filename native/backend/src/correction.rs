//! Explicit manual original-source correction. UI actions are replayed
//! against the complete fresh original reader and old selection algorithm,
//! then the independent current native proof gates build new source IDs.
//! No persisted final row and no retired layout is accepted as evidence.
use super::*;
use crate::legacy_picture::{manual::ManualAction, runtime};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};
pub type Regions = BTreeMap<String, Value>;
pub struct ManualEdit {
    pub rows: Regions,
    pub actions: Vec<ManualAction>,
    expected_layout: String,
}
fn layout_sha(layout: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(layout)?)))
}
fn regions(layout: &Value, file: &str) -> Regions {
    map(&layout["assets"])
        .filter(|(_, r)| r["file"].as_str() == Some(file))
        .map(|(id, row)| (id.clone(), row.clone()))
        .collect()
}
pub fn original(p: &Project, file: &str) -> Regions {
    regions(&p.album.layout, file)
}
fn ordinal(id: &str) -> Result<usize> {
    ensure!(id.starts_with("lp3_"), "旧图片ID不可用于校正");
    Ok(id
        .rsplit_once('_')
        .context("缺少本次原字段编号")?
        .1
        .parse()?)
}
pub fn change(
    p: &Project,
    file: &str,
    previous: &Regions,
    prior: Option<&ManualEdit>,
    op: &str,
    keys: &[String],
    area: Option<[i32; 4]>,
    text: &str,
    cursor: usize,
    modules: &Path,
    out: &Events,
) -> Result<ManualEdit> {
    ensure!(runtime::active_layout(&p.album.layout), "旧图片布局已失效");
    let mut actions = if let Some(prior) = prior {
        prior.actions.clone()
    } else {
        runtime::manual_records(&p.paths)?
            .remove(file)
            .map(|r| r.actions)
            .unwrap_or_default()
    };
    if op == "rescan" {
        actions.clear();
    } else {
        let retired = keys
            .iter()
            .map(|id| {
                ensure!(previous.contains_key(id), "请选择实际原文字段");
                ordinal(id)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut a = ManualAction {
            op: op.into(),
            retire_ordinals: retired,
            box_px: None,
            text: None,
            split: None,
        };
        match op {
            "add" => {
                a.retire_ordinals.clear();
                a.box_px = area;
                if !text.trim().is_empty() {
                    a.text = Some(text.into());
                }
            }
            "correct" => {
                a.box_px = area;
                a.text = Some(text.into());
            }
            "merge" => {}
            "split" => {
                a.split = Some(cursor);
            }
            "remove" => {}
            _ => bail!("无效校正操作"),
        }
        actions.push(a);
    }
    let (catalog, _, _, _) = runtime::manual_preview(
        &p.paths,
        modules,
        &p.album.layout,
        file,
        actions.clone(),
        out,
    )?;
    let rows = regions(&catalog.layout, file);
    Ok(ManualEdit {
        rows,
        actions,
        expected_layout: layout_sha(&catalog.layout)?,
    })
}
fn without_retired(raw: &str, retired: &HashSet<String>) -> Result<String> {
    let mut out = String::new();
    let mut last = 0;
    for b in scripts::parse(raw, false)? {
        if b.picture.is_some_and(|id| retired.contains(id)) {
            out.push_str(&raw[last..b.span.start]);
            last = b.span.end;
        }
    }
    out.push_str(&raw[last..]);
    Ok(out)
}
fn literal_blocks(ids: &[String], catalog: &Value) -> Result<String> {
    let mut out = String::new();
    for id in ids {
        let row = catalog["assets"].get(id).context("实际新手工字段缺失")?;
        let text = s(&row["text"]);
        out += &format!(
            "#PictureText# {} {id}\n{text}\n##\n",
            1 + text.matches('\n').count()
        );
    }
    Ok(out)
}
/// Capture all script owners and mutable metadata before staging a correction.
fn edit_snapshot(p: &Project) -> Result<BTreeMap<PathBuf, Option<String>>> {
    let origin = p.paths.game.join("StringScripts_Origin");
    let mut paths = BTreeSet::from([
        p.paths.source.clone(),
        p.paths.output.clone(),
        p.paths.pictures.join("decisions_v3.json"),
        p.paths.pictures.join("inventory.json"),
        p.paths.pictures.join("manual_actions_v3.json"),
    ]);
    for root in [&origin, &p.paths.scripts] {
        runtime::owned(&p.paths.game, root)?;
        paths.extend(scripts::files(root)?);
        for name in [
            "layout.json",
            "blocks.json",
            "pending.json",
            "placements.json",
        ] {
            paths.insert(root.join("PictureText").join(name));
        }
    }
    paths
        .into_iter()
        .map(|path| {
            let version = if path.try_exists()? {
                let root = if path.starts_with(&p.paths.game) {
                    &p.paths.game
                } else {
                    &p.paths.work
                };
                runtime::owned(root, &path)?;
                Some(crate::raster::fingerprint(&fs::read(&path)?))
            } else {
                None
            };
            Ok((path, version))
        })
        .collect()
}
/// Save only the exact source-bound action replay displayed immediately before
/// approval. New event/page ownership comes from actual RPGRewriter output,
/// not from a copied ID/old field's filename or a guessed script insertion.
pub fn publish(
    p: &Project,
    name: &str,
    edit: &ManualEdit,
    modules: &Path,
    out: &Events,
) -> Result<()> {
    let _lock = p.paths.lock()?;
    let metadata_before = edit_snapshot(p)?;
    ensure!(
        object(&p.paths.pictures.join("decisions_v3.json"))? == p.album.decisions
            && object(&p.paths.pictures.join("inventory.json"))? == p.album.records
            && object(&p.paths.scripts.join("PictureText/placements.json"))? == p.album.placements
            && object(&p.paths.scripts.join("PictureText/layout.json"))? == p.album.layout,
        "手工校对期间源归属或保护设置已变化"
    );
    let (catalog, snapshot, records, code) = runtime::manual_preview(
        &p.paths,
        modules,
        &p.album.layout,
        name,
        edit.actions.clone(),
        out,
    )?;
    ensure!(
        layout_sha(&catalog.layout)? == edit.expected_layout
            && regions(&catalog.layout, name) == edit.rows,
        "手工校对期间真实原图或归属已变化"
    );
    let old = original(p, name);
    let new = &edit.rows;
    let retired = old
        .keys()
        .filter(|id| !new.contains_key(*id))
        .cloned()
        .collect::<HashSet<_>>();
    let added = new
        .keys()
        .filter(|id| !old.contains_key(*id))
        .cloned()
        .collect::<HashSet<_>>();
    // Even a pure reset/protect action may update explicit manual provenance.
    let origin = p.paths.game.join("StringScripts_Origin");
    ensure!(origin.is_dir() && p.paths.scripts.is_dir(), "缺少原始脚本");
    let picture_layout = &catalog.layout;
    let temp = tempfile::tempdir_in(&p.paths.game)?;
    let stage = temp.path();
    engine::lcf_copy(&p.paths.game, stage)?;
    save(&stage.join("manual-blocks.json"), &catalog.blocks)?;
    let scope = json!({"game_text":true,"map_names":true,"map_event_names":true,"switch_names":true,"variable_names":true,"common_event_names":true,"troop_names":true});
    let mut args = engine::export_args(&code, &scope);
    let idx = stage.join("manual-blocks.json");
    args.extend([
        "-pictureblocks",
        idx.to_str().context("实际图片索引路径无效")?,
    ]);
    engine::run_rewriter(
        &modules.join("RPGRewriter/RPGRewriter.exe"),
        stage,
        &args,
        false,
    )?;
    let fresh = stage.join("StringScripts");
    ensure!(fresh.is_dir(), "RPGRewriter 未生成实际脚本引用");
    let mut actual = BTreeMap::<PathBuf, String>::new();
    let mut referenced = HashSet::new();
    for f in scripts::files(&fresh)? {
        let raw = read(&f)?;
        for b in scripts::parse(&raw, false)? {
            if let Some(id) = b.picture.filter(|id| added.contains(*id)) {
                referenced.insert(id.to_owned());
            }
        }
        actual.insert(f.strip_prefix(&fresh)?.to_owned(), raw);
    }
    // Explicitly selected but unreferenced physical fields are standalone
    // manual translations, not fictitious game-event references.
    let unused = catalog
        .assets_by_resource
        .get(name)
        .into_iter()
        .flatten()
        .filter(|id| added.contains(*id) && !referenced.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    let manual_path = PathBuf::from(format!(
        "PictureText/Manual/{}.txt",
        URL_SAFE_NO_PAD.encode(name)
    ));
    let manual_text = literal_blocks(&unused, picture_layout)?;
    let mut files = BTreeSet::new();
    for root in [&origin, &p.paths.scripts] {
        for path in scripts::files(root)? {
            files.insert(path.strip_prefix(root)?.to_owned());
        }
    }
    for (rel, text) in &actual {
        if scripts::parse(text, false)?
            .iter()
            .any(|b| b.picture.is_some_and(|id| added.contains(id)))
        {
            files.insert(rel.clone());
        }
    }
    if !unused.is_empty() {
        files.insert(manual_path.clone());
    }
    let mut source = object(&p.paths.source)?;
    let mut results = object(&p.paths.output)?;
    let mut decisions = p.album.decisions.clone();
    let mut placements = p.album.placements.clone();
    let mut decision = decisions[name].clone();
    let info = &catalog.inventory[name];
    decision["base"] = json!({});
    for key in ["source", "grid", "frames", "numbers"] {
        if let Some(v) = info.get(key) {
            decision["base"][key] = v.clone();
        }
    }
    decision["edited"] = true.into();
    decision["awaiting"] = json!(added.iter().collect::<BTreeSet<_>>());
    for id in &retired {
        if let Some(obj) = placements.as_object_mut() {
            obj.remove(id);
        }
    }
    let mut changes = BTreeMap::new();
    let mut origin_texts = BTreeMap::new();
    for rel in files {
        for root in [&origin, &p.paths.scripts] {
            let path = root.join(&rel);
            let old_raw = if path.is_file() {
                fs::read_to_string(&path)?
            } else {
                String::new()
            };
            let mut next = without_retired(&old_raw, &retired)?;
            if let Some(fresh_raw) = actual.get(&rel) {
                next = picture_upgrade::insert_manual_blocks(&next, fresh_raw, &added)?;
            }
            if rel == manual_path && !unused.is_empty() {
                if !next.is_empty() && !next.ends_with('\n') {
                    next.push('\n');
                }
                next.push_str(&manual_text);
            }
            if root == &origin {
                origin_texts.insert(rel.clone(), next.clone());
            }
            if old_raw != next {
                changes.insert(path, next.into_bytes());
            }
        }
    }
    // Canonical owner/reference order is rebuilt over the actual complete
    // Origin scripts. Ordinary existing text metadata and drafts remain.
    let mut owners = HashMap::new();
    let mut docs = source.clone();
    let mut origin_texts = origin_texts.into_iter().collect::<Vec<_>>();
    origin_texts
        .sort_by(|(a, _), (b, _)| (a.parent(), a.file_name()).cmp(&(b.parent(), b.file_name())));
    for (rel, raw) in origin_texts {
        let file = rel.to_string_lossy().to_string();
        let rows = scripts::catalog_rows(
            &file,
            raw.trim_start_matches('\u{feff}'),
            false,
            true,
            picture_layout,
            &mut owners,
        )?;
        let mut previous = source[&file].as_object().cloned().unwrap_or_default();
        for (key, meta) in previous.clone() {
            if let Some(id) = meta["picture_id"]
                .as_str()
                .filter(|id| retired.contains(*id))
            {
                if let Some(v) = results
                    .get_mut(&file)
                    .and_then(Value::as_object_mut)
                    .and_then(|r| r.remove(&key))
                {
                    decision["drafts"][id] = json!([meta["text_to_translate"], v["text"]]);
                }
                previous.remove(&key);
            }
        }
        let mut merged = serde_json::Map::new();
        for (key, row) in rows {
            if row["picture_id"].is_string() {
                merged.insert(key.clone(), row);
            } else if let Some(mut old) = previous.get(&key).cloned() {
                if let Some(positions) = row.get("source_positions") {
                    old["source_positions"] = positions.clone();
                } else if let Some(obj) = old.as_object_mut() {
                    obj.remove("source_positions");
                }
                merged.insert(key.clone(), old);
            } else {
                merged.insert(key.clone(), row);
            }
            previous.remove(&key);
        }
        for (key, row) in previous {
            if !row["picture_id"].is_string() {
                merged.insert(key, row);
            }
        }
        docs[&file] = merged.into();
    }
    decisions[name] = decision;
    source = docs;
    let mut inventory = serde_json::to_value(&catalog.inventory)?;
    for (file, row) in inventory.as_object_mut().unwrap() {
        if let Some(old) = p.album.records.get(file) {
            if old["source"] == row["source"] && file != name {
                for k in ["writeback", "result"] {
                    if let Some(v) = old.get(k) {
                        row[k] = v.clone();
                    }
                }
            }
        }
    }
    for dir in [&origin, &p.paths.scripts] {
        let folder = dir.join("PictureText");
        for (name, bytes) in [
            ("layout.json", serde_json::to_vec(picture_layout)?),
            ("blocks.json", serde_json::to_vec(&catalog.blocks)?),
            ("pending.json", serde_json::to_vec(&catalog.pending)?),
            ("placements.json", serde_json::to_vec(&placements)?),
        ] {
            changes.insert(folder.join(name), bytes);
        }
    }
    changes.insert(
        p.paths.pictures.join("manual_actions_v3.json"),
        serde_json::to_vec(&records)?,
    );
    changes.insert(
        p.paths.pictures.join("decisions_v3.json"),
        serde_json::to_vec(&decisions)?,
    );
    changes.insert(
        p.paths.pictures.join("inventory.json"),
        serde_json::to_vec(&inventory)?,
    );
    changes.insert(p.paths.source.clone(), serde_json::to_vec_pretty(&source)?);
    if p.paths.output.exists() {
        changes.insert(p.paths.output.clone(), serde_json::to_vec_pretty(&results)?);
    }
    snapshot.verify(&p.paths, modules, &code)?;
    runtime::publish_original_backups(&p.paths, &catalog)?;
    runtime::verify_after_backups(&snapshot, &p.paths, modules, &code, &catalog)?;
    ensure!(
        edit_snapshot(p)? == metadata_before,
        "手工校对期间脚本或保护设置已变化"
    );
    for path in changes.keys() {
        if !metadata_before.contains_key(path) {
            ensure!(!path.try_exists()?, "新手工校对脚本目标已被占用");
        }
    }
    commit(changes)
}
