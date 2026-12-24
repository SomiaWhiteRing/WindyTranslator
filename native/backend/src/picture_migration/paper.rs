//! Background reconstruction from independently observed source pixels, never OCR guesses.
//! A proposal records every primary/cast/rim pixel and each exact native index.
//! Background families are candidates; the final proof requires exposed samples and
//! reconstruction of the whole source rectangle. Competing different fills remain pending.
use super::types::*;
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};

fn idx(r: Rect, x: usize, y: usize) -> usize {
    (y - r.top) * r.width() + x - r.left
}
fn points(r: Rect) -> impl Iterator<Item = (usize, usize)> {
    (r.top..r.bottom).flat_map(move |y| (r.left..r.right).map(move |x| (x, y)))
}
fn written_mask(rect: Rect, set: &[(usize, usize)]) -> Result<PixelMask> {
    let mut m = PixelMask::zeros(rect)?;
    for &(x, y) in set {
        ensure!(rect.contains(x, y), "墨迹越界");
        m.bits[idx(rect, x, y)] = 1;
    }
    Ok(m)
}
fn raw_ink(image: &ScanImage, line: &Line) -> Result<Vec<(usize, usize)>> {
    let mut found = HashSet::new();
    for letter in &line.letters {
        ensure!(
            letter.hit.shape.height > 0 && letter.hit.shape.height <= 16,
            "字高无效"
        );
        ensure!(
            letter.hit.right - letter.hit.left == letter.hit.shape.columns.len(),
            "字宽与模板不符"
        );
        for (dx, bits) in letter.hit.shape.columns.iter().copied().enumerate() {
            for dy in 0..i32::from(letter.hit.shape.height) {
                if bits & (1u16 << dy) == 0 {
                    continue;
                }
                let x = letter.hit.left.checked_add(dx).context("墨迹坐标")?;
                // joining's dy is the selected physical glyph position relative to the line baseline.
                let y = line
                    .top
                    .checked_add(letter.dy)
                    .and_then(|a| a.checked_add(dy))
                    .context("墨迹坐标")?;
                ensure!(
                    y >= 0 && image.pixel(x, y as usize).is_some(),
                    "真实字形墨迹超出画布"
                );
                found.insert((x, y as usize));
            }
        }
    }
    ensure!(!found.is_empty(), "空字形");
    let mut result: Vec<_> = found.into_iter().collect();
    result.sort_unstable_by_key(|&(x, y)| (y, x));
    Ok(result)
}
fn layer(image: &ScanImage, kind: LayerKind, mask: PixelMask) -> Result<LayerProof> {
    let colors = points(mask.rect)
        .filter(|&(x, y)| mask.get(x, y))
        .map(|(x, y)| image.pixel(x, y).context("颜色越界"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(colors.iter().all(|v| v.rgba[3] == 255), "透明墨迹不可重绘");
    Ok(LayerProof { kind, mask, colors })
}
fn shade(image: &ScanImage, mask: &PixelMask, ink: &PixelMask) -> Option<PixelColor> {
    let mut c = None;
    for (x, y) in points(mask.rect).filter(|&(x, y)| mask.get(x, y)) {
        let p = image.pixel(x, y)?;
        if p.rgba[3] != 255 || c.is_some_and(|v: PixelColor| v != p) {
            return None;
        }
        c = Some(p)
    }
    let c = c?;
    if points(ink.rect)
        .filter(|&(x, y)| ink.get(x, y))
        .any(|(x, y)| image.pixel(x, y).is_some_and(|p| p.rgba == c.rgba))
    {
        return None;
    }
    Some(c)
}
fn expanded(
    r: Rect,
    image: &ScanImage,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
) -> Rect {
    Rect::new(
        r.left.saturating_sub(left),
        r.top.saturating_sub(top),
        r.right.saturating_add(right).min(image.width),
        r.bottom.saturating_add(bottom).min(image.height),
    )
}
fn cast_mask(ink: &PixelMask, dx: i32, dy: i32) -> Result<PixelMask> {
    let mut m = PixelMask::zeros(ink.rect)?;
    for (x, y) in points(ink.rect).filter(|&(x, y)| ink.get(x, y)) {
        let (a, b) = (x as i64 + dx as i64, y as i64 + dy as i64);
        if a < 0 || b < 0 {
            continue;
        }
        let (a, b) = (a as usize, b as usize);
        if m.rect.contains(a, b) && !ink.get(a, b) {
            m.bits[idx(m.rect, a, b)] = 1
        }
    }
    Ok(m)
}
/// A screenshot may retain an exactly observed one-pixel cast with a
/// locally displaced/missing stroke. This is a source-only measured shape,
/// not permission to guess a pixel under neighboring art.
pub(crate) fn valid_observed_cast(ink: &PixelMask, observed: &PixelMask) -> bool {
    if ink.rect != observed.rect || ink.bits.len() != observed.bits.len() {
        return false;
    }
    let Ok(expected) = cast_mask(ink, 1, 1) else {
        return false;
    };
    let mut supported = 0usize;
    let mut missing = HashSet::new();
    let mut extra = HashSet::new();
    for (x, y) in points(ink.rect) {
        let a = expected.get(x, y);
        let b = observed.get(x, y);
        if b && ink.get(x, y) {
            return false;
        }
        if a && b {
            supported += 1
        } else if a {
            missing.insert((x, y));
        } else if b {
            extra.insert((x, y));
        }
    }
    if supported < 4 || missing.len() + extra.len() == 0 || missing.len() + extra.len() >= supported
    {
        return false;
    }
    // Removing a few absent source cast points never authorizes any new
    // point. The actual visible subset is independently measured.
    if extra.is_empty() {
        return true;
    }
    // Displaced source cast needs a single shared physical displacement,
    // bijectively pairing at least two extra and actually missing cast
    // pixels. A normal shadow with one nearby same-colour dot is not a
    // displaced scanline and can belong to artwork.
    if extra.len() < 2 || missing.len() < 2 {
        return false;
    }
    for (dx, dy) in [(1i64, 0), (-1, 0), (0, 1), (0, -1)] {
        let shifted = missing
            .iter()
            .filter_map(|&(x, y)| {
                let a = x as i64 + dx;
                let b = y as i64 + dy;
                (a >= 0 && b >= 0).then_some((a as usize, b as usize))
            })
            .collect::<HashSet<_>>();
        if extra == shifted {
            // Independent isolated dots could coincide under a translation;
            // require one contiguous physical scan run to establish a local
            // displacement rather than authorizing unrelated decoration.
            let x0 = missing.iter().map(|&(x, _)| x).min().unwrap();
            let x1 = missing.iter().map(|&(x, _)| x).max().unwrap();
            let y0 = missing.iter().map(|&(_, y)| y).min().unwrap();
            let y1 = missing.iter().map(|&(_, y)| y).max().unwrap();
            if (y0 == y1 && x1 - x0 + 1 == missing.len())
                || (x0 == x1 && y1 - y0 + 1 == missing.len())
            {
                return true;
            }
        }
    }
    false
}
fn observed_cast(image: &ScanImage, ink: &PixelMask) -> Option<PixelMask> {
    let expected = cast_mask(ink, 1, 1).ok()?;
    let shade_samples = points(ink.rect)
        .filter(|&(x, y)| expected.get(x, y))
        .filter_map(|(x, y)| image.pixel(x, y))
        .fold(HashMap::<PixelColor, usize>::new(), |mut m, c| {
            *m.entry(c).or_default() += 1;
            m
        });
    let mut colors = shade_samples.into_iter().collect::<Vec<_>>();
    colors.sort_by_key(|(c, n)| (std::cmp::Reverse(*n), c.rgba, c.index));
    if colors.len() > 1 && colors[0].1 == colors[1].1 {
        return None;
    }
    let (color, _) = *colors.first()?;
    let mask = PixelMask::new(
        ink.rect,
        points(ink.rect)
            .map(|(x, y)| u8::from(image.pixel(x, y) == Some(color) && !ink.get(x, y)))
            .collect(),
    )
    .ok()?;
    if !valid_observed_cast(ink, &mask) || shade(image, &mask, ink).is_none() {
        return None;
    }
    Some(mask)
}
fn rim_mask(ink: &PixelMask, radius: i32, diamond: bool) -> Result<PixelMask> {
    let mut m = PixelMask::zeros(ink.rect)?;
    for (x, y) in points(ink.rect).filter(|&(x, y)| ink.get(x, y)) {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if diamond && dx.abs() + dy.abs() > radius {
                    continue;
                }
                let (a, b) = (x as i64 + dx as i64, y as i64 + dy as i64);
                if a < 0 || b < 0 {
                    continue;
                }
                let (a, b) = (a as usize, b as usize);
                if m.rect.contains(a, b) && !ink.get(a, b) {
                    m.bits[idx(m.rect, a, b)] = 1
                }
            }
        }
    }
    Ok(m)
}
fn combine(a: &PixelMask, b: &PixelMask) -> Result<PixelMask> {
    ensure!(a.rect == b.rect, "图层范围不同");
    PixelMask::new(
        a.rect,
        a.bits.iter().zip(&b.bits).map(|(a, b)| a | b).collect(),
    )
}
#[derive(Clone, Copy)]
enum Phase {
    Flat,
    Rows,
    Tile(usize, usize),
    RowPeriod(usize),
    Diagonal(usize, bool),
}
impl Phase {
    fn cell(self, r: Rect, x: usize, y: usize) -> usize {
        match self {
            Self::Flat => 0,
            Self::Rows => y - r.top,
            Self::Tile(w, h) => (y % h) * w + x % w,
            Self::RowPeriod(w) => (y - r.top) * w + x % w,
            Self::Diagonal(p, back) => {
                if back {
                    (x % p + p - y % p) % p
                } else {
                    (x % p + y % p) % p
                }
            }
        }
    }
    fn kind(self) -> PaperKind {
        match self {
            Self::Flat => PaperKind::Solid,
            Self::Rows => PaperKind::RowGradient,
            Self::Tile(w, h) => PaperKind::Periodic {
                width: w,
                height: h,
            },
            Self::RowPeriod(w) => PaperKind::Periodic {
                width: w,
                height: 0,
            },
            Self::Diagonal(p, _) => PaperKind::Periodic {
                width: p,
                height: p,
            },
        }
    }
}
#[derive(Clone, Copy)]
struct Sample {
    color: PixelColor,
    count: usize,
    first: (usize, usize),
    last: (usize, usize),
}
fn put(
    samples: &mut HashMap<usize, Sample>,
    key: usize,
    color: PixelColor,
    p: (usize, usize),
) -> bool {
    if let Some(s) = samples.get_mut(&key) {
        if s.color != color {
            return false;
        }
        if s.last != p && s.first != p {
            s.count += 1;
            s.last = p
        }
    } else {
        samples.insert(
            key,
            Sample {
                color,
                count: 1,
                first: p,
                last: p,
            },
        );
    }
    true
}
fn visible_color(image: &ScanImage, x: usize, y: usize) -> Option<PixelColor> {
    image.pixel(x, y).filter(|p| p.rgba[3] == 255)
}
fn phase_proof(
    image: &ScanImage,
    paint: &PixelMask,
    phase: Phase,
    identity: &str,
) -> Option<PaperProof> {
    let r = paint.rect;
    let mut samples = HashMap::new();
    let mut original = Vec::with_capacity(paint.bits.len());
    let mut exposed = PixelMask::zeros(r).ok()?;
    for (x, y) in points(r) {
        let p = visible_color(image, x, y)?;
        original.push(p);
        if !paint.get(x, y) {
            if !put(&mut samples, phase.cell(r, x, y), p, (x, y)) {
                return None;
            }
            exposed.bits[idx(r, x, y)] = 1;
        }
    }
    if exposed.count() < 2 {
        return None;
    }
    let mut boundary = Vec::new();
    // Missing or weakly observed phases may use actual matching adjacent exterior points.
    // A side sample is accepted only where the whole observed column/row belongs to
    // this same already-evidenced paper, never by voting through neighbouring artwork.
    for k in 1..=2 {
        for x in [
            r.left.checked_sub(k),
            r.right.checked_add(k - 1).filter(|&x| x < image.width),
        ]
        .into_iter()
        .flatten()
        {
            let row: Option<Vec<_>> = (r.top..r.bottom)
                .map(|y| visible_color(image, x, y).map(|p| (x, y, p)))
                .collect();
            let Some(row) = row else { continue };
            let coherent = row.iter().all(|&(x, y, p)| {
                samples
                    .get(&phase.cell(r, x, y))
                    .is_none_or(|s| s.color == p)
            });
            let hits = row
                .iter()
                .filter(|&&(x, y, _)| samples.contains_key(&phase.cell(r, x, y)))
                .count();
            if coherent && hits >= r.height().div_ceil(2) {
                for (x, y, p) in row {
                    if !put(&mut samples, phase.cell(r, x, y), p, (x, y)) {
                        return None;
                    }
                }
                boundary.push(Rect::new(x, r.top, x + 1, r.bottom));
            }
        }
        if !matches!(phase, Phase::Rows | Phase::RowPeriod(_)) {
            for y in [
                r.top.checked_sub(k),
                r.bottom.checked_add(k - 1).filter(|&y| y < image.height),
            ]
            .into_iter()
            .flatten()
            {
                let col: Option<Vec<_>> = (r.left..r.right)
                    .map(|x| visible_color(image, x, y).map(|p| (x, y, p)))
                    .collect();
                let Some(col) = col else { continue };
                let coherent = col.iter().all(|&(x, y, p)| {
                    samples
                        .get(&phase.cell(r, x, y))
                        .is_none_or(|s| s.color == p)
                });
                let hits = col
                    .iter()
                    .filter(|&&(x, y, _)| samples.contains_key(&phase.cell(r, x, y)))
                    .count();
                if coherent && hits >= r.width().div_ceil(2) {
                    for (x, y, p) in col {
                        if !put(&mut samples, phase.cell(r, x, y), p, (x, y)) {
                            return None;
                        }
                    }
                    boundary.push(Rect::new(r.left, y, r.right, y + 1));
                }
            }
        }
    }
    let mut pixels = original;
    for (x, y) in points(r).filter(|&(x, y)| paint.get(x, y)) {
        let sample = samples.get(&phase.cell(r, x, y))?;
        // Two distinct source coordinates, not two votes for the same pixel.
        if sample.count < 2 || image.pixel(x, y)?.rgba == sample.color.rgba {
            return None;
        }
        pixels[idx(r, x, y)] = sample.color;
    }
    let mut witnesses = vec![Witness {
        asset: identity.into(),
        rect: r,
        purpose: "exact exposed phases excluding primary and cast".into(),
    }];
    witnesses.extend(boundary.into_iter().map(|rect| Witness {
        asset: identity.into(),
        rect,
        purpose: "independent contiguous exterior phase".into(),
    }));
    Some(PaperProof {
        rect: r,
        pixels,
        kind: phase.kind(),
        shared: vec![],
        witnesses,
        exposed,
    })
}

fn xor_proof(image: &ScanImage, paint: &PixelMask, identity: &str) -> Option<PaperProof> {
    let r = paint.rect;
    let mut colors = Vec::new();
    for (x, y) in points(r).filter(|&(x, y)| !paint.get(x, y)) {
        let p = visible_color(image, x, y)?;
        if !colors.contains(&p) {
            colors.push(p);
            if colors.len() > 2 {
                return None;
            }
        }
    }
    if colors.len() != 2 || colors[0].rgba == colors[1].rgba {
        return None;
    }
    // Unique row/column factorisation requires one connected bipartite graph of
    // observed samples. Disconnected components leave hidden values ambiguous.
    let (w, h) = (r.width(), r.height());
    let mut rows = vec![None; h];
    let mut cols = vec![None; w];
    rows[0] = Some(false);
    loop {
        let mut progress = false;
        for (x, y) in points(r).filter(|&(x, y)| !paint.get(x, y)) {
            let (c, d) = (x - r.left, y - r.top);
            let bit = image.pixel(x, y)? == colors[1];
            match (rows[d], cols[c]) {
                (Some(a), Some(b)) => {
                    if a ^ b != bit {
                        return None;
                    }
                }
                (Some(a), None) => {
                    cols[c] = Some(a ^ bit);
                    progress = true
                }
                (None, Some(b)) => {
                    rows[d] = Some(b ^ bit);
                    progress = true
                }
                _ => {}
            }
        }
        if !progress {
            break;
        }
    }
    let (rows, cols) = (
        rows.into_iter().collect::<Option<Vec<_>>>()?,
        cols.into_iter().collect::<Option<Vec<_>>>()?,
    );
    if rows.iter().all(|&x| x == rows[0]) || cols.iter().all(|&x| x == cols[0]) {
        return None;
    }
    let mut exposed = PixelMask::zeros(r).ok()?;
    let mut pixels = Vec::new();
    for (x, y) in points(r) {
        let p = colors[(rows[y - r.top] ^ cols[x - r.left]) as usize];
        if paint.get(x, y) {
            if image.pixel(x, y)?.rgba == p.rgba {
                return None;
            }
        } else {
            if image.pixel(x, y)? != p {
                return None;
            }
            exposed.bits[idx(r, x, y)] = 1;
        }
        pixels.push(p);
    }
    Some(PaperProof {
        rect: r,
        pixels,
        kind: PaperKind::Layered,
        shared: vec![],
        witnesses: vec![Witness {
            asset: identity.into(),
            rect: r,
            purpose: "connected two-colour row/column XOR constraints".into(),
        }],
        exposed,
    })
}

fn system_proofs(
    image: &ScanImage,
    paint: &PixelMask,
    tables: &SystemTables,
    identity: &str,
) -> Vec<PaperProof> {
    let r = paint.rect;
    let mut out = vec![];
    for tile in &tables.windows {
        if tile.width == 0
            || tile.height == 0
            || tile.width.checked_mul(tile.height) != Some(tile.rgba.len())
        {
            continue;
        }
        // The two legacy System mappings: tiled at original phase or stretched
        // over the complete picture. Verify all exposed pixels before inferring.
        for stretched in [false, true] {
            let mut p = Vec::new();
            let mut exposed = match PixelMask::zeros(r) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mut ok = true;
            for (x, y) in points(r) {
                let (u, v) = if stretched {
                    (
                        (2 * x + 1) * tile.width / (2 * image.width),
                        (2 * y + 1) * tile.height / (2 * image.height),
                    )
                } else {
                    (
                        (x + image.transform.origin_x) % tile.width,
                        (y + image.transform.origin_y) % tile.height,
                    )
                };
                let rgba = tile.rgba[v * tile.width + u];
                let Some(actual) = visible_color(image, x, y) else {
                    ok = false;
                    break;
                };
                if !paint.get(x, y) {
                    if actual.rgba != rgba {
                        ok = false;
                        break;
                    }
                    exposed.bits[idx(r, x, y)] = 1;
                    p.push(actual);
                } else {
                    if rgba == actual.rgba || rgba[3] != 255 {
                        ok = false;
                        break;
                    }
                    let index = if image.native_indexed {
                        let mut found = image
                            .palette
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| **c == rgba);
                        let Some((i, _)) = found.next() else {
                            ok = false;
                            break;
                        };
                        if found.next().is_some() {
                            ok = false;
                            break;
                        }
                        Some(i as u8)
                    } else {
                        None
                    };
                    p.push(PixelColor { rgba, index });
                }
            }
            if ok && exposed.count() >= 8 {
                out.push(PaperProof {
                    rect: r,
                    pixels: p,
                    kind: PaperKind::SystemTile,
                    shared: vec![],
                    witnesses: vec![
                        Witness {
                            asset: identity.into(),
                            rect: r,
                            purpose: "source exposed pixels match System paper".into(),
                        },
                        Witness {
                            asset: tile.source.clone(),
                            rect: Rect::new(0, 0, tile.width, tile.height),
                            purpose: if stretched {
                                "System stretch mapping"
                            } else {
                                "System tiled phase"
                            }
                            .into(),
                        },
                    ],
                    exposed,
                });
            }
        }
    }
    out
}

/// Strictly validate a proof against actual source pixels; used again before
/// publishing a field and before deriving a write plan.
pub(crate) fn validate_line(image: &ScanImage, p: &ProvedLine) -> Result<()> {
    ensure!(p.issue.is_none(), "未决行不可绘制");
    let paper = p.paper.as_ref().context("没有底图证明")?;
    let r = p.rect;
    ensure!(
        r.within(image.width, image.height)
            && paper.rect == r
            && p.ink.rect == r
            && paper.exposed.rect == r,
        "证明作用域不符"
    );
    let n = r.area().context("范围过大")?;
    ensure!(
        paper.pixels.len() == n
            && paper.exposed.bits.len() == n
            && p.ink.bits.len() == n
            && !paper.witnesses.is_empty(),
        "不完整的底图证明"
    );
    if let Some(witness) = &p.grid {
        super::grid::verify(image, witness, &p.ink)?;
        ensure!(
            p.rect == witness.target
                && p.layers.len() == 1
                && p.layers[0].kind == LayerKind::GridObserved
                && paper.kind == PaperKind::Solid
                && paper.pixels.iter().all(|c| *c == witness.target_paper),
            "同色格原纸或图层与证据不符"
        );
    } else {
        ensure!(
            p.layers.iter().all(|l| l.kind != LayerKind::GridObserved),
            "无同色格证据"
        );
    }
    let mut observed = vec![None; n];
    let mut primary = 0;
    for l in &p.layers {
        ensure!(
            l.mask.rect == r
                && l.mask.bits.len() == n
                && l.mask.bits.iter().all(|&x| x <= 1)
                && l.colors.len() == l.mask.count(),
            "无效颜色层"
        );
        let mut colors = l.colors.iter();
        for (i, &bit) in l.mask.bits.iter().enumerate() {
            if bit == 0 {
                continue;
            }
            let c = *colors.next().context("颜色层不完整")?;
            ensure!(
                observed[i].replace(c).is_none()
                    && c.rgba[3] == 255
                    && c.rgba != paper.pixels[i].rgba,
                "层重叠、透明或不可见"
            );
            if matches!(
                l.kind,
                LayerKind::Primary | LayerKind::InlineArt | LayerKind::GridObserved
            ) {
                ensure!(p.ink.bits[i] == 1, "主墨不匹配");
                primary += 1;
            }
        }
    }
    ensure!(primary == p.ink.count() && primary > 0, "主墨缺少证明");
    for (x, y) in points(r) {
        let i = idx(r, x, y);
        let actual = image.pixel(x, y).context("源像素越界")?;
        ensure!(
            actual == observed[i].unwrap_or(paper.pixels[i]),
            "源像素重构不同"
        );
        ensure!(
            paper.exposed.bits[i] == u8::from(observed[i].is_none()),
            "可见纸面证据不同"
        );
        ensure!(
            valid_paper_color(image, paper.pixels[i], paper.kind),
            "底图的原透明度或调色索引不一致"
        );
    }
    Ok(())
}

fn repeating_proofs(image: &ScanImage, paint: &PixelMask, identity: &str) -> Vec<PaperProof> {
    let r = paint.rect;
    let mut found = vec![];
    for period in 2..=64usize.min(image.width / 2) {
        let pairs = (r.top..r.bottom)
            .flat_map(|y| (r.left..r.right.saturating_sub(period)).map(move |x| (x, y)));
        let mut repeats = 0;
        let mut conflict = false;
        for (x, y) in pairs {
            if paint.get(x, y) || paint.get(x + period, y) {
                continue;
            }
            if image.pixel(x, y) != image.pixel(x + period, y) {
                conflict = true;
                break;
            }
            repeats += 1;
        }
        if conflict || repeats < period {
            continue;
        }
        let mut models = vec![
            Phase::RowPeriod(period),
            Phase::Tile(period, period),
            Phase::Diagonal(period, false),
            Phase::Diagonal(period, true),
        ];
        if period <= r.height().max(2) {
            models.push(Phase::Tile(period, 1))
        }
        for model in models {
            if let Some(p) = phase_proof(image, paint, model, identity) {
                found.push(p)
            }
        }
        if !found.is_empty() {
            break;
        }
    }
    found
}
fn submask(mask: &PixelMask, r: Rect) -> Option<PixelMask> {
    PixelMask::new(
        r,
        points(r).map(|(x, y)| u8::from(mask.get(x, y))).collect(),
    )
    .ok()
}
fn layered_proofs(image: &ScanImage, paint: &PixelMask, identity: &str) -> Vec<PaperProof> {
    let r = paint.rect;
    let mut found = vec![];
    // A whole observed exterior edge must independently establish the
    // physical seam. Never find a split merely by fitting available specks.
    for vertical in [true, false] {
        let (start, end) = if vertical {
            (r.left, r.right)
        } else {
            (r.top, r.bottom)
        };
        if end - start < 6 {
            continue;
        }
        for cut in start + 3..=end - 3 {
            let first = if vertical {
                Rect::new(r.left, r.top, cut, r.bottom)
            } else {
                Rect::new(r.left, r.top, r.right, cut)
            };
            let second = if vertical {
                Rect::new(cut, r.top, r.right, r.bottom)
            } else {
                Rect::new(r.left, cut, r.right, r.bottom)
            };
            for (flat, texture) in [(first, second), (second, first)] {
                let Some(fmask) = submask(paint, flat) else {
                    continue;
                };
                let Some(tmask) = submask(paint, texture) else {
                    continue;
                };
                let Some(fp) = phase_proof(image, &fmask, Phase::Flat, identity) else {
                    continue;
                };
                if fp.exposed.count() < 4 {
                    continue;
                }
                let solid = fp.pixels[0];
                let opposite = points(texture)
                    .filter(|&(x, y)| !paint.get(x, y))
                    .filter_map(|(x, y)| image.pixel(x, y))
                    .collect::<HashSet<_>>();
                if opposite.len() < 2 || opposite.contains(&solid) {
                    continue;
                }
                let edge_ok = if vertical {
                    [
                        r.top.checked_sub(1),
                        (r.bottom < image.height).then_some(r.bottom),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|y| {
                        (flat.left..flat.right).all(|x| image.pixel(x, y) == Some(solid))
                            && (texture.left..texture.right).all(|x| {
                                image
                                    .pixel(x, y)
                                    .is_some_and(|c| c != solid && c.rgba[3] == 255)
                            })
                    })
                } else {
                    [
                        r.left.checked_sub(1),
                        (r.right < image.width).then_some(r.right),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|x| {
                        (flat.top..flat.bottom).all(|y| image.pixel(x, y) == Some(solid))
                            && (texture.top..texture.bottom).all(|y| {
                                image
                                    .pixel(x, y)
                                    .is_some_and(|c| c != solid && c.rgba[3] == 255)
                            })
                    })
                };
                if !edge_ok {
                    continue;
                }
                let mut tp = repeating_proofs(image, &tmask, identity);
                if let Some(p) = xor_proof(image, &tmask, identity) {
                    tp.push(p)
                }
                if let Some(p) = phase_proof(image, &tmask, Phase::Rows, identity) {
                    tp.push(p)
                }
                for texture_p in tp {
                    let mut exposed = match PixelMask::zeros(r) {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    let mut pixels = vec![];
                    for (x, y) in points(r) {
                        let proof = if flat.contains(x, y) { &fp } else { &texture_p };
                        pixels.push(proof.pixels[idx(proof.rect, x, y)]);
                        exposed.bits[idx(r, x, y)] = u8::from(proof.exposed.get(x, y));
                    }
                    let mut witnesses = fp.witnesses.clone();
                    witnesses.extend(texture_p.witnesses.clone());
                    witnesses.push(Witness {
                        asset: identity.into(),
                        rect: r,
                        purpose:
                            "independent source edge establishes a physical flat/textured seam"
                                .into(),
                    });
                    found.push(PaperProof {
                        rect: r,
                        pixels,
                        kind: PaperKind::Layered,
                        witnesses,
                        shared: vec![],
                        exposed,
                    });
                }
            }
        }
    }
    found
}
/// A fully transparent PNG can still have a perfectly known *stored* paper
/// value. This proves the original native index/RGBA; it does not infer the
/// scene below the image, assume partial-alpha compositing, or change tRNS.
/// Require independent full raw paper strips as well as every exposed pixel
/// in the field. Visually identical transparent palette aliases do not vote
/// for one another.
fn transparent_solid_proof(
    image: &ScanImage,
    paint: &PixelMask,
    identity: &str,
) -> Option<PaperProof> {
    let r = paint.rect;
    let c = points(r)
        .filter(|&(x, y)| !paint.get(x, y))
        .find_map(|(x, y)| image.pixel(x, y))?;
    if c.rgba[3] != 0 || !valid_paper_color(image, c, PaperKind::TransparentSolid) {
        return None;
    }
    let exposed = PixelMask::new(
        r,
        points(r).map(|(x, y)| u8::from(!paint.get(x, y))).collect(),
    )
    .ok()?;
    if exposed.count() < 2
        || points(r).any(|(x, y)| {
            let Some(raw) = image.pixel(x, y) else {
                return true;
            };
            if paint.get(x, y) {
                raw.rgba[3] != 255
            } else {
                raw != c
            }
        })
    {
        return None;
    }
    let mut strips = vec![];
    for x in r.left.saturating_sub(2)..r.right.saturating_add(2).min(image.width) {
        if r.height() >= 2
            && (r.top..r.bottom).all(|y| !paint.get(x, y) && image.pixel(x, y) == Some(c))
        {
            strips.push(Rect::new(x, r.top, x + 1, r.bottom));
        }
    }
    for y in r.top.saturating_sub(2)..r.bottom.saturating_add(2).min(image.height) {
        if r.width() >= 2
            && (r.left..r.right).all(|x| !paint.get(x, y) && image.pixel(x, y) == Some(c))
        {
            strips.push(Rect::new(r.left, y, r.right, y + 1));
        }
    }
    if strips.len() < 2 {
        return None;
    }
    let mut witnesses = vec![Witness {
        asset: identity.into(),
        rect: r,
        purpose: "exact exposed original fully transparent stored pixels".into(),
    }];
    witnesses.extend(strips.into_iter().map(|rect| Witness {
        asset: identity.into(),
        rect,
        purpose: "independent continuous raw transparent paper".into(),
    }));
    Some(PaperProof {
        rect: r,
        pixels: vec![c; r.area()?],
        kind: PaperKind::TransparentSolid,
        witnesses,
        shared: vec![],
        exposed,
    })
}
pub(crate) fn valid_paper_color(im: &ScanImage, c: PixelColor, kind: PaperKind) -> bool {
    let alpha = if kind == PaperKind::TransparentSolid {
        0
    } else {
        255
    };
    c.rgba[3] == alpha
        && if im.native_indexed {
            c.index
                .is_some_and(|i| im.palette.get(i as usize) == Some(&c.rgba))
        } else {
            c.index.is_none()
        }
}

fn possible_paper(
    image: &ScanImage,
    paint: &PixelMask,
    tables: &SystemTables,
    identity: &str,
) -> Vec<PaperProof> {
    if points(paint.rect).any(|(x, y)| image.pixel(x, y).is_some_and(|p| p.rgba[3] != 255)) {
        return transparent_solid_proof(image, paint, identity)
            .into_iter()
            .collect();
    }
    let mut found = vec![];
    for phase in [Phase::Flat, Phase::Rows] {
        if let Some(p) = phase_proof(image, paint, phase, identity) {
            // Uniform physically observed paper also satisfies the row model.
            // A competing System or patterned model below must have independently
            // exposed non-uniform samples, not just an unobserved hidden motif.
            if !found.iter().any(|q: &PaperProof| q.pixels == p.pixels) {
                found.push(p)
            }
        }
    }
    let exposed = points(paint.rect)
        .filter(|&(x, y)| !paint.get(x, y))
        .filter_map(|(x, y)| image.pixel(x, y))
        .collect::<HashSet<_>>();
    if exposed.len() > 1 {
        found.extend(system_proofs(image, paint, tables, identity));
        if let Some(p) = xor_proof(image, paint, identity) {
            found.push(p)
        }
        // A complete row gradient need not be refitted to a high-dimensional
        // periodic model unless at least one observed row is genuinely textured.
        let textured = (paint.rect.top..paint.rect.bottom).any(|y| {
            let c = (paint.rect.left..paint.rect.right)
                .filter(|&x| !paint.get(x, y))
                .filter_map(|x| image.pixel(x, y))
                .collect::<HashSet<_>>();
            c.len() > 1
        });
        if textured || found.is_empty() {
            found.extend(repeating_proofs(image, paint, identity));
            if found.is_empty() {
                found.extend(layered_proofs(image, paint, identity));
            }
        }
    }
    found
}

/// A saved field may omit an entire effect layer, so its in-rectangle
/// reconstruction alone is insufficient. Test a proposed *complete exterior*
/// physical effect against the original independent paper inference. This only
/// proves ambiguity in the old record; it does not authorize any new edit.
pub(super) fn supports_exterior_effect(
    image: &ScanImage,
    original: &PaperProof,
    paint: &PixelMask,
    extra: &HashSet<(usize, usize)>,
    shade: Rgba,
    tables: &SystemTables,
    identity: &str,
) -> bool {
    if extra.is_empty()
        || paint.rect != original.rect
        || extra.iter().any(|&(x, y)| {
            original.rect.contains(x, y) || image.pixel(x, y).is_none_or(|c| c.rgba != shade)
        })
    {
        return false;
    }
    let domain = extra.iter().fold(original.rect, |r, &(x, y)| {
        r.union(Rect::new(x, y, x + 1, y + 1))
    });
    let Ok(extended) = PixelMask::new(
        domain,
        points(domain)
            .map(|(x, y)| u8::from(paint.get(x, y) || extra.contains(&(x, y))))
            .collect(),
    ) else {
        return false;
    };
    possible_paper(image, &extended, tables, identity)
        .iter()
        .any(|proof| {
            points(original.rect).all(|(x, y)| {
                proof.pixels[idx(domain, x, y)] == original.pixels[idx(original.rect, x, y)]
            }) && extra
                .iter()
                .all(|&(x, y)| proof.pixels[idx(domain, x, y)].rgba != shade)
        })
}

fn with_layers(
    image: &ScanImage,
    line: &Line,
    r: Rect,
    actual: &[(usize, usize)],
    shape: u8,
    tables: &SystemTables,
    identity: &str,
) -> Result<Vec<ProvedLine>> {
    let ink = written_mask(r, actual)?;
    let mut art_line = line.clone();
    art_line.letters.retain(|l| l.ch() == Some('￼'));
    let art = if art_line.letters.is_empty() {
        PixelMask::zeros(r)?
    } else {
        written_mask(r, &raw_ink(image, &art_line)?)?
    };
    let mut primary = ink.clone();
    for (i, &v) in art.bits.iter().enumerate() {
        if v != 0 {
            primary.bits[i] = 0
        }
    }
    ensure!(primary.count() > 0, "仅有图案，没有文字主墨");
    let mut layers = vec![layer(image, LayerKind::Primary, primary.clone())?];
    if art.count() > 0 {
        layers.push(layer(image, LayerKind::InlineArt, art.clone())?);
    }
    let mut paint = ink.clone();
    let mut add = |kind: LayerKind, mut m: PixelMask| -> Result<bool> {
        for (i, &v) in art.bits.iter().enumerate() {
            if v != 0 {
                m.bits[i] = 0
            }
        }
        if m.count() == 0 || shade(image, &m, &primary).is_none() {
            return Ok(false);
        }
        if m.bits
            .iter()
            .zip(&paint.bits)
            .any(|(&a, &b)| a != 0 && b != 0)
        {
            return Ok(false);
        }
        layers.push(layer(image, kind, m.clone())?);
        paint = combine(&paint, &m)?;
        Ok(true)
    };
    let initial = line.letters.first().is_some_and(|l| {
        l.variant
            .as_ref()
            .is_some_and(|v| v.kind == VariantKind::InitialImprint)
    });
    if initial && shape != 1 {
        return Ok(vec![]);
    }
    match shape {
        0 => {}
        1 => {
            let cast = if initial {
                super::joining::initial_cast(image, line, r).context("切边首字投影印记未证")?
            } else {
                cast_mask(&primary, 1, 1)?
            };
            if !add(LayerKind::Shadow, cast)? {
                return Ok(vec![]);
            }
        }
        2 => {
            if !add(LayerKind::Outline, rim_mask(&primary, 1, true)?)? {
                return Ok(vec![]);
            }
        }
        3 => {
            if !add(LayerKind::Outline, rim_mask(&primary, 1, false)?)? {
                return Ok(vec![]);
            }
        }
        4 => {
            if !add(LayerKind::Outline, rim_mask(&primary, 2, true)?)? {
                return Ok(vec![]);
            }
        }
        5 => {
            let cast = cast_mask(&primary, 1, 1)?;
            if !add(LayerKind::Shadow, cast.clone())? {
                return Ok(vec![]);
            }
            if !add(
                LayerKind::Outline,
                rim_mask(&combine(&primary, &cast)?, 1, false)?,
            )? {
                return Ok(vec![]);
            }
        }
        6 => {
            if art.count() != 0 {
                return Ok(vec![]);
            }
            let Some(cast) = observed_cast(image, &primary) else {
                return Ok(vec![]);
            };
            if !add(LayerKind::Shadow, cast)? {
                return Ok(vec![]);
            }
        }
        _ => return Ok(vec![]),
    }
    let mut out = vec![];
    let paper_candidates = possible_paper(image, &paint, tables, identity);
    #[cfg(test)]
    proof_trace(|| {
        serde_json::json!({"stage":"layers-complete","domain":r,"effect":shape,
        "layers":layers.iter().map(|l|serde_json::json!({"kind":l.kind,"points":l.mask.count()})).collect::<Vec<_>>(),
        "paper_models":paper_candidates.iter().map(|p|p.kind).collect::<Vec<_>>() })
    });
    for paper in paper_candidates {
        if shape == 6 && !paper.kind.uniform() {
            continue;
        }
        let p = ProvedLine {
            line: line.clone(),
            rect: r,
            ink: ink.clone(),
            paper: Some(paper),
            layers: layers.clone(),
            protected: vec![],
            issue: None,
            grid: None,
        };
        if validate_line(image, &p).is_ok() {
            out.push(p)
        }
    }
    Ok(out)
}

// Only the bounded isolated test runner can enable this diagnostic. It
// records actual attempted domains and source-layer/paper decisions, so a
// Pending fallback rectangle cannot be mistaken for the attempted proof.
#[cfg(test)]
thread_local! {
    static PROOF_TRACE: std::cell::RefCell<Option<Vec<serde_json::Value>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(super) fn start_proof_trace(enabled: bool) {
    PROOF_TRACE.with(|q| *q.borrow_mut() = enabled.then(Vec::new));
}
#[cfg(test)]
pub(super) fn take_proof_trace() -> Option<Vec<serde_json::Value>> {
    PROOF_TRACE.with(|q| q.borrow_mut().take())
}
#[cfg(test)]
fn proof_trace(f: impl FnOnce() -> serde_json::Value) {
    PROOF_TRACE.with(|q| {
        if let Some(v) = q.borrow_mut().as_mut() {
            // Per-line limit; the normal source path does not enable this.
            if v.len() < 256 {
                v.push(f());
            }
        }
    });
}
fn attempt_layers(
    image: &ScanImage,
    line: &Line,
    r: Rect,
    actual: &[(usize, usize)],
    shape: u8,
    tables: &SystemTables,
    identity: &str,
) -> Result<Vec<ProvedLine>> {
    let result = with_layers(image, line, r, actual, shape, tables, identity);
    #[cfg(test)]
    proof_trace(|| {
        serde_json::json!({"stage":"attempt-result","domain":r,"effect":shape,
        "paper_candidates":result.as_ref().ok().map(|v|v.iter().map(|p|p.paper.as_ref().map(|p|p.kind)).collect::<Vec<_>>()),
        "error":result.as_ref().err().map(|e|format!("{e:#}"))})
    });
    result
}

/// Called for every joined line, including unknown/ambiguous lines. The latter
/// remain in the field graph, so neighbouring fragments cannot become translations.
pub(crate) fn prove_line(
    image: &ScanImage,
    line: &Line,
    tables: &SystemTables,
    identity: &str,
) -> ProvedLine {
    let fallback = line
        .rect()
        .and_then(|r| r.intersect(image.bounds()))
        .unwrap_or(Rect::new(0, 0, 1, 1));
    let pending = |why: &str| ProvedLine {
        line: line.clone(),
        rect: fallback,
        ink: PixelMask::zeros(fallback).expect("valid source rect"),
        paper: None,
        layers: vec![],
        protected: vec![],
        issue: Some(why.into()),
        grid: None,
    };
    let actual = match raw_ink(image, line) {
        Ok(v) => v,
        Err(_) => return pending("字形墨迹超出实际图像或没有有效模板"),
    };
    if line.confirmed_text().is_none() {
        return pending("整行仍有待定码位或不明字格");
    }
    let known = actual.iter().fold(
        Rect::new(actual[0].0, actual[0].1, actual[0].0 + 1, actual[0].1 + 1),
        |r, &(x, y)| r.union(Rect::new(x, y, x + 1, y + 1)),
    );
    let source = line
        .rect()
        .and_then(|r| r.intersect(image.bounds()))
        .unwrap_or(known)
        .union(known);
    // Respect measured advances without blindly consuming adjacent graphic pixels.
    let l = line
        .letters
        .first()
        .map_or(source.left, |c| c.origin().max(0) as usize)
        .min(source.left)
        .max(line.column_start);
    let right = line
        .letters
        .last()
        .map_or(source.right, |c| c.end().max(0) as usize)
        .max(source.right)
        .min(line.column_end.unwrap_or(image.width))
        .min(image.width);
    let base = Rect::new(l, source.top, right, source.bottom);
    if !base.contains_rect(known) {
        return pending("布局界限切及真实墨迹");
    }
    let mut results = Vec::new();
    for (shape, exp) in [
        (0, (0, 0, 0, 0)),
        (1, (0, 0, 1, 1)),
        (2, (1, 1, 1, 1)),
        (3, (1, 1, 1, 1)),
        (4, (2, 2, 2, 2)),
        (5, (1, 1, 2, 2)),
    ] {
        let r = expanded(base, image, exp.0, exp.1, exp.2, exp.3);
        if r.left < line.column_start || line.column_end.is_some_and(|x| r.right > x) {
            #[cfg(test)]
            proof_trace(
                || serde_json::json!({"stage":"column-domain-rejected","domain":r,"effect":shape}),
            );
            continue;
        }
        if let Ok(mut p) = attempt_layers(image, line, r, &actual, shape, tables, identity) {
            results.append(&mut p)
        }
    }
    {
        // The nominal typographic band includes blank bearings/scanlines.
        // The physical cast or rim may extend one axis but already fit the
        // other. A coupled +1 width/+1 height incorrectly makes the next
        // independent source row or panel part of the proposed paper.
        //
        // The alternative domain is the union of the nominal cell and the
        // complete actual ink's effect envelope, not an arbitrary erosion.
        // In-frame effect points are never truncated to obtain a proof.
        for (shape, exp) in [
            (1, (0, 0, 1, 1)),
            (2, (1, 1, 1, 1)),
            (3, (1, 1, 1, 1)),
            (4, (2, 2, 2, 2)),
            (5, (1, 1, 2, 2)),
        ] {
            let r = base.union(expanded(known, image, exp.0, exp.1, exp.2, exp.3));
            if r == expanded(base, image, exp.0, exp.1, exp.2, exp.3)
                || r.left < line.column_start
                || line.column_end.is_some_and(|x| r.right > x)
            {
                continue;
            }
            if let Ok(mut proved) = attempt_layers(image, line, r, &actual, shape, tables, identity)
            {
                results.append(&mut proved);
            }
        }
    }
    if results.is_empty() {
        let r = expanded(base, image, 0, 0, 1, 1);
        if r.left >= line.column_start && line.column_end.is_none_or(|x| r.right <= x) {
            if let Ok(mut p) = attempt_layers(image, line, r, &actual, 6, tables, identity) {
                results.append(&mut p);
            }
        }
    }
    if results.is_empty() {
        return pending("源底图或影/描边没有独立完整证据");
    }
    // Reject conflicting mutations. Several hypotheses may have differently
    // sized rectangles but must restore exactly the same source pixels.
    let restoration = |p: &ProvedLine| -> BTreeMap<(usize, usize), PixelColor> {
        let paper = p.paper.as_ref().unwrap();
        points(p.rect)
            .filter(|&(x, y)| !paper.exposed.get(x, y))
            .map(|(x, y)| ((x, y), paper.pixels[idx(p.rect, x, y)]))
            .collect()
    };
    let first = restoration(&results[0]);
    if results.iter().skip(1).any(|x| restoration(x) != first) {
        return pending("多种背景或颜色层解释发生冲突");
    }
    results.sort_by_key(|p| p.rect.area().unwrap_or(usize::MAX));
    results.remove(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn image(w: usize, h: usize, pixels: Vec<Rgba>) -> ScanImage {
        ScanImage::new(
            w,
            h,
            pixels,
            None,
            vec![],
            false,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap()
    }
    #[test]
    fn exterior_missing_effect_requires_a_complete_independent_same_paper_domain() {
        let (w, h) = (9, 10);
        let paper = [24, 37, 51, 255];
        let pen = [240, 245, 251, 255];
        let shade = [19, 20, 21, 255];
        let r = Rect::new(2, 2, 5, 8);
        let dots = [(2, 3), (3, 4), (4, 5), (4, 6)];
        let extra = HashSet::from([(5, 6), (5, 7)]);
        let mask = written_mask(r, &dots).unwrap();
        let mut pixels = vec![paper; w * h];
        for (x, y) in dots {
            pixels[y * w + x] = pen;
        }
        for &(x, y) in &extra {
            pixels[y * w + x] = shade;
        }
        let original = image(w, h, pixels.clone());
        let proof = phase_proof(&original, &mask, Phase::Flat, "fixture").unwrap();
        let check = |im: &ScanImage, shade| {
            supports_exterior_effect(
                im,
                &proof,
                &mask,
                &extra,
                shade,
                &SystemTables::default(),
                "fixture",
            )
        };
        assert!(check(&original, shade));
        let mut bare = pixels.clone();
        for &(x, y) in &extra {
            bare[y * w + x] = paper;
        }
        assert!(!check(&image(w, h, bare), paper));
        // A partial match or a different physical original in the enlarged
        // domain is not proof of a completely missing source shadow.
        let mut partial = pixels.clone();
        partial[6 * w + 5] = [170, 53, 84, 255];
        assert!(!check(&image(w, h, partial), shade));
        let mut neighbour = pixels;
        for y in 2..6 {
            neighbour[y * w + 5] = [100 + y as u8, 36, 96, 255];
        }
        assert!(!check(&image(w, h, neighbour), shade));
    }
    #[test]
    fn measured_effect_envelope_extends_width_without_claiming_next_physical_row() {
        use std::sync::Arc;
        let (w, h) = (38, 24);
        let bg = [37, 60, 82, 255];
        let pen = [233, 241, 250, 255];
        let cast = [19, 19, 20, 255];
        let foreign = [144, 19, 43, 255];
        let cols = vec![
            0b001111111110,
            0b000100010010,
            0b001101011110,
            0b000100010000,
            0b000111110010,
            0b000101011100,
            0b000100010000,
            0b000111110010,
            0b001101111110,
            0b000101001000,
            0b000100011110,
            0b001111111110,
        ];
        let variants = vec![GlyphVariant {
            face: 0,
            ch: '界',
            bearing: 0,
            advance: 12,
            bold: false,
            cropped_bottom: vec![],
            missing_column: 0,
            kind: VariantKind::Exact,
        }];
        let shape = Arc::new(GlyphShape {
            height: 12,
            area: cols.iter().map(|v: &u16| v.count_ones() as usize).sum(),
            columns: cols.clone(),
            variants: variants.clone(),
            anchor: true,
            clipped: false,
        });
        let letters = (0..2)
            .map(|i| Letter {
                hit: GlyphHit {
                    top: 4,
                    left: 4 + i * 12,
                    right: 16 + i * 12,
                    shape: shape.clone(),
                    planes: vec![],
                    baseline: 4,
                    line_size: 12,
                },
                variant: Some(variants[0].clone()),
                dy: 0,
                unresolved: false,
            })
            .collect::<Vec<_>>();
        let line = Line {
            top: 4,
            size: 12,
            letters,
            column_end: None,
            column_start: 0,
            strip: false,
            unread: vec![],
        };
        let mut raw = vec![bg; w * h];
        let ink = raw_ink(&image(w, h, raw.clone()), &line).unwrap();
        let set = ink.iter().copied().collect::<HashSet<_>>();
        for &(x, y) in &ink {
            raw[(y + 1) * w + x + 1] = cast;
        }
        for &(x, y) in &ink {
            raw[y * w + x] = pen
        }
        // Separate panel below the nominal row. Its original pixels must
        // not be included in the recovered paper or erased.
        for x in 0..w {
            raw[16 * w + x] = foreign
        }
        let im = image(w, h, raw.clone());
        let p = prove_line(&im, &line, &SystemTables::default(), "source");
        assert!(p.issue.is_none(), "{:?}", p.issue);
        assert_eq!(p.rect, Rect::new(4, 4, 29, 16));
        assert_eq!(p.ink.count(), ink.len());
        let shadow = p
            .layers
            .iter()
            .find(|l| l.kind == LayerKind::Shadow)
            .unwrap();
        assert_eq!(
            shadow.mask.count(),
            ink.iter()
                .filter(|&&(x, y)| !set.contains(&(x + 1, y + 1)))
                .count()
        );
        let paper = p.paper.unwrap();
        let mut paint = PixelMask::zeros(p.rect).unwrap();
        for layer in &p.layers {
            for (i, &v) in layer.mask.bits.iter().enumerate() {
                paint.bits[i] |= v
            }
        }
        revalidate_paper(&im, &paint, &paper, &SystemTables::default(), "source").unwrap();
        assert!(paper.pixels.iter().all(|p| p.rgba == bg));
        // An unexplained source pixel inside the actual effect domain must
        // still invalidate the same proposed source.
        raw[4 * w + 4] = foreign;
        let bad = image(w, h, raw);
        assert!(prove_line(&bad, &line, &SystemTables::default(), "source")
            .issue
            .is_some());
    }

    #[test]
    fn phases_require_exact_independent_pixels() {
        let bg = |x: usize, y: usize| {
            if (x + y) % 3 == 0 {
                [7, 80, 90, 255]
            } else {
                [8, 20, 30, 255]
            }
        };
        let r = Rect::new(2, 1, 14, 9);
        let mut m = PixelMask::zeros(r).unwrap();
        let mut p = (0..10)
            .flat_map(|y| (0..16).map(move |x| bg(x, y)))
            .collect::<Vec<_>>();
        for y in 2..8 {
            for x in [4, 7, 9] {
                m.bits[idx(r, x, y)] = 1;
                p[y * 16 + x] = [255, 255, 255, 255];
            }
        }
        let a = image(16, 10, p.clone());
        let proof = phase_proof(&a, &m, Phase::Diagonal(3, false), "test").unwrap();
        for (x, y) in points(r) {
            assert_eq!(proof.pixels[idx(r, x, y)].rgba, bg(x, y));
        }
        p[3 * 16 + 5] = [6, 6, 6, 255];
        assert!(phase_proof(&image(16, 10, p), &m, Phase::Diagonal(3, false), "test").is_none());
    }
    #[test]
    fn displaced_shadow_needs_a_shared_actual_missing_source_pattern() {
        let r = Rect::new(0, 0, 16, 10);
        let ink = written_mask(
            r,
            &[
                (2, 2),
                (3, 2),
                (4, 2),
                (6, 2),
                (7, 2),
                (8, 2),
                (10, 2),
                (11, 2),
                (12, 2),
                (2, 5),
                (3, 5),
                (4, 5),
            ],
        )
        .unwrap();
        let standard = cast_mask(&ink, 1, 1).unwrap();
        let mut observed = standard.clone();
        // Two actual cast points share one observed y displacement.
        observed.bits[idx(r, 3, 3)] = 0;
        observed.bits[idx(r, 4, 3)] = 0;
        observed.bits[idx(r, 3, 4)] = 1;
        observed.bits[idx(r, 4, 4)] = 1;
        assert!(valid_observed_cast(&ink, &observed));
        let mut dot = standard.clone();
        dot.bits[idx(r, 2, 3)] = 1;
        assert!(!valid_observed_cast(&ink, &dot));
        let mut lone = standard.clone();
        lone.bits[idx(r, 3, 3)] = 0;
        lone.bits[idx(r, 3, 4)] = 1;
        assert!(!valid_observed_cast(&ink, &lone));
        let mut unrelated = standard.clone();
        unrelated.bits[idx(r, 3, 3)] = 0;
        unrelated.bits[idx(r, 7, 3)] = 0;
        unrelated.bits[idx(r, 3, 4)] = 1;
        unrelated.bits[idx(r, 7, 4)] = 1;
        assert!(!valid_observed_cast(&ink, &unrelated));
        let mut subset = standard.clone();
        subset.bits[idx(r, 3, 3)] = 0;
        assert!(valid_observed_cast(&ink, &subset));
    }
    #[test]
    fn duplicate_source_indices_are_not_interchangeable() {
        let w = 8;
        let h = 4;
        let palette = vec![[5, 5, 5, 255], [5, 5, 5, 255], [200, 200, 200, 255]];
        let mut ix = vec![0; w * h];
        ix[2] = 1;
        ix[9] = 2;
        let img = ScanImage::new(
            w,
            h,
            ix.iter().map(|&i| palette[i as usize]).collect(),
            Some(ix),
            palette,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap();
        let mut m = PixelMask::zeros(img.bounds()).unwrap();
        m.bits[9] = 1;
        assert!(phase_proof(&img, &m, Phase::Flat, "test").is_none());
    }
    #[test]
    fn xor_requires_connected_phase_graph() {
        let r = Rect::new(0, 0, 6, 6);
        let mut m = PixelMask::zeros(r).unwrap();
        let mut p = vec![];
        for (x, y) in points(r) {
            let off = (x + y) % 2 == 0;
            m.bits[idx(r, x, y)] = ((x < 3) != (y < 3)) as u8;
            p.push(if m.get(x, y) {
                [240, 240, 240, 255]
            } else if off {
                [20, 20, 20, 255]
            } else {
                [40, 40, 40, 255]
            });
        }
        assert!(xor_proof(&image(6, 6, p), &m, "test").is_none());
    }
}

pub(crate) fn revalidate_paper(
    image: &ScanImage,
    paint: &PixelMask,
    record: &PaperProof,
    tables: &SystemTables,
    identity: &str,
) -> Result<()> {
    ensure!(
        paint.rect == record.rect && paint.bits.len() == record.pixels.len(),
        "底图证据的范围不符"
    );
    let candidates = possible_paper(image, paint, tables, identity);
    ensure!(!candidates.is_empty(), "底图独立观测已失效");
    ensure!(
        candidates.iter().all(|p| p.pixels == record.pixels
            && p.exposed == record.exposed
            && (p.kind == PaperKind::TransparentSolid)
                == (record.kind == PaperKind::TransparentSolid)),
        "隐藏底图与重新推断结果不符"
    );
    Ok(())
}

/// A real unpainted-band observation. RGB is kept independently of each
/// source's palette mapping. Distinct file fingerprints, not filenames,
/// constitute independent witnesses.
#[derive(Debug, Clone)]
pub(crate) struct SharedBand {
    pub source: SourceIdentity,
    pub frame: FrameSpec,
    pub transform: FrameTransform,
    pub band: Rect,
    pub field: Rect,
    pub visible: PixelMask,
    pub colors: Vec<Rgba>,
    pub border: Vec<Rgba>,
    pub view_size: [usize; 2],
    pub proved: ProvedLine,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct SharedKey {
    width: usize,
    height: usize,
    top: usize,
    bottom: usize,
    border: Vec<Rgba>,
}
impl SharedBand {
    pub fn key(&self) -> SharedKey {
        SharedKey {
            width: self.view_size[0],
            height: self.view_size[1],
            top: self.band.top,
            bottom: self.band.bottom,
            border: self.border.clone(),
        }
    }
    fn witness(&self) -> PeerWitness {
        PeerWitness {
            source: self.source.clone(),
            frame: self.frame,
            transform: self.transform,
            band: self.band,
            visible: self.visible.clone(),
        }
    }
}
fn shared_observation_model(
    image: &ScanImage,
    line: &Line,
    source: &SourceIdentity,
    frame: FrameSpec,
    cast: bool,
) -> Option<SharedBand> {
    if line.confirmed_text().is_none() || line.letters.iter().any(|c| c.ch() == Some('￼')) {
        return None;
    }
    let actual = raw_ink(image, line).ok()?;
    let base = line.rect()?.intersect(image.bounds())?;
    let l = line.letters.first()?.origin().max(0) as usize;
    let r = line.letters.last()?.end().max(base.right as i32).max(0) as usize;
    let field = expanded(
        Rect::new(l.min(base.left), base.top, r.min(image.width), base.bottom),
        image,
        0,
        0,
        usize::from(cast),
        usize::from(cast),
    );
    if field.top == 0
        || field.bottom >= image.height
        || field.left < line.column_start
        || line.column_end.is_some_and(|x| field.right > x)
    {
        return None;
    }
    let ink = written_mask(field, &actual).ok()?;
    let shadow = if cast {
        cast_mask(&ink, 1, 1).ok()?
    } else {
        PixelMask::zeros(field).ok()?
    };
    let shade = if cast {
        Some(shade(image, &shadow, &ink)?)
    } else {
        None
    };
    let painted = combine(&ink, &shadow).ok()?;
    let band = Rect::new(0, field.top, image.width, field.bottom);
    let mut visible = PixelMask::zeros(band).ok()?;
    let mut colors = vec![];
    let ink_colors: HashSet<_> = actual
        .iter()
        .map(|&(x, y)| image.pixel(x, y).map(|p| p.rgba))
        .collect::<Option<HashSet<_>>>()?;
    // Exact full-band no independent text colour in the exposed portion;
    // otherwise unrelated art might supply text-coloured evidence.
    for (x, y) in points(band) {
        let p = visible_color(image, x, y)?;
        let exposed = !painted.get(x, y);
        if exposed && (ink_colors.contains(&p.rgba) || shade.is_some_and(|s| p.rgba == s.rgba)) {
            return None;
        }
        visible.bits[idx(band, x, y)] = u8::from(exposed);
        colors.push(p.rgba);
    }
    let border = [band.top - 1, band.bottom]
        .into_iter()
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .map(|(x, y)| visible_color(image, x, y).map(|p| p.rgba))
        .collect::<Option<Vec<_>>>()?;
    let mut layers = vec![layer(image, LayerKind::Primary, ink.clone()).ok()?];
    if cast {
        layers.push(layer(image, LayerKind::Shadow, shadow).ok()?)
    }
    let proved = ProvedLine {
        line: line.clone(),
        rect: field,
        ink,
        paper: None,
        layers,
        protected: vec![],
        issue: Some("共享纸带等待独立原始图像".into()),
        grid: None,
    };
    Some(SharedBand {
        source: source.clone(),
        frame,
        transform: image.transform,
        band,
        field,
        visible,
        colors,
        border,
        view_size: [image.width, image.height],
        proved,
    })
}

pub(crate) fn shared_observations(
    image: &ScanImage,
    line: &Line,
    source: &SourceIdentity,
    frame: FrameSpec,
) -> Vec<SharedBand> {
    [false, true]
        .into_iter()
        .filter_map(|cast| shared_observation_model(image, line, source, frame, cast))
        .collect()
}
/// Exactly combine original *visible* data, refusing order-dependent voting,
/// aliases and disagreement. Missing cells cannot be filled by other hidden
/// cells, even if recognition rendered the same text.
pub(crate) fn combine_shared_bands(bands: &[SharedBand]) -> Option<Vec<Rgba>> {
    let first = bands.first()?;
    let key = first.key();
    let unique: HashSet<_> = bands
        .iter()
        .map(|b| b.source.fingerprint.as_str())
        .collect();
    if unique.len() < 2
        || bands.iter().any(|b| {
            b.key() != key
                || b.visible.rect != b.band
                || b.colors.len() != first.colors.len()
                || b.visible.bits.len() != first.colors.len()
        })
    {
        return None;
    }
    let mut pixels = vec![None; first.colors.len()];
    for band in bands {
        for (i, &c) in band.colors.iter().enumerate() {
            if band.visible.bits[i] != 1 {
                continue;
            }
            if pixels[i].is_some_and(|p| p != c) {
                return None;
            }
            pixels[i] = Some(c)
        }
    }
    pixels.into_iter().collect()
}
fn proven_palette_color(
    image: &ScanImage,
    rgba: Rgba,
    seen: &HashSet<PixelColor>,
) -> Option<PixelColor> {
    if !image.native_indexed {
        return Some(PixelColor { rgba, index: None });
    }
    let mut found = seen.iter().filter(|p| p.rgba == rgba);
    if let Some(&p) = found.next() {
        if found.next().is_none() {
            return Some(p);
        } else {
            return None;
        }
    }
    let mut i = image
        .palette
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == rgba);
    let (n, _) = i.next()?;
    if i.next().is_some() {
        return None;
    }
    Some(PixelColor {
        rgba,
        index: Some(n as u8),
    })
}
pub(crate) fn finish_shared(
    image: &ScanImage,
    target: &SharedBand,
    bands: &[SharedBand],
) -> Option<ProvedLine> {
    let surface = combine_shared_bands(bands)?;
    let r = target.field;
    let mut exposed = PixelMask::zeros(r).ok()?;
    let mut pixels = vec![];
    let seen: HashSet<_> = points(target.band)
        .filter(|&(x, y)| target.visible.get(x, y))
        .map(|(x, y)| image.pixel(x, y))
        .collect::<Option<HashSet<_>>>()?;
    for (x, y) in points(r) {
        let original = image.pixel(x, y)?;
        let rgba = surface[idx(target.band, x, y)];
        if target.visible.get(x, y) {
            if rgba != original.rgba {
                return None;
            }
            exposed.bits[idx(r, x, y)] = 1;
            pixels.push(original)
        } else {
            if rgba == original.rgba {
                return None;
            }
            pixels.push(proven_palette_color(image, rgba, &seen)?)
        }
    }
    let mut peer_records = bands.iter().map(SharedBand::witness).collect::<Vec<_>>();
    peer_records.sort_by(|a, b| {
        a.source
            .fingerprint
            .cmp(&b.source.fingerprint)
            .then(a.source.relative_path.cmp(&b.source.relative_path))
    });
    peer_records.dedup_by(|a, b| a.source.fingerprint == b.source.fingerprint);
    let witnesses = peer_records
        .iter()
        .map(|b| Witness {
            asset: b.source.fingerprint.clone(),
            rect: b.band,
            purpose: "independent original exposed common paper band".into(),
        })
        .collect();
    let mut line = target.proved.clone();
    line.paper = Some(PaperProof {
        rect: r,
        pixels,
        kind: PaperKind::SharedWitness,
        witnesses,
        shared: peer_records,
        exposed,
    });
    line.issue = None;
    validate_line(image, &line).ok()?;
    Some(line)
}
/// Re-read shared original surfaces through a resolver bound to immutable
/// originals and exact frame transforms. All overlap and border pixels must
/// agree again; same-source aliases and one-pixel conflicts are rejected.
pub(crate) struct VerifiedPeer {
    image: ScanImage,
    witness: PeerWitness,
}
impl VerifiedPeer {
    pub(crate) fn from_natural(
        image: ScanImage,
        w: &PeerWitness,
        catalog: &super::glyph::GlyphCatalog,
    ) -> Result<Self> {
        super::pipeline::validate_peer_observation(&image, w, catalog)?;
        Ok(Self {
            image,
            witness: w.clone(),
        })
    }
}
pub(crate) fn revalidate_shared(
    image: &ScanImage,
    paint: &PixelMask,
    record: &PaperProof,
    identity: &str,
    resolver: &dyn Fn(&PeerWitness) -> Result<VerifiedPeer>,
) -> Result<()> {
    ensure!(
        record.kind == PaperKind::SharedWitness
            && record.shared.len() >= 2
            && record
                .shared
                .iter()
                .any(|p| p.source.fingerprint == identity),
        "共享底图缺少独立来源"
    );
    let own = record
        .shared
        .iter()
        .find(|p| p.source.fingerprint == identity)
        .context("共享带缺自身")?;
    ensure!(
        record.shared.iter().all(|p| p.band == own.band),
        "共享带物理范围不同"
    );
    let mut unique = HashSet::new();
    let mut combined: Vec<Option<Rgba>> = vec![];
    let mut border: Option<Vec<Rgba>> = None;
    let mut own_seen = HashSet::new();
    let mut own_band = None;
    for peer in &record.shared {
        ensure!(
            unique.insert(peer.source.fingerprint.as_str()),
            "同一原图不可重复见证"
        );
        let source = if peer.source.fingerprint == identity {
            image.clone()
        } else {
            let verified = resolver(peer)?;
            ensure!(verified.witness == *peer, "共享可见证据未经真实原图核验");
            verified.image
        };
        ensure!(
            source.transform == peer.transform
                && peer.band.within(source.width, source.height)
                && peer.band.left == 0
                && peer.band.right == source.width
                && peer.band.top > 0
                && peer.band.bottom < source.height
                && peer.visible.rect == peer.band
                && peer.visible.bits.len() == peer.band.area().unwrap_or(0)
                && peer.visible.bits.iter().all(|&b| b <= 1),
            "共享带几何失效"
        );
        let edge = [peer.band.top - 1, peer.band.bottom]
            .into_iter()
            .flat_map(|y| (0..source.width).map(move |x| (x, y)))
            .map(|(x, y)| visible_color(&source, x, y).map(|p| p.rgba))
            .collect::<Option<Vec<_>>>()
            .context("共享带边界含透明")?;
        if let Some(ref b) = border {
            ensure!(*b == edge, "共享带边界不一致")
        } else {
            border = Some(edge)
        }
        if combined.is_empty() {
            combined.resize(peer.visible.bits.len(), None)
        }
        ensure!(
            combined.len() == peer.visible.bits.len(),
            "共享带尺寸不一致"
        );
        for (x, y) in points(peer.band) {
            let p = visible_color(&source, x, y).context("共享见证含不确定透明色")?;
            if peer.source.fingerprint == identity {
                let own = !paint.get(x, y);
                ensure!(peer.visible.get(x, y) == own, "源图显露范围不符");
                if own {
                    own_seen.insert(p);
                }
            }
            if !peer.visible.get(x, y) {
                continue;
            }
            let i = idx(peer.band, x, y);
            ensure!(combined[i].is_none_or(|v| v == p.rgba), "共享见证冲突");
            combined[i] = Some(p.rgba);
        }
        if peer.source.fingerprint == identity {
            own_band = Some(peer.band)
        }
    }
    let band = own_band.context("共享纸面未绑定当前源图")?;
    ensure!(
        band.contains_rect(paint.rect) && combined.iter().all(Option::is_some),
        "共享纸面仍有未见区域"
    );
    for (x, y) in points(paint.rect) {
        let expected = if paint.get(x, y) {
            proven_palette_color(image, combined[idx(band, x, y)].unwrap(), &own_seen)
                .context("共享底色索引歧义")?
        } else {
            image.pixel(x, y).context("源纸面丢失")?
        };
        ensure!(
            record.pixels[idx(paint.rect, x, y)] == expected,
            "共享纸面已改变"
        );
    }
    Ok(())
}

#[cfg(test)]
mod shared_tests {
    use super::*;
    fn band(id: &str, hide: usize, conflict: bool) -> SharedBand {
        let r = Rect::new(0, 1, 4, 3);
        let mut visible = PixelMask::zeros(r).unwrap();
        visible.bits.fill(1);
        visible.bits[hide] = 0;
        let mut colors = (0..8)
            .map(|i| [i as u8 + 20, 40, 60, 255])
            .collect::<Vec<_>>();
        colors[hide] = [240, 240, 240, 255];
        if conflict {
            colors[4] = [44, 44, 44, 255]
        }
        let source = SourceIdentity {
            relative_path: format!("{id}.png"),
            fingerprint: id.into(),
            format: SourceFormat::Png {
                color_type: 3,
                depth: 8,
            },
            width: 4,
            height: 5,
        };
        let line = Line {
            top: 1,
            size: 8,
            letters: vec![],
            column_end: None,
            column_start: 0,
            strip: false,
            unread: vec![],
        };
        SharedBand {
            source,
            frame: FrameSpec {
                rect: Rect::new(0, 0, 4, 5),
                grid: None,
                number: None,
            },
            transform: FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
            band: r,
            field: r,
            visible,
            colors,
            border: vec![[10, 30, 50, 255]; 8],
            view_size: [4, 5],
            proved: ProvedLine {
                line,
                rect: r,
                ink: PixelMask::zeros(r).unwrap(),
                paper: None,
                layers: vec![],
                protected: vec![],
                issue: None,
                grid: None,
            },
        }
    }
    #[test]
    fn complementary_original_bands_not_votes() {
        let a = band("a", 0, false);
        let b = band("b", 1, false);
        let truth = (0..8)
            .map(|i| [i as u8 + 20, 40, 60, 255])
            .collect::<Vec<_>>();
        assert_eq!(
            combine_shared_bands(&[a.clone(), b.clone()]),
            Some(truth.clone())
        );
        assert_eq!(
            combine_shared_bands(&[b.clone(), a.clone()]),
            Some(truth.clone())
        );
        assert_eq!(combine_shared_bands(&[a.clone(), a.clone()]), None);
        assert_eq!(
            combine_shared_bands(&[a.clone(), b.clone(), b.clone()]),
            Some(truth)
        );
        assert_eq!(combine_shared_bands(&[a, b, band("c", 2, true)]), None);
    }
}

/// A larger visible continuation of an already proved physical paper surface.
/// No erased pixels outside the original are introduced. The candidate box
/// cannot pass through another source colour, role, frame or measured column.
pub(crate) fn capacity_proof(
    image: &ScanImage,
    line: &ProvedLine,
    tables: &SystemTables,
    identity: &str,
    roles: &[RoleEvidence],
) -> Option<PaperProof> {
    let base = line.paper.as_ref()?;
    let r = base.rect;
    let max_extend = 320usize.min(image.width);
    let period = match base.kind {
        PaperKind::Solid | PaperKind::TransparentSolid | PaperKind::RowGradient => 1,
        PaperKind::Periodic { width, .. } if width > 0 && width <= r.width() => width,
        _ => return None,
    };
    // Derive the horizontal phase directly from proved values, not the enum
    // alone; this also handles diagonals measured on each individual row.
    if !(r.top..r.bottom).all(|y| {
        (r.left..r.right).all(|x| {
            base.pixels[idx(r, x, y)] == base.pixels[idx(r, r.left + (x - r.left) % period, y)]
        })
    }) {
        return None;
    }
    let predicted = |x: usize, y: usize| {
        let phase = (x % period + period - r.left % period) % period;
        base.pixels[idx(r, r.left + phase, y)]
    };
    let protected = |x: usize, y: usize| {
        roles.iter().chain(&line.protected).any(|v| {
            !matches!(
                v.kind,
                RoleKind::Unreferenced | RoleKind::TranslationCandidate
            ) && v.rect.is_none_or(|q| q.contains(x, y))
                && v.mask.as_ref().is_none_or(|m| m.get(x, y))
        })
    };
    let mut left = r.left;
    let mut right = r.right;
    while left
        > line
            .line
            .column_start
            .max(r.left.saturating_sub(max_extend))
    {
        let x = left - 1;
        if !(r.top..r.bottom)
            .all(|y| !protected(x, y) && image.pixel(x, y) == Some(predicted(x, y)))
        {
            break;
        }
        left = x
    }
    while right
        < line
            .line
            .column_end
            .unwrap_or(image.width)
            .min(image.width)
            .min(r.right.saturating_add(max_extend))
    {
        let x = right;
        if !(r.top..r.bottom)
            .all(|y| !protected(x, y) && image.pixel(x, y) == Some(predicted(x, y)))
        {
            break;
        }
        right += 1
    }
    let mut top = r.top;
    let mut bottom = r.bottom;
    // A solid, physically repeated two-dimensional paper can be extended one
    // normal line vertically if every new raw source pixel independently matches.
    let row_period = match base.kind {
        PaperKind::Solid | PaperKind::TransparentSolid => Some(1),
        PaperKind::Periodic { height, .. } if height > 0 && height <= r.height() => Some(height),
        _ => None,
    };
    if let Some(vp) = row_period {
        let phase_ok = (r.top..r.bottom).all(|y| {
            (r.left..r.right).all(|x| {
                base.pixels[idx(r, x, y)] == base.pixels[idx(r, x, r.top + (y - r.top) % vp)]
            })
        });
        if phase_ok {
            let expected =
                |x: usize, y: usize| predicted(x, r.top + (y % vp + vp - r.top % vp) % vp);
            while top > r.top.saturating_sub(line.line.size as usize) {
                let y = top - 1;
                if !(left..right)
                    .all(|x| !protected(x, y) && image.pixel(x, y) == Some(expected(x, y)))
                {
                    break;
                }
                top = y
            }
            while bottom
                < image
                    .height
                    .min(r.bottom.saturating_add(line.line.size as usize))
            {
                let y = bottom;
                if !(left..right)
                    .all(|x| !protected(x, y) && image.pixel(x, y) == Some(expected(x, y)))
                {
                    break;
                }
                bottom += 1
            }
        }
    }
    let cap = Rect::new(left, top, right, bottom);
    if cap == r {
        return None;
    }
    let paint = PixelMask::new(
        cap,
        points(cap)
            .map(|(x, y)| u8::from(r.contains(x, y) && !base.exposed.get(x, y)))
            .collect(),
    )
    .ok()?;
    let candidates = possible_paper(image, &paint, tables, identity);
    let first = candidates.first()?;
    if candidates.iter().any(|p| p.pixels != first.pixels) {
        return None;
    }
    if points(r).any(|(x, y)| first.pixels[idx(cap, x, y)] != base.pixels[idx(r, x, y)]) {
        return None;
    }
    Some(first.clone())
}

/// Reconstruct a completely unoccupied extra paragraph row only from an
/// already measured exact horizontal/vertical phase and actual raw pixels.
/// Every new pixel is visible and must match the earlier source paper;
/// neighbouring objects, different pane edges and transparency stop it.
pub(crate) fn continuation_paper(
    image: &ScanImage,
    base: &PaperProof,
    rect: Rect,
    roles: &[RoleEvidence],
    identity: &str,
) -> Option<PaperProof> {
    if !rect.within(image.width, image.height) {
        return None;
    }
    let (w, h) = match base.kind {
        PaperKind::Solid | PaperKind::TransparentSolid => (1, 1),
        PaperKind::Periodic { width, height } if width > 0 && height > 0 => (width, height),
        _ => return None,
    };
    if w > base.rect.width() || h > base.rect.height() {
        return None;
    }
    let phase = |x: usize, y: usize| {
        (
            base.rect.left + (x % w + w - base.rect.left % w) % w,
            base.rect.top + (y % h + h - base.rect.top % h) % h,
        )
    };
    if points(base.rect).any(|(x, y)| {
        let (a, b) = phase(x, y);
        base.pixels[idx(base.rect, x, y)] != base.pixels[idx(base.rect, a, b)]
    }) {
        return None;
    }
    let mut pixels = vec![];
    for (x, y) in points(rect) {
        if roles.iter().any(|r| {
            !matches!(
                r.kind,
                RoleKind::TranslationCandidate | RoleKind::Unreferenced
            ) && r.rect.is_none_or(|r| r.contains(x, y))
                && r.mask.as_ref().is_none_or(|m| m.get(x, y))
        }) {
            return None;
        }
        let (a, b) = phase(x, y);
        let p = image.pixel(x, y)?;
        if !valid_paper_color(image, p, base.kind) || p != base.pixels[idx(base.rect, a, b)] {
            return None;
        }
        pixels.push(p)
    }
    let exposed = PixelMask::new(rect, vec![1; rect.area()?]).ok()?;
    Some(PaperProof {
        rect,
        pixels,
        kind: base.kind,
        witnesses: vec![
            Witness {
                asset: identity.into(),
                rect: base.rect,
                purpose: "prior exact paragraph paper phase".into(),
            },
            Witness {
                asset: identity.into(),
                rect,
                purpose: "entire extra row independently visible".into(),
            },
        ],
        shared: vec![],
        exposed,
    })
}
