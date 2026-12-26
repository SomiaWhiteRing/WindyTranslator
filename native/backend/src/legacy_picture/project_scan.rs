//! f788 _ProjectScan scan_file/scan/post-filter order on original sources.
//! All region dictionaries here are freshly computed by the direct reader.
//! No old layout, placement/decision caches, script output, or backup writes
//! belong to this read-only stage.
use super::{
    decode, layout,
    project::{self, FrameRead, ProjectInputs},
    roles,
    types::DecodedBitmap,
};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    hash::Hash,
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct FreshRecognition<P> {
    pub scale: u8,
    pub regions: Vec<Value>,
    pub review: Vec<Value>,
    pub pending: Option<P>,
}
impl<P> Default for FreshRecognition<P> {
    fn default() -> Self {
        Self {
            scale: 1,
            regions: vec![],
            review: vec![],
            pending: None,
        }
    }
}
#[derive(Debug, Default, Clone)]
pub(crate) struct FreshProject {
    pub regions: IndexMap<String, Vec<Value>>,
    /// Independent read-only observations; never f788 fields or writer owners.
    pub supplemental_reads: BTreeMap<String, Vec<Value>>,
    pub inventory: IndexMap<String, Value>,
    /// Original file actually used for each successfully decoded asset.
    /// Later formal proof/writer must recheck the raw source fingerprint.
    pub source_paths: IndexMap<String, PathBuf>,
    pub diagnostics: Vec<Value>,
    /// Original f788 measurement and final fresh picture categories. Neither
    /// field is loaded from a previously saved layout.
    pub measured: IndexMap<String, String>,
    pub picture_types: IndexMap<String, String>,
    /// Fresh original field ordinal before the old keyboard filter. Retain
    /// holes exactly as original record_regions IDs did; never loaded from a layout.
    pub region_ordinals: IndexMap<String, Vec<usize>>,
    /// Actual old keyboard role rectangles removed from fresh fields. These
    /// remain protected in the physical source for the separate writer proof.
    pub protected_roles: IndexMap<String, Vec<super::native_source_types::Rect>>,
}
struct PendingSource<P> {
    name: String,
    raw: Vec<u8>,
    field: P,
}
fn backup_path(originals: &Path, name: &str) -> Result<PathBuf> {
    let name = Path::new(name);
    ensure!(
        name.components().all(|c| matches!(c, Component::Normal(_))),
        "unsafe original picture backup path"
    );
    Ok(originals.join(name))
}
pub(crate) fn actual_source(
    inputs: &ProjectInputs,
    name: &str,
    originals: &Path,
) -> Result<PathBuf> {
    let saved = backup_path(originals, name)?;
    if saved.is_file() {
        Ok(saved)
    } else {
        Ok(inputs
            .files
            .get(name)
            .context("unknown picture source")?
            .clone())
    }
}
/// Old startup explicitly refused a previously rendered picture with its
/// original missing. This is original source ownership, not legacy layout
/// compatibility. Caller supplies rendered filenames from the current
/// project state, never old layout records.
pub(crate) fn verify_originals(originals: &Path, rendered: &BTreeSet<String>) -> Result<()> {
    for name in rendered {
        ensure!(
            backup_path(originals, name)?.is_file(),
            "rendered picture missing original source: {name}"
        );
    }
    Ok(())
}
fn diagnostic(out: &mut FreshProject, file: &str, reason: &str, geometry: Value) {
    out.diagnostics
        .push(json!({"file":file,"reason":reason,"geometry":geometry}));
}
fn record_regions(out: &mut FreshProject, name: &str, mut regions: Vec<Value>, scale: u8) {
    for region in &mut regions {
        region["file"] = name.into();
        region["scale"] = scale.into();
    }
    let ordinals = out.region_ordinals.entry(name.into()).or_default();
    let next = ordinals.last().map_or(0, |n| n + 1);
    ordinals.extend(next..next + regions.len());
    out.regions.entry(name.into()).or_default().extend(regions);
}
fn remove_candidates(info: &mut Value) {
    if let Some(m) = info.as_object_mut() {
        m.remove("candidates");
    }
}
fn fresh_probe<P>(found: FreshRecognition<P>) -> Result<FrameRead> {
    ensure!(
        found.pending.is_none(),
        "sheet/conflict probe must not collect pending cross-image evidence"
    );
    Ok(FrameRead {
        scale: found.scale,
        regions: found.regions,
        review: found.review,
    })
}

/// Direct old serial commit order; concurrency is an independent optimization
/// to add only after equal stage receipts. `read` receives the original
/// decoded image, the exact old sheet/whole flag and whether the old caller
/// supplied a pending list. The reader itself enforces its single-whole-P
/// eligibility. `combine` and `finish` execute the original exposed-band
/// algorithm on original witnesses, never feed synthesized fields back into
/// reading or choose a new background because a source changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum CallKind {
    Whole,
    Sheet,
    GridDiagnostic,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct NaturalCall<'a> {
    pub source: &'a str,
    pub kind: CallKind,
    pub sheet: bool,
    pub pending: bool,
    pub review: bool,
    pub frame: Option<i64>,
    pub grid: Option<[usize; 2]>,
    pub rect: [usize; 4],
}
// Existing direct reader signature remains available; the context wrapper
// observes the same calls and supplies their true source/frame coordinates.
pub(crate) fn scan_project<P, K, Paper>(
    inputs: &ProjectInputs,
    originals: &Path,
    code: &str,
    japanese_source: bool,
    report_issues: bool,
    mut running: impl FnMut() -> Result<()>,
    mut read: impl FnMut(&DecodedBitmap, bool, bool) -> Result<FreshRecognition<P>>,
    key: impl Fn(&P) -> K,
    combine: impl FnMut(&[&P]) -> Option<Paper>,
    finish: impl FnMut(&DecodedBitmap, &P, &Paper) -> Result<Option<Value>>,
) -> Result<FreshProject>
where
    K: Hash + Eq,
{
    scan_project_with_context(
        inputs,
        originals,
        code,
        japanese_source,
        report_issues,
        |_| running(),
        |image, c| read(image, c.sheet, c.pending),
        key,
        combine,
        finish,
    )
}
// Kai uses integer cell extents. For ambiguous grids inspect the actual
// views separately; the unused right/bottom remainders and overlapping
// interpretations must never grant a writable owner.
fn inspect_grid_views<P>(
    image: &DecodedBitmap,
    name: &str,
    uses: &BTreeSet<project::FrameUse>,
    info: &mut Value,
    read: &mut impl FnMut(&DecodedBitmap, NaturalCall<'_>) -> Result<FreshRecognition<P>>,
    running: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    let (w, h) = (image.rgba.width, image.rgba.height);
    let mut views = BTreeSet::new();
    let mut incomplete = false;
    for &(cols, rows, frame) in uses {
        if (cols, rows) == (0, 0) {
            views.insert(([0, 0, w, h], false));
            continue;
        }
        if cols <= 0 || rows <= 0 || cols as usize > w || rows as usize > h || frame < 0 {
            incomplete = true;
            continue;
        }
        let (c, r) = (cols as usize, rows as usize);
        let (fw, fh) = (w / c, h / r);
        let n = c * r;
        if frame as usize > n {
            incomplete = true;
            continue;
        }
        let requested = if frame == 0 {
            0..n
        } else {
            frame as usize - 1..frame as usize
        };
        for i in requested {
            if views.len() >= 4096 {
                incomplete = true;
                break;
            }
            let (x, y) = (i % c * fw, i / c * fh);
            views.insert(([x, y, x + fw, y + fh], true));
        }
    }
    let mut observations = vec![];
    let mut seen = BTreeSet::new();
    for &(rect, sheet) in &views {
        running()?;
        let crop = decode::crop_image(image, rect)?;
        let found = fresh_probe(read(
            &crop,
            NaturalCall {
                source: name,
                kind: CallKind::GridDiagnostic,
                sheet,
                pending: false,
                review: false,
                frame: None,
                grid: None,
                rect,
            },
        )?)?;
        for r in found.regions {
            let Some(txt) = r["text"].as_str() else {
                continue;
            };
            let text = crate::raster::strip_colors(txt);
            if text.trim().is_empty() {
                continue;
            }
            let [l, t, x, y] = ["x", "y", "width", "height"]
                .map(|k| r[k].as_u64().unwrap_or(0) as usize * found.scale as usize);
            if x == 0 || y == 0 || l + x > rect[2] - rect[0] || t + y > rect[3] - rect[1] {
                continue;
            }
            let area = [l + rect[0], t + rect[1], l + x + rect[0], t + y + rect[1]];
            if seen.insert((area, text.clone())) {
                observations.push(json!({"origin":"supplemental-grid-view","scope":"frame","box":area,"frame_rect":rect,"text":text,"size":y,"scale":found.scale,"write_authorized":false,"blocking":false}));
            }
        }
    }
    info["grid_review"] = json!({"uses":uses,"views":views.len(),"complete":!incomplete});
    if !observations.is_empty() {
        info["candidates"] = Value::Array(observations)
    }
    Ok(())
}
pub(crate) fn scan_project_with_context<P, K, Paper>(
    inputs: &ProjectInputs,
    originals: &Path,
    code: &str,
    japanese_source: bool,
    report_issues: bool,
    mut progress: impl FnMut(usize) -> Result<()>,
    mut read: impl FnMut(&DecodedBitmap, NaturalCall<'_>) -> Result<FreshRecognition<P>>,
    key: impl Fn(&P) -> K,
    mut combine: impl FnMut(&[&P]) -> Option<Paper>,
    mut finish: impl FnMut(&DecodedBitmap, &P, &Paper) -> Result<Option<Value>>,
) -> Result<FreshProject>
where
    K: Hash + Eq,
{
    let mut out = FreshProject::default();
    let mut pending = IndexMap::<K, Vec<PendingSource<P>>>::new();
    let vertical = project::vertical_picture_banks(&inputs.game, code);
    let ldb = inputs.game.join("RPG_RT.ldb");
    let single = if japanese_source {
        roles::programmed_single_cell_banks(&ldb, false)
    } else {
        BTreeSet::new()
    };
    let padded = if japanese_source {
        roles::programmed_single_cell_banks(&ldb, true)
    } else {
        BTreeSet::new()
    };
    let (bank_images, bank_shapes) = if japanese_source {
        project::runtime_character_images(inputs, &single, code)?
    } else {
        (BTreeSet::new(), BTreeSet::new())
    };
    for (file_index, name) in inputs.files.keys().enumerate() {
        let mut running = || progress(file_index);
        running()?;
        let physical = inputs.files.get(name).unwrap();
        let source = actual_source(inputs, name, originals)?;
        let uses = inputs.uses(name)?;
        let mut info = json!({"used":!uses.is_empty()});
        let raw = match fs::read(&source) {
            Ok(v) => v,
            Err(_) => {
                info["issue"] = "decode".into();
                if report_issues {
                    diagnostic(&mut out, name, "decode", json!({}));
                }
                out.inventory.insert(name.clone(), info);
                continue;
            }
        };
        let image = match decode::load_image(&raw) {
            Ok(v) => v,
            Err(_) => {
                info["issue"] = "decode".into();
                if report_issues {
                    diagnostic(&mut out, name, "decode", json!({}));
                }
                out.inventory.insert(name.clone(), info);
                continue;
            }
        };
        info["source"] = crate::raster::fingerprint(&raw).into();
        let (w, h) = (image.rgba.width, image.rgba.height);
        info["size"] = json!([w, h]);
        out.source_paths.insert(name.clone(), source);
        if !project::valid_grid(&uses) {
            info["issue"] = "invalid-grid".into();
            inspect_grid_views(&image, name, &uses, &mut info, &mut read, &mut running)?;
            if report_issues {
                let grids = uses
                    .iter()
                    .map(|&(c, r, _)| (c, r))
                    .collect::<BTreeSet<_>>();
                diagnostic(
                    &mut out,
                    name,
                    "invalid-grid",
                    json!({"grid_count":grids.len(),"grids":grids}),
                );
            }
            out.inventory.insert(name.clone(), info);
            continue;
        }
        let effective = project::effective_uses(inputs, name, &image, &vertical)?;
        let (c, r) = effective.iter().next().map_or((0, 0), |&(c, r, _)| (c, r));
        let (scale, regions) = if c != 0 && r != 0 {
            let result = project::read_frames_with_context(
                &image,
                c as usize,
                r as usize,
                &effective,
                japanese_source,
                |crop, sheet, location| {
                    running()?;
                    fresh_probe(read(
                        crop,
                        NaturalCall {
                            source: name,
                            kind: CallKind::Sheet,
                            sheet,
                            pending: false,
                            review: true,
                            frame: Some(location.number),
                            grid: Some(location.grid),
                            rect: location.rect,
                        },
                    )?)
                },
            )?;
            info["grid"] = json!(result.grid);
            if let Some(frames) = result.frames {
                info["frames"] = json!(frames);
            }
            if result.numbers > 0 {
                info["numbers"] = result.numbers.into();
            }
            if let Some(issue) = result.issue {
                info["issue"] = issue.into();
                if issue == "grid-size" {
                    inspect_grid_views(
                        &image,
                        name,
                        &effective,
                        &mut info,
                        &mut read,
                        &mut running,
                    )?;
                }
                if report_issues {
                    diagnostic(
                        &mut out,
                        name,
                        issue,
                        json!({"width":w,"height":h,"columns":c,"rows":r}),
                    );
                }
            }
            if !result.review.is_empty() {
                info["candidates"] = json!(result.review);
            }
            (1, result.regions)
        } else {
            if japanese_source && w.max(h) <= 16 && bank_images.contains(name) {
                info["issue"] = "runtime".into();
                out.inventory.insert(name.clone(), info);
                continue;
            }
            let found = read(
                &image,
                NaturalCall {
                    source: name,
                    kind: CallKind::Whole,
                    sheet: false,
                    pending: true,
                    review: true,
                    frame: None,
                    grid: None,
                    rect: [0, 0, w, h],
                },
            )?;
            if !found.review.is_empty() {
                info["candidates"] = json!(found.review);
            }
            // Old _unframed returns the accepted complete regions if any;
            // only otherwise does its first PendingField become a witness.
            if found.regions.is_empty() {
                if let Some(field) = found.pending {
                    // Preserve original pending collection and do not decode
                    // again from a potentially changed current image.
                    pending.entry(key(&field)).or_default().push(PendingSource {
                        name: name.clone(),
                        raw,
                        field,
                    });
                } else if japanese_source
                    && w.max(h) <= 13
                    && found.review.len() == 1
                    && found.review[0]["text"]
                        .as_str()
                        .is_some_and(|s| s.chars().count() == 1)
                {
                    info["issue"] = "single-cell".into();
                }
                out.inventory.insert(name.clone(), info);
                continue;
            }
            (found.scale, found.regions)
        };
        if regions.is_empty() {
            out.inventory.insert(name.clone(), info);
            continue;
        }
        if japanese_source && !(c != 0 || r != 0) && scale == 1 && regions.len() == 1 {
            let stem = project::fold(
                inputs
                    .actual(name)
                    .rsplit_once('.')
                    .map_or(inputs.actual(name), |(s, _)| s),
            );
            if project::is_program_cell(inputs, physical, &stem, &image, &regions[0], code, &padded)
            {
                info["issue"] = "runtime".into();
                out.inventory.insert(name.clone(), info);
                continue;
            }
        }
        record_regions(&mut out, name, regions, scale);
        // f788 scan_file immediately measures the fresh successful fields
        // (normal, no old edited-layout decision). The same dictionaries
        // remain the authoritative new result; the original bitmap is in
        // memory and has not been reconstructed from a translation.
        let fresh = out
            .regions
            .get_mut(name)
            .context("fresh recorded regions missing")?;
        layout::verify_file_spaces(fresh, &image, None)?;
        let measured = if fresh.len() == 1 && c == 0 {
            layout::single_picture_type(&image, &fresh[0], scale)?
        } else {
            "complex"
        };
        out.measured.insert(name.clone(), measured.into());
        out.inventory.insert(name.clone(), info);
    }
    let mut running = || progress(inputs.files.len());
    running()?;
    // Old scan() finishes only pending background proofs, never reruns
    // locator, joining or full recognition on any reconstructed asset.
    for records in pending.into_values() {
        if records.len() < 2 {
            continue;
        }
        running()?;
        let witnesses = records.iter().map(|v| &v.field).collect::<Vec<_>>();
        if let Some(paper) = combine(&witnesses) {
            for item in records {
                let original = decode::load_image(&item.raw)?;
                if let Some(row) = finish(&original, &item.field, &paper)? {
                    if let Some(info) = out.inventory.get_mut(&item.name) {
                        remove_candidates(info);
                    }
                    record_regions(&mut out, &item.name, vec![row], 1);
                }
            }
        }
    }
    // Old _ProjectScan.write invokes filter_cells on the completed fields of
    // this source (fresh regions only here; no historical edited-field cache).
    if japanese_source && bank_shapes.len() >= 48 {
        let names = out.regions.keys().cloned().collect::<Vec<_>>();
        for name in names {
            running()?;
            let Some(regions) = out.regions.get_mut(&name) else {
                continue;
            };
            if regions
                .iter()
                .map(|r| r["advances"].as_array().map_or(0, Vec::len))
                .sum::<usize>()
                < 48
            {
                continue;
            }
            let source = actual_source(inputs, &name, originals)?;
            // Old record_regions had already saved the exact original by
            // now. This read-only port deliberately defers that write, so
            // recheck path + raw fingerprint before post-filtering instead
            // of allowing newer disk pixels to classify older regions.
            ensure!(
                out.source_paths.get(&name) == Some(&source),
                "original picture path changed during scan: {name}"
            );
            let raw = fs::read(&source)?;
            ensure!(
                out.inventory[&name]["source"].as_str()
                    == Some(crate::raster::fingerprint(&raw).as_str()),
                "original picture pixels changed during scan: {name}"
            );
            let image = decode::load_image(&raw)?;
            let entries = regions
                .iter()
                .enumerate()
                .map(|(i, r)| (i.to_string(), r.clone()))
                .collect::<IndexMap<_, _>>();
            let removed = project::keyboard_cells(&entries, &image, &bank_shapes)?
                .into_iter()
                .collect::<BTreeSet<_>>();
            if removed.is_empty() {
                continue;
            }
            let ordinals = out
                .region_ordinals
                .get_mut(&name)
                .context("missing original fresh ordinals")?;
            ensure!(
                ordinals.len() == entries.len(),
                "original ordinal/source row mismatch"
            );
            let mut retained_ordinals = vec![];
            let mut retained = vec![];
            for ((k, v), &ordinal) in entries.into_iter().zip(ordinals.iter()) {
                if removed.contains(&k) {
                    let n = |key: &str| -> Result<usize> {
                        Ok(usize::try_from(
                            v[key].as_u64().context("missing keyboard role geometry")?,
                        )?)
                    };
                    let (x, y, w, h, scale) =
                        (n("x")?, n("y")?, n("width")?, n("height")?, n("scale")?);
                    let right = x.checked_add(w).context("keyboard role width overflow")?;
                    let bottom = y.checked_add(h).context("keyboard role height overflow")?;
                    let mul =
                        |v: usize| v.checked_mul(scale).context("keyboard role scale overflow");
                    let rect = super::native_source_types::Rect::new(
                        mul(x)?,
                        mul(y)?,
                        mul(right)?,
                        mul(bottom)?,
                    );
                    ensure!(
                        rect.within(image.rgba.width, image.rgba.height),
                        "keyboard role outside actual source"
                    );
                    out.protected_roles
                        .entry(name.clone())
                        .or_default()
                        .push(rect);
                } else {
                    retained.push(v);
                    retained_ordinals.push(ordinal);
                }
            }
            *ordinals = retained_ordinals;
            let info = out
                .inventory
                .get_mut(&name)
                .context("missing fresh picture inventory")?;
            remove_candidates(info);
            out.measured.shift_remove(&name);
            if retained.is_empty() {
                info["issue"] = "runtime".into();
            } else {
                info["controls"] = json!(retained
                    .iter()
                    .map(|r| r["limits"].clone())
                    .collect::<Vec<_>>());
            }
            *regions = retained;
        }
        out.regions.retain(|_, rows| !rows.is_empty());
        out.region_ordinals
            .retain(|_, ordinals| !ordinals.is_empty());
    }
    // f788 write() performs fresh family classification, text-space
    // verification and center layout after the pending and keyboard stages.
    // Pending successes intentionally have no early measured entry. The
    // original implementation would reopen its immediate original backup;
    // this read-only equivalent validates path+raw fingerprint for *every*
    // actual deferred layout load before using it.
    let paths = &out.source_paths;
    let inventory = &out.inventory;
    out.picture_types = layout::finalize_catalog_layout(&mut out.regions, &out.measured, |name| {
        let source = actual_source(inputs, name, originals)?;
        ensure!(
            paths.get(name) == Some(&source),
            "original picture path changed during layout: {name}"
        );
        let raw = fs::read(&source)?;
        ensure!(
            inventory[name]["source"].as_str() == Some(crate::raster::fingerprint(&raw).as_str()),
            "original picture pixels changed during layout: {name}"
        );
        decode::load_image(&raw)
    })?;
    Ok(out)
}

/// Old load_references command orchestration. The caller owns an actual
/// temporary output directory and the Rewriter runner; tests may inject
/// command receipts, never invent successful frame metadata.
#[derive(Debug, Clone)]
pub(crate) struct FrameReferenceResult {
    pub usages: BTreeMap<String, BTreeSet<project::FrameUse>>,
    pub map_index: Option<Value>,
}
pub(crate) fn load_references(
    frame_file: &Path,
    code: &str,
    inventory: Option<(&Path, Vec<String>)>,
    map_index: Option<&Path>,
    mut invoke: impl FnMut(&[String]) -> Result<()>,
) -> Result<FrameReferenceResult> {
    let frame = frame_file
        .to_str()
        .context("frame output path not Unicode")?;
    let base = [
        "-export",
        "-pictureframes",
        frame,
        "-readcode",
        code,
        "-filereadcode",
        code,
        "-miscreadcode",
        code,
    ]
    .map(str::to_owned)
    .to_vec();
    let mut map = None;
    if let Some((inventory, scope)) = inventory {
        let mut args = base.clone();
        args.extend([
            "-inventoryscripts".to_owned(),
            inventory
                .to_str()
                .context("inventory output path not Unicode")?
                .to_owned(),
        ]);
        args.extend(scope);
        if invoke(&args).is_err() || !frame_file.is_file() {
            // Original explicitly deletes a broken optional inventory, not
            // the actual project or valid frame, and retries frame-only.
            match fs::remove_file(inventory.join("inventory.json")) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            invoke(&base)?;
        }
    } else if let Some(index) = map_index {
        let mut args = base.clone();
        args.extend([
            "-picturemapindex".to_owned(),
            index
                .to_str()
                .context("map output path not Unicode")?
                .to_owned(),
        ]);
        if invoke(&args).is_ok() && frame_file.is_file() && index.is_file() {
            let raw = fs::read(index)?;
            map = Some(serde_json::from_slice(
                raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw),
            )?);
        } else {
            invoke(&base)?;
        }
    } else {
        invoke(&base)?;
    }
    ensure!(
        frame_file.is_file(),
        "RPGRewriter did not produce actual picture frame index"
    );
    Ok(FrameReferenceResult {
        usages: project::frame_usages(&fs::read(frame_file)?)?,
        map_index: map,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Two real original indexed PNGs with different visible dots. Stub
    /// recognition supplies only test Pending tokens; this proves the exact
    /// orchestration (not glyph correctness or a writable field).
    fn png(raw: &[u8]) -> Vec<u8> {
        let mut b = vec![];
        {
            let mut e = png::Encoder::new(&mut b, 8, 4);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(vec![0, 0, 0, 255, 255, 255]);
            e.write_header().unwrap().write_image_data(raw).unwrap();
        }
        b
    }
    #[test]
    fn scan_order_pending_only_finishes_original_witnesses_no_legacy_layout_read() {
        let d = tempfile::tempdir().unwrap();
        let g = d.path().join("game");
        let pics = g.join("Picture");
        fs::create_dir_all(&pics).unwrap();
        let mut a = vec![0; 32];
        a[9] = 1;
        let mut b = vec![0; 32];
        b[10] = 1;
        let mut c = vec![0; 32];
        c[11] = 1;
        fs::write(pics.join("a.png"), png(&a)).unwrap();
        fs::write(pics.join("b.png"), png(&b)).unwrap();
        fs::write(pics.join("c.png"), png(&c)).unwrap();
        // An actual legacy layout belonging to the test must not be loaded,
        // nor should this read-only stage create output or backups.
        fs::create_dir_all(g.join("StringScripts_Origin/PictureText")).unwrap();
        fs::write(
            g.join("StringScripts_Origin/PictureText/layout.json"),
            b"this is not a new layout",
        )
        .unwrap();
        let inputs =
            ProjectInputs::discover(&g, IndexMap::new(), std::collections::BTreeMap::new())
                .unwrap();
        let mut calls = 0;
        let mut finished = 0;
        let originals = d.path().join("originals");
        let out=scan_project(&inputs,&originals,"932",true,false,||Ok(()),|image,sheet,pending|{
            assert!(!sheet&&pending);calls+=1;
            let index=image.indices.as_ref().unwrap().data.iter().position(|&v|v!=0).unwrap();
            if index==11{return Ok(FreshRecognition{scale:1,regions:vec![json!({"text":"確定","x":1,"y":1,"width":2,"height":2,"advances":[[2]],"kind":"banner","limits":[1,1,3,3],"placement":{"align":"left","bounds":[1,1,3,3]}})],review:vec![],pending:Some(index)});}
            Ok(FreshRecognition::<usize>{scale:1,regions:vec![],review:vec![json!({"text":"読","box":[1,1,2,2]})],pending:Some(index)})
        },|_:&usize|0usize,|pending|{assert_eq!(pending,vec![&9,&10]);Some(99usize)},|original,index,paper|{
            assert_eq!(*paper,99);assert_eq!(original.indices.as_ref().unwrap().data.iter().position(|&v|v!=0),Some(*index));
            finished+=1;Ok(Some(json!({"text":"復原","x":1,"y":1,"width":2,"height":2,"advances":[[2]],"kind":"banner","limits":[1,1,3,3],"placement":{"align":"left","bounds":[1,1,3,3]}})))
        }).unwrap();
        assert_eq!(calls, 3);
        assert_eq!(finished, 2);
        assert_eq!(
            out.regions.keys().cloned().collect::<Vec<_>>(),
            vec!["c.png", "a.png", "b.png"]
        );
        assert_eq!(out.regions["a.png"][0]["file"], "a.png");
        assert!(out.inventory["a.png"].get("candidates").is_none());
        assert!(!originals.exists());
        assert_eq!(
            fs::read(g.join("StringScripts_Origin/PictureText/layout.json")).unwrap(),
            b"this is not a new layout"
        );
        assert_eq!(fs::read(pics.join("a.png")).unwrap(), png(&a));
    }
    fn ber(mut n: u32) -> Vec<u8> {
        let mut v = vec![(n & 127) as u8];
        n >>= 7;
        while n > 0 {
            v.push(((n & 127) as u8) | 128);
            n >>= 7;
        }
        v.reverse();
        v
    }
    fn blob(out: &mut Vec<u8>, b: &[u8]) {
        out.extend(ber(b.len() as u32));
        out.extend(b);
    }
    fn chunk(out: &mut Vec<u8>, tag: u32, b: &[u8]) {
        out.extend(ber(tag));
        blob(out, b);
    }
    fn real_event_bank(events: usize) -> Vec<u8> {
        let mut bank = ber(events as u32);
        for event in 1..=events {
            bank.extend(ber(event as u32));
            let mut script = vec![];
            for i in 0..48 {
                script.extend(ber(11110));
                script.push(0);
                blob(&mut script, format!("glyph{i}").as_bytes());
                script.extend(ber(14));
                let mut params = [0u32; 14];
                params[0] = event as u32;
                params[1] = 1;
                for v in params {
                    script.extend(ber(v));
                }
            }
            script.push(0);
            chunk(&mut bank, 0x16, &script);
            bank.push(0);
        }
        let mut db = b"\x0bLcfDataBase".to_vec();
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        db
    }
    fn indexed(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
        let mut b = vec![];
        {
            let mut e = png::Encoder::new(&mut b, w, h);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(vec![20, 25, 30, 230, 240, 250]);
            e.write_header().unwrap().write_image_data(raw).unwrap();
        }
        b
    }
    #[test]
    fn real_padded_event_bank_gate_is_wired_to_fresh_whole_recognition() {
        let d = tempfile::tempdir().unwrap();
        let g = d.path().join("game");
        let pics = g.join("Picture");
        fs::create_dir_all(&pics).unwrap();
        fs::write(g.join("RPG_RT.ldb"), real_event_bank(8)).unwrap();
        let mut raw = vec![0; 24 * 32];
        raw[9 * 24 + 8] = 1;
        fs::write(pics.join("glyph0.png"), indexed(24, 32, &raw)).unwrap();
        fs::write(pics.join("ordinary.png"), indexed(24, 32, &raw)).unwrap();
        raw[31 * 24] = 1;
        fs::write(pics.join("glyph1.png"), indexed(24, 32, &raw)).unwrap();
        let p = ProjectInputs::discover(&g, IndexMap::new(), BTreeMap::new()).unwrap();
        let out = scan_project::<(), (), ()>(
            &p,
            &d.path().join("originals"),
            "932",
            true,
            false,
            || Ok(()),
            |image, sheet, _| {
                assert!(!sheet && image.rgba.width == 24);
                // Fresh mechanical proof of the region's actual source
                // coordinates; text reader itself is tested separately.
                assert_eq!(image.indices.as_ref().unwrap()[(9, 8)], 1);
                Ok(FreshRecognition {
                    scale: 1,
                    regions: vec![
                        json!({"text":"字","x":8,"y":9,"width":8,"height":12,"advances":[[8]],"kind":"banner","limits":[8,9,16,21],"placement":{"align":"left","bounds":[8,9,16,21]}}),
                    ],
                    review: vec![],
                    pending: None,
                })
            },
            |_| (),
            |_| None,
            |_, _, _| Ok(None),
        )
        .unwrap();
        assert_eq!(out.inventory["glyph0.png"]["issue"], "runtime");
        assert!(!out.regions.contains_key("glyph0.png"));
        assert_eq!(
            out.regions.keys().cloned().collect::<Vec<_>>(),
            vec!["glyph1.png", "ordinary.png"]
        );
    }
    #[test]
    fn actual_small_bank_event_images_skip_reader_before_postfilter() {
        let d = tempfile::tempdir().unwrap();
        let g = d.path().join("game");
        let pics = g.join("Picture");
        fs::create_dir_all(&pics).unwrap();
        fs::write(g.join("RPG_RT.ldb"), real_event_bank(4)).unwrap();
        for i in 0..48 {
            let mut raw = vec![0; 144];
            raw[13] = 1;
            raw[14] = 1;
            raw[25] = 1;
            fs::write(pics.join(format!("glyph{i}.png")), indexed(12, 12, &raw)).unwrap();
        }
        fs::write(pics.join("ordinary.png"), indexed(12, 12, &[0; 144])).unwrap();
        let p = ProjectInputs::discover(&g, IndexMap::new(), BTreeMap::new()).unwrap();
        let mut calls = 0;
        let out = scan_project::<(), (), ()>(
            &p,
            &d.path().join("originals"),
            "932",
            true,
            false,
            || Ok(()),
            |image, _, _| {
                calls += 1;
                assert_eq!(image.indices.as_ref().unwrap().data, vec![0; 144]);
                Ok(FreshRecognition::default())
            },
            |_| (),
            |_| None,
            |_, _, _| Ok(None),
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(
            out.inventory
                .values()
                .filter(|v| v["issue"] == "runtime")
                .count(),
            48
        );
        assert!(out.regions.is_empty());
    }
    #[test]
    fn post_keyboard_filter_requires_the_same_original_and_48_real_bank_shapes() {
        let d = tempfile::tempdir().unwrap();
        let g = d.path().join("game");
        let pics = g.join("Picture");
        fs::create_dir_all(&pics).unwrap();
        fs::write(g.join("RPG_RT.ldb"), real_event_bank(4)).unwrap();
        let glyph = |i: usize| {
            let mut p = [false; 16];
            for x in 0..4 {
                p[x] = true;
                p[12 + x] = true;
            }
            for b in 0..6 {
                p[(1 + b / 3) * 4 + b % 3] = (i & (1 << b)) != 0;
            }
            p
        };
        let mut raw = vec![0; 16 * (48 * 8 + 8)];
        for i in 0..48 {
            let mut cell = vec![0; 144];
            let p = glyph(i);
            for y in 0..4 {
                for x in 0..4 {
                    if p[y * 4 + x] {
                        cell[(y + 2) * 12 + x + 2] = 1;
                        raw[(i * 8 + y + 1) * 16 + x + 1] = 1;
                    }
                }
            }
            fs::write(pics.join(format!("glyph{i}.png")), indexed(12, 12, &cell)).unwrap();
        }
        let keyboard = pics.join("keyboard.png");
        let source = indexed(16, 48 * 8 + 8, &raw);
        fs::write(&keyboard, &source).unwrap();
        let inputs = ProjectInputs::discover(&g, IndexMap::new(), BTreeMap::new()).unwrap();
        let run = |mutate: bool| {
            scan_project::<(), (), ()>(
                &inputs,
                &d.path().join("originals"),
                "932",
                true,
                false,
                || Ok(()),
                |image, _, _| {
                    assert_eq!(image.rgba.width, 16);
                    let rows=(0..48).map(|i|json!({"text":"字","x":1,"y":i*8+1,"width":4,"height":4,"advances":[[4]],"kind":"banner","limits":[1,i*8+1,5,i*8+5],"placement":{"align":"left","bounds":[1,i*8+1,5,i*8+5]}})).collect();
                    if mutate {
                        let mut changed = raw.clone();
                        changed[0] = 1;
                        fs::write(&keyboard, indexed(16, 48 * 8 + 8, &changed))?;
                    }
                    Ok(FreshRecognition {
                        scale: 1,
                        regions: rows,
                        review: vec![],
                        pending: None,
                    })
                },
                |_| (),
                |_| None,
                |_, _, _| Ok(None),
            )
        };
        let safe = run(false).unwrap();
        assert_eq!(safe.inventory["keyboard.png"]["issue"], "runtime");
        assert!(!safe.regions.contains_key("keyboard.png"));
        let stale = run(true).unwrap_err();
        assert!(format!("{stale:#}").contains("changed during scan"));
    }
    #[test]
    fn rendered_source_must_have_real_original_backup() {
        let d = tempfile::tempdir().unwrap();
        let names = BTreeSet::from(["a.png".to_owned()]);
        assert!(verify_originals(d.path(), &names).is_err());
        fs::write(d.path().join("a.png"), b"original bytes").unwrap();
        verify_originals(d.path(), &names).unwrap();
    }
    #[test]
    fn fresh_project_calls_original_layout_measurement_before_final_categories() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let game = d.path().join("game");
        let pics = game.join("Picture");
        fs::create_dir_all(&pics).unwrap();
        let mut raw = vec![0; 20 * 8];
        raw[4 * 20 + 7] = 1;
        fs::write(pics.join("fresh.png"), indexed(20, 8, &raw)).unwrap();
        let inputs = ProjectInputs::discover(&game, IndexMap::new(), BTreeMap::new()).unwrap();
        let out=scan_project::<(),(),()>(&inputs,&d.path().join("originals"),"932",true,false,||Ok(()),
            |im,_,_|{
                assert_eq!(im.indices.as_ref().unwrap()[(4,7)],1);
                let mut enc=flate2::write::ZlibEncoder::new(Vec::new(),flate2::Compression::default());enc.write_all(&[0;16*8])?;
                let background=enc.finish()?.iter().map(|b|format!("{b:02x}")).collect::<String>();
                Ok(FreshRecognition{scale:1,regions:vec![json!({"text":"字","x":4,"y":0,"width":8,"height":8,"kind":"fixed","advances":[[8]],"background":background,"limits":[4,0,12,8],"placement":{"align":"left","bounds":[4,0,12,8]}})],review:vec![],pending:None})
            },|_|(),|_|None,|_,_,_|Ok(None)).unwrap();
        assert_eq!(
            out.regions["fresh.png"][0]["text_space"],
            json!([4, 0, 20, 8])
        );
        assert_eq!(out.measured["fresh.png"], "banner");
        assert_eq!(out.picture_types["fresh.png"], "banner");
        assert!(!d.path().join("originals").exists());
    }
    #[test]
    fn trace_context_reports_actual_whole_sheet_and_diagnostic_read_domains() {
        let d = tempfile::tempdir().unwrap();
        let g = d.path().join("game");
        let pics = g.join("Picture");
        fs::create_dir_all(&pics).unwrap();
        for name in ["a.png", "b.png", "c.png"] {
            fs::write(pics.join(name), png(&[0; 32])).unwrap();
        }
        let frame=project::frame_usages(br#"{"b":[{"Item1":2,"Item2":1,"Item3":2}],"c":[{"Item1":0,"Item2":0,"Item3":0},{"Item1":2,"Item2":1,"Item3":1}]}"#).unwrap();
        let p = ProjectInputs::discover(&g, IndexMap::new(), frame).unwrap();
        let mut calls = vec![];
        let out = scan_project_with_context::<(), (), ()>(
            &p,
            &d.path().join("originals"),
            "932",
            true,
            true,
            |_| Ok(()),
            |im, c| {
                assert_eq!(
                    (im.rgba.width, im.rgba.height),
                    (c.rect[2] - c.rect[0], c.rect[3] - c.rect[1])
                );
                calls.push(serde_json::to_value(c).unwrap());
                Ok(FreshRecognition::default())
            },
            |_| (),
            |_| None,
            |_, _, _| Ok(None),
        )
        .unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0]["kind"], "Whole");
        assert_eq!(calls[0]["pending"], true);
        assert_eq!(calls[1]["kind"], "Sheet");
        assert_eq!(calls[1]["source"], "b.png");
        assert_eq!(calls[1]["frame"], 2);
        assert_eq!(calls[1]["grid"], json!([2, 1]));
        assert_eq!(calls[1]["rect"], json!([4, 0, 8, 4]));
        for c in &calls[2..] {
            assert_eq!(c["kind"], "GridDiagnostic");
            assert_eq!(c["source"], "c.png");
            assert_eq!(c["review"], false);
            assert_eq!(c["pending"], false);
            assert!(c["frame"].is_null());
        }
        assert_eq!(out.inventory["c.png"]["issue"], "invalid-grid");
        assert!(out.regions.is_empty());
    }
    #[test]
    fn optional_inventory_failure_retries_actual_frame_only() {
        let d = tempfile::tempdir().unwrap();
        let frame = d.path().join("frames.json");
        let inventory = d.path().join("inv");
        fs::create_dir_all(&inventory).unwrap();
        let mut calls = vec![];
        let result = load_references(
            &frame,
            "932",
            Some((&inventory, vec!["-mapnames".into(), "Y".into()])),
            None,
            |args| {
                calls.push(args.to_vec());
                if args.iter().any(|a| a == "-inventoryscripts") {
                    fs::write(inventory.join("inventory.json"), b"partial")?;
                    anyhow::bail!("optional failure")
                }
                assert!(!inventory.join("inventory.json").exists());
                fs::write(&frame, br#"{"picture":[{"Item1":2,"Item2":1,"Item3":1}]}"#)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(result.usages["picture"], BTreeSet::from([(2, 1, 1)]));
        assert!(calls[1].iter().all(|x| x != "-inventoryscripts"));
    }
}
