//! Indexed RM2k image IO and EasyRPG Kai bitmap rendering.
use crate::picture_migration::{
    render::{self, FieldRecord, TargetGlyph, TargetGlyphs},
    source::SourceRaster,
    types::{PeerWitness, PixelEdit, PixelMask, Rect, RoleEvidence, RoleKind, SystemTables},
};
use crate::{engine, project::*, storage::*};
use anyhow::{bail, ensure, Context, Result};
use blake2::{
    digest::{consts::U32, Digest},
    Blake2b,
};
use image::RgbaImage;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Stdio},
};
pub fn fingerprint(data: &[u8]) -> String {
    format!("{:x}", Blake2b::<U32>::digest(data))
}
pub fn graphic(p: &Paths, name: &str) -> Result<PathBuf> {
    if name.contains('/') || name.contains('\\') {
        child(&p.game, name)
    } else {
        child(&p.game.join("Picture"), name)
    }
}
pub fn path(p: &Project, name: &str, game: bool) -> Result<PathBuf> {
    let source = child(&p.paths.pictures.join("original"), name)?;
    if !game && source.is_file() {
        return Ok(source);
    }
    graphic(&p.paths, p.album.names[name].as_str().unwrap_or(name))
}
pub struct Raster {
    pub image: RgbaImage,
    migration_source: Option<SourceRaster>,
    migration_edits: std::collections::BTreeMap<(usize, usize), PixelEdit>,
    migration_output: Option<Vec<u8>>,
}
impl Raster {
    pub fn read(file: &Path) -> Result<Self> {
        let raw = fs::read(file)?;
        let source = SourceRaster::from_bytes(raw.clone()).ok();
        let image = if let Some(src) = &source {
            RgbaImage::from_raw(
                src.width as u32,
                src.height as u32,
                src.rgba.iter().flatten().copied().collect(),
            )
            .context("源像素尺寸不符")?
        } else {
            image::load_from_memory(&raw)?.into_rgba8()
        };
        Ok(Self {
            image,
            migration_source: source,
            migration_edits: Default::default(),
            migration_output: None,
        })
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        if let Some(b) = &self.migration_output {
            return Ok(b.clone());
        }
        Ok(self
            .migration_source
            .as_ref()
            .context("不支持无损写回的源格式")?
            .original_bytes()
            .to_vec())
    }
    pub fn draw(
        &mut self,
        region: &Value,
        text: &str,
        place: &Value,
        glyphs: &mut Glyphs,
        clear: bool,
        fit: bool,
    ) -> Result<()> {
        self.draw_guarded(region, text, place, glyphs, clear, fit, &[])
    }
    pub(crate) fn draw_guarded(
        &mut self,
        region: &Value,
        text: &str,
        place: &Value,
        glyphs: &mut Glyphs,
        clear: bool,
        fit: bool,
        protected: &[[i32; 4]],
    ) -> Result<()> {
        ensure!(
            region["recognition_schema"] == crate::picture_migration::pipeline::SCHEMA,
            "旧图片布局已弃用，请从原图重新导出识别"
        );
        let source = self
            .migration_source
            .as_ref()
            .context("此格式尚不能无损写回")?;
        let record: FieldRecord =
            serde_json::from_value(region["evidence"].clone()).context("缺少新字段原始像素证明")?;
        let actual = source.identity(s(&region["file"]));
        ensure!(
            actual == record.source
                && region["text"] == record.text
                && region["source"] == record.source.fingerprint,
            "源文件身份或正式文字已改变"
        );
        let frame_rect = record
            .transform
            .original_rect(record.rect)
            .context("原文字框无效")?;
        ensure!(
            frame_rect.xyxy()
                == [
                    num(&region["x"]) as usize,
                    num(&region["y"]) as usize,
                    (num(&region["x"]) + num(&region["width"])) as usize,
                    (num(&region["y"]) + num(&region["height"])) as usize
                ],
            "原文字框与证据不一致"
        );
        let inventory = object(&glyphs.pictures.join("inventory.json"))?;
        let entry = &inventory[&record.source.relative_path];
        let frame: Value = serde_json::to_value(record.frame)?;
        ensure!(
            entry["schema"] == crate::picture_migration::pipeline::SCHEMA
                && entry["source"] == record.source.fingerprint
                && list(&entry["frames"]).contains(&frame),
            "图片分帧或扫描记录已改变"
        );
        ensure!(
            region["frame"].as_u64() == record.frame.number.map(|v| v as u64),
            "原始帧编号不符"
        );
        if let Some(grid) = record.frame.grid {
            ensure!(
                region["grid"] == serde_json::json!([grid.columns, grid.rows]),
                "原始帧布局不符"
            );
        }
        let view = source.view(record.frame.rect, record.transform.scale == 2)?;
        ensure!(view.transform == record.transform, "原始分帧/缩放证据失效");
        if record.lines.iter().any(|l| l.initial_imprint.is_some()) {
            let catalog = glyphs.recognition_catalog()?;
            crate::picture_migration::pipeline::validate_initial_imprints(
                &view, &record, &catalog,
            )?;
        }

        let placement = if place.is_object() && place.get("bounds").is_some() {
            let after = rect(region, place);
            if after == frame_rect.xyxy().map(|v| v as i32) {
                None
            } else {
                let [l, t, r, b] = after;
                ensure!(l >= 0 && t >= 0 && l < r && t < b, "无效手动区域");
                let tr = record.transform;
                let raw = Rect::new(l as usize, t as usize, r as usize, b as usize);
                ensure!(record.frame.rect.contains_rect(raw), "手动放置跨越原帧");
                let deltas = [
                    raw.left - tr.origin_x,
                    raw.top - tr.origin_y,
                    raw.right - tr.origin_x,
                    raw.bottom - tr.origin_y,
                ];
                ensure!(
                    deltas.iter().all(|&d| d % tr.scale == 0),
                    "手动框不符合原像素缩放"
                );
                Some(Rect::from(deltas.map(|d| d / tr.scale)))
            }
        } else {
            None
        };
        let align = match place["align"].as_str() {
            Some("left") => Some(render::Alignment::Left),
            Some("right") => Some(render::Alignment::Right),
            Some("center") => Some(render::Alignment::Center),
            _ => None,
        };
        let mut guards = vec![];
        for area in protected {
            let [l, t, r, b] = *area;
            if l < 0 || t < 0 || r <= l || b <= t {
                continue;
            }
            let a = Rect::new(l as usize, t as usize, r as usize, b as usize);
            if let Some(a) = a.intersect(record.frame.rect) {
                let sc = record.transform.scale;
                guards.push(RoleEvidence {
                    kind: RoleKind::UserProtected,
                    rect: Some(Rect::new(
                        (a.left - record.transform.origin_x) / sc,
                        (a.top - record.transform.origin_y) / sc,
                        (a.right - record.transform.origin_x).div_ceil(sc),
                        (a.bottom - record.transform.origin_y).div_ceil(sc),
                    )),
                    mask: None,
                    detail: "用户保护区".into(),
                });
            }
        }
        // Keep the original per-resource engine roles even when a saved field
        // was edited. The typed frame evidence, not a mutable checkbox, controls.
        let mut current_roles: Vec<RoleEvidence> = list(&entry["roles"])
            .iter()
            .map(|v| serde_json::from_value(v.clone()))
            .collect::<Result<Vec<_>, _>>()?;
        #[cfg(windows)]
        for role in glyphs.check_live_frame(&record, source)? {
            if !current_roles.contains(&role) {
                current_roles.push(role)
            }
        }
        if record.lines.iter().any(|l| l.grid.is_some()) {
            let catalog = glyphs.recognition_catalog()?;
            let local_roles = current_roles
                .iter()
                .filter_map(|role| {
                    crate::picture_migration::pipeline::near_role(role, record.frame, &view)
                })
                .collect::<Vec<_>>();
            for line in &record.lines {
                if let Some(w) = &line.grid {
                    crate::picture_migration::grid::verify_with_catalog_roles(
                        &view,
                        w,
                        &line.ink,
                        &catalog,
                        &local_roles,
                    )?;
                }
            }
        }
        for role in current_roles {
            if matches!(
                role.kind,
                RoleKind::TranslationCandidate | RoleKind::Unreferenced
            ) {
                continue;
            }
            if let Some(a) = role
                .rect
                .unwrap_or(record.frame.rect)
                .intersect(record.frame.rect)
            {
                let sc = record.transform.scale;
                let local = Rect::new(
                    (a.left - record.transform.origin_x) / sc,
                    (a.top - record.transform.origin_y) / sc,
                    (a.right - record.transform.origin_x).div_ceil(sc),
                    (a.bottom - record.transform.origin_y).div_ceil(sc),
                );
                let mask = if let Some(mask) = role.mask {
                    let mut bits = vec![0; local.area().context("保护区过大")?];
                    for y in local.top..local.bottom {
                        for x in local.left..local.right {
                            let raw = record
                                .transform
                                .original_rect(Rect::new(x, y, x + 1, y + 1))
                                .context("保护区坐标")?;
                            bits[(y - local.top) * local.width() + x - local.left] = u8::from(
                                (raw.top..raw.bottom)
                                    .any(|yy| (raw.left..raw.right).any(|xx| mask.get(xx, yy))),
                            );
                        }
                    }
                    Some(PixelMask::new(local, bits)?)
                } else {
                    None
                };
                guards.push(RoleEvidence {
                    kind: role.kind,
                    rect: Some(local),
                    mask,
                    detail: role.detail,
                });
            }
        }
        let tables = glyphs.system_tables()?;
        let recognition = if record.lines.iter().any(|l| !l.paper.shared.is_empty()) {
            Some(glyphs.recognition_catalog()?)
        } else {
            None
        };
        let originals = glyphs.pictures.join("original");
        let peer = |w: &PeerWitness| -> Result<crate::picture_migration::paper::VerifiedPeer> {
            let original = child(&originals, &w.source.relative_path)?;
            let source = SourceRaster::read(&original)?;
            ensure!(
                source.identity(&w.source.relative_path) == w.source,
                "共享原图见证身份已改变"
            );
            let img = source.view(w.frame.rect, w.transform.scale == 2)?;
            ensure!(img.transform == w.transform, "共享原图坐标已改变");
            crate::picture_migration::paper::VerifiedPeer::from_natural(
                img,
                w,
                recognition.as_deref().context("共享原图字模库缺失")?,
            )
        };
        if fit && !clear && record.banner.is_some() && placement.is_none() {
            ensure!(
                self.migration_edits.is_empty() && self.migration_output.is_none(),
                "改变宽度的横幅必须是独立图像字段"
            );
            let bytes =
                render::paint_banner(source, &view, &record, text, glyphs, &tables, &guards)?;
            let checked = SourceRaster::from_bytes(bytes.clone())?;
            self.image = RgbaImage::from_raw(
                checked.width as u32,
                checked.height as u32,
                checked.rgba.iter().flatten().copied().collect(),
            )
            .context("横幅重读尺寸不符")?;
            self.migration_output = Some(bytes);
            return Ok(());
        }
        let edits = render::paint_with_options(
            &view,
            &record,
            text,
            glyphs,
            &tables,
            &guards,
            clear,
            Some(&peer),
            render::PaintOptions {
                fit,
                bounds: placement,
                alignment: align,
            },
        )?;
        ensure!(
            self.migration_output.is_none() || !self.migration_edits.is_empty(),
            "已经改变整图宽度，不能拼接其它字段"
        );
        let mut combined = self.migration_edits.clone();
        for e in edits {
            ensure!(
                !combined.contains_key(&(e.x, e.y)),
                "另一字段已占用该原像素"
            );
            combined.insert((e.x, e.y), e);
        }
        // Encode and decode every tentative patch before applying it to the
        // shared preview. An error cannot leave any partial mutation.
        let bytes = source.encode_patch(&combined.values().copied().collect::<Vec<_>>())?;
        let checked = SourceRaster::from_bytes(bytes.clone())?;
        self.image = RgbaImage::from_raw(
            checked.width as u32,
            checked.height as u32,
            checked.rgba.iter().flatten().copied().collect(),
        )
        .context("写回重读尺寸不符")?;
        self.migration_edits = combined;
        self.migration_output = Some(bytes);
        Ok(())
    }
}

pub(crate) fn guard_boxes(p: &Project, name: &str, id: &str) -> Result<Vec<[i32; 4]>> {
    let mut boxes = list(&p.album.decisions[name]["protected"])
        .iter()
        .map(|v| serde_json::from_value(v.clone()))
        .collect::<Result<Vec<[i32; 4]>, _>>()?;
    for candidate in list(&p.album.records[name]["candidates"]) {
        if matches!(
            candidate["status"].as_str(),
            Some("Pending" | "Protected" | "Unreadable")
        ) {
            if let Ok(area) = serde_json::from_value::<[i32; 4]>(candidate["bounds"].clone()) {
                if candidate["resolved_by"].as_str() == Some(id) {
                    let row = &p.album.layout["assets"][id];
                    let b = crate::photos::bounds(row);
                    if candidate["source"] == row["source"]
                        && b[0] <= area[0]
                        && b[1] <= area[1]
                        && b[2] >= area[2]
                        && b[3] >= area[3]
                    {
                        continue;
                    }
                }
                if area[2] > area[0] && area[3] > area[1] {
                    boxes.push(area)
                }
            }
        }
    }
    for other in p.album.grouped.get(name).into_iter().flatten() {
        if other != id {
            boxes.push(crate::photos::bounds(&p.album.layout["assets"][other]));
        }
    }
    Ok(boxes)
}
pub fn strip_colors(v: &str) -> String {
    static COLORS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\\C\[(?:[0-9]{1,5}|#[a-f0-9]{6})\]").unwrap()
    });
    COLORS.replace_all(v, "").replace("\\\\", "\\")
}
pub fn num(v: &Value) -> i32 {
    v.as_i64().unwrap_or_default() as i32
}
pub fn rect(r: &Value, setting: &Value) -> [i32; 4] {
    let b = setting
        .get("bounds")
        .or_else(|| r["center_layout"].get("bounds"))
        .or_else(|| r.get("text_space"))
        .unwrap_or(&r["placement"]["bounds"]);
    [0, 1, 2, 3].map(|i| num(&b[i]))
}
#[derive(PartialEq, Clone)]
struct Glyph {
    advance: i32,
    pixels: Vec<(i32, i32)>,
}
pub struct Glyphs {
    player: PathBuf,
    game: PathBuf,
    modules: PathBuf,
    pictures: PathBuf,
    #[cfg(windows)]
    project_paths: Paths,
    #[cfg(windows)]
    role_context: Option<LiveRoleContext>,
    tables: Option<SystemTables>,
    recognition_catalog: Option<std::sync::Arc<crate::picture_migration::glyph::GlyphCatalog>>,
    encoding: String,
    lang: String,
    stream: Option<(Child, BufReader<ChildStdout>)>,
    items: HashMap<(i64, char), Glyph>,
}
impl Drop for Glyphs {
    fn drop(&mut self) {
        if let Some((mut child, _)) = self.stream.take() {
            drop(child.stdin.take());
            let _ = child.wait();
        }
    }
}
impl Glyphs {
    pub fn new(p: &Paths, modules: &Path, encoding: &str, lang: &str) -> Self {
        Self {
            player: modules.join("EasyRPG/Player.exe"),
            game: p.game.clone(),
            modules: modules.into(),
            pictures: p.pictures.clone(),
            #[cfg(windows)]
            project_paths: p.clone(),
            #[cfg(windows)]
            role_context: None,
            tables: None,
            recognition_catalog: None,
            encoding: encoding.into(),
            lang: lang.into(),
            items: HashMap::new(),
            stream: None,
        }
    }
    fn prepare(&mut self, size: i64, text: &str) -> Result<()> {
        let mut chars: BTreeSet<_> = text
            .chars()
            .filter(|c| *c != '\n' && !self.items.contains_key(&(size, *c)))
            .collect();
        if chars.is_empty() {
            return Ok(());
        }
        chars.insert('\u{10ffff}');
        if self.stream.is_none() {
            let mut process = engine::command(&self.player)
                .args(["--measure-widths", &self.encoding, "--project-path"])
                .arg(&self.game)
                .args(["--glyph-masks", "stream", "--font-language", &self.lang])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut reader = BufReader::new(process.stdout.take().unwrap());
            let mut header = String::new();
            reader.read_line(&mut header)?;
            if !header.starts_with("KAI-GLYPH-STREAM-1 ") {
                let _ = process.kill();
                let _ = process.wait();
                bail!("EasyRPG Kai 字形接口不可用")
            }
            self.stream = Some((process, reader));
        }
        let (process, reader) = self.stream.as_mut().unwrap();
        let input = process.stdin.as_mut().unwrap();
        let request = chars
            .iter()
            .map(|c| (*c as u32).to_string())
            .collect::<Vec<_>>()
            .join(" ");
        writeln!(input, "{size} {request}")?;
        input.flush()?;
        let mut response = HashMap::new();
        loop {
            let mut line = String::new();
            ensure!(reader.read_line(&mut line)? > 0, "EasyRPG 字形读取中断");
            if line.trim().is_empty() {
                break;
            }
            if line.starts_with("KAI-GLYPHS-") {
                continue;
            }
            let fields: Vec<_> = line.trim_end_matches(['\n', '\r']).split(' ').collect();
            ensure!(fields.len() == 7, "无效的字形数据");
            let code = char::from_u32(fields[0].parse()?).context("无效字符")?;
            let advance = fields[1].parse()?;
            let dx: i32 = fields[2].parse()?;
            let dy: i32 = fields[3].parse()?;
            let w: i32 = fields[4].parse()?;
            let pixels = fields[6]
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'1' && w > 0)
                .map(|(i, _)| (dx + i as i32 % w, dy + i as i32 / w))
                .collect();
            response.insert(code, Glyph { advance, pixels });
        }
        let missing = response.remove(&'\u{10ffff}');
        for (c, g) in response {
            if Some(&g) != missing.as_ref() {
                self.items.insert((size, c), g);
            }
        }
        Ok(())
    }
}

impl Glyphs {
    fn recognition_catalog(
        &mut self,
    ) -> Result<std::sync::Arc<crate::picture_migration::glyph::GlyphCatalog>> {
        if self.recognition_catalog.is_none() {
            self.recognition_catalog = Some(std::sync::Arc::new(
                crate::picture_migration::glyph::GlyphCatalog::build(&self.modules)?,
            ))
        }
        Ok(self.recognition_catalog.as_ref().unwrap().clone())
    }
    fn system_tables(&mut self) -> Result<SystemTables> {
        if self.tables.is_none() {
            self.tables = Some(SystemTables::load(
                &self.game,
                &self.modules,
                &self.encoding,
            )?)
        }
        Ok(self.tables.as_ref().unwrap().clone())
    }
}
impl TargetGlyphs for Glyphs {
    fn measure(&mut self, size: u8, c: char) -> Result<TargetGlyph> {
        self.prepare(i64::from(size), &c.to_string())?;
        let g = self
            .items
            .get(&(i64::from(size), c))
            .context("目标 EasyRPG 字体缺字")?;
        Ok(TargetGlyph {
            advance: g.advance,
            dots: g.pixels.clone(),
        })
    }
}

// Versioned picture proof is tied not only to the immutable image but also
// to current runtime uses. Re-derive the actual RPGRewriter frame references
// once per real native paint session. The Linux-only component harnesses do
// not claim this Windows actor check.
#[cfg(windows)]
struct LiveRoleContext {
    catalog: crate::picture_migration::roles::ResourceCatalog,
    frames: crate::picture_migration::roles::FrameIndex,
    programs: crate::picture_migration::roles::ProgramRoles,
    banks: crate::picture_migration::roles::RuntimeBanks,
    identity: Vec<(PathBuf, u64, std::time::SystemTime)>,
}
#[cfg(windows)]
fn current_lcf_identity(game: &Path) -> Result<Vec<(PathBuf, u64, std::time::SystemTime)>> {
    let mut paths = vec![];
    for ent in fs::read_dir(game)? {
        let ent = ent?;
        let path = ent.path();
        if path.is_file()
            && path.extension().is_some_and(|e| {
                ["lmu", "lmt", "ldb"]
                    .iter()
                    .any(|s| e.eq_ignore_ascii_case(s))
            })
        {
            let meta = ent.metadata()?;
            paths.push((path, meta.len(), meta.modified()?));
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(paths)
}
#[cfg(windows)]
impl Glyphs {
    fn check_live_frame(
        &mut self,
        record: &FieldRecord,
        source: &SourceRaster,
    ) -> Result<Vec<RoleEvidence>> {
        use crate::picture_migration::{joining, locator, roles};
        let state = current_lcf_identity(&self.game)?;
        if self
            .role_context
            .as_ref()
            .is_none_or(|x| x.identity != state)
        {
            let settings = object(&self.project_paths.settings())?;
            let code = match s(&settings["game_paths"][&self.project_paths.key]["source_encoding"])
            {
                "" | "auto" => engine::detect_encoding(&self.project_paths, &self.modules)?,
                x => x.to_owned(),
            };
            let stage = tempfile::tempdir()?;
            let frame_file = stage.path().join("frames.json");
            engine::picture_frames(
                &self.project_paths,
                &self.modules,
                &code,
                stage.path(),
                &frame_file,
            )?;
            let frames = roles::FrameIndex::parse(&fs::read(frame_file)?)?;
            let names = object(&self.pictures.join("filenames.json"))?;
            let rendered = object(&self.pictures.join("rendered.json"))?;
            let catalog = roles::ResourceCatalog::discover(&self.game, &names)?;
            let programs = roles::ProgramRoles::from_game(&self.game, &code);
            let banks = roles::RuntimeBanks::prove(&catalog, &programs, |r| {
                SourceRaster::from_bytes(roles::ResourceCatalog::source_bytes(
                    r,
                    &self.pictures.join("original"),
                    &rendered,
                )?)
            });
            self.role_context = Some(LiveRoleContext {
                catalog,
                frames,
                programs,
                banks,
                identity: state,
            });
        }
        let glyphs = self.recognition_catalog()?;
        let context = self.role_context.as_ref().context("缺少当前画面角色索引")?;
        let resource = context
            .catalog
            .files
            .iter()
            .find(|r| r.name == record.source.relative_path)
            .context("当前事件资源身份不同")?;
        let plan = roles::plan_asset(
            resource,
            source,
            &context.frames,
            &context.programs,
            &context.banks,
        );
        ensure!(
            plan.frames.contains(&record.frame),
            "当前游戏事件分帧/程序角色已经改变，请重新扫描原图"
        );
        let mut roles = plan.roles;
        let view = source.view(record.frame.rect, record.transform.scale == 2)?;
        if view.transform.scale == 1 && context.banks.shapes.len() >= 48 {
            let hits = locator::locate(&view, &glyphs)?;
            let lines = joining::join(&view, &hits, &glyphs)?;
            let groups = lines
                .iter()
                .filter(|l| {
                    l.confirmed_text()
                        .is_some_and(|s| s.split_whitespace().all(|w| w.chars().count() == 1))
                })
                .filter_map(|l| {
                    let region = view.transform.original_rect(l.rect()?)?;
                    let cells = l
                        .letters
                        .iter()
                        .filter(|g| g.ch().is_some_and(|c| !c.is_whitespace()))
                        .filter_map(|g| {
                            view.transform
                                .original_rect(g.hit.rect().intersect(view.bounds())?)
                        })
                        .collect();
                    Some((region, cells))
                })
                .collect::<Vec<_>>();
            roles.extend(context.banks.protect_keyboard(source, &groups));
        }
        if context.catalog.counter_unit(
            resource,
            source,
            &strip_colors(&record.text),
            &context.frames,
        ) {
            roles.push(RoleEvidence {
                kind: RoleKind::RuntimeNumberBank,
                rect: Some(source.bounds()),
                mask: None,
                detail: "当前运行时计数单位".into(),
            });
        }
        Ok(roles)
    }
}
