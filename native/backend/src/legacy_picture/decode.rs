//! Read-only counterpart of f788 picture/bitmap.py::load_image.
//! The result is the old Pillow image view, before _indexed. Original bytes
//! are retained by the project caller; this is not a writeback format.
use super::types::{DecodedBitmap, Matrix, Mode, Rgb, Rgba, Transparency};
use anyhow::{bail, ensure, Context, Result};
use flate2::read::ZlibDecoder;
use image::ImageDecoder;
use std::io::{Cursor, Read};

fn pixels(w: usize, h: usize) -> Result<usize> {
    ensure!(w > 0 && h > 0, "invalid image dimensions");
    w.checked_mul(h).context("image dimensions overflow")
}
fn sub(raw: &[u8], at: usize, n: usize) -> Result<&[u8]> {
    raw.get(at..at.checked_add(n).context("image offset overflow")?)
        .context("truncated source image")
}
fn le16(raw: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(sub(raw, at, 2)?.try_into()?))
}
fn le32(raw: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(sub(raw, at, 4)?.try_into()?))
}
fn be16(raw: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(sub(raw, at, 2)?.try_into()?))
}
fn packed_sample(row: &[u8], x: usize, bits: usize) -> Result<u8> {
    let bit = x
        .checked_mul(bits)
        .context("pixel sample offset overflow")?;
    let byte = *row.get(bit / 8).context("truncated packed image row")?;
    Ok((byte >> (8 - bits - bit % 8)) & (((1u16 << bits) - 1) as u8))
}
fn palette_rgba(indices: &[u8], palette: &[Rgb], transparency: &Transparency) -> Result<Vec<Rgba>> {
    // Legacy load_image rejects P pixels which refer to an undefined entry.
    indices
        .iter()
        .map(|&i| {
            let p = palette
                .get(i as usize)
                .context("pixel references an undefined palette entry")?;
            let alpha = match transparency {
                Transparency::Index(n) if *n == i => 0,
                Transparency::Bytes(values) => *values.get(i as usize).unwrap_or(&255),
                _ => 255,
            };
            Ok([p[0], p[1], p[2], alpha])
        })
        .collect()
}
fn indexed_bitmap(
    w: usize,
    h: usize,
    indices: Vec<u8>,
    palette: Vec<Rgb>,
    transparency: Transparency,
) -> Result<DecodedBitmap> {
    let rgba = palette_rgba(&indices, &palette, &transparency)?;
    Ok(DecodedBitmap {
        mode: Mode::P,
        rgba: Matrix::new(w, h, rgba)?,
        indices: Some(Matrix::new(w, h, indices)?),
        palette,
        transparency,
    })
}
fn direct(
    w: usize,
    h: usize,
    mode: Mode,
    rgba: Vec<Rgba>,
    transparency: Transparency,
) -> Result<DecodedBitmap> {
    Ok(DecodedBitmap {
        mode,
        rgba: Matrix::new(w, h, rgba)?,
        indices: None,
        palette: vec![],
        transparency,
    })
}
fn xyz(raw: &[u8]) -> Result<DecodedBitmap> {
    let w = usize::from(le16(raw, 4)?);
    let h = usize::from(le16(raw, 6)?);
    let n = pixels(w, h)?;
    let wanted = n.checked_add(768).context("XYZ size overflow")?;
    // Older load_image accepts extra inflated bytes: Image.frombytes consumes
    // just the declared raster. Still validate the compressed stream to EOF,
    // retaining only the exact palette + declared pixels.
    let mut decoder = ZlibDecoder::new(sub(raw, 8, raw.len().saturating_sub(8))?);
    let mut data = vec![0; wanted];
    decoder
        .read_exact(&mut data)
        .context("incomplete XYZ image")?;
    std::io::copy(&mut decoder, &mut std::io::sink())?;
    let palette = data[..768]
        .chunks_exact(3)
        .map(|p| [p[0], p[1], p[2]])
        .collect();
    indexed_bitmap(w, h, data[768..].to_vec(), palette, Transparency::None)
}
fn png_raw_trns(raw: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut at = 8usize;
    while at < raw.len() {
        let n = u32::from_be_bytes(sub(raw, at, 4)?.try_into()?) as usize;
        let kind = sub(raw, at + 4, 4)?;
        let value = sub(raw, at + 8, n)?;
        if kind == b"tRNS" {
            return Ok(Some(value.to_vec()));
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        at = at
            .checked_add(12)
            .and_then(|v| v.checked_add(n))
            .context("PNG chunk offset overflow")?;
    }
    Ok(None)
}
fn png(raw: &[u8]) -> Result<DecodedBitmap> {
    // PNG identity transformations keep the original palette codes and
    // sample width. Convert to the same image mode and RGBA view as Pillow.
    let mut reader = png::Decoder::new(Cursor::new(raw)).read_info()?;
    let info = reader.info();
    let w = info.width as usize;
    let h = info.height as usize;
    let n = pixels(w, h)?;
    let color = info.color_type;
    let depth = info.bit_depth as usize;
    let palette = info
        .palette
        .as_deref()
        .map(|v| v.to_vec())
        .unwrap_or_default();
    // png crate normalizes gray/RGB tRNS to bytes for low bit depth;
    // keep Pillow's original 16-bit key values by reading the wire chunk.
    let trns = png_raw_trns(raw)?;
    let mut decoded = vec![
        0;
        reader
            .output_buffer_size()
            .context("PNG output size overflow")?
    ];
    let frame = reader.next_frame(&mut decoded)?;
    decoded.truncate(frame.buffer_size());
    match color {
        png::ColorType::Indexed => {
            ensure!(
                matches!(depth, 1 | 2 | 4 | 8) && !palette.is_empty() && palette.len() % 3 == 0,
                "invalid PNG palette"
            );
            let palette: Vec<Rgb> = palette
                .chunks_exact(3)
                .map(|p| [p[0], p[1], p[2]])
                .collect();
            // Pillow: only one full-transparent entry and all others fully
            // opaque becomes an integer. Everything else is raw alpha bytes.
            let transparency = match trns {
                None => Transparency::None,
                Some(v)
                    if v.iter().filter(|&&a| a == 0).count() == 1
                        && v.iter().all(|&a| a == 0 || a == 255) =>
                {
                    Transparency::Index(v.iter().position(|&a| a == 0).unwrap().try_into()?)
                }
                Some(v) => Transparency::Bytes(v),
            };
            let stride = w
                .checked_mul(depth)
                .context("PNG row size overflow")?
                .div_ceil(8);
            ensure!(
                decoded.len() == stride.checked_mul(h).context("PNG size overflow")?,
                "PNG packed row shape differs"
            );
            let mut indices = Vec::with_capacity(n);
            for row in decoded.chunks_exact(stride) {
                for x in 0..w {
                    indices.push(packed_sample(row, x, depth)?);
                }
            }
            indexed_bitmap(w, h, indices, palette, transparency)
        }
        png::ColorType::Grayscale => {
            let key = trns.as_deref().map(|v| be16(v, 0)).transpose()?;
            // Pillow mode 1 maps its transparency integer to the expanded
            // 0/255 sample; L preserves the original key even at 2/4 bits.
            let key = key.map(|v| if depth == 1 && v != 0 { 255 } else { v });
            let transparency = key.map_or(Transparency::None, Transparency::GrayKey);
            let stride = w
                .checked_mul(depth)
                .context("PNG row size overflow")?
                .div_ceil(8);
            ensure!(
                decoded.len() == stride.checked_mul(h).context("PNG size overflow")?,
                "PNG grayscale row shape differs"
            );
            let mut rgba = Vec::with_capacity(n);
            for row in decoded.chunks_exact(stride) {
                for x in 0..w {
                    // Pillow's I;16 -> RGBA saturates, while L;2/L;4 expands.
                    let v = if depth == 16 {
                        be16(row, 2 * x)?.min(255) as u8
                    } else {
                        let v = packed_sample(row, x, depth)? as u16;
                        (v * 255 / ((1u16 << depth) - 1)) as u8
                    };
                    rgba.push([v, v, v, if key == Some(u16::from(v)) { 0 } else { 255 }]);
                }
            }
            direct(
                w,
                h,
                if matches!(depth, 2 | 4 | 8) {
                    Mode::L
                } else {
                    Mode::Other
                },
                rgba,
                transparency,
            )
        }
        png::ColorType::Rgb => {
            let key = trns
                .as_deref()
                .map(|v| -> Result<[u16; 3]> { Ok([be16(v, 0)?, be16(v, 2)?, be16(v, 4)?]) })
                .transpose()?;
            let transparency = key.map_or(Transparency::None, Transparency::RgbKey);
            let bytes = depth / 8;
            let channels = 3 * bytes;
            ensure!(
                matches!(depth, 8 | 16)
                    && decoded.len() == n.checked_mul(channels).context("PNG size overflow")?,
                "PNG RGB shape differs"
            );
            let rgba = decoded
                .chunks_exact(channels)
                .map(|p| {
                    // Pillow RGB;16B drops low bytes before convert('RGBA').
                    let rgb = [p[0], p[bytes], p[2 * bytes]];
                    [
                        rgb[0],
                        rgb[1],
                        rgb[2],
                        if key == Some(rgb.map(u16::from)) {
                            0
                        } else {
                            255
                        },
                    ]
                })
                .collect();
            direct(w, h, Mode::Rgb, rgba, transparency)
        }
        png::ColorType::GrayscaleAlpha => {
            let b = depth / 8;
            ensure!(
                matches!(depth, 8 | 16)
                    && decoded.len() == n.checked_mul(2 * b).context("PNG size overflow")?,
                "PNG LA shape differs"
            );
            let rgba = decoded
                .chunks_exact(2 * b)
                .map(|p| [p[0], p[0], p[0], p[b]])
                .collect();
            // Pillow 8-bit LA is not an accepted scanner mode; 16-bit
            // PNG plugin exposes RGBA after high-byte conversion.
            direct(
                w,
                h,
                if depth == 16 { Mode::Rgba } else { Mode::Other },
                rgba,
                Transparency::None,
            )
        }
        png::ColorType::Rgba => {
            let b = depth / 8;
            ensure!(
                matches!(depth, 8 | 16)
                    && decoded.len() == n.checked_mul(4 * b).context("PNG size overflow")?,
                "PNG RGBA shape differs"
            );
            let rgba = decoded
                .chunks_exact(4 * b)
                .map(|p| [p[0], p[b], p[2 * b], p[3 * b]])
                .collect();
            direct(w, h, Mode::Rgba, rgba, Transparency::None)
        }
    }
}
/// Decode RLE4/RLE8 escape records to original indices (no quantization).
/// Skipped cells default to index 0, as the old Pillow image buffer.
fn bmp_rle(raw: &[u8], w: usize, h: usize, bits: usize, topdown: bool) -> Result<Vec<u8>> {
    let mut data = vec![0; pixels(w, h)?];
    let mut at = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;
    let write_pixel = |out: &mut [u8], x: usize, y: usize, p: u8| -> Result<()> {
        ensure!(x < w && y < h, "BMP RLE writes outside image");
        let row = if topdown { y } else { h - 1 - y };
        out[row * w + x] = p;
        Ok(())
    };
    while at < raw.len() {
        let pair = sub(raw, at, 2)?;
        at += 2;
        let n = pair[0] as usize;
        let v = pair[1];
        if n != 0 {
            for i in 0..n {
                let p = if bits == 8 {
                    v
                } else if i % 2 == 0 {
                    v >> 4
                } else {
                    v & 15
                };
                write_pixel(&mut data, x, y, p)?;
                x += 1;
            }
            continue;
        }
        match v {
            0 => {
                x = 0;
                y = y.checked_add(1).context("RLE row overflow")?;
                ensure!(y <= h, "RLE row outside image");
            }
            1 => return Ok(data),
            2 => {
                let delta = sub(raw, at, 2)?;
                at += 2;
                x = x.checked_add(delta[0] as usize).context("RLE x overflow")?;
                y = y.checked_add(delta[1] as usize).context("RLE y overflow")?;
                ensure!(x <= w && y < h, "RLE delta outside image");
            }
            _ => {
                let count = v as usize;
                let bytes = if bits == 8 { count } else { count.div_ceil(2) };
                let values = sub(raw, at, bytes)?;
                for i in 0..count {
                    let p = if bits == 8 {
                        values[i]
                    } else if i % 2 == 0 {
                        values[i / 2] >> 4
                    } else {
                        values[i / 2] & 15
                    };
                    write_pixel(&mut data, x, y, p)?;
                    x += 1;
                }
                at = at
                    .checked_add(bytes.next_multiple_of(2))
                    .context("RLE offset overflow")?;
                ensure!(at <= raw.len(), "truncated RLE padding");
            }
        }
    }
    ensure!(y == h || y + 1 == h && x == w, "incomplete BMP RLE image");
    Ok(data)
}
fn bmp(raw: &[u8]) -> Result<DecodedBitmap> {
    let start = le32(raw, 10)? as usize;
    ensure!(start <= raw.len(), "invalid BMP pixel offset");
    let dib = le32(raw, 14)? as usize;
    let (w, h, topdown, bits, compression, colors, padding) = if dib == 12 {
        (
            le16(raw, 18)? as usize,
            le16(raw, 20)? as usize,
            false,
            le16(raw, 24)? as usize,
            0u32,
            0usize,
            3usize,
        )
    } else if dib >= 40 {
        let width = le32(raw, 18)? as i32;
        let height = le32(raw, 22)? as i32;
        ensure!(width > 0 && height != 0, "invalid BMP dimensions");
        (
            width as usize,
            height.unsigned_abs() as usize,
            height < 0,
            le16(raw, 28)? as usize,
            le32(raw, 30)?,
            le32(raw, 46)? as usize,
            4usize,
        )
    } else {
        bail!("unsupported BMP DIB header")
    };
    ensure!(
        if dib == 12 {
            le16(raw, 22)?
        } else {
            le16(raw, 26)?
        } == 1,
        "invalid BMP planes"
    );
    let count = pixels(w, h)?;
    if matches!(bits, 1 | 4 | 8) {
        let pal_count = if colors == 0 { 1usize << bits } else { colors };
        ensure!(
            pal_count > 0 && pal_count <= 256 && pal_count <= 1usize << bits,
            "invalid BMP palette size"
        );
        let pal_at = 14usize
            .checked_add(dib)
            .context("BMP palette offset overflow")?;
        let pal_len = pal_count
            .checked_mul(padding)
            .context("BMP palette size overflow")?;
        ensure!(
            pal_at.checked_add(pal_len).is_some_and(|at| at <= start),
            "truncated BMP palette"
        );
        let palette = sub(raw, pal_at, pal_len)?
            .chunks_exact(padding)
            .map(|p| [p[2], p[1], p[0]])
            .collect::<Vec<Rgb>>();
        let indices = match compression {
            0 => {
                let stride = w
                    .checked_mul(bits)
                    .context("BMP row size overflow")?
                    .div_ceil(32)
                    .checked_mul(4)
                    .context("BMP stride overflow")?;
                let bytes = sub(
                    raw,
                    start,
                    stride.checked_mul(h).context("BMP pixel array overflow")?,
                )?;
                let mut out = Vec::with_capacity(count);
                for y in 0..h {
                    let sy = if topdown { y } else { h - 1 - y };
                    let row = &bytes[sy * stride..(sy + 1) * stride];
                    for x in 0..w {
                        out.push(packed_sample(row, x, bits)?);
                    }
                }
                out
            }
            1 if bits == 8 => bmp_rle(&raw[start..], w, h, bits, topdown)?,
            2 if bits == 4 => bmp_rle(&raw[start..], w, h, bits, topdown)?,
            _ => bail!("unsupported indexed BMP compression"),
        };
        // Pillow drops palettes for exact identity gray ramps (not simply
        // every R==G==B palette). Two-color black/white maps to mode 1.
        let gray = palette.iter().enumerate().all(|(i, &c)| {
            let v = if palette.len() == 2 {
                if i == 0 {
                    0
                } else {
                    255
                }
            } else {
                i as u8
            };
            c == [v; 3]
        });
        if gray {
            let rgba = palette_rgba(&indices, &palette, &Transparency::None)?;
            return direct(
                w,
                h,
                if palette.len() <= 2 {
                    Mode::Other
                } else {
                    Mode::L
                },
                rgba,
                Transparency::None,
            );
        }
        return indexed_bitmap(w, h, indices, palette, Transparency::None);
    }
    // Direct-color BMP is decoded by the existing format decoder, never
    // roundtripped through a palette. Pillow exposes BGRX as RGB.
    let decoder = image::codecs::bmp::BmpDecoder::new(Cursor::new(raw))?;
    ensure!(
        decoder.dimensions() == (w as u32, h as u32),
        "BMP decoded dimensions differ"
    );
    let ct = decoder.color_type();
    let channels = if ct == image::ColorType::Rgba8 {
        4
    } else if ct == image::ColorType::Rgb8 {
        3
    } else {
        bail!("unsupported BMP decoded color mode")
    };
    let mut values = vec![
        0;
        count
            .checked_mul(channels)
            .context("BMP allocation overflow")?
    ];
    decoder.read_image(&mut values)?;
    let rgba = values
        .chunks_exact(channels)
        .map(|p| [p[0], p[1], p[2], if channels == 4 { p[3] } else { 255 }])
        .collect();
    direct(
        w,
        h,
        if channels == 4 { Mode::Rgba } else { Mode::Rgb },
        rgba,
        Transparency::None,
    )
}

pub(crate) fn load_image(raw: &[u8]) -> Result<DecodedBitmap> {
    if raw.starts_with(b"XYZ1") {
        xyz(raw)
    } else if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(raw)
    } else if raw.starts_with(b"BM") {
        bmp(raw)
    } else {
        bail!("unsupported picture source format")
    }
}

/// Old read_frames uses an exact in-bounds Pillow crop after validating the
/// frame grid. Do not rebuild the palette or transparency for the crop:
/// _indexed runs after the actual frame extraction.
pub(crate) fn crop_image(im: &DecodedBitmap, b: [usize; 4]) -> Result<DecodedBitmap> {
    let [x, y, r, bot] = b;
    ensure!(
        x < r && y < bot && r <= im.rgba.width && bot <= im.rgba.height,
        "frame crop outside source"
    );
    let b = [
        i32::try_from(x)?,
        i32::try_from(y)?,
        i32::try_from(r)?,
        i32::try_from(bot)?,
    ];
    Ok(DecodedBitmap {
        mode: im.mode,
        rgba: im.rgba.crop(b),
        indices: im.indices.as_ref().map(|v| v.crop(b)),
        palette: im.palette.clone(),
        transparency: im.transparency.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::{fs, path::PathBuf};
    fn sha(data: &[u8]) -> String {
        format!("{:x}", Sha256::digest(data))
    }
    fn png_bytes(
        w: u32,
        h: u32,
        color: png::ColorType,
        depth: png::BitDepth,
        palette: Option<Vec<u8>>,
        trns: Option<Vec<u8>>,
        raw: &[u8],
    ) -> Vec<u8> {
        let mut out = vec![];
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(color);
            enc.set_depth(depth);
            if let Some(x) = palette {
                enc.set_palette(x);
            }
            if let Some(x) = trns {
                enc.set_trns(x);
            }
            enc.write_header().unwrap().write_image_data(raw).unwrap();
        }
        out
    }
    #[test]
    fn legacy_pillow_modes_palette_alias_and_transparency() {
        let pal = vec![1, 2, 3, 1, 2, 3, 9, 8, 7, 6, 5, 4];
        for (d, row) in [
            (png::BitDepth::Two, vec![0x1b]),
            (png::BitDepth::Four, vec![0x01, 0x23]),
            (png::BitDepth::Eight, vec![0, 1, 2, 3]),
        ] {
            let actual = load_image(&png_bytes(
                4,
                1,
                png::ColorType::Indexed,
                d,
                Some(pal.clone()),
                Some(vec![255, 0, 255]),
                &row,
            ))
            .unwrap();
            assert_eq!(actual.mode, Mode::P);
            assert_eq!(actual.indices.as_ref().unwrap().data, vec![0, 1, 2, 3]);
            assert_eq!(
                actual.palette,
                vec![[1, 2, 3], [1, 2, 3], [9, 8, 7], [6, 5, 4]]
            );
            assert_eq!(actual.transparency, Transparency::Index(1));
            assert_eq!(
                actual.rgba.data,
                vec![[1, 2, 3, 255], [1, 2, 3, 0], [9, 8, 7, 255], [6, 5, 4, 255]]
            );
            let sub = crop_image(&actual, [1, 0, 3, 1]).unwrap();
            assert_eq!(sub.palette, actual.palette);
            assert_eq!(sub.transparency, actual.transparency);
            assert_eq!(sub.indices.unwrap().data, vec![1, 2]);
        }
        let two = load_image(&png_bytes(
            2,
            1,
            png::ColorType::Indexed,
            png::BitDepth::One,
            Some(pal[..6].to_vec()),
            Some(vec![0]),
            &[0x40],
        ))
        .unwrap();
        assert_eq!(two.indices.unwrap().data, vec![0, 1]);
        assert_eq!(two.transparency, Transparency::Index(0));
        let alpha = load_image(&png_bytes(
            4,
            1,
            png::ColorType::Indexed,
            png::BitDepth::Two,
            Some(pal),
            Some(vec![0, 0, 127]),
            &[0x1b],
        ))
        .unwrap();
        assert_eq!(alpha.transparency, Transparency::Bytes(vec![0, 0, 127]));
        assert_eq!(
            alpha.rgba.data,
            vec![[1, 2, 3, 0], [1, 2, 3, 0], [9, 8, 7, 127], [6, 5, 4, 255]]
        );
        let gray = load_image(&png_bytes(
            4,
            1,
            png::ColorType::Grayscale,
            png::BitDepth::Two,
            None,
            Some(vec![0, 1]),
            &[0x1b],
        ))
        .unwrap();
        assert_eq!(gray.mode, Mode::L);
        assert_eq!(gray.transparency, Transparency::GrayKey(1));
        assert_eq!(
            gray.rgba.data,
            vec![
                [0, 0, 0, 255],
                [85, 85, 85, 255],
                [170, 170, 170, 255],
                [255, 255, 255, 255]
            ]
        );
        let gray8 = load_image(&png_bytes(
            2,
            1,
            png::ColorType::Grayscale,
            png::BitDepth::Eight,
            None,
            Some(vec![0, 1]),
            &[1, 255],
        ))
        .unwrap();
        assert_eq!(gray8.rgba.data, vec![[1, 1, 1, 0], [255, 255, 255, 255]]);
        let gray1 = load_image(&png_bytes(
            2,
            1,
            png::ColorType::Grayscale,
            png::BitDepth::One,
            None,
            Some(vec![0, 1]),
            &[0x40],
        ))
        .unwrap();
        assert_eq!(gray1.mode, Mode::Other);
        assert_eq!(gray1.transparency, Transparency::GrayKey(255));
        assert_eq!(gray1.rgba.data, vec![[0, 0, 0, 255], [255, 255, 255, 0]]);
        let gray16 = load_image(&png_bytes(
            2,
            1,
            png::ColorType::Grayscale,
            png::BitDepth::Sixteen,
            None,
            Some(vec![1, 35]),
            &[1, 35, 1, 36],
        ))
        .unwrap();
        assert_eq!(gray16.mode, Mode::Other);
        assert_eq!(gray16.transparency, Transparency::GrayKey(291));
        assert_eq!(gray16.rgba.data, vec![[255, 255, 255, 255]; 2]);
        let rgb = load_image(&png_bytes(
            2,
            1,
            png::ColorType::Rgb,
            png::BitDepth::Eight,
            None,
            Some(vec![0, 1, 0, 2, 0, 3]),
            &[1, 2, 3, 4, 5, 6],
        ))
        .unwrap();
        assert_eq!(rgb.mode, Mode::Rgb);
        assert_eq!(rgb.transparency, Transparency::RgbKey([1, 2, 3]));
        assert_eq!(rgb.rgba.data, vec![[1, 2, 3, 0], [4, 5, 6, 255]]);
        let rgb16 = load_image(&png_bytes(
            2,
            1,
            png::ColorType::Rgb,
            png::BitDepth::Sixteen,
            None,
            Some(vec![0, 18, 0, 52, 0, 86]),
            &[18, 0, 52, 0, 86, 0, 18, 99, 52, 87, 86, 13],
        ))
        .unwrap();
        assert_eq!(rgb16.mode, Mode::Rgb);
        assert_eq!(rgb16.transparency, Transparency::RgbKey([18, 52, 86]));
        assert_eq!(rgb16.rgba.data, vec![[18, 52, 86, 0]; 2]);
        let la = load_image(&png_bytes(
            2,
            1,
            png::ColorType::GrayscaleAlpha,
            png::BitDepth::Eight,
            None,
            None,
            &[18, 86, 171, 1],
        ))
        .unwrap();
        assert_eq!(la.mode, Mode::Other);
        assert_eq!(la.rgba.data, vec![[18, 18, 18, 86], [171, 171, 171, 1]]);
        let la16 = load_image(&png_bytes(
            2,
            1,
            png::ColorType::GrayscaleAlpha,
            png::BitDepth::Sixteen,
            None,
            None,
            &[18, 52, 86, 120, 171, 205, 1, 239],
        ))
        .unwrap();
        assert_eq!(la16.mode, Mode::Rgba);
        assert_eq!(la16.rgba.data, la.rgba.data);
    }
    fn bmp_bytes(
        w: u32,
        h: i32,
        bits: u16,
        compression: u32,
        palette: &[Rgb],
        raw: &[u8],
    ) -> Vec<u8> {
        let start = 54 + 4 * palette.len();
        let mut b = vec![0; start];
        b[0..2].copy_from_slice(b"BM");
        b[2..6].copy_from_slice(&((start + raw.len()) as u32).to_le_bytes());
        b[10..14].copy_from_slice(&(start as u32).to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&w.to_le_bytes());
        b[22..26].copy_from_slice(&h.to_le_bytes());
        b[26..28].copy_from_slice(&1u16.to_le_bytes());
        b[28..30].copy_from_slice(&bits.to_le_bytes());
        b[30..34].copy_from_slice(&compression.to_le_bytes());
        b[34..38].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        b[46..50].copy_from_slice(&(palette.len() as u32).to_le_bytes());
        for (p, c) in b[54..].chunks_exact_mut(4).zip(palette) {
            p.copy_from_slice(&[c[2], c[1], c[0], 0]);
        }
        b.extend(raw);
        b
    }
    #[test]
    fn legacy_bmp_physical_indices_rle_and_identity_gray() {
        let pal = [[1, 2, 3], [4, 5, 6], [1, 2, 3], [7, 8, 9]];
        for (bits, row) in [(4, vec![0x01, 0x23, 0, 0]), (8, vec![0, 1, 2, 3])] {
            let mut raw = vec![];
            raw.extend(&row);
            raw.extend(&row);
            let im = load_image(&bmp_bytes(4, 2, bits, 0, &pal, &raw)).unwrap();
            assert_eq!(im.mode, Mode::P);
            assert_eq!(im.palette, pal);
            assert_eq!(im.indices.unwrap().data, vec![0, 1, 2, 3, 0, 1, 2, 3]);
        }
        let bm1 = load_image(&bmp_bytes(2, 1, 1, 0, &pal[..2], &[0x40, 0, 0, 0])).unwrap();
        assert_eq!(bm1.mode, Mode::P);
        assert_eq!(bm1.indices.unwrap().data, vec![0, 1]);
        let bw = load_image(&bmp_bytes(
            2,
            1,
            1,
            0,
            &[[0; 3], [255; 3]],
            &[0x40, 0, 0, 0],
        ))
        .unwrap();
        assert_eq!(bw.mode, Mode::Other);
        assert_eq!(bw.rgba.data, vec![[0, 0, 0, 255], [255; 4]]);
        let gray = load_image(&bmp_bytes(
            4,
            1,
            8,
            0,
            &[[0; 3], [1; 3], [2; 3], [3; 3]],
            &[0, 1, 2, 3],
        ))
        .unwrap();
        assert_eq!(gray.mode, Mode::L);
        assert_eq!(
            gray.rgba.data,
            vec![
                [0, 0, 0, 255],
                [1, 1, 1, 255],
                [2, 2, 2, 255],
                [3, 3, 3, 255]
            ]
        );
        let rle8 = load_image(&bmp_bytes(
            4,
            2,
            8,
            1,
            &pal,
            &[0, 4, 3, 2, 1, 0, 0, 0, 0, 4, 0, 1, 2, 3, 0, 0, 0, 1],
        ))
        .unwrap();
        assert_eq!(rle8.indices.unwrap().data, vec![0, 1, 2, 3, 3, 2, 1, 0]);
        let rle4 = load_image(&bmp_bytes(
            4,
            2,
            4,
            2,
            &pal,
            &[0, 4, 0x32, 0x10, 0, 0, 0, 4, 0x01, 0x23, 0, 0, 0, 1],
        ))
        .unwrap();
        assert_eq!(rle4.indices.unwrap().data, vec![0, 1, 2, 3, 3, 2, 1, 0]);
        let rgb32 = load_image(&bmp_bytes(2, 1, 32, 0, &[], &[3, 2, 1, 0, 6, 5, 4, 17])).unwrap();
        assert_eq!(rgb32.mode, Mode::Rgb);
        assert_eq!(rgb32.rgba.data, vec![[1, 2, 3, 255], [4, 5, 6, 255]]);
    }
    #[test]
    fn legacy_xyz_original_palette_full_codes_and_trailing_data() {
        use std::io::Write;
        let mut bytes = b"XYZ1".to_vec();
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        let mut pal = vec![0u8; 768];
        pal[3..6].copy_from_slice(&[1, 2, 3]);
        pal[6..9].copy_from_slice(&[1, 2, 3]);
        enc.write_all(&pal).unwrap();
        enc.write_all(&[1, 2, 99]).unwrap();
        bytes.extend(enc.finish().unwrap());
        let im = load_image(&bytes).unwrap();
        assert_eq!(im.mode, Mode::P);
        assert_eq!(im.palette.len(), 256);
        assert_eq!(im.indices.unwrap().data, vec![1, 2]);
        assert_eq!(im.rgba.data, vec![[1, 2, 3, 255]; 2]);
        assert_eq!(im.transparency, Transparency::None);
    }

    fn decoded_receipt(im: &DecodedBitmap) -> Value {
        let rgba = im.rgba.data.iter().flatten().copied().collect::<Vec<_>>();
        let pal = im.palette.iter().flatten().copied().collect::<Vec<_>>();
        json!({"mode":im.mode,"width":im.rgba.width,"height":im.rgba.height,
            "rgba_sha256":sha(&rgba),"indices_sha256":im.indices.as_ref().map(|p|sha(&p.data)),
            "palette_sha256":sha(&pal),"palette_len":im.palette.len(),"transparency":im.transparency})
    }
    #[test]
    #[ignore = "private explicit same-source decoder and frame crop hash oracle; no source output"]
    fn actual_legacy_decoder_private_oracle() {
        let root = PathBuf::from(std::env::var("WINDY_LEGACY_SOURCE_ROOT").unwrap());
        let oracle: Value = serde_json::from_slice(
            &fs::read(std::env::var("WINDY_LEGACY_DECODER_ORACLE").unwrap()).unwrap(),
        )
        .unwrap();
        let mut images = 0;
        let mut crops = 0;
        let mut issues = vec![];
        for r in oracle["rows"].as_array().unwrap() {
            let key = r["key"].as_str().unwrap();
            let rel = std::path::Path::new(key);
            assert!(rel
                .components()
                .all(|x| matches!(x, std::path::Component::Normal(_))));
            let source = fs::read(root.join(rel)).unwrap();
            assert_eq!(sha(&source), r["sha256"]);
            let im = match load_image(&source) {
                Ok(v) => v,
                Err(e) => {
                    issues.push(format!("{key}: {e:#}"));
                    continue;
                }
            };
            let actual = decoded_receipt(&im);
            let compare = |got: Value, old: &Value| -> Vec<String> {
                got.as_object()
                    .unwrap()
                    .iter()
                    .filter(|(k, v)| &old[*k] != *v)
                    .map(|(k, v)| format!("{k}: old={} new={v}", old[k]))
                    .collect()
            };
            let diff = compare(actual, &r["decoded"]);
            if !diff.is_empty() {
                issues.push(format!("{key}: {}", diff.join(" | ")));
            }
            images += 1;
            for c in r["crops"].as_array().unwrap() {
                let rect: [usize; 4] = serde_json::from_value(c["rect"].clone()).unwrap();
                let crop = match crop_image(&im, rect) {
                    Ok(v) => v,
                    Err(e) => {
                        issues.push(format!("{key} frame {}: {e:#}", c["number"]));
                        continue;
                    }
                };
                let diff = compare(decoded_receipt(&crop), &c["decoded"]);
                if !diff.is_empty() && issues.len() < 100 {
                    issues.push(format!("{key} frame {}: {}", c["number"], diff.join(" | ")));
                }
                crops += 1;
            }
            assert_eq!(sha(&fs::read(root.join(rel)).unwrap()), r["sha256"]);
        }
        println!(
            "legacy decoded images {images}, raw actual frame crops {crops}, issues {} {:?}",
            issues.len(),
            issues.iter().take(25).collect::<Vec<_>>()
        );
        assert_eq!((images, crops), (2353, 4619));
        assert!(issues.is_empty());
    }
}
