//! Direct transcription of f788 picture/bitmap.py `_indexed`, `_shift_ink`,
//! `_cast_shadow`, `_rgb565` and recognition.py `raster`, `transparency_mask`.
use super::types::*;
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Original `_indexed`: keep P aliases, otherwise use the lexicographically
/// sorted unique RGBA colors (NumPy unique axis=0), never quantize >256.
pub(crate) fn indexed(image: &DecodedBitmap) -> Result<Option<Raster>> {
    if image.mode == Mode::P {
        let data = image
            .indices
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("legacy P image without original palette indices"))?;
        ensure!(
            data.width == image.rgba.width && data.height == image.rgba.height,
            "palette shape differs"
        );
        ensure!(
            image.palette.len() <= 256
                && data
                    .data
                    .iter()
                    .all(|&i| usize::from(i) < image.palette.len()),
            "undefined palette index"
        );
        return Ok(Some(Raster {
            pixels: data.clone(),
            palette: image.palette.clone(),
            scale: 1,
            transparency: image.transparency.clone(),
            source_mode: image.mode,
        }));
    }
    if !matches!(image.mode, Mode::Rgb | Mode::L | Mode::Rgba) {
        return Ok(None);
    }
    let mut colors = BTreeSet::new();
    for &rgba in &image.rgba.data {
        colors.insert(rgba);
        if colors.len() > 256 {
            return Ok(None);
        }
    }
    let sorted = colors.into_iter().collect::<Vec<_>>();
    let lookup = sorted
        .iter()
        .enumerate()
        .map(|(i, &c)| (c, i as u8))
        .collect::<BTreeMap<_, _>>();
    let values = image.rgba.data.iter().map(|c| lookup[c]).collect();
    let transparency = if image.mode == Mode::Rgba {
        Transparency::Bytes(sorted.iter().map(|c| c[3]).collect())
    } else {
        Transparency::None
    };
    Ok(Some(Raster {
        pixels: Matrix::new(image.rgba.width, image.rgba.height, values)?,
        palette: sorted.iter().map(|c| [c[0], c[1], c[2]]).collect(),
        scale: 1,
        transparency,
        source_mode: image.mode,
    }))
}
/// Original `recognition.raster`: after native index projection, test all
/// 2x2 cells for exact *index* equality; only whole images may downsample.
pub(crate) fn raster(image: &DecodedBitmap, whole: bool) -> Result<Option<Raster>> {
    let Some(mut r) = indexed(image)? else {
        return Ok(None);
    };
    let p = &r.pixels;
    if whole
        && p.width % 2 == 0
        && p.height % 2 == 0
        && (0..p.height).step_by(2).all(|y| {
            (0..p.width).step_by(2).all(|x| {
                p[(y, x)] == p[(y + 1, x)]
                    && p[(y, x)] == p[(y, x + 1)]
                    && p[(y, x)] == p[(y + 1, x + 1)]
            })
        })
    {
        r.pixels = Matrix::new(
            p.width / 2,
            p.height / 2,
            (0..p.height)
                .step_by(2)
                .flat_map(|y| (0..p.width).step_by(2).map(move |x| p[(y, x)]))
                .collect(),
        )?;
        r.scale = 2;
    }
    Ok(Some(r))
}
/// Original recognition-layer alpha policy, not writeback alpha handling.
pub(crate) fn transparency_mask(t: &Transparency, mode: Mode) -> [bool; 256] {
    let mut alpha = [false; 256];
    match t {
        Transparency::Index(i) if mode != Mode::P || *i == 0 => alpha[*i as usize] = true,
        Transparency::Bytes(bytes) => {
            for (i, &v) in bytes.iter().take(256).enumerate() {
                alpha[i] = v != 255;
            }
        }
        _ => {}
    }
    alpha
}
pub(crate) fn shift_ink(ink: &Matrix<bool>) -> Matrix<bool> {
    let mut out = Matrix::filled(ink.width, ink.height, false);
    for y in 1..ink.height {
        for x in 1..ink.width {
            out[(y, x)] = ink[(y - 1, x - 1)];
        }
    }
    out
}
pub(crate) fn cast_shadow(ink: &Matrix<bool>) -> Matrix<bool> {
    let mut out = shift_ink(ink);
    for (a, &b) in out.data.iter_mut().zip(&ink.data) {
        *a &= !b;
    }
    out
}
pub(crate) fn rgb565(rgb: Rgb) -> Rgb {
    let bits = [5, 6, 5];
    let mut out = [0; 3];
    for i in 0..3 {
        let v = rgb[i] >> (8 - bits[i]);
        out[i] = (v << (8 - bits[i])) | (v >> (2 * bits[i] - 8));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_index_projection_keeps_original_alias_and_exact_scale() {
        let p = DecodedBitmap {
            mode: Mode::P,
            rgba: Matrix::filled(4, 2, [10, 20, 30, 255]),
            indices: Some(Matrix::new(4, 2, vec![0, 0, 1, 1, 0, 0, 1, 1]).unwrap()),
            palette: vec![[10, 20, 30], [10, 20, 30]],
            transparency: Transparency::Index(1),
        };
        let r = raster(&p, true).unwrap().unwrap();
        assert_eq!(
            (r.pixels.width, r.pixels.height, r.scale, r.pixels.data),
            (2, 1, 2, vec![0, 1])
        );
        assert!(!transparency_mask(&r.transparency, r.source_mode)[1]);
        assert_eq!(raster(&p, false).unwrap().unwrap().scale, 1);
        let mut alias = p;
        alias.indices.as_mut().unwrap().data[7] = 0;
        assert_eq!(raster(&alias, true).unwrap().unwrap().scale, 1);
        let rgb = DecodedBitmap {
            mode: Mode::Rgba,
            rgba: Matrix::new(
                4,
                1,
                vec![[8, 2, 9, 255], [1, 2, 3, 0], [8, 2, 9, 0], [1, 2, 3, 0]],
            )
            .unwrap(),
            indices: None,
            palette: vec![],
            transparency: Transparency::None,
        };
        let r = indexed(&rgb).unwrap().unwrap();
        assert_eq!(r.pixels.data, vec![2, 0, 1, 0]);
        assert_eq!(r.palette, vec![[1, 2, 3], [8, 2, 9], [8, 2, 9]]);
        assert_eq!(r.transparency, Transparency::Bytes(vec![0, 0, 255]));
        let many = DecodedBitmap {
            mode: Mode::Rgba,
            rgba: Matrix::new(
                257,
                1,
                (0..257)
                    .map(|v| [v as u8, (v >> 8) as u8, 0, 255])
                    .collect(),
            )
            .unwrap(),
            indices: None,
            palette: vec![],
            transparency: Transparency::None,
        };
        assert!(indexed(&many).unwrap().is_none());
    }
}

#[cfg(test)]
#[test]
#[ignore = "explicit actual old f788 projection oracle, not native decoder equivalence"]
fn old_f788_actual_projection_oracle() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use flate2::read::ZlibDecoder;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Read};
    let sha = |v: &[u8]| format!("{:x}", Sha256::digest(v));
    let unpack = |v: &Value| {
        let raw = STANDARD.decode(v.as_str().unwrap()).unwrap();
        let mut out = vec![];
        ZlibDecoder::new(raw.as_slice())
            .read_to_end(&mut out)
            .unwrap();
        out
    };
    let path = std::env::var_os("WINDY_F788_RASTER_ORACLE").expect("explicit old projection input");
    let mut cases = 0;
    for row in BufReader::new(std::fs::File::open(path).unwrap()).lines() {
        let v: Value = serde_json::from_str(&row.unwrap()).unwrap();
        let w = v["width"].as_u64().unwrap() as usize;
        let h = v["height"].as_u64().unwrap() as usize;
        let decoded = DecodedBitmap {
            mode: serde_json::from_value(v["mode"].clone()).unwrap(),
            rgba: Matrix::new(
                w,
                h,
                unpack(&v["rgba"])
                    .chunks_exact(4)
                    .map(|p| p.try_into().unwrap())
                    .collect(),
            )
            .unwrap(),
            indices: if v["indices"].is_null() {
                None
            } else {
                Some(Matrix::new(w, h, unpack(&v["indices"])).unwrap())
            },
            palette: serde_json::from_value(v["palette"].clone()).unwrap(),
            transparency: serde_json::from_value(v["transparency"].clone()).unwrap(),
        };
        for (key, whole) in [("whole", true), ("sheet", false)] {
            let actual = raster(&decoded, whole).unwrap();
            let actual=actual.map(|r| json!({"width":r.pixels.width,"height":r.pixels.height,"scale":r.scale,
                "pixels_sha256":sha(&r.pixels.data),"palette_sha256":sha(r.palette.as_flattened()),
                "transparency":r.transparency,
                "alpha_sha256":sha(&transparency_mask(&r.transparency,r.source_mode).map(u8::from))})).unwrap_or(Value::Null);
            assert_eq!(
                actual, v[key],
                "old f788 {key} projection differs for source {}",
                v["source_sha256"]
            );
        }
        cases += 1;
    }
    assert!(cases > 0);
    println!("{cases} original decoded sources, both whole and sheet projection exact");
}
