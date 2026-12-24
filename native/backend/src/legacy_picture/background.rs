//! Direct f788f226 picture/background.py port. Numeric proposal only; the
//! legacy Plate is deliberately not a source-write certificate.
use super::{bitmap::cast_shadow, types::*};
use std::collections::{BTreeMap, BTreeSet};

fn uniform(v: &[u8]) -> Option<u8> {
    let &f = v.first()?;
    v.iter().all(|&x| x == f).then_some(f)
}
fn where_mask(tile: &Matrix<u8>, mask: &Matrix<bool>) -> Vec<u8> {
    tile.data
        .iter()
        .zip(&mask.data)
        .filter_map(|(&p, &v)| v.then_some(p))
        .collect()
}
fn counts(v: &[u8]) -> [usize; 256] {
    let mut c = [0; 256];
    for &x in v {
        c[x as usize] += 1;
    }
    c
}
fn argmax(v: &[usize]) -> usize {
    v.iter()
        .enumerate()
        .fold(
            (0, 0),
            |(i, a), (j, &b)| if b > a { (j, b) } else { (i, a) },
        )
        .0
}
fn not_mask(m: &Matrix<bool>) -> Matrix<bool> {
    Matrix {
        width: m.width,
        height: m.height,
        data: m.data.iter().map(|&x| !x).collect(),
    }
}
fn or_mask(a: &Matrix<bool>, b: &Matrix<bool>) -> Matrix<bool> {
    Matrix {
        width: a.width,
        height: a.height,
        data: a.data.iter().zip(&b.data).map(|(&x, &y)| x || y).collect(),
    }
}
fn free_mask(ink: &Matrix<bool>, shade: &Matrix<bool>) -> Matrix<bool> {
    not_mask(&or_mask(ink, shade))
}
fn same_shape<A, B>(a: &Matrix<A>, b: &Matrix<B>) -> bool {
    a.width == b.width && a.height == b.height
}

// f788 background.py:32–69. The legacy cross-image evidence is a whole
// one-line band; merely overlapping a background cannot create an extra
// candidate. The caller preserves the original whole/P/scale1/non-sheet rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BandKey {
    pub width: usize,
    pub height: usize,
    pub x: i32,
    pub y: i32,
    pub bottom: i32,
    pub boundary_rgb: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExposedBand {
    pub key: BandKey,
    pub rgb: Matrix<Rgb>,
    pub visible: Matrix<bool>,
    pub shadow: Matrix<bool>,
}
impl ExposedBand {
    pub(crate) fn measure(
        pixels: &Matrix<u8>,
        palette: &[Rgb],
        bounds: Bounds,
        ink: &Matrix<bool>,
    ) -> Option<Self> {
        let [x, y, _r, b] = bounds;
        if y == 0 || b as usize >= pixels.height {
            return None;
        }
        let tile = pixels.crop(bounds);
        let shadow = cast_shadow(ink);
        let shade = uniform(&where_mask(&tile, &shadow))?;
        let pen = where_mask(&tile, ink);
        if pen.contains(&shade) {
            return None;
        }
        let band = pixels.crop([0, y, pixels.width as i32, b]);
        let mut visible = Matrix::filled(band.width, band.height, true);
        for (j, i) in tile.coords() {
            visible[(j, x as usize + i)] = !ink[(j, i)] && !shadow[(j, i)];
        }
        let mut covered = [false; 256];
        for p in tile.coords().filter(|&p| ink[p] || shadow[p]) {
            covered[tile[p] as usize] = true;
        }
        if band
            .coords()
            .any(|p| visible[p] && covered[band[p] as usize])
        {
            return None;
        }
        let boundary_rgb = [y - 1, b]
            .into_iter()
            .flat_map(|j| {
                pixels
                    .row(j as usize)
                    .iter()
                    .flat_map(|&v| palette[v as usize])
            })
            .collect();
        Some(Self {
            key: BandKey {
                width: pixels.width,
                height: pixels.height,
                x,
                y,
                bottom: b,
                boundary_rgb,
            },
            rgb: matrix_from_fn(band.width, band.height, |j, i| {
                palette[band[(j, i)] as usize]
            }),
            visible,
            shadow,
        })
    }
    pub(crate) fn combine(bands: &[Self]) -> Option<Matrix<Rgb>> {
        let first = bands.first()?;
        let mut paper = Matrix::filled(first.rgb.width, first.rgb.height, [0; 3]);
        let mut known = Matrix::filled(paper.width, paper.height, false);
        for band in bands {
            if !same_shape(&band.rgb, &paper) {
                return None;
            }
            for p in band.rgb.coords().filter(|&p| band.visible[p]) {
                if known[p] && paper[p] != band.rgb[p] {
                    return None;
                }
            }
            for p in band.rgb.coords().filter(|&p| band.visible[p]) {
                paper[p] = band.rgb[p];
                known[p] = true;
            }
        }
        known.data.iter().all(|&v| v).then_some(paper)
    }
}

// f788 background.py:108–120.
pub(crate) fn same_tone(samples: &[u8], expected: &[u8], palette: &[Rgb]) -> bool {
    if samples == expected {
        return true;
    }
    let mut max = 0;
    let mut expanded = true;
    // 5-bit expanded levels are np.rint(i*255/31). The denominator is odd,
    // hence there are no .5 ties in this fixed sequence.
    let levels = (0..32)
        .map(|i| ((i * 255 + 15) / 31) as u8)
        .collect::<BTreeSet<_>>();
    for (&a, &b) in samples.iter().zip(expected.iter().cycle()) {
        for (&x, &y) in palette[a as usize].iter().zip(&palette[b as usize]) {
            let delta = x.abs_diff(y);
            max = max.max(delta);
            if delta > 8 && (!levels.contains(&x) || !levels.contains(&y)) {
                expanded = false;
            }
        }
    }
    max <= 8 || (max == 9 && expanded)
}

// f788 background.py:123–144.
pub(crate) fn scanlines(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    tile: &Matrix<u8>,
    free: &Matrix<bool>,
    palette: &[Rgb],
) -> Option<Matrix<u8>> {
    let [x, y, r, b] = bounds;
    if (0..free.height).any(|j| !free.row(j).iter().any(|&v| v)) {
        let visible = where_mask(tile, free);
        let paper = uniform(&visible)?;
        if x == 0 || r as usize == pixels.width {
            return None;
        }
        for j in 0..free.height {
            if !free.row(j).iter().any(|&v| v)
                && (pixels[(y as usize + j, (x - 1) as usize)] != paper
                    || pixels[(y as usize + j, r as usize)] != paper)
            {
                return None;
            }
        }
        return Some(Matrix::filled(tile.width, tile.height, paper));
    }
    let mut samples = (0..tile.height)
        .map(|j| tile[(j, free.row(j).iter().position(|&x| x).unwrap())])
        .collect::<Vec<_>>();
    if tile
        .coords()
        .any(|(j, i)| free[(j, i)] && tile[(j, i)] != samples[j])
    {
        let pos = tile
            .coords()
            .filter(|&(j, i)| free[(j, i)])
            .collect::<Vec<_>>();
        let vals = pos.iter().map(|&p| tile[p]).collect::<Vec<_>>();
        let refs = pos.iter().map(|&(j, _)| samples[j]).collect::<Vec<_>>();
        if !same_tone(&vals, &refs, palette) {
            return None;
        }
        for j in 0..tile.height {
            let mut c = [0usize; 256];
            for i in 0..tile.width {
                if free[(j, i)] {
                    c[tile[(j, i)] as usize] += 1;
                }
            }
            samples[j] = argmax(&c) as u8;
        }
    }
    let mut base = tile.clone();
    for j in 0..tile.height {
        for i in 0..tile.width {
            if !free[(j, i)] {
                base[(j, i)] = samples[j];
            }
        }
    }
    let _ = b;
    Some(base)
}

// f788 background.py:147–170.
pub(crate) fn two_tone(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    free: &Matrix<bool>,
    colors: [u8; 2],
) -> Option<Matrix<u8>> {
    let [x, y, right, bottom] = bounds;
    let top = (y - 2).max(0);
    let tile = pixels.crop([x, top, right, bottom + 2]);
    let mut support = Matrix {
        width: tile.width,
        height: tile.height,
        data: tile.data.iter().map(|&v| colors.contains(&v)).collect(),
    };
    for j in 0..free.height {
        for i in 0..free.width {
            support[((y - top) as usize + j, i)] = free[(j, i)];
        }
    }
    let bits = Matrix {
        width: tile.width,
        height: tile.height,
        data: tile
            .data
            .iter()
            .map(|&v| i8::from(v == colors[1]))
            .collect(),
    };
    let mut rows = vec![-1i8; tile.height];
    let mut cols = vec![-1i8; tile.width];
    let sums = (0..tile.height)
        .map(|j| support.row(j).iter().filter(|&&v| v).count())
        .collect::<Vec<_>>();
    if rows.is_empty() || cols.is_empty() {
        return None;
    }
    rows[argmax(&sums)] = 0;
    while rows.contains(&-1) || cols.contains(&-1) {
        // NumPy advanced indexing collects these coordinate pairs before
        // assignment. Repeated indices receive the last row-major value.
        let known = tile
            .coords()
            .filter(|&(j, i)| support[(j, i)] && rows[j] >= 0 && cols[i] < 0)
            .collect::<Vec<_>>();
        for &(j, i) in &known {
            cols[i] = bits[(j, i)] ^ rows[j];
        }
        let more = tile
            .coords()
            .filter(|&(j, i)| support[(j, i)] && rows[j] < 0 && cols[i] >= 0)
            .collect::<Vec<_>>();
        for &(j, i) in &more {
            rows[j] = bits[(j, i)] ^ cols[i];
        }
        if known.is_empty() && more.is_empty() {
            return None;
        }
    }
    if rows.iter().all(|&v| v == rows[0]) || cols.iter().all(|&v| v == cols[0]) {
        return None;
    }
    let mut result = Matrix::filled(tile.width, tile.height, 0u8);
    for (j, &a) in rows.iter().enumerate() {
        for (i, &b) in cols.iter().enumerate() {
            result[(j, i)] = colors[(a ^ b) as usize];
        }
    }
    if tile.coords().any(|p| support[p] && tile[p] != result[p]) {
        return None;
    }
    Some(result.crop([0, y - top, right - x, bottom - top]))
}

// f788 background.py:302–313, OUTLINES in bitmap.py:306–309.
pub(crate) fn rims(ink: &Matrix<bool>, radius: usize) -> Vec<(usize, Matrix<bool>)> {
    let mut out = vec![];
    for (count, r, dist) in [(4usize, 1usize, 1i32), (8, 1, 2), (20, 2, 5)] {
        if r != radius {
            continue;
        }
        let mut rim = Matrix::filled(ink.width, ink.height, false);
        for (y, x) in ink.coords().filter(|&p| ink[p]) {
            for dy in -(r as i32)..=r as i32 {
                for dx in -(r as i32)..=r as i32 {
                    let d = dx * dx + dy * dy;
                    if d == 0 || d > dist {
                        continue;
                    }
                    let (j, i) = (y as i32 - dy, x as i32 - dx);
                    if j >= 0
                        && i >= 0
                        && (j as usize) < ink.height
                        && (i as usize) < ink.width
                        && !ink[(j as usize, i as usize)]
                    {
                        rim[(j as usize, i as usize)] = true;
                    }
                }
            }
        }
        out.push((count, rim));
    }
    out
}

// f788 background.py:72–105.
pub(crate) fn border_art(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    ink: &Matrix<bool>,
    shadow: &Matrix<bool>,
    shade: Option<u8>,
) -> Option<(Matrix<u8>, Vec<(usize, usize)>)> {
    let [x, y, r, b] = bounds;
    let tile = pixels.crop(bounds);
    let free = free_mask(ink, shadow);
    let visible = tile
        .coords()
        .filter(|&(j, i)| {
            j >= 1 && j + 1 < tile.height && i >= 2 && i + 2 < tile.width && free[(j, i)]
        })
        .map(|p| tile[p])
        .collect::<Vec<_>>();
    let paper = uniform(&visible)?;
    let mut marks = Matrix::filled(tile.width, tile.height, false);
    for p in tile.coords() {
        marks[p] = (free[p] && tile[p] != paper)
            || shade.is_some_and(|s| shadow[p] && tile[p] != paper && tile[p] != s);
    }
    if !marks.data.iter().any(|&v| v) {
        return None;
    }
    let mut remaining = marks.clone();
    for (row, outside) in [(0usize, y - 1), (tile.height - 1, b)] {
        if outside < 0 || outside >= pixels.height as i32 {
            continue;
        }
        for i in 0..tile.width {
            if marks[(row, i)] {
                if [-1i32, 0, 1].into_iter().any(|d| {
                    pixels[(
                        outside as usize,
                        (x + i as i32 + d).clamp(0, pixels.width as i32 - 1) as usize,
                    )] == tile[(row, i)]
                }) {
                    remaining[(row, i)] = false;
                }
            }
        }
    }
    let pen = where_mask(&tile, ink);
    for (lo, hi, outside) in [
        (0usize, 2usize.min(tile.width), x - 1),
        (tile.width.saturating_sub(2), tile.width, r),
    ] {
        if outside < 0 || outside >= pixels.width as i32 {
            continue;
        }
        let positions = tile
            .coords()
            .filter(|&(j, i)| lo <= i && i < hi && remaining[(j, i)])
            .collect::<Vec<_>>();
        if positions.is_empty() {
            continue;
        }
        let adjacent = (y..b)
            .map(|j| pixels[(j as usize, outside as usize)])
            .collect::<Vec<_>>();
        let visible = positions.iter().map(|&p| tile[p]).collect::<Vec<_>>();
        let uniform_edge = uniform(&adjacent).is_some_and(|c| visible.iter().all(|&v| v == c));
        let diverse_edge = uniform(&pen).is_some()
            && adjacent.iter().collect::<BTreeSet<_>>().len() >= 3
            && visible.iter().all(|v| !pen.contains(v))
            && positions.iter().all(|&(j, _)| {
                [-1i32, 0, 1].into_iter().any(|d| {
                    adjacent[(j as i32 + d).clamp(0, tile.height as i32 - 1) as usize] != paper
                })
            });
        if uniform_edge || diverse_edge {
            for j in 0..tile.height {
                for i in lo..hi {
                    remaining[(j, i)] = false;
                }
            }
        }
    }
    if remaining.data.iter().any(|&v| v) {
        return None;
    }
    let points = tile
        .coords()
        .filter(|&p| marks[p])
        .map(|(j, i)| (i, j))
        .collect();
    let base = Matrix {
        width: tile.width,
        height: tile.height,
        data: tile
            .data
            .iter()
            .zip(&marks.data)
            .map(|(&p, &m)| if m { p } else { paper })
            .collect(),
    };
    Some((base, points))
}

// f788 background.py:173–199.
pub(crate) fn repeat_plate(
    band: &Matrix<u8>,
    area: Bounds,
    phases: &Matrix<usize>,
    tile: &Matrix<u8>,
    free: &Matrix<bool>,
    row_period: Option<usize>,
) -> Option<Matrix<u8>> {
    let [x, y, _, _] = area;
    let mut keep = Matrix::filled(band.width, band.height, true);
    if let Some(period) = row_period {
        for j in 0..tile.height {
            let seen = (0..tile.width)
                .filter(|&i| free[(j, i)])
                .map(|i| tile[(j, i)])
                .collect::<Vec<_>>();
            if seen.len() >= period {
                if let Some(v) = uniform(&seen) {
                    for i in 0..band.width {
                        keep[(j, i)] = band[(j, i)] == v;
                    }
                }
            }
        }
    }
    for (j, i) in tile.coords() {
        keep[(y as usize + j, x as usize + i)] = free[(j, i)];
    }
    let n = *phases.data.iter().max()? + 1;
    let mut votes = vec![[0usize; 256]; n];
    for p in band.coords().filter(|&p| keep[p]) {
        votes[phases[p]][band[p] as usize] += 1;
    }
    let mut paper = [false; 256];
    let mut covered = [false; 256];
    for p in tile.coords() {
        if free[p] {
            paper[tile[p] as usize] = true;
        } else {
            covered[tile[p] as usize] = true;
        }
    }
    for v in &mut votes {
        let seen = (0..256).any(|i| paper[i] && v[i] > 0);
        for i in 0..256 {
            if !(if seen { paper[i] } else { !covered[i] }) {
                v[i] = 0;
            }
        }
    }
    let mut plate = Matrix::filled(tile.width, tile.height, 0u8);
    for (j, i) in tile.coords() {
        let v = &votes[phases[(y as usize + j, x as usize + i)]];
        let best = argmax(v);
        if free[(j, i)] {
            if tile[(j, i)] != best as u8 {
                return None;
            }
        } else if v[best] < 2 || 2 * v[best] <= v.iter().sum::<usize>() {
            return None;
        }
        plate[(j, i)] = best as u8;
    }
    Some(plate)
}

fn matrix_from_fn<T>(
    width: usize,
    height: usize,
    mut f: impl FnMut(usize, usize) -> T,
) -> Matrix<T> {
    let mut data = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            data.push(f(y, x));
        }
    }
    Matrix {
        width,
        height,
        data,
    }
}
// f788 background.py:202–241.
pub(crate) fn periodic(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    tile: &Matrix<u8>,
    free: &Matrix<bool>,
) -> Option<(Matrix<u8>, usize)> {
    let [left, top, right, bottom] = bounds;
    let width = (right - left) as usize;
    let visible = free.data.iter().filter(|&&x| x).count();
    'periods: for period in 2..=64usize.min(pixels.width.min(pixels.height) / 2) {
        let p = period as i32;
        let mut pairs = 0;
        for j in 0..tile.height {
            for i in period..tile.width {
                if free[(j, i)] && free[(j, i - period)] {
                    if tile[(j, i)] != tile[(j, i - period)] {
                        continue 'periods;
                    }
                    pairs += 1;
                }
            }
        }
        if pairs < period {
            let peer = [left - p, left + p]
                .into_iter()
                .filter(|&x| 0 <= x && x <= pixels.width as i32 - width as i32)
                .any(|x| {
                    let other = pixels.crop([x, top, x + width as i32, bottom]);
                    2 * tile
                        .coords()
                        .filter(|&q| free[q] && other[q] == tile[q])
                        .count()
                        >= visible
                });
            if !peer {
                continue;
            }
        }
        let y0 = (top - 3 * p).max(0);
        let x0 = (left - 8 * p).max(0);
        let band = pixels.crop([x0, y0, right + 8 * p, bottom + 3 * p]);
        let area = [left - x0, top - y0, right - x0, bottom - y0];
        let phases = matrix_from_fn(band.width, band.height, |y, x| {
            (y % period) * period + x % period
        });
        if let Some(base) = repeat_plate(&band, area, &phases, tile, free, None) {
            return Some((base, period));
        }
        if pairs >= period {
            let strip = band.crop([0, area[1], band.width as i32, area[3]]);
            let phases = matrix_from_fn(strip.width, strip.height, |y, x| y * period + x % period);
            if let Some(base) = repeat_plate(
                &strip,
                [area[0], 0, area[2], strip.height as i32],
                &phases,
                tile,
                free,
                Some(period),
            ) {
                return Some((base, period));
            }
            for slope in [-1i32, 1] {
                let phases = matrix_from_fn(band.width, band.height, |y, x| {
                    ((x % period) as i32 + slope * y as i32).rem_euclid(p) as usize
                });
                if let Some(base) = repeat_plate(&band, area, &phases, tile, free, None) {
                    return Some((base, period));
                }
            }
        }
    }
    None
}

// f788 background.py:244–299.
pub(crate) fn layered(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    tile: &Matrix<u8>,
    free: &Matrix<bool>,
) -> Option<Matrix<u8>> {
    let [mut x, mut y, _, _] = bounds;
    let hidden = tile.coords().filter(|&p| !free[p]).collect::<Vec<_>>();
    let cut = [
        hidden.iter().map(|p| p.1).min()? as i32,
        hidden.iter().map(|p| p.0).min()? as i32,
        hidden.iter().map(|p| p.1).max()? as i32 + 1,
        hidden.iter().map(|p| p.0).max()? as i32 + 1,
    ];
    let original = tile;
    let tile = tile.crop(cut);
    let free = free.crop(cut);
    x += cut[0];
    y += cut[1];
    if (0..tile.height).any(|j| !free.row(j).iter().any(|&v| v))
        || (0..tile.width).any(|i| !(0..tile.height).any(|j| free[(j, i)]))
    {
        return None;
    }
    for axis in [0, 1] {
        let n = if axis == 0 { tile.width } else { tile.height };
        let mut lows = Vec::new();
        let mut highs = Vec::new();
        for i in 0..n {
            let vals = tile
                .coords()
                .filter(|&(j, k)| free[(j, k)] && (if axis == 0 { k } else { j }) == i)
                .map(|p| tile[p])
                .collect::<Vec<_>>();
            lows.push(*vals.iter().min().unwrap_or(&255));
            highs.push(*vals.iter().max().unwrap_or(&0));
        }
        let uniform_colors = lows
            .iter()
            .zip(&highs)
            .filter_map(|(&a, &b)| (a == b).then_some(a))
            .collect::<BTreeSet<_>>();
        for color in uniform_colors {
            let span = lows
                .iter()
                .zip(&highs)
                .map(|(&a, &b)| a == b && a == color)
                .collect::<Vec<_>>();
            if span.iter().filter(|&&v| v).count() < 2
                || span.windows(2).filter(|a| a[0] != a[1]).count() != 1
            {
                continue;
            }
            let mask = matrix_from_fn(tile.width, tile.height, |j, i| {
                span[if axis == 0 { i } else { j }]
            });
            let visible = matrix_from_fn(tile.width, tile.height, |j, i| {
                free[(j, i)] && !mask[(j, i)]
            });
            let vals = where_mask(&tile, &visible);
            if vals.contains(&color) || vals.iter().collect::<BTreeSet<_>>().len() < 2 {
                continue;
            }
            let band = pixels.crop([0, y, pixels.width as i32, y + tile.height as i32]);
            let mut known = or_mask(&free, &mask);
            let mut plate = matrix_from_fn(tile.width, tile.height, |j, i| {
                if mask[(j, i)] {
                    color
                } else {
                    tile[(j, i)]
                }
            });
            let paper = vals.iter().copied().collect::<BTreeSet<_>>();
            let required = vals.len();
            let mut conflict = false;
            for offset in 0..=band.width.saturating_sub(tile.width) {
                if (offset as i32 - x).abs() < 2 {
                    continue;
                }
                let other = band.crop([
                    offset as i32,
                    0,
                    (offset + tile.width) as i32,
                    tile.height as i32,
                ]);
                let observed = matrix_from_fn(tile.width, tile.height, |j, i| {
                    paper.contains(&other[(j, i)]) && !mask[(j, i)]
                });
                if 2 * tile.coords().filter(|&p| observed[p] && visible[p]).count() < required
                    || tile
                        .coords()
                        .any(|p| observed[p] && visible[p] && other[p] != tile[p])
                {
                    continue;
                }
                if tile
                    .coords()
                    .any(|p| observed[p] && known[p] && other[p] != plate[p])
                {
                    conflict = true;
                    break;
                }
                for p in tile.coords().filter(|&p| observed[p]) {
                    plate[p] = other[p];
                    known[p] = true;
                }
            }
            if !conflict && known.data.iter().all(|&v| v) {
                let mut result = original.clone();
                for (j, i) in plate.coords() {
                    result[(cut[1] as usize + j, cut[0] as usize + i)] = plate[(j, i)];
                }
                return Some(result);
            }
        }
    }
    None
}

struct Background {
    base: Option<Matrix<u8>>,
    edge: usize,
    shadow: Matrix<bool>,
    protected: Vec<(usize, usize)>,
    repeated: bool,
}
// f788 background.py:315–406. Preserve original generator first-accepted
// ordering: the visitor may stop at the first valid legacy Plate.
fn backgrounds(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    ink: &Matrix<bool>,
    palette: &[Rgb],
    outline: usize,
    mut visitor: impl FnMut(Background) -> Option<Plate>,
) -> Option<Plate> {
    let [x, y, r, b] = bounds;
    let tile = pixels.crop(bounds);
    let mut repeats = vec![];
    let variants = if outline > 0 {
        rims(ink, outline)
    } else {
        vec![
            (0, Matrix::filled(ink.width, ink.height, false)),
            (0, cast_shadow(ink)),
        ]
    };
    for (edge, mut shadow) in variants {
        let mut shade = None;
        if shadow.data.iter().any(|&v| v) {
            let shades = where_mask(&tile, &shadow);
            shade = Some(argmax(&counts(&shades)) as u8);
            if where_mask(&tile, ink).iter().any(|&v| Some(v) == shade) {
                continue;
            }
            if edge != 0 && uniform(&shades).is_none() {
                let actual =
                    matrix_from_fn(tile.width, tile.height, |j, i| Some(tile[(j, i)]) == shade);
                let free = where_mask(&tile, &free_mask(ink, &actual));
                let pen = where_mask(&tile, ink);
                let diff = shadow
                    .data
                    .iter()
                    .zip(&actual.data)
                    .filter(|(a, b)| a != b)
                    .count();
                let n = shadow.data.iter().filter(|&&v| v).count();
                if uniform(&free).is_none()
                    || uniform(&pen).is_none()
                    || 32 * diff > n
                    || pixels.data.iter().filter(|&&v| v != free[0]).count()
                        != actual.data.iter().filter(|&&v| v).count()
                            + ink.data.iter().filter(|&&v| v).count()
                {
                    continue;
                }
                if let Some(p) = visitor(Background {
                    base: Some(Matrix::filled(tile.width, tile.height, free[0])),
                    edge,
                    shadow: actual,
                    protected: vec![],
                    repeated: false,
                }) {
                    return Some(p);
                }
                continue;
            }
        }
        let mut free = free_mask(ink, &shadow);
        if edge == 0 && shade.is_some() {
            let actual =
                matrix_from_fn(tile.width, tile.height, |j, i| Some(tile[(j, i)]) == shade);
            let supported = matrix_from_fn(tile.width, tile.height, |j, i| {
                actual[(j, i)] && shadow[(j, i)]
            });
            let extra = matrix_from_fn(tile.width, tile.height, |j, i| {
                actual[(j, i)] && !shadow[(j, i)]
            });
            let diff = actual
                .data
                .iter()
                .zip(&shadow.data)
                .filter(|(a, b)| a != b)
                .count();
            if diff < supported.data.iter().filter(|&&v| v).count() {
                let extra_pts = extra.coords().filter(|&q| extra[q]).collect::<Vec<_>>();
                let mut aligned = extra_pts.is_empty()
                    || (extra_pts.len() > 1
                        && (extra_pts.iter().all(|p| p.0 == extra_pts[0].0)
                            || extra_pts.iter().all(|p| p.1 == extra_pts[0].1)));
                if !aligned {
                    aligned = extra_pts.iter().all(|&(j, i)| {
                        (-1i32..=1).any(|dy| {
                            (-1i32..=1).any(|dx| {
                                let (yy, xx) = (j as i32 + dy, i as i32 + dx);
                                yy >= 0
                                    && xx >= 0
                                    && (yy as usize) < tile.height
                                    && (xx as usize) < tile.width
                                    && (supported[(yy as usize, xx as usize)]
                                        || ink[(yy as usize, xx as usize)])
                            })
                        })
                    });
                }
                if aligned {
                    let paper = where_mask(&tile, &free_mask(ink, &actual));
                    if let Some(c) = uniform(&paper) {
                        if let Some(p) = visitor(Background {
                            base: Some(Matrix::filled(tile.width, tile.height, c)),
                            edge,
                            shadow: actual,
                            protected: vec![],
                            repeated: false,
                        }) {
                            return Some(p);
                        }
                        continue;
                    }
                    for q in extra.coords().filter(|&q| extra[q]) {
                        shadow[q] = true;
                        free[q] = false;
                    }
                }
            }
        }
        let mut protected = vec![];
        let mut base = scanlines(pixels, bounds, &tile, &free, palette);
        if base.is_none() {
            if let Some((bg, marks)) = border_art(pixels, bounds, ink, &shadow, shade) {
                base = Some(bg);
                protected = marks;
            }
        }
        if base.is_none() {
            let vals = where_mask(&tile, &free);
            let freq = counts(&vals);
            let colors = (0..256)
                .filter(|&i| freq[i] > 0)
                .map(|i| i as u8)
                .collect::<Vec<_>>();
            let pen = where_mask(&tile, ink);
            if colors.len() == 2 {
                let (a, c) = (colors[0], colors[1]);
                let (na, nc) = (freq[a as usize], freq[c as usize]);
                if na.min(nc) == 1
                    && shadow.data.iter().any(|&v| v)
                    && uniform(&where_mask(&tile, &shadow)).is_some()
                    && pen.iter().all(|v| !colors.contains(v))
                {
                    // np.argmax returns the first max; tie order is unique sorted colour.
                    let dominant = if na >= nc { a } else { c };
                    let bg = matrix_from_fn(tile.width, tile.height, |j, i| {
                        if free[(j, i)] {
                            tile[(j, i)]
                        } else {
                            dominant
                        }
                    });
                    protected = bg
                        .coords()
                        .filter(|&q| bg[q] != dominant)
                        .map(|(j, i)| (i, j))
                        .collect();
                    base = Some(bg);
                } else {
                    base = two_tone(pixels, bounds, &free, [a, c]);
                }
                if base.is_none()
                    && shade.is_none()
                    && uniform(&pen).is_some()
                    && pen.iter().all(|v| !colors.contains(v))
                {
                    // two-element counts.argsort()[::-1] gives the higher colour on ties.
                    let (paper, accent) = if na > nc { (a, c) } else { (c, a) };
                    let points = tile
                        .coords()
                        .filter(|&q| tile[q] == accent)
                        .collect::<Vec<_>>();
                    if !points.is_empty() {
                        let ymin = points.iter().map(|v| v.0).min().unwrap();
                        let ymax = points.iter().map(|v| v.0).max().unwrap();
                        let xmin = points.iter().map(|v| v.1).min().unwrap();
                        let xmax = points.iter().map(|v| v.1).max().unwrap();
                        let inside =
                            ink.crop([xmin as i32, ymin as i32, xmax as i32 + 1, ymax as i32 + 1]);
                        if xmax - xmin <= tile.height
                            && inside.data.iter().any(|&v| v)
                            && (xmin..=xmax)
                                .all(|i| tile[(ymin, i)] == accent && tile[(ymax, i)] == accent)
                            && (ymin..=ymax).all(|j| tile[(j, xmin)] == accent)
                            && inside.row(0).iter().all(|&v| !v)
                            && inside.row(inside.height - 1).iter().all(|&v| !v)
                        {
                            base = Some(matrix_from_fn(tile.width, tile.height, |j, i| {
                                if ink[(j, i)] {
                                    paper
                                } else {
                                    tile[(j, i)]
                                }
                            }));
                            protected = points.into_iter().map(|(j, i)| (i, j)).collect();
                        }
                    }
                }
            }
            if base.is_none() && colors.len() > 1 && pen.iter().all(|v| !colors.contains(v)) {
                repeats.push((free, edge, shadow.clone()));
            }
        }
        if base.is_some() {
            if let Some(p) = visitor(Background {
                base,
                edge,
                shadow,
                protected,
                repeated: false,
            }) {
                return Some(p);
            }
        }
    }
    for (free, edge, shadow) in repeats {
        if let Some((plate, period)) = periodic(pixels, bounds, &tile, &free) {
            let border = tile.height / 2;
            let mut margin_rows = vec![];
            if pixels.width >= border * 2 && border > 0 {
                for yy in (y - 2).max(0)..y {
                    margin_rows.push(&pixels.row(yy as usize)[border..pixels.width - border]);
                }
                for yy in b..(b + 2).min(pixels.height as i32) {
                    margin_rows.push(&pixels.row(yy as usize)[border..pixels.width - border]);
                }
            }
            let witnessed = pixels.width.saturating_sub(2 * border) >= 2 * period
                && margin_rows.iter().any(|row| {
                    row.len() >= period
                        && (period..row.len()).all(|i| row[i] == row[i - period])
                        && uniform(row).is_none()
                });
            if let Some(p) = visitor(Background {
                base: Some(plate),
                edge,
                shadow,
                protected: vec![],
                repeated: !witnessed,
            }) {
                return Some(p);
            }
        } else if let Some(p) = visitor(Background {
            base: layered(pixels, bounds, &tile, &free),
            edge,
            shadow,
            protected: vec![],
            repeated: true,
        }) {
            return Some(p);
        }
    }
    let _ = (x, r);
    None
}

// f788 background.py:21–29 / 409–433.
pub(crate) fn plate_from_rgb(
    tile: &Matrix<u8>,
    palette: &[Rgb],
    exposed: &[u8],
    covered: &Matrix<bool>,
    paper: &Matrix<Rgb>,
    shadow: &Matrix<bool>,
) -> Option<Plate> {
    // The legacy reader chooses the last sorted *observed* index for an RGB
    // alias. This is intentionally its proposal, not a modern write proof.
    let lookup = exposed
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|i| (palette[i as usize], i))
        .collect::<BTreeMap<_, _>>();
    let mut bg = tile.clone();
    for q in tile.coords().filter(|&q| covered[q]) {
        bg[q] = *lookup.get(&paper[q])?;
    }
    let shade = shadow.coords().find(|&q| shadow[q]).map(|q| tile[q]);
    Some(Plate::new(bg, shade, shadow.clone(), 0))
}
pub(crate) fn window_paper(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    ink: &Matrix<bool>,
    palette: &[Rgb],
    windows: &[Matrix<Rgb>],
) -> Option<Plate> {
    let [x, y, _, _] = bounds;
    let tile = pixels.crop(bounds);
    let shadow = cast_shadow(ink);
    let visible = free_mask(ink, &shadow);
    let shades = where_mask(&tile, &shadow);
    let paper_idx = where_mask(&tile, &visible);
    let shade = uniform(&shades)?;
    if paper_idx.iter().collect::<BTreeSet<_>>().len() < 2
        || where_mask(&tile, ink).contains(&shade)
        || paper_idx.contains(&shade)
    {
        return None;
    }
    let mut found = None;
    for window in windows {
        for tiled in [false, true] {
            let mut paper = Matrix::filled(tile.width, tile.height, [0; 3]);
            let mut valid = true;
            for (j, i) in tile.coords() {
                let (yy, xx) = if tiled {
                    ((y as usize + j) % 32, (x as usize + i) % 32)
                } else {
                    (
                        (2 * (y as usize + j) + 1) * 16 / pixels.height,
                        (2 * (x as usize + i) + 1) * 16 / pixels.width,
                    )
                };
                if yy >= window.height || xx >= window.width {
                    valid = false;
                    break;
                }
                paper[(j, i)] = window[(yy, xx)];
            }
            if !valid
                || tile
                    .coords()
                    .any(|q| visible[q] && paper[q] != palette[tile[q] as usize])
            {
                continue;
            }
            if found.as_ref().is_some_and(|p| p != &paper) {
                return None;
            }
            found = Some(paper);
        }
    }
    found.and_then(|p| plate_from_rgb(&tile, palette, &paper_idx, &not_mask(&visible), &p, &shadow))
}

// f788 background.py:436–493. First acceptable old complete model wins.
pub(crate) fn prove_background(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    ink: &Matrix<bool>,
    palette: &[Rgb],
    outline: usize,
    tables: Option<&SystemTables>,
) -> Option<Plate> {
    let tile = pixels.crop(bounds);
    if !same_shape(&tile, ink) || ink.data.iter().all(|&v| !v) {
        return None;
    }
    let pen = where_mask(&tile, ink);
    if outline == 2 {
        let cast = cast_shadow(ink);
        let shades = where_mask(&tile, &cast);
        if let Some(shade) = uniform(&shades) {
            let all = or_mask(ink, &cast);
            for (edge, rim) in rims(&all, 1) {
                let border = where_mask(&tile, &rim);
                let paper = where_mask(&tile, &free_mask(&all, &rim));
                if let (Some(border), Some(paper)) = (uniform(&border), uniform(&paper)) {
                    let colors = [shade, border, paper].into_iter().collect::<BTreeSet<_>>();
                    if colors.len() == 3 && pen.iter().all(|v| !colors.contains(v)) {
                        let mut p = Plate::new(
                            Matrix::filled(tile.width, tile.height, paper),
                            Some(border),
                            or_mask(&rim, &cast),
                            edge,
                        );
                        p.inner_shadow = Some(shade);
                        return Some(p);
                    }
                }
            }
        }
    }
    if let Some(p) = backgrounds(pixels, bounds, ink, palette, outline, |q| {
        let Background {
            base,
            edge,
            mut shadow,
            protected,
            repeated,
        } = q;
        let base = base?;
        if tile.coords().any(|p| ink[p] && tile[p] == base[p]) {
            return None;
        }
        if outline == 0 && !shadow.data.iter().any(|&v| v) && uniform(&base.data).is_none() {
            let cast = cast_shadow(ink);
            let paper = where_mask(&tile, &free_mask(ink, &cast));
            let cast_color = uniform(&where_mask(&tile, &cast));
            if let (Some(paper), Some(shade)) = (uniform(&paper), cast_color) {
                if shade != paper && !pen.contains(&shade) {
                    return Some(Plate::new(
                        Matrix::filled(tile.width, tile.height, paper),
                        Some(shade),
                        cast,
                        0,
                    ));
                }
            }
        }
        let mut shade = None;
        if shadow.data.iter().any(|&v| v) {
            let seen = matrix_from_fn(tile.width, tile.height, |j, i| {
                shadow[(j, i)] && tile[(j, i)] != base[(j, i)]
            });
            if 2 * seen.data.iter().filter(|&&v| v).count()
                < shadow.data.iter().filter(|&&v| v).count()
            {
                return None;
            }
            let shades = where_mask(&tile, &seen);
            let mut min = [255u8; 3];
            let mut max = [0u8; 3];
            for &v in &shades {
                for i in 0..3 {
                    min[i] = min[i].min(palette[v as usize][i]);
                    max[i] = max[i].max(palette[v as usize][i]);
                }
            }
            let spread = (0..3).map(|i| max[i] - min[i]).max().unwrap() as usize;
            let mut contrast = 0usize;
            let mut n = 0;
            for q in tile.coords().filter(|&q| ink[q]) {
                contrast += (0..3)
                    .map(|i| palette[tile[q] as usize][i].abs_diff(palette[base[q] as usize][i]))
                    .max()
                    .unwrap() as usize;
                n += 1;
            }
            if 2 * spread * n > contrast {
                return None;
            }
            shade = Some(argmax(&counts(&shades)) as u8);
            shadow = seen;
        }
        let mut p = Plate::new(base, shade, shadow, edge);
        p.protected = protected;
        p.sampled_repeat = repeated;
        Some(p)
    }) {
        return Some(p);
    }
    if outline == 0 && uniform(&pen).is_some() {
        let freq = counts(&where_mask(&tile, &not_mask(ink)));
        let colors = (0..256)
            .filter(|&i| freq[i] > 0)
            .map(|i| i as u8)
            .collect::<Vec<_>>();
        if colors.len() == 2 && pen.iter().all(|v| !colors.contains(v)) {
            let (a, b) = (colors[0], colors[1]);
            let (paper, dark) = if freq[a as usize] > freq[b as usize] {
                (a, b)
            } else {
                (b, a)
            };
            let holes = matrix_from_fn(tile.width, tile.height, |j, i| tile[(j, i)] == dark);
            if !holes.coords().any(|q| {
                holes[q]
                    && (q.0 == 0 || q.0 + 1 == tile.height || q.1 == 0 || q.1 + 1 == tile.width)
            }) && (0..3).all(|i| palette[dark as usize][i] <= palette[paper as usize][i])
            {
                let exposed = matrix_from_fn(tile.width, tile.height, |j, i| tile[(j, i)] == paper);
                let cast = cast_shadow(ink);
                let touches = holes.coords().any(|(j, i)| {
                    holes[(j, i)]
                        && !cast[(j, i)]
                        && (exposed[((j + 1) % tile.height, i)]
                            || exposed[((j + tile.height - 1) % tile.height, i)]
                            || exposed[(j, (i + 1) % tile.width)]
                            || exposed[(j, (i + tile.width - 1) % tile.width)])
                });
                if !touches {
                    let mut p = Plate::new(
                        Matrix::filled(tile.width, tile.height, paper),
                        Some(dark),
                        holes,
                        0,
                    );
                    p.source_only = true;
                    return Some(p);
                }
            }
        }
    }
    if outline == 0 {
        if let Some(t) = tables {
            return window_paper(pixels, bounds, ink, palette, &t.windows);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_palette_tone_and_cast_rim_math() {
        let colors = [[0, 0, 0], [8, 8, 8], [9, 9, 9], [16, 16, 16], [25, 25, 25]];
        assert!(same_tone(&[0], &[1], &colors));
        assert!(!same_tone(&[0], &[2], &colors)); // both endpoints must be expanded levels
        assert!(!same_tone(&[2], &[0], &colors));
        let levels = [[8; 3], [16; 3], [17; 3], [25; 3]];
        assert!(same_tone(&[0], &[1], &levels));
        assert!(!same_tone(&[0], &[2], &levels));
        assert!(!same_tone(&[2], &[0], &levels));
        assert!(same_tone(&[1], &[3], &levels));
        assert!(same_tone(&[3], &[1], &levels));
        assert!(same_tone(&[4], &[3], &colors)); // 25 and 16: real expanded levels
        let mut ink = Matrix::filled(5, 5, false);
        ink[(2, 2)] = true;
        assert_eq!(
            rims(&ink, 1)
                .iter()
                .map(|(n, p)| (*n, p.data.iter().filter(|&&x| x).count()))
                .collect::<Vec<_>>(),
            vec![(4, 4), (8, 8)]
        );
        assert_eq!(rims(&ink, 2)[0].1.data.iter().filter(|&&x| x).count(), 20);
    }
}

#[cfg(test)]
#[test]
#[ignore = "explicit actual original numeric background-stage oracle; not full natural recognition"]
fn old_f788_actual_background_stage_oracle() {
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader};
    let src = std::env::var_os("WINDY_F788_BACKGROUND_ORACLE")
        .expect("explicit old background-stage oracle data");
    fn arr_u8(v: &Value) -> Matrix<u8> {
        let rows: Vec<Vec<u8>> = serde_json::from_value(v.clone()).unwrap();
        let h = rows.len();
        let w = rows[0].len();
        assert!(rows.iter().all(|r| r.len() == w));
        Matrix::new(w, h, rows.into_iter().flatten().collect()).unwrap()
    }
    fn matrix(m: &Matrix<u8>) -> Value {
        json!({"width":m.width,"height":m.height,"sha256":format!("{:x}",Sha256::digest(&m.data))})
    }
    fn plate(p: Option<Plate>) -> Value {
        p.map(|p|json!({"pixels":matrix(&p.pixels),"shade":p.shade,"shadow":matrix(&Matrix{width:p.shadow.width,height:p.shadow.height,data:p.shadow.data.iter().map(|&x|u8::from(x)).collect()}),"outline":p.outline,"protected":p.protected,"source_only":p.source_only,"sampled_repeat":p.sampled_repeat,"inner_shadow":p.inner_shadow})).unwrap_or(Value::Null)
    }
    fn maybe(m: Option<Matrix<u8>>) -> Value {
        m.as_ref().map(matrix).unwrap_or(Value::Null)
    }
    let mut n = 0;
    for row in BufReader::new(std::fs::File::open(src).unwrap()).lines() {
        let c: Value = serde_json::from_str(&row.unwrap()).unwrap();
        let pixels = arr_u8(&c["pixels"]);
        let ink = arr_u8(&c["ink"]);
        let ink = Matrix {
            width: ink.width,
            height: ink.height,
            data: ink.data.iter().map(|&x| x != 0).collect(),
        };
        let palette: Vec<Rgb> = serde_json::from_value(c["palette"].clone()).unwrap();
        let bounds: Bounds = serde_json::from_value(c["bounds"].clone()).unwrap();
        let tile = pixels.crop(bounds);
        let cast = cast_shadow(&ink);
        let free = free_mask(&ink, &cast);
        let colors = where_mask(&tile, &free)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let shades = where_mask(&tile, &cast);
        let shade = (!shades.is_empty()).then(|| argmax(&counts(&shades)) as u8);
        let border = border_art(&pixels, bounds, &ink, &cast, shade);
        let period = periodic(&pixels, bounds, &tile, &free);
        let band=ExposedBand::measure(&pixels,&palette,bounds,&ink).map(|b|json!({"width":b.key.width,"height":b.key.height,"x":b.key.x,"y":b.key.y,"bottom":b.key.bottom,"boundary_rgb_sha256":format!("{:x}",Sha256::digest(&b.key.boundary_rgb)),"rgb_sha256":format!("{:x}",Sha256::digest(b.rgb.data.as_flattened())),"visible":matrix(&Matrix{width:b.visible.width,height:b.visible.height,data:b.visible.data.iter().map(|&x|u8::from(x)).collect()}),"shadow":matrix(&Matrix{width:b.shadow.width,height:b.shadow.height,data:b.shadow.data.iter().map(|&x|u8::from(x)).collect()})}));
        let sub = json!({"band":band,"scanlines":maybe(scanlines(&pixels,bounds,&tile,&free,&palette)),"two_tone":if colors.len()==2{maybe(two_tone(&pixels,bounds,&free,[colors[0],colors[1]]))}else{Value::Null},"border":border.as_ref().map(|p|matrix(&p.0)),"border_protected":border.as_ref().map(|p|p.1.clone()).unwrap_or_default(),"periodic":period.as_ref().map(|(m,p)|json!([matrix(m),p])),"layered":maybe(layered(&pixels,bounds,&tile,&free))});
        let mut tables = SystemTables::default();
        if let Some(windows) = c["windows"].as_array() {
            for w in windows {
                let rows: Vec<Vec<Rgb>> = serde_json::from_value(w.clone()).unwrap();
                let h = rows.len();
                let wid = rows[0].len();
                tables
                    .windows
                    .push(Matrix::new(wid, h, rows.into_iter().flatten().collect()).unwrap());
            }
        }
        let actual = json!((0..=2)
            .map(|outline| plate(prove_background(
                &pixels,
                bounds,
                &ink,
                &palette,
                outline,
                (!tables.windows.is_empty()).then_some(&tables)
            )))
            .collect::<Vec<_>>());
        for (k, a) in sub.as_object().unwrap() {
            assert_eq!(a, &c["expected"][k], "case {} stage {k}", c["case"]);
        }
        assert_eq!(
            actual, c["expected"]["proofs"],
            "case {} original first-success plate",
            c["case"]
        );
        n += 1;
    }
    assert!(n > 0);
    println!("{n} actual old source inputs, intermediate background stages and 3 outline proposals exact");
}
