//! Direct f788 recognition.py `_trailing_cast` and `_region`.
//! Fresh internal row serialization; the old saved layout is not an input.
use super::{
    background::same_tone,
    style::{styled_text, StyleSample},
    types::*,
};
use flate2::{write::ZlibEncoder, Compression};
use serde_json::{json, Value};
use std::io::Write;

pub(crate) fn pack_pixels(data: &[u8]) -> Option<String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).ok()?;
    Some(
        encoder
            .finish()
            .ok()?
            .into_iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}
pub(crate) fn pack_mask(data: &[bool]) -> Option<String> {
    let mut bytes = vec![0u8; data.len().div_ceil(8)];
    for (i, &v) in data.iter().enumerate() {
        if v {
            bytes[i / 8] |= 1 << (7 - i % 8);
        }
    }
    pack_pixels(&bytes)
}

/// f788 `_trailing_cast`: cover exactly the source bottom row's shadow,
/// including any old recorded last-row stroke from a cropped glyph.
pub(crate) fn trailing_cast(
    line: &Line,
    x: i32,
    bottom: i32,
    last: &[bool],
    paper: &[u8],
    outside: &[u8],
    shade: u8,
) -> Option<Vec<bool>> {
    if paper.is_empty()
        || last.len() != paper.len()
        || outside.len() != paper.len()
        || paper.iter().any(|&v| v != paper[0])
        || paper[0] == shade
        || !outside.contains(&shade)
    {
        return None;
    }
    let mut cast = vec![false; last.len()];
    cast[1..].copy_from_slice(&last[..last.len() - 1]);
    for c in &line.letters {
        if !c.variant.cropped_bottom.is_empty() && line.top + c.dy + line.size as i32 == bottom {
            // Python slicing clips on the positive endpoint; the port's
            // physical field bounds retain the same actual source width.
            let clip = |v: i32| {
                if v < 0 {
                    (v + cast.len() as i32).max(0) as usize
                } else {
                    (v as usize).min(cast.len())
                }
            };
            let start = clip(c.hit.left - x + 1);
            let stop = clip(c.hit.right - x + 1);
            let n = stop.saturating_sub(start);
            if n > c.variant.cropped_bottom.len() {
                return None;
            }
            for j in 0..n {
                cast[start + j] |= c.variant.cropped_bottom[j] != 0;
            }
        }
    }
    cast.iter()
        .zip(outside)
        .all(|(&on, &src)| src == if on { shade } else { paper[0] })
        .then_some(cast)
}
fn within(p: &Matrix<u8>, b: Bounds) -> bool {
    b[0] >= 0
        && b[1] >= 0
        && b[2] > b[0]
        && b[3] > b[1]
        && b[2] as usize <= p.width
        && b[3] as usize <= p.height
}

pub(crate) fn region(
    parts: &[ProvedRow],
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    tables: &SystemTables,
    align: &str,
    pitch: i32,
) -> Option<Value> {
    let mut x = parts.iter().map(|p| p.bounds[0]).min()?;
    let mut right = parts.iter().map(|p| p.bounds[2]).max()?;
    if align == "center" {
        x = x.min(pixels.width as i32 - right);
        right = pixels.width as i32 - x;
    }
    let y = parts.first()?.bounds[1];
    let mut bottom = parts.last()?.bounds[3];
    let mut placement = [x, y, right, bottom];
    if !within(pixels, placement) {
        return None;
    }
    let size = parts[0].line.size;
    let first = &parts[0].plate;
    let width = (right - x) as usize;
    let mut height = (bottom - y) as usize;
    let mut source = pixels.crop(placement);
    let mut ink = Matrix::filled(width, parts.len() * 16, false);
    let mut shadow = Matrix::filled(width, parts.len() * 16, false);
    let mut base = source.clone();
    let (mut baselines, mut samples, mut advances, mut offsets, mut sprites) =
        (vec![], vec![], vec![], vec![], vec![]);
    for (i, part) in parts.iter().enumerate() {
        let line = &part.line;
        let [l, t, r, mut b] = part.bounds;
        let plate = &part.plate;
        if line.size != size
            || plate.shade != first.shade
            || plate.inner_shadow != first.inner_shadow
            || plate.outline != first.outline
            || plate.source_only != first.source_only
            || (!plate.protected.is_empty() && parts.len() > 1)
        {
            return None;
        }
        if !within(pixels, part.bounds) || l < x || r > right || t < y || b > bottom || b - t > 16 {
            return None;
        }
        let left = (l - x) as usize;
        let stop = (r - x) as usize;
        let top = (t - y) as usize;
        let high = (b - t) as usize;
        if part.ink.width != stop - left
            || part.ink.height != high
            || plate.shadow.width != stop - left
            || plate.shadow.height != high
            || plate.pixels.width != stop - left
            || plate.pixels.height != high
        {
            return None;
        }
        baselines.push(t - y);
        if parts.len() > 1 {
            // NumPy broadcasts the first/last paper column down EACH row.
            for dy in 0..high {
                if !same_tone(
                    &base.row(top + dy)[..left],
                    &[plate.pixels[(dy, 0)]],
                    palette,
                ) || !same_tone(
                    &base.row(top + dy)[stop..],
                    &[plate.pixels[(dy, stop - left - 1)]],
                    palette,
                ) {
                    return None;
                }
            }
        }
        let slot = i * 16;
        let end_slot = slot + high;
        for dy in 0..high {
            ink.row_mut(slot + dy)[left..stop].copy_from_slice(part.ink.row(dy));
            shadow.row_mut(slot + dy)[left..stop].copy_from_slice(plate.shadow.row(dy));
            base.row_mut(top + dy)[left..stop].copy_from_slice(plate.pixels.row(dy));
        }
        let next_top = parts
            .get(i + 1)
            .map_or(pixels.height as i32, |p| p.bounds[1]);
        if let Some(shade) = plate.shade {
            if plate.outline == 0 && !plate.source_only && b < next_top && b - t < pitch {
                if let Some(cast) = trailing_cast(
                    line,
                    x,
                    b,
                    ink.row(end_slot - 1),
                    base.row((b - y - 1) as usize),
                    &pixels.row(b as usize)[x as usize..right as usize],
                    shade,
                ) {
                    // A 16-row tile's following row must still be representable.
                    if end_slot >= shadow.height {
                        return None;
                    }
                    shadow.row_mut(end_slot).copy_from_slice(&cast);
                    if b == bottom {
                        bottom += 1;
                        height += 1;
                        source = pixels.crop([x, y, right, bottom]);
                        let row = base.row(base.height - 1).to_vec();
                        base.data.extend(row);
                        base.height += 1;
                    } else {
                        let old = base.row((b - y - 1) as usize).to_vec();
                        base.row_mut((b - y) as usize).copy_from_slice(&old);
                    }
                    b += 1;
                }
            }
        }
        if let Some(next) = parts.get(i + 1) {
            for py in (b - y) as usize..(next.bounds[1] - y) as usize {
                let row = source.row(py);
                if !same_tone(row, &[row[0]], palette) {
                    return None;
                }
            }
        }
        offsets.push(left);
        let mut starts = vec![0];
        starts.extend(
            line.letters
                .windows(2)
                .map(|p| p[1].origin().max(p[0].hit.right) - x),
        );
        starts.push(stop as i32);
        if starts.windows(2).any(|p| p[0] > p[1]) || starts.last().copied() != Some(stop as i32) {
            return None;
        }
        advances.push(
            starts
                .windows(2)
                .map(|p| (p[1] - p[0]) as usize)
                .collect::<Vec<_>>(),
        );
        for (letter, s) in line.letters.iter().zip(starts.windows(2)) {
            let (start, end) = (s[0] as usize, s[1] as usize);
            if letter.variant.ch == '\u{fffc}' {
                sprites.push(if parts.len() == 1 {
                    json!([start, end - start])
                } else {
                    json!([start, end - start, i])
                });
                continue;
            }
            let (mut yy, mut xx, mut colors) = (vec![], vec![], vec![]);
            for dy in 0..high {
                for cx in start..end {
                    if ink[(slot + dy, cx)] {
                        yy.push(dy);
                        xx.push(cx - start);
                        colors.push(*palette.get(source[(top + dy, cx)] as usize)?);
                    }
                }
            }
            if !yy.is_empty() {
                samples.push(StyleSample {
                    line: i,
                    start,
                    yy,
                    xx,
                    colors,
                });
            }
        }
    }
    let lines = parts.iter().map(|p| p.line.clone()).collect::<Vec<_>>();
    let (lines, atlas, custom) = styled_text(&lines, &samples, &advances, tables);
    let bounds = [x, y, right, bottom];
    let indices = baselines
        .iter()
        .flat_map(|&start| (0..16).map(move |j| ((start + j) as usize).min(height - 1)))
        .collect::<Vec<_>>();
    let mut ink_palette = vec![];
    let mut background = Vec::with_capacity(ink.len());
    let mut shadow_palette = vec![];
    for (iy, &py) in indices.iter().enumerate() {
        for cx in 0..width {
            background.push(base[(py, cx)]);
            if ink[(iy, cx)] {
                ink_palette.push(source[(py, cx)]);
            }
            if shadow[(iy, cx)] {
                shadow_palette.push(source[(py, cx)]);
            }
        }
    }
    let mut row = json!({"x":x,"y":y,"width":width,"height":height,"kind":"fixed","text":lines.join("\n"),"advances":advances,"ink":pack_mask(&ink.data)?,"ink_palette":pack_pixels(&ink_palette)?,"atlas":atlas,"styles":custom,"background":pack_pixels(&background)?,"shadow":first.shade,"limits":bounds,"placement":{"align":align,"bounds":placement}});
    if pitch != 16 {
        row["row_pitch"] = json!(pitch);
    }
    if parts.len() == 1 && size == 10 {
        let line = &parts[0].line;
        placement[1] += line.bounds()?[3] - line.top - size as i32;
        row["placement"]["bounds"] = json!(placement);
    }
    if parts.len() == 1 && parts[0].line.strip {
        row["slot_width"] = json!(parts[0].line.column_end? - x);
    } else if parts.len() == 1 && parts[0].line.column_end.is_some() {
        row["preserve_right_margin"] = json!(true);
    }
    if baselines
        .iter()
        .enumerate()
        .any(|(i, &start)| start != i as i32 * pitch)
    {
        row["source_baselines"] = json!(baselines);
        row["source_background"] = json!(pack_pixels(&base.data)?);
    }
    if align == "left" && offsets.iter().any(|&v| v != 0) {
        row["placement"]["row_indents"] = json!(offsets);
    }
    if !first.protected.is_empty() {
        row["preserved_pixels"] = json!(first.protected);
    }
    if parts.iter().any(|p| p.plate.sampled_repeat) {
        row["sampled_repeat"] = json!(true);
    }
    if let Some(shade) = first.shade {
        row["source_shadow"] = json!(pack_mask(&shadow.data)?);
        if first.source_only {
            row["source_shadow_only"] = json!(true);
        }
        if shadow_palette.iter().any(|&v| v != shade) {
            row["source_shadow_colors"] = json!(pack_pixels(&shadow_palette)?);
        }
    }
    if first.outline != 0 {
        row["outline"] = json!(first.outline);
        if let Some(inner) = first.inner_shadow {
            row["inner_shadow"] = json!(inner);
        }
    }
    if !sprites.is_empty() {
        row["inline_art"] = json!(sprites);
    } else {
        let mut anchored = parts
            .iter()
            .flat_map(|p| p.line.letters.iter())
            .filter(|c| c.hit.shape.anchor)
            .peekable();
        if anchored.peek().is_some() && anchored.all(|c| c.variant.bold) {
            row["bold"] = json!(true);
        }
    }
    if size != 12 {
        row["font_size"] = json!(size);
    }
    if atlas.is_none() && custom.len() == 1 {
        row["source_default_style"] = json!(custom.first()?.0);
    }
    Some(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};
    use flate2::read::ZlibDecoder;
    use serde::de::DeserializeOwned;
    use std::{io::Read, sync::Arc};
    fn get<T: DeserializeOwned>(v: &Value) -> T {
        serde_json::from_value(v.clone()).unwrap()
    }
    fn variant(v: &Value) -> Variant {
        Variant {
            face: get(&v["face"]),
            ch: get(&v["ch"]),
            bearing: get(&v["bearing"]),
            advance: get(&v["advance"]),
            bold: get(&v["bold"]),
            cropped_bottom: get(&v["cropped_bottom"]),
            missing_column: get(&v["missing_column"]),
        }
    }
    fn line(v: &Value) -> Line {
        Line {
            top: get(&v["top"]),
            size: get(&v["size"]),
            column_end: get(&v["column_end"]),
            column_start: get(&v["column_start"]),
            strip: get(&v["strip"]),
            letters: v["letters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| {
                    let h = &l["hit"];
                    let s = &h["shape"];
                    Letter {
                        hit: Hit {
                            left: get(&h["left"]),
                            right: get(&h["right"]),
                            shape: Arc::new(Shape {
                                height: get(&s["height"]),
                                columns: get(&s["columns"]),
                                variants: s["variants"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .map(variant)
                                    .collect(),
                                area: get(&s["area"]),
                                anchor: get(&s["anchor"]),
                                clipped: get(&s["clipped"]),
                            }),
                        },
                        variant: variant(&l["variant"]),
                        dy: get(&l["dy"]),
                    }
                })
                .collect(),
        }
    }
    fn normalize(mut v: Value) -> Value {
        for key in [
            "ink",
            "ink_palette",
            "background",
            "source_shadow",
            "source_shadow_colors",
            "source_background",
        ] {
            if let Some(s) = v.get(key).and_then(Value::as_str) {
                let bytes = s
                    .as_bytes()
                    .chunks_exact(2)
                    .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
                    .collect::<Vec<_>>();
                let mut decoded = vec![];
                ZlibDecoder::new(bytes.as_slice())
                    .read_to_end(&mut decoded)
                    .unwrap();
                v[key] = json!(decoded
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>());
            }
        }
        v
    }
    fn synthetic_line(
        y: i32,
        h: usize,
        x: i32,
        text: &str,
        bold: bool,
        strip: bool,
        columns: &[u16],
        dy: i32,
        cropped: &[u8],
    ) -> Line {
        Line {
            top: y,
            size: h,
            column_end: strip.then_some(x + 33),
            column_start: 0,
            strip,
            letters: text
                .chars()
                .enumerate()
                .map(|(i, ch)| {
                    let variant = Variant {
                        face: 0,
                        ch,
                        bearing: 0,
                        advance: 5,
                        bold,
                        cropped_bottom: if i == 0 { cropped.to_vec() } else { vec![] },
                        missing_column: 0,
                    };
                    let left = x + i as i32 * 5;
                    Letter {
                        hit: Hit {
                            left,
                            right: left + columns.len() as i32,
                            shape: Arc::new(Shape {
                                height: (h as i32 + dy) as usize,
                                columns: columns.iter().flat_map(|v| v.to_le_bytes()).collect(),
                                variants: vec![variant.clone()],
                                area: columns.iter().map(|v| v.count_ones() as usize).sum(),
                                anchor: true,
                                clipped: false,
                            }),
                        },
                        variant,
                        dy,
                    }
                })
                .collect(),
        }
    }
    fn synthetic_part(
        pixels: &mut Matrix<u8>,
        line: Line,
        bounds: Bounds,
        shade: Option<u8>,
        outline: usize,
        protected: Vec<(usize, usize)>,
        source_only: bool,
        sampled_repeat: bool,
        inner_shadow: Option<u8>,
        spill: bool,
    ) -> ProvedRow {
        let [x, y, r, b] = bounds;
        let mut ink = Matrix::filled((r - x) as usize, (b - y) as usize, false);
        for c in &line.letters {
            let mask = c.hit.shape.mask();
            for (my, mx) in mask.coords() {
                let (ty, tx) = ((c.dy as usize + my), (c.hit.left - x) as usize + mx);
                if ty < ink.height && tx < ink.width && mask[(my, mx)] {
                    ink[(ty, tx)] = true;
                }
            }
        }
        let shadow = if shade.is_some() {
            super::super::bitmap::cast_shadow(&ink)
        } else {
            Matrix::filled(ink.width, ink.height, false)
        };
        let base = pixels.crop(bounds);
        for (ty, tx) in ink.coords() {
            let p = ((y as usize) + ty, (x as usize) + tx);
            if ink[(ty, tx)] {
                pixels[p] = 1;
            }
            if shadow[(ty, tx)] {
                pixels[p] = shade.unwrap();
            }
        }
        if spill {
            for j in 0..ink.width {
                pixels[(b as usize, x as usize + j)] = if j > 0 && ink[(ink.height - 1, j - 1)] {
                    shade.unwrap()
                } else {
                    base[(base.height - 1, j)]
                };
            }
        }
        ProvedRow {
            line,
            bounds,
            ink,
            plate: Plate {
                pixels: base,
                shade,
                shadow,
                outline,
                protected,
                source_only,
                sampled_repeat,
                inner_shadow,
            },
        }
    }
    #[test]
    fn original_f788_synthetic_region_fixed_oracle() {
        // All source matrices below are independently generated; the frozen
        // expectation was calculated by actual old f788 _region. Packed zlib
        // streams are compared by their decoded bytes, not compressor choice.
        use sha2::{Digest, Sha256};
        let palette = [
            [20, 40, 60],
            [240, 226, 220],
            [8, 8, 8],
            [45, 67, 89],
            [60, 80, 70],
            [8, 9, 10],
            [90, 20, 40],
            [25, 44, 65],
        ];
        let mut all = vec![];
        for k in 0..18 {
            let mut pixels = Matrix::filled(70, 58, 0u8);
            let mut pitch = 16;
            let (h, y, x) = (
                if k == 2 {
                    10
                } else if k == 6 {
                    8
                } else {
                    12
                },
                4,
                5,
            );
            let cols = if k == 1 {
                [5, 38, 17, (1 << (h - 1)) | 4]
            } else {
                [5, 38, 17, 72]
            };
            let line = synthetic_line(
                y,
                h,
                x,
                if k == 4 { "文\u{fffc}字" } else { "文字" },
                k == 3,
                k == 5,
                &cols,
                if k == 2 { 1 } else { 0 },
                if k == 1 { &[0, 0, 0, 1] } else { &[] },
            );
            let mut parts = vec![synthetic_part(
                &mut pixels,
                line,
                [x, y, x + 12, y + h as i32 + if k == 2 { 2 } else { 0 }],
                (k != 6).then_some(2),
                if k == 7 { 4 } else { 0 },
                if k == 8 { vec![(1, 2)] } else { vec![] },
                k == 9,
                k == 10,
                (k == 7).then_some(2),
                k == 1,
            )];
            if (11..=16).contains(&k) {
                pitch = 14;
                let y2 = if k == 11 { 19 } else { 17 };
                let x2 = 7;
                let line =
                    synthetic_line(y2, 12, x2, "確認", false, false, &[5, 38, 17, 72], 0, &[]);
                parts.push(synthetic_part(
                    &mut pixels,
                    line,
                    [x2, y2, x2 + 12, y2 + 12],
                    Some(if k == 13 { 5 } else { 2 }),
                    0,
                    if k == 14 { vec![(0, 0)] } else { vec![] },
                    false,
                    false,
                    None,
                    false,
                ));
                if k == 12 {
                    pixels[(16, 10)] = 1;
                }
                if k == 15 {
                    pixels[(4, 18)] = 1;
                }
                if k == 16 {
                    pixels[(17, 5)] = 7;
                }
            }
            if k == 17 {
                let b = parts[0].bounds;
                for (py, px) in parts[0].plate.shadow.coords() {
                    if parts[0].plate.shadow[(py, px)] {
                        pixels[(b[1] as usize + py, b[0] as usize + px)] = 5;
                    }
                }
            }
            let actual = region(
                &parts,
                &pixels,
                &palette,
                &SystemTables::default(),
                if k == 0 { "center" } else { "left" },
                pitch,
            )
            .map(normalize)
            .unwrap_or(Value::Null);
            assert_eq!(actual.is_null(), (12..=15).contains(&k), "case {k}");
            all.push(actual);
        }
        fn canonical(v: &mut Value) {
            match v {
                Value::Array(a) => a.iter_mut().for_each(canonical),
                Value::Object(o) => {
                    for a in o.values_mut() {
                        canonical(a);
                    }
                    o.sort_keys();
                }
                _ => {}
            }
        }
        let mut value = json!(all);
        canonical(&mut value);
        assert_eq!(
            format!("{:x}", Sha256::digest(serde_json::to_vec(&value).unwrap())),
            "dacad9a444680e84e2b45c7e9848b5e7048ae46eebfe8ea1d654829f915321ad"
        );
    }
    #[test]
    #[ignore = "requires fixed original f788 source-layer stage oracle"]
    fn original_f788_region_fields_and_sources() -> Result<()> {
        let input =
            std::env::var_os("WINDY_LEGACY_REGION_ORACLE").context("original old oracle")?;
        let all = get::<Vec<Value>>(&serde_json::from_slice(&std::fs::read(input)?)?);
        for c in all {
            let parts = c["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| ProvedRow {
                    line: line(&p["line"]),
                    bounds: get(&p["bounds"]),
                    ink: get(&p["ink"]),
                    plate: get(&p["plate"]),
                })
                .collect::<Vec<_>>();
            let table = SystemTables {
                atlases: get(&c["tables"]),
                windows: vec![],
            };
            let raw = region(
                &parts,
                &get(&c["pixels"]),
                &get::<Vec<Rgb>>(&c["palette"]),
                &table,
                c["align"].as_str().unwrap(),
                get(&c["pitch"]),
            );
            let actual = raw.map(normalize).unwrap_or(Value::Null);
            if actual != c["expected"] {
                for k in actual
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k)
                    .chain(
                        c["expected"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(k, _)| k),
                    )
                {
                    if actual[k] != c["expected"][k] {
                        eprintln!(
                            "{} {k} differs actual={} expected={}",
                            c["name"],
                            actual[k].to_string().chars().take(140).collect::<String>(),
                            c["expected"][k]
                                .to_string()
                                .chars()
                                .take(140)
                                .collect::<String>()
                        );
                    }
                }
            }
            assert_eq!(
                actual, c["expected"],
                "{} source row from original f788",
                c["name"]
            );
            println!("F788_REGION {} accepted={}", c["name"], !actual.is_null());
        }
        Ok(())
    }
}
