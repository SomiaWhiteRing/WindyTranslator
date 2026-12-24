//! Direct f788 render.py:88–447 helpers. All region evidence comes from
//! fresh original reader geometry. The original writer contract is preserved
//! here; independent native write authorisation is outside these routines.
use super::{
    bitmap::cast_shadow,
    font::is_japanese,
    layout::{
        placement_limits, plain_lines, source_paper, styled_lines, unpack_mask, unpack_pixels,
        StyledLines,
    },
    target_glyph::{Glyph, GlyphKey, GlyphTable},
    types::{Bounds, Matrix, Transparency},
};
use anyhow::{anyhow, ensure, Context, Result};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, sync::LazyLock};
static COLOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]").unwrap());
fn number(v: &Value) -> Result<i32> {
    Ok(i32::try_from(
        v.as_i64().context("missing original render integer")?,
    )?)
}
fn natural(v: &Value) -> Result<usize> {
    Ok(usize::try_from(
        v.as_u64().context("missing original render dimension")?,
    )?)
}
fn ndefault(r: &Value, k: &str, d: i32) -> Result<i32> {
    r.get(k).map(number).transpose().map(|v| v.unwrap_or(d))
}
fn text<'a>(v: &'a Value) -> Result<&'a str> {
    v.as_str().context("missing original render text")
}
fn values(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().context("missing original render array")
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_i64() != Some(0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn xywh(r: &Value) -> Result<Bounds> {
    Ok([
        number(&r["x"])?,
        number(&r["y"])?,
        number(&r["width"])?,
        number(&r["height"])?,
    ])
}
fn bounds(v: &Value) -> Result<Bounds> {
    ensure!(values(v)?.len() == 4, "missing original bounds");
    Ok([
        number(&v[0])?,
        number(&v[1])?,
        number(&v[2])?,
        number(&v[3])?,
    ])
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{001c}'..='\u{001f}')
}
fn strip_nonempty(s: &str) -> bool {
    s.chars().any(|c| !whitespace(c))
}
fn old_error(r: &Value, msg: &str) -> anyhow::Error {
    let mut detail = msg.to_owned();
    if truthy(&r["text_space"]) {
        if let Some(v) = r["text_space"].as_array() {
            detail.push_str(&format!(
                "；已核对底纹范围[{}]",
                v.iter().map(Value::to_string).collect::<Vec<_>>().join(",")
            ));
        }
    }
    anyhow!("{}：第1行：{}", r["file"].as_str().unwrap_or(""), detail)
}
pub(crate) fn glyph_key(region: &Value, ch: char) -> GlyphKey {
    match region.get("font_size") {
        Some(v) => GlyphKey::Sized(v.as_u64().expect("old font_size") as usize, ch),
        None => GlyphKey::Default(ch),
    }
}
fn validate_glyph(g: &Glyph) -> Result<()> {
    ensure!(
        g.width.checked_mul(g.height) == Some(g.bits.len())
            && g.bits.iter().all(|v| matches!(v, b'0' | b'1')),
        "invalid original glyph shape"
    );
    Ok(())
}
pub(crate) fn glyph_bounds(g: &Glyph) -> Option<Bounds> {
    let mut out: Option<Bounds> = None;
    for (y, row) in g.bits.chunks(g.width.max(1)).enumerate() {
        for (x, &v) in row.iter().enumerate() {
            if v != b'1' {
                continue;
            }
            let x = g.dx + x as i32;
            let y = g.dy + y as i32;
            out = Some(match out {
                Some([l, t, r, b]) => [l.min(x), t.min(y), r.max(x + 1), b.max(y + 1)],
                None => [x, y, x + 1, y + 1],
            });
        }
    }
    out
}
pub(crate) fn inline_styled_lines(region: &Value, translation: &str) -> Result<StyledLines> {
    let art = &region["inline_art"];
    let mut default = region["source_default_style"]
        .as_str()
        .unwrap_or("0")
        .to_string();
    if !truthy(art) {
        if default == "0" && truthy(&region["styles"]) && !COLOR.is_match(translation) {
            let mut tags = IndexMap::<String, usize>::new();
            for row in styled_lines(text(&region["text"])?, "0")? {
                for (ch, tag) in row {
                    if !whitespace(ch) {
                        *tags.entry(tag).or_default() += 1
                    }
                }
            }
            if !tags.is_empty() && tags.keys().all(|k| region["styles"].get(k).is_some()) {
                if let Some((k, _)) = tags.iter().max_by_key(|(_, v)| **v) {
                    // Python Counter.most_common returns first insertion among equal counts.
                    let high = tags[k];
                    default = tags.iter().find(|(_, v)| **v == high).unwrap().0.clone();
                }
            }
        }
        return styled_lines(translation, &default);
    }
    if translation
        .chars()
        .any(|c| ('\u{e000}'..'\u{e100}').contains(&c))
    {
        return Err(old_error(region, "图案占位符无效"));
    }
    let mut translation = translation.to_owned();
    for n in 0..values(art)?.len() {
        let token = format!("⟦{}⟧", n + 1);
        if translation.matches(&token).count() != 1 {
            return Err(old_error(region, &format!("必须保留一处图案占位符{token}")));
        }
        let ch = char::from_u32(0xe000 + n as u32).context("invalid art key")?;
        translation = translation.replace(&token, &ch.to_string());
    }
    if translation.contains(['⟦', '⟧']) {
        return Err(old_error(region, "图案占位符无效"));
    }
    styled_lines(&translation, &default)
}
pub(crate) fn bold_glyph(g: &Glyph) -> Result<Glyph> {
    validate_glyph(g)?;
    let width = g.width.checked_add(1).context("glyph width")?;
    let mut bits = vec![b'0'; g.height.checked_mul(width).context("glyph extent")?];
    for y in 0..g.height {
        for x in 0..g.width {
            bits[y * width + x] |= g.bits[y * g.width + x];
            bits[y * width + x + 1] |= g.bits[y * g.width + x];
        }
    }
    Ok(Glyph {
        advance: g.advance,
        dx: g.dx,
        dy: g.dy,
        width,
        height: g.height,
        bits,
    })
}
pub(crate) fn source_inline_glyphs(
    region: &Value,
    canvas: &Matrix<u8>,
    normal: &GlyphTable,
) -> Result<(GlyphTable, IndexMap<char, Matrix<u8>>)> {
    if !truthy(&region["inline_art"]) {
        return Ok((normal.clone(), IndexMap::new()));
    }
    let (x, y) = (number(&region["x"])?, number(&region["y"])?);
    let backing = source_paper(region)?;
    let mut glyphs = normal.clone();
    let mut sprites = IndexMap::new();
    for (n, a) in values(&region["inline_art"])?.iter().enumerate() {
        let start = number(&a[0])?;
        let width = number(&a[1])?;
        let row = a.get(2).map(natural).transpose()?.unwrap_or(0);
        let pitch = ndefault(region, "row_pitch", 16)?;
        let offset = if region.get("source_baselines").is_some() {
            number(&region["source_baselines"][row])?
        } else {
            row as i32 * pitch
        };
        let height = pitch.min(number(&region["height"])? - offset);
        let raw = canvas.crop([
            x + start,
            y + offset,
            x + start + width,
            y + offset + height,
        ]);
        if raw.width as i32 != width || raw.height as i32 != height {
            return Err(old_error(region, "原图图案超出范围"));
        }
        let back = if backing.width == 1 {
            backing.crop([0, offset, 1, offset + height])
        } else {
            backing.crop([start, offset, start + width, offset + height])
        };
        ensure!(
            back.height == raw.height && (back.width == 1 || back.width == raw.width),
            "source art paper shape"
        );
        let mut bits = Vec::with_capacity(raw.data.len());
        for yy in 0..raw.height {
            for xx in 0..raw.width {
                bits.push(
                    if raw[(yy, xx)] != back[(yy, if back.width == 1 { 0 } else { xx })] {
                        b'1'
                    } else {
                        b'0'
                    },
                );
            }
        }
        let ch = char::from_u32(0xe000 + n as u32).context("invalid art key")?;
        glyphs.insert(
            glyph_key(region, ch),
            Glyph {
                advance: width,
                dx: 0,
                dy: -2,
                width: raw.width,
                height: raw.height,
                bits,
            },
        );
        sprites.insert(ch, raw);
    }
    Ok((glyphs, sprites))
}
pub(crate) fn render_characters<'a>(
    regions: impl IntoIterator<Item = (&'a Value, &'a str)>,
) -> Result<BTreeSet<GlyphKey>> {
    let mut out = BTreeSet::new();
    for (r, translation) in regions {
        let original = text(&r["text"])?;
        if translation == original {
            continue;
        }
        let Ok(lines) = inline_styled_lines(r, translation) else {
            continue;
        };
        if plain_lines(&lines) != plain_lines(&inline_styled_lines(r, original)?) {
            for row in lines {
                for (c, _) in row {
                    if !(truthy(&r["inline_art"]) && ('\u{e000}'..'\u{e100}').contains(&c)) {
                        out.insert(glyph_key(r, c));
                    }
                }
            }
        }
    }
    Ok(out)
}
pub(crate) fn resize_strip(canvas: &Matrix<u8>, r: &Value, width: usize) -> Result<Matrix<u8>> {
    let [x, y, w, h] = xywh(r)?;
    ensure!(
        x >= 0
            && y >= 0
            && w > 0
            && h > 0
            && x + w <= canvas.width as i32
            && y + h <= canvas.height as i32,
        "strip source extent"
    );
    let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
    let mut clean = canvas.clone();
    let paper = unpack_pixels(&r["background"])?;
    ensure!(paper.len() % h == 0, "strip paper shape");
    let pitch = paper.len() / h;
    ensure!(pitch == 1 || pitch == w, "strip paper width");
    for yy in 0..h {
        for xx in 0..w {
            clean[(y + yy, x + xx)] = paper[yy * pitch + if pitch == 1 { 0 } else { xx }];
        }
    }
    let mid = clean.crop([x as i32, 0, (x + w) as i32, clean.height as i32]);
    let mut columns: Vec<usize> = (0..w).collect();
    if width < w {
        let drop = w - width;
        let seam = |i: usize| {
            if i == 0 || i == width {
                return (mid.height + 1, 0usize);
            }
            let diff = (0..mid.height)
                .map(|y| {
                    usize::from(mid[(y, i - 1)] != mid[(y, i + drop - 1)])
                        + usize::from(mid[(y, i)] != mid[(y, i + drop)])
                })
                .sum();
            (diff, (2 * i).abs_diff(width))
        };
        let cut = (0..=width).min_by_key(|i| seam(*i)).unwrap();
        columns.drain(cut..cut + drop);
    } else if width > w {
        let mismatch = |p: usize| -> (u128, u128) {
            (
                (0..mid.height)
                    .map(|y| (p..w).filter(|&x| mid[(y, x)] != mid[(y, x - p)]).count() as u128)
                    .sum(),
                (mid.height * (w - p)) as u128,
            )
        };
        let period = (1..=32.min(w / 2))
            .min_by(|&a, &b| {
                let (n, d) = mismatch(a);
                let (m, e) = mismatch(b);
                (n * e).cmp(&(m * d))
            })
            .unwrap_or(1);
        let at = period.max(w / 2);
        let fill = (0..width - w)
            .map(|j| at - period + j % period)
            .collect::<Vec<_>>();
        columns.splice(at..at, fill);
    }
    let new_width = canvas.width - w + width;
    let mut pixels = Vec::with_capacity(new_width * canvas.height);
    for yy in 0..canvas.height {
        pixels.extend_from_slice(&clean.row(yy)[..x]);
        pixels.extend(columns.iter().map(|&c| mid[(yy, c)]));
        pixels.extend_from_slice(&clean.row(yy)[x + w..]);
    }
    Matrix::new(new_width, canvas.height, pixels)
}
pub(crate) type AlignedRow = (usize, usize, usize, i32);
pub(crate) fn aligned_rows(
    region: &Value,
    lines: &StyledLines,
    glyphs: &GlyphTable,
    width: i32,
    wrap: bool,
    row_indent: impl Fn(usize) -> i32,
    use_source_edge: bool,
    center: bool,
) -> Result<Vec<AlignedRow>> {
    let mut margins = vec![];
    if use_source_edge {
        let sw = natural(&region["width"])?;
        let n = values(&region["advances"])?.len();
        let mask = unpack_mask(&region["ink"], Some(n * 16 * sw))?;
        let pitch = ndefault(region, "row_pitch", 16)?;
        for (i, row) in styled_lines(text(&region["text"])?, "0")?
            .iter()
            .enumerate()
        {
            let row_top = i as i32 * pitch;
            let start = 0.max(-row_top).min(16) as usize;
            let stop = 0.max(number(&region["height"])? - row_top).min(16) as usize;
            ensure!(i < n, "source margin row");
            let last = (0..sw)
                .rev()
                .find(|&x| (start..stop).any(|y| mask[(i * 16 + y) * sw + x]));
            let mut tail = 0;
            for j in (0..row.len()).rev() {
                if !whitespace(row[j].0) {
                    break;
                }
                tail += number(&region["advances"][i][j])?;
            }
            margins.push(
                last.map(|c| 0.max(sw as i32 - 1 - c as i32 - tail))
                    .unwrap_or(0),
            );
        }
    }
    let mut rows = vec![];
    for (li, row) in lines.iter().enumerate() {
        let mut start = 0;
        loop {
            let i = rows.len();
            let anchor = width - margins.get(i).copied().unwrap_or(0);
            let (mut pen, mut right, mut tail, mut stop) = (0, 0, 0, start);
            let mut left: Option<i32> = None;
            for (ch, _) in &row[start..] {
                let g = glyphs
                    .get(&glyph_key(region, *ch))
                    .context("missing original target glyph")?;
                let b = glyph_bounds(g);
                let near = pen + b.map(|b| b[0]).unwrap_or(0);
                let next_left = left.map(|x| x.min(near)).unwrap_or(near);
                let next_right = b.map(|b| right.max(pen + b[2])).unwrap_or(right);
                let next_tail = if b.is_some() { 0 } else { tail + g.advance };
                if wrap
                    && stop > start
                    && anchor - next_right - next_tail + next_left < row_indent(i)
                {
                    break;
                }
                left = Some(next_left);
                right = next_right;
                tail = next_tail;
                pen += g.advance;
                stop += 1;
            }
            let mut pos = anchor - right - tail;
            if center {
                pos = (pos - left.unwrap_or(0) + row_indent(i)).div_euclid(2);
            }
            rows.push((li, start, stop, pos));
            if stop == row.len() {
                break;
            }
            start = stop;
        }
    }
    Ok(rows)
}
pub(crate) fn paragraph_lines(
    lines: &StyledLines,
    widths: &[Vec<i32>],
    available: &[i32],
    extent: impl Fn(char, i32) -> (i32, i32),
) -> Option<StyledLines> {
    let text = lines.iter().flatten().cloned().collect::<Vec<_>>();
    let widths = widths.iter().flatten().copied().collect::<Vec<_>>();
    let mut advances = vec![0i64];
    for &w in &widths {
        advances.push(advances.last().unwrap() + i64::from(w));
    }
    let edges = text
        .iter()
        .zip(&widths)
        .map(|((c, _), &w)| extent(*c, w))
        .collect::<Vec<_>>();
    let mut paths = IndexMap::new();
    paths.insert(0usize, (0usize, 0i64, vec![]));
    let mut total = 0usize;
    let preferred = if available.len() == lines.len() {
        lines
            .iter()
            .map(|l| {
                total += l.len();
                Some(total)
            })
            .collect::<Vec<_>>()
    } else {
        vec![None; available.len()]
    };
    for (i, (&limit, original)) in available.iter().zip(preferred).enumerate() {
        let remaining = available.len() - i - 1;
        let mut next = IndexMap::new();
        for (start, (penalty, moved, cuts)) in paths {
            for end in start + 1..=text.len().saturating_sub(remaining) {
                if advances[end - 1] - advances[start] + i64::from(edges[end - 1].1)
                    - i64::from(edges[start].0)
                    > i64::from(limit)
                {
                    break;
                }
                if remaining == 0 && end != text.len() {
                    continue;
                }
                let before = text[end - 1].0;
                let after = text.get(end).map(|c| c.0);
                let bad = "（【「『“".contains(before)
                    || after.is_some_and(|a| {
                        "，。！？；：、）》】」』”".contains(a)
                            || before.is_ascii_alphanumeric() && a.is_ascii_alphanumeric()
                    });
                let distance = original.map(|o| end.abs_diff(o) as i64).unwrap_or_else(|| {
                    (advances[end] * available.len() as i64
                        - advances.last().unwrap() * (i + 1) as i64)
                        .abs()
                });
                let mut v = cuts.clone();
                v.push(end);
                let cost = (penalty + usize::from(bad), moved + distance, v);
                if next.get(&end).is_none_or(|old| cost < *old) {
                    next.insert(end, cost);
                }
            }
        }
        paths = next;
    }
    let (_, _, cuts) = paths.get(&text.len())?;
    let mut start = 0;
    Some(
        cuts.iter()
            .map(|&end| {
                let v = text[start..end].to_vec();
                start = end;
                v
            })
            .collect(),
    )
}
pub(crate) fn protect_margin(
    region: &Value,
    x: i32,
    y: i32,
    width: usize,
    height: usize,
    mut allowed: Option<Matrix<bool>>,
) -> Result<Option<Matrix<bool>>> {
    if let Some(pos) = region["preserved_pixels"].as_array() {
        for p in pos {
            let px = number(&region["x"])? + number(&p[0])? - x;
            let py = number(&region["y"])? + number(&p[1])? - y;
            if px >= 0 && (px as usize) < width && py >= 0 && (py as usize) < height {
                allowed.get_or_insert_with(|| Matrix::filled(width, height, true))
                    [(py as usize, px as usize)] = false;
            }
        }
    }
    if let Some(obs) = region["margin_obstacles"].as_array() {
        for p in obs {
            let row = number(&p[0])?;
            let left = x.max(number(&p[1])?);
            let right = (x + width as i32).min(number(&p[2])?);
            if y <= row && row < y + height as i32 && left < right {
                let m = allowed.get_or_insert_with(|| Matrix::filled(width, height, true));
                m.row_mut((row - y) as usize)[(left - x) as usize..(right - x) as usize]
                    .fill(false);
            }
        }
    }
    Ok(allowed)
}
pub(crate) fn fit_baseline_on_background(
    region: &Value,
    rows: &[AlignedRow],
    lines: &StyledLines,
    widths: &[Vec<i32>],
    glyphs: &GlyphTable,
    pixels: &Matrix<u8>,
    painted: Option<&Matrix<u8>>,
    bg: &Matrix<u8>,
    x: i32,
    y: i32,
    width: usize,
    height: usize,
    pitch: i32,
    clip: i32,
    transparency: &Transparency,
    margin: i32,
) -> Result<Option<(i32, i32, Matrix<bool>)>> {
    let scale = natural(&region["scale"])?;
    let grid = region
        .get("grid")
        .map(|v| natural(&v[1]))
        .transpose()?
        .unwrap_or(1);
    ensure!(
        scale > 0 && grid > 0 && pitch > 0 && bg.width > 0 && bg.height > 0,
        "baseline source geometry"
    );
    let frame_height = (pixels.height / scale / grid) as i32;
    ensure!(frame_height > 0, "baseline frame height");
    let frame_top = number(&region["y"])?.div_euclid(frame_height) * frame_height;
    let b = bounds(&region["placement"]["bounds"])?;
    let top = frame_top.max(b[1] - margin);
    let bottom = (frame_top + frame_height).min(b[3] + margin);
    if !(top <= y && y < y + height as i32 && y + height as i32 <= bottom) {
        return Ok(None);
    }
    let mut allowed = Matrix::filled(width, (bottom - top) as usize, true);
    let rx = number(&region["x"])?;
    let cols = (0..width)
        .map(|i| (x + i as i32 - rx).clamp(0, bg.width as i32 - 1) as usize)
        .collect::<Vec<_>>();
    let mut paint = BTreeSet::<u8>::new();
    if !region["shadow"].is_null() {
        paint.insert(u8::try_from(natural(&region["shadow"])?)?);
    }
    for key in ["ink_palette", "source_shadow_colors"] {
        if truthy(&region[key]) {
            paint.extend(unpack_pixels(&region[key])?);
        }
    }
    let verified = bounds(placement_limits(region))?;
    let transparent = |v: u8| match transparency {
        Transparency::Index(i) => v == *i,
        Transparency::Bytes(a) => a.get(v as usize).is_some_and(|&v| v < 255),
        _ => false,
    };
    for py in (top..y).chain(y + height as i32..bottom) {
        for (i, &c) in cols.iter().enumerate() {
            let edge = bg[(if py < y { 0 } else { bg.height - 1 }, c)];
            let xx = x + i as i32;
            let same = py >= 0
                && xx >= 0
                && (py as usize + 1) * scale <= pixels.height
                && (xx as usize + 1) * scale <= pixels.width
                && (0..scale).all(|j| {
                    (0..scale)
                        .all(|k| pixels[(py as usize * scale + j, xx as usize * scale + k)] == edge)
                });
            allowed[((py - top) as usize, i)] = same
                && (!transparent(edge) || verified[1] <= py && py < verified[3])
                && !paint.contains(&edge);
        }
    }
    if let Some(insets) = region["placement"]["row_indents"]
        .as_array()
        .filter(|v| !v.is_empty())
    {
        let row_top = number(&region["y"])?;
        for py in top..bottom {
            let i = (py - row_top).div_euclid(pitch).max(0) as usize;
            let d = number(&insets[i.min(insets.len() - 1)])?;
            if d != 0 {
                let n = (rx + d - x).max(0).min(width as i32) as usize;
                allowed.row_mut((py - top) as usize)[..n].fill(false);
            }
        }
    }
    let allowed = protect_margin(
        region,
        x,
        top,
        width,
        (bottom - top) as usize,
        Some(allowed),
    )?
    .unwrap();
    let mut strokes = vec![];
    for (row, &(li, start, stop, mut pos)) in rows.iter().enumerate() {
        for ((ch, _), &advance) in lines[li][start..stop].iter().zip(&widths[li][start..stop]) {
            let g = glyphs
                .get(&glyph_key(region, *ch))
                .context("missing original target glyph")?;
            validate_glyph(g)?;
            let offset = if region.get("font_size").is_some() {
                0
            } else {
                2
            };
            for yy in 0..g.height {
                for xx in 0..g.width {
                    if g.bits[yy * g.width + xx] == b'1' {
                        strokes.push((
                            pos + g.dx + xx as i32,
                            y - top + row as i32 * pitch - clip + offset + g.dy + yy as i32,
                        ));
                    }
                }
            }
            pos += advance;
        }
    }
    if strokes.is_empty()
        || strokes
            .iter()
            .any(|&(xx, _)| xx < 0 || xx as usize >= width)
    {
        return Ok(None);
    }
    for shift in [0, -1, 1, -2, 2] {
        let fits = strokes.iter().all(|&(xx, yy)| {
            let sy = yy + shift;
            sy >= 0
                && (sy as usize) < allowed.height
                && allowed[(sy as usize, xx as usize)]
                && painted.is_none_or(|p| {
                    let py = top + sy;
                    let px = x + xx;
                    py >= 0
                        && px >= 0
                        && (py as usize) < p.height
                        && (px as usize) < p.width
                        && p[(py as usize, px as usize)] != 2
                })
        });
        if fits {
            return Ok(Some((top, clip + top - y - shift, allowed)));
        }
    }
    Ok(None)
}
pub(crate) fn source_uses_only_zero_ink(
    region: &Value,
    cells: &Matrix<u8>,
    cast: bool,
) -> Result<bool> {
    if truthy(&region["vertical"])
        || ndefault(region, "row_pitch", 16)? != 16
        || (!region["shadow"].is_null() && !cast)
        || !["ink", "ink_palette", "background"]
            .iter()
            .all(|k| truthy(&region[*k]))
    {
        return Ok(false);
    }
    let [x, y, w, h] = xywh(region)?;
    if region["advances"].as_array().is_none_or(|v| v.len() != 1)
        || !(0 < h && h <= 16)
        || !(0 <= x
            && x < x + w
            && x + w <= cells.width as i32
            && 0 <= y
            && y < y + h
            && y + h <= cells.height as i32)
    {
        return Ok(false);
    }
    if h < 16
        && COLOR
            .replace_all(region["text"].as_str().unwrap_or(""), "")
            .chars()
            .filter(|&c| is_japanese(c))
            .count()
            < 3
    {
        return Ok(false);
    }
    let ink = unpack_pixels(&region["ink_palette"])?;
    if ink.is_empty() || ink.iter().any(|&v| v != 0) {
        return Ok(false);
    }
    let packed = unpack_pixels(&region["ink"])?;
    let backing = unpack_pixels(&region["background"])?;
    let (w, h) = (w as usize, h as usize);
    if packed.len() * 8 < 16 * w || !(backing.len() == 16 || backing.len() == 16 * w) {
        return Ok(false);
    }
    let footprint = Matrix::new(
        w,
        h,
        unpack_mask(&region["ink"], Some(16 * w))?[..h * w].to_vec(),
    )?;
    let visible = cells.crop([x, y, x + w as i32, y + h as i32]);
    let stride = backing.len() / 16;
    let fill = Matrix::new(
        w,
        h,
        (0..h)
            .flat_map(|yy| {
                let backing = &backing;
                (0..w).map(move |xx| backing[yy * stride + if stride == 1 { 0 } else { xx }])
            })
            .collect(),
    )?;
    let mut owned = footprint.clone();
    if cast {
        if region["shadow"].is_null() || region["shadow"].as_u64() == Some(0) {
            return Ok(false);
        }
        let shade = u8::try_from(natural(&region["shadow"])?)?;
        let projected = if truthy(&region["source_shadow"]) {
            Matrix::new(
                w,
                h,
                unpack_mask(&region["source_shadow"], Some(16 * w))?[..h * w].to_vec(),
            )?
        } else {
            cast_shadow(&footprint)
        };
        let mut real = Matrix::new(w, h, visible.data.iter().map(|&v| v == shade).collect())?;
        for (o, &s) in owned.data.iter_mut().zip(&projected.data) {
            *o |= s;
        }
        if let Some(p) = region["preserved_pixels"]
            .as_array()
            .filter(|a| !a.is_empty())
        {
            if p.len() != 1 {
                return Ok(false);
            }
            let px = number(&p[0][0])?;
            let py = number(&p[0][1])?;
            if px != 0
                || py < 0
                || py as usize >= h
                || owned[(py as usize, 0)]
                || !real[(py as usize, 0)]
            {
                return Ok(false);
            }
            real[(py as usize, 0)] = false;
            owned[(py as usize, 0)] = true;
        }
        if real != projected {
            return Ok(false);
        }
    }
    Ok(footprint.data.iter().filter(|&&v| v).count() == ink.len()
        && footprint
            .data
            .iter()
            .zip(&visible.data)
            .all(|(&a, &b)| a == (b == 0))
        && !fill.data.contains(&0)
        && owned
            .data
            .iter()
            .zip(&fill.data)
            .zip(&visible.data)
            .all(|((&own, &f), &v)| own || f == v))
}

#[cfg(test)]
mod original_oracle {
    use super::*;
    use serde_json::json;
    fn ch(v: &Value) -> char {
        v.as_str().unwrap().chars().next().unwrap()
    }
    fn key(v: &Value) -> GlyphKey {
        if v.is_array() {
            GlyphKey::Sized(v[0].as_u64().unwrap() as usize, ch(&v[1]))
        } else {
            GlyphKey::Default(ch(v))
        }
    }
    fn key_value(k: GlyphKey) -> Value {
        match k {
            GlyphKey::Default(c) => json!(c),
            GlyphKey::Sized(s, c) => json!([s, c]),
        }
    }
    fn glyph(v: &Value) -> Glyph {
        Glyph {
            advance: number(&v[0]).unwrap(),
            dx: number(&v[1]).unwrap(),
            dy: number(&v[2]).unwrap(),
            width: natural(&v[3]).unwrap(),
            height: natural(&v[4]).unwrap(),
            bits: v[5].as_str().unwrap().as_bytes().to_vec(),
        }
    }
    fn gv(v: &Glyph) -> Value {
        json!([
            v.advance,
            v.dx,
            v.dy,
            v.width,
            v.height,
            String::from_utf8(v.bits.clone()).unwrap()
        ])
    }
    fn table(v: &Value) -> GlyphTable {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| (key(&a[0]), glyph(&a[1])))
            .collect()
    }
    fn mat<T: serde::de::DeserializeOwned>(v: &Value) -> Matrix<T> {
        let rows: Vec<Vec<T>> = serde_json::from_value(v.clone()).unwrap();
        let h = rows.len();
        let w = rows.first().map(Vec::len).unwrap_or(0);
        Matrix::new(w, h, rows.into_iter().flatten().collect()).unwrap()
    }
    fn mv<T: serde::Serialize>(v: &Matrix<T>) -> Value {
        json!((0..v.height).map(|y| v.row(y)).collect::<Vec<_>>())
    }
    fn opt_mat<T: serde::de::DeserializeOwned>(v: &Value) -> Option<Matrix<T>> {
        if v.is_null() {
            None
        } else {
            Some(mat(v))
        }
    }
    fn boolv(v: &Value) -> bool {
        v.as_bool().unwrap()
    }
    fn num(v: &Value) -> i32 {
        number(v).unwrap()
    }
    fn nat(v: &Value) -> usize {
        natural(v).unwrap()
    }
    fn ssize(v: &Value) -> Vec<Vec<i32>> {
        serde_json::from_value(v.clone()).unwrap()
    }
    fn style(v: &Value) -> StyledLines {
        serde_json::from_value(v.clone()).unwrap()
    }
    fn t(v: &Value) -> Transparency {
        match v {
            Value::Null => Transparency::None,
            Value::Number(_) => Transparency::Index(nat(v) as u8),
            Value::String(s) => Transparency::Bytes(
                (0..s.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                    .collect(),
            ),
            _ => panic!("test transparency"),
        }
    }
    fn case(kind: &str, i: &Value) -> Result<Value> {
        Ok(match kind {
            "glyph_key" => key_value(glyph_key(&i["region"], ch(&i["char"]))),
            "glyph_bounds" => json!(glyph_bounds(&glyph(&i["glyph"]))),
            "bold_glyph" => gv(&bold_glyph(&glyph(&i["glyph"]))?),
            "inline_styled_lines" => json!(inline_styled_lines(
                &i["region"],
                i["text"].as_str().unwrap()
            )?),
            "source_inline_glyphs" => {
                let (g, s) =
                    source_inline_glyphs(&i["region"], &mat(&i["canvas"]), &table(&i["normal"]))?;
                json!({"glyphs":g.iter().map(|(&k,v)|json!([key_value(k),gv(v)])).collect::<Vec<_>>(),
           "sprites":s.iter().map(|(&k,v)|json!([k,mv(v)])).collect::<Vec<_>>()})
            }
            "render_characters" => {
                // Original is a set; its oracle serializes for comparison by Python
                // string key order. Compare canonical key set without inventing order.
                let out = render_characters(
                    i["regions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|a| (&a[0], a[1].as_str().unwrap())),
                )?;
                let mut v = out.into_iter().map(key_value).collect::<Vec<_>>();
                v.sort_by_cached_key(|k| serde_json::to_string(k).unwrap());
                json!(v)
            }
            "resize_strip" => mv(&resize_strip(
                &mat(&i["canvas"]),
                &i["region"],
                nat(&i["width"]),
            )?),
            "aligned_rows" => {
                let indents: Vec<i32> = serde_json::from_value(i["indents"].clone()).unwrap();
                json!(aligned_rows(
                    &i["region"],
                    &style(&i["lines"]),
                    &table(&i["glyphs"]),
                    num(&i["width"]),
                    boolv(&i["wrap"]),
                    |n| indents[n.min(indents.len() - 1)],
                    boolv(&i["source_edge"]),
                    boolv(&i["center"])
                )?)
            }
            "paragraph_lines" => {
                let l = style(&i["lines"]);
                let w = ssize(&i["widths"]);
                let a: Vec<i32> = serde_json::from_value(i["available"].clone()).unwrap();
                let edges: Vec<Vec<(i32, i32)>> =
                    serde_json::from_value(i["edges"].clone()).unwrap();
                let mut ext = IndexMap::new();
                for ((row, ws), es) in l.iter().zip(&w).zip(&edges) {
                    for (((ch, _), &w), &e) in row.iter().zip(ws).zip(es) {
                        ext.insert((*ch, w), e);
                    }
                }
                json!(paragraph_lines(&l, &w, &a, |c, w| ext[&(c, w)]))
            }
            "protect_margin" => protect_margin(
                &i["region"],
                num(&i["x"]),
                num(&i["y"]),
                nat(&i["width"]),
                nat(&i["height"]),
                opt_mat(&i["allowed"]),
            )?
            .as_ref()
            .map(mv)
            .unwrap_or(Value::Null),
            "fit_baseline" => {
                let rows: Vec<AlignedRow> = serde_json::from_value(i["rows"].clone()).unwrap();
                let p = opt_mat(&i["painted"]);
                fit_baseline_on_background(
                    &i["region"],
                    &rows,
                    &style(&i["lines"]),
                    &ssize(&i["widths"]),
                    &table(&i["glyphs"]),
                    &mat(&i["pixels"]),
                    p.as_ref(),
                    &mat(&i["bg"]),
                    num(&i["x"]),
                    num(&i["y"]),
                    nat(&i["width"]),
                    nat(&i["height"]),
                    num(&i["pitch"]),
                    num(&i["clip"]),
                    &t(&i["transparency"]),
                    num(&i["margin"]),
                )?
                .map(|(a, b, m)| json!([a, b, mv(&m)]))
                .unwrap_or(Value::Null)
            }
            "source_uses_only_zero_ink" => json!(source_uses_only_zero_ink(
                &i["region"],
                &mat(&i["cells"]),
                boolv(&i["cast"])
            )?),
            _ => panic!("unknown original render helper {kind}"),
        })
    }
    #[test]
    #[ignore = "requires the explicitly generated original f788 pure renderer helper oracle"]
    fn original_render_helpers_match_actual_python_calls() {
        let p = std::env::var_os("WINDY_LEGACY_RENDER_HELPER_ORACLE")
            .expect("original render helper oracle");
        let root: Value = serde_json::from_reader(std::fs::File::open(p).unwrap()).unwrap();
        let mut actual = IndexMap::<String, (usize, usize)>::new();
        let mut discrepancies = vec![];
        for c in root["cases"].as_array().unwrap() {
            let k = c["kind"].as_str().unwrap();
            let name = c["name"].as_str().unwrap();
            let expected = &c["expected"];
            let result = case(k, &c["inputs"]);
            let stat = actual.entry(k.into()).or_default();
            stat.0 += 1;
            match result {
                Ok(mut v) => {
                    let mut target = expected["output"].clone();
                    if k == "render_characters" {
                        if let (Some(a), Some(b)) = (v.as_array_mut(), target.as_array_mut()) {
                            a.sort_by_cached_key(|v| serde_json::to_string(v).unwrap());
                            b.sort_by_cached_key(|v| serde_json::to_string(v).unwrap());
                        }
                    }
                    if expected["ok"] != true || v != target {
                        discrepancies
                            .push(json!({"kind":k,"name":name,"expected":expected,"actual":v}));
                    }
                }
                Err(e) => {
                    stat.1 += 1;
                    if expected["ok"] != false || expected["error"].as_str() != Some(&e.to_string())
                    {
                        discrepancies.push(json!({"kind":k,"name":name,"expected":expected,"actual_error":e.to_string()}));
                    }
                }
            }
        }
        eprintln!("original renderer helpers: {:?}", actual);
        assert!(actual.len() >= 11);
        assert!(
            discrepancies.is_empty(),
            "actual original render differences: {}",
            serde_json::to_string(&discrepancies).unwrap()
        );
    }
}
