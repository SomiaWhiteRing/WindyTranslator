//! Project-wide picture rows, spilled per original source. The scanner still
//! owns the whole project and its shared witnesses, frame rules and banner
//! family decisions; only the already-complete output records leave memory.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{
    ser::{Error as _, SerializeMap},
    Serialize, Serializer,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

struct SourceRows {
    path: PathBuf,
    count: usize,
}
pub(super) struct AssetSpool {
    temp: tempfile::TempDir,
    // The on-disk filenames are internal counters, never source path strings.
    next: usize,
    sources: BTreeMap<String, SourceRows>,
    // The former serde_json::Map uses preserve_order. A shared-pass replace
    // removes that source's old rows, then appends all of its new rows.
    order: Vec<String>,
    count: usize,
}
impl AssetSpool {
    pub fn new(folder: &Path) -> Result<Self> {
        Ok(Self {
            temp: tempfile::Builder::new()
                .prefix(".picture-assets-")
                .tempdir_in(folder)?,
            next: 0,
            sources: BTreeMap::new(),
            order: Vec::new(),
            count: 0,
        })
    }

    fn write_rows(&mut self, name: &str, rows: &[Value]) -> Result<SourceRows> {
        ensure!(!rows.is_empty(), "empty source spool");
        let serial = self.next;
        self.next = self
            .next
            .checked_add(1)
            .context("picture source spool counter overflow")?;
        let path = self.temp.path().join(format!("{serial}.jsonl"));
        let mut out = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?,
        );
        for row in rows {
            ensure!(
                row["file"].as_str() == Some(name),
                "picture row/source identity differs"
            );
            // Every row is the existing complete Value, including its exact
            // base64 proof strings, not a re-created proof or a proposal.
            serde_json::to_writer(&mut out, row)?;
            out.write_all(b"\n")?;
        }
        out.flush()?;
        Ok(SourceRows {
            path,
            count: rows.len(),
        })
    }

    pub fn insert(&mut self, name: &str, rows: &[Value]) -> Result<()> {
        ensure!(
            !self.sources.contains_key(name),
            "duplicate initial picture source"
        );
        self.replace(name, rows)
    }

    pub fn replace(&mut self, name: &str, rows: &[Value]) -> Result<()> {
        let new = if rows.is_empty() {
            None
        } else {
            Some(self.write_rows(name, rows)?)
        };
        if let Some(old) = self.sources.remove(name) {
            self.count -= old.count;
            self.order.retain(|n| n != name);
            fs::remove_file(old.path)?;
        }
        if let Some(entry) = new {
            self.count = self
                .count
                .checked_add(entry.count)
                .context("picture row count overflow")?;
            self.order.push(name.to_owned());
            self.sources.insert(name.to_owned(), entry);
        }
        Ok(())
    }

    fn read_source(
        name: &str,
        source: &SourceRows,
        mut visit: impl FnMut(usize, Value) -> Result<()>,
    ) -> Result<()> {
        let mut input = BufReader::new(File::open(&source.path)?);
        let mut line = String::new();
        let mut count = 0usize;
        loop {
            line.clear();
            if input.read_line(&mut line)? == 0 {
                break;
            }
            ensure!(count < source.count, "too many picture spool rows");
            let row: Value = serde_json::from_str(&line)?;
            ensure!(
                row["file"].as_str() == Some(name),
                "picture spool source changed"
            );
            visit(count, row)?;
            count += 1;
        }
        ensure!(count == source.count, "missing picture spool rows");
        Ok(())
    }

    pub fn single(&self, name: &str) -> Result<Option<Value>> {
        let Some(entry) = self.sources.get(name).filter(|s| s.count == 1) else {
            return Ok(None);
        };
        let mut value = None;
        Self::read_source(name, entry, |_, row| {
            value = Some(row);
            Ok(())
        })?;
        Ok(value)
    }

    /// Banner certification changes one already-present row without moving
    /// its key; unlike shared replacement this must not change insertion order.
    pub fn update_single(&mut self, name: &str, row: Value) -> Result<()> {
        ensure!(
            self.sources.get(name).is_some_and(|s| s.count == 1),
            "banner source not single"
        );
        let new = self.write_rows(name, &[row])?;
        let old = self
            .sources
            .insert(name.to_owned(), new)
            .context("missing banner source")?;
        fs::remove_file(old.path)?;
        Ok(())
    }

    pub fn for_each(&self, mut visit: impl FnMut(&str, &Value) -> Result<()>) -> Result<()> {
        let mut seen = 0usize;
        for name in &self.order {
            let source = self
                .sources
                .get(name)
                .context("missing ordered picture source")?;
            let prefix = URL_SAFE_NO_PAD.encode(name.as_bytes());
            Self::read_source(name, source, |j, row| {
                let id = format!("{prefix}_{j}");
                visit(&id, &row)?;
                seen += 1;
                Ok(())
            })?;
        }
        ensure!(seen == self.count, "picture spool row count changed");
        Ok(())
    }

    pub fn save_outputs(
        &self,
        folder: &Path,
        schema: u64,
        picture_types: &Value,
        blocks: &Value,
    ) -> Result<()> {
        // Both complete output byte streams must be successfully serialized
        // before either public cache member is replaced. Layout is committed
        // last, so a render/spool/write failure cannot replace the old layout.
        let layout = LayoutStream {
            schema,
            assets: self,
            picture_types,
            atlases: [],
        };
        let layout_stage = stage_json(folder, &layout)?;
        let blocks_stage = stage_json(folder, blocks)?;
        let blocks_path = folder.join("blocks.json");
        let layout_path = folder.join("layout.json");

        // Preserve the previous blocks on an ordinary layout rename failure.
        // The original source isn't involved; only these two cache members are.
        let old_blocks = if blocks_path.try_exists()? {
            let mut backup = tempfile::NamedTempFile::new_in(folder)?;
            io::copy(&mut File::open(&blocks_path)?, backup.as_file_mut())?;
            backup.as_file_mut().sync_all()?;
            Some(backup)
        } else {
            None
        };
        blocks_stage
            .persist(&blocks_path)
            .context("无法写入图片块索引")?;
        if let Err(e) = layout_stage.persist(&layout_path) {
            let rollback = if let Some(old) = old_blocks {
                old.persist(&blocks_path).map(|_| ()).map_err(|x| x.error)
            } else {
                fs::remove_file(&blocks_path)
            };
            rollback.context("图片布局保存失败，且无法恢复原图片块索引")?;
            return Err(e).context("无法写入图片布局");
        }
        Ok(())
    }
}

impl Serialize for AssetSpool {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.count))?;
        // A serde error from the output writer is propagated, not silently
        // skipped. One decoded row is alive, not the whole project tree.
        self.for_each(|id, row| {
            map.serialize_entry(id, row)
                .map_err(|e| anyhow::anyhow!("{e}"))
        })
        .map_err(S::Error::custom)?;
        map.end()
    }
}

// The order is the original json! layout insertion order; serde_json's
// preserve_order is part of the existing schema-2 byte format.
#[derive(Serialize)]
struct LayoutStream<'a> {
    schema: u64,
    assets: &'a AssetSpool,
    picture_types: &'a Value,
    atlases: [Value; 0],
}

fn stage_json(folder: &Path, value: &impl Serialize) -> Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
    {
        let mut out = BufWriter::new(tmp.as_file_mut());
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut out, fmt))?;
        writeln!(out)?;
        out.flush()?;
    }
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_migration::pipeline;
    use serde_json::json;

    fn row(file: &str, text: &str, x: usize, aliases: &[&str], frame: bool) -> Value {
        let mut v = json!({
            "recognition_schema": pipeline::SCHEMA, "file":file, "resource_aliases":aliases,
            "text":text, "x":x,"y":1,"kind":"fixed",
            "evidence":{"kind":"Horizontal","mask":"B1:AQAAAAE=","style":"C0:abc"}
        });
        if frame {
            v["frame"] = 1.into();
            v["grid"] = json!([2, 1]);
        }
        v
    }

    fn id(file: &str, j: usize) -> String {
        format!("{}_{j}", URL_SAFE_NO_PAD.encode(file.as_bytes()))
    }
    fn reference_insert(layout: &mut Value, file: &str, rows: &[Value], replace: bool) {
        if replace {
            layout["assets"]
                .as_object_mut()
                .unwrap()
                .retain(|_, v| v["file"] != file);
        }
        for (j, row) in rows.iter().enumerate() {
            layout["assets"][id(file, j)] = row.clone();
        }
    }
    fn reference_bytes(value: &Value) -> Vec<u8> {
        let mut bytes = Vec::new();
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        value
            .serialize(&mut serde_json::Serializer::with_formatter(&mut bytes, fmt))
            .unwrap();
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn spool_replacement_preserves_original_asset_and_alias_stable_order_and_bytes() {
        let d = tempfile::tempdir().unwrap();
        let mut spool = AssetSpool::new(d.path()).unwrap();
        let mut want =
            json!({"schema":pipeline::SCHEMA,"assets":{},"picture_types":{},"atlases":[]});
        let shared = ["same", "same.png"];
        let a = [
            row("a.png", "青葉", 2, &shared, false),
            row("a.png", "小径", 2, &shared, false),
        ];
        let b = [row("nested/β.png", "山", 2, &shared, true)];
        let c = [row("c.png", "森", 2, &shared, false)];
        for (name, rows) in [
            ("a.png", &a[..]),
            ("nested/β.png", &b[..]),
            ("c.png", &c[..]),
        ] {
            spool.insert(name, rows).unwrap();
            reference_insert(&mut want, name, rows, false);
        }
        let a_new = [row("a.png", "野原", 2, &shared, false)];
        spool.replace("a.png", &a_new).unwrap();
        reference_insert(&mut want, "a.png", &a_new, true);
        spool.replace("nested/β.png", &[]).unwrap();
        reference_insert(&mut want, "nested/β.png", &[], true);
        let other = [row("other.png", "朝霧", 2, &shared, true)];
        spool.replace("other.png", &other).unwrap();
        reference_insert(&mut want, "other.png", &other, true);
        // A banner-like single field update keeps the source's prior key.
        let mut c_row = spool.single("c.png").unwrap().unwrap();
        c_row["kind"] = "banner".into();
        c_row["evidence"]["kind"] = "Banner".into();
        c_row["evidence"]["banner"] = json!({"proof":"whole original source cap"});
        spool.update_single("c.png", c_row.clone()).unwrap();
        want["assets"][id("c.png", 0)] = c_row;
        want["picture_types"] = json!({"other.png":"complex","a.png":"complex","c.png":"banner"});
        let mut replay = json!({"schema":pipeline::SCHEMA,"assets":{},"picture_types":want["picture_types"],"atlases":[]});
        spool
            .for_each(|key, row| {
                replay["assets"][key] = row.clone();
                Ok(())
            })
            .unwrap();
        let blocks = pipeline::spool_blocks(&spool).unwrap();
        assert_eq!(blocks, pipeline::blocks(&replay));
        assert_eq!(blocks, pipeline::blocks(&want));
        spool
            .save_outputs(d.path(), pipeline::SCHEMA, &want["picture_types"], &blocks)
            .unwrap();
        assert_eq!(
            fs::read(d.path().join("layout.json")).unwrap(),
            reference_bytes(&want)
        );
        assert_eq!(
            fs::read(d.path().join("blocks.json")).unwrap(),
            reference_bytes(&pipeline::blocks(&want))
        );
        assert!(
            blocks["same"].as_str().unwrap().find("森").unwrap()
                < blocks["same"].as_str().unwrap().find("野原").unwrap()
        );
        let spool_path = spool.temp.path().to_path_buf();
        drop(spool);
        assert!(!spool_path.exists());
    }

    #[test]
    fn failed_spool_read_or_final_cache_write_never_replaces_previous_layout() {
        let d = tempfile::tempdir().unwrap();
        let mut spool = AssetSpool::new(d.path()).unwrap();
        spool
            .insert("a", &[row("a", "青葉", 1, &["a"], false)])
            .unwrap();
        let layout = d.path().join("layout.json");
        let blocks = d.path().join("blocks.json");
        fs::write(&layout, b"old-layout").unwrap();
        fs::write(&blocks, b"old-blocks").unwrap();
        fs::write(&spool.sources["a"].path, b"{truncated").unwrap();
        assert!(spool
            .save_outputs(d.path(), 2, &json!({}), &json!({"a":"payload"}))
            .is_err());
        assert_eq!(fs::read(&layout).unwrap(), b"old-layout");
        assert_eq!(fs::read(&blocks).unwrap(), b"old-blocks");
        spool
            .replace("a", &[row("a", "青葉", 1, &["a"], false)])
            .unwrap();
        fs::remove_file(&blocks).unwrap();
        fs::create_dir(&blocks).unwrap();
        assert!(spool
            .save_outputs(d.path(), 2, &json!({}), &json!({"a":"payload"}))
            .is_err());
        assert_eq!(fs::read(&layout).unwrap(), b"old-layout");
        // Blocks may have been staged successfully, but the layout cannot
        // replace this pre-existing directory. Its original prior blocks
        // must be restored, not left with an unrelated new layout index.
        fs::remove_dir(&blocks).unwrap();
        fs::write(&blocks, b"prior-index").unwrap();
        fs::remove_file(&layout).unwrap();
        fs::create_dir(&layout).unwrap();
        assert!(spool
            .save_outputs(d.path(), 2, &json!({}), &json!({"a":"new"}))
            .is_err());
        assert!(layout.is_dir());
        assert_eq!(fs::read(&blocks).unwrap(), b"prior-index");
    }

    fn fixture_modules(root: &Path) -> PathBuf {
        let p = root.join("modules/PictureFonts");
        fs::create_dir_all(&p).unwrap();
        let installed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../modules/PictureFonts/misaki-gothic.zip");
        fs::copy(installed, p.join("misaki-gothic.zip")).unwrap();
        root.join("modules")
    }
    fn paint(
        cat: &crate::picture_migration::glyph::GlyphCatalog,
        face: u8,
        size: usize,
        raw: &mut [u8],
        w: usize,
        x: usize,
        y: usize,
        text: &str,
    ) {
        let mut pen = x;
        for ch in text.chars() {
            let g = cat
                .cells
                .iter()
                .find(|g| g.face == face && g.height == size && g.ch == ch)
                .unwrap();
            for (dx, &bits) in g.columns.iter().enumerate() {
                for dy in 0..size {
                    if bits & (1 << dy) != 0 {
                        raw[(y + dy) * w + pen + dx] = 1;
                    }
                }
            }
            pen += g.columns.len();
        }
    }
    fn indexed(path: &Path, w: usize, h: usize, raw: &[u8], mut palette: Vec<u8>) {
        palette.resize(768, 0);
        let f = File::create(path).unwrap();
        let mut enc = png::Encoder::new(f, w as u32, h as u32);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_palette(palette);
        enc.write_header().unwrap().write_image_data(raw).unwrap();
    }
    fn prepare_synthetic(game: &Path, modules: &Path, frames: &Path, dest: &Path) -> Value {
        fs::create_dir_all(dest).unwrap();
        let mut paths = crate::storage::Paths::new(dest, game).unwrap();
        paths.pictures = dest.join("cache");
        let (queue, _rx) = std::sync::mpsc::channel();
        let events = crate::Events {
            queue,
            send: Box::new(|_, _| {}),
            epoch: 0,
            stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            logfile: None,
        };
        let records =
            pipeline::prepare(&paths, modules, &dest.join("p"), frames, "932", &events).unwrap();
        assert_eq!(records.as_object().unwrap().len(), 3);
        let layout: Value =
            serde_json::from_slice(&fs::read(dest.join("p/layout.json")).unwrap()).unwrap();
        let blocks: Value =
            serde_json::from_slice(&fs::read(dest.join("p/blocks.json")).unwrap()).unwrap();
        assert_eq!(blocks, pipeline::blocks(&layout));
        assert!(!fs::read_dir(dest.join("p")).unwrap().any(|p| p
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".picture-assets-")));
        layout
    }

    #[test]
    fn fully_natural_shared_witnesses_replace_affected_sources_in_original_order() {
        // Real source discovery and prepare. Two independent original assets
        // expose one another's actual irregular paper beneath complete ink.
        // Each also has its own previously proved separate field, so the
        // shared pass must replace all rows, not append duplicate old rows.
        use crate::picture_migration::glyph::GlyphCatalog;
        let d = tempfile::tempdir().unwrap();
        let game = d.path().join("game");
        let pictures = game.join("Picture");
        fs::create_dir_all(&pictures).unwrap();
        fs::write(game.join("RPG_RT.lmt"), b"\x0aLcfMapTree\0\0\0\0").unwrap();
        fs::write(game.join("RPG_RT.ldb"), b"\x0bLcfDataBase\0").unwrap();
        let modules = fixture_modules(d.path());
        let cat = GlyphCatalog::build(&modules).unwrap();
        let (w, h) = (144, 48);
        let mut palette = vec![37, 51, 69, 248, 242, 228, 12, 8, 6];
        for i in 0..11u8 {
            palette.extend([20 + i * 2, 40 + i, 63 + i * 3]);
        }
        let mut paper = vec![0; w * h];
        let mut seed = 0x23cc_701du32;
        for y in 4..21 {
            for x in 0..w {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                paper[y * w + x] = 3 + (seed % 11) as u8;
            }
        }
        let mut originals = BTreeMap::new();
        for (name, word, later, x) in [
            ("a_shared.png", "青葉通路", "朝霧森林", 8),
            ("c_shared.png", "銀雪山道", "白雲草原", 88),
        ] {
            let mut pixels = paper.clone();
            paint(&cat, 0, 8, &mut pixels, w, x, 9, word);
            paint(&cat, 0, 8, &mut pixels, w, 8, 31, later);
            indexed(&pictures.join(name), w, h, &pixels, palette.clone());
            originals.insert(name, pixels);
        }
        let mut anchor = vec![0; w * h];
        paint(&cat, 0, 8, &mut anchor, w, 8, 31, "木立水辺");
        indexed(
            &pictures.join("b_anchor.png"),
            w,
            h,
            &anchor,
            palette.clone(),
        );
        let frames = d.path().join("frames.json");
        fs::write(
            &frames,
            serde_json::to_vec(&json!({
                "a_shared":[{"Item1":0,"Item2":0,"Item3":0}],
                "b_anchor":[{"Item1":0,"Item2":0,"Item3":0}],
                "c_shared":[{"Item1":0,"Item2":0,"Item3":0}],
            }))
            .unwrap(),
        )
        .unwrap();
        let before: Vec<_> = ["a_shared.png", "b_anchor.png", "c_shared.png"]
            .into_iter()
            .map(|n| (n, fs::read(pictures.join(n)).unwrap()))
            .collect();
        let layout = prepare_synthetic(&game, &modules, &frames, &d.path().join("first"));
        let rows = layout["assets"].as_object().unwrap();
        let want = [
            ("b_anchor.png", "木立水辺", "Solid"),
            ("a_shared.png", "青葉通路", "SharedWitness"),
            ("a_shared.png", "朝霧森林", "Solid"),
            ("c_shared.png", "銀雪山道", "SharedWitness"),
            ("c_shared.png", "白雲草原", "Solid"),
        ];
        let actual = rows
            .values()
            .map(|r| {
                (
                    r["file"].as_str().unwrap(),
                    r["text"].as_str().unwrap(),
                    r["evidence"]["lines"][0]["paper"]["kind"].as_str().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, want);
        for r in rows
            .values()
            .filter(|r| r["evidence"]["lines"][0]["paper"]["kind"] == "SharedWitness")
        {
            let peers = r["evidence"]["lines"][0]["paper"]["shared"]
                .as_array()
                .unwrap();
            assert_eq!(peers.len(), 2);
            assert_ne!(
                peers[0]["source"]["fingerprint"],
                peers[1]["source"]["fingerprint"]
            );
        }
        for (name, bytes) in &before {
            assert_eq!(&fs::read(pictures.join(name)).unwrap(), bytes);
        }

        // An exposed disagreement in the common irregular band must block
        // both shared fields; their separate ordinary fields remain.
        let mut conflicting = originals.remove("c_shared.png").unwrap();
        let pos = 10 * w + 71;
        conflicting[pos] = if conflicting[pos] == 3 { 4 } else { 3 };
        indexed(&pictures.join("c_shared.png"), w, h, &conflicting, palette);
        let layout = prepare_synthetic(&game, &modules, &frames, &d.path().join("conflict"));
        let rows = layout["assets"].as_object().unwrap();
        assert_eq!(rows.len(), 3);
        assert!(!rows
            .values()
            .any(|r| r["evidence"]["lines"][0]["paper"]["kind"] == "SharedWitness"));
        assert_eq!(
            rows.values()
                .map(|r| r["file"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["a_shared.png", "b_anchor.png", "c_shared.png"]
        );
    }

    #[test]
    fn same_width_banner_families_remain_global_and_do_not_move_source_rows() {
        use crate::picture_migration::{
            glyph::{GlyphCatalog, GlyphCell},
            render::{self, FieldRecord},
            roles::{self, FrameIndex, ProgramRoles, ResourceCatalog, RuntimeBanks},
            source::SourceRaster,
            types::SystemTables,
        };
        let d = tempfile::tempdir().unwrap();
        let game = d.path().join("game");
        let pictures = game.join("Picture");
        fs::create_dir_all(&pictures).unwrap();
        let modules = fixture_modules(d.path());
        let installed = GlyphCatalog::build(&modules).unwrap();
        // An independently constructed synthetic 12-pixel font from the
        // bundled 8px bitmap shapes, *not* a substitute claim about Windows MS.
        // Its exact measured cells feed the real locator, joining and paper
        // logic; no manufactured field or proof enters the banner solver.
        let labels = ["青葉通", "銀雪山", "木立水", "朝霧"];
        let mut cell_chars = std::collections::BTreeSet::new();
        cell_chars.extend(labels.iter().flat_map(|s| s.chars()));
        let cells = cell_chars
            .into_iter()
            .map(|ch| {
                let original = installed
                    .cells
                    .iter()
                    .find(|g| g.face == 0 && g.height == 8 && g.ch == ch)
                    .unwrap();
                let mut columns = vec![0u16; 12];
                for dx in 0..11 {
                    let sx = dx * original.columns.len() / 11;
                    for dy in 0..11 {
                        let sy = dy * 8 / 11;
                        if original.columns[sx] & (1 << sy) != 0 {
                            columns[dx] |= 1 << dy;
                        }
                    }
                }
                GlyphCell {
                    face: 2,
                    ch,
                    height: 12,
                    columns,
                }
            })
            .collect();
        let cat = GlyphCatalog::from_cells(cells, vec![]);
        // Three nominal 12-pixel advances fit exactly between the 8px end
        // caps. The same-width negative family contains one legitimately
        // recognized shorter member, so no member of that family may expand.
        let (w, h) = (52, 32);
        for (name, word, bg) in [
            ("a_tight.png", labels[0], [41, 52, 63]),
            ("b_other_full.png", labels[2], [64, 35, 49]),
            ("c_tight.png", labels[1], [41, 52, 63]),
            ("d_other_short.png", labels[3], [64, 35, 49]),
        ] {
            let mut pixels = vec![0; w * h];
            paint(&cat, 2, 12, &mut pixels, w, 8, 10, word);
            indexed(
                &pictures.join(name),
                w,
                h,
                &pixels,
                vec![bg[0], bg[1], bg[2], 248, 242, 228],
            );
        }
        let catalog = ResourceCatalog::discover(&game, &Value::Null).unwrap();
        let frames = FrameIndex::parse(
            &serde_json::to_vec(&json!({
                "a_tight":[{"Item1":0,"Item2":0,"Item3":0}],
                "b_other_full":[{"Item1":0,"Item2":0,"Item3":0}],
                "c_tight":[{"Item1":0,"Item2":0,"Item3":0}],
                "d_other_short":[{"Item1":0,"Item2":0,"Item3":0}],
            }))
            .unwrap(),
        )
        .unwrap();
        let program = ProgramRoles::from_game(&game, "932");
        let banks = RuntimeBanks::default();
        let tables = SystemTables::default();
        let temp = d.path().join("cache");
        fs::create_dir_all(&temp).unwrap();
        let mut spool = AssetSpool::new(&temp).unwrap();
        let mut picture_types = json!({});
        let mut before = vec![];
        let mut family_ids = BTreeMap::new();
        for resource in &catalog.files {
            let source = SourceRaster::read(&resource.path).unwrap();
            let plan = roles::plan_asset(resource, &source, &frames, &program, &banks);
            let result =
                pipeline::scan_source(resource, &source, &plan, &cat, &tables, &banks).unwrap();
            assert_eq!(
                result.rows.len(),
                1,
                "{} {:?}",
                resource.name,
                result.candidates
            );
            let row = &result.rows[0];
            let field: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
            let view = source.view(field.frame.rect, false).unwrap();
            let (family, tight, _) = render::banner_probe(&view, &field).unwrap_or_else(|| {
                panic!("banner fixture must be naturally eligible: {:?}", field)
            });
            let expected = !resource.name.contains("short");
            assert_eq!(tight, expected);
            family_ids.insert(resource.name.clone(), family);
            spool.insert(&resource.name, &result.rows).unwrap();
            picture_types[&resource.name] = "complex".into();
            before.push(resource.name.clone());
        }
        assert_eq!(family_ids["a_tight.png"], family_ids["c_tight.png"]);
        assert_eq!(
            family_ids["b_other_full.png"],
            family_ids["d_other_short.png"]
        );
        assert_ne!(family_ids["a_tight.png"], family_ids["b_other_full.png"]);
        pipeline::certify_banners(&mut spool, &mut picture_types, &catalog, |r| {
            SourceRaster::read(&r.path)
        })
        .unwrap();
        let mut after = vec![];
        spool
            .for_each(|_, row| {
                let name = row["file"].as_str().unwrap();
                let eligible = name == "a_tight.png" || name == "c_tight.png";
                assert_eq!(row["kind"] == "banner", eligible);
                assert_eq!(row["evidence"]["banner"].is_object(), eligible);
                assert_eq!(
                    picture_types[name],
                    if eligible { "banner" } else { "complex" }
                );
                after.push(name.to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(before, after);
    }
}
