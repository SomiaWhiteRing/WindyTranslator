//! Lossless image source and immutable absolute-coordinate patch planning.
//! The original raster is never quantized. Indexed pixels retain their
//! physical palette identities, including duplicate RGBA entries.
use super::native_source_types::MAX_SOURCE_PIXELS;
use super::native_source_types::{
    FrameTransform, PixelColor, PixelEdit, Rect, Rgba, ScanImage, SourceFormat, SourceIdentity,
};
use anyhow::{bail, ensure, Context, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read, Write},
    path::Path,
};

#[derive(Clone, Debug)]
enum Format {
    Xyz,
    Png {
        color: png::ColorType,
        depth: png::BitDepth,
        trns: Option<Vec<u8>>,
    },
    Bmp {
        bits: u16,
        start: usize,
        stride: usize,
        top_down: bool,
        palette_at: usize,
        palette_capacity: usize,
        dib: usize,
    },
}

#[derive(Clone, Debug)]
pub struct SourceRaster {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<Rgba>,
    pub indices: Option<Vec<u8>>,
    pub palette: Vec<Rgba>,
    original: Vec<u8>,
    format: Format,
    decoded_seal: [u8; 32],
}

/// A checked immutable borrow prevents changing the source between frame
/// views, while avoiding an O(full image) seal hash for every sprite cell.
pub struct VerifiedSource<'a> {
    source: &'a SourceRaster,
}
impl VerifiedSource<'_> {
    pub fn view(&self, area: Rect, allow_scale: bool) -> Result<ScanImage> {
        self.source.view_verified(area, allow_scale)
    }
}

fn checked_pixels(w: usize, h: usize) -> Result<usize> {
    ensure!(w > 0 && h > 0, "图像尺寸无效");
    let n = w.checked_mul(h).context("图像尺寸溢出")?;
    ensure!(n <= MAX_SOURCE_PIXELS, "图像超过无损处理像素上限");
    Ok(n)
}
fn slice(b: &[u8], p: usize, n: usize) -> Result<&[u8]> {
    b.get(p..p.checked_add(n).context("图像偏移溢出")?)
        .context("图像数据不完整")
}
fn le16(b: &[u8], i: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(slice(b, i, 2)?.try_into()?))
}
fn le32(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(slice(b, i, 4)?.try_into()?))
}
fn palette_pixels(indices: &[u8], palette: &[Rgba]) -> Result<Vec<Rgba>> {
    indices
        .iter()
        .map(|&v| {
            palette
                .get(v as usize)
                .copied()
                .context("原图索引超出原调色板")
        })
        .collect()
}
fn unpack_row(raw: &[u8], width: usize, bits: usize) -> Result<Vec<u8>> {
    ensure!(matches!(bits, 1 | 2 | 4 | 8), "不支持的索引位深");
    ensure!(
        raw.len()
            >= width
                .checked_mul(bits)
                .context("索引行尺寸溢出")?
                .div_ceil(8),
        "原索引行不完整"
    );
    let mask = (1u16 << bits) - 1;
    Ok((0..width)
        .map(|x| ((raw[x * bits / 8] >> (8 - bits - x * bits % 8)) as u16 & mask) as u8)
        .collect())
}
fn patch_sample(row: &mut [u8], x: usize, bits: usize, v: u8) -> Result<()> {
    ensure!(
        matches!(bits, 1 | 2 | 4 | 8) && (v as usize) < (1usize << bits),
        "目标索引超出位深"
    );
    let shift = 8 - bits - x * bits % 8;
    let cell = row.get_mut(x * bits / 8).context("像素超出原行")?;
    let mask = (((1u16 << bits) - 1) as u8) << shift;
    *cell = (*cell & !mask) | (v << shift);
    Ok(())
}
fn append_sample_rows(samples: &[u8], w: usize, bits: usize) -> Result<Vec<u8>> {
    let stride = w.checked_mul(bits).context("索引行尺寸溢出")?.div_ceil(8);
    let mut result = vec![
        0;
        stride
            .checked_mul(samples.len() / w)
            .context("索引图长度溢出")?
    ];
    for (row, src) in result.chunks_exact_mut(stride).zip(samples.chunks_exact(w)) {
        for (x, &v) in src.iter().enumerate() {
            patch_sample(row, x, bits, v)?;
        }
    }
    Ok(result)
}
/// Read original wire chunks rather than relying on decoder normalization
/// of PNG tRNS 16-bit keys. APNG is explicitly not a static game raster.
fn png_chunks(raw: &[u8]) -> Result<(Option<Vec<u8>>, Option<Vec<u8>>)> {
    let mut cursor = 8;
    let mut pal = None;
    let mut trns = None;
    let mut ended = false;
    while cursor < raw.len() {
        let n = u32::from_be_bytes(slice(raw, cursor, 4)?.try_into()?) as usize;
        let tag = slice(raw, cursor + 4, 4)?;
        let bytes = slice(raw, cursor + 8, n)?;
        cursor = cursor
            .checked_add(12)
            .and_then(|p| p.checked_add(n))
            .context("PNG块溢出")?;
        ensure!(cursor <= raw.len(), "PNG块不完整");
        match tag {
            b"PLTE" => {
                ensure!(pal.is_none(), "重复PNG调色板");
                pal = Some(bytes.to_vec());
            }
            b"tRNS" => {
                ensure!(trns.is_none(), "重复PNG透明记录");
                trns = Some(bytes.to_vec());
            }
            b"acTL" | b"fcTL" | b"fdAT" => bail!("动画PNG不是独立静态位图"),
            b"IEND" => {
                ended = true;
                break;
            }
            _ => {}
        }
    }
    ensure!(ended, "PNG缺少图像结尾");
    Ok((pal, trns))
}
fn seal(
    width: usize,
    height: usize,
    rgba: &[Rgba],
    indices: Option<&[u8]>,
    palette: &[Rgba],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(width.to_le_bytes());
    hash.update(height.to_le_bytes());
    hash.update(rgba.as_flattened());
    if let Some(ix) = indices {
        hash.update([1]);
        hash.update(ix);
    } else {
        hash.update([0]);
    }
    hash.update(palette.as_flattened());
    hash.finalize().into()
}
impl SourceRaster {
    pub fn read(path: &Path) -> Result<Self> {
        Self::from_bytes(fs::read(path)?)
    }
    pub fn from_bytes(data: impl Into<Vec<u8>>) -> Result<Self> {
        let original = data.into();
        if original.starts_with(b"XYZ1") {
            let width = le16(&original, 4)? as usize;
            let height = le16(&original, 6)? as usize;
            let n = checked_pixels(width, height)?;
            let mut inflated = vec![];
            ZlibDecoder::new(slice(&original, 8, original.len().saturating_sub(8))?)
                .take((768 + n + 1) as u64)
                .read_to_end(&mut inflated)?;
            ensure!(inflated.len() == 768 + n, "XYZ解压尺寸不匹配");
            let palette: Vec<_> = inflated[..768]
                .chunks_exact(3)
                .map(|v| [v[0], v[1], v[2], 255])
                .collect();
            let indices = inflated[768..].to_vec();
            let rgba = palette_pixels(&indices, &palette)?;
            return Ok(Self {
                decoded_seal: seal(width, height, &rgba, Some(&indices), &palette),
                width,
                height,
                rgba,
                indices: Some(indices),
                palette,
                original,
                format: Format::Xyz,
            });
        }
        if original.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Self::png(original);
        }
        if original.starts_with(b"BM") {
            return Self::bmp(original);
        }
        bail!("不是受支持的PNG/BMP/XYZ静态图片");
    }
    fn png(original: Vec<u8>) -> Result<Self> {
        let (wire_palette, trns) = png_chunks(&original)?;
        let mut reader = png::Decoder::new(Cursor::new(&original)).read_info()?;
        let i = reader.info();
        let width = i.width as usize;
        let height = i.height as usize;
        let n = checked_pixels(width, height)?;
        let (color, depth) = (i.color_type, i.bit_depth);
        ensure!(
            depth != png::BitDepth::Sixteen,
            "16位PNG不能按8位像素无损处理"
        );
        let output = reader.output_buffer_size().context("PNG过大")?;
        let mut raw = vec![0; output];
        let frame = reader.next_frame(&mut raw)?;
        raw.truncate(frame.buffer_size());
        let (indices, palette, rgba) = match color {
            png::ColorType::Indexed => {
                let p = wire_palette.context("索引PNG缺少原调色板")?;
                ensure!(
                    p.len() % 3 == 0
                        && !p.is_empty()
                        && p.len() / 3 <= (1usize << (depth as usize)),
                    "PNG调色板长度无效"
                );
                let alpha = trns.as_deref().unwrap_or(&[]);
                ensure!(alpha.len() <= p.len() / 3, "PNG透明记录过长");
                let palette: Vec<_> = p
                    .chunks_exact(3)
                    .enumerate()
                    .map(|(j, v)| [v[0], v[1], v[2], *alpha.get(j).unwrap_or(&255)])
                    .collect();
                let stride = (width * (depth as usize)).div_ceil(8);
                ensure!(raw.len() == stride * height, "PNG解码行尺寸不符");
                let mut indices = Vec::with_capacity(n);
                for row in raw.chunks_exact(stride) {
                    indices.extend(unpack_row(row, width, depth as usize)?);
                }
                let rgba = palette_pixels(&indices, &palette)?;
                (Some(indices), palette, rgba)
            }
            _ => {
                // The independent decoder interprets exact PNG alpha and
                // grayscale samples; <16-bit original code values remain
                // representable and encode_patch verifies that explicitly.
                let im = image::load_from_memory_with_format(&original, image::ImageFormat::Png)?
                    .into_rgba8();
                ensure!(
                    im.width() as usize == width && im.height() as usize == height,
                    "PNG解码尺寸不一致"
                );
                (None, vec![], im.pixels().map(|p| p.0).collect())
            }
        };
        drop(reader);
        Ok(Self {
            decoded_seal: seal(width, height, &rgba, indices.as_deref(), &palette),
            width,
            height,
            indices,
            palette,
            rgba,
            original,
            format: Format::Png { color, depth, trns },
        })
    }
    fn bmp(original: Vec<u8>) -> Result<Self> {
        let dib = le32(&original, 14)? as usize;
        ensure!(dib >= 40, "旧BMP头无法无损写入");
        let palette_at = 14usize.checked_add(dib).context("BMP头尺寸溢出")?;
        let start = le32(&original, 10)? as usize;
        ensure!(
            palette_at <= start && start <= original.len(),
            "BMP像素偏移无效"
        );
        let w = le32(&original, 18)? as i32;
        let h = le32(&original, 22)? as i32;
        ensure!(
            w > 0 && h != 0 && le16(&original, 26)? == 1,
            "BMP尺寸/平面数无效"
        );
        let width = w as usize;
        let height = h.unsigned_abs() as usize;
        let n = checked_pixels(width, height)?;
        let bits = le16(&original, 28)?;
        ensure!(
            matches!(bits, 1 | 4 | 8 | 24 | 32) && le32(&original, 30)? == 0,
            "压缩/位域BMP不具备已证明的无损写入方式"
        );
        let stride = width
            .checked_mul(bits as usize)
            .context("BMP行尺寸溢出")?
            .div_ceil(32)
            * 4;
        ensure!(
            original.len()
                >= start
                    .checked_add(stride.checked_mul(height).context("BMP尺寸溢出")?)
                    .context("BMP偏移溢出")?,
            "BMP像素不完整"
        );
        let top_down = h < 0;
        let mut indices = None;
        let mut palette = vec![];
        let mut rgba = Vec::with_capacity(n);
        let palette_capacity = if bits <= 8 {
            ((start - palette_at) / 4).min(1usize << bits)
        } else {
            0
        };
        if bits <= 8 {
            let declared = le32(&original, 46)? as usize;
            let count = if declared == 0 {
                1usize << bits
            } else {
                declared
            };
            ensure!(count > 0 && count <= palette_capacity, "BMP原调色板不完整");
            palette = original[palette_at..palette_at + count * 4]
                .chunks_exact(4)
                .map(|v| [v[2], v[1], v[0], 255])
                .collect();
            let mut ix = Vec::with_capacity(n);
            for y in 0..height {
                let row = if top_down { y } else { height - 1 - y };
                let p = start + row * stride;
                ix.extend(unpack_row(&original[p..p + stride], width, bits as usize)?);
            }
            rgba = palette_pixels(&ix, &palette)?;
            indices = Some(ix);
        } else {
            let bytes = bits as usize / 8;
            for y in 0..height {
                let row = if top_down { y } else { height - 1 - y };
                let p = start + row * stride;
                for x in 0..width {
                    let v = &original[p + x * bytes..p + x * bytes + bytes];
                    rgba.push([v[2], v[1], v[0], 255]);
                }
            }
        }
        Ok(Self {
            decoded_seal: seal(width, height, &rgba, indices.as_deref(), &palette),
            width,
            height,
            rgba,
            indices,
            palette,
            original,
            format: Format::Bmp {
                bits,
                start,
                stride,
                top_down,
                palette_at,
                palette_capacity,
                dib,
            },
        })
    }
    pub(crate) fn verify_integrity(&self) -> Result<()> {
        ensure!(
            self.decoded_seal
                == seal(
                    self.width,
                    self.height,
                    &self.rgba,
                    self.indices.as_deref(),
                    &self.palette
                ),
            "解码后的只读源图发生了变更，原证据不再可信"
        );
        Ok(())
    }
    fn exact_two(&self) -> bool {
        self.width % 2 == 0
            && self.height % 2 == 0
            && (0..self.height).step_by(2).all(|y| {
                (0..self.width).step_by(2).all(|x| {
                    let p = self.source_code(x, y);
                    self.source_code(x + 1, y) == p
                        && self.source_code(x, y + 1) == p
                        && self.source_code(x + 1, y + 1) == p
                })
            })
    }
    pub fn original_bytes(&self) -> &[u8] {
        &self.original
    }
    pub fn format(&self) -> SourceFormat {
        match &self.format {
            Format::Xyz => SourceFormat::Xyz,
            Format::Png { color, depth, .. } => SourceFormat::Png {
                color_type: *color as u8,
                depth: *depth as u8,
            },
            Format::Bmp { bits, top_down, .. } => SourceFormat::Bmp {
                bits: *bits,
                top_down: *top_down,
                compression: 0,
            },
        }
    }
    pub fn identity(&self, relative_path: &str) -> SourceIdentity {
        SourceIdentity {
            relative_path: relative_path.to_owned(),
            fingerprint: crate::raster::fingerprint(&self.original),
            format: self.format(),
            width: self.width,
            height: self.height,
        }
    }
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }
    pub fn pixel(&self, x: usize, y: usize) -> Option<PixelColor> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = y * self.width + x;
        Some(PixelColor {
            rgba: self.rgba[i],
            index: self.indices.as_ref().map(|ix| ix[i]),
        })
    }
    pub fn rgba_pixel(&self, x: usize, y: usize) -> Option<Rgba> {
        self.pixel(x, y).map(|p| p.rgba)
    }
    pub fn source_code(&self, x: usize, y: usize) -> Option<u32> {
        self.pixel(x, y)
            .map(|p| p.index.map_or(u32::from_le_bytes(p.rgba), u32::from))
    }
    /// Preserve exact original source palette for P, sorted per-frame RGBA
    /// for <=256 direct-colour values, and actual RGBA without fake indices
    /// for high-colour views. Only an entire unframed image is 2x2 reduced.
    pub fn verified(&self) -> Result<VerifiedSource<'_>> {
        self.verify_integrity()?;
        Ok(VerifiedSource { source: self })
    }
    pub fn view(&self, area: Rect, allow_scale: bool) -> Result<ScanImage> {
        self.verified()?.view(area, allow_scale)
    }
    fn view_verified(&self, area: Rect, allow_scale: bool) -> Result<ScanImage> {
        ensure!(area.within(self.width, self.height), "扫描区域超出源图");
        let [l, t, r, b] = area.xyxy();
        let (mut width, mut height) = (r - l, b - t);
        let mut scale = 1;
        if allow_scale && area == self.bounds() && self.exact_two() {
            width /= 2;
            height /= 2;
            scale = 2;
        }
        let mut rgba = Vec::with_capacity(width * height);
        let transform = FrameTransform {
            origin_x: l,
            origin_y: t,
            scale,
        };
        if let Some(ix) = &self.indices {
            let mut codes = Vec::with_capacity(width * height);
            for j in 0..height {
                for i in 0..width {
                    let pos = (t + j * scale) * self.width + l + i * scale;
                    codes.push(ix[pos]);
                    rgba.push(self.rgba[pos]);
                }
            }
            return ScanImage::new(
                width,
                height,
                rgba,
                Some(codes),
                self.palette.clone(),
                true,
                transform,
            );
        }
        let mut colours = BTreeMap::<Rgba, u8>::new();
        let mut local = true;
        for j in 0..height {
            for i in 0..width {
                let p = self.rgba[(t + j * scale) * self.width + l + i * scale];
                rgba.push(p);
                if local {
                    colours.entry(p).or_insert(0);
                    if colours.len() > 256 {
                        local = false;
                        colours.clear();
                    }
                }
            }
        }
        if !local {
            return ScanImage::new(width, height, rgba, None, vec![], false, transform);
        }
        let palette = colours
            .iter_mut()
            .enumerate()
            .map(|(i, (p, j))| {
                *j = i as u8;
                *p
            })
            .collect();
        let codes = rgba.iter().map(|p| colours[p]).collect();
        ScanImage::new(width, height, rgba, Some(codes), palette, false, transform)
    }
    fn index_capacity(&self) -> usize {
        match &self.format {
            Format::Xyz => 256,
            Format::Png { depth, .. } => 1usize << (*depth as usize),
            Format::Bmp {
                palette_capacity, ..
            } => *palette_capacity,
        }
    }
    /// Construct a new file from a fully validated immutable source. No
    /// shared mutable canvas can survive a failed region. The caller owns
    /// geometry and proof; this is the final losslessness/format gate.
    pub fn encode_patch(&self, edits: &[PixelEdit]) -> Result<Vec<u8>> {
        self.verify_integrity()?;
        let mut desired = BTreeMap::<usize, PixelColor>::new();
        for &PixelEdit { x, y, color } in edits {
            ensure!(x < self.width && y < self.height, "写入点超出原图");
            let pos = y * self.width + x;
            if let Some(old) = desired.insert(pos, color) {
                ensure!(old == color, "同一像素的写入计划冲突");
            }
        }
        if desired.is_empty() {
            return Ok(self.original.clone());
        }
        let (mut rgba, mut palette, mut indices) = (
            self.rgba.clone(),
            self.palette.clone(),
            self.indices.clone(),
        );
        if let Some(ix) = &mut indices {
            let mut occupied = [false; 256];
            for &v in ix.iter() {
                occupied[v as usize] = true;
            }
            for &c in desired.values() {
                if let Some(v) = c.index {
                    ensure!(
                        palette.get(v as usize) == Some(&c.rgba),
                        "原索引与实际RGBA不一致"
                    );
                    occupied[v as usize] = true;
                }
            }
            let capacity = self.index_capacity();
            for (p, color) in desired {
                let v =
                    self.resolve_index(&mut palette, &occupied, color, Some(ix[p]), capacity)?;
                occupied[v as usize] = true;
                ix[p] = v;
                rgba[p] = palette[v as usize];
            }
        } else {
            for (p, c) in desired {
                ensure!(c.index.is_none(), "真彩图不能按局部索引写入");
                ensure!(
                    self.overlay_color_allowed(c.rgba),
                    "颜色不能在原图格式中无损表示"
                );
                rgba[p] = c.rgba;
            }
        }
        if rgba == self.rgba && indices == self.indices && palette == self.palette {
            return Ok(self.original.clone());
        }
        let out = self.encode_arrays(self.width, &rgba, indices.as_deref(), &palette)?;
        let check = Self::from_bytes(out.clone())?;
        ensure!(
            check.format() == self.format()
                && check.width == self.width
                && check.height == self.height
                && check.rgba == rgba
                && check.indices == indices
                && check.palette == palette,
            "原格式逐像素无损回读校验失败"
        );
        Ok(out)
    }
    /// Consume the original renderer's exact indexed-canvas result. Unlike
    /// encode_patch this operation never re-allocates or guesses a palette ID.
    /// `allowed` is the already independently certified physical writable
    /// domain. This is a format/identity backstop, not a reading or owner rule.
    pub(crate) fn encode_indexed_plan(
        &self,
        indices: &[u8],
        colors: &[[u8; 3]],
        allowed: &[bool],
    ) -> Result<Vec<u8>> {
        self.verify_integrity()?;
        let old = self
            .indices
            .as_ref()
            .context("Exact indexed plan requires native original indices")?;
        ensure!(
            indices.len() == old.len() && allowed.len() == old.len(),
            "Indexed plan physical shape differs"
        );
        ensure!(
            colors.len() >= self.palette.len() && colors.len() <= self.index_capacity(),
            "Old plan palette cannot fit original bit depth"
        );
        let used: std::collections::BTreeSet<_> = old.iter().copied().collect();
        let mut palette = Vec::with_capacity(colors.len());
        for (i, &rgb) in colors.iter().enumerate() {
            let original = self.palette.get(i);
            let alpha = original.map_or(255, |c| c[3]);
            let value = [rgb[0], rgb[1], rgb[2], alpha];
            if let Some(&o) = original {
                // Original renderer reserves index zero, every transparency
                // entry, and each native used index independently of RGB.
                if i == 0 || alpha != 255 || used.contains(&(i as u8)) {
                    ensure!(
                        value == o,
                        "Old plan changes a used or reserved native palette index"
                    );
                }
            }
            ensure!(
                self.overlay_color_allowed(value),
                "Old palette color cannot survive original format"
            );
            palette.push(value);
        }
        let rgba = palette_pixels(indices, &palette)?;
        for i in 0..indices.len() {
            if !allowed[i] {
                ensure!(
                    indices[i] == old[i] && rgba[i] == self.rgba[i],
                    "Old plan edits outside certified physical domain"
                );
            }
            // A visually equal hidden index is not recoverable merely because
            // the two palette entries share RGB/alpha. Don't re-label it.
            if rgba[i] == self.rgba[i] {
                ensure!(
                    indices[i] == old[i],
                    "Old plan substitutes an unproven equal-RGBA native index"
                );
            }
        }
        if indices == old && palette == self.palette {
            return Ok(self.original.clone());
        }
        let out = self.encode_arrays(self.width, &rgba, Some(indices), &palette)?;
        let check = Self::from_bytes(out.clone())?;
        ensure!(
            check.format() == self.format()
                && check.width == self.width
                && check.height == self.height
                && check.indices.as_deref() == Some(indices)
                && check.rgba == rgba
                && check.palette == palette,
            "Old exact indexed plan failed native roundtrip"
        );
        Ok(out)
    }
    /// Same exact old palette plan for a separately verified resizable strip.
    /// Neither end cap nor any used/reserved palette identity may change.
    pub(crate) fn encode_indexed_resize_plan(
        &self,
        new_width: usize,
        indices: &[u8],
        colors: &[[u8; 3]],
        reconstructed_source: &[PixelColor],
        endcaps: [usize; 2],
    ) -> Result<Vec<u8>> {
        self.verify_integrity()?;
        let old = self
            .indices
            .as_ref()
            .context("Exact legacy strip requires native indices")?;
        let scale = if self.exact_two() { 2 } else { 1 };
        let [left, right] = endcaps;
        let sum = left
            .checked_add(right)
            .context("Legacy strip cap overflow")?;
        ensure!(
            new_width != self.width
                && new_width <= 320 * scale
                && new_width % scale == 0
                && left > 0
                && right > 0
                && left % scale == 0
                && right % scale == 0
                && sum < self.width
                && sum < new_width,
            "Unproven original strip geometry"
        );
        ensure!(
            indices.len() == checked_pixels(new_width, self.height)?
                && reconstructed_source.len() == old.len(),
            "Original strip whole source/target plane differs"
        );
        for (i, p) in reconstructed_source.iter().enumerate() {
            ensure!(
                self.pixel(i % self.width, i / self.width) == Some(*p),
                "Original strip whole source identity differs"
            );
        }
        ensure!(
            colors.len() >= self.palette.len() && colors.len() <= self.index_capacity(),
            "Old strip palette exceeds original native capacity"
        );
        let used = old
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        let mut palette = vec![];
        for (i, &c) in colors.iter().enumerate() {
            let o = self.palette.get(i);
            let a = o.map_or(255, |p| p[3]);
            let color = [c[0], c[1], c[2], a];
            if let Some(&v) = o {
                if i == 0 || a != 255 || used.contains(&(i as u8)) {
                    ensure!(
                        color == v,
                        "Legacy strip changes used/reserved palette identity"
                    );
                }
            }
            ensure!(
                self.overlay_color_allowed(color),
                "Original strip palette format cannot represent old color"
            );
            palette.push(color);
        }
        let rgba = palette_pixels(indices, &palette)?;
        for y in 0..self.height {
            for x in 0..left {
                ensure!(
                    indices[y * new_width + x] == old[y * self.width + x]
                        && rgba[y * new_width + x] == self.rgba[y * self.width + x],
                    "Legacy strip changes original left cap"
                );
            }
            for x in 0..right {
                let i = (y + 1) * new_width - 1 - x;
                let j = (y + 1) * self.width - 1 - x;
                ensure!(
                    indices[i] == old[j] && rgba[i] == self.rgba[j],
                    "Legacy strip changes original right cap"
                );
            }
        }
        if scale == 2 {
            for y in (0..self.height).step_by(2) {
                for x in (0..new_width).step_by(2) {
                    let i = y * new_width + x;
                    let v = indices[i];
                    ensure!(
                        indices[i + 1] == v
                            && indices[i + new_width] == v
                            && indices[i + new_width + 1] == v,
                        "Legacy strip breaks exact native 2x2 source scale"
                    );
                }
            }
        }
        let out = self.encode_arrays(new_width, &rgba, Some(indices), &palette)?;
        let check = Self::from_bytes(out.clone())?;
        ensure!(
            check.format() == self.format()
                && check.width == new_width
                && check.height == self.height
                && check.indices.as_deref() == Some(indices)
                && check.rgba == rgba
                && check.palette == palette,
            "Original strip exact native roundtrip failed"
        );
        Ok(out)
    }

    fn resolve_index(
        &self,
        palette: &mut Vec<Rgba>,
        occupied: &[bool; 256],
        color: PixelColor,
        prefer: Option<u8>,
        capacity: usize,
    ) -> Result<u8> {
        if let Some(v) = color.index {
            ensure!(
                self.palette.get(v as usize) == Some(&color.rgba)
                    && palette.get(v as usize) == Some(&color.rgba),
                "原索引与实际RGBA不一致"
            );
            return Ok(v);
        }
        let c = color.rgba;
        if let Some(v) = prefer.filter(|&i| palette.get(i as usize) == Some(&c)) {
            return Ok(v);
        }
        let mut matching = palette
            .iter()
            .enumerate()
            .filter(|(_, q)| **q == c)
            .map(|(i, _)| i);
        if let Some(i) = matching.next() {
            ensure!(
                matching.next().is_none(),
                "目标色对应多个原索引，缺少可证写入身份"
            );
            ensure!(
                i != 0 || c[3] == 0,
                "目标色只对应引擎透明索引0，需明确原索引证据"
            );
            return Ok(i as u8);
        }
        ensure!(
            self.overlay_color_allowed(c),
            "颜色不能在原图格式中无损表示"
        );
        let i = if palette.len() < capacity {
            palette.push(c);
            palette.len() - 1
        } else {
            let i = (1..palette.len())
                .find(|&i| !occupied[i])
                .context("原图调色板没有安全空槽")?;
            palette[i] = c;
            i
        };
        Ok(i as u8)
    }

    /// Separate whole-strip operation, never a permission to enlarge an
    /// ordinary region. Reconstruction is the caller's complete source
    /// proof (including old glyphs), while independently verified end caps
    /// must survive in every output row. All coordinates are physical.
    pub fn encode_resized_strip(
        &self,
        new_width: usize,
        reconstructed_source: &[PixelColor],
        new_plane: &[PixelColor],
        endcaps: [usize; 2],
    ) -> Result<Vec<u8>> {
        self.verify_integrity()?;
        let n = checked_pixels(new_width, self.height)?;
        let scale = if self.exact_two() { 2 } else { 1 };
        let [lc, rc] = endcaps;
        let caps = lc.checked_add(rc).context("横幅两端尺寸溢出")?;
        ensure!(
            new_width != self.width
                && new_width <= 320 * scale
                && new_width % scale == 0
                && lc > 0
                && rc > 0
                && lc % scale == 0
                && rc % scale == 0
                && caps < self.width
                && caps < new_width,
            "横幅尺寸或独立边框无效"
        );
        ensure!(
            reconstructed_source.len() == self.rgba.len() && new_plane.len() == n,
            "横幅源或目标整图证明不完整"
        );
        for (i, p) in reconstructed_source.iter().enumerate() {
            ensure!(
                self.pixel(i % self.width, i / self.width) == Some(*p),
                "横幅原图完整源像素重构失败"
            );
        }
        for y in 0..self.height {
            for x in 0..lc {
                ensure!(
                    new_plane[y * new_width + x] == reconstructed_source[y * self.width + x],
                    "横幅左端框被改动"
                );
            }
            for i in 0..rc {
                ensure!(
                    new_plane[(y + 1) * new_width - 1 - i]
                        == reconstructed_source[(y + 1) * self.width - 1 - i],
                    "横幅右端框被改动"
                );
            }
        }
        if scale == 2 {
            ensure!(
                (0..self.height)
                    .step_by(2)
                    .all(|y| (0..new_width).step_by(2).all(|x| {
                        let p = new_plane[y * new_width + x];
                        new_plane[y * new_width + x + 1] == p
                            && new_plane[(y + 1) * new_width + x] == p
                            && new_plane[(y + 1) * new_width + x + 1] == p
                    })),
                "横幅破坏原2倍像素缩放"
            );
        }
        let mut palette = self.palette.clone();
        let mut rgba = Vec::with_capacity(n);
        let mut indices = None;
        if let Some(src) = &self.indices {
            let mut occupied = [false; 256];
            for &v in src {
                occupied[v as usize] = true;
            }
            for p in new_plane {
                if let Some(v) = p.index {
                    ensure!(
                        self.palette.get(v as usize) == Some(&p.rgba),
                        "横幅原索引证据不一致"
                    );
                    occupied[v as usize] = true;
                }
            }
            let capacity = self.index_capacity();
            let mut out = Vec::with_capacity(n);
            for &color in new_plane {
                let v = self.resolve_index(&mut palette, &occupied, color, None, capacity)?;
                occupied[v as usize] = true;
                out.push(v);
                rgba.push(palette[v as usize]);
            }
            indices = Some(out);
        } else {
            for p in new_plane {
                ensure!(
                    p.index.is_none() && self.overlay_color_allowed(p.rgba),
                    "横幅真彩颜色无法按原格式无损表示"
                );
                rgba.push(p.rgba);
            }
        }
        let out = self.encode_arrays(new_width, &rgba, indices.as_deref(), &palette)?;
        let check = Self::from_bytes(out.clone())?;
        ensure!(
            check.format() == self.format()
                && check.width == new_width
                && check.height == self.height
                && check.rgba == rgba
                && check.indices == indices
                && check.palette == palette,
            "横幅原格式逐像素回读不一致"
        );
        Ok(out)
    }

    fn overlay_color_allowed(&self, p: Rgba) -> bool {
        match &self.format {
            Format::Xyz | Format::Bmp { .. } => p[3] == 255,
            Format::Png {
                color:
                    png::ColorType::Indexed | png::ColorType::Rgba | png::ColorType::GrayscaleAlpha,
                ..
            } => {
                !matches!(
                    &self.format,
                    Format::Png {
                        color: png::ColorType::GrayscaleAlpha,
                        ..
                    }
                ) || p[0] == p[1] && p[1] == p[2]
            }
            Format::Png {
                color: png::ColorType::Rgb,
                trns,
                ..
            } => {
                let is_key = trns
                    .as_ref()
                    .is_some_and(|k| k.len() == 6 && [k[1], k[3], k[5]] == [p[0], p[1], p[2]]);
                p[3] == if is_key { 0 } else { 255 }
            }
            Format::Png {
                color: png::ColorType::Grayscale,
                depth,
                trns,
            } => {
                let max = (1u32 << (*depth as usize)) - 1;
                let sample = p[0] as u32 * max;
                if p[0] != p[1] || p[1] != p[2] || sample % 255 != 0 {
                    return false;
                }
                let key = trns.as_ref().is_some_and(|k| {
                    k.len() == 2 && u16::from_be_bytes([k[0], k[1]]) as u32 == sample / 255
                });
                p[3] == if key { 0 } else { 255 }
            }
        }
    }
    fn encode_arrays(
        &self,
        width: usize,
        rgba: &[Rgba],
        ix: Option<&[u8]>,
        palette: &[Rgba],
    ) -> Result<Vec<u8>> {
        match &self.format {
            Format::Xyz => {
                let mut out = self.original[..8].to_vec();
                out[4..6].copy_from_slice(&u16::try_from(width)?.to_le_bytes());
                let mut encoder = ZlibEncoder::new(&mut out, Compression::default());
                ensure!(
                    palette.len() == 256 && palette.iter().all(|c| c[3] == 255),
                    "XYZ调色板不合法"
                );
                for p in palette {
                    encoder.write_all(&p[..3])?;
                }
                encoder.write_all(ix.context("XYZ缺少索引")?)?;
                encoder.finish()?;
                Ok(out)
            }
            Format::Bmp {
                bits,
                start,
                stride,
                top_down,
                palette_at,
                palette_capacity,
                dib,
            } => {
                let (mut out, stride) = if width == self.width {
                    (self.original.clone(), *stride)
                } else {
                    ensure!(
                        *dib == 40
                            && *bits != 32
                            && self.original.len() == start + stride * self.height,
                        "该BMP头/尾部/位深无法安全扩展宽度"
                    );
                    let stride = width
                        .checked_mul(*bits as usize)
                        .context("横幅BMP行宽溢出")?
                        .div_ceil(32)
                        * 4;
                    let image_len = stride.checked_mul(self.height).context("横幅BMP长度溢出")?;
                    let mut out = self.original[..*start].to_vec();
                    out.resize(start + image_len, 0);
                    let size = u32::try_from(out.len())?;
                    out[2..6].copy_from_slice(&size.to_le_bytes());
                    out[18..22].copy_from_slice(&i32::try_from(width)?.to_le_bytes());
                    out[34..38].copy_from_slice(&u32::try_from(image_len)?.to_le_bytes());
                    (out, stride)
                };
                if let Some(ix) = ix {
                    ensure!(
                        palette.len() <= *palette_capacity && palette.iter().all(|p| p[3] == 255),
                        "BMP调色板无法无损表示"
                    );
                    for (i, p) in palette.iter().enumerate() {
                        let at = palette_at + i * 4;
                        out[at..at + 3].copy_from_slice(&[p[2], p[1], p[0]]);
                    }
                    if palette.len() != self.palette.len() {
                        ensure!(*dib >= 40, "BMP头无法更新调色板数量");
                        out[46..50].copy_from_slice(&u32::try_from(palette.len())?.to_le_bytes());
                    }
                    for y in 0..self.height {
                        let row = if *top_down { y } else { self.height - 1 - y };
                        let at = start + row * stride;
                        for x in 0..width {
                            patch_sample(
                                &mut out[at..at + stride],
                                x,
                                *bits as usize,
                                ix[y * width + x],
                            )?;
                        }
                    }
                } else {
                    let bytes = *bits as usize / 8;
                    for y in 0..self.height {
                        let row = if *top_down { y } else { self.height - 1 - y };
                        let at = start + row * stride;
                        for (x, p) in rgba[y * width..(y + 1) * width].iter().enumerate() {
                            ensure!(p[3] == 255, "BMP不能保存该透明色");
                            out[at + bytes * x..at + bytes * x + 3]
                                .copy_from_slice(&[p[2], p[1], p[0]]);
                        }
                    }
                }
                Ok(out)
            }
            Format::Png { color, depth, trns } => {
                let reader = png::Decoder::new(Cursor::new(&self.original)).read_info()?;
                let mut info = reader.info().clone();
                info.interlaced = false;
                info.width = u32::try_from(width)?;
                let raw = match color {
                    png::ColorType::Indexed => {
                        info.palette = Some(
                            palette
                                .iter()
                                .flat_map(|c| c[..3].iter().copied())
                                .collect::<Vec<_>>()
                                .into(),
                        );
                        let original_alpha_len = trns.as_ref().map_or(0, Vec::len);
                        let len = palette
                            .iter()
                            .rposition(|c| c[3] != 255)
                            .map_or(0, |i| i + 1)
                            .max(original_alpha_len);
                        info.trns = (len > 0).then(|| {
                            palette[..len]
                                .iter()
                                .map(|c| c[3])
                                .collect::<Vec<_>>()
                                .into()
                        });
                        append_sample_rows(ix.context("PNG缺少索引")?, width, *depth as usize)?
                    }
                    png::ColorType::Rgb => {
                        info.trns = trns.clone().map(Into::into);
                        rgba.iter().flat_map(|p| p[..3].iter().copied()).collect()
                    }
                    png::ColorType::Rgba => rgba.as_flattened().to_vec(),
                    png::ColorType::Grayscale => {
                        info.trns = trns.clone().map(Into::into);
                        let max = (1u32 << (*depth as usize)) - 1;
                        let samples: Vec<_> = rgba
                            .iter()
                            .map(|p| (p[0] as u32 * max / 255) as u8)
                            .collect();
                        append_sample_rows(&samples, width, *depth as usize)?
                    }
                    png::ColorType::GrayscaleAlpha => {
                        rgba.iter().flat_map(|p| [p[0], p[3]]).collect()
                    }
                };
                let mut out = vec![];
                png::Encoder::with_info(&mut out, info)?
                    .write_header()?
                    .write_image_data(&raw)?;
                Ok(out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_indexed(
        w: usize,
        h: usize,
        bits: png::BitDepth,
        palette: &[Rgba],
        indices: &[u8],
    ) -> Vec<u8> {
        let mut out = vec![];
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(bits);
        enc.set_palette(
            palette
                .iter()
                .flat_map(|p| p[..3].iter().copied())
                .collect::<Vec<_>>(),
        );
        if palette.iter().any(|p| p[3] != 255) {
            enc.set_trns(palette.iter().map(|p| p[3]).collect::<Vec<_>>());
        }
        enc.write_header()
            .unwrap()
            .write_image_data(&append_sample_rows(indices, w, bits as usize).unwrap())
            .unwrap();
        out
    }
    fn png_raw(
        w: usize,
        h: usize,
        color: png::ColorType,
        depth: png::BitDepth,
        raw: &[u8],
        trns: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let mut out = vec![];
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(color);
        enc.set_depth(depth);
        if let Some(v) = trns {
            enc.set_trns(v);
        }
        enc.write_header().unwrap().write_image_data(raw).unwrap();
        out
    }
    fn edit(x: usize, y: usize, c: Rgba, index: Option<u8>) -> PixelEdit {
        PixelEdit {
            x,
            y,
            color: PixelColor { rgba: c, index },
        }
    }
    #[test]
    fn old_exact_indexed_plan_preserves_allocated_ids_and_rejects_unguarded_edits() {
        let colors = [
            [0, 0, 0, 0],
            [9, 12, 18, 255],
            [9, 12, 18, 255],
            [230, 230, 232, 255],
            [8, 8, 8, 0],
            [77, 78, 79, 255],
        ];
        let indices = [0, 1, 2, 3, 4, 1, 2, 3];
        let raw = png_indexed(4, 2, png::BitDepth::Four, &colors, &indices);
        let src = SourceRaster::from_bytes(raw.clone()).unwrap();
        let source_colors = colors.map(|p| [p[0], p[1], p[2]]);
        assert_eq!(
            src.encode_indexed_plan(&indices, &source_colors, &[false; 8])
                .unwrap(),
            raw
        );
        let mut plan = indices;
        let mut palette = source_colors;
        palette[5] = [201, 101, 51];
        plan[1] = 5; // use the OLD canvas's exact explicitly allocated free slot
        let mut allowed = [false; 8];
        allowed[1] = true;
        let out = src.encode_indexed_plan(&plan, &palette, &allowed).unwrap();
        let reread = SourceRaster::from_bytes(out).unwrap();
        assert_eq!(reread.indices.as_deref(), Some(plan.as_slice()));
        assert_eq!(reread.palette[5], [201, 101, 51, 255]);
        assert_eq!(&reread.palette[..5], &colors[..5]);
        assert!(src
            .encode_indexed_plan(&plan, &palette, &[false; 8])
            .is_err());
        let mut invalid = palette;
        invalid[1] = [1, 2, 3];
        assert!(src.encode_indexed_plan(&plan, &invalid, &allowed).is_err());
        invalid = palette;
        invalid[4] = [1, 2, 3];
        assert!(src.encode_indexed_plan(&plan, &invalid, &allowed).is_err());
        invalid = palette;
        invalid[0] = [1, 2, 3];
        assert!(src.encode_indexed_plan(&plan, &invalid, &allowed).is_err());
        let mut equal_alias = indices;
        equal_alias[1] = 2;
        assert!(src
            .encode_indexed_plan(&equal_alias, &source_colors, &allowed)
            .is_err());
        let too_many = vec![[1; 3]; 17];
        assert!(src.encode_indexed_plan(&plan, &too_many, &allowed).is_err());
    }

    fn assert_only(src: &SourceRaster, dst: &SourceRaster, x: usize, y: usize, color: Rgba) {
        assert_eq!(src.format(), dst.format());
        assert_eq!(src.width, dst.width);
        assert_eq!(src.height, dst.height);
        for j in 0..src.height {
            for i in 0..src.width {
                assert_eq!(
                    dst.rgba_pixel(i, j).unwrap(),
                    if (i, j) == (x, y) {
                        color
                    } else {
                        src.rgba_pixel(i, j).unwrap()
                    }
                );
            }
        }
    }

    #[test]
    fn indexed_png_all_depths_preserve_real_indices_alpha_and_wire_depth() {
        for bits in [
            png::BitDepth::One,
            png::BitDepth::Two,
            png::BitDepth::Four,
            png::BitDepth::Eight,
        ] {
            let palette = [[20, 30, 40, 0], [20, 30, 40, 255]];
            let ix = [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 1, 1, 0];
            let raw = png_indexed(5, 3, bits, &palette, &ix);
            let src = SourceRaster::from_bytes(raw.clone()).unwrap();
            assert_eq!(src.indices.as_deref(), Some(ix.as_slice()));
            assert_eq!(src.palette, palette);
            assert_eq!(src.encode_patch(&[]).unwrap(), raw);
            assert_eq!(
                src.encode_patch(&[edit(1, 0, palette[1], Some(1))])
                    .unwrap(),
                raw
            );
            let changed = src
                .encode_patch(&[edit(0, 0, palette[1], Some(1))])
                .unwrap();
            let dst = SourceRaster::from_bytes(changed).unwrap();
            assert_only(&src, &dst, 0, 0, palette[1]);
            assert_eq!(dst.palette, palette);
            let mut expected = ix;
            expected[0] = 1;
            assert_eq!(dst.indices.as_deref(), Some(expected.as_slice()));
            assert_eq!(src.indices.as_deref(), Some(ix.as_slice()));
        }
    }
    #[test]
    fn duplicate_rgba_indices_are_not_collapsed_or_picked_arbitrarily() {
        let palette = [
            [9, 9, 9, 255],
            [231, 2, 3, 255],
            [9, 9, 9, 255],
            [8, 8, 8, 255],
        ];
        let raw = png_indexed(5, 1, png::BitDepth::Two, &palette, &[0, 2, 1, 2, 3]);
        let src = SourceRaster::from_bytes(raw).unwrap();
        let view = src.view(src.bounds(), false).unwrap();
        assert!(view.native_indexed);
        assert_eq!(view.indices.unwrap(), vec![0, 2, 1, 2, 3]);
        assert!(src.encode_patch(&[edit(2, 0, palette[0], None)]).is_err());
        assert!(src
            .encode_patch(&[edit(2, 0, palette[1], Some(0))])
            .is_err());
        let out = src
            .encode_patch(&[edit(2, 0, palette[2], Some(2))])
            .unwrap();
        let back = SourceRaster::from_bytes(out).unwrap();
        assert_eq!(back.indices.unwrap(), vec![0, 2, 2, 2, 3]);
    }
    #[test]
    fn source_scale_requires_identical_physical_indices_not_only_equal_rgba() {
        let palette = [[20, 40, 70, 255], [20, 40, 70, 255], [201, 20, 70, 255]];
        let ix = [0, 0, 2, 2, 0, 0, 2, 2, 2, 2, 0, 0, 2, 2, 0, 0];
        let src = SourceRaster::from_bytes(png_indexed(4, 4, png::BitDepth::Four, &palette, &ix))
            .unwrap();
        let scaled = src.view(src.bounds(), true).unwrap();
        assert_eq!(scaled.transform.scale, 2);
        assert_eq!(
            scaled.transform.original_rect(Rect::new(1, 0, 2, 2)),
            Some(Rect::new(2, 0, 4, 4))
        );
        let mut alias = ix;
        alias[1] = 1;
        let aliased =
            SourceRaster::from_bytes(png_indexed(4, 4, png::BitDepth::Four, &palette, &alias))
                .unwrap();
        assert_eq!(aliased.rgba, src.rgba);
        assert_eq!(
            aliased
                .view(aliased.bounds(), true)
                .unwrap()
                .transform
                .scale,
            1
        );
        let local = src.view(Rect::new(1, 1, 3, 3), true).unwrap();
        assert_eq!(
            local.transform,
            FrameTransform {
                origin_x: 1,
                origin_y: 1,
                scale: 1
            }
        );
    }
    #[test]
    fn high_colour_rgba_frame_is_exact_without_full_image_quantization() {
        let (w, h) = (40, 30);
        let mut rgba = vec![];
        for y in 0..h {
            for x in 0..w {
                rgba.push(if (10..18).contains(&x) && (8..16).contains(&y) {
                    if x % 2 == 0 {
                        [15, 17, 20, 255]
                    } else {
                        [200, 205, 210, 255]
                    }
                } else {
                    [x as u8, y as u8, ((x * y) % 255) as u8, (x + y) as u8]
                });
            }
        }
        let raw = png_raw(
            w,
            h,
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            rgba.as_flattened(),
            None,
        );
        let src = SourceRaster::from_bytes(raw.clone()).unwrap();
        let full = src.view(src.bounds(), false).unwrap();
        assert!(full.indices.is_none());
        assert_eq!(full.rgba, rgba);
        let frame = src.view(Rect::new(10, 8, 18, 16), false).unwrap();
        assert!(!frame.native_indexed);
        assert_eq!(frame.palette, [[15, 17, 20, 255], [200, 205, 210, 255]]);
        assert_eq!(frame.transform.origin_x, 10);
        assert_eq!(frame.transform.origin_y, 8);
        let dst = SourceRaster::from_bytes(
            src.encode_patch(&[edit(11, 9, [15, 17, 20, 255], None)])
                .unwrap(),
        )
        .unwrap();
        assert_only(&src, &dst, 11, 9, [15, 17, 20, 255]);
        assert_eq!(src.original_bytes(), raw);
        assert!(src
            .encode_patch(&[edit(11, 9, [15, 17, 20, 255], Some(0))])
            .is_err());
    }
    #[test]
    fn rgb_and_low_bit_grayscale_transparent_keys_survive_exact_roundtrip() {
        let raw = png_raw(
            3,
            2,
            png::ColorType::Rgb,
            png::BitDepth::Eight,
            &[7, 8, 9, 15, 16, 17, 7, 8, 9, 1, 2, 3, 24, 25, 26, 7, 8, 9],
            Some(vec![0, 7, 0, 8, 0, 9]),
        );
        let src = SourceRaster::from_bytes(raw).unwrap();
        assert_eq!(src.rgba[0], [7, 8, 9, 0]);
        assert!(src
            .encode_patch(&[edit(1, 0, [7, 8, 9, 255], None)])
            .is_err());
        let dst =
            SourceRaster::from_bytes(src.encode_patch(&[edit(1, 0, [7, 8, 9, 0], None)]).unwrap())
                .unwrap();
        assert_only(&src, &dst, 1, 0, [7, 8, 9, 0]);
        let raw = png_raw(
            5,
            2,
            png::ColorType::Grayscale,
            png::BitDepth::Two,
            &append_sample_rows(&[0, 1, 2, 3, 0, 3, 2, 1, 0, 2], 5, 2).unwrap(),
            Some(vec![0, 2]),
        );
        let src = SourceRaster::from_bytes(raw).unwrap();
        assert_eq!(src.rgba[2], [170, 170, 170, 0]);
        assert!(src
            .encode_patch(&[edit(0, 0, [1, 1, 1, 255], None)])
            .is_err());
        let dst = SourceRaster::from_bytes(
            src.encode_patch(&[edit(0, 0, [85, 85, 85, 255], None)])
                .unwrap(),
        )
        .unwrap();
        assert_only(&src, &dst, 0, 0, [85, 85, 85, 255]);
    }

    fn bmp_indexed(bits: u16, top_down: bool, indices: &[u8]) -> Vec<u8> {
        let (w, h) = (5usize, 3usize);
        let entries = 1usize << bits;
        let start = 54 + entries * 4;
        let stride = (w * bits as usize).div_ceil(32) * 4;
        let mut bytes = vec![0u8; start + stride * h];
        bytes[..2].copy_from_slice(b"BM");
        let size = bytes.len() as u32;
        bytes[2..6].copy_from_slice(&size.to_le_bytes());
        bytes[10..14].copy_from_slice(&(start as u32).to_le_bytes());
        bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
        bytes[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        let signed_h = if top_down { -(h as i32) } else { h as i32 };
        bytes[22..26].copy_from_slice(&signed_h.to_le_bytes());
        bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
        bytes[28..30].copy_from_slice(&bits.to_le_bytes());
        bytes[34..38].copy_from_slice(&((stride * h) as u32).to_le_bytes());
        for i in 0..entries {
            bytes[54 + i * 4..54 + i * 4 + 4].copy_from_slice(&[
                i as u8,
                0,
                250 - i.min(250) as u8,
                0,
            ]);
        }
        for y in 0..h {
            let at = start + if top_down { y } else { h - 1 - y } * stride;
            bytes[at..at + stride].fill(0xA5);
            for x in 0..w {
                patch_sample(
                    &mut bytes[at..at + stride],
                    x,
                    bits as usize,
                    indices[y * w + x],
                )
                .unwrap();
            }
        }
        bytes
    }
    #[test]
    fn bmp_all_index_depths_preserve_orientation_and_padding() {
        let ix = [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 1, 1, 0];
        for bits in [1u16, 4, 8] {
            for top in [false, true] {
                let raw = bmp_indexed(bits, top, &ix);
                let src = SourceRaster::from_bytes(raw.clone()).unwrap();
                assert_eq!(src.indices.as_deref(), Some(ix.as_slice()));
                let dst = SourceRaster::from_bytes(
                    src.encode_patch(&[edit(2, 1, src.palette[1], Some(1))])
                        .unwrap(),
                )
                .unwrap();
                // Set a real changed point (x=1,y=1 originally zero).
                let changed = SourceRaster::from_bytes(
                    src.encode_patch(&[edit(1, 1, src.palette[1], Some(1))])
                        .unwrap(),
                )
                .unwrap();
                assert_only(&src, &changed, 1, 1, src.palette[1]);
                let stride = (5 * bits as usize).div_ceil(32) * 4;
                let start = le32(&raw, 10).unwrap() as usize;
                assert_eq!(dst.original_bytes(), raw);
                for y in 0..3 {
                    for x in (5 * bits as usize).div_ceil(8)..stride {
                        assert_eq!(changed.original_bytes()[start + y * stride + x], 0xA5);
                    }
                }
            }
        }
    }
    #[test]
    fn xyz_original_palette_alias_preserved_and_conflicting_plan_is_atomic() {
        let mut raw = b"XYZ1".to_vec();
        raw.extend(3u16.to_le_bytes());
        raw.extend(2u16.to_le_bytes());
        let mut enc = ZlibEncoder::new(&mut raw, Compression::default());
        let palette: Vec<_> = (0..256u16)
            .map(|i| {
                let j = i as u8;
                [j, j, j]
            })
            .collect();
        enc.write_all(palette.as_flattened()).unwrap();
        enc.write_all(&[0, 1, 2, 3, 4, 5]).unwrap();
        enc.finish().unwrap();
        let src = SourceRaster::from_bytes(raw.clone()).unwrap();
        let dst = SourceRaster::from_bytes(
            src.encode_patch(&[edit(1, 0, [9, 9, 9, 255], Some(9))])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(dst.indices.unwrap(), vec![0, 9, 2, 3, 4, 5]);
        assert!(src
            .encode_patch(&[
                edit(1, 0, [9, 9, 9, 255], Some(9)),
                edit(1, 0, [3, 3, 3, 255], Some(3))
            ])
            .is_err());
        assert!(src
            .encode_patch(&[edit(3, 0, [9, 9, 9, 255], Some(9))])
            .is_err());
        assert_eq!(src.original_bytes(), raw);
    }

    fn pixels(src: &SourceRaster) -> Vec<PixelColor> {
        (0..src.height)
            .flat_map(|y| (0..src.width).map(move |x| src.pixel(x, y).unwrap()))
            .collect()
    }
    fn widened(src: &SourceRaster, width: usize) -> Vec<PixelColor> {
        let mut result = vec![];
        for y in 0..src.height {
            result.push(src.pixel(0, y).unwrap());
            result.extend(std::iter::repeat_n(src.pixel(1, y).unwrap(), width - 2));
            result.push(src.pixel(src.width - 1, y).unwrap());
        }
        result
    }
    #[test]
    fn resized_strip_preserves_full_source_and_native_caps_formats() {
        let palette = [
            [20, 30, 40, 255],
            [3, 4, 5, 255],
            [200, 210, 220, 0],
            [20, 30, 40, 255],
        ];
        let src = SourceRaster::from_bytes(png_indexed(
            5,
            3,
            png::BitDepth::Two,
            &palette,
            &[0, 1, 1, 1, 3, 0, 2, 1, 2, 3, 3, 1, 1, 1, 0],
        ))
        .unwrap();
        let orig = pixels(&src);
        let plane = widened(&src, 7);
        let result = src.encode_resized_strip(7, &orig, &plane, [1, 1]).unwrap();
        let dst = SourceRaster::from_bytes(result).unwrap();
        assert_eq!(dst.width, 7);
        assert_eq!(dst.height, src.height);
        assert_eq!(dst.format(), src.format());
        assert_eq!(pixels(&dst), plane);
        assert_eq!(dst.palette, src.palette);
        let mut wrong = orig.clone();
        wrong[0].index = Some(3);
        assert!(src.encode_resized_strip(7, &wrong, &plane, [1, 1]).is_err());
        let mut bad_cap = plane.clone();
        bad_cap[0].index = Some(3);
        assert!(src
            .encode_resized_strip(7, &orig, &bad_cap, [1, 1])
            .is_err());
        let shrink = widened(&src, 3);
        assert_eq!(
            pixels(
                &SourceRaster::from_bytes(
                    src.encode_resized_strip(3, &orig, &shrink, [1, 1]).unwrap()
                )
                .unwrap()
            ),
            shrink
        );
        let bmp = SourceRaster::from_bytes(bmp_indexed(
            4,
            false,
            &[0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 1, 1, 0],
        ))
        .unwrap();
        let plane = widened(&bmp, 7);
        let back = SourceRaster::from_bytes(
            bmp.encode_resized_strip(7, &pixels(&bmp), &plane, [1, 1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(back.format(), bmp.format());
        assert_eq!(pixels(&back), plane);
        let direct = SourceRaster::from_bytes(png_raw(
            3,
            2,
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            &[
                [1, 2, 3, 0],
                [10, 20, 30, 255],
                [200, 210, 220, 100],
                [4, 5, 6, 0],
                [20, 40, 60, 255],
                [220, 230, 240, 100],
            ]
            .as_flattened(),
            None,
        ))
        .unwrap();
        let plane = widened(&direct, 4);
        let back = SourceRaster::from_bytes(
            direct
                .encode_resized_strip(4, &pixels(&direct), &plane, [1, 1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(pixels(&back), plane);
        assert_eq!(back.format(), direct.format());
    }
    #[test]
    fn decoder_seal_blocks_accidental_source_mutation_before_vision_or_write() {
        let raw = png_indexed(
            3,
            1,
            png::BitDepth::One,
            &[[0, 0, 0, 255], [255, 255, 255, 255]],
            &[0, 1, 0],
        );
        let mut src = SourceRaster::from_bytes(raw.clone()).unwrap();
        src.rgba[0] = [99, 99, 99, 255];
        assert!(src.view(src.bounds(), false).is_err());
        assert!(src.encode_patch(&[]).is_err());
        assert_eq!(src.original_bytes(), raw);
    }

    #[test]
    fn verified_lease_reuses_exact_source_for_independent_frame_views() {
        let mut src = SourceRaster::from_bytes(png_indexed(
            5,
            3,
            png::BitDepth::One,
            &[[0, 0, 0, 255], [255, 255, 255, 255]],
            &[0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0],
        ))
        .unwrap();
        {
            let lease = src.verified().unwrap();
            for y in 0..3 {
                for x in 0..5 {
                    let image = lease.view(Rect::new(x, y, x + 1, y + 1), false).unwrap();
                    assert_eq!(image.transform.origin_x, x);
                    assert_eq!(image.transform.origin_y, y);
                    assert_eq!(image.pixel(0, 0), src.pixel(x, y));
                }
            }
        }
        src.indices.as_mut().unwrap()[0] = 1;
        assert!(
            src.verified().is_err(),
            "new borrow rejects modified source"
        );
    }
}
