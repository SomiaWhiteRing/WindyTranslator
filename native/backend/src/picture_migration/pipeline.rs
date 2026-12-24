//! The natural picture-text migration pipeline. This module is wired to the
//! application only after the new source, fields, and renderer tests pass.
use super::{
    fields,
    glyph::GlyphCatalog,
    joining, locator, paper, render,
    roles::{self, FrameIndex, ProgramRoles, Resource, ResourceCatalog, RuntimeBanks},
    source::SourceRaster,
    spool::AssetSpool,
    types::*,
};
use crate::{
    project::{list, map, s},
    raster,
    storage::{atomic, child, object, save, Paths},
    Events,
};
use anyhow::{ensure, Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Write, path::Path};

pub(crate) const SCHEMA: u64 = 2;

#[derive(Debug, Default)]
pub(crate) struct AssetResult {
    pub rows: Vec<Value>,
    pub candidates: Vec<Value>,
    pub roles: Vec<RoleEvidence>,
    pub(crate) shared: Vec<paper::SharedBand>,
}

pub(crate) fn near_role(
    role: &RoleEvidence,
    frame: FrameSpec,
    image: &ScanImage,
) -> Option<RoleEvidence> {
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

// An opt-in diagnosis for the isolated test binary, not a product logging
// or recognition input. It observes only bounded, explicitly listed assets
// from the same naturally scanned frame and writes to the fresh test output.
#[cfg(test)]
mod isolated_trace {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeSet, path::PathBuf, sync::OnceLock};
    struct Capture {
        names: BTreeSet<String>,
        directory: PathBuf,
    }
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    pub(super) fn start(manifest: &Path, directory: &Path) -> Result<()> {
        let bytes = fs::read(manifest)?;
        ensure!(bytes.len() <= 131072, "trace list too large");
        let list: Vec<String> = serde_json::from_slice(&bytes)?;
        ensure!(
            !list.is_empty() && list.len() <= 128,
            "trace list must name one to 128 actual resources"
        );
        let names = list
            .into_iter()
            .map(|name| {
                let p = Path::new(&name);
                ensure!(
                    !name.is_empty()
                        && !p.is_absolute()
                        && p.components()
                            .all(|c| matches!(c, std::path::Component::Normal(_))),
                    "trace resource must be an exact relative catalog name"
                );
                Ok(name)
            })
            .collect::<Result<BTreeSet<_>>>()?;
        fs::create_dir(directory)?;
        ensure!(
            CAPTURE
                .set(Capture {
                    names,
                    directory: directory.to_owned()
                })
                .is_ok(),
            "trace already configured"
        );
        Ok(())
    }
    fn variant(v: &GlyphVariant) -> Value {
        json!({"ch":v.ch,"face":v.face,"bearing":v.bearing,"advance":v.advance,
            "bold":v.bold,"kind":v.kind,"cropped_bottom":v.cropped_bottom,"missing_column":v.missing_column})
    }
    fn hit(h: &GlyphHit) -> Value {
        json!({"left":h.left,"right":h.right,"top":h.top,"height":h.shape.height,
            "columns":h.shape.columns,"shape_area":h.shape.area,"anchor":h.shape.anchor,
            "clipped":h.shape.clipped,"baseline":h.baseline,"nominal_size":h.line_size,
            "planes":h.planes.iter().map(|v|format!("{v:?}")).collect::<Vec<_>>(),
            "variants":h.shape.variants.iter().map(variant).collect::<Vec<_>>()})
    }
    pub(super) fn enabled(resource: &Resource) -> bool {
        CAPTURE
            .get()
            .is_some_and(|cfg| cfg.names.contains(&resource.name))
    }
    pub(super) fn rows(
        resource: &Resource,
        image: &ScanImage,
        proved: &[ProvedLine],
    ) -> Option<Vec<Value>> {
        let cfg = CAPTURE.get()?;
        if !cfg.names.contains(&resource.name) {
            return None;
        }
        Some(proved.iter().map(|p|{
            let l=&p.line;
            let letters=l.letters.iter().map(|g|{
                let mut v=hit(&g.hit);
                v["selected"]=g.variant.as_ref().map(variant).unwrap_or(Value::Null);
                v["unresolved"]=json!(g.unresolved);
                v["origin"]=json!(g.origin());v["end"]=json!(g.end());v["dy"]=json!(g.dy);
                v
            }).collect::<Vec<_>>();
            json!({"text":l.text(),"confirmed_text":l.confirmed_text(),"top":l.top,"size":l.size,
                "nominal_box":l.rect(),"column_start":l.column_start,"column_end":l.column_end,
                "strip":l.strip,"unknown":l.unread,"letters":letters,
                "proof_rect":p.rect,"physical_proof_rect":physical_rect(image,p.rect).ok(),
                "proof_issue":p.issue,"paper_kind":p.paper.as_ref().map(|v|v.kind),
                "primary":p.ink,"layers":p.layers.iter().map(|v|json!({"kind":v.kind,"mask":v.mask})).collect::<Vec<_>>(),
                "protected":p.protected})
        }).collect())
    }
    pub(super) fn groups(image: &ScanImage, groups: &[FieldProposal]) -> Vec<Value> {
        groups.iter().map(|p|json!({"text":p.text,"rect":p.rect,"physical_rect":physical_rect(image,p.rect).ok(),"status":p.status,
            "kind":p.kind,"issues":p.issues,"rows":p.lines.iter().map(|l|json!({"text":l.line.text(),"rect":l.rect,"issue":l.issue})).collect::<Vec<_>>() })).collect::<Vec<_>>()
    }
    pub(super) fn finish(
        resource: &Resource,
        plan: &AssetPlan,
        image: &ScanImage,
        frame: FrameSpec,
        shared: bool,
        locator_hits: &[GlyphHit],
        rows: Option<Vec<Value>>,
        attempts: Vec<Option<Vec<Value>>>,
        prefix_veto: Vec<Option<Vec<Value>>>,
        reading_rivals: Option<Value>,
        post_grid: Option<Vec<Value>>,
        final_exchange: Vec<Value>,
        grouped: Vec<Value>,
    ) -> Result<()> {
        let Some(rows) = rows else { return Ok(()) };
        let cfg = CAPTURE.get().context("missing trace config")?;
        let digest = format!("{:x}", Sha256::digest(resource.name.as_bytes()));
        let name = format!(
            "{digest}-{}-{}-{}.json",
            frame.rect.left,
            frame.rect.top,
            if shared { "shared" } else { "initial" }
        );

        save(
            &cfg.directory.join(name),
            &json!({"source":plan.identity,"frame":frame,"transform":image.transform,
            "phase":if shared{"shared"}else{"initial"},"locator_hit_count":locator_hits.len(),
            "locator_hits_truncated":locator_hits.len()>20000,
            "locator_hits":locator_hits.iter().take(20000).map(hit).collect::<Vec<_>>(),
            "chosen_lines":rows,"actual_proof_attempts":attempts,"prefix_veto":prefix_veto,"reading_rivals":reading_rivals,"post_grid_chosen_lines":post_grid,"groups":grouped,"final_exchange":final_exchange}),
        )
    }
}
#[cfg(test)]
pub(crate) fn start_isolated_trace(manifest: &Path, directory: &Path) -> Result<()> {
    isolated_trace::start(manifest, directory)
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
    out.roles = plan.roles.clone();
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
        #[cfg(test)]
        let capture = isolated_trace::enabled(resource);
        #[cfg(test)]
        joining::start_reading_rivals_trace(capture);
        let lines = joining::join(&image, &hits, glyphs)?;
        #[cfg(test)]
        let trace_reading_rivals = joining::take_reading_rivals_trace();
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
        for role in banks.protect_keyboard(source, &cells) {
            if !out.roles.contains(&role) {
                out.roles.push(role.clone());
            }
            if !roles.contains(&role) {
                roles.push(role);
            }
        }
        let local_roles = roles
            .iter()
            .filter_map(|r| near_role(r, frame, &image))
            .collect::<Vec<_>>();
        let mut proved = vec![];
        #[cfg(test)]
        let mut trace_attempts = Vec::new();
        #[cfg(test)]
        let mut trace_prefix_veto = Vec::new();
        for line in &lines {
            #[cfg(test)]
            paper::start_proof_trace(capture);
            let mut p = paper::prove_line(&image, line, tables, &plan.identity.fingerprint);
            #[cfg(test)]
            if capture {
                trace_attempts.push(paper::take_proof_trace());
            }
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
            #[cfg(test)]
            joining::start_prefix_veto_trace(capture);
            let decorations = joining::edge_guards(&image, &p, glyphs);
            #[cfg(test)]
            if capture {
                trace_prefix_veto.push(joining::take_prefix_veto_trace());
            }
            p.protected.extend(decorations);
            proved.push(p);
        }
        #[cfg(test)]
        let trace_rows = isolated_trace::rows(resource, &image, &proved);
        let cells = super::grid::recover(
            &image,
            &proved,
            glyphs,
            &local_roles,
            &plan.identity.fingerprint,
        )?;
        super::grid::integrate(&mut proved, cells);
        #[cfg(test)]
        let trace_post_grid = isolated_trace::rows(resource, &image, &proved);
        let fields = fields::fields(&image, proved, &local_roles)?;
        #[cfg(test)]
        let mut trace_final = Vec::new();
        #[cfg(test)]
        let trace_groups = if capture {
            isolated_trace::groups(&image, &fields)
        } else {
            Vec::new()
        };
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
                    Ok(field) => {
                        let row = exchange_row(&field, resource)?;
                        #[cfg(test)]
                        if capture {
                            trace_final.push(json!({"status":"Confirmed","text":row["text"],"x":row["x"],"y":row["y"],"width":row["width"],"height":row["height"]}));
                        }
                        out.rows.push(row);
                    }
                    Err(e) => {
                        #[cfg(test)]
                        if capture {
                            trace_final.push(json!({"status":"Pending","text":p.text,"physical_rect":physical_rect(&image,p.rect).ok(),"issue":format!("{e:#}")}));
                        }
                        out.candidates.push(reason(
                            &plan.identity,
                            frame,
                            &image,
                            &p,
                            Some(format!("{e:#}")),
                        ));
                    }
                }
            } else {
                #[cfg(test)]
                if capture {
                    trace_final.push(json!({"status":p.status,"text":p.text,"physical_rect":physical_rect(&image,p.rect).ok(),"issues":p.issues}));
                }
                out.candidates
                    .push(reason(&plan.identity, frame, &image, &p, None))
            }
        }
        #[cfg(test)]
        isolated_trace::finish(
            resource,
            plan,
            &image,
            frame,
            shared.is_some(),
            &hits,
            trace_rows,
            trace_attempts,
            trace_prefix_veto,
            trace_reading_rivals,
            trace_post_grid,
            trace_final,
            trace_groups,
        )?;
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
type BlockRows = BTreeMap<String, Vec<(usize, usize, String)>>;

fn append_block(files: &mut BlockRows, id: &str, r: &Value) {
    if r["recognition_schema"] != SCHEMA || r.get("evidence").is_none() {
        return;
    }
    let Some(text) = r["text"].as_str() else {
        return;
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
fn finish_blocks(files: BlockRows) -> Value {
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
pub(crate) fn blocks(layout: &Value) -> Value {
    let mut files = BlockRows::new();
    for (id, row) in map(&layout["assets"]) {
        append_block(&mut files, id, row);
    }
    finish_blocks(files)
}
pub(super) fn spool_blocks(spool: &AssetSpool) -> Result<Value> {
    let mut files = BlockRows::new();
    spool.for_each(|id, row| {
        append_block(&mut files, id, row);
        Ok(())
    })?;
    Ok(finish_blocks(files))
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
fn classify(picture_types: &mut Value, name: &str, rows: &[Value]) {
    if rows.is_empty() {
        if let Some(map) = picture_types.as_object_mut() {
            map.remove(name);
        }
    } else {
        picture_types[name] = if rows.iter().all(|r| r["kind"] == "banner") {
            "banner"
        } else {
            "complex"
        }
        .into();
    }
}
/// Cross-source banner classification remains one whole-project decision.
/// It reads only single-row candidates from their completed source spools.
pub(super) fn certify_banners(
    assets: &mut AssetSpool,
    picture_types: &mut Value,
    catalog: &ResourceCatalog,
    load: impl Fn(&Resource) -> Result<SourceRaster>,
) -> Result<()> {
    // The old format distinguished fitted banners from coincidentally tight
    // members of fixed-width strip families. Compare actual cap bytes across
    // each full family before granting width-changing capability.
    let mut families =
        BTreeMap::<render::BannerFamily, Vec<(String, bool, render::BannerEvidence)>>::new();
    for r in &catalog.files {
        let Some(row) = assets.single(&r.name)? else {
            continue;
        };
        let record: render::FieldRecord = serde_json::from_value(row["evidence"].clone())?;
        if record.source.height != 32 && record.source.height != 64 {
            continue;
        }
        let source = load(r)?;
        let view = source.view(record.frame.rect, record.transform.scale == 2)?;
        if let Some((family, tight, proof)) = render::banner_probe(&view, &record) {
            families
                .entry(family)
                .or_default()
                .push((r.name.clone(), tight, proof));
        }
    }
    for members in families.into_values() {
        if members.iter().all(|(_, tight, _)| *tight) {
            for (name, _, proof) in members {
                let mut row = assets
                    .single(&name)?
                    .context("missing single banner source")?;
                row["kind"] = "banner".into();
                row["evidence"]["kind"] = serde_json::to_value(FieldKind::Banner)?;
                row["evidence"]["banner"] = serde_json::to_value(proof)?;
                assets.update_single(&name, row)?;
                picture_types[&name] = "banner".into();
            }
        }
    }
    Ok(())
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
    // Report the actual recognizer's live providers, not a separate font probe.
    // Only identities/counts are persisted, never font files or glyph pixels.
    save(&folder.join("font-sources.json"), &glyphs.sources)?;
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
    let mut assets = AssetSpool::new(folder)?;
    let mut picture_types = json!({});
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
            Ok((json!({"schema":SCHEMA,"source":plan.identity.fingerprint,"size":[raster.width,raster.height],"roles":result.roles,"frames":plan.frames,"candidates":result.candidates}),result))
        }).collect::<Result<Vec<_>>>()?;
        for (r, (record, mut found)) in batch.iter().zip(scanned) {
            for observation in found.shared.drain(..) {
                groups
                    .entry(observation.key())
                    .or_default()
                    .push(observation)
            }
            records[&r.name] = record;
            classify(&mut picture_types, &r.name, &found.rows);
            assets.insert(&r.name, &found.rows)?;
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
            classify(&mut picture_types, &r.name, &result.rows);
            records[&r.name]["candidates"] = result.candidates.into();
            records[&r.name]["roles"] = serde_json::to_value(result.roles)?;
            assets.replace(&r.name, &result.rows)?;
        }
    }
    // Global role, font and shared-paper evidence was kept for every
    // original source through both passes. None of it is consumed by the
    // banner family or final layout encoding; release it before serialization.
    drop(groups);
    drop(banks);
    drop(program);
    drop(frame_index);
    drop(tables);
    drop(glyphs);
    certify_banners(&mut assets, &mut picture_types, &catalog, &load)?;
    drop(catalog);
    let blocks = spool_blocks(&assets)?;
    assets.save_outputs(folder, SCHEMA, &picture_types, &blocks)?;
    Ok(records)
}

/// Source corrections deliberately go through original pixels, explicit
/// frame ownership, actual glyph variants and the same formal field writer.
/// Existing layout geometry is not used as a guessed foreground mask.
pub(crate) fn manual_rows(
    p: &crate::project::Project,
    name: &str,
    modules: &Path,
    area: Option<[i32; 4]>,
    text: &str,
) -> Result<Vec<Value>> {
    let entry = &p.album.records[name];
    ensure!(
        entry["schema"] == SCHEMA,
        "旧图片布局已弃用；请从原图重新导出"
    );
    let catalog = ResourceCatalog::discover(&p.paths.game, &p.album.names)?;
    let resource = catalog
        .files
        .iter()
        .find(|r| r.name == name)
        .context("原图片资源身份不存在")?;
    let source = SourceRaster::read(&raster::path(p, name, false)?)?;
    let identity = source.identity(name);
    ensure!(
        entry["source"] == identity.fingerprint,
        "源图片与原生扫描记录不同"
    );
    let frames: Vec<FrameSpec> = serde_json::from_value(entry["frames"].clone())?;
    let mut roles: Vec<RoleEvidence> = serde_json::from_value(entry["roles"].clone())?;
    for guard in list(&p.album.decisions[name]["protected"]) {
        let [l, t, r, b]: [usize; 4] = serde_json::from_value(guard.clone())?;
        let rect = Rect::new(l, t, r, b);
        ensure!(rect.within(source.width, source.height), "无效用户保护域");
        roles.push(RoleEvidence {
            kind: RoleKind::UserProtected,
            rect: Some(rect),
            mask: None,
            detail: "用户保护区".into(),
        });
    }
    let settings = object(&p.paths.settings())?;
    let code = s(&settings["game_paths"][&p.paths.key]["source_encoding"]);
    ensure!(!code.is_empty() && code != "auto", "缺少实际源编码");
    let tables = SystemTables::load(&p.paths.game, modules, code)?;
    let glyphs = GlyphCatalog::build(modules)?;
    let plan = AssetPlan {
        identity: identity.clone(),
        frames: frames.clone(),
        roles: roles.clone(),
    };
    let Some([l, t, r, b]) = area else {
        ensure!(text.trim().is_empty(), "没有手选区域");
        let found = scan_source(
            resource,
            &source,
            &plan,
            &glyphs,
            &tables,
            &RuntimeBanks::default(),
        )?;
        return Ok(found.rows);
    };
    ensure!(l >= 0 && t >= 0 && r > l && b > t, "手选框无效");
    let raw = Rect::new(l as usize, t as usize, r as usize, b as usize);
    let mut owners = frames.iter().filter(|frame| frame.rect.contains_rect(raw));
    let frame = *owners.next().context("手选框不是一个完整可证原帧")?;
    ensure!(owners.next().is_none(), "手选框有多个原帧所有者");
    let image = source.view(frame.rect, frame.grid.is_none())?;
    let tr = image.transform;
    let deltas = [
        raw.left - tr.origin_x,
        raw.top - tr.origin_y,
        raw.right - tr.origin_x,
        raw.bottom - tr.origin_y,
    ];
    ensure!(
        deltas.iter().all(|&c| c % tr.scale == 0),
        "手选框没有对齐原像素"
    );
    let requested = Rect::from(deltas.map(|c| c / tr.scale));
    let local_roles = roles
        .iter()
        .filter_map(|r| near_role(r, frame, &image))
        .collect::<Vec<_>>();
    let selected = super::manual::select(
        &image,
        &glyphs,
        requested,
        text,
        &local_roles,
        &tables,
        &identity,
        frame,
    )?;
    let mut rows = Vec::new();
    for field in selected {
        if field.status != FieldStatus::Confirmed {
            continue;
        }
        let field = render::certify(&identity, frame, &image, field, &tables)?;
        let mut row = exchange_row(&field, resource)?;
        row["recognition_origin"] = "manual".into();
        rows.push(row);
    }
    ensure!(!rows.is_empty(), "手选位置没有完整、独立可证的文字字段");
    Ok(rows)
}

/// For the special clipped-first source imprint, verify the persisted source
/// mask against the exact actual glyph/retained-shadow reading again.
pub(crate) fn validate_initial_imprints(
    view: &ScanImage,
    record: &render::FieldRecord,
    catalog: &GlyphCatalog,
) -> Result<()> {
    if !record.lines.iter().any(|l| l.initial_imprint.is_some()) {
        return Ok(());
    }
    let hits = locator::locate(view, catalog)?;
    let rows = joining::join(view, &hits, catalog)?;
    for line in record.lines.iter().filter(|l| l.initial_imprint.is_some()) {
        let first = line.initial_imprint.unwrap();
        let expected = line
            .layers
            .iter()
            .find(|l| l.kind == LayerKind::Shadow)
            .context("首字缺投影")?;
        ensure!(
            rows.iter()
                .any(|r| r.confirmed_text().as_deref() == Some(&line.text)
                    && r.letters.first().is_some_and(|l| l.hit.rect() == first)
                    && joining::initial_cast(view, r, line.rect).as_ref() == Some(&expected.mask)),
            "首字原投影印记无法再次确证"
        );
    }
    Ok(())
}
