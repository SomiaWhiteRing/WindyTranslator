//! Indexed RM2k image IO and EasyRPG Kai bitmap rendering.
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
    collections::{BTreeMap, BTreeSet, HashMap},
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
}
impl Raster {
    pub fn read(file: &Path) -> Result<Self> {
        let raw = fs::read(file)?;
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
        let [x, y, w, h] = ["x", "y", "width", "height"].map(|k| num(&region[k]));
        let scale = num(&region["scale"]).max(1);
        ensure!(
            x >= 0
                && y >= 0
                && w > 0
                && h > 0
                && (x + w) * scale <= self.image.width() as i32
                && (y + h) * scale <= self.image.height() as i32,
            "图片区域无效"
        );
        let paper = unpack(
            region
                .get("source_background")
                .unwrap_or(&region["background"]),
        )?;
        let pitch = region["row_pitch"].as_i64().unwrap_or(16) as usize;
        let mut dots = vec![];
        for j in 0..h {
            let k = j as usize;
            let row = if region.get("source_background").is_some() {
                k
            } else {
                ensure!(pitch > 0, "行高无效");
                k / pitch * 16 + k % pitch
            };
            for i in 0..w {
                let index = if paper.len() < w as usize * h as usize {
                    row
                } else {
                    row * w as usize + i as usize
                };
                let color = *paper.get(index).context("底纹数据不完整")?;
                dots.push((x + i, y + j, color));
            }
        }
        let mut expansion = None;
        if !clear {
            let size = region["font_size"].as_i64().unwrap_or(12);
            let clean = strip_colors(text);
            glyphs.prepare(size, &clean)?;
            let ink = unpack(&region["ink_palette"])?;
            let fg = *ink.first().context("缺少字形颜色")?;
            let [left, top, mut right, bottom] = rect(region, place);
            if fit && region["kind"] == "banner" {
                ensure!(clean.lines().count() <= 1, "横幅只支持单行文字");
                let measured = clean
                    .chars()
                    .map(|c| glyphs.items.get(&(size, c)).map(|g| g.advance).unwrap_or(0))
                    .sum::<i32>();
                if measured > right - left {
                    let amount = (measured - (right - left)) * scale;
                    let target = self.image.width() as i32 + amount;
                    ensure!(
                        target <= 320 && amount > 0,
                        "横幅宽度{target}像素，超过游戏窗口的320像素"
                    );
                    ensure!(
                        self.indices.len()
                            == self.image.width() as usize * self.image.height() as usize,
                        "横幅不是索引图"
                    );
                    expansion = Some(((x + w / 2) * scale, amount, dots.len()));
                    right += amount / scale;
                }
            }
            let mut glyph_pixels = vec![];
            for (n, line) in clean.split('\n').enumerate() {
                let glyphs: Vec<_> = line
                    .chars()
                    .map(|c| {
                        glyphs
                            .items
                            .get(&(size, c))
                            .context(format!("缺少字形「{c}」"))
                    })
                    .collect::<Result<_>>()?;
                let width: i32 = glyphs.iter().map(|g| g.advance).sum();
                let mut pen = match place["align"]
                    .as_str()
                    .or_else(|| region["center_layout"]["align"].as_str())
                    .unwrap_or(s(&region["placement"]["align"]))
                {
                    "center" => left + (right - left - width) / 2,
                    "right" => right - width,
                    _ => left,
                };
                let py = if place.get("bounds").is_some() {
                    top + ((bottom - top - size as i32) / 2).clamp(0, 2)
                } else {
                    y
                } + n as i32 * pitch as i32;
                for glyph in glyphs {
                    for &(dx, dy) in &glyph.pixels {
                        let (xx, yy) = (pen + dx, py + dy);
                        ensure!(
                            xx >= left && xx < right && yy >= top && yy < bottom,
                            "第{}行：字形超出排版范围",
                            n + 1
                        );
                        glyph_pixels.push((xx, yy, fg));
                    }
                    pen += glyph.advance;
                }
            }
            if let Some(color) = region["shadow"].as_u64() {
                for &(x, y, _) in &glyph_pixels {
                    if x + 1 < right && y + 1 < bottom {
                        dots.push((x + 1, y + 1, color as u8));
                    }
                }
            }
            dots.extend(glyph_pixels);
        }
        if let Some((mid, amount, paper_count)) = expansion {
            // Remove the original letters before extending the centre of the strip.
            for (x, y, i) in dots.drain(..paper_count) {
                for j in 0..scale {
                    for k in 0..scale {
                        self.paint(x * scale + k, y * scale + j, i)?;
                    }
                }
            }
            let old = self.image.width() as usize;
            let mid = mid as usize;
            let extra = amount as usize;
            let mut next = Vec::with_capacity((old + extra) * self.image.height() as usize);
            for row in self.indices.chunks_exact(old) {
                next.extend_from_slice(&row[..mid]);
                next.extend(std::iter::repeat_n(row[mid], extra));
                next.extend_from_slice(&row[mid..]);
            }
            self.indices = next;
            self.image = RgbaImage::from_fn((old + extra) as u32, self.image.height(), |x, y| {
                let [r, g, b] =
                    self.palette[self.indices[y as usize * (old + extra) + x as usize] as usize];
                image::Rgba([r, g, b, 255])
            });
        }
        for (x, y, i) in dots {
            for j in 0..scale {
                for k in 0..scale {
                    self.paint(x * scale + k, y * scale + j, i)?;
                }
            }
        }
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
    encoding: String,
    lang: String,
    stream: Option<(Child, BufReader<ChildStdout>)>,
    items: HashMap<(i64, char), Glyph>,
    legacy_items: crate::legacy_picture::target_glyph::GlyphTable,
    legacy_asked: BTreeSet<crate::legacy_picture::target_glyph::GlyphKey>,
    legacy_context: BTreeMap<PathBuf, Option<String>>,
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
            encoding: encoding.into(),
            lang: lang.into(),
            items: HashMap::new(),
            legacy_items: Default::default(),
            legacy_asked: BTreeSet::new(),
            legacy_context: BTreeMap::new(),
            stream: None,
        }
    }
    pub(crate) fn modules(&self) -> Result<&Path> {
        self.player
            .parent()
            .and_then(Path::parent)
            .context("Missing target Kai modules")
    }
    pub(crate) fn legacy_provider_context(&self) -> Result<BTreeMap<PathBuf, Option<String>>> {
        let mut result = BTreeMap::new();
        ensure!(
            self.player
                .canonicalize()?
                .starts_with(self.modules()?.canonicalize()?),
            "Target Kai provider outside actual modules"
        );
        for path in [
            self.player.clone(),
            self.game.join("RPG_RT.ldb"),
            self.game.join("RPG_RT.ini"),
            self.game.join("language/default/meta.ini"),
        ] {
            let hash = if path.try_exists()? {
                if path != self.player {
                    ensure!(
                        path.canonicalize()?.starts_with(self.game.canonicalize()?),
                        "Actual target font configuration outside project"
                    );
                }
                Some(fingerprint(&fs::read(&path)?))
            } else {
                None
            };
            result.insert(path, hash);
        }
        Ok(result)
    }
    pub(crate) fn invalidate_legacy(&mut self) {
        self.legacy_items.clear();
        self.legacy_asked.clear();
        self.legacy_context.clear();
    }
    pub(crate) fn legacy_table<'a>(
        &mut self,
        regions: impl IntoIterator<Item = (&'a Value, &'a str)>,
    ) -> Result<&crate::legacy_picture::target_glyph::GlyphTable> {
        let keys = crate::legacy_picture::render_helpers::render_characters(regions)?;
        if keys.is_empty() {
            return Ok(&self.legacy_items);
        }
        let before = self.legacy_provider_context()?;
        if before != self.legacy_context {
            self.invalidate_legacy();
            self.legacy_context = before.clone();
        }
        let missing = keys
            .difference(&self.legacy_asked)
            .copied()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            let got = crate::legacy_picture::target_glyph::query_picture_glyphs(
                &self.player,
                &self.game,
                &self.encoding,
                Some(&self.lang),
                missing.iter().copied(),
            )?;
            ensure!(
                self.legacy_provider_context()? == before,
                "Actual target Kai provider changed during glyph measurement"
            );
            self.legacy_items.extend(got);
            self.legacy_asked.extend(missing);
        }
        Ok(&self.legacy_items)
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
