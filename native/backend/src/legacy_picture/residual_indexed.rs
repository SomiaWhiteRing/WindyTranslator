//! Read-only supplemental reading for a compact, isolated indexed colour
//! missed by the frozen locator. It is NOT a paper, paint or write proof.
//! Never quantize, combine palette entries, guess neighbouring glyphs, or
//! choose one interpretation when several original font cells fit.
use super::{
    font::is_japanese,
    residual_truecolor::{complete, Decoded, RawFonts},
    types::{DecodedBitmap, Mode, Transparency},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_PIXELS: usize = 4_194_304;
const MAX_BAND_WIDTH: usize = 1024;
const MAX_GLYPH_WIDTH: usize = 16;
const HEIGHTS: [usize; 3] = [8, 10, 12];

#[derive(Clone, Copy)]
struct Extent {
    x: usize,
    y: usize,
    r: usize,
    b: usize,
    count: usize,
}
impl Extent {
    fn add(&mut self, x: usize, y: usize) {
        self.x = self.x.min(x);
        self.r = self.r.max(x + 1);
        self.y = self.y.min(y);
        self.b = self.b.max(y + 1);
        self.count += 1;
    }
}
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Read {
    box_: [usize; 4],
    cells: Vec<(char, usize)>,
    faces: BTreeSet<u8>,
    primary: String,
    index: usize,
}
fn intersects(a: [usize; 4], b: [usize; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

pub(super) fn scan(im: &DecodedBitmap, fonts: &RawFonts) -> Vec<Value> {
    // Do not introduce a different alpha model, resample, or silently treat
    // palette aliases as different visible pigment. The collector calls this
    // only for empty, non-sheet, whole-image legacy reads.
    if im.mode != Mode::P || im.transparency != Transparency::None {
        return vec![];
    }
    let Some(px) = &im.indices else {
        return vec![];
    };
    let (w, h) = (px.width, px.height);
    if px.len() > MAX_PIXELS
        || w < 8
        || h < 8
        || px.len() != w.saturating_mul(h)
        || w != im.rgba.width
        || h != im.rgba.height
        || im.palette.len() > 256
    {
        return vec![];
    }
    let mut bounds = [None::<Extent>; 256];
    for ((y, x), &v) in px.coords().zip(&px.data) {
        let i = usize::from(v);
        if i >= im.palette.len() {
            return vec![];
        }
        match &mut bounds[i] {
            Some(b) => b.add(x, y),
            slot => {
                *slot = Some(Extent {
                    x,
                    y,
                    r: x + 1,
                    b: y + 1,
                    count: 1,
                })
            }
        }
    }
    // This is specifically the crowded-palette single-colour omission.
    // The normal locator already searches its leading eight such planes.
    if bounds.iter().flatten().count() <= 8 {
        return vec![];
    }
    if w % 2 == 0
        && h % 2 == 0
        && (0..h).step_by(2).all(|y| {
            (0..w).step_by(2).all(|x| {
                px[(y, x)] == px[(y, x + 1)]
                    && px[(y, x)] == px[(y + 1, x)]
                    && px[(y, x)] == px[(y + 1, x + 1)]
            })
        })
    {
        return vec![];
    }
    let mut used_rgb = BTreeMap::new();
    for (i, b) in bounds.iter().enumerate() {
        if b.is_some() {
            *used_rgb.entry(im.palette[i]).or_insert(0usize) += 1;
        }
    }
    let mut layers = Vec::new();
    let mut competing = Vec::new();
    let mut work = 0usize;
    for (index, extent) in bounds.into_iter().enumerate() {
        let Some(e) = extent else {
            continue;
        };
        if used_rgb[&im.palette[index]] != 1
            // Optional reading requires at least a two-anchor-sized physical
            // signal. Ignore extremely tiny palette dust and narrow strokes.
            || e.count < 18
            || !(4..=12).contains(&(e.b-e.y))
            || !(8..=MAX_BAND_WIDTH).contains(&(e.r-e.x))
        {
            continue;
        }
        let left = e.x.saturating_sub(MAX_GLYPH_WIDTH - 1);
        let right = (e.r + MAX_GLYPH_WIDTH - 1).min(w);
        let mut interpretations = BTreeSet::new();
        let mut ambiguous = false;
        for size in HEIGHTS {
            if size < e.b - e.y || size > h {
                continue;
            }
            for top in e.b.saturating_sub(size)..=e.y.min(h - size) {
                work = work.saturating_add((right - left) * size);
                // All-or-nothing when exploration exceeds the fixed budget.
                if work
                    > px.len()
                        .saturating_mul(40)
                        .min(MAX_PIXELS.saturating_mul(4))
                {
                    return vec![];
                }
                let mut cols = vec![0u16; right - left];
                for y in top..top + size {
                    for x in left..right {
                        if px[(y, x)] == index as u8 {
                            cols[x - left] |= 1 << (y - top);
                        }
                    }
                }
                let (decoded, faces) = match complete(&cols, size, fonts) {
                    Some(Decoded::Unique(r, f)) => (r, f),
                    Some(Decoded::Ambiguous) => {
                        ambiguous = true;
                        continue;
                    }
                    None => continue,
                };
                // Exact primary layer means no source-colour bit outside
                // the chosen raw glyph advances, even at another position.
                if cols[decoded.start..decoded.end]
                    .iter()
                    .map(|c| c.count_ones() as usize)
                    .sum::<usize>()
                    != e.count
                {
                    continue;
                }
                let mut digest = Sha256::new();
                for y in 0..size {
                    for c in &cols[decoded.start..decoded.end] {
                        digest.update([((c >> y) & 1) as u8]);
                    }
                }
                interpretations.insert(Read {
                    box_: [left + decoded.start, top, left + decoded.end, top + size],
                    cells: decoded.cells,
                    faces,
                    primary: format!("{:x}", digest.finalize()),
                    index,
                });
            }
        }
        // The same colour must have only one complete interpretation in
        // real pixel coordinates amongst the supported raw font heights.
        if ambiguous || interpretations.len() > 1 {
            competing.push([e.x, e.y, e.r, e.b]);
        } else if let Some(read) = interpretations.pop_first() {
            // Language gate applies only after competing interpretations
            // have been considered, including non-Japanese readings.
            if read.cells.iter().filter(|(c, _)| is_japanese(*c)).count() >= 2 {
                layers.push(read);
            } else {
                // This is not a Japanese hint, but it *is* a complete,
                // measured alternative on another source plane. Preserve
                // its full physical field until cross-colour arbitration.
                competing.push(read.box_);
            }
        }
    }
    // Cross-colour overlapping readings can be different renderings of the
    // same graphic; do not pick one, combine them, or invent the paper.
    layers.iter().enumerate().filter(|(i,a)|
        !competing.iter().any(|b|intersects(a.box_,*b)) && !layers.iter().enumerate().any(|(j,b)|*i!=j && intersects(a.box_,b.box_)))
        .map(|(_,r)|json!({
            "box":r.box_,
            "text":r.cells.iter().map(|c|c.0).collect::<String>(),
            "size":r.box_[3]-r.box_[1],"scale":1,
            "origin":"supplemental-isolated-palette",
            "reason":"isolated-index-without-paper-proof","write_authorized":false,"blocking":false,
            "scope":"isolated-color-span","complete_field":false,
            "advances":r.cells.iter().map(|c|c.1).collect::<Vec<_>>(),
            "source_faces":r.faces,"primary_sha256":r.primary,"source_palette_index":r.index
        })).collect()
}

#[cfg(test)]
mod tests {
    use super::super::{
        font::LegacyGlyphCell,
        types::{Matrix, Rgb},
    };
    use super::*;
    #[test]
    fn complete_nontarget_layer_vetoes_only_overlapping_japanese_read() -> anyhow::Result<()> {
        use super::super::{decode, font::glyph_cells};
        let modules = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        // Both bundled Misaki editions; deterministic on every test platform.
        let cells: Vec<_> = glyph_cells(&modules, None)?.into_iter().filter(|c| c.face == 0).collect();
        let fonts = RawFonts::new(&cells);
        for (latin_x, overlap) in [(28, true), (80, false)] {
            let (w,h) = (160,80);
            let palette: Vec<_> = (0..256).flat_map(|i| [
                116+(i%8) as u8, 122+((i/8)%8) as u8, 120+((i/64)%4) as u8
            ]).collect();
            let mut px = Matrix::filled(w,h,0u8);
            for y in 0..h { for x in 0..w {
                px[(y,x)] = (11+(37*x+61*y+7*(x^y))%83) as u8;
            }}
            for (s,mut left,top,pen,count) in [("上下",20,14,240,30),("BOX",latin_x,16,241,32)] {
                let mut n = 0;
                for ch in s.chars() {
                    let cell = &cells.iter().find(|v|v.ch==ch).expect("bundled glyph").cell;
                    for (y,x) in cell.coords() {
                        if cell[(y,x)]!=0 {
                            assert!(px[(top+y,left+x)]<240, "two ink pixels overwritten");
                            px[(top+y,left+x)] = pen;
                            n += 1;
                        }
                    }
                    left += cell.width;
                }
                assert_eq!(n,count);
            }
            let mut png = vec![];
            {
                let mut enc = png::Encoder::new(&mut png,w as u32,h as u32);
                enc.set_color(png::ColorType::Indexed);
                enc.set_depth(png::BitDepth::Eight);
                enc.set_palette(palette);
                enc.write_header()?.write_image_data(&px.data)?;
            }
            let rows = scan(&decode::load_image(&png)?, &fonts);
            if overlap {
                assert!(rows.is_empty(), "complete overlapping non-Japanese competitor: {rows:?}");
            } else {
                assert_eq!(rows.len(),1);
                assert_eq!(rows[0]["text"],"上下");
                assert_eq!(rows[0]["box"],json!([20,14,36,22]));
                assert_eq!(rows[0]["write_authorized"],false);
            }
        }
        Ok(())
    }

    fn glyph(ch: char, cols: &[u16]) -> LegacyGlyphCell {
        let mut cell = Matrix::filled(cols.len(), 8, 0u8);
        for (y, x) in cell.coords().collect::<Vec<_>>() {
            cell[(y, x)] = ((cols[x] >> y) & 1) as u8;
        }
        LegacyGlyphCell { face: 0, ch, cell }
    }
    fn sample(offset_x: usize, offset_y: usize, pen: u8) -> (DecodedBitmap, Vec<LegacyGlyphCell>) {
        let cells = vec![
            glyph(
                '甲',
                &[
                    0, 0b00101110, 0b01000100, 0b01111110, 0b00010100, 0b00011000, 0, 0,
                ],
            ),
            glyph(
                '乙',
                &[
                    0, 0b01000010, 0b00111100, 0b00011010, 0b01100000, 0b00100010, 0, 0,
                ],
            ),
        ];
        let mut p = Matrix::filled(79, 37, 0u8);
        for i in 0..79 {
            p[(0, i)] = (i % 30 + 2) as u8;
        }
        let pal = (0usize..64)
            .map(|i| [i as u8, ((i * 3) % 251) as u8, ((i * 7) % 251) as u8])
            .collect::<Vec<Rgb>>();
        for (k, c) in cells.iter().enumerate() {
            for (y, x) in c.cell.coords() {
                if c.cell[(y, x)] != 0 {
                    p[(offset_y + y, offset_x + 8 * k + x)] = pen;
                }
            }
        }
        // Surrounding picture has many unrelated colours. The source
        // palette index used for text itself is completely isolated.
        let rgba = Matrix::new(
            p.width,
            p.height,
            p.data
                .iter()
                .map(|&i| {
                    let [r, g, b] = pal[i as usize];
                    [r, g, b, 255]
                })
                .collect(),
        )
        .unwrap();
        (
            DecodedBitmap {
                mode: Mode::P,
                rgba,
                indices: Some(p),
                palette: pal,
                transparency: Transparency::None,
            },
            cells,
        )
    }
    #[test]
    fn isolated_colour_full_raw_cells_on_crowded_palette() {
        for (x, y, pen) in [(3, 8, 42), (30, 20, 63), (12, 14, 37)] {
            let (im, c) = sample(x, y, pen);
            let reads = scan(&im, &RawFonts::new(&c));
            assert_eq!(reads.len(), 1);
            assert_eq!(reads[0]["box"], json!([x, y, x + 16, y + 8]));
            assert_eq!(reads[0]["text"], "甲乙");
            assert_eq!(reads[0]["write_authorized"], false);
            assert_eq!(reads[0]["complete_field"], false);
            assert_eq!(reads[0]["blocking"], false);
            assert_eq!(reads[0]["source_palette_index"], pen);
        }
    }
    #[test]
    fn colour_fragment_is_not_a_proven_complete_field() {
        let (mut im, c) = sample(15, 14, 42);
        let c0 = &c[0].cell;
        for (y, x) in c0.coords() {
            if c0[(y, x)] != 0 {
                im.indices.as_mut().unwrap()[(14 + y, 31 + x)] = 2;
            }
        }
        let reads = scan(&im, &RawFonts::new(&c));
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0]["text"], "甲乙");
        assert_eq!(reads[0]["scope"], "isolated-color-span");
        assert_eq!(reads[0]["complete_field"], false);
        assert_eq!(reads[0]["write_authorized"], false);
        assert_eq!(reads[0]["blocking"], false);
    }
    #[test]
    fn reject_extra_same_colour_alias_damage_and_ambiguous_read() {
        let (im, c) = sample(15, 14, 42);
        let f = RawFonts::new(&c);
        for kind in 0..4 {
            let mut bad = im.clone();
            match kind {
                0 => bad.indices.as_mut().unwrap()[(36, 10)] = 42,
                1 => bad.indices.as_mut().unwrap()[(17, 31)] = 42,
                2 => bad.indices.as_mut().unwrap()[(14, 15)] = 42,
                _ => {
                    bad.palette[2] = bad.palette[42];
                }
            }
            assert!(scan(&bad, &f).is_empty(), "negative {kind}");
        }
        let mut bad = im.clone();
        bad.transparency = Transparency::Index(42);
        assert!(scan(&bad, &f).is_empty());
        let mut competing_size = c.clone();
        for g in &c {
            let mut cell = Matrix::filled(g.cell.width, 10, 0u8);
            for (y, x) in g.cell.coords() {
                cell[(y + 1, x)] = g.cell[(y, x)];
            }
            competing_size.push(LegacyGlyphCell {
                face: 1,
                ch: g.ch,
                cell,
            });
        }
        assert!(scan(&im, &RawFonts::new(&competing_size)).is_empty());
        let mut ambiguous = c.clone();
        let mut q = c[0].clone();
        q.ch = '丙';
        ambiguous.push(q);
        assert!(scan(&im, &RawFonts::new(&ambiguous)).is_empty());
    }
}
