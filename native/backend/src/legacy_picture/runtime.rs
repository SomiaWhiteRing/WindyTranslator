//! Product connection of the directly ported f788 reader. The output of the
//! original reader remains distinct from independent physical write authority.
use super::{
    background::ExposedBand,
    font::{LegacyFontIndex, glyph_cells},
    project::ProjectInputs,
    read_lease::{FileIdentity, staged_rename_receipt},
    project_scan::{self, FreshProject, FreshRecognition},
    recognition::{self, PendingField},
    system_tables::system_tables,
    types::SystemTables,
};
use anyhow::{Result, ensure};
use std::{collections::BTreeSet, path::Path};

pub(crate) const SCHEMA: i64 = 3;
pub(crate) const READER: &str = "f788-direct-fresh";

pub(crate) fn japanese_source(language: &str) -> bool {
    let value = language.to_lowercase();
    value.contains('日') || value.starts_with("ja") || value.contains("japanese")
}
pub(crate) fn active_layout(v: &serde_json::Value) -> bool {
    v["schema"].as_i64() == Some(SCHEMA) && v["reader"] == READER
}
/// Actual frames must have been obtained from the real Rewriter. A caller
/// cannot substitute a previously serialized layout for frame usages.
pub(crate) fn read_fresh(
    inputs: &ProjectInputs,
    originals: &Path,
    modules: &Path,
    code: &str,
    japanese: bool,
    include_bands: bool,
    mut progress: impl FnMut(usize, usize) -> Result<()>,
) -> Result<(
    FreshProject,
    SystemTables,
    serde_json::Value,
    LegacyFontIndex,
)> {
    let tables = system_tables(&inputs.game, modules, code)?;
    let cells = glyph_cells(modules, None)?;
    #[cfg(windows)]
    ensure!(
        cells.iter().map(|c| c.face).collect::<BTreeSet<_>>() == BTreeSet::from([0, 1, 2, 3, 4]),
        "完整原版五档识别字体不可用，请安装 MS Gothic 和 MS Mincho"
    );
    #[cfg(not(windows))]
    ensure!(
        !cells.is_empty()
            && cells
                .iter()
                .map(|c| c.face)
                .collect::<BTreeSet<_>>()
                .contains(&0),
        "原版美咲字库不可用"
    );
    use sha2::{Digest, Sha256};
    let mut measured = BTreeMap::<(u8, usize), (usize, Sha256)>::new();
    for c in &cells {
        let (n, h) = measured
            .entry((c.face, c.cell.height))
            .or_insert_with(|| (0, Sha256::new()));
        *n += 1;
        h.update((c.ch as u32).to_le_bytes());
        h.update((c.cell.width as u64).to_le_bytes());
        h.update((c.cell.height as u64).to_le_bytes());
        h.update(&c.cell.data);
    }
    let profiles=serde_json::Value::Array(measured.into_iter().map(|((face,height),(n,h))|serde_json::json!({"face":face,"height":height,"cells":n,"measured_sha256":format!("{:x}",h.finalize())})).collect());
    let index = LegacyFontIndex::from_cells(&cells);
    let mut supplement = super::residual_truecolor::Collector::new(cells);
    let total = inputs.files.len();
    let mut roles =
        std::collections::BTreeMap::<String, Vec<super::native_source_types::Rect>>::new();
    let mut result = project_scan::scan_project_with_context(
        inputs,
        originals,
        code,
        japanese,
        true,
        |scanned| progress(scanned, total),
        |im, call| {
            let mut pending = Vec::new();
            let mut review = Vec::new();
            let (returned, excluded) = super::joining::capture_original_exclusions(|| {
                recognition::recognize(
                    im,
                    &tables,
                    call.sheet,
                    call.pending.then_some(&mut pending),
                    call.review.then_some(&mut review),
                    &index,
                )
            });
            let mut returned = returned?;
            if returned.is_none() && review.is_empty() && pending.is_empty() && excluded.is_empty()
            {
                returned = supplement.observe(
                    im,
                    call,
                    japanese,
                    include_bands.then_some(&tables),
                    &mut review,
                );
            }
            if !matches!(call.kind, project_scan::CallKind::GridDiagnostic) {
                for b in excluded {
                    if b[0] >= 0 && b[1] >= 0 && b[2] > b[0] && b[3] > b[1] {
                        let r = super::native_source_types::Rect::new(
                            call.rect[0] + b[0] as usize,
                            call.rect[1] + b[1] as usize,
                            call.rect[0] + b[2] as usize,
                            call.rect[1] + b[3] as usize,
                        );
                        if r.right <= call.rect[2] && r.bottom <= call.rect[3] {
                            roles.entry(call.source.to_owned()).or_default().push(r);
                        }
                    }
                }
            }
            let (scale, regions) = returned.unwrap_or((1, vec![]));
            ensure!(pending.len() <= 1, "Original pending field count changed");
            Ok(FreshRecognition {
                scale,
                regions,
                review,
                pending: pending.into_iter().next(),
            })
        },
        |p: &PendingField| p.band.key.clone(),
        |fields: &[&PendingField]| {
            ExposedBand::combine(&fields.iter().map(|f| f.band.clone()).collect::<Vec<_>>())
        },
        |im, p, paper| Ok(p.finish(im, paper, &tables)),
    )?;
    for (name, mut rows) in roles {
        let out = result.protected_roles.entry(name).or_default();
        out.append(&mut rows);
        out.sort();
        out.dedup();
    }
    supplement.finish(&mut result);
    Ok((result, tables, profiles, index))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_legacy_picture_layout_compatibility() {
        for raw in [
            serde_json::json!({}),
            serde_json::json!({"schema":1,"assets":{"old":{}}}),
            serde_json::json!({"schema":2,"reader":"f788-direct-fresh"}),
            serde_json::json!({"schema":3,"reader":"other"}),
        ] {
            assert!(!active_layout(&raw));
        }
        assert!(active_layout(
            &serde_json::json!({"schema":3,"reader":"f788-direct-fresh","assets":{}})
        ));
        for s in ["日语", "ja_JP", "Japanese"] {
            assert!(japanese_source(s));
        }
        assert!(!japanese_source("中文"));
    }
    #[test]
    fn complete_source_snapshot_rejects_changed_peer_system_font_and_lcf() -> Result<()> {
        let d = tempfile::tempdir()?;
        let game = d.path().join("game");
        let work = d.path().join("work");
        let modules = d.path().join("modules");
        for x in [
            game.join("Picture"),
            game.join("System"),
            work.clone(),
            modules.join("PictureFonts"),
        ] {
            fs::create_dir_all(x)?;
        }
        let original_font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../modules/PictureFonts/misaki-gothic.zip");
        let font = modules.join("PictureFonts/misaki-gothic.zip");
        fs::copy(original_font, &font)?;
        let p = Paths {
            game: game.clone(),
            work: work.clone(),
            key: "fixture".into(),
            engine: crate::Engine::Rm,
            scripts: game.join("StringScripts"),
            pictures: work.join("PictureText"),
            source: work.join("source.json"),
            output: work.join("output.json"),
        };
        let peer = game.join("Picture/peer.png");
        fs::write(&peer, b"synthetic source identity")?;
        let lcf = game.join("RPG_RT.lmt");
        fs::write(&lcf, b"synthetic actual LCF identity")?;
        let system = game.join("System/test.png");
        let png = |color: [u8; 3]| -> Result<Vec<u8>> {
            let mut raw = vec![];
            let pixels = (0..160 * 80).flat_map(|_| color).collect::<Vec<_>>();
            {
                let mut e = png::Encoder::new(&mut raw, 160, 80);
                e.set_color(png::ColorType::Rgb);
                e.set_depth(png::BitDepth::Eight);
                e.write_header()?.write_image_data(&pixels)?;
            }
            Ok(raw)
        };
        fs::write(&system, png([20, 30, 40])?)?;
        let snap = SourceSnapshot::capture(&p, &modules, "932")?;
        snap.verify(&p, &modules, "932")?;
        for (path, replacement) in [
            (&peer, b"changed peer bytes".to_vec()),
            (&lcf, b"external LCF edit".to_vec()),
            (&system, png([70, 80, 90])?),
            (&font, b"changed font provider".to_vec()),
        ] {
            let saved = fs::read(path)?;
            fs::write(path, replacement)?;
            assert!(snap.verify(&p, &modules, "932").is_err());
            fs::write(path, saved)?;
            snap.verify(&p, &modules, "932")?;
        }
        #[cfg(unix)]
        {
            let outside = d.path().join("outside.png");
            fs::write(&outside, b"outside selected fixture")?;
            std::os::unix::fs::symlink(&outside, game.join("Picture/link.png"))?;
            assert!(SourceSnapshot::capture(&p, &modules, "932").is_err());
        }
        Ok(())
    }
}

use super::{
    catalog_export::{self, FreshCatalog, OriginalReceipt},
    native_source::SourceRaster,
    native_source_types::{Rect, SourceIdentity},
    project,
    target_glyph::GlyphTable,
    types::{Matrix, Rgb},
    write_gate::{self, FreshWriteField, GuardedWrite},
    write_proof::FieldFrame,
};
use crate::{Events, Paths};
use indexmap::IndexMap;
use serde_json::Value;
use std::{collections::BTreeMap, fs, io::Write, path::PathBuf};

fn rect(v: &Value) -> Result<Rect> {
    let a: [usize; 4] = serde_json::from_value(v.clone())?;
    let r = Rect::new(a[0], a[1], a[2], a[3]);
    ensure!(r.valid(), "Invalid fresh physical source rectangle");
    Ok(r)
}
pub(crate) fn source_receipts(p: &Paths) -> Result<BTreeMap<String, OriginalReceipt>> {
    Ok(serde_json::from_value(crate::object(
        &p.pictures.join("source_receipts_v3.json"),
    )?)?)
}
fn known_rendered(
    p: &Paths,
    receipts: &BTreeMap<String, OriginalReceipt>,
) -> Result<BTreeSet<String>> {
    let stored = crate::object(&p.pictures.join("rendered.json"))?;
    let entries = crate::map(&stored).collect::<Vec<_>>();
    let mut result = BTreeSet::new();
    for (name, hash) in entries {
        let r = receipts
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("旧绘制记录无新原图凭据，请先恢复验证原图：{name}"))?;
        ensure!(
            hash.as_str() == Some(&r.rendered_blake2b),
            "Rendered source receipt differs: {name}"
        );
        result.insert(name.clone());
    }
    Ok(result)
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct RenameReceipt {
    pub retained_original_alias: Option<String>,
    pub selected_at_rename: String,
}
pub(crate) fn stable_names(p: &Paths) -> Result<IndexMap<String, String>> {
    let settings = crate::object(&p.settings())?;
    if settings["game_paths"][&p.key]["picture_text_scan_schema"].as_i64() != Some(SCHEMA) {
        return Ok(IndexMap::new());
    }
    let names: IndexMap<String, String> =
        serde_json::from_value(crate::object(&p.pictures.join("filenames_v3.json"))?)?;
    let rename_receipts: BTreeMap<String, RenameReceipt> =
        serde_json::from_value(crate::object(&p.pictures.join("renamed_sources_v3.json"))?)?;
    let mut seen = BTreeSet::new();
    for (original, current) in &names {
        ensure!(
            seen.insert(current.clone()),
            "多个已登记图片指向同一实际资源"
        );
        let actual = crate::raster::graphic(p, current)?;
        owned(&p.game, &actual)?;
        if original != current {
            let receipt = rename_receipts
                .get(original)
                .ok_or_else(|| anyhow::anyhow!("缺少真实重命名源凭据：{original}"))?;
            let retained = crate::raster::graphic(p, original)?;
            let found = if retained.try_exists()? {
                owned(&p.game, &retained)?;
                Some(crate::raster::fingerprint(&fs::read(retained)?))
            } else {
                None
            };
            ensure!(
                found == receipt.retained_original_alias,
                "原文件名保留的独立原像已变化：{original}"
            );
        }
    }
    Ok(names)
}
/// Original blocking review boxes are actual physical candidate ownership,
/// never guessed write permission. Preserve them without changing the reader.
pub(crate) fn blocking_review_rects(fresh: &FreshProject) -> BTreeMap<String, Vec<Rect>> {
    let mut protected = BTreeMap::new();
    for (name, info) in &fresh.inventory {
        let mut boxes = vec![];
        if let Some(rows) = info["candidates"].as_array() {
            for v in rows {
                if v["blocking"] == true {
                    if let (Ok(r), Some(size)) = (rect(&v["box"]), info["size"].as_array()) {
                        if size.len() == 2
                            && r.within(
                                size[0].as_u64().unwrap_or(0) as usize,
                                size[1].as_u64().unwrap_or(0) as usize,
                            )
                        {
                            boxes.push(r);
                        }
                    }
                }
            }
        }
        if !boxes.is_empty() {
            protected.insert(name.clone(), boxes);
        }
    }
    protected
}
/// Same-live-project witness for all potential cross-image paper peers,
/// original backups, and the complete actual ordered System tables. Only
/// static picture inputs are read; RTP is accessed solely through the
/// original System-image table loader, never through audio files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceSnapshot {
    names: IndexMap<String, String>,
    manual_sha: Option<String>,
    current: BTreeMap<PathBuf, String>,
    backup: BTreeMap<PathBuf, String>,
    system: String,
    fonts: BTreeMap<PathBuf, String>,
    pub lcf: BTreeMap<PathBuf, String>,
}
pub(crate) fn owned(root: &Path, path: &Path) -> Result<()> {
    ensure!(
        path.canonicalize()?.starts_with(root.canonicalize()?),
        "实际源路径越出已选工程或原备份目录"
    );
    Ok(())
}
fn system_digest(tables: &SystemTables) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    fn update(h: &mut Sha256, rows: &[Matrix<Rgb>]) {
        use sha2::Digest;
        h.update((rows.len() as u64).to_le_bytes());
        for m in rows {
            h.update((m.width as u64).to_le_bytes());
            h.update((m.height as u64).to_le_bytes());
            for rgb in &m.data {
                h.update(rgb);
            }
        }
    }
    update(&mut h, &tables.windows);
    h.update((tables.atlases.len() as u64).to_le_bytes());
    for atlas in &tables.atlases {
        update(&mut h, atlas);
    }
    format!("{:x}", h.finalize())
}
pub(crate) fn font_sources(modules: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let misaki = modules.join("PictureFonts/misaki-gothic.zip");
    owned(modules, &misaki)?;
    let mut result = BTreeMap::from([(
        misaki.clone(),
        crate::raster::fingerprint(&fs::read(&misaki)?),
    )]);
    let folder = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "C:/Windows".into())
        .join("Fonts");
    for n in ["msgothic.ttc", "msmincho.ttc"] {
        let path = folder.join(n);
        if path.is_file() {
            owned(&folder, &path)?;
            result.insert(path.clone(), crate::raster::fingerprint(&fs::read(&path)?));
        }
    }
    Ok(result)
}
impl SourceSnapshot {
    pub(crate) fn capture(p: &Paths, modules: &Path, code: &str) -> Result<Self> {
        let lcf = lcf_identity(p)?;
        let action_path = p.pictures.join("manual_actions_v3.json");
        let manual_sha = if action_path.try_exists()? {
            owned(&p.pictures, &action_path)?;
            Some(crate::raster::fingerprint(&fs::read(action_path)?))
        } else {
            None
        };
        let names = stable_names(p)?;
        let inputs = ProjectInputs::discover(&p.game, names.clone(), BTreeMap::new())?;
        let mut current = BTreeMap::new();
        let mut backup = BTreeMap::new();
        for (name, path) in &inputs.files {
            owned(&p.game, path)?;
            current.insert(path.clone(), crate::raster::fingerprint(&fs::read(path)?));
            let original = crate::child(&p.pictures.join("original"), name)?;
            if original.try_exists()? {
                owned(&p.pictures.join("original"), &original)?;
                backup.insert(
                    original.clone(),
                    crate::raster::fingerprint(&fs::read(&original)?),
                );
            }
        }
        for (old, new) in &names {
            if old != new {
                let alias = crate::raster::graphic(p, old)?;
                if alias.try_exists()? {
                    owned(&p.game, &alias)?;
                    current.insert(alias.clone(), crate::raster::fingerprint(&fs::read(alias)?));
                }
            }
        }
        let system_dir = p.game.join("System");
        if system_dir.is_dir() {
            owned(&p.game, &system_dir)?;
            for e in fs::read_dir(&system_dir)? {
                let path = e?.path();
                if path.extension().is_some_and(|e| {
                    matches!(
                        e.to_string_lossy().to_ascii_lowercase().as_str(),
                        "png" | "bmp" | "xyz"
                    )
                }) && path.is_file()
                {
                    owned(&p.game, &path)?;
                }
            }
        }
        for file in ["RTPCollection/rtp-content.zip", "RTPCollection/2000.zip"] {
            let path = modules.join(file);
            if path.is_file() {
                owned(modules, &path)?;
            }
        }
        let tables = system_tables(&p.game, modules, code)?;
        Ok(Self {
            names,
            manual_sha,
            current,
            backup,
            system: system_digest(&tables),
            fonts: font_sources(modules)?,
            lcf,
        })
    }
    pub(crate) fn verify(&self, p: &Paths, modules: &Path, code: &str) -> Result<()> {
        ensure!(
            &Self::capture(p, modules, code)? == self,
            "真实原图、共同底图来源、System或实际帧数据已变化"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ManualRecord {
    pub source: String,
    pub base_read_sha256: String,
    pub actions: Vec<super::manual::ManualAction>,
}
pub(crate) fn manual_records(p: &Paths) -> Result<BTreeMap<String, ManualRecord>> {
    let cfg = crate::object(&p.settings())?;
    if cfg["game_paths"][&p.key]["picture_text_scan_schema"].as_i64() != Some(SCHEMA) {
        return Ok(BTreeMap::new());
    }
    let path = p.pictures.join("manual_actions_v3.json");
    if path.try_exists()? {
        owned(&p.pictures, &path)?;
    }
    Ok(serde_json::from_value(crate::object(&path)?)?)
}
fn json_sha(v: &Value) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(v)?)))
}
pub(crate) fn apply_manual_records(
    raw: &FreshProject,
    records: &mut BTreeMap<String, ManualRecord>,
    bind_new: Option<&str>,
    tables: &SystemTables,
    index: &LegacyFontIndex,
    modules: &Path,
) -> Result<FreshProject> {
    let mut edited = raw.clone();
    for (name, record) in records.iter_mut() {
        ensure!(!record.actions.is_empty(), "空校正记录");
        let info = raw
            .inventory
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("校正原图资源不存在"))?;
        let path = raw
            .source_paths
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("校正原图未成功真实解码"))?;
        let original = fs::read(path)?;
        let source = crate::raster::fingerprint(&original);
        ensure!(
            info["source"].as_str() == Some(&source),
            "手工校正所用实际原图已变化"
        );
        let rows = raw.regions.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let ordinals = raw
            .region_ordinals
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let roles = raw
            .protected_roles
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let base = json_sha(
            &serde_json::json!({"inventory":info,"original_rows":rows,"original_ordinals":ordinals,"original_roles":roles}),
        )?;
        if bind_new == Some(name.as_str()) && record.base_read_sha256.is_empty() {
            ensure!(
                record.source.is_empty() || record.source == source,
                "用户所选原图已变化"
            );
            record.source = source.clone();
            record.base_read_sha256 = base.clone();
        }
        ensure!(
            record.source == source && record.base_read_sha256 == base,
            "手工校正对应的原始读取/原图证已变化：{name}，请重新校对"
        );
        let im = super::decode::load_image(&original)?;
        let actual_roles = roles
            .iter()
            .map(|r| r.xyxy().map(|v| v as i32))
            .collect::<Vec<_>>();
        let replay = super::manual::replay(
            name,
            &im,
            info,
            rows,
            ordinals,
            &record.actions,
            tables,
            index,
            modules,
            &actual_roles,
        )?;
        let mut new_rows = replay.rows;
        for (row, ordinal) in new_rows.iter_mut().zip(&replay.ordinals) {
            if replay.manual_ordinals.contains(ordinal) {
                row["manual_explicit"] = true.into();
            }
        }
        super::layout::verify_file_spaces(&mut new_rows, &im, None)?;
        edited.regions.insert(name.clone(), new_rows);
        edited.region_ordinals.insert(name.clone(), replay.ordinals);
        edited.inventory.insert(name.clone(), replay.inventory);
        let mut protected = vec![];
        for b in replay.protected {
            ensure!(
                b[0] >= 0 && b[1] >= 0 && b[2] > b[0] && b[3] > b[1],
                "手工校正保护区非法"
            );
            let r = Rect::new(b[0] as usize, b[1] as usize, b[2] as usize, b[3] as usize);
            ensure!(
                r.within(im.rgba.width, im.rgba.height),
                "手工校正保护区越界"
            );
            protected.push(r);
        }
        protected.sort();
        protected.dedup();
        edited.protected_roles.insert(name.clone(), protected);
        // An explicit corrected source is a complex manual resource, not
        // implicitly a newly inferred resizable whole-banner family.
        edited.picture_types.insert(name.clone(), "complex".into());
    }
    Ok(edited)
}
fn bind_manual_receipts(
    layout: &mut Value,
    records: &BTreeMap<String, ManualRecord>,
) -> Result<()> {
    if !records.is_empty() {
        let values = records
            .iter()
            .map(|(name, r)| Ok((name.clone(), json_sha(&serde_json::to_value(r)?)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        layout["manual_action_receipts"] = serde_json::to_value(values)?;
    }
    Ok(())
}

pub(crate) fn source_environment(
    profiles: Value,
    tables: &SystemTables,
    fonts: &BTreeMap<PathBuf, String>,
) -> Value {
    serde_json::json!({"measured_fonts":profiles,"ordered_system_sha256":system_digest(tables),
        "font_source_fingerprints":fonts.iter().map(|(p,h)|(p.file_name().unwrap().to_string_lossy().into_owned(),h.clone())).collect::<BTreeMap<_,_>>()})
}
// Pre-band schema 3 layouts must replay with their original owner set.
fn uses_bands(layout: &Value) -> bool {
    crate::map(&layout["assets"]).any(|(_, field)| field["truecolor_band"] == true)
}
pub(crate) fn fresh_catalog(
    p: &Paths,
    modules: &Path,
    code: &str,
    japanese: bool,
    usages: project::Usages,
    out: &Events,
) -> Result<(FreshCatalog, SourceSnapshot)> {
    let (catalog, snapshot, _) =
        fresh_catalog_with_manual(p, modules, code, japanese, usages, out, true, None)?;
    Ok((catalog, snapshot))
}
fn fresh_catalog_with_manual(
    p: &Paths,
    modules: &Path,
    code: &str,
    japanese: bool,
    usages: project::Usages,
    out: &Events,
    include_bands: bool,
    action: Option<(&str, Vec<super::manual::ManualAction>, &Value)>,
) -> Result<(FreshCatalog, SourceSnapshot, BTreeMap<String, ManualRecord>)> {
    let snapshot = SourceSnapshot::capture(p, modules, code)?;
    let inputs = ProjectInputs::discover(&p.game, stable_names(p)?, usages)?;
    let originals = p.pictures.join("original");
    let receipts = source_receipts(p)?;
    let known = known_rendered(p, &receipts)?;
    catalog_export::verify_project_originals(&inputs, &originals, &known, &receipts)?;
    let mut last_progress = None;
    let (raw, tables, profiles, index) = read_fresh(
        &inputs,
        &originals,
        modules,
        code,
        japanese,
        include_bands,
        |i, n| {
            out.running()?;
            if (i % 64 == 0 || i == n) && last_progress != Some(i) {
                last_progress = Some(i);
                out.status(&format!("正在识别图片文字… {i}/{n}"));
            }
            Ok(())
        })?;
    ensure!(
        system_digest(&tables) == snapshot.system,
        "实际读取所用System表与本次活源证不一致"
    );
    for (name, path) in &raw.source_paths {
        if let Some(hash) = raw.inventory[name]["source"].as_str() {
            let orig = snapshot
                .backup
                .get(path)
                .or_else(|| snapshot.current.get(path));
            ensure!(
                orig.is_some_and(|v| v == hash),
                "实际原读取来源（包括共同底图伙伴）已在读取时变化：{name}"
            );
        }
    }
    let mut records = manual_records(p)?;
    if let Some((name, actions, saved)) = &action {
        let edited_before = if records.is_empty() {
            None
        } else {
            Some(apply_manual_records(
                &raw,
                &mut records,
                None,
                &tables,
                &index,
                modules,
            )?)
        };
        let before = edited_before.as_ref().unwrap_or(&raw);
        let mut baseline = catalog_export::build_catalog(
            &inputs,
            before,
            &tables,
            &originals,
            code,
            japanese,
            &known,
            &receipts,
            &blocking_review_rects(before),
        )?;
        baseline.layout["source_environment"] =
            source_environment(profiles.clone(), &tables, &snapshot.fonts);
        bind_manual_receipts(&mut baseline.layout, &records)?;
        ensure!(&baseline.layout == *saved, "校正前的实际完整原图布局已变化");
        if actions.is_empty() {
            records.remove(*name);
        } else {
            let rec = records.entry((*name).to_owned()).or_insert(ManualRecord {
                source: String::new(),
                base_read_sha256: String::new(),
                actions: vec![],
            });
            rec.actions = actions.clone();
        }
    }
    let fresh = if records.is_empty() {
        raw
    } else {
        apply_manual_records(
            &raw,
            &mut records,
            action.as_ref().map(|(name, _, _)| *name),
            &tables,
            &index,
            modules,
        )?
    };
    let protected = blocking_review_rects(&fresh);
    let mut catalog = catalog_export::build_catalog(
        &inputs, &fresh, &tables, &originals, code, japanese, &known, &receipts, &protected,
    )?;
    // Actual loaded raw cells and ordered System content, not provider
    // names alone. No font file or individual glyph is exported.
    catalog.layout["source_environment"] = source_environment(profiles, &tables, &snapshot.fonts);
    bind_manual_receipts(&mut catalog.layout, &records)?;
    snapshot.verify(p, modules, code)?;
    if let Some((name, _, _)) = &action {
        // A user action may change the read candidate, but if its complete
        // new field cannot pass physical native certification do not
        // pretend the manual edit was saved as a writable source.
        let expected = fresh
            .regions
            .get(*name)
            .into_iter()
            .flatten()
            .filter(|r| r["manual_explicit"] == true)
            .count();
        let allowed = catalog
            .assets_by_resource
            .get(*name)
            .into_iter()
            .flatten()
            .filter(|id| catalog.layout["assets"][*id]["manual_explicit"] == true)
            .count();
        if expected > allowed {
            let reasons = catalog
                .pending
                .get(*name)
                .into_iter()
                .flatten()
                .filter_map(|v| v["reason"].as_str())
                .collect::<Vec<_>>()
                .join("；");
            anyhow::bail!("校正后存在尚无法通过独立原图写权的字段：{reasons}");
        }
    }
    Ok((catalog, snapshot, records))
}

/// Independently verified originals are copied, never overwritten. The
/// caller publishes scripts only after these complete copies and all new
/// catalog files exist. A failed later export can leave verified originals,
/// not alter any existing backup or current bitmap.
pub(crate) fn publish_original_backups(p: &Paths, catalog: &FreshCatalog) -> Result<()> {
    fs::create_dir_all(&p.work)?;
    let temp = tempfile::tempdir_in(&p.work)?;
    let stage = temp.path().join("new-originals");
    catalog_export::stage_original_backups(catalog, &stage)?;
    for f in &catalog.backup_sources {
        let src = crate::child(&stage, &f.resource)?;
        let target = crate::child(&p.pictures.join("original"), &f.resource)?;
        let bytes = fs::read(&src)?;
        ensure!(
            crate::raster::fingerprint(&bytes) == f.source_fingerprint,
            "Verified original staging changed"
        );
        if target.try_exists()? {
            owned(&p.pictures.join("original"), &target)?;
            owned(&p.work, &target)?;
            ensure!(
                crate::raster::fingerprint(&fs::read(&target)?) == f.source_fingerprint,
                "Existing original backup differs"
            );
            continue;
        }
        let parent = target
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Missing original parent"))?;
        let mut ancestor = parent;
        while !ancestor.try_exists()? {
            ancestor = ancestor
                .parent()
                .ok_or_else(|| anyhow::anyhow!("原备份无真实父目录"))?;
        }
        owned(&p.work, ancestor)?;
        let originals = p.pictures.join("original");
        if originals.try_exists()? {
            owned(&p.work, &originals)?;
            owned(&originals, ancestor)?;
        }
        fs::create_dir_all(parent)?;
        owned(&p.work, parent)?;
        owned(&originals, parent)?;
        let mut copy = tempfile::NamedTempFile::new_in(parent)?;
        copy.write_all(&bytes)?;
        copy.as_file().sync_all()?;
        copy.persist_noclobber(&target)?;
    }
    Ok(())
}
pub(crate) fn verify_after_backups(
    before: &SourceSnapshot,
    p: &Paths,
    modules: &Path,
    code: &str,
    catalog: &FreshCatalog,
) -> Result<SourceSnapshot> {
    let after = SourceSnapshot::capture(p, modules, code)?;
    ensure!(
        before.names == after.names
            && before.manual_sha == after.manual_sha
            && before.current == after.current
            && before.system == after.system
            && before.fonts == after.fonts
            && before.lcf == after.lcf
            && before
                .backup
                .iter()
                .all(|(path, hash)| after.backup.get(path) == Some(hash)),
        "实际源在原图备份阶段已变化"
    );
    for source in &catalog.backup_sources {
        let target = crate::child(&p.pictures.join("original"), &source.resource)?;
        ensure!(
            after.backup.get(&target) == Some(&source.source_fingerprint),
            "新原图备份与实际原源凭据不一致"
        );
    }
    Ok(after)
}
pub(crate) fn prepare(
    p: &Paths,
    modules: &Path,
    folder: &Path,
    code: &str,
    japanese: bool,
    usages: project::Usages,
    out: &Events,
) -> Result<(Value, SourceSnapshot)> {
    let (catalog, before) = fresh_catalog(p, modules, code, japanese, usages, out)?;
    publish_original_backups(p, &catalog)?;
    let after = verify_after_backups(&before, p, modules, code, &catalog)?;
    crate::save(&folder.join("layout.json"), &catalog.layout)?;
    crate::save(&folder.join("blocks.json"), &catalog.blocks)?;
    crate::save(&folder.join("pending.json"), &catalog.pending)?;
    Ok((serde_json::to_value(catalog.inventory)?, after))
}
pub(crate) fn current_code(p: &Paths, modules: &Path) -> Result<String> {
    let cfg = crate::object(&p.settings())?;
    let v = cfg["game_paths"][&p.key]["source_encoding"]
        .as_str()
        .unwrap_or("");
    if v.is_empty() || v == "auto" {
        crate::engine::detect_encoding(p, modules)
    } else {
        Ok(v.to_owned())
    }
}
/// Frame extraction is an actual fresh RPGRewriter invocation. Saved layout
/// frame numbers are never accepted as the authority.
pub(crate) fn actual_frame_usages(
    p: &Paths,
    modules: &Path,
    code: &str,
) -> Result<project::Usages> {
    let temp = tempfile::tempdir_in(&p.game)?;
    crate::engine::lcf_copy(&p.game, temp.path())?;
    let result = project_scan::load_references(
        &temp.path().join("frames.json"),
        code,
        None,
        None,
        |args| {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            crate::engine::run_rewriter(
                &modules.join("RPGRewriter/RPGRewriter.exe"),
                temp.path(),
                &args,
                false,
            )
        },
    )?;
    Ok(result.usages)
}
pub(crate) fn lcf_identity(p: &Paths) -> Result<BTreeMap<PathBuf, String>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(&p.game)? {
        let e = entry?;
        let path = e.path();
        if path.is_file()
            && path.extension().is_some_and(|e| {
                matches!(
                    e.to_string_lossy().to_ascii_lowercase().as_str(),
                    "ldb" | "lmt" | "lmu"
                )
            })
        {
            owned(&p.game, &path)?;
            result.insert(path, crate::raster::fingerprint(&fs::read(e.path())?));
        }
    }
    Ok(result)
}

pub(crate) struct VerifiedCatalog {
    pub catalog: FreshCatalog,
    pub lcf: BTreeMap<PathBuf, String>,
    pub snapshot: SourceSnapshot,
    pub code: String,
}
/// Persisted rows and proof hashes are not self-authenticating. Independently
/// re-read the original project with all peers using the actual frames,
/// compare the entire natural freshly measured catalog, then use that new
/// data for rendering. No previous layout decisions enter the reader.
pub(crate) fn verify_live_catalog(
    p: &Paths,
    modules: &Path,
    saved: &Value,
    out: &Events,
) -> Result<VerifiedCatalog> {
    ensure!(
        active_layout(saved),
        "旧图片布局已失效，请重新导出识别，不应用旧布局"
    );
    let code = current_code(p, modules)?;
    let project_settings = crate::object(&p.settings())?;
    let japanese = project_settings["game_paths"][&p.key]["picture_source_japanese"]
        .as_bool()
        .ok_or_else(|| anyhow::anyhow!("缺少本次原图片识别语言凭据，请重新导出"))?;
    let lcf = lcf_identity(p)?;
    let usages = actual_frame_usages(p, modules, &code)?;
    let (catalog, snapshot, _) = fresh_catalog_with_manual(
        p,
        modules,
        &code,
        japanese,
        usages,
        out,
        uses_bands(saved),
        None,
    )?;
    ensure!(lcf_identity(p)? == lcf, "源工程帧数据在读取过程中已变化");
    ensure!(
        &catalog.layout == saved,
        "实际原图/帧/字形/归属完整证与保存的新布局不一致，请重新识别"
    );
    Ok(VerifiedCatalog {
        catalog,
        lcf,
        snapshot,
        code,
    })
}
pub(crate) fn manual_preview(
    p: &Paths,
    modules: &Path,
    saved: &Value,
    name: &str,
    actions: Vec<super::manual::ManualAction>,
    out: &Events,
) -> Result<(
    FreshCatalog,
    SourceSnapshot,
    BTreeMap<String, ManualRecord>,
    String,
)> {
    ensure!(active_layout(saved), "旧图片布局不可校正");
    let code = current_code(p, modules)?;
    let japanese = crate::object(&p.settings())?["game_paths"][&p.key]["picture_source_japanese"]
        .as_bool()
        .ok_or_else(|| anyhow::anyhow!("缺少原始读取语言凭据"))?;
    let before = lcf_identity(p)?;
    let usages = actual_frame_usages(p, modules, &code)?;
    let (catalog, snapshot, records) = fresh_catalog_with_manual(
        p,
        modules,
        &code,
        japanese,
        usages,
        out,
        uses_bands(saved),
        Some((name, actions, saved)),
    )?;
    ensure!(lcf_identity(p)? == before, "实际校正来源帧数据已变化");
    // User protection is an independently source-bound write limit, not
    // recognition. Never publish a newly selected manual owner into it.
    let decisions = crate::object(&p.pictures.join("decisions_v3.json"))?;
    let d = &decisions[name];
    if let Some(rects) = d["protected"].as_array() {
        let info = &catalog.inventory[name];
        ensure!(
            ["source", "grid", "frames", "numbers"]
                .iter()
                .all(|k| d["base"].get(k) == info.get(k)),
            "用户保护区的原像/实际帧凭据已变化"
        );
        let protected = rects.iter().map(rect).collect::<Result<Vec<_>>>()?;
        for id in catalog.assets_by_resource.get(name).into_iter().flatten() {
            if saved["assets"].get(id).is_some()
                || catalog.layout["assets"][id]["manual_explicit"] != true
            {
                continue;
            }
            let bounds = rect(&catalog.layout["source_proofs"][id]["bounds_px"])?;
            ensure!(
                !protected.iter().any(|r| r.intersect(bounds).is_some()),
                "实际手工选区触及用户已保护的原图区域"
            );
        }
    }
    Ok((catalog, snapshot, records, code))
}
pub(crate) fn atlases(layout: &Value) -> Result<Vec<Vec<Matrix<Rgb>>>> {
    let mut out = vec![];
    for data in layout["atlases"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Fresh atlas list missing"))?
    {
        let s = data
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Fresh atlas missing raw bytes"))?;
        ensure!(
            s.len() == 20 * 16 * 16 * 3 * 2,
            "Fresh System atlas dimensions changed"
        );
        let raw = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(s.get(i..i + 2).unwrap_or(""), 16))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out.push(
            raw.chunks_exact(16 * 16 * 3)
                .map(|t| {
                    Matrix::new(
                        16,
                        16,
                        t.chunks_exact(3).map(|v| [v[0], v[1], v[2]]).collect(),
                    )
                })
                .collect::<Result<Vec<_>>>()?,
        );
    }
    Ok(out)
}
fn frame(v: &Value) -> Result<FieldFrame> {
    match v["kind"].as_str() {
        Some("whole") => Ok(FieldFrame::Whole),
        Some("sheet") => Ok(FieldFrame::Grid {
            columns: v["grid"][0]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("No actual columns"))? as usize,
            rows: v["grid"][1]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("No actual rows"))? as usize,
            frame: v["frame"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("No actual frame"))? as usize,
        }),
        _ => anyhow::bail!("No independently measured actual frame"),
    }
}
/// All original owners, including nontranslated siblings and independently
/// pending regions, enter the full-asset writer. A selected UI field cannot
/// be substituted for the complete real resource.
pub(crate) fn write_resource(
    catalog: &FreshCatalog,
    name: &str,
    source: &SourceRaster,
    targets: &BTreeMap<String, String>,
    placements: &IndexMap<String, Value>,
    glyphs: &GlyphTable,
    fit: bool,
    manual_protected: &[Rect],
) -> Result<GuardedWrite> {
    render_resource(
        catalog,
        name,
        source,
        targets,
        placements,
        glyphs,
        fit,
        manual_protected,
        false,
    )
}
pub(crate) fn render_resource(
    catalog: &FreshCatalog,
    name: &str,
    source: &SourceRaster,
    targets: &BTreeMap<String, String>,
    placements: &IndexMap<String, Value>,
    glyphs: &GlyphTable,
    fit: bool,
    manual_protected: &[Rect],
    redraw_source: bool,
) -> Result<GuardedWrite> {
    let layout = &catalog.layout;
    let resource = &layout["resources"][name];
    let identity: SourceIdentity = serde_json::from_value(resource["source"].clone())?;
    source.verify_integrity()?;
    ensure!(
        source.identity(name) == identity,
        "Actual original source differs from verified current resource"
    );
    let mut fields = vec![];
    let mut field_boxes = BTreeSet::new();
    for id in catalog.assets_by_resource.get(name).into_iter().flatten() {
        let row = &layout["assets"][id];
        ensure!(
            row["file"].as_str() == Some(name),
            "Fresh resource ownership index differs"
        );
        let mut region = row.clone();
        region["picture_id"] = id.clone().into();
        let proof = &layout["source_proofs"][id];
        field_boxes.insert(rect(&proof["bounds_px"])?);
        fields.push(FreshWriteField {
            region,
            text: targets
                .get(id)
                .cloned()
                .unwrap_or_else(|| crate::s(&row["text"]).into()),
            frame: frame(&proof["actual_frame"])?,
        });
    }
    ensure!(
        !fields.is_empty(),
        "No actual original independently writable field"
    );
    ensure!(
        targets.keys().all(|id| fields
            .iter()
            .any(|f| f.region["picture_id"].as_str() == Some(id))),
        "Requested field does not belong to current original"
    );
    let mut protected =
        serde_json::from_value::<Vec<Rect>>(resource["original_runtime_rects_px"].clone())?;
    protected.extend_from_slice(manual_protected);
    let all: Vec<Rect> = serde_json::from_value(resource["all_fresh_field_rects_px"].clone())?;
    protected.extend(all.into_iter().filter(|r| !field_boxes.contains(r)));
    if let Some(rows) = catalog.pending.get(name) {
        for row in rows {
            if row["kind"] == "reader-review" && row["candidate"]["blocking"] != true {
                continue;
            }
            if let Ok(b) = rect(if row["kind"] == "reader-review" {
                &row["candidate"]["box"]
            } else {
                &row["box"]
            }) {
                if b.within(source.width, source.height) {
                    protected.push(b);
                }
            }
        }
    }
    protected.sort();
    protected.dedup();
    let family = layout["picture_types"][name] == "banner";
    write_gate::guarded_render_asset_options(
        source,
        &identity,
        &fields,
        &atlases(layout)?,
        glyphs,
        fit,
        placements,
        &protected,
        family,
        redraw_source,
    )
}

#[cfg(test)]
mod exclusion_observer_tests {
    use super::super::{
        bitmap, joining, locator,
        types::{DecodedBitmap, Mode, Transparency},
    };
    use super::*;
    #[test]
    fn original_natural_column_mark_removal_has_independent_slot_observation() -> Result<()> {
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let cells = glyph_cells(&modules, None)?
            .into_iter()
            .filter(|c| c.face == 0)
            .collect::<Vec<_>>();
        let index = LegacyFontIndex::from_cells(&cells);
        let mut pixels = Matrix::filled(96, 52, 0u8);
        let mut ink = vec![];
        for (top, text) in [(6, "○文字確認"), (22, "○確認文字"), (38, "○装備確認")]
        {
            let mut x = 8;
            for ch in text.chars() {
                let cell = &cells
                    .iter()
                    .find(|c| c.ch == ch)
                    .ok_or_else(|| anyhow::anyhow!("Missing legal source cell"))?
                    .cell;
                for (dy, dx) in cell.coords() {
                    if cell[(dy, dx)] != 0 {
                        ink.push((top + dy, x + dx));
                    }
                }
                x += cell.width;
            }
        }
        for &(y, x) in &ink {
            pixels[(y + 1, x + 1)] = 2;
        }
        for (y, x) in ink {
            pixels[(y, x)] = 1;
        }
        let palette = vec![[13, 20, 90], [240, 240, 240], [8, 8, 8]];
        let rgba = Matrix::new(
            pixels.width,
            pixels.height,
            pixels
                .data
                .iter()
                .map(|&i| {
                    let c = palette[i as usize];
                    [c[0], c[1], c[2], 255]
                })
                .collect(),
        )?;
        let im = DecodedBitmap {
            mode: Mode::P,
            rgba,
            indices: Some(pixels),
            palette,
            transparency: Transparency::None,
        };
        let raster = bitmap::raster(&im, true)?.unwrap();
        let hits = locator::locate(&raster.pixels, &raster.palette, &index)?;
        let orig = joining::candidates(&hits, &raster.pixels, &index);
        let (observed, boxes) = joining::capture_original_exclusions(|| {
            joining::natural_candidates(&hits, &raster.pixels, &index, raster.scale)
        });
        assert_eq!(orig, observed, "Original ordered candidates changed");
        assert!(
            boxes.len() >= 3,
            "Actual old removed marker cells: {boxes:?}"
        );
        for b in &boxes {
            assert!(b[0] >= 7 && b[0] <= 8 && b[2] <= 17 && b[2] > b[0]);
        }
        assert!(
            observed
                .iter()
                .filter(|l| l.text().contains("確認"))
                .all(|l| !l.text().starts_with('○'))
        );
        let tables = SystemTables::default();
        let a = recognition::recognize(&im, &tables, false, None, None, &index)?;
        let (b, roles) = joining::capture_original_exclusions(|| {
            recognition::recognize(&im, &tables, false, None, None, &index)
        });
        assert_eq!(a, b?);
        assert_eq!(boxes, roles);
        Ok(())
    }
}

/// Bind a staged actual RPGRewriter rename to the same original fields by
/// full read+native proof. Only the actual resource/extensionless alias may
/// change; every other measurement, role, frame and source hash must match.
pub(crate) type StagedRenameSources = BTreeMap<String, (FileIdentity, String)>;

/// The original f788 rename follows physical file identity across the
/// Rewriter's File.Move. Stage copies are independent physical objects,
/// even for byte-identical game assets: capture their actual identities,
/// then match those same objects after Rewriter has run.
pub(crate) fn capture_stage_rename_sources(stage: &Path) -> Result<StagedRenameSources> {
    let mut sources = BTreeMap::new();
    let mut identities = BTreeSet::new();
    for (name, path) in project::graphic_files(stage)? {
        owned(stage, &path)?;
        let (id, fingerprint) = staged_rename_receipt(&path)?;
        ensure!(identities.insert(id), "重命名临时目录出现非独立实际文件");
        ensure!(sources.insert(name, (id, fingerprint)).is_none(),
            "重命名临时目录出现重复文件名");
    }
    Ok(sources)
}

pub(crate) fn stage_rename_catalog(
    p: &Paths,
    stage: &Path,
    modules: &Path,
    code: &str,
    saved: &Value,
    staged_before: &StagedRenameSources,
    out: &Events,
) -> Result<(
    FreshCatalog,
    IndexMap<String, String>,
    BTreeMap<String, RenameReceipt>,
)> {
    ensure!(
        active_layout(saved),
        "Cannot migrate an obsolete picture layout"
    );
    let known_names = stable_names(p)?;
    let before = ProjectInputs::discover(&p.game, known_names.clone(), BTreeMap::new())?;
    let staged_after = capture_stage_rename_sources(stage)?;
    ensure!(staged_after.len() == staged_before.len(), "重命名临时目录原图片集合变化");
    let actual_by_identity = staged_after.iter().map(|(name, (id, _))| (*id, name)).collect::<BTreeMap<_, _>>();
    // Verify even stage-only physical originals (for example retained
    // aliases), not just the resources selected by the current catalog.
    ensure!(
        staged_before.values().all(|(id, original_hash)| {
            actual_by_identity.get(id)
                .and_then(|name| staged_after.get(name.as_str()))
                .is_some_and(|(_, current_hash)| current_hash == original_hash)
        }),
        "实际重命名改变、替换或删除了临时目录中的原图片"
    );
    let original_physical = project::graphic_files(&p.game)?
        .into_iter()
        .map(|(n, _)| n)
        .collect::<BTreeSet<_>>();
    let mut new_names = known_names;
    let mut aliases: BTreeMap<String, RenameReceipt> =
        serde_json::from_value(crate::object(&p.pictures.join("renamed_sources_v3.json"))?)?;
    for (stable, source) in &before.files {
        owned(&p.game, source)?;
        let actual = before.actual(stable);
        let old_hash = crate::raster::fingerprint(&fs::read(source)?);
        let (id, copied_hash) = staged_before.get(actual)
            .ok_or_else(|| anyhow::anyhow!("重命名前缺少独立临时原图身份：{stable}"))?;
        ensure!(*copied_hash == old_hash, "重命名临时原图不是实际原像：{stable}");
        let new = actual_by_identity.get(id).map(|name| name.as_str().to_owned())
            .ok_or_else(|| anyhow::anyhow!("重命名后无法找到同一物理原图：{stable}"))?;
        let new_hash = &staged_after[&new].1;
        ensure!(*new_hash == old_hash, "实际重命名改变了原图片内容：{stable}");
        if new == actual {
            continue;
        }
        ensure!(
            !original_physical.contains(&new)
                && Path::new(&new).extension().map(|p| p.to_string_lossy().to_ascii_lowercase())
                    == source.extension().map(|p| p.to_string_lossy().to_ascii_lowercase()),
            "实际重命名目标与原文件名或扩展名冲突：{stable}"
        );
        let future = crate::raster::graphic(p, &new)?;
        if future.try_exists()? {
            owned(&p.game, &future)?;
            ensure!(
                crate::raster::fingerprint(&fs::read(&future)?) == old_hash,
                "实际目标文件名已有不同原像"
            );
        }
        let retained = crate::raster::graphic(p, stable)?;
        let old_alias = if retained.try_exists()? {
            owned(&p.game, &retained)?;
            Some(crate::raster::fingerprint(&fs::read(retained)?))
        } else {
            None
        };
        new_names.insert(stable.clone(), new);
        aliases.insert(
            stable.clone(),
            RenameReceipt {
                retained_original_alias: old_alias,
                selected_at_rename: old_hash,
            },
        );
    }
    let mut unique = BTreeSet::new();
    ensure!(
        new_names.values().all(|v| unique.insert(v.clone())),
        "实际重命名资源身份冲突"
    );
    let frames = project_scan::load_references(
        &stage.join("rebinding-frames.json"),
        code,
        None,
        None,
        |args| {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            crate::engine::run_rewriter(
                &modules.join("RPGRewriter/RPGRewriter.exe"),
                stage,
                &args,
                false,
            )
        },
    )?;
    let inputs = ProjectInputs::discover(stage, new_names.clone(), frames.usages)?;
    let originals = p.pictures.join("original");
    let receipts = source_receipts(p)?;
    let known = known_rendered(p, &receipts)?;
    let japanese = crate::object(&p.settings())?["game_paths"][&p.key]["picture_source_japanese"]
        .as_bool()
        .ok_or_else(|| anyhow::anyhow!("缺少原识别语言凭据"))?;
    catalog_export::verify_project_originals(&inputs, &originals, &known, &receipts)?;
    let mut last_progress = None;
    let (raw, tables, profiles, index) = read_fresh(
        &inputs,
        &originals,
        modules,
        code,
        japanese,
        uses_bands(saved),
        |i, n| {
            out.running()?;
            if (i % 64 == 0 || i == n) && last_progress != Some(i) {
                last_progress = Some(i);
                out.status(&format!("核对重命名后的实际图片 {i}/{n}"));
            }
            Ok(())
        })?;
    let mut manuals = manual_records(p)?;
    let fresh = if manuals.is_empty() {
        raw
    } else {
        apply_manual_records(&raw, &mut manuals, None, &tables, &index, modules)?
    };
    let mut catalog = catalog_export::build_catalog(
        &inputs,
        &fresh,
        &tables,
        &originals,
        code,
        japanese,
        &known,
        &receipts,
        &blocking_review_rects(&fresh),
    )?;
    bind_manual_receipts(&mut catalog.layout, &manuals)?;
    catalog.layout["source_environment"] =
        source_environment(profiles, &tables, &font_sources(modules)?);
    let mut expected = saved.clone();
    for (name, new_resource) in crate::map(&catalog.layout["resources"]) {
        let Some(old) = expected["resources"].get_mut(name) else {
            anyhow::bail!("实际重命名出现新字段所有者")
        };
        let actual = new_resource["actual"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("缺少实际新文件名"))?;
        ensure!(
            inputs.actual(name) == actual,
            "真实新文件名与实际映射不一致"
        );
        old["actual"] = new_resource["actual"].clone();
        old["extensionless_alias"] = new_resource["extensionless_alias"].clone();
    }
    ensure!(
        expected == catalog.layout,
        "重命名后原文字/原色/实际帧或独立原图归属不再完全一致，未提交；请先恢复或重新识别"
    );
    Ok((catalog, new_names, aliases))
}
