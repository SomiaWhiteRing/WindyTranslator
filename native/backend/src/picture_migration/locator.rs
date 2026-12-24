//! Colour-plane discovery and literal source-cell matching.
//!
//! This ports the old middle-eight-row seed/full-column automata. Plane masks
//! are proposals, not recolouring or permission to erase. Whole source glyphs
//! and all alternatives reach joining; no OCR/word/filename hints are used.

use super::glyph::GlyphCatalog;
use super::types::{FrameTransform, GlyphHit, GlyphShape, PlaneKind, Rect, Rgba, ScanImage};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

#[derive(Debug, Default)]
struct Node {
    edges: Vec<(u16, u32)>,
    fail: u32,
    out: Vec<usize>,
}
impl Node {
    fn edge(&self, symbol: u16) -> Option<u32> {
        if self.edges.len() <= 4 {
            self.edges.iter().find(|x| x.0 == symbol).map(|x| x.1)
        } else {
            self.edges
                .binary_search_by_key(&symbol, |p| p.0)
                .ok()
                .map(|i| self.edges[i].1)
        }
    }
}

/// Aho-Corasick on complete integer columns, not Unicode code points or lossy
/// projected width keys. Build once per installed font catalog.
#[derive(Debug)]
struct Automaton {
    nodes: Vec<Node>,
    root: Vec<u32>,
}
impl Automaton {
    fn new() -> Self {
        Self {
            nodes: vec![Node::default()],
            root: vec![],
        }
    }
    fn add(&mut self, word: &[u16], value: usize) {
        if word.is_empty() {
            return;
        }
        let mut state = 0u32;
        for &symbol in word {
            let n = state as usize;
            state = match self.nodes[n].edges.binary_search_by_key(&symbol, |x| x.0) {
                Ok(i) => self.nodes[n].edges[i].1,
                Err(i) => {
                    let to = self.nodes.len() as u32;
                    self.nodes.push(Node::default());
                    self.nodes[n].edges.insert(i, (symbol, to));
                    to
                }
            };
        }
        self.nodes[state as usize].out.push(value);
    }
    fn seal(&mut self) {
        let max = self.nodes[0]
            .edges
            .last()
            .map(|x| usize::from(x.0))
            .unwrap_or(0);
        self.root = vec![0; max + 1];
        let mut queue = VecDeque::new();
        for &(symbol, child) in &self.nodes[0].edges {
            self.root[symbol as usize] = child;
            queue.push_back(child);
        }
        while let Some(parent) = queue.pop_front() {
            let children = self.nodes[parent as usize].edges.clone();
            for (symbol, child) in children {
                let fail = self.transition(self.nodes[parent as usize].fail, symbol);
                let inherited = self.nodes[fail as usize].out.clone();
                let node = &mut self.nodes[child as usize];
                node.fail = fail;
                node.out.extend(inherited);
                queue.push_back(child);
            }
        }
    }
    fn transition(&self, mut state: u32, symbol: u16) -> u32 {
        while state != 0 {
            let node = &self.nodes[state as usize];
            if let Some(next) = node.edge(symbol) {
                return next;
            }
            state = node.fail;
        }
        self.root.get(symbol as usize).copied().unwrap_or(0)
    }
    fn scan(&self, row: &[u16], mut hit: impl FnMut(usize, usize)) {
        let mut state = 0;
        for (x, &symbol) in row.iter().enumerate() {
            state = self.transition(state, symbol);
            for &value in &self.nodes[state as usize].out {
                hit(x, value);
            }
        }
    }
}

#[derive(Debug)]
struct Seed {
    width: usize,
    sizes: Vec<u8>,
}

#[derive(Debug)]
struct Full {
    automaton: Automaton,
    shapes: Vec<Arc<GlyphShape>>,
}

/// Cached immutable indexes; re-used by parallel scans over the same fonts.
#[derive(Debug)]
pub(super) struct LocatorIndex {
    anchors: Automaton,
    seeds: Vec<Seed>,
    full: HashMap<u8, Full>,
}
impl LocatorIndex {
    pub(super) fn build(catalog: &GlyphCatalog) -> Self {
        let mut anchors = Automaton::new();
        let mut seeds = Vec::new();
        for (key, sizes) in &catalog.seeds {
            anchors.add(key, seeds.len());
            seeds.push(Seed {
                width: key.len(),
                sizes: sizes.iter().copied().collect(),
            });
        }
        anchors.seal();
        let full = catalog
            .shapes
            .iter()
            .map(|(&height, shapes)| {
                let mut automaton = Automaton::new();
                for (n, shape) in shapes.iter().enumerate() {
                    automaton.add(&shape.columns, n);
                }
                automaton.seal();
                (
                    height,
                    Full {
                        automaton,
                        shapes: shapes.clone(),
                    },
                )
            })
            .collect();
        Self {
            anchors,
            seeds,
            full,
        }
    }
}

#[derive(Debug, Clone)]
struct Plane {
    selected: Vec<bool>,
    kinds: Vec<PlaneKind>,
}

fn selection(
    used: &[usize],
    counts: &[usize],
    size: usize,
    signature: Vec<bool>,
    kind: PlaneKind,
    planes: &mut Vec<Plane>,
    seen: &mut HashMap<Vec<bool>, usize>,
) {
    let sig: Vec<bool> = used.iter().map(|&i| signature[i]).collect();
    if let Some(&at) = seen.get(&sig) {
        if !planes[at].kinds.contains(&kind) {
            planes[at].kinds.push(kind);
        }
        return;
    }
    let n = counts
        .iter()
        .zip(&signature)
        .filter(|(_, yes)| **yes)
        .map(|(n, _)| n)
        .sum::<usize>();
    if n >= 8 && n <= size.saturating_sub(5) {
        seen.insert(sig, planes.len());
        planes.push(Plane {
            selected: signature,
            kinds: vec![kind],
        });
    }
}

fn planes(
    pixels: &[u8],
    width: usize,
    height: usize,
    palette: &[[u8; 4]],
    visible_only: bool,
) -> Vec<Plane> {
    let mut counts = vec![0usize; palette.len()];
    for &p in pixels {
        counts[p as usize] += 1;
    }
    let used: Vec<usize> = counts
        .iter()
        .enumerate()
        .filter(|(_, n)| **n != 0)
        .map(|(i, _)| i)
        .collect();
    if used.len() < 2 {
        return vec![];
    }
    let gray: Vec<u32> = palette
        .iter()
        .map(|p| (77 * u32::from(p[0]) + 150 * u32::from(p[1]) + 29 * u32::from(p[2])) >> 8)
        .collect();
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    let mut add = |mut s: Vec<bool>, kind: PlaneKind| {
        if visible_only {
            for (selected, color) in s.iter_mut().zip(palette) {
                *selected &= color[3] != 0;
            }
        }
        selection(&used, &counts, pixels.len(), s, kind, &mut out, &mut seen)
    };

    for (threshold, upper) in [(128, true), (128, false), (200, true), (72, false)] {
        add(
            gray.iter()
                .map(|&g| if upper { g >= threshold } else { g < threshold })
                .collect(),
            PlaneKind::Brightness,
        );
    }
    for channel in 0..5u8 {
        let values: Vec<u8> = palette
            .iter()
            .map(|p| match channel {
                0..=2 => p[channel as usize],
                3 => *p[..3].iter().min().unwrap(),
                _ => *p[..3].iter().max().unwrap(),
            })
            .collect();
        for upper in [true, false] {
            add(
                values
                    .iter()
                    .map(|&v| if upper { v >= 128 } else { v < 128 })
                    .collect(),
                PlaneKind::Channel(channel),
            );
        }
    }

    // Independent visible planes: remove the dominant fill and two frequent
    // shades, preserving the old bounded search. Equal ranks use deterministic
    // palette ordering rather than NumPy-version-dependent quicksort ties.
    let mut order = used.clone();
    order.sort_unstable_by_key(|&p| (counts[p], p));
    if order.len() > 2 {
        let dominant = *order.last().unwrap();
        for &shade in &order[order.len() - 3..order.len() - 1] {
            add(
                counts
                    .iter()
                    .enumerate()
                    .map(|(i, n)| *n > 0 && i != dominant && i != shade)
                    .collect(),
                PlaneKind::Gradient,
            );
        }
        if counts[dominant] > pixels.len() / 2 && gray[dominant] >= 72 {
            let light: Vec<bool> = counts
                .iter()
                .enumerate()
                .map(|(i, n)| i != dominant && *n > 0 && gray[i] >= 72)
                .collect();
            add(light.clone(), PlaneKind::Composite);
            for warm in [true, false] {
                add(
                    light
                        .iter()
                        .zip(palette)
                        .map(|(&yes, p)| yes && if warm { p[0] >= p[2] } else { p[0] <= p[2] })
                        .collect(),
                    PlaneKind::ColdWarm,
                );
            }
        }
    }

    let mut edges = vec![0usize; palette.len()];
    let mut edge = |a: u8, b: u8| {
        if a != b {
            edges[a as usize] += 1;
            edges[b as usize] += 1;
        }
    };
    for y in 0..height {
        let row = &pixels[y * width..(y + 1) * width];
        for x in 1..width {
            edge(row[x - 1], row[x]);
        }
        if y != 0 {
            let prior = &pixels[(y - 1) * width..y * width];
            for (&a, &b) in prior.iter().zip(row) {
                edge(a, b);
            }
        }
    }
    let mut neutral: Vec<bool> = counts
        .iter()
        .zip(palette)
        .map(|(&n, p)| {
            let rgb = [p[0] >> 3, p[1] >> 3, p[2] >> 3];
            n > 0 && rgb.iter().max().unwrap() - rgb.iter().min().unwrap() <= 1
        })
        .collect();
    let n = neutral.iter().filter(|x| **x).count();
    if n > 2 && n < used.len() {
        let cast = (0..palette.len())
            .filter(|&i| neutral[i] && gray[i] < 128 && edges[i] > 0)
            .max_by_key(|&i| (edges[i], std::cmp::Reverse(i)));
        if let Some(i) = cast {
            neutral[i] = false;
        }
        add(neutral, PlaneKind::Composite);
    }

    let score: Vec<f64> = edges
        .iter()
        .zip(counts.iter())
        .map(|(&e, &n)| e as f64 / ((n + 1) as f64).sqrt())
        .collect();
    let mut pens = used.clone();
    pens.retain(|&i| edges[i] >= 8);
    pens.sort_unstable_by(|&a, &b| score[b].total_cmp(&score[a]).then_with(|| a.cmp(&b)));
    for p in pens.into_iter().take(8) {
        let ink = (0..palette.len()).map(|i| i == p).collect();
        add(ink, PlaneKind::Index(p as u8));
    }
    out
}

/// Eight bits per x for each successive row, with the source's three blank
/// rows above the first real pixel and eleven beneath it. Backed by u8, making
/// a 512k-pixel band cheap enough to scan once per distinct plane.
fn packed_eight(pixels: &[u8], width: usize, height: usize, selected: &[bool]) -> Result<Vec<u8>> {
    let nrows = height.checked_add(7).context("scan rows overflow")?;
    let n = nrows.checked_mul(width).context("scan plane overflow")?;
    let mut packed = vec![0u8; n];
    for x in 0..width {
        let mut col = 0u8;
        for y in 0..height.min(5) {
            col |= u8::from(selected[pixels[y * width + x] as usize]) << (y + 3);
        }
        packed[x] = col;
    }
    for y in 1..nrows {
        let previous = (y - 1) * width;
        let row = y * width;
        let new_y = y + 4;
        for x in 0..width {
            packed[row + x] = (packed[previous + x] >> 1)
                | if new_y < height {
                    u8::from(selected[pixels[new_y * width + x] as usize]) << 7
                } else {
                    0
                };
        }
    }
    Ok(packed)
}

fn baselines(index: &LocatorIndex, packed: &[u8], width: usize, height: usize) -> Vec<(usize, u8)> {
    let mut offsets = BTreeSet::new();
    let mut row = vec![0u16; width];
    for (y, cols) in packed.chunks_exact(width).enumerate() {
        for (to, &from) in row.iter_mut().zip(cols) {
            *to = u16::from(from);
        }
        index.anchors.scan(&row, |x, id| {
            let seed = &index.seeds[id];
            if x + 1 < seed.width {
                return;
            }
            for &size in &seed.sizes {
                let Some(top) = y.checked_sub((usize::from(size) - 8) / 2) else {
                    continue;
                };
                if top <= height + 6 - usize::from(size) {
                    offsets.insert((top, size));
                }
            }
        });
    }
    offsets.into_iter().collect()
}

fn slot_columns(packed: &[u8], width: usize, top: usize, size: u8, out: &mut [u16]) {
    let y = top * width;
    for x in 0..width {
        let mut value = u16::from(packed[y + x]);
        if size > 8 {
            value |= (u16::from(packed[y + 8 * width + x]) & ((1 << (size - 8)) - 1)) << 8;
        }
        out[x] = value;
    }
}

fn mask_inside(shape: &GlyphShape, top: i32, height: usize) -> bool {
    // Logical cells may start above/be taller than the frame but an accepted
    // observation must never claim an ink pixel outside the physical source.
    (0..usize::from(shape.height)).all(|y| {
        let yy = i64::from(top) + y as i64;
        yy >= 0 && yy < height as i64 || shape.columns.iter().all(|c| (c >> y) & 1 == 0)
    })
}

type HitKey = (i32, i32, u8, usize, usize, usize);

fn add_hit(
    all: &mut HashMap<HitKey, GlyphHit>,
    shape: &Arc<GlyphShape>,
    top: i32,
    baseline: i32,
    line_size: u8,
    left: usize,
    right: usize,
    planes: &[PlaneKind],
    height: usize,
) {
    if !mask_inside(shape, top, height) {
        return;
    }
    let key = (
        top,
        baseline,
        line_size,
        left,
        right,
        Arc::as_ptr(shape) as usize,
    );
    let hit = all.entry(key).or_insert_with(|| GlyphHit {
        top,
        baseline,
        line_size,
        left,
        right,
        shape: Arc::clone(shape),
        planes: vec![],
    });
    for &kind in planes {
        if !hit.planes.contains(&kind) {
            hit.planes.push(kind);
        }
    }
}

fn locate_indexed(
    image: &ScanImage,
    catalog: &GlyphCatalog,
    visible_only: bool,
) -> Result<Vec<GlyphHit>> {
    let (width, height) = (image.width, image.height);
    if width < 4 || height < 6 {
        return Ok(vec![]);
    }
    let Some(pixels) = &image.indices else {
        return Ok(vec![]);
    };
    ensure!(
        width <= i32::MAX as usize && height <= i32::MAX as usize,
        "frame too large"
    );
    ensure!(
        width.checked_mul(height) == Some(pixels.len()),
        "invalid scan plane dimensions"
    );
    ensure!(
        pixels.iter().all(|p| usize::from(*p) < image.palette.len()),
        "invalid scan plane palette index"
    );
    let index = catalog.locator.get_or_init(|| LocatorIndex::build(catalog));
    let step = (512 * 1024 / width).max(64);
    let mut hits = HashMap::new();
    let mut cols = vec![0u16; width];
    for start in (0..height).step_by(step) {
        let end = start.saturating_add(step).saturating_add(12).min(height);
        let band = &pixels[start * width..end * width];
        let bh = end - start;
        if bh < 6 {
            continue;
        }
        for plane in planes(band, width, bh, &image.palette, visible_only) {
            let packed = packed_eight(band, width, bh, &plane.selected)?;
            let mut raised = BTreeSet::new();
            for (y, size) in baselines(index, &packed, width, bh) {
                let top = y as i32 - 3;
                if top >= step as i32 || start != 0 && top < 0 {
                    continue;
                }
                let actual = start as i32 + top;
                let Some(full) = index.full.get(&size) else {
                    continue;
                };
                slot_columns(&packed, width, y, size, &mut cols);
                let mut possible = Vec::new();
                full.automaton.scan(&cols, |x, id| {
                    let shape = &full.shapes[id];
                    let right = x + 1;
                    let Some(left) = right.checked_sub(shape.width()) else {
                        return;
                    };
                    if shape.width() < 3
                        && (left > 0 && cols[left - 1] != 0 || right < width && cols[right] != 0)
                    {
                        return;
                    }
                    if size == 12 && shape.variants.first().is_some_and(|v| v.face == 1) {
                        // This 12px slot is a raised 10px voiced cell, not a
                        // new, incompatible 12px line. Keep both coordinates.
                        raised.insert((top + 2, 10));
                        add_hit(
                            &mut hits,
                            shape,
                            actual,
                            actual + 2,
                            10,
                            left,
                            right,
                            &plane.kinds,
                            height,
                        );
                    } else {
                        possible.push((left, right, shape));
                    }
                });
                if raised.contains(&(top, size)) || possible.iter().any(|(_, _, s)| s.anchor) {
                    for (left, right, shape) in possible {
                        add_hit(
                            &mut hits,
                            shape,
                            actual,
                            actual,
                            size,
                            left,
                            right,
                            &plane.kinds,
                            height,
                        );
                    }
                }
            }
        }
    }
    Ok(finish(hits))
}

fn finish(hits: HashMap<HitKey, GlyphHit>) -> Vec<GlyphHit> {
    let mut result: Vec<GlyphHit> = hits.into_values().collect();
    for hit in &mut result {
        hit.planes.sort_unstable();
    }
    result.sort_by(|a, b| {
        (
            a.baseline,
            a.line_size,
            a.top,
            a.left,
            a.right,
            a.shape.height,
            &a.shape.columns,
        )
            .cmp(&(
                b.baseline,
                b.line_size,
                b.top,
                b.left,
                b.right,
                b.shape.height,
                &b.shape.columns,
            ))
    });
    result
}

/// Exact RGBA local palette for a search region. This is not the source file's
/// palette. It is never persisted or used to authorize rendering/writes.
fn local_palette(image: &ScanImage, r: Rect) -> Option<Vec<Rgba>> {
    let mut counts: HashMap<Rgba, usize> = HashMap::new();
    for y in r.top..r.bottom {
        for &p in &image.rgba[y * image.width + r.left..y * image.width + r.right] {
            *counts.entry(p).or_default() += 1;
        }
    }
    // A wholly transparent rectangle or pure one-off sample noise has no
    // recurring visible plane from which the old glyph proof can start. A
    // regional search must have some independent repeated pixel evidence;
    // use the same minimum eight pixels as legacy plane discovery.
    if !counts.keys().any(|p| p[3] != 0) || r.area().unwrap_or(0).saturating_sub(counts.len()) < 8 {
        return Some(vec![]);
    }
    if counts.len() > 256 {
        return None;
    }
    let mut palette: Vec<Rgba> = counts.into_keys().collect();
    palette.sort_unstable();
    Some(palette)
}

fn region_image(image: &ScanImage, r: Rect, palette: Vec<Rgba>) -> Result<ScanImage> {
    let lookup: HashMap<Rgba, u8> = palette
        .iter()
        .enumerate()
        .map(|(i, &p)| (p, i as u8))
        .collect();
    let mut rgba = Vec::with_capacity(r.area().context("local region overflow")?);
    let mut indices = Vec::with_capacity(rgba.capacity());
    for y in r.top..r.bottom {
        for &p in &image.rgba[y * image.width + r.left..y * image.width + r.right] {
            rgba.push(p);
            indices.push(*lookup.get(&p).context("local color identity changed")?);
        }
    }
    let scale = image.transform.scale;
    let ox = r
        .left
        .checked_mul(scale)
        .and_then(|v| image.transform.origin_x.checked_add(v))
        .context("local frame transform x overflow")?;
    let oy = r
        .top
        .checked_mul(scale)
        .and_then(|v| image.transform.origin_y.checked_add(v))
        .context("local frame transform y overflow")?;
    ScanImage::new(
        r.width(),
        r.height(),
        rgba,
        Some(indices),
        palette,
        false,
        FrameTransform {
            origin_x: ox,
            origin_y: oy,
            scale,
        },
    )
}

fn split_region(r: Rect, cell_width: usize, cell_height: usize) -> Option<(Rect, Rect)> {
    // Split the more elongated dimension. Every span up to one complete
    // supported glyph is contained in at least one child (halo=span−1).
    // No split may create an identical parent; recursion always terminates.
    let (w, h) = (r.width(), r.height());
    let can_x = w > cell_width;
    let can_y = h > cell_height;
    if !can_x && !can_y {
        return None;
    }
    if can_x && (!can_y || w.saturating_mul(cell_height) >= h.saturating_mul(cell_width)) {
        let overlap = (cell_width - 1).min(w - 2);
        let mid = r.left + w / 2;
        let a = Rect::new(r.left, r.top, mid + overlap - overlap / 2, r.bottom);
        let b = Rect::new(mid - overlap / 2, r.top, r.right, r.bottom);
        if a.width() >= w || b.width() >= w {
            None
        } else {
            Some((a, b))
        }
    } else {
        let overlap = (cell_height - 1).min(h - 2);
        let mid = r.top + h / 2;
        let a = Rect::new(r.left, r.top, r.right, mid + overlap - overlap / 2);
        let b = Rect::new(r.left, mid - overlap / 2, r.right, r.bottom);
        if a.height() >= h || b.height() >= h {
            None
        } else {
            Some((a, b))
        }
    }
}

fn locate_truecolor(image: &ScanImage, catalog: &GlyphCatalog) -> Result<Vec<GlyphHit>> {
    let width = image.width;
    let height = image.height;
    ensure!(
        width.checked_mul(height) == Some(image.rgba.len()),
        "invalid truecolor frame dimensions"
    );
    let max_width = catalog
        .shapes
        .values()
        .flatten()
        .map(|s| s.width())
        .max()
        .unwrap_or(0);
    let max_height = catalog
        .shapes
        .keys()
        .copied()
        .max()
        .map(usize::from)
        .unwrap_or(0);
    if max_width == 0 || max_height == 0 {
        return Ok(vec![]);
    }
    let max_width = max_width.max(4);
    let max_height = max_height.max(6);
    // Bound working histograms even on large panoramas. Each stripe retains
    // a full-glyph halo; narrower high-colour regions are bisected only when
    // necessary and never use approximate colour clustering or quantization.
    let step = (512 * 1024 / width).max(max_height * 2);
    let mut regions = Vec::new();
    for y in (0..height).step_by(step) {
        let bottom = y
            .saturating_add(step)
            .saturating_add(max_height - 1)
            .min(height);
        regions.push(Rect::new(0, y, width, bottom));
    }
    let mut seen = BTreeSet::new();
    let mut hits = HashMap::new();
    while let Some(r) = regions.pop() {
        if r.width() < 4 || r.height() < 6 || !seen.insert(r) {
            continue;
        }
        let Some(palette) = local_palette(image, r) else {
            if let Some((a, b)) = split_region(r, max_width, max_height) {
                regions.push(a);
                regions.push(b);
            }
            continue;
        };
        if palette.len() < 2 {
            continue;
        }
        let tile = region_image(image, r, palette)?;
        for h in locate_indexed(&tile, catalog, true)? {
            // Padding outside the actual frame is valid blank slot evidence.
            // Padding invented by an INTERNAL tile edge is not source evidence.
            let bottom = i64::from(h.top) + i64::from(h.shape.height);
            if h.top < 0 && r.top != 0 || bottom > r.height() as i64 && r.bottom != height {
                continue;
            }
            if h.shape.width() < 3
                && (h.left == 0 && r.left != 0 || h.right == r.width() && r.right != width)
            {
                continue;
            }
            let top = h.top + r.top as i32;
            let baseline = h.baseline + r.top as i32;
            let left = h.left + r.left;
            let right = h.right + r.left;
            // A local colour number is diagnostic only, not a native source
            // index. Keep its exact-colour-plane origin, not the temporary byte.
            let planes = h
                .planes
                .into_iter()
                .map(|p| match p {
                    PlaneKind::Index(_) => PlaneKind::Edge,
                    _ => p,
                })
                .collect::<Vec<_>>();
            add_hit(
                &mut hits,
                &h.shape,
                top,
                baseline,
                h.line_size,
                left,
                right,
                &planes,
                height,
            );
        }
    }
    Ok(finish(hits))
}

pub(crate) fn locate(image: &ScanImage, catalog: &GlyphCatalog) -> Result<Vec<GlyphHit>> {
    ensure!(
        image.width <= i32::MAX as usize && image.height <= i32::MAX as usize,
        "frame too large"
    );
    if image.width < 4 || image.height < 6 {
        return Ok(vec![]);
    }
    if image.indices.is_some() {
        locate_indexed(image, catalog, false)
    } else {
        locate_truecolor(image, catalog)
    }
}

#[cfg(test)]
mod tests {
    use super::super::glyph::GlyphCell;
    use super::*;

    fn glyph(ch: char, cols: &[u16]) -> GlyphCell {
        GlyphCell {
            face: 0,
            ch,
            height: 8,
            columns: cols.to_vec(),
        }
    }

    fn paint(
        width: usize,
        height: usize,
        baseline: i32,
        positions: &[(usize, &[u16])],
    ) -> ScanImage {
        let mut indices = vec![0; width * height];
        for (x, cols) in positions {
            for (dx, &c) in cols.iter().enumerate() {
                for y in 0..8 {
                    let yy = baseline + y;
                    if c >> y & 1 != 0 && yy >= 0 && yy < height as i32 {
                        indices[yy as usize * width + x + dx] = 1;
                    }
                }
            }
        }
        let palette = vec![[18, 45, 37, 255], [229, 246, 213, 255]];
        let rgba = indices.iter().map(|&i| palette[i as usize]).collect();
        ScanImage::new(
            width,
            height,
            rgba,
            Some(indices),
            palette,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn literal_seed_and_full_columns_recover_natural_cells_and_variants() {
        let a = [0, 0b011111, 0b010010, 0b111100, 0b010010, 0, 0, 0];
        let b = [0, 0b101110, 0b111010, 0b001011, 0b011001, 0b000101, 0, 0];
        let cat = GlyphCatalog::from_cells(
            vec![glyph('あ', &a), glyph('本', &b), glyph('お', &a)],
            vec![],
        );
        let image = paint(32, 14, 3, &[(2, &a), (10, &b)]);
        let hits = locate(&image, &cat).unwrap();
        let one = hits
            .iter()
            .find(|v| v.top == 3 && v.left == 3 && v.right == 7 && v.shape.columns == a[1..5])
            .unwrap();
        assert_eq!(one.baseline, 3);
        assert_eq!(one.line_size, 8);
        assert!(one.shape.variants.iter().any(|v| v.ch == 'あ'));
        assert!(one.shape.variants.iter().any(|v| v.ch == 'お'));
        assert!(hits
            .iter()
            .any(|v| v.top == 3 && v.left == 11 && v.right == 16 && v.shape.columns == b[1..6]));
        assert!(!one.planes.is_empty());
    }

    #[test]
    fn punctuation_and_horizontal_furniture_cannot_seed() {
        let dot = [0, 2, 7, 2, 0, 0, 0, 0];
        let rule = [0, 8, 8, 8, 8, 8, 8, 0];
        let cat = GlyphCatalog::from_cells(vec![glyph('。', &dot), glyph('一', &rule)], vec![]);
        let im = paint(50, 14, 3, &[(2, &dot), (12, &rule), (24, &rule)]);
        assert!(locate(&im, &cat).unwrap().is_empty());
    }

    #[test]
    fn blank_top_margin_retains_signed_logical_slot_without_off_frame_ink() {
        let a = [0, 0b01111100, 0b01001000, 0b11110000, 0b01001000, 0, 0, 0];
        let cat = GlyphCatalog::from_cells(vec![glyph('あ', &a)], vec![]);
        let im = paint(20, 10, -2, &[(2, &a)]);
        let hits = locate(&im, &cat).unwrap();
        assert!(hits.iter().any(|v| v.top == -2
            && v.baseline == -2
            && v.left == 3
            && v.right == 7
            && v.shape.columns == a[1..5]));
    }

    #[test]
    fn automaton_emits_suffix_without_crossing_physical_rows() {
        let mut a = Automaton::new();
        a.add(&[11, 22, 33], 0);
        a.add(&[22, 33], 1);
        a.seal();
        let mut out = Vec::new();
        a.scan(&[11, 22, 33, 99], |x, n| out.push((x, n)));
        assert_eq!(out, vec![(2, 0), (2, 1)]);
        out.clear();
        a.scan(&[11, 22], |x, n| out.push((x, n)));
        a.scan(&[33], |x, n| out.push((x, n)));
        assert!(out.is_empty());
    }
    #[test]
    fn band_seam_preserves_each_complete_cell_and_deduplicates() {
        // Width makes the legacy band step 64. The two glyphs are on
        // opposite sides of the boundary and are tested as separate slots.
        let bits = [0, 31, 18, 60, 18, 0, 0, 0];
        let cat = GlyphCatalog::from_cells(vec![glyph('あ', &bits)], vec![]);
        let mut a = paint(8256, 80, 63, &[(10, &bits)]);
        let b = paint(8256, 80, 64, &[(50, &bits)]);
        for (to, from) in a
            .indices
            .as_mut()
            .unwrap()
            .iter_mut()
            .zip(b.indices.unwrap())
        {
            *to = (*to).max(from);
        }
        a.rgba = a
            .indices
            .as_ref()
            .unwrap()
            .iter()
            .map(|&i| a.palette[i as usize])
            .collect();
        let found = locate(&a, &cat).unwrap();
        for (top, left) in [(63, 11), (64, 51)] {
            assert_eq!(
                found
                    .iter()
                    .filter(|h| h.top == top && h.left == left && h.shape.columns == bits[1..5])
                    .count(),
                1
            );
        }
    }

    #[test]
    fn varying_pen_colors_and_actual_offset_cast_still_find_source_cell() {
        let bits = [0, 31, 18, 60, 18, 0, 0, 0];
        let cat = GlyphCatalog::from_cells(vec![glyph('あ', &bits)], vec![]);
        let (w, h) = (30, 16);
        let mut idx = vec![0u8; w * h];
        for (x, &c) in bits.iter().enumerate() {
            for y in 0..8 {
                if c >> y & 1 != 0 {
                    idx[(3 + y + 1) * w + 4 + x + 1] = 3;
                }
            }
        }
        for (x, &c) in bits.iter().enumerate() {
            for y in 0..8 {
                if c >> y & 1 != 0 {
                    idx[(3 + y) * w + 4 + x] = 1 + (y % 2) as u8;
                }
            }
        }
        let palette = vec![
            [23, 43, 75, 255],
            [160, 100, 100, 255],
            [110, 160, 160, 255],
            [33, 33, 33, 255],
        ];
        let rgba = idx.iter().map(|&i| palette[i as usize]).collect();
        let im = ScanImage::new(
            w,
            h,
            rgba,
            Some(idx),
            palette,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap();
        let found = locate(&im, &cat).unwrap();
        assert!(found
            .iter()
            .any(|h| h.top == 3 && h.left == 5 && h.shape.columns == bits[1..5]));
    }

    /// Independent, same-index input oracle produced by f788.locate on legal
    /// synthetic fixtures (never system fonts nor original game archives).
    #[test]
    #[ignore = "requires externally generated fixed old locator oracle JSON"]
    fn frozen_legacy_locator_oracle() {
        type Record = (i32, u8, i32, usize, usize, u8, Vec<u16>);
        #[derive(serde::Deserialize)]
        struct Fixture {
            path: String,
            width: usize,
            height: usize,
            palette: Vec<[u8; 4]>,
            pixels: String,
            hits: Vec<Record>,
        }
        let file =
            std::env::var_os("WINDY_PICTURE_LOCATOR_ORACLE").expect("set private oracle JSON path");
        let fixtures: Vec<Fixture> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let modules = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let catalog = GlyphCatalog::build(&modules).unwrap();
        assert!(!fixtures.is_empty());
        // The oracle is specifically the historical Misaki-only run. Windows
        // system faces add independent candidates; compare on the same faces.
        let old_catalog = GlyphCatalog::from_cells(
            catalog.cells.into_iter().filter(|c| c.face == 0).collect(),
            vec![],
        );
        let mut errors = Vec::new();
        for f in fixtures {
            assert_eq!(f.pixels.len(), f.width * f.height * 2);
            let indices: Vec<u8> = (0..f.pixels.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&f.pixels[i..i + 2], 16).unwrap())
                .collect();
            let rgba = indices.iter().map(|&i| f.palette[i as usize]).collect();
            let im = ScanImage::new(
                f.width,
                f.height,
                rgba,
                Some(indices),
                f.palette,
                true,
                FrameTransform {
                    origin_x: 0,
                    origin_y: 0,
                    scale: 1,
                },
            )
            .unwrap();
            let old: BTreeSet<Record> = f.hits.into_iter().collect();
            let new: BTreeSet<Record> = locate(&im, &old_catalog)
                .unwrap()
                .into_iter()
                .map(|h| {
                    (
                        h.baseline,
                        h.line_size,
                        h.top,
                        h.left,
                        h.right,
                        h.shape.height,
                        h.shape.columns.clone(),
                    )
                })
                .collect();
            let missing = old.difference(&new).count();
            let added = new.difference(&old).count();
            println!(
                "locator parity {} old={} new={} old-only={} new-only={}",
                f.path,
                old.len(),
                new.len(),
                missing,
                added
            );
            if missing != 0 || added != 0 {
                errors.push(format!(
                    "{}: old-only {},new-only {}",
                    f.path, missing, added
                ));
                println!(
                    "first differing physical candidate OLD {:?} NEW {:?}",
                    old.difference(&new).next(),
                    new.difference(&old).next()
                );
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("; "));
    }
    #[test]
    fn local_truecolor_exact_rgba_recovers_source_glyph_without_palette_quantization() {
        let bits = [0, 31, 18, 60, 18, 0, 0, 0];
        let cat = GlyphCatalog::from_cells(vec![glyph('あ', &bits)], vec![]);
        let (w, h) = (94usize, 38usize);
        // Globally high-cardinality RGBA (all unique), but an independently
        // flat, small opaque window with an exact source bitmap and a cast.
        let mut raw: Vec<Rgba> = (0..w * h)
            .map(|i| {
                [
                    (i & 255) as u8,
                    ((i >> 8) & 255) as u8,
                    101,
                    if i % 4 == 0 { 123 } else { 255 },
                ]
            })
            .collect();
        for y in 7..29 {
            for x in 13..80 {
                raw[y * w + x] = [220, 212, 214, 255];
            }
        }
        for (x, &c) in bits.iter().enumerate() {
            for y in 0..8 {
                if c >> y & 1 != 0 {
                    raw[(15 + y + 1) * w + 37 + x + 1] = [80, 80, 89, 255];
                }
            }
        }
        for (x, &c) in bits.iter().enumerate() {
            for y in 0..8 {
                if c >> y & 1 != 0 {
                    raw[(15 + y) * w + 37 + x] = [17, 14, 22, 255];
                }
            }
        }
        assert!(raw.iter().collect::<BTreeSet<_>>().len() > 256);
        let before = raw.clone();
        let im = ScanImage::new(
            w,
            h,
            raw,
            None,
            vec![],
            false,
            FrameTransform {
                origin_x: 17,
                origin_y: 22,
                scale: 2,
            },
        )
        .unwrap();
        let found = locate(&im, &cat).unwrap();
        let hit = found
            .iter()
            .find(|g| g.top == 15 && g.left == 38 && g.shape.columns == bits[1..5])
            .expect("known exact source glyph");
        assert_eq!(
            im.transform.original_rect(hit.rect()).unwrap().left,
            17 + 38 * 2
        );
        assert!(hit.planes.iter().all(|k| !matches!(k, PlaneKind::Index(_))));
        assert!(im.indices.is_none());
        assert_eq!(im.rgba, before);
    }

    #[test]
    fn arbitrary_unique_rgba_and_hidden_ink_do_not_seed_a_local_glyph() {
        let bits = [0, 31, 18, 60, 18, 0, 0, 0];
        let cat = GlyphCatalog::from_cells(vec![glyph('あ', &bits)], vec![]);
        let (w, h) = (64usize, 32usize);
        let mut unique: Vec<Rgba> = (0..w * h)
            .map(|i| [(i & 255) as u8, ((i >> 8) & 255) as u8, 101, 255])
            .collect();
        let transform = FrameTransform {
            origin_x: 0,
            origin_y: 0,
            scale: 1,
        };
        // A hidden, visually absent exact source-like shape may have RGB
        // values in the file. It cannot supply opaque ink evidence.
        for (x, &c) in bits.iter().enumerate() {
            for y in 0..8 {
                if c >> y & 1 != 0 {
                    unique[(12 + y) * w + 25 + x] = [0, 0, 0, 0];
                }
            }
        }
        let hidden = ScanImage::new(w, h, unique, None, vec![], false, transform).unwrap();
        let hs = locate(&hidden, &cat).unwrap();
        assert!(!hs
            .iter()
            .any(|g| g.top == 12 && g.left == 26 && g.shape.columns == bits[1..5]));
        let pure: Vec<Rgba> = (0..w * h)
            .map(|i| [(i & 255) as u8, ((i >> 8) & 255) as u8, 101, 255])
            .collect();
        let im = ScanImage::new(w, h, pure, None, vec![], false, transform).unwrap();
        assert!(locate(&im, &cat).unwrap().is_empty());
    }

    #[test]
    #[ignore = "requires an independent high-colour fixture; no original game data"]
    fn independent_truecolor_locator_fixture() {
        let path = std::env::var_os("WINDY_PICTURE_TRUECOLOR_FIXTURE").expect("fixture PNG");
        let expected =
            std::env::var("WINDY_PICTURE_TRUECOLOR_TEXT").expect("independent exact control text");
        let x = std::env::var("WINDY_PICTURE_TRUECOLOR_CELL_X")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let y = std::env::var("WINDY_PICTURE_TRUECOLOR_CELL_Y")
            .unwrap()
            .parse::<i32>()
            .unwrap();
        let im = image::open(path).unwrap().into_rgba8();
        let (w, h) = (im.width() as usize, im.height() as usize);
        let raw = im.pixels().map(|p| p.0).collect::<Vec<_>>();
        assert!(raw.iter().collect::<BTreeSet<_>>().len() > 256);
        let image = ScanImage::new(
            w,
            h,
            raw,
            None,
            vec![],
            false,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap();
        let modules = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let catalog = GlyphCatalog::build(&modules).unwrap();
        let found = locate(&image, &catalog).unwrap();
        for (n, c) in expected.chars().enumerate() {
            let origin = x + n * 8;
            assert!(
                found.iter().any(|h| h.top == y
                    && h.line_size == 8
                    && h.shape.variants.iter().any(|v| v.ch == c
                        && v.face == 0
                        && h.left as i32 - i32::from(v.bearing) == origin as i32)),
                "no complete matching physical glyph at x {origin}, codepoint U+{:04X}",
                c as u32
            );
        }
        println!("exact local RGBA independent fixture found {} raw candidates and all {} controlled physical cells",found.len(),expected.chars().count());
    }
}
