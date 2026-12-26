//! Find complete ruled text bands on high-colour RGB(A) pictures. Only
//! unique cells with measured backing and effects can enter the native
//! verification path. Palette fragments remain read-only.
use super::{
    bitmap, decode,
    font::{is_japanese, LegacyGlyphCell},
    region::{pack_mask, pack_pixels},
    style::{self, StyleSample},
    types::{DecodedBitmap, Matrix, Mode, Rgba, SystemTables},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const GUARD: usize = 3;
const MAX_WIDTH: usize = 1024;
const MAX_BANDS: usize = 128;
const MAX_PIXELS: usize = 4_194_304;

pub(super) fn over_palette(im: &DecodedBitmap) -> bool {
    if !matches!(im.mode, Mode::Rgb | Mode::Rgba) || im.rgba.len() > MAX_PIXELS {
        return false;
    }
    let mut colors = HashSet::with_capacity(257);
    im.rgba.data.iter().any(|&c| {
        colors.insert(c);
        colors.len() > 256
    })
}

// Unlike a tolerant locator, the supplement may never fold Unicode aliases,
// fill an unknown character, or change its measured advance. Index the very
// same unmodified source cells used to construct f788's original font index.
type Cells = BTreeMap<usize, HashMap<Vec<u16>, Option<char>>>;
#[derive(Default)]
pub(super) struct RawFonts(BTreeMap<(usize, u8), Cells>);
impl RawFonts {
    fn measured_faces(&self) -> BTreeSet<u8> {
        self.0.keys().map(|v| v.1).collect()
    }
    pub(super) fn new(cells: &[LegacyGlyphCell]) -> Self {
        let mut out = Self::default();
        for LegacyGlyphCell { face, ch, cell } in cells {
            let (w, h) = (cell.width, cell.height);
            if !(1..=16).contains(&w) || ![8, 10, 12].contains(&h) {
                continue;
            }
            let mut cols = vec![0u16; w];
            for (y, x) in cell.coords() {
                if cell[(y, x)] != 0 {
                    cols[x] |= 1 << y;
                }
            }
            if cols.iter().all(|c| *c == 0) {
                continue;
            } // never insert an inferred blank
            out.0
                .entry((h, *face))
                .or_default()
                .entry(w)
                .or_default()
                .entry(cols)
                .and_modify(|v| {
                    if *v != Some(*ch) {
                        *v = None;
                    }
                })
                .or_insert(Some(*ch));
        }
        out
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Read {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) cells: Vec<(char, usize)>,
}
#[derive(Clone, PartialEq, Eq)]
enum Path {
    Unique(Vec<(char, usize)>),
    Ambiguous,
}
fn merge<T: PartialEq>(slot: &mut Option<T>, val: T, conflict: impl FnOnce() -> T) {
    if let Some(old) = slot {
        if *old != val {
            *old = conflict()
        }
    } else {
        *slot = Some(val)
    }
}
pub(super) enum Decoded {
    Unique(Read, BTreeSet<u8>),
    Ambiguous,
}
pub(super) fn complete(cols: &[u16], h: usize, fonts: &RawFonts) -> Option<Decoded> {
    let first = cols.iter().position(|c| *c != 0)?;
    let last = cols.iter().rposition(|c| *c != 0)?;
    let mut agreed = None;
    let mut faces = BTreeSet::new();
    for (&(height, face), dict) in &fonts.0 {
        if h != height {
            continue;
        }
        let max = *dict.last_key_value()?.0;
        for start in first.saturating_sub(max - 1)..=first {
            let mut dp = vec![None; cols.len() + 1];
            dp[start] = Some(Path::Unique(vec![]));
            for pos in start..=last {
                let Some(path) = dp[pos].take() else { continue };
                for (&width, values) in dict {
                    let end = pos + width;
                    let Some(key) = cols.get(pos..end) else {
                        continue;
                    };
                    let Some(ch) = values.get(key) else { continue };
                    let next = match (&path, ch) {
                        (Path::Unique(v), Some(c)) => {
                            let mut n = v.clone();
                            n.push((*c, width));
                            Path::Unique(n)
                        }
                        _ => Path::Ambiguous,
                    };
                    merge(&mut dp[end], next, || Path::Ambiguous);
                }
            }
            for (end, path) in dp.into_iter().enumerate().skip(last + 1) {
                let Some(path) = path else { continue };
                // Count an ambiguous *complete* interpretation even when
                // another face has an unambiguous one. A dead prefix is not a veto.
                let Path::Unique(cells) = path else {
                    return Some(Decoded::Ambiguous);
                };
                let result = Read { start, end, cells };
                if agreed.as_ref().is_some_and(|a| *a != result) {
                    return Some(Decoded::Ambiguous);
                }
                agreed = Some(result);
                faces.insert(face);
            }
        }
    }
    Some(Decoded::Unique(agreed?, faces))
}
fn japanese_row(r: &Read) -> bool {
    r.cells.len() >= 2 && r.cells.iter().any(|(c, _)| is_japanese(*c))
}
#[allow(dead_code)]
pub(super) fn decode(cols: &[u16], h: usize, fonts: &RawFonts) -> Option<(Read, BTreeSet<u8>)> {
    match complete(cols, h, fonts)? {
        Decoded::Unique(r, f) if japanese_row(&r) => Some((r, f)),
        _ => None,
    }
}

struct Layers {
    ink: Vec<u16>,
    shadow: Vec<u16>,
}
/// Left/right exposed original paper must agree on every scanline. On each
/// row all nonpaper must be exactly primary or one single *observed* cast
/// colour; (1,1) must explain every shadow pixel and never run out of frame.
/// Look for a unique explanation, not the closest-fitting one.
fn layers(a: &Matrix<Rgba>, l: usize, r: usize, y: usize, h: usize) -> Option<Layers> {
    let w = r - l;
    let mut possible = None::<Vec<Rgba>>;
    for ry in y..y + h {
        let row = &a.row(ry)[l..r];
        let bg = row[0];
        let mut pens = Vec::with_capacity(2);
        if !row[..GUARD]
            .iter()
            .chain(&row[w - GUARD..])
            .all(|&p| p == bg)
            || bg[3] != 255
        {
            return None;
        }
        for &p in row {
            if p[3] != 255 {
                return None;
            }
            if p != bg && !pens.contains(&p) {
                if pens.len() == 2 {
                    return None;
                }
                pens.push(p);
            }
        }
        if pens.len() == 2 {
            if let Some(s) = &mut possible {
                s.retain(|v| pens.contains(v));
                if s.is_empty() {
                    return None;
                }
            } else {
                possible = Some(pens);
            }
        }
    }
    let mut answer = None;
    for shade in possible? {
        let mut ink = vec![0u16; w];
        let mut shadow = vec![0u16; w];
        let mut valid = true;
        for i in 0..h {
            let row = &a.row(y + i)[l..r];
            let bg = row[0];
            if bg == shade {
                valid = false;
                break;
            }
            for (x, &p) in row.iter().enumerate() {
                if p != bg {
                    if p == shade {
                        shadow[x] |= 1 << i;
                    } else {
                        ink[x] |= 1 << i;
                    }
                }
            }
        }
        if !valid || ink.iter().any(|p| p & (1 << (h - 1)) != 0) || !shadow.iter().any(|p| *p != 0)
        {
            continue;
        }
        if !(0..w).all(|x| {
            let cast = if x == 0 { 0 } else { ink[x - 1] << 1 };
            (cast & !ink[x]) == shadow[x]
        }) {
            continue;
        }
        if answer.is_some() {
            return None;
        }
        answer = Some(Layers { ink, shadow });
    }
    answer
}
fn mask_sha(cols: &[u16], h: usize) -> String {
    let mut sha = Sha256::new();
    for y in 0..h {
        for c in cols {
            sha.update([((c >> y) & 1) as u8]);
        }
    }
    format!("{:x}", sha.finalize())
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Reading {
    b: [usize; 4],
    cells: Vec<(char, usize)>,
    faces: BTreeSet<u8>,
    ink: Vec<u16>,
    shadow: Vec<u16>,
}
impl Reading {
    fn hint(&self) -> Value {
        let height = self.b[3] - self.b[1];
        json!({
            "box":self.b,"text":self.cells.iter().map(|c|c.0).collect::<String>(),"size":height,"scale":1,
            "origin":"supplemental-truecolor","scope":"whole-closed-band","complete_field":true,
            "reason":"full-frame-not-indexable","write_authorized":false,"blocking":true,
            "advances":self.cells.iter().map(|c|c.1).collect::<Vec<_>>(),"source_faces":self.faces,
            "primary_sha256":mask_sha(&self.ink,height),"cast_sha256":mask_sha(&self.shadow,height)
        })
    }
}
fn intersects(a: [usize; 4], b: [usize; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}
/// Entries never use historical case coordinates, System colour presets,
/// game/resource names, OCR or words. Both real external row edges must be
/// uninterrupted (or a real image boundary), and all ink between two such
/// edges is a single obligation: a recognisable prefix cannot pass by itself.
pub(super) fn scan(im: &DecodedBitmap, fonts: &RawFonts) -> Vec<Value> {
    scan_with_evidence(im, fonts, |_, _, _, _| {})
}
fn scan_with_evidence(
    im: &DecodedBitmap,
    fonts: &RawFonts,
    observe: impl FnMut([usize; 4], &[u16], usize, &'static str),
) -> Vec<Value> {
    read_bands(im, fonts, observe)
        .iter()
        .map(Reading::hint)
        .collect()
}
fn read_bands(
    im: &DecodedBitmap,
    fonts: &RawFonts,
    mut observe: impl FnMut([usize; 4], &[u16], usize, &'static str),
) -> Vec<Reading> {
    if !over_palette(im) {
        return vec![];
    }
    let a = &im.rgba;
    let (w, height) = (a.width, a.height);
    let mut reads = BTreeSet::new();
    let mut competing = BTreeSet::new();
    let mut work = 0usize;
    for h in [8usize, 10, 12] {
        if !fonts.0.keys().any(|(v, _)| *v == h) || height < h + 2 || w < 2 * GUARD + 8 {
            continue;
        }
        for y in 1..height - h {
            let upper = a.row(y - 1);
            let lower = a.row(y + h);
            let mut l = 0;
            while l < w {
                let mut r = l + 1;
                while r < w && upper[l] == upper[r] && lower[l] == lower[r] {
                    r += 1;
                }
                let width = r - l;
                if (2 * GUARD + 8..=MAX_WIDTH).contains(&width)
                    && upper[l][3] == 255
                    && lower[l][3] == 255
                {
                    let closed = [l.checked_sub(1), (r < w).then_some(r)]
                        .into_iter()
                        .flatten()
                        .all(|x| {
                            (y - 1..=y + h).all(|ry| {
                                let p = a[(ry, x)];
                                p[3] == 255 && p != a[(ry, l)]
                            })
                        });
                    if closed {
                        work += width * h;
                        // All-or-nothing on budget: never publish only the
                        // beginning of an incompletely explored surface.
                        if work > a.len().saturating_mul(40) {
                            return vec![];
                        }
                        if let Some(v) = layers(a, l, r, y, h) {
                            let Some(left) = v.ink.iter().position(|c| *c != 0) else {
                                l = r;
                                continue;
                            };
                            let right = v.ink.iter().rposition(|c| *c != 0).unwrap() + 1;
                            let occupied = [l + left, y, l + right, y + h];
                            let result = complete(&v.ink, h, fonts);
                            observe(
                                occupied,
                                &v.ink[left..right],
                                h,
                                match &result {
                                    Some(Decoded::Ambiguous) => "complete-but-ambiguous",
                                    Some(Decoded::Unique(r, _)) if japanese_row(r) => {
                                        "unique-japanese-cells"
                                    }
                                    Some(_) => "unique-other-cells",
                                    None => "no-complete-cell-cover",
                                },
                            );
                            match result {
                                Some(Decoded::Ambiguous) => {
                                    competing.insert(occupied);
                                }
                                Some(Decoded::Unique(row, faces)) => {
                                    if japanese_row(&row)
                                        && row.start >= GUARD
                                        && row.end + GUARD <= width
                                        && v.shadow[..row.start]
                                            .iter()
                                            .chain(&v.shadow[row.end..])
                                            .all(|&c| c == 0)
                                    {
                                        let b = [l + row.start, y, l + row.end, y + h];
                                        reads.insert(Reading {
                                            b,
                                            cells: row.cells,
                                            faces,
                                            ink: v.ink[row.start..row.end].to_vec(),
                                            shadow: v.shadow[row.start..row.end].to_vec(),
                                        });
                                    } else {
                                        competing.insert(occupied);
                                    }
                                }
                                None => {} // A dead prefix does not veto another actual full reading.
                            }
                            if reads.len() + competing.len() > MAX_BANDS {
                                return vec![];
                            }
                        }
                    }
                }
                l = r;
            }
        }
    }
    let rows: Vec<_> = reads.into_iter().collect();
    rows.iter()
        .filter(|row| {
            !competing.iter().any(|b| intersects(row.b, *b))
                && !rows
                    .iter()
                    .any(|other| *row != other && intersects(row.b, other.b))
        })
        .cloned()
        .collect()
}

// Preserve the exact columns selected above. Only the glyph rectangle
// contributes to the local palette. Its exposed margins stay outside.
fn band_region(im: &DecodedBitmap, row: &Reading, tables: &SystemTables) -> Option<Value> {
    let [x, y, r, b] = row.b;
    let (width, height) = (r - x, b - y);
    let crop = decode::crop_image(im, [x, y, r, b]).ok()?;
    let raster = bitmap::indexed(&crop).ok()??;
    let mut ink = Matrix::filled(width, 16, false);
    let mut shadow = Matrix::filled(width, 16, false);
    let mut ink_codes = Vec::new();
    let mut paper = Vec::with_capacity(16);
    let mut shade = None;
    for dy in 0..height {
        let background = im.rgba[(y + dy, x - GUARD)];
        // Also require a physical witness inside each scanline.
        let px = crop.rgba.row(dy).iter().position(|&p| p == background)?;
        paper.push(raster.pixels[(dy, px)]);
        for dx in 0..width {
            let code = raster.pixels[(dy, dx)];
            if row.ink[dx] & (1 << dy) != 0 {
                ink[(dy, dx)] = true;
                ink_codes.push(code);
            } else if row.shadow[dx] & (1 << dy) != 0 {
                shadow[(dy, dx)] = true;
                if shade.replace(code).is_some_and(|old| old != code) {
                    return None;
                }
            }
        }
    }
    paper.resize(16, *paper.last()?);
    let advances = [row.cells.iter().map(|c| c.1).collect::<Vec<_>>()];
    let mut start = 0;
    let mut samples = Vec::new();
    for &step in &advances[0] {
        let (yy, xx) = style::glyph_pixels(&ink, 0, start, step);
        if yy.is_empty() {
            return None;
        }
        let colors = yy
            .iter()
            .zip(&xx)
            .map(|(&y, &x)| raster.palette[raster.pixels[(y, start + x)] as usize])
            .collect();
        samples.push(StyleSample {
            line: 0,
            start,
            yy,
            xx,
            colors,
        });
        start += step;
    }
    let (mut lines, atlas, custom) =
        style::styled_runs([row.cells.iter().map(|c| c.0)], &samples, &advances, tables);
    let mut field = json!({
        "kind":"fixed","truecolor_band":true,"x":x,"y":y,"width":width,"height":height,
        "limits":row.b,"placement":{"bounds":row.b,"align":"left"},
        "text":lines.pop()?,"advances":advances,
        "ink":pack_mask(&ink.data)?,"ink_palette":pack_pixels(&ink_codes)?,
        "shadow":shade?,"source_shadow":pack_mask(&shadow.data)?,
        "background":pack_pixels(&paper)?,"atlas":atlas,"styles":custom
    });
    // Kai uses the default glyph key for 12px, the same convention as region().
    if height != 12 {
        field["font_size"] = json!(height);
    }
    if atlas.is_none() && custom.len() == 1 {
        field["source_default_style"] = json!(custom.first()?.0);
    }
    Some(field)
}

pub(super) struct Collector {
    cells: Vec<LegacyGlyphCell>,
    fonts: Option<RawFonts>,
    found: BTreeMap<String, Vec<Value>>,
}
impl Collector {
    pub(super) fn new(cells: Vec<LegacyGlyphCell>) -> Self {
        Self {
            cells,
            fonts: None,
            found: BTreeMap::new(),
        }
    }
    pub(super) fn observe(
        &mut self,
        im: &DecodedBitmap,
        call: super::project_scan::NaturalCall<'_>,
        japanese: bool,
        tables: Option<&SystemTables>,
        review: &mut Vec<Value>,
    ) -> Option<(u8, Vec<Value>)> {
        if !japanese
            || call.kind != super::project_scan::CallKind::Whole
            || call.sheet
            || call.frame.is_some()
            || call.grid.is_some()
            || call.rect != [0, 0, im.rgba.width, im.rgba.height]
        {
            return None;
        }
        let indexed = im.mode == Mode::P
            && im.transparency == super::types::Transparency::None
            && im.palette.len() > 8
            && im.rgba.len() <= MAX_PIXELS;
        if !indexed && !over_palette(im) {
            return None;
        }
        let fonts = self
            .fonts
            .get_or_insert_with(|| RawFonts::new(&std::mem::take(&mut self.cells)));
        let faces = fonts.measured_faces();
        let mut fields = Vec::new();
        let mut rows = if indexed {
            super::residual_indexed::scan(im, fonts)
        } else if let Some(tables) = tables.filter(|_| faces == BTreeSet::from([0, 1, 2, 3, 4])) {
            // Only freshly measured, unambiguous bands can become fields.
            // A failed paper witness in one band does not veto its siblings.
            let mut hints = Vec::new();
            for band in read_bands(im, fonts, |_, _, _, _| {}) {
                if let Some(field) = band_region(im, &band, tables) {
                    fields.push(field);
                } else {
                    hints.push(band.hint());
                }
            }
            hints
        } else {
            scan(im, fonts)
        };
        for row in &mut rows {
            row["measured_source_faces"] = json!(faces);
        }
        if !fields.is_empty() {
            review.extend(rows);
            return Some((1, fields));
        }
        if !rows.is_empty() {
            self.found.insert(call.source.into(), rows);
        }
        None
    }
    pub(super) fn finish(self, fresh: &mut super::project_scan::FreshProject) {
        for (name, rows) in self.found {
            let Some(i) = fresh.inventory.get(&name) else {
                continue;
            };
            if i["source"].is_string()
                && i["issue"].is_null()
                && i["grid"].is_null()
                && i["candidates"].is_null()
                && !fresh.regions.contains_key(&name)
                && !fresh.protected_roles.contains_key(&name)
            {
                fresh.supplemental_reads.insert(name, rows);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy_picture::types::Transparency;
    fn cell(ch: char, cols: &[u16]) -> LegacyGlyphCell {
        let mut c = Matrix::filled(cols.len(), 8, 0u8);
        for y in 0..8 {
            for x in 0..cols.len() {
                c[(y, x)] = ((cols[x] >> y) & 1) as u8;
            }
        }
        LegacyGlyphCell {
            face: 0,
            ch,
            cell: c,
        }
    }
    fn sample(
        high: bool,
        x: usize,
        alt: bool,
    ) -> (DecodedBitmap, Vec<LegacyGlyphCell>, [usize; 4]) {
        let chars = vec![
            cell(
                'あ',
                &[
                    0, 0b00111010, 0b00100100, 0b01111110, 0b00101000, 0b00011100, 0, 0,
                ],
            ),
            cell(
                'い',
                &[
                    0, 0b00011100, 0b01000000, 0b00110010, 0b00001000, 0b01010000, 0, 0,
                ],
            ),
        ];
        let mut a = Matrix::filled(80, 38, [30, 80, 90, 255]);
        if high {
            for i in 0..257 {
                a.data[i] = [(i % 256) as u8, (i / 256) as u8, 21, 255];
            }
        }
        let y = 17;
        for j in y - 2..=y + 9 {
            for i in 0..80 {
                a[(j, i)] = if i == 6 || i == 72 {
                    [0, 0, 0, 255]
                } else if (7..72).contains(&i) {
                    [72, (j * 3) as u8, 49, 255]
                } else {
                    [129, 130, 131, 255]
                };
            }
        }
        let words = [0, 1, 0];
        for k in 0..3 {
            for dy in 0..8 {
                for dx in 0..8 {
                    if chars[words[k]].cell[(dy, dx)] > 0 {
                        a[(y + dy + 1, x + 8 * k + dx + 1)] = [13, 3, 34, 255];
                    }
                }
            }
        }
        for k in 0..3 {
            for dy in 0..8 {
                for dx in 0..8 {
                    if chars[words[k]].cell[(dy, dx)] > 0 {
                        a[(y + dy, x + 8 * k + dx)] = if alt {
                            [5, (dy * 7 + 20) as u8, 12, 255]
                        } else {
                            [(160 + dy * 5) as u8, 125, 200, 255]
                        };
                    }
                }
            }
        }
        (
            DecodedBitmap {
                mode: Mode::Rgb,
                rgba: a,
                indices: None,
                palette: vec![],
                transparency: Transparency::None,
            },
            chars,
            [x, y, x + 24, y + 8],
        )
    }
    #[test]
    fn natural_panel_and_palette_boundary_metamorphic() {
        for x in [12, 19, 31] {
            for alternate in [false, true] {
                let (im, c, b) = sample(true, x, alternate);
                let fonts = RawFonts::new(&c);
                assert!(super::super::bitmap::indexed(&im).unwrap().is_none());
                let result = scan(&im, &fonts);
                assert_eq!(result.len(), 1);
                assert_eq!(result[0]["box"], json!(b));
                assert_eq!(result[0]["text"], "あいあ");
                assert_eq!(result[0]["write_authorized"], false);
                let (lo, _, _) = sample(false, x, alternate);
                assert!(super::super::bitmap::indexed(&lo).unwrap().is_some());
                assert!(scan(&lo, &fonts).is_empty());
            }
        }
    }
    #[test]
    fn complete_ambiguous_read_in_another_font_height_vetoes_unique_read() {
        let (mut im, mut c, [x, y, _, _]) = sample(true, 19, false);
        // Extend the original rails/gradient to expose a 12-pixel grid
        // around the exact same absolute ink previously unique at 8 pixels.
        for j in y - 4..=y + 12 {
            for col in 0..80 {
                if !(y - 2..=y + 9).contains(&j) {
                    im.rgba[(j, col)] = if col == 6 || col == 72 {
                        [0, 0, 0, 255]
                    } else if (7..72).contains(&col) {
                        [72, (j * 3) as u8, 49, 255]
                    } else {
                        [129, 130, 131, 255]
                    };
                }
            }
        }
        let mut other = vec![];
        for g in &c {
            let mut cell = Matrix::filled(8, 12, 0u8);
            for (dy, dx) in g.cell.coords() {
                cell[(dy + 2, dx)] = g.cell[(dy, dx)];
            }
            other.push(LegacyGlyphCell {
                face: 2,
                ch: g.ch,
                cell,
            });
        }
        let mut alias = other[0].clone();
        alias.ch = 'う';
        other.push(alias);
        assert_eq!(
            scan(&im, &RawFonts::new(&c))[0]["box"],
            json!([x, y, x + 24, y + 8])
        );
        c.extend(other);
        assert!(scan(&im, &RawFonts::new(&c)).is_empty());
    }
    #[test]
    fn exact_source_negatives_no_partial_or_guessed_unicode() {
        let (im, c, [x, y, _, _]) = sample(true, 19, false);
        let f = RawFonts::new(&c);
        for delta in [0usize, 1, 2, 3, 4] {
            let mut a = im.clone();
            match delta {
                0 => a.rgba[(y + 3, x + 3)] = [1, 2, 3, 255], // unexpected fourth colour
                1 => a.rgba[(y + 2, x + 2)][3] = 64,          // unknown alpha
                2 => a.rgba[(y + 3, x + 32)] = [130, 2, 47, 255], // unaccounted adjacent ink on original surface
                3 => {
                    a.rgba[(y - 1, x + 15)] = [0, 1, 2, 255];
                    a.rgba[(y + 8, x + 15)] = [0, 1, 2, 255];
                } // artificial crop mid-line is not a frame
                _ => {
                    a.rgba[(y + 4, 7)] = [1, 1, 1, 255];
                } // side proof void
            };
            assert!(scan(&a, &f).is_empty(), "negative {delta}");
        }
        let mut aliases = c.clone();
        let mut alias = c[1].clone();
        alias.ch = 'う';
        aliases.push(alias);
        assert!(scan(&im, &RawFonts::new(&aliases)).is_empty());
        let (low, _, _) = sample(false, 19, false);
        let mut p = low;
        p.mode = Mode::P;
        assert!(scan(&p, &f).is_empty());
    }
}

/// Explicit standalone source-pixel probe. No game process, translator, export,
/// upload, layout or writer. A supplied *fixture* is not the five full fonts;
/// receipts distinguish fixture existence/projection from actual API coverage.
#[cfg(test)]
#[test]
#[ignore = "explicit private source image and installed font or synthetic fixture only"]
fn explicit_readonly_probe() -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use std::{env, fs, path::PathBuf};
    let data = fs::read(env::var_os("WINDY_PROBE_IMAGE").context("missing original picture")?)?;
    let expected = env::var("WINDY_PROBE_SHA256")?;
    ensure!(
        format!("{:x}", Sha256::digest(&data)) == expected,
        "original image differs"
    );
    let image = super::decode::load_image(&data)?;
    let (cells, provider) = if let Some(path) = env::var_os("WINDY_PROBE_FIXTURE_CELLS") {
        let table: Vec<(u8, char, Matrix<u8>)> = serde_json::from_slice(&fs::read(path)?)?;
        (
            table
                .into_iter()
                .map(|(face, ch, cell)| LegacyGlyphCell { face, ch, cell })
                .collect(),
            "limited-fixture-not-full-fonts",
        )
    } else {
        let root =
            PathBuf::from(env::var_os("WINDY_PROBE_MODULES").context("missing font modules")?);
        let cells = super::font::glyph_cells(&root, None)?;
        ensure!(
            cells.iter().map(|c| c.face).collect::<BTreeSet<_>>()
                == BTreeSet::from([0, 1, 2, 3, 4]),
            "requires all five complete measured profiles"
        );
        (cells, "all-five-measured")
    };
    let n = cells.len();
    let fonts = RawFonts::new(&cells);
    let mut geometry = Vec::new();
    let mut truncated = false;
    let rows = if image.mode == Mode::P {
        super::residual_indexed::scan(&image, &fonts)
    } else {
        scan_with_evidence(&image, &fonts, |b, ink, h, status| {
            if geometry.len() < 512 {
                geometry.push(json!({"ink_extent":b,"height":h,"tight_primary_sha256":mask_sha(ink,h),"stage":status}));
            } else {
                truncated = true;
            }
        })
    };
    println!(
        "SUPPLEMENTAL {}",
        json!({"source_sha256":expected,"font_provider":provider,"cell_count":n,"read_only":true,"geometry_truncated":truncated,"geometry":geometry,"rows":rows})
    );
    Ok(())
}
