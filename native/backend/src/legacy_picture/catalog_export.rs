//! Fresh f788 catalog export, not an old layout reader. Region dictionaries
//! are recognized by the direct reader on actual originals; independently
//! proven native source/frame ownership is required before a new-schema ID
//! enters a translation block. Production publication is a separate commit.
use super::{
    decode,
    native_source::SourceRaster,
    native_source_types::{PixelColor, Rect, SourceIdentity},
    project::{self, FrameUse, ProjectInputs},
    project_scan::{self, FreshProject},
    types::{Matrix, SystemTables},
    write_gate::verify_source_effect_closure,
    write_proof::{verify_field_native, FieldFrame, FieldNativeProof},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
};

pub(crate) const SCHEMA: u32 = 3;
pub(crate) const READER: &str = "f788-direct-fresh";
const ID_PREFIX: &str = "lp3_";

/// From the current trusted original/rendered-source receipt, never old
/// layout/placements/decisions. A rendered image without this proof is not
/// safe to adopt as an original, even if a file called a backup exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OriginalReceipt {
    pub original_blake2b: String,
    pub rendered_blake2b: String,
}
#[derive(Debug, Clone)]
pub(crate) struct BackupSource {
    pub resource: String,
    pub source_path: PathBuf,
    pub current_path: PathBuf,
    pub source_fingerprint: String,
    pub current_fingerprint: String,
}
#[derive(Debug)]
pub(crate) struct FreshCatalog {
    pub layout: Value,
    pub blocks: IndexMap<String, String>,
    pub inventory: IndexMap<String, Value>,
    pub pending: IndexMap<String, Vec<Value>>,
    pub backup_sources: Vec<BackupSource>,
    /// Derived once from complete actual source order, not from script/UI
    /// selection. All original accepted siblings remain in the batch.
    pub assets_by_resource: IndexMap<String, Vec<String>>,
    game_root: PathBuf,
    originals_root: PathBuf,
}

fn sha(v: &[u8]) -> String {
    format!("{:x}", Sha256::digest(v))
}
fn row_sha(v: &Value) -> Result<String> {
    Ok(sha(&serde_json::to_vec(v)?))
}
fn fingerprint(v: &[u8]) -> String {
    crate::raster::fingerprint(v)
}
fn resource_id(name: &str, ordinal: usize, identity: &str) -> String {
    format!(
        "{ID_PREFIX}{}_{identity}_{ordinal}",
        URL_SAFE_NO_PAD.encode(name.as_bytes())
    )
}
fn field_identity(p: &FieldNativeProof, frame: FieldFrame) -> Result<String> {
    // Do not reuse a translated ID because text and ordinal happen to be
    // the same in a re-export of changed physical source/region. Alias
    // rebinding retains this ID only if the complete original proof stays.
    Ok(sha(&serde_json::to_vec(
        &json!({"source":p.source,"reader_region_sha256":p.region_sha256,
        "actual_frame":frame_value(frame),"bounds_px":p.bounds.xyxy(),"frame_px":p.frame.xyxy()}),
    )?))
}
fn ordinary_id(name: &str, ordinal: usize) -> String {
    format!("{}_{ordinal}", URL_SAFE_NO_PAD.encode(name.as_bytes()))
}
fn field_block(id: &str, text: &str) -> String {
    format!(
        "#PictureText# {} {id}\n{text}\n##\n",
        1 + text.bytes().filter(|&v| v == b'\n').count()
    )
}
fn n(v: &Value) -> Result<usize> {
    Ok(usize::try_from(
        v.as_u64().context("missing fresh geometry/index")?,
    )?)
}
fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(v) => v.as_u64().is_some_and(|v| v != 0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn physical_rect(r: &Value) -> Result<Rect> {
    let (x, y, w, h, s) = (
        n(&r["x"])?,
        n(&r["y"])?,
        n(&r["width"])?,
        n(&r["height"])?,
        n(&r["scale"])?,
    );
    ensure!(w > 0 && h > 0 && s > 0, "empty fresh physical field");
    let m = |v: usize| {
        v.checked_mul(s)
            .context("fresh field physical scale overflow")
    };
    Ok(Rect::new(
        m(x)?,
        m(y)?,
        m(x.checked_add(w).context("fresh field right overflow")?)?,
        m(y.checked_add(h).context("fresh field bottom overflow")?)?,
    ))
}
fn owned_path(root: &Path, path: &Path) -> Result<()> {
    ensure!(
        path.canonicalize()?.starts_with(root.canonicalize()?),
        "source escapes original project or backup root"
    );
    Ok(())
}
fn backup_path(root: &Path, name: &str) -> Result<PathBuf> {
    let p = Path::new(name);
    ensure!(
        p.components().all(|c| matches!(c, Component::Normal(_))),
        "unsafe original resource name"
    );
    Ok(root.join(p))
}
fn stem_for<'a>(actual: &'a str, physical: &Path) -> Result<&'a str> {
    let n = physical
        .extension()
        .and_then(|s| s.to_str())
        .context("missing actual picture format")?
        .len()
        + 1;
    actual
        .get(
            ..actual
                .len()
                .checked_sub(n)
                .context("short actual picture name")?,
        )
        .context("invalid actual source suffix boundary")
}
/// Independent actual Rewriter frame usages + real recognized numeric-bank
/// extent. A row may not create or supply the frame it is verified against.
fn frame_for(
    uses: &BTreeSet<FrameUse>,
    image: &super::types::DecodedBitmap,
    japanese: bool,
    row: &Value,
) -> Result<FieldFrame> {
    ensure!(
        project::valid_grid(uses),
        "conflicting original Rewriter frames"
    );
    let (c, r) = uses.iter().next().map_or((0, 0), |&(c, r, _)| (c, r));
    if c == 0 && r == 0 {
        ensure!(
            !truth(&row["grid"]) && !truth(&row["frame"]),
            "fresh row frame differs from actual whole-image read"
        );
        return Ok(FieldFrame::Whole);
    }
    let (c, r) = (usize::try_from(c)?, usize::try_from(r)?);
    let w = image.rgba.width;
    let h = image.rgba.height;
    ensure!(
        c > 0 && r > 0 && w % c == 0 && h % r == 0,
        "actual frame grid cannot safely divide native source"
    );
    let total = c.checked_mul(r).context("frame count overflow")?;
    let number = n(&row["frame"])?;
    ensure!(
        number > 0 && number <= total && row["grid"] == json!([c, r]),
        "fresh row grid/frame differs from actual Rewriter grid"
    );
    ensure!(
        uses.contains(&(c as i64, r as i64, 0))
            || uses.contains(&(c as i64, r as i64, number as i64)),
        "fresh row frame was not actually referenced"
    );
    if japanese {
        ensure!(
            number > project::numbered_sprite_frames(image, c, r)?,
            "fresh row belongs to original runtime number bank"
        );
    }
    Ok(FieldFrame::Grid {
        columns: c,
        rows: r,
        frame: number,
    })
}
fn mask_sha(m: &Matrix<bool>) -> String {
    let mut h = Sha256::new();
    h.update((m.width as u64).to_le_bytes());
    h.update((m.height as u64).to_le_bytes());
    for &v in &m.data {
        h.update([u8::from(v)]);
    }
    format!("{:x}", h.finalize())
}
fn pixel_sha(m: &Matrix<PixelColor>) -> String {
    let mut h = Sha256::new();
    h.update((m.width as u64).to_le_bytes());
    h.update((m.height as u64).to_le_bytes());
    for p in &m.data {
        h.update(p.rgba);
        match p.index {
            Some(i) => h.update([1, i]),
            None => h.update([0, 0]),
        }
    }
    format!("{:x}", h.finalize())
}
fn frame_value(frame: FieldFrame) -> Value {
    match frame {
        FieldFrame::Whole => json!({"kind":"whole"}),
        FieldFrame::Grid {
            columns,
            rows,
            frame,
        } => json!({"kind":"sheet","grid":[columns,rows],"frame":frame}),
    }
}
fn receipt(p: &FieldNativeProof, frame: FieldFrame, ordinal: usize, external: &[Rect]) -> Value {
    json!({"source":p.source,"original_ordinal":ordinal,"actual_frame":frame_value(frame),"frame_px":p.frame.xyxy(),"bounds_px":p.bounds.xyxy(),"scale":p.scale,"reader_region_sha256":p.region_sha256,"source_mask_sha256":{"primary":mask_sha(&p.primary),"shadow":mask_sha(&p.shadow),"allowed":mask_sha(&p.allowed),"protected":mask_sha(&p.protected),"native_actual":pixel_sha(&p.actual),"native_paper":pixel_sha(&p.paper)},"protected_rects_px":external,"inline_art":p.inline_art.iter().map(|a|json!({"number":a.number,"bounds_px":a.bounds.xyxy(),"native_actual_sha256":pixel_sha(&a.actual),"native_paper_sha256":pixel_sha(&a.paper),"nonpaper_sha256":mask_sha(&a.nonpaper)})).collect::<Vec<_>>()})
}
fn external_overlap(proof: &FieldNativeProof, rects: &[Rect]) -> bool {
    proof.primary.coords().any(|q| {
        let (y, x) = q;
        (proof.primary[q] || proof.shadow[q])
            && rects
                .iter()
                .any(|r| r.contains(proof.bounds.left + x, proof.bounds.top + y))
    })
}
fn pending_row(ordinal: usize, row: &Value, reason: &str) -> Result<Value> {
    Ok(
        json!({"state":"pending","kind":"fresh-reader-field-without-native-write-proof","ordinal":ordinal,"text":row["text"],"box":physical_rect(row).ok().map(Rect::xyxy),"grid":row["grid"],"frame":row["frame"],"reader_region_sha256":row_sha(row)?,"reason":reason}),
    )
}
fn valid_atlas(row: &Value, tables: &SystemTables) -> Result<()> {
    if !row["atlas"].is_null() {
        let i = n(&row["atlas"])?;
        ensure!(i < tables.atlases.len(), "fresh original atlas missing");
    }
    Ok(())
}
fn atlas_hex(tables: &SystemTables, i: usize) -> Result<String> {
    let t = tables
        .atlases
        .get(i)
        .context("fresh System atlas index missing")?;
    ensure!(
        t.len() == 20 && t.iter().all(|tile| tile.width == 16 && tile.height == 16),
        "invalid original System atlas geometry"
    );
    Ok(t.iter()
        .flat_map(|v| v.data.iter().flatten())
        .map(|v| format!("{v:02x}"))
        .collect())
}
/// f788 sorted used atlas indices, exact original bytes, deduplication and
/// remap. This layout is new schema; retain the pre-remap read receipt and
/// also bind the final render row, whose atlas index has a new compact domain.
fn compact_atlases(
    assets: &mut IndexMap<String, Value>,
    proofs: &mut IndexMap<String, Value>,
    tables: &SystemTables,
) -> Result<Vec<String>> {
    let used = assets
        .values()
        .filter(|r| !r["atlas"].is_null())
        .map(|r| n(&r["atlas"]))
        .collect::<Result<BTreeSet<_>>>()?;
    let mut result = vec![];
    let mut remap = BTreeMap::new();
    for i in used {
        let value = atlas_hex(tables, i)?;
        let j = if let Some(n) = result.iter().position(|v| v == &value) {
            n
        } else {
            let n = result.len();
            result.push(value);
            n
        };
        remap.insert(i, j);
    }
    for (key, row) in assets {
        if !row["atlas"].is_null() {
            let old = n(&row["atlas"])?;
            row["atlas"] = json!(*remap.get(&old).context("missing selected atlas map")?);
            proofs[key]["reader_atlas_index"] = json!(old);
            proofs[key]["atlas_sha256"] = json!(sha(&hex_bytes(&result[remap[&old]])?));
        }
        proofs[key]["render_region_sha256"] = json!(row_sha(row)?);
    }
    Ok(result)
}
fn hex_bytes(v: &str) -> Result<Vec<u8>> {
    ensure!(
        v.is_ascii() && v.len() % 2 == 0,
        "invalid atlas hexadecimal"
    );
    (0..v.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&v[i..i + 2], 16)?))
        .collect()
}
/// Exact old _picture_script_blocks reading order and frame grouping. New
/// field IDs use a distinct namespace; never reuse old translated IDs.
fn parts_by_frame(entries: &[(String, &Value)]) -> Result<IndexMap<String, String>> {
    let mut ordered = entries.to_vec();
    ordered.sort_by_key(|(_, r)| {
        (
            r["y"].as_i64().unwrap_or(i64::MAX),
            r["x"].as_i64().unwrap_or(i64::MAX),
        )
    });
    let mut parts = IndexMap::<String, Vec<String>>::new();
    for (id, r) in ordered {
        let suffix = if truth(&r["frame"]) {
            format!(
                "|{}x{}|{}",
                n(&r["grid"][0])?,
                n(&r["grid"][1])?,
                n(&r["frame"])?
            )
        } else {
            String::new()
        };
        let text = r["text"].as_str().context("fresh region text missing")?;
        parts
            .entry(suffix)
            .or_default()
            .push(field_block(&id, text));
    }
    Ok(parts
        .into_iter()
        .map(|(k, parts)| (k, parts.join("\n")))
        .collect())
}
fn insert_block(blocks: &mut IndexMap<String, String>, key: String, value: &str) -> Result<()> {
    if let Some(old) = blocks.get(&key) {
        ensure!(
            old == value,
            "ambiguous current picture script alias: {key}"
        );
    } else {
        blocks.insert(key, value.into());
    }
    Ok(())
}

/// Verify original ownership *before* scan_project chooses any existing
/// backup. A stale unrendered backup cannot silently replace the current
/// source, and a rendered resource requires explicit trusted source receipt.
pub(crate) fn verify_project_originals(
    inputs: &ProjectInputs,
    originals: &Path,
    known_rendered: &BTreeSet<String>,
    new_original_receipts: &BTreeMap<String, OriginalReceipt>,
) -> Result<()> {
    project_scan::verify_originals(originals, known_rendered)?;
    for name in known_rendered {
        ensure!(
            inputs.files.contains_key(name),
            "rendered resource missing current physical path: {name}"
        );
        ensure!(
            new_original_receipts.contains_key(name),
            "rendered picture lacks independent original/source receipt: {name}"
        );
    }
    for (name, current) in &inputs.files {
        owned_path(&inputs.game, current)?;
        let orig = backup_path(originals, name)?;
        if !orig.try_exists()? {
            ensure!(
                !known_rendered.contains(name),
                "rendered picture missing proven original: {name}"
            );
            continue;
        }
        ensure!(
            orig.is_file(),
            "original backup resource is not a file: {name}"
        );
        owned_path(originals, &orig)?;
        let o = fingerprint(&fs::read(orig)?);
        let c = fingerprint(&fs::read(current)?);
        if known_rendered.contains(name) {
            let r = &new_original_receipts[name];
            ensure!(
                o == r.original_blake2b,
                "rendered origin backup identity differs: {name}"
            );
            ensure!(
                c == r.original_blake2b || c == r.rendered_blake2b,
                "rendered picture current identity differs: {name}"
            );
        } else {
            ensure!(
                o == c,
                "stale original backup for unrendered current picture: {name}"
            );
        }
    }
    Ok(())
}
/// Build only from the fresh direct reader result and currently independently
/// proven originals. No old layout, old placement/decision/translation cache,
/// prior inventory or game write is read/written here.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_catalog(
    inputs: &ProjectInputs,
    fresh: &FreshProject,
    tables: &SystemTables,
    originals: &Path,
    code: &str,
    japanese: bool,
    known_rendered: &BTreeSet<String>,
    new_original_receipts: &BTreeMap<String, OriginalReceipt>,
    extra_protected: &BTreeMap<String, Vec<Rect>>,
) -> Result<FreshCatalog> {
    verify_project_originals(inputs, originals, known_rendered, new_original_receipts)?;
    let vertical = project::vertical_picture_banks(&inputs.game, code);
    let mut assets = IndexMap::<String, Value>::new();
    let mut proofs = IndexMap::<String, Value>::new();
    let mut resources = IndexMap::<String, Value>::new();
    let mut classes = IndexMap::<String, String>::new();
    let mut accepted = IndexMap::<String, Vec<String>>::new();
    let mut pending = IndexMap::<String, Vec<Value>>::new();
    let mut inventory = fresh.inventory.clone();
    let mut backup_sources = vec![];
    for (name, info) in &fresh.inventory {
        if let Some(rows) = info["candidates"].as_array() {
            if !rows.is_empty() {
                pending.insert(
                    name.clone(),
                    rows.iter()
                        .map(|v| json!({"state":"pending","kind":"reader-review","candidate":v}))
                        .collect(),
                );
            }
        }
    }
    for (name, rows) in &fresh.regions {
        let info = fresh
            .inventory
            .get(name)
            .context("fresh region lacks source inventory")?;
        let ordinals = fresh
            .region_ordinals
            .get(name)
            .context("missing original field ordinals")?;
        ensure!(
            ordinals.len() == rows.len() && ordinals.windows(2).all(|w| w[0] < w[1]),
            "invalid fresh field ordinal sequence"
        );
        if rows.is_empty() {
            continue;
        }
        let current = inputs
            .files
            .get(name)
            .context("fresh physical resource missing")?;
        owned_path(&inputs.game, current)?;
        let path = project_scan::actual_source(inputs, name, originals)?;
        ensure!(
            fresh.source_paths.get(name) == Some(&path),
            "actual original path changed since fresh read: {name}"
        );
        if &path != current {
            owned_path(originals, &path)?;
        }
        let raw = fs::read(&path)?;
        let source_fingerprint = fingerprint(&raw);
        ensure!(
            info["source"].as_str() == Some(&source_fingerprint),
            "actual original pixels changed since fresh read: {name}"
        );
        let current_fingerprint = if &path == current {
            source_fingerprint.clone()
        } else {
            fingerprint(&fs::read(current)?)
        };
        if !known_rendered.contains(name) {
            ensure!(
                current_fingerprint == source_fingerprint,
                "stale original backup for unrendered current picture: {name}"
            );
        }
        let image = decode::load_image(&raw)?;
        ensure!(
            info["size"] == json!([image.rgba.width, image.rgba.height]),
            "fresh original dimensions changed"
        );
        let raw_uses = inputs.uses(name)?;
        ensure!(
            info["used"] == json!(!raw_uses.is_empty()),
            "fresh reference inventory changed"
        );
        let uses = project::effective_uses(inputs, name, &image, &vertical)?;
        let native = match SourceRaster::from_bytes(raw) {
            Ok(v) => v,
            Err(e) => {
                for (&ordinal, row) in ordinals.iter().zip(rows) {
                    pending.entry(name.clone()).or_default().push(pending_row(
                        ordinal,
                        row,
                        &format!("native source cannot support independent write proof: {e}"),
                    )?);
                }
                continue;
            }
        };
        let identity: SourceIdentity = native.identity(name);
        ensure!(
            identity.fingerprint == source_fingerprint,
            "native decoder original identity differs"
        );
        let mut roles = fresh.protected_roles.get(name).cloned().unwrap_or_default();
        roles.extend_from_slice(extra_protected.get(name).map(Vec::as_slice).unwrap_or(&[]));
        roles.sort();
        roles.dedup();
        ensure!(
            roles.iter().all(|r| r.within(native.width, native.height)),
            "protected role outside actual source"
        );
        let rectangles = rows.iter().map(physical_rect).collect::<Result<Vec<_>>>()?;
        let mut ids = vec![];
        for (i, (&ordinal, row)) in ordinals.iter().zip(rows).enumerate() {
            let result = (|| -> Result<(FieldNativeProof, FieldFrame, Vec<Rect>)> {
                ensure!(
                    row["file"].as_str() == Some(name),
                    "fresh field resource name differs"
                );
                ensure!(
                    info["issue"].is_null(),
                    "fresh resource has blocking source issue"
                );
                valid_atlas(row, tables)?;
                let frame = frame_for(&uses, &image, japanese, row)?;
                let mut protected = roles.clone();
                protected.extend(rectangles.iter().enumerate().filter_map(|(j, r)| {
                    (i != j && r.intersect(rectangles[i]).is_some()).then_some(*r)
                }));
                protected.sort();
                protected.dedup();
                let proof = verify_field_native(&native, &identity, row, frame, &protected)?;
                verify_source_effect_closure(&native, &proof, row)?;
                ensure!(
                    !external_overlap(&proof, &protected),
                    "fresh word overlaps another original field/protected runtime role"
                );
                Ok((proof, frame, protected))
            })();
            match result {
                Err(e) => pending.entry(name.clone()).or_default().push(pending_row(
                    ordinal,
                    row,
                    &e.to_string(),
                )?),
                Ok((proof, frame, protected)) => {
                    let identity = field_identity(&proof, frame)?;
                    let id = resource_id(name, ordinal, &identity);
                    ensure!(
                        id != ordinary_id(name, ordinal) && !assets.contains_key(&id),
                        "fresh namespace/field identity collision"
                    );
                    let mut rec = receipt(&proof, frame, ordinal, &protected);
                    rec["field_identity_sha256"] = identity.into();
                    proofs.insert(id.clone(), rec);
                    assets.insert(id.clone(), row.clone());
                    ids.push(id);
                }
            };
        }
        if ids.is_empty() {
            continue;
        }
        let actual = inputs.actual(name);
        let stem = stem_for(actual, current)?;
        let preferred = inputs.preferred.get(&project::fold(stem)) == Some(current);
        resources.insert(name.clone(),json!({"source":identity,"actual":actual,"extensionless_alias":if preferred{Some(stem)}else{None},"actual_uses":uses,"original_runtime_rects_px":roles,"all_fresh_field_rects_px":rectangles}));
        let typ = fresh
            .picture_types
            .get(name)
            .context("missing original freshly classified picture type")?;
        classes.insert(name.clone(), typ.clone());
        accepted.insert(name.clone(), ids);
        backup_sources.push(BackupSource {
            resource: name.clone(),
            source_path: path,
            current_path: current.clone(),
            source_fingerprint,
            current_fingerprint,
        });
    }
    // Add independent read-only hints to the review UI only after all actual
    // original write owners, ordinals/proofs and original-source roles are fixed.
    // Never turn a high-colour crop palette into original-image write authority.
    for (name, rows) in &fresh.supplemental_reads {
        if rows.is_empty() || fresh.regions.contains_key(name) || accepted.contains_key(name) {
            continue;
        }
        let Some(info) = inventory.get_mut(name) else {
            continue;
        };
        if !info["candidates"].is_null() || !info["issue"].is_null() || !info["grid"].is_null() {
            continue;
        }
        info["candidates"] = json!(rows);
        pending.entry(name.clone()).or_default().extend(rows.iter().map(|v|json!({"state":"pending","kind":"supplemental-read","box":v["box"],"candidate":v,"reason":v["reason"]})));
    }
    // The raw old review is preserved. Additional unproved source fields are
    // explicitly pending and never receive script IDs. The new writer must
    // also honor inventory pending/protected ownership and revalidate source.
    for (name, rows) in &pending {
        inventory
            .get_mut(name)
            .context("pending resource lacks inventory")?["schema3_pending"] = json!(rows);
    }
    let mut blocks = IndexMap::new();
    for (name, ids) in &accepted {
        let entries = ids
            .iter()
            .map(|id| (id.clone(), &assets[id]))
            .collect::<Vec<_>>();
        let actual = inputs.actual(name);
        let physical = &inputs.files[name];
        let stem = stem_for(actual, physical)?;
        let preferred = inputs.preferred.get(&project::fold(stem)) == Some(physical);
        for (suffix, text) in parts_by_frame(&entries)? {
            insert_block(&mut blocks, format!("{actual}{suffix}"), &text)?;
            if preferred {
                insert_block(&mut blocks, format!("{stem}{suffix}"), &text)?;
            }
        }
    }
    let atlases = compact_atlases(&mut assets, &mut proofs, tables)?;
    let layout = json!({"schema":SCHEMA,"reader":READER,"id_namespace":ID_PREFIX,"assets":assets,"atlases":atlases,"picture_types":classes,"source_proofs":proofs,"resources":resources});
    Ok(FreshCatalog {
        layout,
        blocks,
        inventory,
        pending,
        backup_sources,
        assets_by_resource: accepted,
        game_root: inputs.game.canonicalize()?,
        originals_root: if originals.exists() {
            originals.canonicalize()?
        } else {
            std::path::absolute(originals)?
        },
    })
}

/// Prepare source backups in a unique **new** staging directory, never
/// modifying an existing original backup, current game image or published
/// layout. The production caller may commit this verified staging directory
/// with its own transaction; partial staging has no success receipt.
pub(crate) fn stage_original_backups(catalog: &FreshCatalog, staging: &Path) -> Result<Value> {
    ensure!(
        !staging.exists(),
        "original backup staging directory must be fresh"
    );
    let parent = staging
        .parent()
        .context("staging parent missing")?
        .canonicalize()?;
    let staging = parent.join(staging.file_name().context("staging filename missing")?);
    for p in [&catalog.game_root, &catalog.originals_root] {
        ensure!(
            !staging.starts_with(p) && !p.starts_with(&staging),
            "backup staging overlaps live game or published original root"
        );
    }
    for source in &catalog.backup_sources {
        for path in [&source.source_path, &source.current_path] {
            let p = path.canonicalize()?;
            ensure!(
                !p.starts_with(&staging) && !staging.starts_with(&p),
                "backup staging overlaps game original"
            );
        }
    }
    fs::create_dir(&staging)?;
    let mut out = IndexMap::<String, Value>::new();
    for source in &catalog.backup_sources {
        let raw = fs::read(&source.source_path)?;
        ensure!(
            fingerprint(&raw) == source.source_fingerprint,
            "original changed before backup staging: {}",
            source.resource
        );
        ensure!(
            fingerprint(&fs::read(&source.current_path)?) == source.current_fingerprint,
            "current image changed before backup staging: {}",
            source.resource
        );
        let dest = backup_path(&staging, &source.resource)?;
        fs::create_dir_all(dest.parent().context("backup resource parent")?)?;
        let temp = dest.with_file_name(format!(
            "{}.windy-copy",
            dest.file_name().unwrap().to_string_lossy()
        ));
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        f.write_all(&raw)?;
        f.sync_all()?;
        drop(f);
        ensure!(!dest.exists(), "backup staging resource collision");
        fs::rename(&temp, &dest)?;
        ensure!(
            fingerprint(&fs::read(&dest)?) == source.source_fingerprint,
            "staged original backup digest differs"
        );
        out.insert(source.resource.clone(),json!({"original_blake2b":source.source_fingerprint,"current_blake2b":source.current_fingerprint,"bytes":raw.len()}));
    }
    Ok(json!({"schema":SCHEMA,"reader":READER,"originals":out}))
}

#[cfg(test)]
mod tests {
    use super::super::{
        background::ExposedBand,
        font::{glyph_cells, LegacyFontIndex},
        project_scan::{scan_project_with_context, FreshRecognition},
        recognition::{recognize, PendingField},
        types::Matrix,
    };
    use super::*;
    fn actual_source_png(grid: bool) -> Result<(Vec<u8>, LegacyFontIndex)> {
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let cells = glyph_cells(&modules, None)?
            .into_iter()
            .filter(|c| c.face == 0)
            .collect::<Vec<_>>();
        let idx = LegacyFontIndex::from_cells(&cells);
        let (w, h) = (if grid { 192 } else { 96 }, 42);
        let start = if grid { 96 } else { 0 };
        let mut p = Matrix::filled(w, h, 0u8);
        let mut dots = vec![];
        let mut x = start + 8;
        for ch in "文字確認".chars() {
            let cell = &cells
                .iter()
                .find(|c| c.ch == ch)
                .context("Misaki fixture cell")?
                .cell;
            for (y, u) in cell.coords() {
                if cell[(y, u)] != 0 {
                    dots.push((10 + y, x + u));
                }
            }
            x += cell.width;
        }
        for (y, x) in &dots {
            p[(y + 1, x + 1)] = 2;
        }
        for (y, x) in dots {
            p[(y, x)] = 1;
        }
        let mut palette = vec![
            [13, 20, 90],
            [240, 240, 240],
            [8, 8, 8],
            [98, 21, 33],
            [215, 180, 30],
            [160, 160, 160],
            [80, 21, 40],
            [80, 180, 200],
            [40, 180, 80],
            [173, 39, 85],
        ];
        for i in 0..246usize {
            palette.push([i as u8, (i / 2) as u8, ((3 * i) % 256) as u8]);
        }
        let mut raw = vec![];
        {
            let mut e = png::Encoder::new(&mut raw, w as u32, h as u32);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(palette.into_iter().flatten().collect::<Vec<_>>());
            e.write_header()?.write_image_data(&p.data)?;
        }
        Ok((raw, idx))
    }
    #[test]
    fn product_keeps_old_positive_and_shows_supplement_as_readonly() -> Result<()> {
        use super::super::{decode, runtime};
        let td = tempfile::tempdir()?;
        let game = td.path().join("game");
        let originals = td.path().join("no-originals");
        fs::create_dir_all(game.join("Picture"))?;
        // Only the shipped source font: no RTP archive or installed game used.
        let modules = td.path().join("modules");
        fs::create_dir_all(modules.join("PictureFonts"))?;
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules/PictureFonts/misaki-gothic.zip"),
            modules.join("PictureFonts/misaki-gothic.zip"),
        )?;
        let (old, _) = actual_source_png(false)?;
        fs::write(game.join("Picture/old.png"), &old)?;
        let mut expanded = decode::load_image(&old)?.rgba;
        for i in 0..257 {
            expanded.data[i] = [(i % 256) as u8, (i / 256) as u8, 51, 255];
        }
        let mut high = vec![];
        {
            let mut enc = png::Encoder::new(&mut high, expanded.width as u32, expanded.height as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()?
                .write_image_data(&expanded.data.iter().flatten().copied().collect::<Vec<_>>())?;
        }
        fs::write(game.join("Picture/new.png"), &high)?;
        // Two independently closed rows on one truecolour resource exercise
        // the real multiple-selection path in the native review window.
        let mut double = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut double, expanded.width as u32, expanded.height as u32 * 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let pixels: Vec<_> = expanded.data.iter().cycle().take(expanded.data.len()*2)
                .flatten().copied().collect();
            enc.write_header()?.write_image_data(&pixels)?;
        }
        fs::write(game.join("Picture/double.png"), &double)?;
        // Unrelated, unresolved original indices around the very same glyphs:
        // recognizing their single physical colour does not prove a full text row or paper.
        let src = decode::load_image(&old)?;
        let mut isolated = src.indices.context("expected indexed source control")?;
        for y in 0..isolated.height {
            for x in 0..isolated.width {
                if isolated[(y, x)] != 1 {
                    isolated[(y, x)] = (11 + ((y * 61 + x * 37 + (y ^ x) * 7) % 83)) as u8;
                }
            }
        }
        let mut art = vec![];
        {
            let mut enc = png::Encoder::new(&mut art, isolated.width as u32, isolated.height as u32);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(src.palette.into_iter().flatten().collect::<Vec<_>>());
            enc.write_header()?.write_image_data(&isolated.data)?;
        }
        fs::write(game.join("Picture/reserved.png"), &art)?;
        let mut close = vec![];
        {
            let mut pal = (0..=255usize)
                .map(|n| {
                    [
                        116 + (n % 8) as u8,
                        122 + ((n / 8) % 8) as u8,
                        120 + ((n / 64) % 4) as u8,
                    ]
                })
                .collect::<Vec<_>>();
            pal[1] = [119, 126, 117];
            let mut enc = png::Encoder::new(&mut close, isolated.width as u32, isolated.height as u32);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(pal.into_iter().flatten().collect::<Vec<_>>());
            enc.write_header()?.write_image_data(&isolated.data)?;
        }
        fs::write(game.join("Picture/layer.png"), &close)?;
        let inputs = ProjectInputs::discover(&game, IndexMap::new(), Default::default())?;
        let (mut fresh, tables, _, _) =
            runtime::read_fresh(&inputs, &originals, &modules, "932", true, |_, _| Ok(()))?;
        assert_eq!(fresh.regions.len(), 1);
        assert_eq!(fresh.regions["old.png"][0]["text"], r"\C[#F0F0F0]文字確認");
        assert!(fresh.inventory["new.png"]["candidates"].is_null());
        assert_eq!(fresh.supplemental_reads["new.png"].len(), 1);
        assert_eq!(fresh.supplemental_reads["new.png"][0]["text"], "文字確認");
        let raw = super::super::residual_truecolor::RawFonts::new(&glyph_cells(&modules, None)?);
        let direct = super::super::residual_indexed::scan(&decode::load_image(&art)?, &raw);
        assert!(!direct.is_empty()); // same layer exists in reserved.png, but old review owns it.
        assert!(fresh.inventory["reserved.png"]["candidates"].is_array());
        assert!(!fresh.supplemental_reads.contains_key("reserved.png"));
        assert!(fresh.supplemental_reads.contains_key("layer.png"));
        let layer = &fresh.supplemental_reads["layer.png"];
        assert_eq!(layer.len(), 1);
        assert_eq!(layer[0]["text"], "文字確認");
        assert_eq!(layer[0]["complete_field"], false);
        assert_eq!(layer[0]["blocking"], false);
        assert_eq!(layer[0]["write_authorized"], false);
        let make = |f: &FreshProject| {
            build_catalog(
                &inputs,
                f,
                &tables,
                &originals,
                "932",
                true,
                &BTreeSet::new(),
                &BTreeMap::new(),
                &runtime::blocking_review_rects(f),
            )
        };
        let supplemented = make(&fresh)?;
        fresh.supplemental_reads.clear();
        let baseline = make(&fresh)?;
        assert_eq!(baseline.layout, supplemented.layout);
        assert_eq!(baseline.blocks, supplemented.blocks);
        assert_eq!(baseline.assets_by_resource, supplemented.assets_by_resource);
        assert_eq!(
            baseline.inventory["old.png"],
            supplemented.inventory["old.png"]
        );
        assert_eq!(
            baseline.inventory["reserved.png"],
            supplemented.inventory["reserved.png"]
        );
        assert_eq!(
            baseline.pending["reserved.png"],
            supplemented.pending["reserved.png"]
        );
        assert!(baseline.pending.get("layer.png").is_none());
        assert_eq!(
            supplemented.pending["layer.png"][0]["kind"],
            "supplemental-read"
        );
        assert_eq!(
            supplemented.inventory["layer.png"]["candidates"][0]["scope"],
            "isolated-color-span"
        );
        assert_eq!(supplemented.layout["assets"].as_object().unwrap().len(), 1);
        assert!(baseline.pending.get("new.png").is_none());
        assert_eq!(
            supplemented.pending["new.png"][0]["kind"],
            "supplemental-read"
        );
        assert_eq!(
            supplemented.inventory["new.png"]["candidates"][0]["write_authorized"],
            false
        );
        assert_eq!(fs::read(game.join("Picture/old.png"))?, old);
        assert_eq!(fs::read(game.join("Picture/new.png"))?, high);
        assert_eq!(fs::read(game.join("Picture/layer.png"))?, close);
        assert_eq!(fs::read(game.join("Picture/reserved.png"))?, art);
        assert!(!originals.exists());
        crate::photos::review_checks::verify(&game, td.path(), &modules, &supplemented)?;
        Ok(())
    }
    fn actual_scan(
        inputs: &ProjectInputs,
        originals: &Path,
        index: &LegacyFontIndex,
        tables: &SystemTables,
    ) -> Result<FreshProject> {
        scan_project_with_context(
            inputs,
            originals,
            "932",
            true,
            true,
            |_| Ok(()),
            |im, call| {
                let mut fields = vec![];
                let mut review = vec![];
                let found = recognize(
                    im,
                    tables,
                    call.sheet,
                    call.pending.then_some(&mut fields),
                    call.review.then_some(&mut review),
                    index,
                )?;
                let (scale, regions) = found.unwrap_or((1, vec![]));
                Ok(FreshRecognition {
                    scale,
                    regions,
                    review,
                    pending: fields.into_iter().next(),
                })
            },
            |p: &PendingField| p.band.key.clone(),
            |fields: &[&PendingField]| {
                ExposedBand::combine(&fields.iter().map(|p| p.band.clone()).collect::<Vec<_>>())
            },
            |im, p, paper| Ok(p.finish(im, paper, tables)),
        )
    }
    #[test]
    fn fresh_native_catalog_actual_reader_frame_blocks_pending_and_original_staging() -> Result<()>
    {
        let d = tempfile::tempdir()?;
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let game = d.path().join("game");
        let pics = game.join("Picture");
        fs::create_dir_all(&pics)?;
        let originals = d.path().join("originals");
        let tables = SystemTables::default();
        let (raw, index) = actual_source_png(false)?;
        let p = pics.join("fresh.png");
        fs::write(&p, &raw)?;
        let (framed, _) = actual_source_png(true)?;
        let p2 = pics.join("sheet.png");
        fs::write(&p2, &framed)?;
        let usage=project::frame_usages(br#"{"fresh":[{"Item1":0,"Item2":0,"Item3":0}],"sheet":[{"Item1":2,"Item2":1,"Item3":2}]}"#)?;
        let inputs = ProjectInputs::discover(&game, IndexMap::new(), usage)?;
        let known = BTreeSet::new();
        let receipts = BTreeMap::new();
        verify_project_originals(&inputs, &originals, &known, &receipts)?;
        let fresh = actual_scan(&inputs, &originals, &index, &tables)?;
        assert_eq!(fresh.regions.len(), 2, "real natural old reader result");
        assert_eq!(
            fresh.regions["fresh.png"][0]["text"],
            r"\C[#F0F0F0]文字確認"
        );
        assert_eq!(fresh.regions["sheet.png"][0]["frame"], 2);
        let export = |roles: &BTreeMap<String, Vec<Rect>>| {
            build_catalog(
                &inputs, &fresh, &tables, &originals, "932", true, &known, &receipts, roles,
            )
        };
        let cat = export(&BTreeMap::new())?;
        assert_eq!(cat.layout["schema"], 3);
        assert_eq!(cat.layout["reader"], READER);
        assert_eq!(
            cat.layout["assets"].as_object().unwrap().len(),
            2,
            "pending: {:?}",
            cat.pending
        );
        let a = cat.assets_by_resource["fresh.png"][0].clone();
        let b = cat.assets_by_resource["sheet.png"][0].clone();
        assert!(a.ends_with("_0") && b.ends_with("_0"));
        let id_proof = cat.layout["source_proofs"][&a]["field_identity_sha256"]
            .as_str()
            .unwrap();
        assert_eq!(a, resource_id("fresh.png", 0, id_proof));
        let mut independent = verify_field_native(
            &SourceRaster::from_bytes(raw.clone())?,
            &SourceRaster::from_bytes(raw.clone())?.identity("fresh.png"),
            &fresh.regions["fresh.png"][0],
            FieldFrame::Whole,
            &[],
        )?;
        independent.source.fingerprint = "different-actual-original-identity".to_owned();
        assert_ne!(
            resource_id(
                "fresh.png",
                0,
                &field_identity(&independent, FieldFrame::Whole)?
            ),
            a
        );

        assert!(a.starts_with("lp3_") && b.starts_with("lp3_"));
        assert_eq!(cat.layout["assets"][&a]["text"], r"\C[#F0F0F0]文字確認");
        assert_eq!(
            cat.blocks["fresh.png"],
            format!("#PictureText# 1 {a}\n\\C[#F0F0F0]文字確認\n##\n")
        );
        assert_eq!(cat.blocks["fresh"], cat.blocks["fresh.png"]);
        assert_eq!(cat.blocks["sheet.png|2x1|2"], cat.blocks["sheet|2x1|2"]);
        assert!(!cat.blocks.contains_key("sheet|2x1|1"));
        assert_eq!(
            cat.layout["source_proofs"][&b]["actual_frame"],
            json!({"kind":"sheet","grid":[2,1],"frame":2})
        );
        assert_eq!(
            cat.layout["source_proofs"][&b]["frame_px"],
            json!([96, 0, 192, 42])
        );
        assert_eq!(
            cat.layout["source_proofs"][&a]["source"]["fingerprint"],
            fingerprint(&raw)
        );
        assert_eq!(
            cat.layout["source_proofs"][&a]["render_region_sha256"],
            row_sha(&cat.layout["assets"][&a])?
        );
        // Exercise the actual product resource writer, not a second
        // hand-built field: the original whole and real second frame have
        // now both flown through the direct reader and new catalog proof.
        use super::super::{
            runtime,
            target_glyph::{Glyph, GlyphKey, GlyphTable},
        };
        let mut glyphs = GlyphTable::new();
        glyphs.insert(
            GlyphKey::Sized(8, 'A'),
            Glyph {
                advance: 6,
                dx: 1,
                dy: 0,
                width: 4,
                height: 7,
                bits: b"0110100110011111100110011001".to_vec(),
            },
        );
        for (name, key, bytes) in [("fresh.png", &a, &raw), ("sheet.png", &b, &framed)] {
            let src = SourceRaster::from_bytes(bytes.clone())?;
            let target = BTreeMap::from([(key.clone(), "A".to_owned())]);
            let do_write = || {
                runtime::write_resource(
                    &cat,
                    name,
                    &src,
                    &target,
                    &IndexMap::new(),
                    &glyphs,
                    false,
                    &[],
                )
            };
            let got = do_write()?;
            assert!(got.errors.is_empty(), "{name}: {:?}", got.errors);
            let saved = got.bytes.context("Actual product writer did not draw")?;
            assert_eq!(do_write()?.bytes, Some(saved.clone()));
            let out = SourceRaster::from_bytes(saved)?;
            let bounds: [usize; 4] =
                serde_json::from_value(cat.layout["source_proofs"][key]["bounds_px"].clone())?;
            let r = Rect::new(bounds[0], bounds[1], bounds[2], bounds[3]);
            let mut changed = 0;
            for y in 0..src.height {
                for x in 0..src.width {
                    if src.pixel(x, y) != out.pixel(x, y) {
                        assert!(r.contains(x, y));
                        changed += 1;
                    }
                }
            }
            assert!(changed > 0);
            assert_eq!(fs::read(&inputs.files[name])?, *bytes);
            let wrong = BTreeMap::from([("old_layout_field".to_owned(), "A".to_owned())]);
            assert!(runtime::write_resource(
                &cat,
                name,
                &src,
                &wrong,
                &IndexMap::new(),
                &glyphs,
                false,
                &[]
            )
            .is_err());
        }
        // The actual product manual replay is a distinct certified layer:
        // explicit user reading on the same original physical cells gets a
        // new bound owner; the original automatic raw remains unchanged.
        let auto = fresh.regions["fresh.png"].clone();
        let mut manual = BTreeMap::from([(
            "fresh.png".to_owned(),
            runtime::ManualRecord {
                source: String::new(),
                base_read_sha256: String::new(),
                actions: vec![super::super::manual::ManualAction {
                    op: "correct".into(),
                    retire_ordinals: vec![0],
                    box_px: None,
                    text: Some("文字確定".into()),
                    split: None,
                }],
            },
        )]);
        let corrected = runtime::apply_manual_records(
            &fresh,
            &mut manual,
            Some("fresh.png"),
            &tables,
            &index,
            &modules,
        )?;
        assert_eq!(fresh.regions["fresh.png"], auto);
        assert!(corrected.regions["fresh.png"][0]["manual_explicit"] == true);
        assert!(corrected.regions["fresh.png"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("文字確定"));
        let edited = build_catalog(
            &inputs,
            &corrected,
            &tables,
            &originals,
            "932",
            true,
            &known,
            &receipts,
            &BTreeMap::new(),
        )?;
        assert_eq!(
            edited.assets_by_resource["sheet.png"],
            cat.assets_by_resource["sheet.png"]
        );
        assert_ne!(
            edited.assets_by_resource["fresh.png"],
            cat.assets_by_resource["fresh.png"]
        );
        let second =
            runtime::apply_manual_records(&fresh, &mut manual, None, &tables, &index, &modules)?;
        assert_eq!(second.regions, corrected.regions);
        manual.get_mut("fresh.png").unwrap().base_read_sha256 = "wrong-proof".into();
        assert!(runtime::apply_manual_records(
            &fresh,
            &mut manual,
            None,
            &tables,
            &index,
            &modules
        )
        .is_err());
        let protected = physical_rect(&fresh.regions["fresh.png"][0])?;
        let blocked = export(&BTreeMap::from([("fresh.png".into(), vec![protected])]))?;
        assert!(blocked.layout["assets"].get(&a).is_none());
        assert!(blocked.layout["assets"].get(&b).is_some());
        assert!(!blocked.blocks.contains_key("fresh.png"));
        assert_eq!(blocked.pending["fresh.png"][0]["state"], "pending");
        assert_eq!(
            blocked.pending["fresh.png"][0]["text"],
            r"\C[#F0F0F0]文字確認"
        );
        assert!(stage_original_backups(&cat, &game.join("do-not-write")).is_err());
        assert!(!game.join("do-not-write").exists());
        let staging = d.path().join("new-original-stage");
        let receipt = stage_original_backups(&cat, &staging)?;
        assert_eq!(
            receipt["originals"]["fresh.png"]["original_blake2b"],
            fingerprint(&raw)
        );
        assert_eq!(fs::read(staging.join("fresh.png"))?, raw);
        assert_eq!(fs::read(staging.join("sheet.png"))?, framed);
        assert_eq!(fs::read(&p)?, raw);
        assert_eq!(fs::read(&p2)?, framed);
        assert!(!originals.exists());
        assert!(stage_original_backups(&cat, &staging).is_err());
        fs::write(&p, b"changed")?;
        assert!(export(&BTreeMap::new()).is_err());
        Ok(())
    }
    #[test]
    fn original_ownership_must_precede_scan_and_stale_backup_cannot_adopt_current() -> Result<()> {
        let d = tempfile::tempdir()?;
        let game = d.path().join("game");
        fs::create_dir_all(game.join("Picture"))?;
        let current = game.join("Picture/x.png");
        fs::write(&current, b"original")?;
        let originals = d.path().join("old-originals");
        fs::create_dir(&originals)?;
        let backup = originals.join("x.png");
        fs::write(&backup, b"original")?;
        let inputs = ProjectInputs::discover(&game, IndexMap::new(), BTreeMap::new())?;
        let k = BTreeSet::new();
        let r = BTreeMap::new();
        verify_project_originals(&inputs, &originals, &k, &r)?;
        fs::write(&current, b"rendered")?;
        assert!(verify_project_originals(&inputs, &originals, &k, &r).is_err());
        let known = BTreeSet::from(["x.png".into()]);
        assert!(verify_project_originals(&inputs, &originals, &known, &r).is_err());
        let receipt = BTreeMap::from([(
            "x.png".into(),
            OriginalReceipt {
                original_blake2b: fingerprint(b"original"),
                rendered_blake2b: fingerprint(b"rendered"),
            },
        )]);
        verify_project_originals(&inputs, &originals, &known, &receipt)?;
        fs::write(&backup, b"imposter")?;
        assert!(verify_project_originals(&inputs, &originals, &known, &receipt).is_err());
        fs::write(&backup, b"original")?;
        fs::write(&current, b"outside edit")?;
        assert!(verify_project_originals(&inputs, &originals, &known, &receipt).is_err());
        Ok(())
    }
    #[test]
    fn exact_original_blocks_namespaced_ordinal_and_sorted_atlas_content() -> Result<()> {
        // f788 resource_id("メニュー.png") and counted multiline blocks. The
        // lp3_ prefix decodes to invalid UTF-8 and therefore cannot be the
        // start of an old valid filename's URL-safe Base64 identifier.
        assert!(String::from_utf8(URL_SAFE_NO_PAD.decode("lp3_")?).is_err());
        assert_eq!(ordinary_id("メニュー.png", 2), "44Oh44OL44Ol44O8LnBuZw_2");
        let a = resource_id("メニュー.png", 2, "proof_a");
        let b = resource_id("メニュー.png", 5, "proof_b");
        let c = resource_id("メニュー.png", 6, "proof_c");
        let mut assets = IndexMap::from([
            (a.clone(), json!({"x":10,"y":4,"text":"先\n行","atlas":3})),
            (b.clone(), json!({"x":2,"y":4,"text":"後","atlas":1})),
            (
                c.clone(),
                json!({"x":2,"y":2,"grid":[2,1],"frame":2,"text":"札","atlas":2}),
            ),
        ]);
        let mut proofs = assets
            .keys()
            .map(|k| {
                (
                    k.clone(),
                    json!({"reader_region_sha256":row_sha(&assets[k]).unwrap()}),
                )
            })
            .collect::<IndexMap<_, _>>();
        let row = |v| vec![Matrix::filled(16, 16, [v, v, v]); 20];
        let tables = SystemTables {
            windows: vec![],
            atlases: vec![row(7), row(2), row(5), row(2)],
        };
        let entries = assets
            .iter()
            .map(|(k, v)| (k.clone(), v))
            .collect::<Vec<_>>();
        let parts = parts_by_frame(&entries)?;
        assert_eq!(
            parts[""],
            format!("#PictureText# 1 {b}\n後\n##\n\n#PictureText# 2 {a}\n先\n行\n##\n")
        );
        assert_eq!(parts["|2x1|2"], format!("#PictureText# 1 {c}\n札\n##\n"));
        let result = compact_atlases(&mut assets, &mut proofs, &tables)?;
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], "02".repeat(20 * 16 * 16 * 3));
        assert_eq!(result[1], "05".repeat(20 * 16 * 16 * 3));
        assert_eq!(assets[&a]["atlas"], 0);
        assert_eq!(assets[&b]["atlas"], 0);
        assert_eq!(assets[&c]["atlas"], 1);
        assert_eq!(proofs[&a]["reader_atlas_index"], 3);
        assert_ne!(
            proofs[&a]["reader_region_sha256"],
            proofs[&a]["render_region_sha256"]
        );
        assert!(insert_block(
            &mut IndexMap::from([("alias".into(), "one".into())]),
            "alias".into(),
            "two"
        )
        .is_err());
        Ok(())
    }
}
