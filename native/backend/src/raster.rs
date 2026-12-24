//! Lossless RM2k image IO and EasyRPG Kai bitmap rendering.
use crate::{engine, project::*, storage::*};
use anyhow::{Context, Result, bail, ensure};
use blake2::{
    Blake2b,
    digest::{Digest, consts::U32},
};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use image::RgbaImage;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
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
#[derive(Clone, Copy)]
enum Format {
    Xyz,
    Bmp {
        bytes: usize,
    },
    Png {
        color: png::ColorType,
        depth: png::BitDepth,
    },
    Unsupported,
}

fn indexed_rows(raw: &[u8], width: usize, height: usize, depth: png::BitDepth) -> Vec<u8> {
    let bits = depth as usize;
    let stride = (width * bits).div_ceil(8);
    let mask = ((1u16 << bits) - 1) as u8;
    (0..height)
        .flat_map(|y| {
            (0..width).map(move |x| {
                let bit = x * bits;
                (raw[y * stride + bit / 8] >> (8 - bits - bit % 8)) & mask
            })
        })
        .collect()
}
fn pack_rows(indices: &[u8], width: usize, depth: png::BitDepth) -> Vec<u8> {
    let bits = depth as usize;
    let stride = (width * bits).div_ceil(8);
    let mut packed = vec![0; stride * (indices.len() / width)];
    for (y, row) in indices.chunks_exact(width).enumerate() {
        for (x, &index) in row.iter().enumerate() {
            let bit = x * bits;
            packed[y * stride + bit / 8] |= index << (8 - bits - bit % 8);
        }
    }
    packed
}

pub struct Raster {
    pub image: RgbaImage,
    palette: Vec<[u8; 4]>,
    original: Vec<u8>,
    format: Format,
    pub(crate) indices: Vec<u8>,
}
impl Raster {
    pub fn read(file: &Path) -> Result<Self> {
        let raw = fs::read(file)?;
        let (mut palette, mut indices) = (Vec::<[u8; 4]>::new(), Vec::new());
        let mut format = Format::Unsupported;
        let image = if raw.starts_with(b"XYZ1") && raw.len() >= 8 {
            let w = u16::from_le_bytes([raw[4], raw[5]]) as u32;
            let h = u16::from_le_bytes([raw[6], raw[7]]) as u32;
            ensure!(w > 0 && h > 0, "XYZ 尺寸无效");
            let full = inflate(&raw[8..])?;
            ensure!(
                full.len() == 768 + w as usize * h as usize,
                "XYZ 数据不完整"
            );
            palette.extend(full[..768].chunks_exact(3).map(|p| [p[0], p[1], p[2], 255]));
            indices.extend_from_slice(&full[768..]);
            format = Format::Xyz;
            RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba(palette[indices[(y * w + x) as usize] as usize])
            })
        } else {
            let im = image::load_from_memory(&raw)?.into_rgba8();
            if raw.starts_with(b"BM") && raw.len() >= 54 {
                let offset = u32::from_le_bytes(raw[10..14].try_into()?) as usize;
                let dib = u32::from_le_bytes(raw[14..18].try_into()?) as usize;
                let depth = u16::from_le_bytes(raw[28..30].try_into()?);
                let compression = u32::from_le_bytes(raw[30..34].try_into()?);
                // Only direct, uncompressed 8-bit or 24-bit BMP rows are writable.
                if dib >= 40 && compression == 0 && matches!(depth, 8 | 24) {
                    let bytes = usize::from(depth / 8);
                    let w = im.width() as usize;
                    let h = im.height() as usize;
                    let stride = (w * bytes).next_multiple_of(4);
                    let end = offset.checked_add(h.checked_mul(stride).context("BMP 过大")?);
                    if offset >= 14 + dib && end.is_some_and(|e| e <= raw.len()) {
                        if depth == 8 {
                            let used = u32::from_le_bytes(raw[46..50].try_into()?) as usize;
                            let pal = 14 + dib;
                            let count = if used == 0 {
                                ((offset - pal) / 4).min(256)
                            } else {
                                used
                            };
                            if count <= 256 && offset >= pal + count * 4 {
                                palette.extend(
                                    raw[pal..pal + count * 4]
                                        .chunks_exact(4)
                                        .map(|p| [p[2], p[1], p[0], 255]),
                                );
                                for y in 0..h {
                                    let row = if raw[25] >= 128 { y } else { h - y - 1 };
                                    let start = offset + row * stride;
                                    indices.extend_from_slice(&raw[start..start + w]);
                                }
                                if indices.iter().all(|&ix| (ix as usize) < palette.len()) {
                                    format = Format::Bmp { bytes };
                                } else {
                                    palette.clear();
                                    indices.clear();
                                }
                            }
                        } else {
                            format = Format::Bmp { bytes };
                        }
                    }
                }
            } else if raw.starts_with(b"\x89PNG") {
                use png::{BitDepth::*, ColorType::*};
                let mut reader = png::Decoder::new(Cursor::new(&raw)).read_info()?;
                let color = reader.info().color_type;
                let depth = reader.info().bit_depth;
                if reader.info().animation_control.is_none()
                    && reader.info().frame_control.is_none()
                {
                    match (color, depth) {
                        (Indexed, One | Two | Four | Eight) => {
                            let p = reader.info().palette.as_ref().context("PNG 缺少调色板")?;
                            let trns = reader.info().trns.as_deref().unwrap_or(&[]);
                            palette.extend(p.chunks_exact(3).enumerate().map(|(i, p)| {
                                [p[0], p[1], p[2], trns.get(i).copied().unwrap_or(255)]
                            }));
                            let mut buf =
                                vec![0; reader.output_buffer_size().context("PNG 过大")?];
                            let output = reader.next_frame(&mut buf)?;
                            indices = indexed_rows(
                                &buf[..output.buffer_size()],
                                im.width() as usize,
                                im.height() as usize,
                                depth,
                            );
                            ensure!(
                                indices.iter().all(|&i| (i as usize) < palette.len()),
                                "PNG 调色板索引无效"
                            );
                            format = Format::Png { color, depth };
                        }
                        (Rgb | Rgba, Eight) => {
                            format = Format::Png { color, depth };
                        }
                        _ => {}
                    }
                }
            }
            im
        };
        // Independently verify that the byte plane reconstructs the decoded
        // pixels, including alpha. Unknown or unsupported encodings remain
        // visible in preview but cannot enter the writeback pipeline.
        let direct = matches!(
            format,
            Format::Bmp { bytes: 3 }
                | Format::Png {
                    color: png::ColorType::Rgb | png::ColorType::Rgba,
                    depth: png::BitDepth::Eight
                }
        );
        if !(direct && indices.is_empty())
            && (indices.len() != image.as_raw().len() / 4
                || !indices
                    .iter()
                    .zip(image.pixels())
                    .all(|(&ix, p)| palette.get(ix as usize) == Some(&p.0)))
        {
            palette.clear();
            indices.clear();
            format = Format::Unsupported;
        }
        Ok(Self {
            image,
            palette,
            original: raw,
            format,
            indices,
        })
    }
    /// A source type that the previous indexed-only scanner could already read.
    /// New source types must pass the new local evidence checks.
    pub(crate) fn original_indexed(&self) -> bool {
        matches!(
            self.format,
            Format::Xyz
                | Format::Bmp { bytes: 1 }
                | Format::Png {
                    color: png::ColorType::Indexed,
                    depth: png::BitDepth::Eight
                }
        )
    }
    pub(crate) fn opaque_index(&self, index: u8) -> bool {
        self.palette
            .get(index as usize)
            .is_some_and(|p| p[3] == 255)
    }
    pub(crate) fn original_rgba_code(&self, v: u32) -> Option<[u8; 4]> {
        if self.direct_color() {
            Some(v.to_le_bytes())
        } else {
            self.palette.get(usize::try_from(v).ok()?).copied()
        }
    }
    pub(crate) fn direct_color(&self) -> bool {
        matches!(
            self.format,
            Format::Bmp { bytes: 3 }
                | Format::Png {
                    color: png::ColorType::Rgb | png::ColorType::Rgba,
                    depth: png::BitDepth::Eight
                }
        )
    }
    pub(crate) fn recognition_colors(&self) -> Vec<u32> {
        if self.direct_color() {
            self.image
                .pixels()
                .map(|p| u32::from_le_bytes(p.0))
                .collect()
        } else {
            self.indices.iter().map(|&ix| u32::from(ix)).collect()
        }
    }
    pub(crate) fn local_colors(&self, area: [i32; 4]) -> Result<(Vec<u8>, Vec<u32>)> {
        let [l, t, r, b] = area;
        ensure!(
            self.direct_color()
                && l >= 0
                && t >= 0
                && l < r
                && t < b
                && r <= self.image.width() as i32
                && b <= self.image.height() as i32,
            "真彩图片选区无效"
        );
        let mut colors = Vec::new();
        let mut pixels = Vec::new();
        let mut map = HashMap::new();
        for y in t..b {
            for x in l..r {
                let rgba = u32::from_le_bytes(self.image.get_pixel(x as u32, y as u32).0);
                let ix = if let Some(&ix) = map.get(&rgba) {
                    ix
                } else {
                    let ix = u8::try_from(colors.len()).context("真彩选区超过 256 个精确颜色")?;
                    colors.push(rgba);
                    map.insert(rgba, ix);
                    ix
                };
                pixels.push(ix);
            }
        }
        Ok((pixels, colors))
    }
    fn paint(&mut self, x: i32, y: i32, ix: u8) -> Result<()> {
        let w = self.image.width();
        let pixel = self
            .image
            .get_pixel_mut_checked(x as u32, y as u32)
            .context("字形超出排版范围")?;
        *pixel = image::Rgba(*self.palette.get(ix as usize).context("缺少调色板")?);
        if let Some(v) = self.indices.get_mut(y as usize * w as usize + x as usize) {
            *v = ix;
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            !matches!(self.format, Format::Unsupported)
                && (self.direct_color()
                    || self.indices.len()
                        == self.image.width() as usize * self.image.height() as usize),
            "原图不是受支持的无损可写图像"
        );
        let mut data = vec![];
        match self.format {
            Format::Xyz => {
                data.extend_from_slice(&self.original[..8]);
                data[4..6].copy_from_slice(&u16::try_from(self.image.width())?.to_le_bytes());
                let mut encoder = ZlibEncoder::new(&mut data, Compression::default());
                for p in &self.palette {
                    encoder.write_all(&p[..3])?;
                }
                encoder.write_all(&self.indices)?;
                encoder.finish()?;
            }
            Format::Bmp { bytes } => {
                data = self.original.clone();
                let start = u32::from_le_bytes(data[10..14].try_into()?) as usize;
                let w = self.image.width() as usize;
                let h = self.image.height() as usize;
                let stride = (w * bytes).next_multiple_of(4);
                if data[18..22] != self.image.width().to_le_bytes() {
                    let old = u32::from_le_bytes(data[18..22].try_into()?) as usize;
                    ensure!(
                        bytes == 1
                            && data.len() == start + h * old.next_multiple_of(4)
                            && u32::from_le_bytes(data[14..18].try_into()?) == 40,
                        "原 BMP 尺寸不可安全扩展"
                    );
                    let size = h * stride;
                    data.resize(start + size, 0);
                    data[2..6].copy_from_slice(&u32::try_from(start + size)?.to_le_bytes());
                    data[18..22].copy_from_slice(&self.image.width().to_le_bytes());
                    data[34..38].copy_from_slice(&u32::try_from(size)?.to_le_bytes());
                }
                for y in 0..h {
                    let row_number = if data[25] >= 128 { y } else { h - y - 1 };
                    let pos = start + row_number * stride;
                    if bytes == 1 {
                        data[pos..pos + w].copy_from_slice(&self.indices[y * w..(y + 1) * w]);
                    } else {
                        for x in 0..w {
                            let [r, g, b, _] = self.image.get_pixel(x as u32, y as u32).0;
                            data[pos + 3 * x..pos + 3 * x + 3].copy_from_slice(&[b, g, r]);
                        }
                    }
                }
            }
            Format::Png { color, depth } => {
                let reader = png::Decoder::new(Cursor::new(&self.original)).read_info()?;
                let mut info = reader.info().clone();
                info.width = self.image.width();
                info.height = self.image.height();
                // png::Encoder accepts ordinary row order (equivalent decoded
                // pixels even for an originally Adam7-interlaced PNG).
                info.interlaced = false;
                // Decoder uses 8-bit RGB transparent samples; Encoder expects
                // the original PNG wire representation (three big-endian u16).
                if color == png::ColorType::Rgb {
                    if let Some(t) = info.trns.take() {
                        info.trns = Some(t.iter().flat_map(|&v| [0, v]).collect::<Vec<_>>().into());
                    }
                }
                let raw = match color {
                    png::ColorType::Indexed => {
                        pack_rows(&self.indices, self.image.width() as usize, depth)
                    }
                    png::ColorType::Rgb => self
                        .image
                        .pixels()
                        .flat_map(|p| [p[0], p[1], p[2]])
                        .collect(),
                    png::ColorType::Rgba => self.image.as_raw().clone(),
                    _ => unreachable!(),
                };
                png::Encoder::with_info(&mut data, info)?
                    .write_header()?
                    .write_image_data(&raw)?;
            }
            Format::Unsupported => unreachable!(),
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
        ensure!(
            !matches!(self.format, Format::Unsupported)
                && (self.direct_color()
                    || self.indices.len()
                        == self.image.width() as usize * self.image.height() as usize),
            "原图不是受支持的无损可写图像"
        );
        let [x, y, w, h] = ["x", "y", "width", "height"].map(|k| num(&region[k]));
        let scale = num(&region["scale"]).max(1);
        ensure!(
            x >= 0
                && y >= 0
                && w > 0
                && h > 0
                && (i64::from(x) + i64::from(w)) * i64::from(scale)
                    <= i64::from(self.image.width())
                && (i64::from(y) + i64::from(h)) * i64::from(scale)
                    <= i64::from(self.image.height()),
            "图片区域无效"
        );
        // Local truecolour metadata is derived from the original source box,
        // not a palette of the whole image. Recheck the exact original colours
        // before any draw; do not trust stale ordinals or edited metadata.
        let local = if self.direct_color() {
            let declared: Vec<u32> = serde_json::from_value(
                region
                    .get("local_colors")
                    .context("真彩图缺少局部颜色记录")?
                    .clone(),
            )?;
            let (_, exact) =
                self.local_colors([x * scale, y * scale, (x + w) * scale, (y + h) * scale])?;
            if region["exact_local"] == true && region.get("source_period").is_some() {
                ensure!(
                    declared.starts_with(&exact) && declared.len() <= 256,
                    "真彩周期原始颜色前缀改变"
                );
                let mut seen: HashSet<u32> = exact.iter().copied().collect();
                for &c in &declared[exact.len()..] {
                    ensure!(
                        c.to_le_bytes()[3] == 255 && seen.insert(c),
                        "周期追加色须不透明且唯一"
                    );
                }
                let source = unpack(&region["source_background"])?;
                let mut next = exact.len();
                let mut added = HashSet::new();
                for v in source {
                    let v = v as usize;
                    ensure!(v < declared.len(), "原周期底色缺失");
                    if v >= exact.len() && added.insert(v) {
                        ensure!(v == next, "周期追加色须按原独立底纹顺序");
                        next += 1;
                    }
                }
                ensure!(next == declared.len(), "周期追加色没有原底纹证据");
                // The periodic proof below rechecks all added colours
                // against independent raw sides/columns, including hidden ink.
                Some(
                    declared
                        .into_iter()
                        .map(u32::to_le_bytes)
                        .collect::<Vec<_>>(),
                )
            } else {
                ensure!(declared == exact, "真彩局部颜色与原图不符");
                Some(exact.into_iter().map(u32::to_le_bytes).collect::<Vec<_>>())
            }
        } else {
            ensure!(
                region.get("local_colors").is_none(),
                "索引图不应含真彩局部颜色记录"
            );
            None
        };
        let palette_len = local.as_ref().map_or(self.palette.len(), |p| p.len());
        let paper = unpack(
            region
                .get("source_background")
                .unwrap_or(&region["background"]),
        )?;
        let exact_local = region["exact_local"] == true;
        let mut periodic = None;
        ensure!(
            exact_local || region.get("source_period").is_none(),
            "周期须有完整源证据"
        );
        if exact_local {
            ensure!(
                scale == 1 && w > 0 && h > 0 && h <= 16 && paper.len() == w as usize * h as usize,
                "局部底纹证据不完整"
            );
            let mask = unpack(&region["ink"])?;
            let ink = unpack(&region["ink_palette"])?;
            let shadow = region["shadow"].as_u64().map(u8::try_from).transpose()?;
            let is_ink = |i: usize| mask.get(i / 8).is_some_and(|v| v & (128 >> (i % 8)) != 0);
            ensure!(mask.len() * 8 >= w as usize * h as usize, "缺少原字掩模");
            let row_size = w as usize;
            if let Some(meta) = region.get("source_period") {
                use crate::recognition::periodic::{PeriodEvidence, PeriodProfile};
                ensure!(
                    region.get("source_window").is_none() && region["manual_solid"] != true,
                    "周期与单色校验不能混用"
                );
                let p = meta["period"].as_u64().context("缺少原周期")? as usize;
                ensure!((2..=4).contains(&p) && row_size >= p, "原周期不支持");
                let [left, right]: [usize; 2] = serde_json::from_value(meta["domain"].clone())?;
                let evidence = match meta["evidence"].as_str() {
                    Some("bilateral") => PeriodEvidence::Bilateral,
                    Some("top") => PeriodEvidence::WindowTop,
                    Some("bottom") => PeriodEvidence::WindowBottom,
                    _ => bail!("缺少周期证据类型"),
                };
                let code = |v: u8| -> Result<u32> {
                    if let Some(c) = local.as_ref() {
                        Ok(u32::from_le_bytes(
                            *c.get(v as usize).context("缺少原周期色")?,
                        ))
                    } else {
                        Ok(v as u32)
                    }
                };
                let mut cols = Vec::new();
                for row in paper.chunks_exact(row_size) {
                    let mut phases = [None; 4];
                    for (i, c) in row.iter().enumerate() {
                        let q = &mut phases[(x as usize + i) % p];
                        let c = code(*c)?;
                        ensure!(!q.is_some_and(|v| v != c), "原周期相位不一致");
                        *q = Some(c);
                    }
                    for v in &phases[..p] {
                        cols.push(v.context("缺少源绝对相位")?);
                    }
                }
                periodic = Some(PeriodProfile {
                    period: p,
                    left,
                    right,
                    cols,
                    evidence,
                });
            } else {
                ensure!(
                    paper
                        .chunks_exact(row_size)
                        .all(|r| r.iter().all(|v| *v == r[0])),
                    "局部底纹不符合独立的逐行单色模型"
                );
            }
            let actual = if self.direct_color() {
                self.local_colors([x, y, x + w, y + h])?.0
            } else {
                (0..h)
                    .flat_map(|j| {
                        self.indices[(y + j) as usize * self.image.width() as usize + x as usize
                            ..(y + j) as usize * self.image.width() as usize + (x + w) as usize]
                            .iter()
                            .copied()
                    })
                    .collect()
            };
            let source_color = |xx: i32, yy: i32, index: u8| -> bool {
                if xx < 0
                    || yy < 0
                    || xx as u32 >= self.image.width()
                    || yy as u32 >= self.image.height()
                {
                    return false;
                }
                let actual = self.image.get_pixel(xx as u32, yy as u32);
                actual[3] == 255
                    && if let Some(colors) = local.as_ref() {
                        colors.get(index as usize).is_some_and(|v| *v == actual.0)
                    } else {
                        self.indices[yy as usize * self.image.width() as usize + xx as usize]
                            == index
                    }
            };
            let font_size = region["font_size"].as_u64().context("缺少局部字高")? as usize;
            ensure!(font_size > 0 && font_size <= h as usize, "局部字高无效");
            if periodic.is_some() {
                // Periodic fields independently re-prove all phases below,
                // after checking original glyph and shadow pixels.
            } else if let Some(domain) = region.get("source_window") {
                let domain: [usize; 2] = serde_json::from_value(domain.clone())?;
                let code = |v: u8| -> Option<u32> {
                    if let Some(colors) = local.as_ref() {
                        colors.get(v as usize).map(|v| u32::from_le_bytes(*v))
                    } else {
                        Some(v as u32)
                    }
                };
                let p: Vec<u32> = paper
                    .chunks_exact(row_size)
                    .map(|r| code(r[0]).context("缺少局部底色"))
                    .collect::<Result<_>>()?;
                let pixel = |xx: usize, yy: usize| -> Option<u32> {
                    let actual = self.image.get_pixel_checked(xx as u32, yy as u32)?;
                    if actual[3] != 255 {
                        return None;
                    }
                    Some(if self.direct_color() {
                        u32::from_le_bytes(actual.0)
                    } else {
                        self.indices[yy * self.image.width() as usize + xx] as u32
                    })
                };
                ensure!(
                    crate::recognition::window_paper(
                        pixel,
                        self.image.width() as usize,
                        [x as usize, y as usize, (x + w) as usize, (y + h) as usize],
                        &p,
                        font_size
                    ) == Some(domain),
                    "窗口边界或独立纸面留出已改变"
                );
            } else if region["manual_solid"] == true {
                ensure!(
                    paper.iter().all(|v| *v == paper[0])
                        && (0..w).all(|i| source_color(x + i, y, paper[0]))
                        || paper.iter().all(|v| *v == paper[0])
                            && (0..w).all(|i| source_color(x + i, y + h - 1, paper[0])),
                    "手工真彩区域的纯色空边已改变"
                );
            } else {
                for j in 0..h {
                    let bg = paper[j as usize * row_size];
                    ensure!(
                        [x - 2, x - 1, x + w, x + w + 1]
                            .into_iter()
                            .all(|xx| source_color(xx, y + j, bg)),
                        "局部底纹独立侧带不一致"
                    );
                }
            }

            let declared_rows: Vec<u8> = serde_json::from_value(region["source_ink_rows"].clone())?;
            let mut observed_rows = vec![None; font_size];
            let mut used = 0;
            for j in 0..h as usize {
                for i in 0..w as usize {
                    let k = j * w as usize + i;
                    let expected = if is_ink(k) {
                        let v = *ink.get(used).context("缺少原字颜色")?;
                        let ob = observed_rows.get_mut(j).context("墨迹超出源字高")?;
                        ensure!(ob.is_none_or(|c| c == v), "原字墨迹不符合逐行单色");
                        *ob = Some(v);
                        used += 1;
                        v
                    } else if let Some(v) =
                        shadow.filter(|_| i > 0 && j > 0 && is_ink(k - w as usize - 1))
                    {
                        v
                    } else {
                        paper[k]
                    };
                    if periodic.is_some()
                        && (is_ink(k)
                            || shadow.is_some() && i > 0 && j > 0 && is_ink(k - row_size - 1))
                    {
                        let rgba = |v: u8| {
                            local
                                .as_ref()
                                .map_or_else(|| self.palette.get(v as usize), |c| c.get(v as usize))
                        };
                        ensure!(
                            rgba(expected)
                                .zip(rgba(paper[k]))
                                .is_some_and(|(a, b)| a != b),
                            "原周期字形或阴影与底纸同色"
                        );
                    }
                    ensure!(
                        actual[k] == expected
                            && self
                                .image
                                .get_pixel(x as u32 + i as u32, y as u32 + j as u32)[3]
                                == 255,
                        "原图局部字形、阴影或背景已不匹配"
                    );
                }
            }
            ensure!(used == ink.len(), "原字颜色记录不匹配");
            if let Some(q) = &periodic {
                let pixel = |xx: usize, yy: usize| -> Option<u32> {
                    let actual = self.image.get_pixel_checked(xx as u32, yy as u32)?;
                    if actual[3] != 255 {
                        return None;
                    }
                    Some(if self.direct_color() {
                        u32::from_le_bytes(actual.0)
                    } else {
                        self.indices[yy * self.image.width() as usize + xx] as u32
                    })
                };
                let covered = |xx: usize, yy: usize| {
                    let i = xx - x as usize;
                    let j = yy - y as usize;
                    let k = j * row_size + i;
                    is_ink(k) || shadow.is_some() && i > 0 && j > 0 && is_ink(k - row_size - 1)
                };
                ensure!(
                    crate::recognition::periodic::verify(
                        pixel,
                        self.image.width() as usize,
                        [x as usize, y as usize, (x + w) as usize, (y + h) as usize],
                        font_size,
                        q,
                        covered
                    ),
                    "原周期纸面、绝对相位或独立留出证据不一致"
                );
                let code = |v: u8| -> Result<u32> {
                    if let Some(colors) = local.as_ref() {
                        Ok(u32::from_le_bytes(
                            *colors.get(v as usize).context("缺少周期原墨")?,
                        ))
                    } else {
                        Ok(u32::from_le_bytes(
                            *self.palette.get(v as usize).context("缺少周期原色")?,
                        ))
                    }
                };
                let colors = ink.iter().copied().map(code).collect::<Result<Vec<_>>>()?;
                let shade = shadow.map(code).transpose()?;
                let mut visual_profile = q.clone();
                visual_profile.cols = q
                    .cols
                    .iter()
                    .map(|v| {
                        self.original_rgba_code(*v)
                            .map(u32::from_le_bytes)
                            .context("缺少周期原纸RGBA")
                    })
                    .collect::<Result<Vec<_>>>()?;
                ensure!(
                    crate::recognition::periodic::visible_boundary(
                        |xx, yy| self
                            .image
                            .get_pixel_checked(xx as u32, yy as u32)
                            .filter(|p| p[3] == 255)
                            .map(|p| u32::from_le_bytes(p.0)),
                        self.image.width() as usize,
                        [x as usize, y as usize, (x + w) as usize, (y + h) as usize],
                        &visual_profile,
                        &colors,
                        shade
                    ),
                    "周期外壁不属于独立原墨证据"
                );
            }

            if let Some(domain) = region.get("source_window") {
                let domain: [usize; 2] = serde_json::from_value(domain.clone())?;
                let code = |v: u8| -> Result<u32> {
                    if let Some(colors) = local.as_ref() {
                        Ok(u32::from_le_bytes(
                            *colors.get(v as usize).context("缺少局部墨色")?,
                        ))
                    } else {
                        Ok(v as u32)
                    }
                };
                let ink_colors = ink.iter().copied().map(code).collect::<Result<Vec<_>>>()?;
                let shade = shadow.map(code).transpose()?;
                let pixel = |xx: usize, yy: usize| -> Option<u32> {
                    let actual = self.image.get_pixel_checked(xx as u32, yy as u32)?;
                    if actual[3] != 255 {
                        return None;
                    }
                    Some(if self.direct_color() {
                        u32::from_le_bytes(actual.0)
                    } else {
                        self.indices[yy * self.image.width() as usize + xx] as u32
                    })
                };
                ensure!(
                    crate::recognition::window_boundary_not_ink(
                        pixel,
                        self.image.width() as usize,
                        [x as usize, y as usize, (x + w) as usize, (y + h) as usize],
                        domain,
                        &ink_colors,
                        shade
                    ),
                    "窗口外缘不是独立底色"
                );
            }

            if region["manual_solid"] != true || region.get("source_tracking").is_some() {
                let spacing = region["source_tracking"]
                    .as_u64()
                    .context("缺少有效的原字间距证据")?;
                ensure!(spacing <= 2, "未支持的字符间距");
                let advances: Vec<usize> = serde_json::from_value(region["advances"][0].clone())?;
                let mut cursor = 0;
                for (i, advance) in advances.iter().copied().enumerate() {
                    ensure!(
                        advance >= 3 && cursor + advance <= row_size,
                        "原字间距记录无效"
                    );
                    cursor += advance;
                    if i + 1 < advances.len() && spacing != 0 {
                        ensure!(
                            advance >= 3 + spacing as usize
                                && (cursor - spacing as usize..cursor)
                                    .all(|x| (0..font_size).all(|j| !is_ink(j * row_size + x))),
                            "原字间距不是空白像素"
                        );
                    }
                }
                ensure!(
                    cursor == row_size || region["shadow"].is_number() && cursor + 1 == row_size,
                    "原字串宽度不符"
                );
            }

            ensure!(
                used > 0
                    && declared_rows.len() == font_size
                    && observed_rows.iter().enumerate().all(|(j, c)| {
                        let expected = c.or_else(|| {
                            observed_rows
                                .iter()
                                .enumerate()
                                .filter_map(|(k, v)| v.map(|v| (j.abs_diff(k), v)))
                                .min_by_key(|p| p.0)
                                .map(|p| p.1)
                        });
                        expected == Some(declared_rows[j])
                    }),
                "译文字色缺少原墨迹证据"
            );
            ensure!(region["kind"] == "fixed", "独立验证区域不能自动伸展");
            if !clear {
                let [l, t, r, b] = rect(region, place);
                ensure!(
                    l >= x && t >= y && r <= x + w && b <= y + h && l < r && t < b,
                    "独立验证区域不能超出原框"
                );
            }
        }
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
            let row_colors: Vec<u8> = if exact_local {
                let v: Vec<u8> = serde_json::from_value(region["source_ink_rows"].clone())?;
                ensure!(v.len() == size as usize, "逐行字色记录不完整");
                v
            } else {
                vec![]
            };
            let tracking = if exact_local {
                let v = region["source_tracking"].as_i64().unwrap_or(0);
                ensure!((0..=2).contains(&v), "不支持未验证的字间距");
                v as i32
            } else {
                0
            };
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
                    ensure!(self.original_indexed(), "新支持的图像格式不自动扩展尺寸");
                    if let Format::Bmp { bytes: 1 } = self.format {
                        let header = u32::from_le_bytes(self.original[10..14].try_into()?) as usize;
                        let dib = u32::from_le_bytes(self.original[14..18].try_into()?);
                        ensure!(
                            dib == 40
                                && self.original.len()
                                    == header
                                        + self.image.height() as usize
                                            * (self.image.width() as usize).next_multiple_of(4),
                            "原 BMP 尺寸不可安全扩展"
                        );
                    }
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
                let width: i32 = glyphs.iter().map(|g| g.advance).sum::<i32>()
                    + tracking * glyphs.len().saturating_sub(1) as i32;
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
                        let color = if exact_local {
                            *row_colors.get(dy as usize).context("字形超出源字体行高")?
                        } else {
                            fg
                        };
                        glyph_pixels.push((xx, yy, color));
                    }
                    pen += glyph.advance + tracking;
                }
            }
            let contrast = |xx: i32, yy: i32, pen: u8| -> bool {
                let col = |v: u8| -> Option<[u8; 4]> {
                    if let Some(colors) = local.as_ref() {
                        colors.get(v as usize).copied()
                    } else {
                        self.palette.get(v as usize).copied()
                    }
                };
                if xx < x || yy < y || xx >= x + w || yy >= y + h {
                    return false;
                }
                let base = paper[(yy - y) as usize * w as usize + (xx - x) as usize];
                col(base).zip(col(pen)).is_some_and(|(a, b)| a != b)
            };
            if periodic.is_some() {
                ensure!(
                    glyph_pixels.iter().all(|(x, y, c)| contrast(*x, *y, *c)),
                    "译文字形会与真实周期底色重合"
                );
            }
            if let Some(color) = region["shadow"].as_u64() {
                let occupied = periodic.as_ref().map(|_| {
                    glyph_pixels
                        .iter()
                        .map(|&(x, y, _)| (x, y))
                        .collect::<HashSet<_>>()
                });
                for &(x, y, _) in &glyph_pixels {
                    if exact_local {
                        ensure!(x + 1 < right && y + 1 < bottom, "译文阴影超出独立验证范围");
                    }
                    if x + 1 < right && y + 1 < bottom {
                        let shade = u8::try_from(color)?;
                        if occupied
                            .as_ref()
                            .is_some_and(|p| !p.contains(&(x + 1, y + 1)))
                        {
                            ensure!(
                                contrast(x + 1, y + 1, shade),
                                "译文字形阴影会与真实周期底色重合"
                            );
                        }
                        dots.push((x + 1, y + 1, shade));
                    }
                }
            }
            dots.extend(glyph_pixels);
        }
        let target_width = self.image.width() as i32 + expansion.map(|(_, n, _)| n).unwrap_or(0);
        for (i, &(xx, yy, color)) in dots.iter().enumerate() {
            let old_paper = expansion.is_some_and(|(_, _, paper_count)| i < paper_count);
            let bound = if old_paper {
                self.image.width() as i32
            } else {
                target_width
            };
            ensure!(
                xx >= 0
                    && yy >= 0
                    && (xx as i64 + 1) * scale as i64 <= bound as i64
                    && (yy as i64 + 1) * scale as i64 <= self.image.height() as i64
                    && (color as usize) < palette_len,
                "图片实际写入位置或颜色无效"
            );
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
                image::Rgba(
                    self.palette[self.indices[y as usize * (old + extra) + x as usize] as usize],
                )
            });
        }
        for (x, y, i) in dots {
            for j in 0..scale {
                for k in 0..scale {
                    let (xx, yy) = ((x * scale + k) as u32, (y * scale + j) as u32);
                    if let Some(palette) = local.as_ref() {
                        self.image
                            .put_pixel(xx, yy, image::Rgba(palette[i as usize]));
                    } else {
                        self.paint(xx as i32, yy as i32, i)?;
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use png::{BitDepth, ColorType};
    use serde_json::json;

    fn png_bytes(
        w: u32,
        h: u32,
        color: ColorType,
        depth: BitDepth,
        palette: &[u8],
        trns: &[u8],
        pixels: &[u8],
    ) -> Vec<u8> {
        let mut buf = vec![];
        {
            let mut encoder = png::Encoder::new(&mut buf, w, h);
            encoder.set_color(color);
            encoder.set_depth(depth);
            if !palette.is_empty() {
                encoder.set_palette(palette);
            }
            if !trns.is_empty() {
                encoder.set_trns(trns);
            }
            encoder
                .write_header()
                .unwrap()
                .write_image_data(pixels)
                .unwrap();
        }
        buf
    }

    fn from_bytes(bytes: &[u8]) -> Raster {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("picture");
        fs::write(&file, bytes).unwrap();
        Raster::read(&file).unwrap()
    }

    fn png_info(bytes: &[u8]) -> png::Info<'static> {
        png::Decoder::new(Cursor::new(bytes))
            .read_info()
            .unwrap()
            .info()
            .clone()
    }

    fn clear_local(r: &mut Raster, bounds: [i32; 4], colors: &[u8]) -> Result<()> {
        let [l, t, rr, b] = bounds;
        let (_, local) = r.local_colors(bounds)?;
        let mut g = Glyphs {
            player: PathBuf::new(),
            game: PathBuf::new(),
            encoding: String::new(),
            lang: String::new(),
            items: HashMap::new(),
            stream: None,
        };
        r.draw(
            &json!({"x":l,"y":t,"width":rr-l,"height":b-t,"local_colors":local,
            "source_background":crate::recognition::packed(colors)?}),
            "",
            &Value::Null,
            &mut g,
            true,
            false,
        )
    }
    #[test]
    fn rgba_local_indices_distinguish_opacity_and_preserve_mode() {
        let src = png_bytes(
            3,
            2,
            ColorType::Rgba,
            BitDepth::Eight,
            &[],
            &[],
            &[
                1, 2, 3, 0, 1, 2, 3, 127, 1, 2, 3, 255, 91, 72, 3, 255, 1, 2, 3, 127, 1, 2, 3, 0,
            ],
        );
        let mut raster = from_bytes(&src);
        let (indices, palette) = raster.local_colors([0, 0, 3, 2]).unwrap();
        assert_eq!(indices, [0, 1, 2, 3, 1, 0]);
        assert_eq!(
            palette
                .iter()
                .map(|&c| c.to_le_bytes()[3])
                .collect::<Vec<_>>(),
            [0, 127, 255, 255]
        );
        assert!(raster.direct_color());
        assert!(!raster.original_indexed());
        let orig = raster.image.clone();
        clear_local(&mut raster, [0, 0, 3, 2], &[0, 1, 2, 3, 3, 0]).unwrap();
        let out = raster.encode().unwrap();
        assert_eq!(png_info(&out).color_type, ColorType::Rgba);
        assert_eq!(png_info(&out).bit_depth, BitDepth::Eight);
        let decoded = from_bytes(&out);
        assert_eq!(decoded.image.dimensions(), (3, 2));
        for (x, y, p) in decoded.image.enumerate_pixels() {
            if (x, y) == (1, 1) {
                assert_eq!(p.0, [91, 72, 3, 255]);
            } else {
                assert_eq!(p, orig.get_pixel(x, y));
            }
        }
        assert_eq!(
            from_bytes(&src).local_colors([0, 0, 3, 2]).unwrap(),
            (indices, palette)
        );
    }

    #[test]
    fn rgb_transparency_key_and_truecolor_format_survive() {
        let src = png_bytes(
            3,
            1,
            ColorType::Rgb,
            BitDepth::Eight,
            &[],
            &[0, 10, 0, 20, 0, 30],
            &[10, 20, 30, 1, 2, 3, 10, 20, 30],
        );
        let mut raster = from_bytes(&src);
        let (indices, palette) = raster.local_colors([0, 0, 3, 1]).unwrap();
        assert_eq!(indices, [0, 1, 0]);
        assert_eq!(palette[0].to_le_bytes(), [10, 20, 30, 0]);
        clear_local(&mut raster, [0, 0, 3, 1], &[0, 1, 1]).unwrap();
        let output = raster.encode().unwrap();
        let info = png_info(&output);
        assert_eq!(info.color_type, ColorType::Rgb);
        assert_eq!(info.trns.as_deref(), Some(&[10, 20, 30][..]));
        let after = from_bytes(&output);
        assert_eq!(after.image.get_pixel(0, 0).0, [10, 20, 30, 0]);
        assert_eq!(after.image.get_pixel(2, 0).0, [1, 2, 3, 255]);
    }

    #[test]
    fn local_exact_256_colours_supported_but_257_never_quantized() {
        for n in [256, 257] {
            let pixels: Vec<_> = (0..n)
                .flat_map(|i| [(i & 255) as u8, (i / 256) as u8, 78])
                .collect();
            let src = png_bytes(n, 1, ColorType::Rgb, BitDepth::Eight, &[], &[], &pixels);
            let raster = from_bytes(&src);
            assert!(raster.direct_color());
            assert!(raster.indices.is_empty());
            assert_eq!(raster.recognition_colors().len(), n as usize);
            if n == 256 {
                let (indices, palette) = raster.local_colors([0, 0, 256, 1]).unwrap();
                assert_eq!(indices.len(), 256);
                assert_eq!(indices[255], 255);
                assert_eq!(palette[255].to_le_bytes(), [255, 0, 78, 255]);
            } else {
                assert!(raster.local_colors([0, 0, 257, 1]).is_err());
                assert_eq!(raster.image.get_pixel(256, 0).0, [0, 1, 78, 255]);
            }
            assert_eq!(from_bytes(&raster.encode().unwrap()).image, raster.image);
        }
    }

    #[test]
    fn indexed_png_keeps_palette_trns_indices_and_original_bit_depth() {
        for depth in [
            BitDepth::One,
            BitDepth::Two,
            BitDepth::Four,
            BitDepth::Eight,
        ] {
            // Indices 0 and 1 intentionally have the same RGB; the alpha of
            // index 1 differs. No dedup, even if original indices look alike.
            let ix = [0, 1, 0, 1, 1, 0];
            let palette = [5, 7, 9, 5, 7, 9];
            let trns = [0, 127];
            let raw = pack_rows(&ix, 3, depth);
            let src = png_bytes(3, 2, ColorType::Indexed, depth, &palette, &trns, &raw);
            let mut raster = from_bytes(&src);
            assert_eq!(raster.indices, ix);
            assert_eq!(raster.original_indexed(), depth == BitDepth::Eight);
            assert_eq!(raster.palette, [[5, 7, 9, 0], [5, 7, 9, 127]]);
            assert!(!raster.opaque_index(0));
            assert!(!raster.opaque_index(1));
            raster.paint(2, 1, 1).unwrap();
            let encoded = raster.encode().unwrap();
            let info = png_info(&encoded);
            assert_eq!(info.color_type, ColorType::Indexed);
            assert_eq!(info.bit_depth, depth);
            assert_eq!(info.palette.as_deref(), Some(&palette[..]));
            assert_eq!(info.trns.as_deref(), Some(&trns[..]));
            let after = from_bytes(&encoded);
            assert_eq!(after.indices, [0, 1, 0, 1, 1, 1]);
            assert_eq!(after.image, raster.image);
        }
    }

    fn bmp24(top_down: bool) -> Vec<u8> {
        // Odd row width produces padding, whose bytes must stay untouched.
        let mut raw = vec![0u8; 54 + 16];
        raw[..2].copy_from_slice(b"BM");
        raw[2..6].copy_from_slice(&70u32.to_le_bytes());
        raw[10..14].copy_from_slice(&54u32.to_le_bytes());
        raw[14..18].copy_from_slice(&40u32.to_le_bytes());
        raw[18..22].copy_from_slice(&2u32.to_le_bytes());
        raw[22..26].copy_from_slice(&(if top_down { -2i32 } else { 2i32 }).to_le_bytes());
        raw[26..28].copy_from_slice(&1u16.to_le_bytes());
        raw[28..30].copy_from_slice(&24u16.to_le_bytes());
        raw[34..38].copy_from_slice(&16u32.to_le_bytes());
        let rows = [
            [3, 2, 1, 9, 8, 7, 0x12, 0x34],
            [9, 8, 7, 3, 2, 1, 0x56, 0x78],
        ];
        for i in 0..2 {
            let row = rows[if top_down { i } else { 1 - i }];
            raw[54 + 8 * i..62 + 8 * i].copy_from_slice(&row);
        }
        raw
    }

    #[test]
    fn bmp24_respects_orientation_and_padding() {
        for top_down in [true, false] {
            let src = bmp24(top_down);
            let mut r = from_bytes(&src);
            assert!(!r.original_indexed());
            assert_eq!(r.local_colors([0, 0, 2, 2]).unwrap().0, [0, 1, 1, 0]);
            clear_local(&mut r, [0, 0, 2, 2], &[1, 1, 1, 0]).unwrap();
            let out = r.encode().unwrap();
            let p = if top_down { 54 } else { 62 };
            assert_eq!(&out[p..p + 3], &[9, 8, 7]);
            assert_eq!(&out[..p], &src[..p]);
            assert_eq!(&out[p + 3..], &src[p + 3..]);
            assert_eq!(from_bytes(&out).image, r.image);
        }
    }

    #[test]
    fn sixteen_bit_not_silently_downsampled_for_writing() {
        let src = png_bytes(
            2,
            1,
            ColorType::Rgb,
            BitDepth::Sixteen,
            &[],
            &[],
            &[
                0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0x12, 0xa4, 0x56, 0x78, 0x9a, 0xbc,
            ],
        );
        let r = from_bytes(&src);
        assert!(r.indices.is_empty());
        assert!(r.encode().is_err());
        assert_eq!(r.image.dimensions(), (2, 1));
    }

    #[test]
    fn high_colour_image_writeback_requires_exact_local_palette() {
        let w = 40u32;
        let h = 32u32;
        let image = RgbaImage::from_fn(w, h, |x, y| {
            if (5..15).contains(&x) && (5..8).contains(&y) {
                image::Rgba(if x % 2 == 0 {
                    [0, 1, 7, 255]
                } else {
                    [30, 1, 7, 255]
                })
            } else {
                let code = x + y * w;
                image::Rgba([code as u8, (code >> 8) as u8, 91, (x % 4 * 60) as u8])
            }
        });
        let src = png_bytes(
            w,
            h,
            ColorType::Rgba,
            BitDepth::Eight,
            &[],
            &[],
            image.as_raw(),
        );
        let mut r = from_bytes(&src);
        assert!(r.direct_color());
        assert!(r.indices.is_empty());
        assert!(r.local_colors([0, 0, w as i32, h as i32]).is_err());
        let (ix, palette) = r.local_colors([5, 5, 15, 8]).unwrap();
        assert_eq!(
            palette,
            vec![
                u32::from_le_bytes([30, 1, 7, 255]),
                u32::from_le_bytes([0, 1, 7, 255])
            ]
        );
        assert_eq!(&ix[..4], &[0, 1, 0, 1]);
        let mut g = Glyphs {
            player: PathBuf::new(),
            game: PathBuf::new(),
            encoding: String::new(),
            lang: String::new(),
            items: HashMap::new(),
            stream: None,
        };
        let packed = crate::recognition::packed(&vec![1; 30]).unwrap();
        let mut region = json!({
            "x":5,"y":5,"width":10,"height":3,
            "source_background": packed
        });
        assert!(
            r.draw(&region, "", &Value::Null, &mut g, true, false)
                .is_err()
        );
        region["local_colors"] = json!([palette[1], palette[0]]);
        assert!(
            r.draw(&region, "", &Value::Null, &mut g, true, false)
                .is_err()
        );
        assert_eq!(r.image, image);
        region["local_colors"] = json!(palette);
        r.draw(&region, "", &Value::Null, &mut g, true, false)
            .unwrap();
        let encoded = r.encode().unwrap();
        assert_eq!(png_info(&encoded).color_type, ColorType::Rgba);
        let readback = from_bytes(&encoded);
        for (x, y, p) in readback.image.enumerate_pixels() {
            if (5..15).contains(&x) && (5..8).contains(&y) {
                assert_eq!(p.0, [0, 1, 7, 255]);
            } else {
                assert_eq!(p, image.get_pixel(x, y));
            }
        }
    }

    #[test]
    fn clear_validation_does_not_partially_modify_canvas() {
        let src = png_bytes(
            2,
            1,
            ColorType::Rgb,
            BitDepth::Eight,
            &[],
            &[],
            &[1, 2, 3, 4, 5, 6],
        );
        let mut r = from_bytes(&src);
        let before = r.image.clone();
        let mut glyphs = Glyphs {
            player: PathBuf::new(),
            game: PathBuf::new(),
            encoding: String::new(),
            lang: String::new(),
            items: HashMap::new(),
            stream: None,
        };
        let (_, local) = r.local_colors([0, 0, 2, 1]).unwrap();
        let packed = crate::recognition::packed(&[1, 42]).unwrap();
        assert!(r.draw(&json!({"x":0,"y":0,"width":2,"height":1,"local_colors":local,"source_background":packed}),
            "", &Value::Null, &mut glyphs, true, false).is_err());
        assert_eq!(r.image, before);
        assert_eq!(r.local_colors([0, 0, 2, 1]).unwrap().0, [0, 1]);
        let packed = crate::recognition::packed(&[1, 0]).unwrap();
        r.draw(&json!({"x":0,"y":0,"width":2,"height":1,"local_colors":local,"source_background":packed}),
            "", &Value::Null, &mut glyphs, true, false).unwrap();
        assert_eq!(r.image.get_pixel(0, 0).0, [4, 5, 6, 255]);
        assert_eq!(r.image.get_pixel(1, 0).0, [1, 2, 3, 255]);
        assert_eq!(from_bytes(&r.encode().unwrap()).image, r.image);
    }
}

#[cfg(test)]
#[path = "raster_local_test.rs"]
mod raster_local_test;

#[cfg(test)]
mod d_periodic_ink_collision_audit {
    use super::*;
    use serde_json::json;
    fn check_collision(duplicate: bool, original_collision: bool) {
        let (w, h, x, y, bw, bh) = (60usize, 24usize, 20usize, 6usize, 12usize, 12usize);
        let bg = |x: usize| {
            if x % 2 == 0 {
                if duplicate { 4u8 } else { 5u8 }
            } else {
                6u8
            }
        };
        let mut idx: Vec<u8> = (0..w * h).map(|i| bg(i % w)).collect();
        let mut paper = vec![];
        let mut mask = vec![0u8; 2 * bw];
        let mut ink = vec![];
        let mut source_points = vec![
            (1usize, 2usize),
            (1, 3),
            (3, 3),
            (3, 4),
            (5, 5),
            (7, 3),
            (9, 4),
            (9, 5),
            (11, 2),
            (11, 4),
        ];
        if original_collision {
            source_points.push((0, 3));
        }
        for j in 0..bh {
            for i in 0..bw {
                let k = j * bw + i;
                paper.push(bg(x + i));
                if source_points.contains(&(i, j)) {
                    mask[k / 8] |= 128 >> (k % 8);
                    ink.push(5);
                    idx[(y + j) * w + x + i] = 5;
                }
            }
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut encoder = png::Encoder::new(file.reopen().unwrap(), w as u32, h as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(
            (0..7u8)
                .flat_map(|v| {
                    let q = if duplicate && v == 4 { 5 } else { v };
                    [q * 23, q * 23, q * 23]
                })
                .collect::<Vec<_>>(),
        );
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&idx)
            .unwrap();
        let reg = json!({"x":x,"y":y,"width":bw,"height":bh,"scale":1,"font_size":12,"kind":"fixed","text":"通常",
           "advances":[[6,6]],"ink":crate::recognition::packed(&mask).unwrap(),
           "ink_palette":crate::recognition::packed(&ink).unwrap(),"source_background":crate::recognition::packed(&paper).unwrap(),
           "source_ink_rows":vec![5;12],"source_tracking":0,"shadow":null,"limits":[x,y,x+bw,y+bh],
           "placement":{"align":"left","bounds":[x,y,x+bw,y+bh]},"exact_local":true,
           "source_period":{"period":2,"domain":[0,w],"evidence":"bilateral"}});
        let mut bank = HashMap::new();
        bank.insert(
            (12, '新'),
            Glyph {
                advance: 6,
                pixels: vec![(0, 2), (1, 2), (2, 2), (3, 2)],
            },
        );
        let mut glyphs = Glyphs {
            player: PathBuf::new(),
            game: PathBuf::new(),
            encoding: "932".into(),
            lang: "zh".into(),
            stream: None,
            items: bank,
        };
        let mut img = Raster::read(file.path()).unwrap();
        let before = img.image.clone();
        let result = img.draw(
            &reg,
            "新",
            &Value::Null,
            &mut glyphs,
            original_collision,
            false,
        );
        assert!(
            result.is_err(),
            "rendered success despite 2/4 intended glyph strokes disappearing into even phase"
        );
        assert_eq!(img.image, before, "rejection must be atomic");
    }
    #[test]
    fn rejects_translated_strokes_when_index_equals_the_background_phase() {
        check_collision(false, false);
    }
    #[test]
    fn rejects_translated_strokes_when_distinct_opaque_indices_share_rgb() {
        check_collision(true, false);
    }
    #[test]
    fn rejects_original_invisible_stroke_even_when_opaque_indices_differ() {
        check_collision(true, true);
    }
}
#[cfg(test)]
mod d_periodic_shadow_collision_audit {
    use super::*;
    use serde_json::json;
    fn case(duplicate: bool, original: bool) {
        let (w, h, l, t, bw, bh) = (60usize, 24usize, 20usize, 6usize, 12usize, 12usize);
        let bg = |x: usize| {
            if x % 2 == 0 {
                if duplicate { 4u8 } else { 7u8 }
            } else {
                6u8
            }
        };
        let mut idx: Vec<u8> = (0..w * h).map(|i| bg(i % w)).collect();
        let points = [
            (0usize, 2usize),
            (0, 3),
            (2, 3),
            (2, 4),
            (4, 5),
            (6, 3),
            (8, 4),
            (8, 5),
            (10, 2),
            (10, 4),
        ];
        let points: Vec<_> = points
            .into_iter()
            .map(|(x, y)| (x + usize::from(original), y))
            .filter(|&(x, _)| x + 1 < bw)
            .collect();
        for &(i, j) in &points {
            idx[(t + j + 1) * w + l + i + 1] = 7;
        }
        for &(i, j) in &points {
            idx[(t + j) * w + l + i] = 5;
        }
        let mut mask = vec![0u8; 2 * bw];
        let mut ink = vec![];
        let mut paper = vec![];
        for j in 0..bh {
            for i in 0..bw {
                let k = j * bw + i;
                paper.push(bg(l + i));
                if points.contains(&(i, j)) {
                    mask[k / 8] |= 128 >> (k % 8);
                    ink.push(5);
                }
            }
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut e = png::Encoder::new(file.reopen().unwrap(), w as u32, h as u32);
        e.set_color(png::ColorType::Indexed);
        e.set_depth(png::BitDepth::Eight);
        e.set_palette(
            (0..8u8)
                .flat_map(|v| {
                    let q = if duplicate && v == 4 { 7 } else { v };
                    [q * 23, q * 23, q * 23]
                })
                .collect::<Vec<_>>(),
        );
        e.write_header().unwrap().write_image_data(&idx).unwrap();
        let reg = json!({"x":l,"y":t,"width":bw,"height":bh,"scale":1,"font_size":12,"kind":"fixed","text":"通常",
            "advances":[[6,6]],"ink":crate::recognition::packed(&mask).unwrap(),
            "ink_palette":crate::recognition::packed(&ink).unwrap(),"source_background":crate::recognition::packed(&paper).unwrap(),
            "source_ink_rows":vec![5;12],"source_tracking":0,"shadow":7,"limits":[l,t,l+bw,t+bh],
            "placement":{"align":"left","bounds":[l,t,l+bw,t+bh]},"exact_local":true,
            "source_period":{"period":2,"domain":[0,w],"evidence":"bilateral"}});
        let mut bank = HashMap::new();
        bank.insert(
            (12, '新'),
            Glyph {
                advance: 6,
                pixels: vec![(1, 2), (1, 3), (3, 2), (3, 3)],
            },
        );
        let mut glyphs = Glyphs {
            player: PathBuf::new(),
            game: PathBuf::new(),
            encoding: "932".into(),
            lang: "zh".into(),
            stream: None,
            items: bank,
        };
        let mut img = Raster::read(file.path()).unwrap();
        let before = img.image.clone();
        let result = img.draw(&reg, "新", &Value::Null, &mut glyphs, original, false);
        assert!(
            result.is_err(),
            "nonoverlapped shadow disappears into a same-RGBA phase"
        );
        assert_eq!(img.image, before);
    }
    #[test]
    fn translated_shadow_same_index() {
        case(false, false);
    }
    #[test]
    fn translated_shadow_duplicate_opaque_rgba() {
        case(true, false);
    }
    #[test]
    fn original_shadow_duplicate_opaque_rgba() {
        case(true, true);
    }
}
