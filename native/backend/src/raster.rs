//! Indexed RM2k image IO and EasyRPG Kai bitmap rendering.
use crate::picture_migration::{
    render::{self, FieldRecord, TargetGlyph, TargetGlyphs},
    source::SourceRaster,
    types::{
        PeerWitness, PixelEdit, PixelMask, Rect, RoleEvidence, RoleKind, ScanImage, SystemTables,
    },
};
use crate::{engine, project::*, storage::*};
use anyhow::{bail, ensure, Context, Result};
use blake2::{
    digest::{consts::U32, Digest},
    Blake2b,
};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use image::RgbaImage;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{BufRead, BufReader, Cursor, Read, Write},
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
fn inflate(raw: &[u8]) -> Result<Vec<u8>> {
    let mut data = vec![];
    ZlibDecoder::new(raw)
        .take(128 * 1024 * 1024)
        .read_to_end(&mut data)?;
    Ok(data)
}
fn unpack(v: &Value) -> Result<Vec<u8>> {
    let hex = s(v);
    ensure!(hex.is_ascii() && hex.len() % 2 == 0, "无效的像素数据");
    let raw = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()?;
    inflate(&raw)
}
pub struct Raster {
    pub image: RgbaImage,
    palette: Vec<[u8; 3]>,
    original: Vec<u8>,
    pub(crate) indices: Vec<u8>,
    migration_source: Option<SourceRaster>,
    migration_edits: std::collections::BTreeMap<(usize, usize), PixelEdit>,
    migration_output: Option<Vec<u8>>,
}
impl Raster {
    pub fn read(file: &Path) -> Result<Self> {
        let raw = fs::read(file)?;
        if let Ok(source) = SourceRaster::from_bytes(raw.clone()) {
            let image = RgbaImage::from_raw(
                source.width as u32,
                source.height as u32,
                source.rgba.iter().flatten().copied().collect(),
            )
            .context("源像素尺寸不符")?;
            return Ok(Self {
                image,
                palette: source.palette.iter().map(|c| [c[0], c[1], c[2]]).collect(),
                indices: source.indices.clone().unwrap_or_default(),
                original: raw,
                migration_source: Some(source),
                migration_edits: Default::default(),
                migration_output: None,
            });
        }
        let (mut palette, mut indices) = (Vec::<[u8; 3]>::new(), Vec::new());
        let image = if raw.starts_with(b"XYZ1") && raw.len() >= 8 {
            let w = u16::from_le_bytes([raw[4], raw[5]]) as u32;
            let h = u16::from_le_bytes([raw[6], raw[7]]) as u32;
            let full = inflate(&raw[8..])?;
            ensure!(
                full.len() == 768 + w as usize * h as usize,
                "XYZ 数据不完整"
            );
            palette.extend(full[..768].chunks_exact(3).map(|p| [p[0], p[1], p[2]]));
            indices.extend_from_slice(&full[768..]);
            RgbaImage::from_fn(w, h, |x, y| {
                let [r, g, b] = palette[indices[(y * w + x) as usize] as usize];
                image::Rgba([r, g, b, 255])
            })
        } else {
            let mut im = image::load_from_memory(&raw)?.into_rgba8();
            if raw.starts_with(b"BM") && raw.len() > 54 && raw[28] == 8 {
                let start = u32::from_le_bytes(raw[10..14].try_into()?) as usize;
                let pal = 14 + u32::from_le_bytes(raw[14..18].try_into()?) as usize;
                if let Some(data) = raw.get(pal..start) {
                    palette.extend(data.chunks_exact(4).take(256).map(|p| [p[2], p[1], p[0]]));
                    let w = im.width() as usize;
                    let h = im.height() as usize;
                    let stride = w.next_multiple_of(4);
                    if raw[30] == 0 && raw.len() >= start + h * stride {
                        for y in 0..h {
                            let offset =
                                start + if raw[25] >= 128 { y } else { h - y - 1 } * stride;
                            indices.extend_from_slice(&raw[offset..offset + w]);
                        }
                    }
                }
            } else if raw.starts_with(b"\x89PNG") {
                let mut reader = png::Decoder::new(Cursor::new(&raw)).read_info()?;
                if let Some(p) = reader.info().palette.as_ref() {
                    palette.extend(p.chunks_exact(3).map(|p| [p[0], p[1], p[2]]));
                    if reader.info().bit_depth == png::BitDepth::Eight {
                        indices.resize(reader.output_buffer_size().context("PNG 过大")?, 0);
                        reader.next_frame(&mut indices)?;
                    }
                    for p in im.pixels_mut() {
                        p[3] = 255;
                    }
                }
            }
            im
        };
        Ok(Self {
            image,
            palette,
            original: raw,
            indices,
            migration_source: None,
            migration_edits: Default::default(),
            migration_output: None,
        })
    }
    fn paint(&mut self, x: i32, y: i32, ix: u8) -> Result<()> {
        let w = self.image.width();
        let pixel = self
            .image
            .get_pixel_mut_checked(x as u32, y as u32)
            .context("字形超出排版范围")?;
        let [r, g, b] = *self.palette.get(ix as usize).context("缺少调色板")?;
        *pixel = image::Rgba([r, g, b, 255]);
        if let Some(v) = self.indices.get_mut(y as usize * w as usize + x as usize) {
            *v = ix;
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        if let Some(b) = &self.migration_output {
            return Ok(b.clone());
        }
        if let Some(src) = &self.migration_source {
            return Ok(src.original_bytes().to_vec());
        }
        ensure!(
            self.indices.len() == self.image.width() as usize * self.image.height() as usize,
            "原图不是受支持的索引图"
        );
        let mut data = vec![];
        if self.original.starts_with(b"XYZ1") {
            data.extend_from_slice(&self.original[..8]);
            data[4..6].copy_from_slice(&u16::try_from(self.image.width())?.to_le_bytes());
            let mut encoder = ZlibEncoder::new(&mut data, Compression::default());
            encoder.write_all(self.palette.as_flattened())?;
            encoder.write_all(&self.indices)?;
            encoder.finish()?;
        } else if self.original.starts_with(b"BM") {
            data = self.original.clone();
            let start = u32::from_le_bytes(data[10..14].try_into()?) as usize;
            let w = self.image.width() as usize;
            let h = self.image.height() as usize;
            if data[18..22] != self.image.width().to_le_bytes() {
                let size = h * w.next_multiple_of(4);
                data.resize(start + size, 0);
                data[2..6].copy_from_slice(&u32::try_from(start + size)?.to_le_bytes());
                data[18..22].copy_from_slice(&self.image.width().to_le_bytes());
                data[34..38].copy_from_slice(&u32::try_from(size)?.to_le_bytes());
            }
            for (y, row) in self.indices.chunks_exact(w).enumerate() {
                let pos =
                    start + if data[25] >= 128 { y } else { h - y - 1 } * w.next_multiple_of(4);
                data[pos..pos + w].copy_from_slice(row);
            }
        } else {
            let mut encoder = png::Encoder::new(&mut data, self.image.width(), self.image.height());
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(self.palette.as_flattened());
            encoder.write_header()?.write_image_data(&self.indices)?;
        }
        Ok(data)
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
        for role in list(&entry["roles"]) {
            let role: RoleEvidence = serde_json::from_value(role.clone())?;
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
        self.indices = checked.indices.clone().unwrap_or_default();
        self.migration_edits = combined;
        self.migration_output = Some(bytes);
        Ok(())
    }
}

pub fn strip_colors(v: &str) -> String {
    static COLORS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\\C\[(?:1?[0-9]|#[a-f0-9]{6})\]").unwrap()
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
