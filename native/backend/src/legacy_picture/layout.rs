//! f788 picture/layout.py fresh source measurement and classification.
//! Old saved layout/decisions are not used. Every image is supplied by the
//! current source reader (or its revalidated originals), never inferred from
//! prior layout evidence.
use super::{bitmap, types::*};
use anyhow::{ensure, Context, Result};
use flate2::read::ZlibDecoder;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::LazyLock,
};

fn number(v: &Value) -> Result<i32> {
    Ok(i32::try_from(
        v.as_i64().context("missing original layout number")?,
    )?)
}
fn natural(v: &Value) -> Result<usize> {
    Ok(usize::try_from(
        v.as_u64().context("missing original layout dimension")?,
    )?)
}
fn bounds(v: &Value) -> Result<Bounds> {
    ensure!(
        v.as_array().is_some_and(|a| a.len() == 4),
        "missing original layout bounds"
    );
    Ok([
        number(&v[0])?,
        number(&v[1])?,
        number(&v[2])?,
        number(&v[3])?,
    ])
}
fn xywh(r: &Value) -> Result<Bounds> {
    Ok([
        number(&r["x"])?,
        number(&r["y"])?,
        number(&r["width"])?,
        number(&r["height"])?,
    ])
}
fn positive_grid(r: &Value) -> Result<(usize, usize)> {
    let g = if let Some(g) = r.get("grid") {
        (natural(&g[0])?, natural(&g[1])?)
    } else {
        (1, 1)
    };
    ensure!(g.0 > 0 && g.1 > 0, "zero grid");
    Ok(g)
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|n| n != 0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn read_hex(v: &Value) -> Result<Vec<u8>> {
    let s = v.as_str().context("missing original pixel stream")?;
    ensure!(
        s.is_ascii() && s.len() % 2 == 0,
        "invalid original pixel stream"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?))
        .collect()
}
pub(crate) fn unpack_pixels(v: &Value) -> Result<Vec<u8>> {
    let bytes = read_hex(v)?;
    let mut decoded = vec![];
    ZlibDecoder::new(bytes.as_slice())
        .take(128 * 1024 * 1024 + 1)
        .read_to_end(&mut decoded)?;
    ensure!(
        decoded.len() <= 128 * 1024 * 1024,
        "original pixel stream too large"
    );
    Ok(decoded)
}
pub(crate) fn unpack_mask(v: &Value, count: Option<usize>) -> Result<Vec<bool>> {
    let raw = unpack_pixels(v)?;
    let size = count.unwrap_or(raw.len() * 8);
    ensure!(
        size <= raw.len() * 8,
        "original pixel mask shorter than requested"
    );
    Ok((0..size)
        .map(|i| raw[i / 8] & (1 << (7 - i % 8)) != 0)
        .collect())
}
/// f788 bitmap._source_paper: 16-row stored line slots mapped back to the
/// physical source rectangle, with the original irregular-baseline override.
pub(crate) fn source_paper(region: &Value) -> Result<Matrix<u8>> {
    let h = natural(&region["height"])?;
    ensure!(h > 0, "zero source paper height");
    if truthy(&region["source_baselines"]) {
        let data = unpack_pixels(&region["source_background"])?;
        ensure!(data.len() % h == 0, "source paper shape");
        return Matrix::new(data.len() / h, h, data);
    }
    let pitch = region
        .get("row_pitch")
        .map(natural)
        .transpose()?
        .unwrap_or(16);
    let rows = region["advances"]
        .as_array()
        .context("missing original advances")?
        .len();
    ensure!(rows > 0, "empty original advances");
    let data = unpack_pixels(&region["background"])?;
    let per16 = rows.checked_mul(16).context("source paper extent")?;
    ensure!(data.len() % per16 == 0, "source tile shape");
    let w = data.len() / per16;
    if pitch == 16 {
        let mut data = data;
        data.truncate(h * w);
        return Matrix::new(w, data.len() / w.max(1), data);
    }
    let mut mapped = vec![];
    for i in 0..rows {
        let n = if i + 1 == rows { 16 } else { pitch.min(16) };
        mapped.extend_from_slice(&data[i * 16 * w..(i * 16 + n) * w]);
    }
    mapped.truncate(h * w);
    Matrix::new(w, mapped.len() / w.max(1), mapped)
}
pub(crate) type StyledLines = Vec<Vec<(char, String)>>;
/// f788 bitmap._styled_lines. Preserve codepoint sequence and original colour
/// state across line breaks; two backslashes are a literal source backslash.
pub(crate) fn styled_lines(text: &str, initial: &str) -> Result<StyledLines> {
    static COLOR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]").unwrap());
    let mut active = initial.to_string();
    let mut lines = vec![];
    for line in text.split('\n') {
        let mut rest = line;
        let mut chars = vec![];
        while !rest.is_empty() {
            if let Some(m) = COLOR.captures(rest) {
                active = m[1].to_ascii_uppercase();
                rest = &rest[m.get(0).unwrap().end()..];
            } else if rest.starts_with("\\\\") {
                chars.push(('\\', active.clone()));
                rest = &rest[2..];
            } else if rest
                .as_bytes()
                .get(..3)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"\\C["))
            {
                anyhow::bail!("Invalid PictureText colour at {rest}");
            } else {
                let c = rest.chars().next().unwrap();
                chars.push((c, active.clone()));
                rest = &rest[c.len_utf8()..];
            }
        }
        lines.push(chars);
    }
    Ok(lines)
}
pub(crate) fn plain_lines(lines: &StyledLines) -> Vec<String> {
    lines
        .iter()
        .map(|r| r.iter().map(|(c, _)| *c).collect())
        .collect()
}
pub(crate) fn default_placement(r: &Value) -> &Value {
    r.get("center_layout").unwrap_or(&r["placement"])
}
pub(crate) fn placement_limits(r: &Value) -> &Value {
    r.get("text_space").unwrap_or(&r["limits"])
}
pub(crate) fn manual_placement_limits(r: &Value, image_size: (usize, usize)) -> Result<Bounds> {
    let (cols, rows) = positive_grid(r)?;
    let s = natural(&r["scale"])?;
    ensure!(s > 0, "zero scale");
    let w = image_size.0 / s / cols;
    let h = image_size.1 / s / rows;
    let frame = if truthy(&r["grid"]) && truthy(&r["frame"]) {
        natural(&r["frame"])? - 1
    } else {
        0
    };
    let l = frame % cols * w;
    let t = frame / cols * h;
    Ok([l as i32, t as i32, (l + w) as i32, (t + h) as i32])
}

fn original_index_or_rgba(image: &DecodedBitmap, region: &Value) -> Result<(Matrix<u32>, bool)> {
    if !(image.mode != Mode::P && truthy(&region["grid"])) {
        if let Some(ix) = bitmap::indexed(image)? {
            return Ok((
                Matrix::new(
                    ix.pixels.width,
                    ix.pixels.height,
                    ix.pixels.data.into_iter().map(u32::from).collect(),
                )?,
                true,
            ));
        }
    }
    Ok((
        Matrix::new(
            image.rgba.width,
            image.rgba.height,
            image
                .rgba
                .data
                .iter()
                .map(|&v| u32::from_be_bytes(v))
                .collect(),
        )?,
        false,
    ))
}
fn crop_bounds_ok<T>(p: &Matrix<T>, b: Bounds) -> bool {
    b[0] >= 0
        && b[1] >= 0
        && b[2] >= b[0]
        && b[3] >= b[1]
        && b[2] as usize <= p.width
        && b[3] as usize <= p.height
}
fn mismatch_margin(
    p: &Matrix<u32>,
    left: usize,
    right: usize,
    y: usize,
    h: usize,
    s: usize,
    edge: &[u32],
    indexed: bool,
) -> (Matrix<bool>, Vec<usize>) {
    let m = Matrix::new(
        right - left,
        h,
        (0..h)
            .flat_map(|dy| {
                (left..right).map(move |x| {
                    (0..s)
                        .any(|sy| (0..s).any(|sx| p[(y * s + dy * s + sy, x * s + sx)] != edge[dy]))
                })
            })
            .collect(),
    )
    .unwrap();
    let (ty, by) = if indexed && h >= 4 {
        (1, h - 1)
    } else {
        (0, h)
    };
    let barriers = (0..m.width)
        .filter(|&x| (ty..by).any(|y| m[(y, x)]))
        .collect();
    (m, barriers)
}
fn protected_runs(out: &mut Vec<[usize; 3]>, y: usize, l: usize, blocked: &[bool]) {
    let mut start = None;
    for (i, &b) in blocked.iter().chain(std::iter::once(&false)).enumerate() {
        if b {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            out.push([y, l + s, l + i]);
        }
    }
}
/// Original _verify_file_spaces: exact native index aliases when indexed;
/// otherwise the old local RGBA palette. The unobstructed margin is measured
/// on the physical source, with original protected bevel/adjacent edge runs.
pub(crate) fn verify_file_spaces(
    siblings: &mut [Value],
    image: &DecodedBitmap,
    image_scale: Option<u8>,
) -> Result<()> {
    let boxes = siblings
        .iter()
        .map(|r| bounds(&r["limits"]))
        .collect::<Result<Vec<_>>>()?;
    let mut raster = None;
    let mut palettes = IndexMap::<Bounds, Vec<u32>>::new();
    for (i, region) in siblings.iter_mut().enumerate() {
        let obj = region.as_object_mut().context("invalid original region")?;
        obj.remove("text_space");
        obj.remove("margin_obstacles");
        let [x, y, w, h] = xywh(region)?;
        let right = x + w;
        let bottom = y + h;
        let b = boxes[i];
        let placement = bounds(&default_placement(region)["bounds"])?;
        if region["kind"] != "fixed"
            || b != [x, y, right, bottom]
            || (placement != b && placement != [x, y, right, bottom - 1])
        {
            continue;
        }
        if raster.is_none() {
            raster = Some(original_index_or_rgba(image, region)?);
        }
        let (raster, indexed) = raster.as_ref().unwrap();
        let indexed = *indexed;
        let s = match image_scale {
            Some(v) => usize::from(v),
            None => natural(&region["scale"])?,
        };
        ensure!(s > 0, "zero source scale");
        let (height, width) = (raster.height.div_ceil(s), raster.width.div_ceil(s));
        let (cols, rows) = positive_grid(region)?;
        let (fw, fh) = (width / cols, height / rows);
        ensure!(fw > 0 && fh > 0, "empty source frame");
        ensure!(
            x >= 0 && y >= 0 && w > 0 && h > 0,
            "invalid original source rectangle"
        );
        let (x, y, w, h, right, bottom) = (
            x as usize,
            y as usize,
            w as usize,
            h as usize,
            right as usize,
            bottom as usize,
        );
        let (left_edge, top_edge) = (x / fw * fw, y / fh * fh);
        let mut left = if truthy(&region["preserve_left_margin"]) {
            x
        } else {
            left_edge
        };
        let mut end = if truthy(&region["preserve_right_margin"]) {
            right
        } else {
            left_edge + fw
        };
        if let Some(slot) = region.get("slot_width") {
            end = end.min(x + natural(slot)?);
        }
        for (j, &[l, t, r, b]) in boxes.iter().enumerate() {
            if i == j || b <= y as i32 || t >= bottom as i32 {
                continue;
            }
            if r <= x as i32 {
                left = left.max(r.max(0) as usize);
            } else if l < x as i32 {
                left = x;
            }
            if l >= right as i32 {
                end = end.min(l as usize);
            } else if r > right as i32 {
                end = right;
            }
        }
        let paper = source_paper(region)?;
        if paper.height != h || !matches!(paper.width, 1) && paper.width != w {
            continue;
        }
        let mut background = Matrix::new(
            paper.width,
            paper.height,
            paper.data.iter().map(|&v| u32::from(v)).collect(),
        )?;
        if !indexed {
            let sample = if truthy(&region["grid"]) {
                [
                    left_edge as i32,
                    top_edge as i32,
                    (left_edge + fw) as i32,
                    (top_edge + fh) as i32,
                ]
            } else {
                b
            };
            if !palettes.contains_key(&sample) {
                let physical = sample.map(|v| v * s as i32);
                ensure!(
                    crop_bounds_ok(raster, physical),
                    "source palette crop outside source"
                );
                let p = raster.crop(physical);
                palettes.insert(
                    sample,
                    p.data
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                );
            }
            let palette = &palettes[&sample];
            if palette.len() > 256 || background.data.iter().any(|&v| v as usize >= palette.len()) {
                continue;
            }
            for v in &mut background.data {
                *v = palette[*v as usize];
            }
        }
        ensure!(
            left <= x
                && right <= end
                && end <= width
                && bottom <= height
                && end * s <= raster.width
                && bottom * s <= raster.height,
            "source margin outside actual source"
        );
        let left_edge_color = (0..h).map(|dy| background[(dy, 0)]).collect::<Vec<_>>();
        let right_edge_color = (0..h)
            .map(|dy| background[(dy, background.width - 1)])
            .collect::<Vec<_>>();
        let left_start = left;
        let (left_mask, barriers) =
            mismatch_margin(raster, left, x, y, h, s, &left_edge_color, indexed);
        if let Some(&k) = barriers.last() {
            left += k + 1;
        }
        let (right_mask, barriers) =
            mismatch_margin(raster, right, end, y, h, s, &right_edge_color, indexed);
        if let Some(&k) = barriers.first() {
            end = right + k;
        }
        let align = region["placement"]["align"].as_str().unwrap_or("left");
        if align == "center" {
            let m = (x - left).min(end - right);
            left = x - m;
            end = right + m;
        } else if align == "right" {
            end = right;
        } else {
            left = x;
        }
        let left_fringe = left_mask.crop([
            (left - left_start) as i32,
            0,
            left_mask.width as i32,
            h as i32,
        ]);
        let right_fringe = right_mask.crop([0, 0, (end - right) as i32, h as i32]);
        let mut obstacles = vec![];
        for (l, m) in [(left, &left_fringe), (right, &right_fringe)] {
            for dy in [0, h - 1] {
                protected_runs(&mut obstacles, y + dy, l, m.row(dy));
            }
        }
        let dirty_left = (0..left_fringe.width).rfind(|&p| (0..h).any(|dy| left_fringe[(dy, p)]));
        let dirty_right = (0..right_fringe.width).find(|&p| (0..h).any(|dy| right_fringe[(dy, p)]));
        let (mut clean_left, mut clean_end) = (
            dirty_left.map_or(left, |i| left + i + 1),
            dirty_right.map_or(end, |i| right + i),
        );
        if align == "center" {
            let m = (x - clean_left).min(clean_end - right);
            clean_left = x - m;
            clean_end = right + m;
        }
        let (mut top, mut base) = (y, bottom);
        for step in [-1i32, 1] {
            let edge = background.row(if step < 0 { 0 } else { h - 1 });
            for dy in 0..2 {
                let row = if step < 0 {
                    y as i32 - 1 - dy as i32
                } else {
                    bottom as i32 + dy as i32
                };
                if row < top_edge as i32 || row >= (top_edge + fh) as i32 {
                    break;
                }
                let row = row as usize;
                if (row + 1) * s > raster.height {
                    break;
                }
                let blocked = (left..end)
                    .map(|px| {
                        let q = (px as i32 - x as i32).clamp(0, w as i32 - 1) as usize;
                        let value = edge[if edge.len() == 1 { 0 } else { q }];
                        (0..s)
                            .any(|sy| (0..s).any(|sx| raster[(row * s + sy, px * s + sx)] != value))
                    })
                    .collect::<Vec<_>>();
                if blocked[clean_left - left..clean_end - left]
                    .iter()
                    .any(|&v| v)
                {
                    break;
                }
                protected_runs(&mut obstacles, row, left, &blocked);
                if step < 0 {
                    top = row;
                } else {
                    base = row + 1;
                }
            }
        }
        if !obstacles.is_empty() {
            region["margin_obstacles"] = json!(obstacles);
        }
        let space = [left as i32, top as i32, end as i32, base as i32];
        if space != placement {
            region["text_space"] = json!(space);
        }
    }
    Ok(())
}
/// f788 _infer_center_layouts. Only unequal literal U+0020/U+3000 leading
/// padding and the common measured axis qualify at the original tolerances.
pub(crate) fn infer_center_layouts(regions: &mut IndexMap<String, Vec<Value>>) -> Result<()> {
    for r in regions.values_mut().flatten() {
        r.as_object_mut()
            .context("invalid original region")?
            .remove("center_layout");
        let x = number(&r["x"])?;
        let lines = styled_lines(r["text"].as_str().context("missing source text")?, "0")?;
        let advances = r["advances"]
            .as_array()
            .context("missing source advances")?;
        let placement = &r["placement"];
        if lines.len() > 1
            && !truthy(&placement["row_indents"])
            && placement["align"].as_str().unwrap_or("left") == "left"
        {
            let (mut starts, mut axes, mut prefixes) = (vec![], vec![], vec![]);
            for (line, widths) in lines.iter().zip(advances) {
                let widths = widths
                    .as_array()
                    .context("invalid source advances")?
                    .iter()
                    .map(number)
                    .collect::<Result<Vec<_>>>()?;
                let p = line
                    .iter()
                    .take_while(|(ch, _)| matches!(ch, ' ' | '\u{3000}'))
                    .map(|(c, _)| *c)
                    .collect::<String>();
                let len = p.chars().count();
                if len < line.len() {
                    let start = x + widths.iter().take(len).sum::<i32>();
                    starts.push(start);
                    axes.push(start + x + widths.iter().sum::<i32>());
                }
                prefixes.push(p);
            }
            if axes.len() >= 2
                && starts.iter().max().unwrap() - starts.iter().min().unwrap() >= 3
                && axes.iter().max().unwrap() - axes.iter().min().unwrap() <= 2
            {
                axes.sort_unstable();
                let n = axes.len();
                let axis = if n % 2 == 1 {
                    axes[n / 2]
                } else {
                    (axes[n / 2 - 1] + axes[n / 2]) / 2
                };
                let [l, t, right, b] = bounds(&placement["bounds"])?;
                let b = [l.max(axis - right), t, right.min(axis - l), b];
                if b[0] < b[2] {
                    r["center_layout"] =
                        json!({"align":"center","bounds":b,"source_padding":prefixes});
                }
            }
        }
    }
    Ok(())
}

/// Raw Pillow np.asarray image equality (not RGBA for RGB/L native modes),
/// including true native index aliases. The original source appearance used
/// by classification is distinct from any palette projections for rendering.
fn logical_picture(image: &DecodedBitmap, s: usize) -> Result<Matrix<u32>> {
    ensure!(s > 0, "zero picture scale");
    let (w, h) = (image.rgba.width, image.rgba.height);
    let mut data = vec![];
    for y in (0..h).step_by(s) {
        for x in (0..w).step_by(s) {
            let c = image.rgba[(y, x)];
            data.push(match image.mode {
                Mode::P => u32::from(
                    image
                        .indices
                        .as_ref()
                        .context("missing original native indices")?[(y, x)],
                ),
                Mode::L => u32::from(c[0]),
                Mode::Rgb => u32::from_be_bytes([0, c[0], c[1], c[2]]),
                Mode::Rgba | Mode::Other => u32::from_be_bytes(c),
            });
        }
    }
    Matrix::new(w.div_ceil(s), h.div_ceil(s), data)
}
/// f788 _single_picture_band: most frequent raw packed edge signature,
/// lexicographic first on equal counts, with original corner-bevel exception.
pub(crate) fn single_picture_band(p: &Matrix<u32>) -> Option<[usize; 4]> {
    let (w, h) = (p.width, p.height);
    if h < 4 || w < 3 {
        return None;
    }
    let n = w - 1;
    let mut edge = Matrix::filled(n, h, false);
    let mut counts = BTreeMap::<Vec<u8>, usize>::new();
    for y in 0..h {
        let mut bytes = vec![0u8; n.div_ceil(8)];
        for x in 0..n {
            if p[(y, x + 1)] != p[(y, x)] {
                edge[(y, x)] = true;
                bytes[x / 8] |= 1 << (7 - x % 8);
            }
        }
        *counts.entry(bytes).or_default() += 1;
    }
    let mut best = None;
    let mut count = 0;
    for (k, v) in counts {
        if v > count {
            best = Some(k);
            count = v;
        }
    }
    if count < 2 {
        return None;
    }
    let best = best?;
    let background = (0..n)
        .map(|x| best[x / 8] & (1 << (7 - x % 8)) != 0)
        .collect::<Vec<_>>();
    let mut marks = Matrix::new(
        n,
        h,
        edge.data
            .iter()
            .enumerate()
            .map(|(i, v)| *v != background[i % n])
            .collect(),
    )
    .ok()?;
    for (a, b) in [(0, n.min(3)), (n.saturating_sub(3), n)] {
        if background[a..b].iter().any(|&v| v) {
            for y in 0..h {
                if y < 3 || y >= h.saturating_sub(3) {
                    marks.row_mut(y)[a..b].fill(false);
                }
            }
        }
    }
    let mut ys = vec![];
    let mut xs = vec![];
    for (y, x) in marks.coords() {
        if marks[(y, x)] {
            ys.push(y);
            xs.push(x);
        }
    }
    let (y0, y1) = (*ys.iter().min()?, *ys.iter().max()?);
    if y1 - y0 >= 16 {
        return None;
    }
    Some([y0, y1, *xs.iter().min()?, *xs.iter().max()?])
}
fn rows_uniform(a: &Matrix<u32>, x: usize, r: usize, y: usize, b: usize) -> bool {
    (y..b).all(|py| x == r || a.row(py)[x..r].iter().all(|&v| v == a[(py, x)]))
}
/// f788 _single_picture_type; classification is a separate management label,
/// not an added reader or permission to resize a fixed region.
pub(crate) fn single_picture_type(
    image: &DecodedBitmap,
    r: &Value,
    scale: u8,
) -> Result<&'static str> {
    let a = logical_picture(image, scale as usize)?;
    let (h, w) = (a.height, a.width);
    let [x, y, rw, rh] = xywh(r)?;
    ensure!(
        x >= 0 && y >= 0 && rw >= 0 && rh >= 0 && (x + rw) as usize <= w && (y + rh) as usize <= h,
        "picture type source bounds"
    );
    let (x, y, rw, rh) = (x as usize, y as usize, rw as usize, rh as usize);
    if r["placement"]["align"] == "center" && h > 32 && x * 2 + rw == w {
        let bg = a[(0, 0)];
        if a.coords().all(|(py, px)| {
            (!(py < y || py >= y + rh || px < x || px >= w - x)) || a[(py, px)] == bg
        }) {
            return Ok("dialogue");
        }
    }
    if w <= 320
        && matches!(h, 80 | 240)
        && rh == 64
        && matches!(y, 8 | 88 | 168)
        && matches!(x, 8 | 80)
    {
        if rows_uniform(&a, 0, w, 0, y - 8) && rows_uniform(&a, 0, w, (y + 72).min(h), h) {
            return Ok("dialogue");
        }
    } else if h == 32 && rh == 16 && y == 8 && matches!(x, 8 | 56) && r.get("placement").is_none() {
        return Ok("banner");
    } else if r["advances"].as_array().is_some_and(|v| v.len() == 1) {
        if h <= 16
            && w > h
            && (x <= h + 2 || rows_uniform(&a, 0, x, 0, h))
            && rows_uniform(&a, x + rw, w, 0, h)
        {
            return Ok("banner");
        }
        if let Some([t, b, l, e]) = single_picture_band(&a) {
            if y <= t && b < y + rh && x as i32 - 1 <= l as i32 && e < x + rw {
                return Ok("banner");
            }
        }
    }
    Ok("complex")
}
/// Original is_fitted_strip family member test (capabilities, never old cache).
pub(crate) fn is_fitted_strip(size: (usize, usize), regions: &[Value]) -> Result<bool> {
    if regions.len() != 1 {
        return Ok(false);
    }
    let r = &regions[0];
    let s = natural(&r["scale"])?;
    let w = natural(&r["width"])?;
    let advances = r["advances"]
        .as_array()
        .context("missing source advances")?;
    if r["kind"].as_str().unwrap_or("banner") != "banner"
        || size.1 != 32 * s
        || r["x"] != 8
        || r["y"] != 8
        || r["height"] != 16
        || size.0 != (16 + w) * s
        || advances.len() != 1
    {
        return Ok(false);
    }
    let advance = advances[0]
        .as_array()
        .context("invalid source advance row")?
        .iter()
        .map(number)
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .sum::<i32>();
    if advance <= w as i32 {
        return Ok(advance == w as i32);
    }
    let mask = unpack_mask(&r["ink"], Some(16 * w))?;
    let column = (0..w).rfind(|&x| (0..16).any(|y| mask[y * w + x]));
    Ok(column.is_some_and(|x| x + 1 + usize::from(!r["shadow"].is_null()) == w))
}
fn valid_resource(name: &str) -> bool {
    let parts = name.split('/').collect::<Vec<_>>();
    let folder = parts.len() == 1 || matches!(parts[0], "Picture" | "Title" | "Panorama");
    folder
        && parts.iter().all(|p| {
            !p.is_empty() && *p != "." && *p != ".." && !p.contains('\\') && !p.contains(':')
        })
        && parts
            .last()
            .and_then(|p| p.rsplit_once('.'))
            .is_some_and(|(_, e)| matches!(e.to_ascii_lowercase().as_str(), "png" | "bmp" | "xyz"))
}
fn caps(image: &DecodedBitmap, s: usize) -> Result<(Vec<u8>, Vec<u8>)> {
    ensure!(s > 0, "zero source scale");
    let w = image.rgba.width.div_ceil(s);
    let h = image.rgba.height.div_ceil(s);
    let mut l = vec![];
    let mut r = vec![];
    for y in 0..h {
        for x in 0..w.min(8) {
            l.extend(&image.rgba[(y * s, x * s)][..3]);
        }
        for x in w.saturating_sub(8)..w {
            r.extend(&image.rgba[(y * s, x * s)][..3]);
        }
    }
    Ok((l, r))
}
pub(crate) fn classify_pictures(
    regions: &mut IndexMap<String, Vec<Value>>,
    mut load_original: impl FnMut(&str) -> Result<DecodedBitmap>,
) -> Result<()> {
    // Same physical width and exact RGB left/right endcaps is the original
    // complete family key; a padded sibling keeps the whole family fixed.
    let mut families = IndexMap::<(usize, Vec<u8>, Vec<u8>), Vec<(String, bool)>>::new();
    for (name, rs) in regions.iter_mut() {
        if rs.iter().all(|r| r.get("kind").is_some()) {
            continue;
        }
        if rs.len() == 1 && rs[0]["height"] == 16 && rs[0]["y"] == 8 && rs[0]["x"] == 8 {
            let s = natural(&rs[0]["scale"])?;
            let im = load_original(name)?;
            if im.rgba.height == 32 * s {
                let (l, r) = caps(&im, s)?;
                let tight = is_fitted_strip((im.rgba.width, im.rgba.height), rs)?;
                families
                    .entry((im.rgba.width, l, r))
                    .or_default()
                    .push((name.clone(), tight));
                continue;
            }
        }
        for r in rs {
            r["kind"] = "fixed".into();
        }
    }
    for members in families.into_values() {
        let kind = if members.iter().all(|(_, tight)| *tight) {
            "banner"
        } else {
            "fixed"
        };
        for (name, _) in members {
            regions[&name][0]["kind"] = kind.into();
        }
    }
    Ok(())
}
pub(crate) fn classify_picture_types(
    regions: &IndexMap<String, Vec<Value>>,
    measured: &IndexMap<String, String>,
    mut load_original: impl FnMut(&str) -> Result<DecodedBitmap>,
) -> Result<IndexMap<String, String>> {
    let mut types = IndexMap::new();
    for (name, rs) in regions {
        let mut kind = "complex".to_string();
        if rs.len() == 1 && !truthy(&rs[0]["grid"]) && !truthy(&rs[0]["frame"]) {
            if rs[0]["kind"] == "banner" {
                kind = "banner".into();
            } else if let Some(value) = measured.get(name) {
                kind = value.clone();
            } else {
                ensure!(valid_resource(name), "Invalid PictureText resource path");
                let image = load_original(name)?;
                kind =
                    single_picture_type(&image, &rs[0], u8::try_from(natural(&rs[0]["scale"])?)?)?
                        .into();
            }
        }
        types.insert(name.clone(), kind);
    }
    Ok(types)
}
pub(crate) fn verify_text_spaces(
    regions: &mut IndexMap<String, Vec<Value>>,
    measured: &IndexMap<String, String>,
    mut load_original: impl FnMut(&str) -> Result<DecodedBitmap>,
) -> Result<()> {
    for (name, rows) in regions.iter_mut() {
        if !measured.contains_key(name) {
            // f788 only opens the original after finding an eligible fixed
            // box; stale margin fields are still cleared on all siblings.
            let mut eligible = false;
            for r in rows.iter_mut() {
                let obj = r.as_object_mut().context("invalid original region")?;
                obj.remove("text_space");
                obj.remove("margin_obstacles");
                let [x, y, w, h] = xywh(r)?;
                let b = bounds(&r["limits"])?;
                let p = bounds(&default_placement(r)["bounds"])?;
                if r["kind"] == "fixed"
                    && b == [x, y, x + w, y + h]
                    && (p == b || p == [x, y, x + w, y + h - 1])
                {
                    eligible = true;
                }
            }
            if eligible {
                let image = load_original(name)?;
                verify_file_spaces(rows, &image, None)?;
            }
        }
    }
    Ok(())
}
pub(crate) fn finalize_catalog_layout(
    regions: &mut IndexMap<String, Vec<Value>>,
    measured: &IndexMap<String, String>,
    mut load_original: impl FnMut(&str) -> Result<DecodedBitmap>,
) -> Result<IndexMap<String, String>> {
    classify_pictures(regions, &mut load_original)?;
    let types = classify_picture_types(regions, measured, &mut load_original)?;
    verify_text_spaces(regions, measured, &mut load_original)?;
    infer_center_layouts(regions)?;
    Ok(types)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    fn get<T: DeserializeOwned>(v: &Value) -> T {
        serde_json::from_value(v.clone()).unwrap()
    }
    #[test]
    #[ignore = "requires original fresh region and native source layout oracle"]
    fn original_f788_layout_metadata_oracle() -> Result<()> {
        let path = std::env::var_os("WINDY_LEGACY_LAYOUT_ORACLE")
            .context("fixed original layout oracle")?;
        let data: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        for c in data["cases"].as_array().unwrap() {
            let im: DecodedBitmap = get(&c["image"]);
            let mut rows: Vec<Value> = get(&c["rows"]);
            verify_file_spaces(&mut rows, &im, get(&c["override"]))?;
            let types = rows
                .iter()
                .map(|r| single_picture_type(&im, r, natural(&r["scale"])? as u8))
                .collect::<Result<Vec<_>>>()?;
            assert_eq!(json!(types), c["types"], "{} old source type", c["name"]);
            let mut grouping = IndexMap::from([("a.png".to_string(), rows)]);
            infer_center_layouts(&mut grouping)?;
            let actual = json!(grouping["a.png"]);
            if actual != c["expected"] {
                for (i, (a, b)) in actual
                    .as_array()
                    .unwrap()
                    .iter()
                    .zip(c["expected"].as_array().unwrap())
                    .enumerate()
                {
                    for k in a
                        .as_object()
                        .unwrap()
                        .keys()
                        .chain(b.as_object().unwrap().keys())
                    {
                        if a[k] != b[k] {
                            eprintln!(
                                "{} row={i} key={k} actual={} expected={}",
                                c["name"], a[k], b[k]
                            );
                        }
                    }
                }
            }
            assert_eq!(
                actual, c["expected"],
                "{} source margins and placement",
                c["name"]
            );
            println!(
                "F788_LAYOUT {} rows={} type={}",
                c["name"],
                actual.as_array().unwrap().len(),
                json!(types)
            );
        }
        for c in data["centers"].as_array().unwrap() {
            let mut rows = IndexMap::from([("a.png".to_string(), vec![c["row"].clone()])]);
            infer_center_layouts(&mut rows)?;
            assert_eq!(rows["a.png"][0], c["expected"]);
        }
        let f = &data["families"];
        let images: IndexMap<String, DecodedBitmap> = get(&f["images"]);
        let mut rows = IndexMap::<String, Vec<Value>>::new();
        for row in f["rows"].as_array().unwrap() {
            rows.entry(row["file"].as_str().unwrap().into())
                .or_default()
                .push(row.clone());
        }
        let types =
            finalize_catalog_layout(&mut rows, &IndexMap::new(), |name| Ok(images[name].clone()))?;
        assert_eq!(json!(types), f["types"]);
        assert_eq!(
            json!(rows.into_values().flatten().collect::<Vec<_>>()),
            f["expected"]
        );
        Ok(())
    }
}
