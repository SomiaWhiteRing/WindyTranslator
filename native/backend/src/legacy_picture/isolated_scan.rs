//! Explicit, ignored scan-only test executable entry for an authorized
//! isolated original project. This module is test-only and not a release RPC.
//! It cannot publish a layout, write an original, run the game, or read an
//! unrelated image/audio source. Full fresh derived evidence is emitted to
//! one new output directory; a receipt is written only after all checks.
use super::{
    background::ExposedBand,
    font::{glyph_cells, LegacyFontIndex},
    project::{frame_usages, ProjectInputs},
    project_scan::{scan_project_with_context, verify_originals, FreshRecognition, NaturalCall},
    recognition::PendingField,
    stage_oracle::trace_with_result,
    system_tables::system_tables,
};
use anyhow::{ensure, Context, Result};
use blake2::{digest::consts::U32, Blake2b};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    time::Instant,
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct SourceStamp {
    path: String,
    sha256: String,
    blake2b256: String,
    bytes: u64,
}
#[derive(Debug, Deserialize)]
struct ScanManifest {
    schema: u32,
    revision: String,
    frame_sha256: String,
    misaki_sha256: String,
    required_faces: Vec<u8>,
    // Optional externally verified hash of the exact compiled test binary.
    binary_sha256: Option<String>,
    files: Vec<SourceStamp>,
}
#[derive(Debug)]
struct ScanConfig {
    game: PathBuf,
    modules: PathBuf,
    frames: PathBuf,
    manifest: PathBuf,
    output: PathBuf,
    encoding: String,
    japanese: bool,
    catalog: bool,
}
fn sha(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn hash_file(path: &Path) -> Result<(String, String, u64)> {
    let mut f = BufReader::new(File::open(path)?);
    let mut s = Sha256::new();
    let mut b = Blake2b::<U32>::new();
    let mut n = 0u64;
    let mut data = [0u8; 64 * 1024];
    loop {
        let read = f.read(&mut data)?;
        if read == 0 {
            break;
        }
        s.update(&data[..read]);
        b.update(&data[..read]);
        n = n
            .checked_add(read as u64)
            .context("source length overflow")?;
    }
    Ok((
        format!("{:x}", s.finalize()),
        format!("{:x}", b.finalize()),
        n,
    ))
}
fn hex_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn image_ext(p: &Path) -> bool {
    p.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "png" | "bmp" | "xyz"))
}
fn root_lcf(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|x| x.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    name == "rpg_rt.ldb" || name == "rpg_rt.lmt" || name.ends_with(".lmu")
}
fn allowed_relative(path: &str) -> bool {
    // This test accepts manifest-normalized forward-slash relative names.
    // Reject traversal and ambiguous cross-platform path spellings.
    if path.is_empty()
        || path.contains(['\\', ':', '\0'])
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return false;
    }
    let parts = path.split('/').collect::<Vec<_>>();
    if parts.len() == 1 {
        return root_lcf(Path::new(path));
    }
    matches!(parts[0], "Picture" | "Title" | "Panorama" | "System") && image_ext(Path::new(path))
}
fn relative(path: &Path, root: &Path) -> Result<String> {
    path.strip_prefix(root)?
        .components()
        .map(|c| {
            c.as_os_str()
                .to_str()
                .context("source path not Unicode")
                .map(str::to_owned)
        })
        .collect::<Result<Vec<_>>>()
        .map(|v| v.join("/"))
}
fn collect_allowed(root: &Path) -> Result<BTreeSet<String>> {
    fn walk(root: &Path, path: &Path, out: &mut BTreeSet<String>) -> Result<()> {
        let meta = fs::symlink_metadata(path)?;
        ensure!(
            !meta.file_type().is_symlink(),
            "symlink in authorized picture source"
        );
        if meta.is_dir() {
            for ent in fs::read_dir(path)? {
                let ent = ent?;
                // The walker is entered only for four declared picture
                // folders. No other game folders or media are opened.
                walk(root, &ent.path(), out)?;
            }
        } else if meta.is_file() {
            let rel = relative(path, root)?;
            if allowed_relative(&rel) {
                ensure!(out.insert(rel), "duplicate physical source")
            }
        }
        Ok(())
    }
    let mut out = BTreeSet::new();
    for folder in ["Picture", "Title", "Panorama", "System"] {
        let path = root.join(folder);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(
                    meta.is_dir() && !meta.file_type().is_symlink(),
                    "invalid picture source folder"
                );
                walk(root, &path, &mut out)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    for ent in fs::read_dir(root)? {
        let ent = ent?;
        let p = ent.path();
        if !root_lcf(&p) {
            continue;
        }
        let ty = ent.file_type()?;
        ensure!(
            ty.is_file() && !ty.is_symlink(),
            "root LCF must be a real authorized file"
        );
        ensure!(out.insert(relative(&p, root)?), "duplicate root LCF");
    }
    Ok(out)
}
fn read_manifest(path: &Path) -> Result<(ScanManifest, String)> {
    let raw = fs::read(path)?;
    let digest = sha(&raw);
    let m: ScanManifest = serde_json::from_slice(&raw)?;
    ensure!(
        m.schema == 1 && !m.revision.is_empty(),
        "invalid scan manifest schema or revision"
    );
    ensure!(
        hex_digest(&m.frame_sha256) && hex_digest(&m.misaki_sha256),
        "invalid frame/font digest"
    );
    if let Some(s) = &m.binary_sha256 {
        ensure!(hex_digest(s), "invalid test binary digest")
    }
    let mut keys = BTreeSet::new();
    for f in &m.files {
        ensure!(
            allowed_relative(&f.path) && hex_digest(&f.sha256) && hex_digest(&f.blake2b256),
            "unauthorized or invalid source manifest item"
        );
        ensure!(keys.insert(&f.path), "duplicate source manifest item");
    }
    ensure!(!keys.is_empty(), "empty source manifest");
    let faces = m.required_faces.iter().copied().collect::<BTreeSet<_>>();
    ensure!(
        !faces.is_empty()
            && faces.contains(&0)
            && faces.len() == m.required_faces.len()
            && faces.iter().all(|&f| f <= 4),
        "invalid required source font profiles"
    );
    Ok((m, digest))
}
fn verify_source(root: &Path, manifest: &ScanManifest) -> Result<BTreeMap<String, SourceStamp>> {
    let expected = manifest
        .files
        .iter()
        .map(|v| (v.path.clone(), v.clone()))
        .collect::<BTreeMap<_, _>>();
    let found = collect_allowed(root)?;
    ensure!(
        found.iter().eq(expected.keys()),
        "authorized static/LCF source set differs from manifest"
    );
    for (name, stamp) in &expected {
        let p = root.join(name);
        ensure!(
            p.canonicalize()?.starts_with(root),
            "source escaped authorized root"
        );
        let (s, b, n) = hash_file(&p)?;
        ensure!(
            s == stamp.sha256 && b == stamp.blake2b256 && n == stamp.bytes,
            "original source fingerprint differs: {name}"
        );
    }
    Ok(expected)
}
fn write_new(path: &Path, value: &impl Serialize) -> Result<()> {
    let file = OpenOptions::new().create_new(true).write(true).open(path)?;
    let mut f = BufWriter::new(file);
    serde_json::to_writer(&mut f, value)?;
    f.write_all(b"\n")?;
    f.flush()?;
    Ok(())
}
fn mode_path(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("invalid authorized scan path {}", path.display()))
}
fn fresh_output(path: &Path, inputs: &[&Path]) -> Result<PathBuf> {
    ensure!(!path.exists(), "scan output must be a fresh directory");
    let parent = path
        .parent()
        .context("output missing parent")?
        .canonicalize()?;
    let filename = path.file_name().context("output missing name")?;
    ensure!(
        Path::new(filename)
            .components()
            .all(|c| matches!(c, Component::Normal(_))),
        "invalid output name"
    );
    let path = parent.join(filename);
    for input in inputs {
        ensure!(
            !path.starts_with(input) && !input.starts_with(&path),
            "scan output overlaps a source or module"
        );
    }
    // Only the explicitly supplied output directory is created.
    fs::create_dir(&path)?;
    Ok(path)
}
fn physical_review(mut value: Value, call: NaturalCall<'_>) -> Result<Value> {
    if let Some(number) = call.frame {
        if let Some(items) = value.as_array_mut() {
            for item in items {
                let mut bounds: [i64; 4] = serde_json::from_value(item["box"].clone())?;
                bounds[0] += call.rect[0] as i64;
                bounds[2] += call.rect[0] as i64;
                bounds[1] += call.rect[1] as i64;
                bounds[3] += call.rect[1] as i64;
                item["box"] = json!(bounds);
                item["frame"] = json!(number);
            }
        }
    }
    Ok(value)
}
fn run(cfg: ScanConfig) -> Result<Value> {
    let started = Instant::now();
    let game = mode_path(&cfg.game)?;
    let modules = mode_path(&cfg.modules)?;
    let frames = mode_path(&cfg.frames)?;
    let manifest_path = mode_path(&cfg.manifest)?;
    ensure!(
        game.is_dir() && modules.is_dir() && frames.is_file() && manifest_path.is_file(),
        "bad authorized scan input type"
    );
    ensure!(
        !game.join("StringScripts").exists() && !game.join("StringScripts_Origin").exists(),
        "scan requires a fresh isolated source, not a working layout project"
    );
    let (manifest, manifest_sha) = read_manifest(&manifest_path)?;
    let sources = verify_source(&game, &manifest)?;
    let raw_frames = fs::read(&frames)?;
    ensure!(
        sha(&raw_frames) == manifest.frame_sha256,
        "actual Rewriter frame JSON fingerprint differs"
    );
    let font = modules.join("PictureFonts/misaki-gothic.zip");
    ensure!(
        hash_file(&font)?.0 == manifest.misaki_sha256,
        "bundled Misaki source fingerprint differs"
    );
    let binary = hash_file(&std::env::current_exe()?)?.0;
    if cfg!(windows) {
        ensure!(
            manifest.binary_sha256.is_some(),
            "Windows scan requires exact test executable fingerprint"
        );
    }
    if let Some(expected) = &manifest.binary_sha256 {
        ensure!(
            &binary == expected,
            "compiled test executable fingerprint differs"
        )
    }
    let output = fresh_output(&cfg.output, &[&game, &modules, &frames, &manifest_path])?;
    let original_path = output.join("never-created-original-backups");
    verify_originals(&original_path, &BTreeSet::new())?;
    let inputs = ProjectInputs::discover(&game, IndexMap::new(), frame_usages(&raw_frames)?)?;
    let source_names = inputs
        .files
        .iter()
        .map(|(k, p)| Ok((k.clone(), relative(p, &game)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    for path in source_names.values() {
        ensure!(
            sources.contains_key(path),
            "reader resource is not in original manifest"
        )
    }
    let tables = system_tables(&game, &modules, &cfg.encoding)?;
    // Exactly the production measured provider receipt; only hashes are kept.
    let original_font_sources = cfg
        .catalog
        .then(|| super::runtime::font_sources(&modules))
        .transpose()?;
    let cells = glyph_cells(&modules, None)?;
    let actual_faces = cells.iter().map(|c| c.face).collect::<BTreeSet<_>>();
    ensure!(
        actual_faces
            == manifest
                .required_faces
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
        "actual loaded font profiles differ from required profiles"
    );
    // Only per-provider measured counts and hash receipts are persisted,
    // never Windows font files or their per-character pixels.
    let mut face_receipts = BTreeMap::<(u8, usize), (u64, Sha256)>::new();
    for c in &cells {
        let (n, digest) = face_receipts
            .entry((c.face, c.cell.height))
            .or_insert_with(|| (0, Sha256::new()));
        *n += 1;
        digest.update((c.ch as u32).to_le_bytes());
        digest.update((c.cell.width as u64).to_le_bytes());
        digest.update((c.cell.height as u64).to_le_bytes());
        digest.update(&c.cell.data);
    }
    let fonts=face_receipts.into_iter().map(|((face,height),(count,d))|json!({"face":face,"height":height,"cells":count,"measured_sha256":format!("{:x}",d.finalize())})).collect::<Vec<_>>();
    let index = LegacyFontIndex::from_cells(&cells);
    let mut supplement = super::residual_truecolor::Collector::new(cells);
    let metadata = json!({"schema":1,"scope":"fresh isolated direct f788 reader; derived evidence only; no source edits or persisted layout input","revision":manifest.revision,"platform":std::env::consts::OS,"architecture":std::env::consts::ARCH,"compiled_test_sha256":binary,
        "source_manifest_sha256":manifest_sha,"frame_sha256":manifest.frame_sha256,"misaki_sha256":manifest.misaki_sha256,"source_count":sources.len(),"native_count":inputs.files.len(),"fonts":fonts,
        "source_encoding":cfg.encoding,"japanese_source":cfg.japanese,
        "ordered_system":{"windows":tables.windows.iter().map(|v|sha(&v.data.iter().flatten().copied().collect::<Vec<_>>())).collect::<Vec<_>>(),"atlases":tables.atlases.iter().map(|a|sha(&a.iter().flat_map(|t|t.data.iter().flatten().copied()).collect::<Vec<_>>())).collect::<Vec<_>>() }});
    write_new(&output.join("metadata.json"), &metadata)?;
    let mut stages = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output.join("stages.jsonl"))?,
    );
    let mut count = 0usize;
    let mut stage_counts = BTreeMap::<String, usize>::new();
    let mut excluded_roles = BTreeMap::<String, Vec<super::native_source_types::Rect>>::new();
    let mut result = scan_project_with_context(
        &inputs,
        &original_path,
        &cfg.encoding,
        cfg.japanese,
        true,
        |_| Ok(()),
        |im, call| {
            let reader =
                || trace_with_result(im, &tables, &index, call.sheet, call.pending, call.review);
            let (traced, exclusions) = if cfg.catalog {
                super::joining::capture_original_exclusions(reader)
            } else {
                (reader(), vec![])
            };
            let (mut returned, mut pending, mut review, trace) = traced?;
            // Without final exclusion capture this run only receipts the frozen reader.
            if cfg.catalog
                && returned.is_none()
                && review.is_empty()
                && pending.is_empty()
                && exclusions.is_empty()
            {
                returned = supplement.observe(im, call, cfg.japanese, Some(&tables), &mut review);
            }
            if !matches!(call.kind, super::project_scan::CallKind::GridDiagnostic) {
                for b in exclusions {
                    if b[0] >= 0 && b[1] >= 0 && b[2] > b[0] && b[3] > b[1] {
                        let r = super::native_source_types::Rect::new(
                            call.rect[0] + b[0] as usize,
                            call.rect[1] + b[1] as usize,
                            call.rect[0] + b[2] as usize,
                            call.rect[1] + b[3] as usize,
                        );
                        if r.right <= call.rect[2] && r.bottom <= call.rect[3] {
                            excluded_roles
                                .entry(call.source.to_owned())
                                .or_default()
                                .push(r);
                        }
                    }
                }
            }
            count += 1;
            let kind = match call.kind {
                super::project_scan::CallKind::Whole => "whole",
                super::project_scan::CallKind::Sheet => "sheet",
                super::project_scan::CallKind::GridDiagnostic => "diagnostic",
            };
            *stage_counts.entry(kind.into()).or_default() += 1;
            let relative = source_names
                .get(call.source)
                .context("actual call source missing")?;
            let source_sha = &sources
                .get(relative)
                .context("actual call source not authorized")?
                .sha256;
            let digests = trace
                .as_object()
                .context("invalid stage receipt")?
                .iter()
                .map(|(k, v)| Ok((k.clone(), sha(&serde_json::to_vec(v)?))))
                .collect::<Result<BTreeMap<_, _>>>()?;
            let project_review =
                physical_review(trace.get("review").cloned().unwrap_or(Value::Null), call)?;
            // One actual direct reader invocation; the observer never
            // reconstructs a candidate or substitutes a second reading.
            serde_json::to_writer(
                &mut stages,
                &json!({"ordinal":count,"actual_source":relative,"source_sha256":source_sha,"call":call,"stage_sha256":digests,"trace":trace,"review_project_coordinates":project_review}),
            )?;
            stages.write_all(b"\n")?;
            let (scale, regions) = returned.unwrap_or((1, vec![]));
            Ok(FreshRecognition {
                scale,
                regions,
                review,
                pending: if pending.is_empty() {
                    None
                } else {
                    Some(pending.remove(0))
                },
            })
        },
        |p: &PendingField| p.band.key.clone(),
        |fields: &[&PendingField]| {
            ExposedBand::combine(&fields.iter().map(|p| p.band.clone()).collect::<Vec<_>>())
        },
        |im, p, paper| Ok(p.finish(im, paper, &tables)),
    )?;
    stages.flush()?;
    drop(stages);
    for (name, mut rows) in excluded_roles {
        let out = result.protected_roles.entry(name).or_default();
        out.append(&mut rows);
        out.sort();
        out.dedup();
    }
    ensure!(
        !original_path.exists(),
        "scan-only operation created original backups"
    );
    supplement.finish(&mut result);
    write_new(&output.join("supplemental-reads.json"), &result.supplemental_reads)?;
    write_new(&output.join("inventory.json"), &result.inventory)?;
    write_new(&output.join("fresh-fields.json"), &result.regions)?;
    write_new(&output.join("diagnostics.json"), &result.diagnostics)?;
    write_new(
        &output.join("fresh-layout-meta.json"),
        &json!({"measured": result.measured, "picture_types": result.picture_types}),
    )?;
    // Raw original event-role identities are derived from authorized LCF;
    // no game program is run and no other source directory is opened.
    let db = game.join("RPG_RT.ldb");
    let hex = |b: &[u8]| b.iter().map(|v| format!("{v:02x}")).collect::<String>();
    let raw_single = super::roles::programmed_single_cell_banks(&db, false)
        .iter()
        .map(|v| hex(v))
        .collect::<Vec<_>>();
    let raw_padded = super::roles::programmed_single_cell_banks(&db, true)
        .iter()
        .map(|v| hex(v))
        .collect::<Vec<_>>();
    let raw_vertical = super::roles::programmed_vertical_picture_banks(&game)
        .iter()
        .map(|(v, shape)| (hex(v), *shape))
        .collect::<IndexMap<_, _>>();
    write_new(
        &output.join("program-roles.json"),
        &json!({"single_raw_hex":raw_single,"padded_raw_hex":raw_padded,"vertical_raw_hex":raw_vertical}),
    )?;
    ensure!(
        verify_source(&game, &manifest)? == sources,
        "source changed during scan"
    );
    ensure!(
        sha(&fs::read(&frames)?) == manifest.frame_sha256,
        "actual frame index changed during scan"
    );
    ensure!(
        hash_file(&manifest_path)?.0 == manifest_sha,
        "source manifest changed during scan"
    );
    ensure!(
        hash_file(&font)?.0 == manifest.misaki_sha256,
        "font source changed during scan"
    );
    let mut names = vec![
        "metadata.json",
        "stages.jsonl",
        "supplemental-reads.json",
        "inventory.json",
        "fresh-fields.json",
        "fresh-layout-meta.json",
        "diagnostics.json",
        "program-roles.json",
    ];
    let mut catalog_summary = Value::Null;
    if cfg.catalog {
        // Optional *same* fresh original reader result, exact production native
        // authority and protected original exclusions. No second recognition,
        // translation, original backup staging, or source write is performed.
        let protected = super::runtime::blocking_review_rects(&result);
        let mut catalog = super::catalog_export::build_catalog(
            &inputs,
            &result,
            &tables,
            &original_path,
            &cfg.encoding,
            cfg.japanese,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &protected,
        )?;
        let environment = super::runtime::source_environment(
            metadata["fonts"].clone(),
            &tables,
            original_font_sources
                .as_ref()
                .context("missing actual provider source receipt")?,
        );
        catalog.layout["source_environment"] = environment.clone();
        let old_formal = result.regions.values().map(Vec::len).sum::<usize>();
        let authorized = catalog.layout["assets"]
            .as_object()
            .context("missing actual schema3 assets")?
            .len();
        let mut pending_fields = 0usize;
        let mut pending_reviews = 0usize;
        let mut supplemental_by_kind = [0usize; 3];
        let mut reasons = BTreeMap::<String, usize>::new();
        let mut per_resource = BTreeMap::<String, Value>::new();
        for (name, rows) in &catalog.pending {
            let mut f = 0;
            let mut r = 0;
            let mut kinds = [0usize; 3];
            for row in rows {
                if row["kind"] == "fresh-reader-field-without-native-write-proof" {
                    f += 1;
                    *reasons
                        .entry(
                            row["reason"]
                                .as_str()
                                .unwrap_or("unknown native proof refusal")
                                .to_owned(),
                        )
                        .or_default() += 1;
                } else if row["kind"] == "supplemental-read" {
                    let c = &row["candidate"];
                    let k = match (c["scope"].as_str(), c["complete_field"].as_bool()) {
                        (Some("whole-closed-band"), Some(true)) if c["measured_source_faces"] == json!([0,1,2,3,4]) => 0,
                        (Some("whole-closed-band"), Some(true)) => 1,
                        (Some("isolated-color-span"), Some(false)) => 2,
                        _ => anyhow::bail!("unclassified supplemental read in isolated scan output"),
                    };
                    kinds[k] += 1;
                } else {
                    r += 1;
                }
            }
            pending_fields += f;
            pending_reviews += r;
            for (total, count) in supplemental_by_kind.iter_mut().zip(kinds) {
                *total += count;
            }
            per_resource.insert(name.clone(), json!({"write_pending":f,"reader_review":r,"supplemental_reads":kinds.iter().sum::<usize>(),"full_band_all_five":kinds[0],"full_band_limited_profiles":kinds[1],"isolated_palette_span":kinds[2]}));
        }
        ensure!(
            old_formal == authorized + pending_fields,
            "fresh original reader accounting differs from actual catalog"
        );
        catalog_summary = json!({"schema":3,"scope":"native source write authority after original reader and verified whole bands; no translated target write attempted","reader_formal":old_formal,"write_authorized":authorized,"write_pending":pending_fields,"reader_review":pending_reviews,"supplemental_readonly":supplemental_by_kind.iter().sum::<usize>(),"full_band_all_five":supplemental_by_kind[0],"full_band_limited_profiles":supplemental_by_kind[1],"isolated_palette_span":supplemental_by_kind[2],"pending_reasons":reasons,"pending_by_resource":per_resource,"block_key_count":catalog.blocks.len(),"source_roles_count":result.protected_roles.values().map(Vec::len).sum::<usize>(),"blocking_review_rect_count":protected.values().map(Vec::len).sum::<usize>()});
        // Every actual resource/formal/pending count can be reconciled with
        // the raw scanner. Keep this list separately from the short receipt.
        let mut resource_counts = BTreeMap::<String, [usize; 4]>::new();
        for (name, rows) in &result.regions {
            resource_counts.entry(name.clone()).or_default()[0] = rows.len();
        }
        for row in catalog.layout["assets"]
            .as_object()
            .context("missing authorized catalog rows")?
            .values()
        {
            let name = row["file"]
                .as_str()
                .context("authorized row missing resource")?;
            resource_counts.entry(name.into()).or_default()[1] += 1;
        }
        for (name, rows) in &catalog.pending {
            for row in rows {
                if row["kind"] == "supplemental-read" {continue;}
                let i = if row["kind"] == "fresh-reader-field-without-native-write-proof" {
                    2
                } else {
                    3
                };
                resource_counts.entry(name.clone()).or_default()[i] += 1;
            }
        }
        ensure!(
            resource_counts.values().all(|r| r[0] == r[1] + r[2]),
            "raw field/source authority count differs within resource"
        );
        write_new(
            &output.join("fresh-catalog-resource-counts.json"),
            &json!({"columns":["reader_formal","write_authorized","write_pending","reader_review"],"resources":resource_counts}),
        )?;
        write_new(&output.join("fresh-catalog-layout.json"), &catalog.layout)?;
        write_new(&output.join("fresh-catalog-blocks.json"), &catalog.blocks)?;
        write_new(&output.join("fresh-catalog-pending.json"), &catalog.pending)?;
        write_new(
            &output.join("fresh-catalog-inventory.json"),
            &catalog.inventory,
        )?;
        write_new(&output.join("fresh-catalog-summary.json"), &catalog_summary)?;
        names.extend([
            "fresh-catalog-layout.json",
            "fresh-catalog-blocks.json",
            "fresh-catalog-pending.json",
            "fresh-catalog-inventory.json",
            "fresh-catalog-summary.json",
            "fresh-catalog-resource-counts.json",
        ]);
        ensure!(
            !original_path.exists(),
            "scan-only catalog created an original backup"
        );
        ensure!(
            verify_source(&game, &manifest)? == sources,
            "original source changed during catalog proof"
        );
        ensure!(
            sha(&fs::read(&frames)?) == manifest.frame_sha256,
            "actual frame index changed during catalog proof"
        );
        let final_font_sources = super::runtime::font_sources(&modules)?;
        let final_tables = system_tables(&game, &modules, &cfg.encoding)?;
        ensure!(
            environment
                == super::runtime::source_environment(
                    metadata["fonts"].clone(),
                    &final_tables,
                    &final_font_sources
                ),
            "actual original provider/System source changed during catalog proof"
        );
        ensure!(
            hash_file(&manifest_path)?.0 == manifest_sha
                && hash_file(&font)?.0 == manifest.misaki_sha256,
            "actual authorized manifest/font changed during catalog proof"
        );
    }
    let files = names
        .into_iter()
        .map(|name| Ok((name.to_owned(), hash_file(&output.join(name))?.0)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let formal = result.regions.values().map(Vec::len).sum::<usize>();
    let review_count = result
        .inventory
        .values()
        .map(|v| v["candidates"].as_array().map_or(0, Vec::len))
        .sum::<usize>();
    let mut receipt = json!({"schema":1,"ok":true,"source_unchanged":true,"source_manifest_sha256":manifest_sha,"frame_sha256":manifest.frame_sha256,"compiled_test_sha256":binary,"revision":manifest.revision,
        "source_count":sources.len(),"native_count":inputs.files.len(),"formal":formal,"review":review_count,
        "natural_calls":count,"call_kinds":stage_counts,"diagnostic_count":result.diagnostics.len(),"derived_files_sha256":files,
        "elapsed_seconds":started.elapsed().as_secs_f64()});
    if cfg.catalog {
        receipt["catalog"] = catalog_summary;
    }
    let tmp = output.join(".receipt.tmp");
    write_new(&tmp, &receipt)?;
    fs::rename(&tmp, output.join("receipt.json"))?;
    Ok(receipt)
}

/// Build and run the ordinary Windows backend test executable explicitly:
/// --ignored --exact legacy_picture::isolated_scan::actual_legacy_scan_only
/// Required env: GAME, MODULES, FRAMES, MANIFEST, OUTPUT, ENCODING, JAPANESE
/// prefixed by WINDY_LEGACY_SCAN_. Optional CATALOG=1 derives actual schema3 write authority in the same attempt. The operator authorizes the isolated input
/// root and supplies the exact verified Rewriter frame JSON and manifest.
/// No credentials, browser, game process or network is needed.
#[test]
#[ignore = "explicit authorized isolated legacy picture scan; emits private derived evidence only"]
fn actual_legacy_scan_only() -> Result<()> {
    let var = |suffix: &str| {
        std::env::var(format!("WINDY_LEGACY_SCAN_{suffix}"))
            .with_context(|| format!("missing WINDY_LEGACY_SCAN_{suffix}"))
    };
    let cfg = ScanConfig {
        game: var("GAME")?.into(),
        modules: var("MODULES")?.into(),
        frames: var("FRAMES")?.into(),
        manifest: var("MANIFEST")?.into(),
        output: var("OUTPUT")?.into(),
        encoding: var("ENCODING")?,
        catalog: match std::env::var("WINDY_LEGACY_SCAN_CATALOG").ok().as_deref() {
            None | Some("0") => false,
            Some("1") => true,
            _ => anyhow::bail!("CATALOG must be 0 or 1"),
        },
        japanese: match var("JAPANESE")?.as_str() {
            "1" => true,
            "0" => false,
            _ => anyhow::bail!("JAPANESE must be 1 or 0"),
        },
    };
    let result = run(cfg)?;
    println!("legacy scan-only receipt {result}");
    Ok(())
}

#[test]
fn scan_manifest_rejects_extra_image_unsafe_path_and_tampered_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("source");
    fs::create_dir_all(root.join("Picture")).unwrap();
    fs::create_dir_all(root.join("Other")).unwrap();
    fs::write(root.join("Picture/a.png"), b"test static source bytes").unwrap();
    fs::write(
        root.join("Other/inert.txt"),
        b"not an authorized picture or LCF",
    )
    .unwrap();
    fs::write(root.join("RPG_RT.ldb"), b"test LCF bytes").unwrap();
    let root = root.canonicalize().unwrap();
    let files = ["Picture/a.png", "RPG_RT.ldb"]
        .into_iter()
        .map(|path| {
            let (s, b, n) = hash_file(&root.join(path)).unwrap();
            SourceStamp {
                path: path.into(),
                sha256: s,
                blake2b256: b,
                bytes: n,
            }
        })
        .collect::<Vec<_>>();
    let m = ScanManifest {
        schema: 1,
        revision: "synthetic-test".into(),
        frame_sha256: "0".repeat(64),
        misaki_sha256: "0".repeat(64),
        required_faces: vec![0],
        binary_sha256: None,
        files,
    };
    assert_eq!(verify_source(&root, &m).unwrap().len(), 2);
    assert!(fresh_output(&root.join("out"), &[&root]).is_err());
    assert!(!allowed_relative("Picture/../Other/inert.txt"));
    assert!(!allowed_relative("Picture\\a.png"));
    assert!(!allowed_relative("Other/inert.txt"));
    fs::write(root.join("Picture/b.png"), b"unlisted static source").unwrap();
    assert!(verify_source(&root, &m).is_err());
    fs::remove_file(root.join("Picture/b.png")).unwrap();
    fs::write(root.join("Picture/a.png"), b"different source bytes").unwrap();
    assert!(verify_source(&root, &m).is_err());
}
