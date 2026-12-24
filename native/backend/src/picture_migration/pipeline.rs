//! The natural picture-text migration pipeline. This module is wired to the
//! application only after the new source, fields, and renderer tests pass.
use super::{
    fields,
    glyph::GlyphCatalog,
    joining, locator, paper, render,
    roles::{self, FrameIndex, ProgramRoles, Resource, ResourceCatalog, RuntimeBanks},
    source::SourceRaster,
    types::*,
};
use crate::{
    project::{list, map, s},
    raster,
    storage::{atomic, child, object, save, Paths},
    Events,
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Write, path::Path};

pub(crate) const SCHEMA: u64 = 2;

#[derive(Debug, Default)]
pub(crate) struct AssetResult {
    pub rows: Vec<Value>,
    pub candidates: Vec<Value>,
    pub(crate) shared: Vec<paper::SharedBand>,
}

fn near_role(role: &RoleEvidence, frame: FrameSpec, image: &ScanImage) -> Option<RoleEvidence> {
    let rect = role.rect.unwrap_or(frame.rect).intersect(frame.rect)?;
    let scale = image.transform.scale;
    let transform = image.transform;
    let local = Rect::new(
        (rect.left - transform.origin_x) / scale,
        (rect.top - transform.origin_y) / scale,
        (rect.right - transform.origin_x).div_ceil(scale),
        (rect.bottom - transform.origin_y).div_ceil(scale),
    );
    let mask = role
        .mask
        .as_ref()
        .map(|m| {
            // A downscaled cell is protected if any of its original samples is.
            let mut bits = vec![0; local.area().unwrap_or(0)];
            for y in local.top..local.bottom {
                for x in local.left..local.right {
                    let raw = transform
                        .original_rect(Rect::new(x, y, x + 1, y + 1))
                        .unwrap();
                    bits[(y - local.top) * local.width() + x - local.left] = u8::from(
                        (raw.top..raw.bottom)
                            .any(|yy| (raw.left..raw.right).any(|xx| m.get(xx, yy))),
                    );
                }
            }
            PixelMask::new(local, bits).ok()
        })
        .flatten();
    Some(RoleEvidence {
        kind: role.kind,
        rect: role.rect.map(|_| local),
        mask,
        detail: role.detail.clone(),
    })
}
fn physical_rect(image: &ScanImage, rect: Rect) -> Result<Rect> {
    image
        .transform
        .original_rect(rect)
        .context("字段物理坐标无效")
}
fn human_kind(kind: FieldKind) -> &'static str {
    match kind {
        FieldKind::Banner => "banner",
        FieldKind::Vertical => "vertical",
        FieldKind::Paragraph => "paragraph",
        FieldKind::Price => "price",
        FieldKind::Input => "input",
        FieldKind::Label => "label",
        FieldKind::Option => "option",
        FieldKind::Horizontal => "horizontal",
        _ => "fixed",
    }
}
fn reason(
    asset: &SourceIdentity,
    frame: FrameSpec,
    image: &ScanImage,
    p: &FieldProposal,
    extra: Option<String>,
) -> Value {
    let mut issues = p.issues.clone();
    if let Some(e) = extra {
        issues.push(Issue {
            stage: "exchange".into(),
            reason: e,
            rect: Some(p.rect),
        })
    }
    json!({"source":asset.fingerprint,"file":asset.relative_path,"frame":frame.number,"grid":frame.grid.map(|g|[g.columns,g.rows]),
        "bounds":physical_rect(image,p.rect).ok().map(Rect::xyxy),
        "text":p.text,"status":if issues.is_empty() {p.status}else{FieldStatus::Pending},
        "kind":p.kind,"issues":issues,"protected":p.protected,
        "rows":p.lines.iter().map(|line|json!({"bounds":physical_rect(image,line.rect).ok().map(Rect::xyxy),"text":line.line.text(),"issue":line.issue})).collect::<Vec<_>>()})
}
pub(crate) fn exchange_row(field: &render::VerifiedField, resource: &Resource) -> Result<Value> {
    let p = field.record();
    let r = p
        .transform
        .original_rect(p.rect)
        .context("字段原坐标无效")?;
    let limit = p
        .lines
        .iter()
        .map(|l| l.capacity.as_ref().map_or(l.rect, |p| p.rect))
        .reduce(Rect::union)
        .and_then(|b| p.transform.original_rect(b))
        .unwrap_or(r);
    let align = match p.alignment {
        render::Alignment::Left => "left",
        render::Alignment::Center => "center",
        render::Alignment::Right => "right",
    };
    let mut value = json!({
        "recognition_schema":SCHEMA,
        "source":p.source.fingerprint,
        "file":resource.name,"resource_aliases":resource.aliases,
        "text":p.text,"x":r.left,"y":r.top,"width":r.width(),"height":r.height(),"scale":1,
        "kind":human_kind(p.kind),"font_size":p.lines[0].size,
        "limits":limit.xyxy(),"placement":{"align":align,"bounds":r.xyxy()},
        "advances":p.lines.iter().map(|l|&l.advances).collect::<Vec<_>>(),
        "evidence":p,
    });
    if let Some(grid) = p.frame.grid {
        value["grid"] = json!([grid.columns, grid.rows]);
    }
    if let Some(number) = p.frame.number {
        value["frame"] = number.into();
    }
    Ok(value)
}

/// Natural per-source entry. No prepared hits, guessed text, or existing layout
/// can be injected in this path.
fn scan_source_in_context(
    resource: &Resource,
    source: &SourceRaster,
    plan: &AssetPlan,
    glyphs: &GlyphCatalog,
    tables: &SystemTables,
    banks: &RuntimeBanks,
    shared: Option<&BTreeMap<paper::SharedKey, Vec<paper::SharedBand>>>,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<paper::VerifiedPeer>>,
) -> Result<AssetResult> {
    ensure!(
        source.identity(&resource.name) == plan.identity,
        "来源文件身份不一致"
    );
    let mut out = AssetResult::default();
    if plan.frames.is_empty() {
        let status = if plan.roles.iter().any(|r| {
            matches!(
                r.kind,
                RoleKind::UnsupportedFrame | RoleKind::AmbiguousResource | RoleKind::Unknown
            )
        }) {
            FieldStatus::Pending
        } else {
            FieldStatus::Protected
        };
        out.candidates.push(json!({"source":plan.identity.fingerprint,"file":resource.name,"status":status,"roles":plan.roles}));
        return Ok(out);
    }
    let verified = source.verified()?;
    for &frame in &plan.frames {
        let image = verified.view(frame.rect, frame.grid.is_none())?;
        let hits = locator::locate(&image, glyphs)?;
        let lines = joining::join(&image, &hits, glyphs)?;
        let mut roles = plan.roles.clone();
        // Independently discovered runtime glyph bank supplies the keyboard
        // geometry; source roles remain absolute until mapped to this frame.
        let cells: Vec<_> = lines
            .iter()
            .filter(|l| {
                image.transform.scale == 1
                    && l.confirmed_text()
                        .is_some_and(|t| t.split_whitespace().all(|w| w.chars().count() == 1))
            })
            .filter_map(|l| {
                l.rect().and_then(|r| {
                    let r = physical_rect(&image, r).ok()?;
                    let cells = l
                        .letters
                        .iter()
                        .filter(|g| g.ch().is_some_and(|c| !c.is_whitespace()))
                        .filter_map(|g| {
                            physical_rect(&image, g.hit.rect().intersect(image.bounds())?).ok()
                        })
                        .collect::<Vec<_>>();
                    (!cells.is_empty()).then_some((r, cells))
                })
            })
            .collect();
        roles.extend(banks.protect_keyboard(source, &cells));
        let local_roles = roles
            .iter()
            .filter_map(|r| near_role(r, frame, &image))
            .collect::<Vec<_>>();
        let mut proved = vec![];
        for line in &lines {
            let mut p = paper::prove_line(&image, line, tables, &plan.identity.fingerprint);
            if p.paper.is_none() && line.confirmed_text().is_some() {
                let observations = paper::shared_observations(&image, line, &plan.identity, frame);
                if let Some(all) = shared {
                    let mut choices = vec![];
                    for obs in &observations {
                        if let Some(group) = all.get(&obs.key()) {
                            if let Some(candidate) = paper::finish_shared(&image, obs, group) {
                                choices.push(candidate)
                            }
                        }
                    }
                    if let Some(first) = choices.first() {
                        if choices.iter().all(|x| {
                            x.rect == first.rect
                                && x.paper.as_ref().map(|p| &p.pixels)
                                    == first.paper.as_ref().map(|p| &p.pixels)
                        }) {
                            p = first.clone();
                        }
                    }
                } else {
                    out.shared.extend(observations);
                }
            }
            proved.push(p);
        }
        let fields = fields::fields(&image, proved, &local_roles)?;
        for p in fields {
            if p.status == FieldStatus::Confirmed {
                match render::certify_with_peers(
                    &plan.identity,
                    frame,
                    &image,
                    p.clone(),
                    tables,
                    resolver,
                ) {
                    Ok(field) => out.rows.push(exchange_row(&field, resource)?),
                    Err(e) => out.candidates.push(reason(
                        &plan.identity,
                        frame,
                        &image,
                        &p,
                        Some(format!("{e:#}")),
                    )),
                }
            } else {
                out.candidates
                    .push(reason(&plan.identity, frame, &image, &p, None))
            }
        }
    }
    out.rows
        .sort_by_key(|r| (r["frame"].as_u64(), r["y"].as_u64(), r["x"].as_u64()));
    Ok(out)
}

pub(crate) fn scan_source(
    resource: &Resource,
    source: &SourceRaster,
    plan: &AssetPlan,
    glyphs: &GlyphCatalog,
    tables: &SystemTables,
    banks: &RuntimeBanks,
) -> Result<AssetResult> {
    scan_source_in_context(resource, source, plan, glyphs, tables, banks, None, None)
}
/// Real source-set entry used by the independent suite. The production
/// prepare uses the same observations and resolver with originals on disk.
pub(crate) fn scan_batch(
    inputs: &[(Resource, SourceRaster, AssetPlan)],
    glyphs: &GlyphCatalog,
    tables: &SystemTables,
    banks: &RuntimeBanks,
) -> Result<Vec<AssetResult>> {
    let mut results = Vec::new();
    let mut groups = BTreeMap::<paper::SharedKey, Vec<paper::SharedBand>>::new();
    for (r, s, p) in inputs {
        let mut result = scan_source(r, s, p, glyphs, tables, banks)?;
        for observation in result.shared.drain(..) {
            groups
                .entry(observation.key())
                .or_default()
                .push(observation)
        }
        results.push(result);
    }
    groups.retain(|_, v| paper::combine_shared_bands(v).is_some());
    let resolver = |w: &PeerWitness| -> Result<paper::VerifiedPeer> {
        let (_, source, _) = inputs
            .iter()
            .find(|(r, s, _)| s.identity(&r.name) == w.source)
            .context("共享原图未在当前输入集")?;
        let view = source.view(w.frame.rect, w.transform.scale == 2)?;
        ensure!(view.transform == w.transform, "共享原图转换不同");
        paper::VerifiedPeer::from_natural(view, w, glyphs)
    };
    let affected: std::collections::HashSet<_> = groups
        .values()
        .flatten()
        .map(|b| b.source.relative_path.as_str())
        .collect();
    for ((r, s, p), result) in inputs.iter().zip(&mut results) {
        if affected.contains(r.name.as_str()) {
            *result = scan_source_in_context(
                r,
                s,
                p,
                glyphs,
                tables,
                banks,
                Some(&groups),
                Some(&resolver),
            )?;
        }
    }
    Ok(results)
}
pub(crate) fn validate_peer_observation(
    view: &ScanImage,
    w: &PeerWitness,
    glyphs: &GlyphCatalog,
) -> Result<()> {
    let hits = locator::locate(view, glyphs)?;
    let lines = joining::join(view, &hits, glyphs)?;
    ensure!(
        lines
            .iter()
            .flat_map(|l| paper::shared_observations(view, l, &w.source, w.frame))
            .any(|b| b.band == w.band && b.transform == w.transform && b.visible == w.visible),
        "共享见证的原始遮墨范围无法从真实字模重现"
    );
    Ok(())
}
pub(crate) fn blocks(layout: &Value) -> Value {
    let mut files = BTreeMap::<String, Vec<(usize, usize, String)>>::new();
    for (id, r) in map(&layout["assets"]) {
        if r["recognition_schema"] != SCHEMA || r.get("evidence").is_none() {
            continue;
        }
        let Some(text) = r["text"].as_str() else {
            continue;
        };
        let suffix = if let Some(number) = r["frame"].as_u64() {
            format!("|{}x{}|{}", r["grid"][0], r["grid"][1], number)
        } else {
            String::new()
        };
        let block = format!(
            "#PictureText# {} {id}\n{text}\n##\n",
            text.matches('\n').count() + 1
        );
        for alias in list(&r["resource_aliases"])
            .iter()
            .filter_map(Value::as_str)
        {
            files.entry(format!("{alias}{suffix}")).or_default().push((
                r["y"].as_u64().unwrap_or(0) as usize,
                r["x"].as_u64().unwrap_or(0) as usize,
                block.clone(),
            ));
        }
    }
    let mut out = json!({});
    for (name, mut rows) in files {
        rows.sort_by_key(|v| (v.0, v.1));
        out[name] = rows
            .into_iter()
            .map(|x| x.2)
            .collect::<Vec<_>>()
            .join("\n")
            .into();
    }
    out
}
fn filter_counter(
    catalog: &ResourceCatalog,
    frame_index: &FrameIndex,
    r: &Resource,
    source: &SourceRaster,
    result: &mut AssetResult,
) {
    let mut keep = vec![];
    for row in result.rows.drain(..) {
        if catalog.counter_unit(
            r,
            source,
            &raster::strip_colors(s(&row["text"])),
            frame_index,
        ) {
            result.candidates.push(json!({"file":r.name,"status":FieldStatus::Protected,"bounds":[raster::num(&row["x"]),raster::num(&row["y"]),raster::num(&row["x"])+raster::num(&row["width"]),raster::num(&row["y"])+raster::num(&row["height"])],"text":row["text"],"reason":"runtime counter unit"}));
        } else {
            keep.push(row)
        }
    }
    result.rows = keep;
}
fn classify(layout: &mut Value, name: &str, rows: &[Value]) {
    if rows.is_empty() {
        if let Some(map) = layout["picture_types"].as_object_mut() {
            map.remove(name);
        }
    } else {
        layout["picture_types"][name] = if rows.iter().all(|r| r["kind"] == "banner") {
            "banner"
        } else {
            "complex"
        }
        .into();
    }
}
pub(crate) fn prepare(
    p: &Paths,
    modules: &Path,
    folder: &Path,
    frame_file: &Path,
    code: &str,
    out: &Events,
) -> Result<Value> {
    let names = object(&p.pictures.join("filenames.json"))?;
    let rendered = object(&p.pictures.join("rendered.json"))?;
    let catalog = ResourceCatalog::discover(&p.game, &names)?;
    if catalog.files.is_empty() {
        return Ok(json!({}));
    }
    // A missing/malformed event-frame index cannot silently grant static-image
    // ownership. A fresh origin is required for the new scheme.
    let frame_index = FrameIndex::parse(&fs::read(frame_file).context("缺少原生图片分帧索引")?)?;
    let program = ProgramRoles::from_game(&p.game, code);
    let tables = SystemTables::load(&p.game, modules, code)?;
    let glyphs = GlyphCatalog::build(modules)?;
    let originals = p.pictures.join("original");
    let load = |r: &Resource| -> Result<SourceRaster> {
        let raw = ResourceCatalog::source_bytes(r, &originals, &rendered)?;
        if originals.join(&r.name).is_file() {
            let current = fs::read(&r.path)?;
            ensure!(
                raw == current || rendered[&r.name] == raster::fingerprint(&current),
                "当前源图发生独立修改；不得使用旧备份绘制"
            );
        }
        SourceRaster::from_bytes(raw)
    };
    let banks = RuntimeBanks::prove(&catalog, &program, &load);
    let mut layout = json!({"schema":SCHEMA,"assets":{},"picture_types":{},"atlases":[]});
    let mut records = json!({});
    let mut groups = BTreeMap::<paper::SharedKey, Vec<paper::SharedBand>>::new();
    for (i, batch) in catalog.files.chunks(32).enumerate() {
        out.running()?;
        out.status(&format!(
            "正在识别图片完整字段… {}/{}",
            i * 32,
            catalog.files.len()
        ));
        let scanned=batch.par_iter().map(|r|->Result<(Value,AssetResult)>{
            let raster=match load(r) {
                Ok(v)=>v,
                Err(e)=>return Ok((json!({"schema":SCHEMA,"issue":format!("{e:#}"),"source":fs::read(&r.path).ok().map(|v|raster::fingerprint(&v))}),AssetResult::default()))
            };
            let plan=roles::plan_asset(r,&raster,&frame_index,&program,&banks);
            let mut result=scan_source(r,&raster,&plan,&glyphs,&tables,&banks)?;
            filter_counter(&catalog,&frame_index,r,&raster,&mut result);
    let target=child(&originals,&r.name)?;
            if !target.exists(){atomic(&target,|w|{w.write_all(raster.original_bytes())?;Ok(())})?}
            Ok((json!({"schema":SCHEMA,"source":plan.identity.fingerprint,"size":[raster.width,raster.height],"roles":plan.roles,"frames":plan.frames,"candidates":result.candidates}),result))
        }).collect::<Result<Vec<_>>>()?;
        for (r, (record, mut found)) in batch.iter().zip(scanned) {
            for observation in found.shared.drain(..) {
                groups
                    .entry(observation.key())
                    .or_default()
                    .push(observation)
            }
            records[&r.name] = record;
            classify(&mut layout, &r.name, &found.rows);
            for (j, row) in found.rows.into_iter().enumerate() {
                layout["assets"][format!("{}_{j}", URL_SAFE_NO_PAD.encode(r.name.as_bytes()))] = row
            }
        }
    }
    groups.retain(|_, v| paper::combine_shared_bands(v).is_some());
    if !groups.is_empty() {
        let affected: std::collections::HashSet<_> = groups
            .values()
            .flatten()
            .map(|b| b.source.relative_path.as_str())
            .collect();
        out.status(&format!("核对独立共享底图… {}", affected.len()));
        let resolver = |w: &PeerWitness| -> Result<paper::VerifiedPeer> {
            let r = catalog
                .files
                .iter()
                .find(|p| p.name == w.source.relative_path)
                .context("共享图片来源已消失")?;
            let source = load(r)?;
            ensure!(source.identity(&r.name) == w.source, "共享原图身份改变");
            let view = source.view(w.frame.rect, w.transform.scale == 2)?;
            ensure!(view.transform == w.transform, "共享原图分帧或缩放改变");
            paper::VerifiedPeer::from_natural(view, w, &glyphs)
        };
        for r in catalog
            .files
            .iter()
            .filter(|r| affected.contains(r.name.as_str()))
        {
            out.running()?;
            let source = load(r)?;
            let plan = roles::plan_asset(r, &source, &frame_index, &program, &banks);
            let mut result = scan_source_in_context(
                r,
                &source,
                &plan,
                &glyphs,
                &tables,
                &banks,
                Some(&groups),
                Some(&resolver),
            )?;
            filter_counter(&catalog, &frame_index, r, &source, &mut result);
            classify(&mut layout, &r.name, &result.rows);
            layout["assets"]
                .as_object_mut()
                .context("无效新布局")?
                .retain(|_, v| v["file"] != r.name);
            records[&r.name]["candidates"] = result.candidates.into();
            for (j, row) in result.rows.into_iter().enumerate() {
                layout["assets"][format!("{}_{j}", URL_SAFE_NO_PAD.encode(r.name.as_bytes()))] = row
            }
        }
    }
    save(&folder.join("layout.json"), &layout)?;
    save(&folder.join("blocks.json"), &blocks(&layout))?;
    Ok(records)
}
