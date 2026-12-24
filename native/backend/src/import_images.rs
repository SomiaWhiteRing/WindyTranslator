//! Use one dry-run path for both the import inspector and staged RM imports.
use super::*;
use crate::legacy_picture::{
    catalog_export::OriginalReceipt, native_source::SourceRaster, native_source_types::Rect,
    runtime,
};
use crate::raster::{self, Glyphs};
use indexmap::IndexMap;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
};

#[derive(Default)]
pub(crate) struct PlanGuard {
    expected: BTreeMap<PathBuf, String>,
    sidecars: BTreeMap<PathBuf, Option<String>>,
    snapshot: Option<(runtime::SourceSnapshot, String)>,
}
impl PlanGuard {
    pub(crate) fn verify(&self, p: &Paths, modules: &Path) -> Result<()> {
        for (path, hash) in &self.expected {
            if path.starts_with(&p.pictures.join("original")) {
                runtime::owned(&p.pictures.join("original"), path)?;
            } else {
                runtime::owned(&p.game, path)?;
            }
            ensure!(
                raster::fingerprint(&fs::read(path)?) == *hash,
                "实际原图或待替换图片提交前已变化：{}",
                path.display()
            );
        }
        for (path, expected) in &self.sidecars {
            let actual = if path.try_exists()? {
                Some(raster::fingerprint(&fs::read(path)?))
            } else {
                None
            };
            ensure!(
                &actual == expected,
                "原图身份、保护或布局文件提交前已变化：{}",
                path.display()
            );
        }
        if let Some((snapshot, code)) = &self.snapshot {
            snapshot.verify(p, modules, code)?;
        }
        Ok(())
    }
}
pub struct Plan {
    pub(crate) guard: PlanGuard,
    pub outcomes: HashMap<String, (&'static str, String)>,
    pub failures: HashMap<String, String>,
    pub files: BTreeMap<PathBuf, Vec<u8>>,
}
impl Plan {
    pub fn inspect(
        p: &Project,
        glyphs: &mut Glyphs,
        restore: bool,
        write: bool,
        out: &Events,
    ) -> Result<Self> {
        let mut plan = Self {
            guard: PlanGuard::default(),
            outcomes: HashMap::new(),
            failures: HashMap::new(),
            files: BTreeMap::new(),
        };
        if p.album.stale {
            bail!("旧图片布局已失效，请重新识别图片文字");
        }
        let mut rendered = object(&p.paths.pictures.join("rendered.json"))?;
        let mut receipts = runtime::source_receipts(&p.paths)?;
        let names = runtime::stable_names(&p.paths)?;
        ensure!(
            serde_json::to_value(&names)? == p.album.names,
            "实际新重命名路径与当前项目不一致"
        );
        for path in [
            p.paths.pictures.join("rendered.json"),
            p.paths.pictures.join("source_receipts_v3.json"),
            p.paths.pictures.join("filenames_v3.json"),
            p.paths.pictures.join("renamed_sources_v3.json"),
            p.paths.pictures.join("manual_actions_v3.json"),
            p.paths.pictures.join("decisions_v3.json"),
            p.paths.scripts.join("PictureText/layout.json"),
            p.paths.scripts.join("PictureText/placements.json"),
            p.paths.scripts.join("PictureText/editor.json"),
            p.paths.pictures.join("inventory.json"),
            p.paths.settings(),
        ] {
            let current = if path.try_exists()? {
                Some(raster::fingerprint(&fs::read(&path)?))
            } else {
                None
            };
            plan.guard.sidecars.insert(path, current);
        }
        for (path, actual) in [
            (p.paths.pictures.join("inventory.json"), &p.album.records),
            (
                p.paths.pictures.join("decisions_v3.json"),
                &p.album.decisions,
            ),
            (p.paths.pictures.join("filenames_v3.json"), &p.album.names),
            (
                p.paths.scripts.join("PictureText/editor.json"),
                &p.album.editor,
            ),
            (
                p.paths.scripts.join("PictureText/layout.json"),
                &p.album.layout,
            ),
            (
                p.paths.scripts.join("PictureText/placements.json"),
                &p.album.placements,
            ),
        ] {
            ensure!(
                &object(&path)? == actual,
                "工程在读取图片项目后已修改：{}",
                path.display()
            );
        }
        let has_changes = !restore
            && p.album
                .grouped
                .values()
                .flatten()
                .any(|k| p.album.live.contains_key(k) || p.album.placements[k].is_object());
        let verified = if has_changes {
            Some(runtime::verify_live_catalog(
                &p.paths,
                glyphs.modules()?,
                &p.album.layout,
                out,
            )?)
        } else {
            None
        };
        // Original renderer queries complete Kai glyph tuples, including all
        // sizes and exact metrics, in one batch for the actual project.
        let provider = if verified.is_some() {
            Some(glyphs.legacy_provider_context()?)
        } else {
            None
        };
        if let Some(v) = &verified {
            plan.guard.snapshot = Some((v.snapshot.clone(), v.code.clone()));
            plan.guard
                .sidecars
                .extend(provider.as_ref().unwrap().clone());
            glyphs.legacy_table(map(&v.catalog.layout["assets"]).map(|(id, row)| {
                (
                    row,
                    p.album
                        .live
                        .get(id)
                        .map(String::as_str)
                        .unwrap_or(s(&row["text"])),
                )
            }))?;
        }
        let mut records = if write {
            p.album.records.clone()
        } else {
            Value::Null
        };
        let a = &p.album;
        let mut grouped = a.grouped.clone();
        // A previously and independently rendered resource may have no more
        // currently publishable fields. Authenticated restoration still
        // compares exact original and last rendered bytes, without ever
        // reconstructing or trusting the previous layout.
        for (name, receipt) in &receipts {
            if rendered[name].as_str() == Some(&receipt.rendered_blake2b) {
                grouped.entry(name.clone()).or_default();
            }
        }
        for (i, (name, ids)) in grouped.iter().enumerate() {
            if i % 100 == 0 {
                out.running()?;
                out.status(&format!("检查图片 {i}/{}", grouped.len()));
            }
            let choice = a.choice(name);
            let state = a.state(name);
            let mut output = None;
            let result = (|| -> Result<(&'static str, String)> {
                if matches!(choice, "keep" | "ignore" | "external") {
                    return Ok(("keep", choice.into()));
                }
                if matches!(state, "changed" | "decode" | "invalid-grid" | "grid-size") {
                    return Ok(("skip", state.into()));
                }
                let changed = !restore
                    && ids
                        .iter()
                        .any(|k| a.live.contains_key(k) || a.placements[k].is_object());
                if changed
                    && state == "replaced"
                    && choice != "use-source"
                    && list(&a.decisions[name]["awaiting"])
                        .iter()
                        .any(|v| !a.live.contains_key(s(v)))
                {
                    return Ok(("skip", state.into()));
                }
                if changed && ids.iter().any(|k| a.conflicts.contains(k)) {
                    return Ok(("skip", "conflict".into()));
                }
                if !changed && rendered.get(name).is_none() {
                    return Ok(("none", String::new()));
                }
                let source = child(&p.paths.pictures.join("original"), name)?;
                let current = raster::path(p, name, true)?;
                if !source.is_file() {
                    return Ok(("skip", "no-original".into()));
                }
                if !current.is_file() {
                    return Ok(("skip", "source-missing".into()));
                }
                runtime::owned(&p.paths.pictures.join("original"), &source)?;
                runtime::owned(&p.paths.game, &current)?;
                let original = fs::read(&source)?;
                let previous = fs::read(&current)?;
                plan.guard
                    .expected
                    .insert(source.clone(), raster::fingerprint(&original));
                plan.guard
                    .expected
                    .insert(current.clone(), raster::fingerprint(&previous));
                if let Some(expected) = a.records[name]["source"].as_str() {
                    ensure!(
                        raster::fingerprint(&original) == expected,
                        "原图备份与扫描记录不一致"
                    );
                }
                if original != previous {
                    let receipt = receipts
                        .get(name)
                        .context("缺少独立新原图/绘制凭据，不能使用旧图片记录恢复或写入")?;
                    if receipt.original_blake2b != raster::fingerprint(&original)
                        || receipt.rendered_blake2b != raster::fingerprint(&previous)
                        || rendered[name] != receipt.rendered_blake2b
                    {
                        return Ok(("skip", "source-modified".into()));
                    }
                }
                if !changed {
                    output = Some((current, original));
                    return Ok(("restore", String::new()));
                }
                let fresh = verified.as_ref().context("缺少完整实时原图识别证件")?;
                ensure!(
                    runtime::lcf_identity(&p.paths)? == fresh.lcf,
                    "工程帧数据已变化"
                );
                let native = SourceRaster::from_bytes(original)?;
                let targets = ids
                    .iter()
                    .filter_map(|k| a.live.get(k).map(|v| (k.clone(), v.clone())))
                    .collect::<BTreeMap<_, _>>();
                let places = ids
                    .iter()
                    .filter(|k| a.placements[*k].is_object())
                    .map(|k| (k.clone(), a.placements[k].clone()))
                    .collect::<IndexMap<_, _>>();
                let protected = list(&a.decisions[name]["protected"])
                    .iter()
                    .map(|v| {
                        let [l, t, r, b]: [usize; 4] = serde_json::from_value(v.clone())?;
                        let rect = Rect::new(l, t, r, b);
                        ensure!(rect.within(native.width, native.height), "无效真实保护范围");
                        Ok(rect)
                    })
                    .collect::<Result<Vec<_>>>()?;
                ensure!(
                    provider.as_ref() == Some(&glyphs.legacy_provider_context()?),
                    "实际目标Kai字形配置已变化"
                );
                let table = glyphs.legacy_table(
                    fresh
                        .catalog
                        .assets_by_resource
                        .get(name)
                        .into_iter()
                        .flatten()
                        .map(|id| {
                            let r = &fresh.catalog.layout["assets"][id];
                            (
                                r,
                                targets.get(id).map(String::as_str).unwrap_or(s(&r["text"])),
                            )
                        }),
                )?;
                let result = runtime::write_resource(
                    &fresh.catalog,
                    name,
                    &native,
                    &targets,
                    &places,
                    table,
                    a.fit.contains(name),
                    &protected,
                );
                let result = match result {
                    Ok(v) => v,
                    Err(e) => {
                        for k in ids
                            .iter()
                            .filter(|k| targets.contains_key(*k) || places.contains_key(*k))
                        {
                            plan.failures.insert(k.clone(), e.to_string());
                        }
                        return Ok(("skip", e.to_string()));
                    }
                };
                let failed = result.errors.len();
                for (id, reason) in result.errors {
                    plan.failures.insert(id, reason);
                }
                if let Some(bytes) = result.bytes {
                    if bytes == previous && failed == 0 {
                        return Ok(("none", String::new()));
                    }
                    output = Some((current, bytes));
                    Ok((if failed > 0 { "mixed" } else { "write" }, String::new()))
                } else if failed > 0 {
                    Ok(("skip", "error".into()))
                } else {
                    Ok(("none", String::new()))
                }
            })();
            let (action, reason) = result.unwrap_or_else(|e| ("skip", e.to_string()));
            if write {
                if let Some((path, data)) = output {
                    if action == "restore" {
                        rendered.as_object_mut().unwrap().remove(name);
                        receipts.remove(name);
                    } else {
                        let old = a.records[name]["source"]
                            .as_str()
                            .context("Missing actual original fingerprint")?
                            .to_owned();
                        let hash = raster::fingerprint(&data);
                        rendered[name] = hash.clone().into();
                        receipts.insert(
                            name.clone(),
                            OriginalReceipt {
                                original_blake2b: old,
                                rendered_blake2b: hash,
                            },
                        );
                    }
                    plan.files.insert(path, data);
                }
                if matches!(action, "write" | "mixed" | "restore")
                    || !plan.failures.is_empty()
                        && ids.iter().any(|k| plan.failures.contains_key(k))
                {
                    let mut wb = json!({});
                    for k in ids {
                        let value = a
                            .live
                            .get(k)
                            .map(String::as_str)
                            .unwrap_or(s(&a.layout["assets"][k]["text"]));
                        let error = plan
                            .failures
                            .get(k)
                            .map(|message| json!([0, 0, message]))
                            .unwrap_or(json!([]));
                        wb[k] = json!([value, a.fit.contains(name), a.placements[k], error]);
                    }
                    records[name]["writeback"] = wb;
                }
                records[name]["result"] = json!([action, reason]);
            }
            plan.outcomes.insert(name.clone(), (action, reason));
        }
        if write {
            plan.guard.verify(&p.paths, glyphs.modules()?)?;
            if let Some(v) = &verified {
                ensure!(
                    runtime::lcf_identity(&p.paths)? == v.lcf,
                    "工程帧数据在导入计划期间已变化"
                );
            }
            plan.files.insert(
                p.paths.pictures.join("source_receipts_v3.json"),
                serde_json::to_vec(&receipts)?,
            );
            plan.files.insert(
                p.paths.pictures.join("rendered.json"),
                serde_json::to_vec(&rendered)?,
            );
            plan.files.insert(
                p.paths.pictures.join("inventory.json"),
                serde_json::to_vec(&records)?,
            );
        }
        Ok(plan)
    }
}
