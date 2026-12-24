//! Use one dry-run path for both the import inspector and staged RM imports.
use super::*;
use crate::raster::{self, Glyphs, Raster};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
};

pub struct Plan {
    pub outcomes: HashMap<String, (&'static str, String)>,
    pub failures: HashMap<String, String>,
    pub files: BTreeMap<PathBuf, Vec<u8>>,
}
fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && a[1] < b[3] && b[0] < a[2] && b[1] < a[3]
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
            outcomes: HashMap::new(),
            failures: HashMap::new(),
            files: BTreeMap::new(),
        };
        let mut rendered = object(&p.paths.pictures.join("rendered.json"))?;
        let mut records = if write {
            p.album.records.clone()
        } else {
            Value::Null
        };
        let a = &p.album;
        let mut grouped = a.grouped.clone();
        for (name, _) in map(&rendered) {
            grouped.entry(name.clone()).or_default();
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
                if matches!(
                    state,
                    "changed" | "partial" | "reading" | "decode" | "invalid-grid" | "grid-size"
                ) {
                    return Ok(("skip", state.into()));
                }
                if state == "replaced"
                    && a.records[name]["schema"] != crate::picture_migration::pipeline::SCHEMA
                    && choice != "use-source"
                    && list(&a.decisions[name]["awaiting"])
                        .iter()
                        .any(|v| !a.live.contains_key(s(v)))
                {
                    return Ok(("skip", state.into()));
                }
                if ids.iter().any(|k| a.conflicts.contains(k)) {
                    return Ok(("skip", "conflict".into()));
                }
                let changed = !restore && ids.iter().any(|k| a.live.contains_key(k));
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
                let original = fs::read(&source)?;
                let previous = fs::read(&current)?;
                if let Some(expected) = a.records[name]["source"].as_str() {
                    ensure!(
                        raster::fingerprint(&original) == expected,
                        "原图备份与扫描记录不一致"
                    );
                }
                if original != previous && rendered[name] != raster::fingerprint(&previous) {
                    return Ok(("skip", "source-modified".into()));
                }
                if !changed {
                    output = Some((current, original));
                    return Ok(("restore", String::new()));
                }
                let mut canvas = Raster::read(&source)?;
                let mut written = 0;
                let mut failed = 0;
                for k in ids {
                    let Some(text) = a.live.get(k) else { continue };
                    let r = &a.layout["assets"][k];
                    let before = crate::photos::bounds(r);
                    let result = (|| -> Result<()> {
                        for area in list(&a.decisions[name]["protected"]) {
                            ensure!(
                                !overlap(before, serde_json::from_value(area.clone())?),
                                "原文触及保护区"
                            );
                        }
                        if a.placements[k].is_object() {
                            let after = raster::rect(r, &a.placements[k])
                                .map(|v| v * raster::num(&r["scale"]).max(1));
                            for other in ids {
                                if other != k {
                                    ensure!(
                                        !overlap(
                                            after,
                                            crate::photos::bounds(&a.layout["assets"][other])
                                        ),
                                        "文字框重叠"
                                    );
                                }
                            }
                        }
                        let protected = raster::guard_boxes(p, name, k)?;
                        canvas.draw_guarded(
                            r,
                            text,
                            &a.placements[k],
                            glyphs,
                            false,
                            a.fit.contains(name),
                            &protected,
                        )
                    })();
                    match result {
                        Ok(()) => written += 1,
                        Err(e) => {
                            plan.failures.insert(k.clone(), e.to_string());
                            failed += 1;
                        }
                    }
                }
                if written == 0 {
                    return Ok(("skip", "error".into()));
                }
                output = Some((current, canvas.encode()?));
                Ok((if failed > 0 { "mixed" } else { "write" }, String::new()))
            })();
            let (action, reason) = result.unwrap_or_else(|e| ("skip", e.to_string()));
            if write {
                if let Some((path, data)) = output {
                    if action == "restore" {
                        rendered.as_object_mut().unwrap().remove(name);
                    } else {
                        rendered[name] = raster::fingerprint(&data).into();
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
