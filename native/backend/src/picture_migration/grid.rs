//! Single-label boxes with an ink colour that equals the selected box paper.
//! A neighbouring copy supplies the *reading*, never new pixels. The normal
//! scan must establish other genuine labels in the same continuous original
//! grid, and every donor, shadow, paper, and target pixel is remeasured.
use super::{glyph::GlyphCatalog, joining, locator, types::*};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

fn pts(r: Rect) -> impl Iterator<Item = (usize, usize)> {
    (r.top..r.bottom).flat_map(move |y| (r.left..r.right).map(move |x| (x, y)))
}
fn pos(r: Rect, x: usize, y: usize) -> usize {
    (y - r.top) * r.width() + x - r.left
}
/// Physical outline on *all* four sides. The outline cannot be one of
/// the paint colours inside its cell, nor the edge of a crop.
fn rail(im: &ScanImage, r: Rect) -> Option<PixelColor> {
    if !r.within(im.width, im.height)
        || r.width() != r.height()
        || r.left == 0
        || r.top == 0
        || r.right >= im.width
        || r.bottom >= im.height
        || !(5..=16).contains(&r.width())
    {
        return None;
    }
    let c = im.pixel(r.left - 1, r.top - 1)?;
    if c.rgba[3] != 255
        || !(r.left - 1..=r.right)
            .all(|x| im.pixel(x, r.top - 1) == Some(c) && im.pixel(x, r.bottom) == Some(c))
        || !(r.top - 1..=r.bottom)
            .all(|y| im.pixel(r.left - 1, y) == Some(c) && im.pixel(r.right, y) == Some(c))
        || pts(r).any(|(x, y)| {
            im.pixel(x, y)
                .is_none_or(|v| v.rgba[3] != 255 || v.rgba == c.rgba)
        })
    {
        return None;
    }
    Some(c)
}
/// Discover every actual slot along two uninterrupted parallel original
/// rails; matching layouts in a different window are not evidence.
fn corridor(im: &ScanImage, r: Rect, vertical: bool) -> Vec<Rect> {
    let Some(c) = rail(im, r) else { return vec![] };
    let n = r.width();
    let (mut lo, mut hi, end) = if vertical {
        (r.top - 1, r.bottom, im.height)
    } else {
        (r.left - 1, r.right, im.width)
    };
    let lined = |k| {
        if vertical {
            im.pixel(r.left - 1, k) == Some(c) && im.pixel(r.right, k) == Some(c)
        } else {
            im.pixel(k, r.top - 1) == Some(c) && im.pixel(k, r.bottom) == Some(c)
        }
    };
    while lo > 0 && lined(lo - 1) {
        lo -= 1
    }
    while hi + 1 < end && lined(hi + 1) {
        hi += 1
    }
    let mut slots = vec![];
    for a in lo + 1..=hi.saturating_sub(n) {
        let cad = if vertical {
            Rect::new(r.left, a, r.right, a + n)
        } else {
            Rect::new(a, r.top, a + n, r.bottom)
        };
        if rail(im, cad) == Some(c) {
            slots.push(cad)
        }
    }
    slots
}
fn restricted(roles: &[RoleEvidence], r: Rect) -> bool {
    roles.iter().any(|q| {
        !matches!(
            q.kind,
            RoleKind::Unreferenced | RoleKind::TranslationCandidate
        ) && q.rect.is_none_or(|a| a.intersect(r).is_some())
            && q.mask
                .as_ref()
                .is_none_or(|m| pts(r).any(|(x, y)| m.get(x, y)))
    })
}
#[derive(Clone)]
struct Donor {
    r: Rect,
    g: Letter,
    ink: PixelMask,
    cast: PixelMask,
    bg: PixelColor,
    shade: PixelColor,
}
fn rect_for(g: &Letter) -> Option<Rect> {
    let n = usize::from(g.hit.line_size);
    let x = usize::try_from(g.origin()).ok()?;
    let y = usize::try_from(g.hit.baseline).ok()?;
    Some(Rect::new(x, y, x.checked_add(n)?, y.checked_add(n)?))
}
/// Font providers may contain exactly the same physical advance cell.
/// Their face IDs alone are not competing readings. Query the observed exact
/// columns and require unchanged bearing/advance and variant geometry before
/// selecting a deterministic representative; a different codepoint still
/// defeats the source donor.
fn canonical_variant(cat: &GlyphCatalog, g: &Letter) -> Option<GlyphVariant> {
    let v = g.variant.as_ref()?;
    let mut representative: Option<GlyphVariant> = None;
    let mut observed_face = false;
    for shape in cat.exact_shapes(g.hit.line_size, &g.hit.shape.columns) {
        for a in shape.variants.iter().filter(|a| {
            a.kind == VariantKind::Exact && a.bearing == v.bearing && a.advance == v.advance
        }) {
            if a.ch != v.ch
                || a.bold != v.bold
                || a.missing_column != v.missing_column
                || a.cropped_bottom != v.cropped_bottom
            {
                return None;
            }
            observed_face |= a.face == v.face;
            if representative.as_ref().is_none_or(|old| a < old) {
                representative = Some(a.clone());
            }
        }
    }
    observed_face.then_some(representative?)
}
fn donor(im: &ScanImage, g: &Letter, cat: &GlyphCatalog, seed: bool) -> Option<Donor> {
    let v = g.variant.as_ref()?;
    let r = rect_for(g)?;
    if (seed && !g.hit.shape.anchor)
        || g.unresolved
        || g.dy != 0
        || g.hit.top != g.hit.baseline
        || g.hit.shape.height != g.hit.line_size
        || v.kind != VariantKind::Exact
        || v.bold
        || usize::try_from(v.advance).ok() != Some(r.width())
        || g.hit.left < r.left
        || g.hit.right > r.right
        || g.hit.right.checked_sub(g.hit.left) != Some(g.hit.shape.columns.len())
        || rail(im, r).is_none()
    {
        return None;
    }
    let variant = canonical_variant(cat, g)?;
    let mut ink = PixelMask::zeros(r).ok()?;
    let mut cast = ink.clone();
    for (dx, &col) in g.hit.shape.columns.iter().enumerate() {
        if col >> ((r.height() - 1) as u32) != 0 {
            return None;
        }
        for dy in 0..r.height() {
            if col & (1 << dy) != 0 {
                let x = g.hit.left + dx;
                if x + 1 >= r.right {
                    return None;
                }
                ink.bits[dy * r.width() + x - r.left] = 1;
            }
        }
    }
    let mut bg = None;
    let mut shade = None;
    for (x, y) in pts(r) {
        let i = pos(r, x, y);
        if ink.bits[i] != 0 {
            continue;
        }
        let c = im.pixel(x, y)?;
        let p = if x > r.left && y > r.top && ink.get(x - 1, y - 1) {
            cast.bits[i] = 1;
            &mut shade
        } else {
            &mut bg
        };
        if p.is_some_and(|old| old != c) {
            return None;
        }
        *p = Some(c);
    }
    let (bg, shade) = (bg?, shade?);
    if shade.rgba == bg.rgba
        || pts(r).any(|(x, y)| {
            ink.get(x, y)
                && im
                    .pixel(x, y)
                    .is_none_or(|p| p.rgba == shade.rgba || p.rgba == bg.rgba)
        })
    {
        return None;
    }
    let mut g = g.clone();
    g.variant = Some(variant);
    Some(Donor {
        r,
        g,
        ink,
        cast,
        bg,
        shade,
    })
}
/// Identical providers may describe the same real cell, never merely a
/// similar mask. Preserve actual palette/index, paper and cast evidence.
fn same_donor(a: &Donor, b: &Donor) -> bool {
    a.r == b.r
        && a.g.ch() == b.g.ch()
        && a.g.hit.line_size == b.g.hit.line_size
        && a.g.variant.as_ref().map(|v| v.advance) == b.g.variant.as_ref().map(|v| v.advance)
        && a.ink == b.ink
        && a.cast == b.cast
        && a.bg == b.bg
        && a.shade == b.shade
}
fn preferred_donor(a: &Donor, b: &Donor) -> bool {
    a.g.variant.as_ref() < b.g.variant.as_ref()
}
fn sample(im: &ScanImage, m: &PixelMask) -> Vec<PixelColor> {
    pts(m.rect)
        .filter(|&(x, y)| m.get(x, y))
        .filter_map(|(x, y)| im.pixel(x, y))
        .collect()
}
fn new_paper(
    r: Rect,
    bg: PixelColor,
    m: &PixelMask,
    source: &str,
    witness: Rect,
) -> Result<PaperProof> {
    Ok(PaperProof {
        rect: r,
        pixels: vec![bg; r.area().context("格无效")?],
        kind: PaperKind::Solid,
        shared: vec![],
        exposed: PixelMask::new(r, m.bits.iter().map(|&v| 1 - v).collect())?,
        witnesses: vec![Witness {
            asset: source.into(),
            rect: witness,
            purpose: "individually enclosed grid; full original exposure".into(),
        }],
    })
}
fn as_line(g: Letter, r: Rect) -> Line {
    Line {
        top: r.top as i32,
        size: r.height() as u8,
        letters: vec![g],
        column_start: r.left,
        column_end: Some(r.right),
        strip: false,
        unread: vec![],
    }
}
fn direct(im: &ScanImage, d: &Donor, source: &str) -> Result<ProvedLine> {
    let mut paint = d.ink.clone();
    for (v, &s) in paint.bits.iter_mut().zip(&d.cast.bits) {
        *v |= s;
    }
    Ok(ProvedLine {
        line: as_line(d.g.clone(), d.r),
        rect: d.r,
        ink: d.ink.clone(),
        paper: Some(new_paper(d.r, d.bg, &paint, source, d.r)?),
        grid: None,
        layers: vec![
            LayerProof {
                kind: LayerKind::Primary,
                mask: d.ink.clone(),
                colors: sample(im, &d.ink),
            },
            LayerProof {
                kind: LayerKind::Shadow,
                mask: d.cast.clone(),
                colors: sample(im, &d.cast),
            },
        ],
        protected: vec![],
        issue: None,
    })
}
fn fit(im: &ScanImage, d: &Donor, target: Rect) -> Option<(PixelColor, PixelMask)> {
    if target == d.r || d.r.width() != target.width() || d.r.height() != target.height() {
        return None;
    }
    let mut bg = None;
    for (x, y) in pts(target) {
        let i = pos(target, x, y);
        if d.ink.bits[i] == 0 && d.cast.bits[i] == 0 {
            let c = im.pixel(x, y)?;
            if bg.is_some_and(|o| o != c) {
                return None;
            }
            bg = Some(c);
        }
    }
    let bg = bg?;
    if bg.rgba == d.shade.rgba || bg.rgba == d.bg.rgba {
        return None;
    }
    let mut visible = PixelMask::zeros(target).ok()?;
    let mut overlaps = false;
    for (x, y) in pts(target) {
        let i = pos(target, x, y);
        let sx = d.r.left + x - target.left;
        let sy = d.r.top + y - target.top;
        let actual = im.pixel(x, y)?;
        let original = im.pixel(sx, sy)?;
        if d.ink.bits[i] != 0 || d.cast.bits[i] != 0 {
            if actual != original {
                return None;
            }
            if actual.rgba == bg.rgba {
                // No hidden pen source write, even with equal RGB carrying
                // an ambiguous second palette index.
                if actual != bg || d.ink.bits[i] == 0 {
                    return None;
                }
                overlaps = true;
            } else {
                visible.bits[i] = 1;
            }
        } else if actual != bg {
            return None;
        }
    }
    (overlaps && visible.count() > 0).then_some((bg, visible))
}
fn as_witness(d: &Donor, target: Rect, bg: PixelColor, cells: &[Rect]) -> GridWitness {
    let v = d.g.variant.as_ref().unwrap();
    GridWitness {
        donor: d.r,
        target,
        donor_ink: d.ink.clone(),
        donor_shadow: d.cast.clone(),
        donor_paper: d.bg,
        target_paper: bg,
        shade: d.shade,
        donor_origin: d.g.origin(),
        donor_baseline: d.g.hit.baseline,
        donor_columns: d.g.hit.shape.columns.clone(),
        donor_left: d.g.hit.left,
        donor_top: d.g.hit.top,
        size: d.g.hit.line_size,
        ch: v.ch,
        face: v.face,
        cells: cells.to_vec(),
    }
}
/// Every set bit is genuinely visible *in this box*; never manufacture the
/// donor's now-invisible strokes in the target.
fn restored(im: &ScanImage, w: GridWitness, actual: PixelMask, source: &str) -> Result<ProvedLine> {
    verify(im, &w, &actual)?;
    let r = w.target;
    let n = usize::from(w.size);
    let cols = (r.left..r.right)
        .map(|x| (0..n).fold(0, |c, dy| c | (u16::from(actual.get(x, r.top + dy)) << dy)))
        .collect::<Vec<_>>();
    let v = GlyphVariant {
        face: w.face,
        ch: w.ch,
        bearing: 0,
        advance: n as i16,
        bold: false,
        cropped_bottom: vec![],
        missing_column: 0,
        kind: VariantKind::GridObserved,
    };
    let g = Letter {
        hit: GlyphHit {
            top: r.top as i32,
            baseline: r.top as i32,
            line_size: w.size,
            left: r.left,
            right: r.right,
            planes: vec![],
            shape: Arc::new(GlyphShape {
                height: w.size,
                columns: cols,
                area: actual.count(),
                variants: vec![v.clone()],
                anchor: true,
                clipped: false,
            }),
        },
        variant: Some(v),
        dy: 0,
        unresolved: false,
    };
    Ok(ProvedLine {
        line: as_line(g, r),
        rect: r,
        ink: actual.clone(),
        paper: Some(new_paper(r, w.target_paper, &actual, source, w.donor)?),
        layers: vec![LayerProof {
            kind: LayerKind::GridObserved,
            colors: sample(im, &actual),
            mask: actual,
        }],
        grid: Some(w),
        protected: vec![],
        issue: None,
    })
}
/// Bind the target to every possible original glyph in this actual cell
/// size/advance class, not just the one donor that happened to be found.
/// A different glyph with the same visible cast cannot license a reading.
fn unique_geometry(im: &ScanImage, d: &Donor, target: Rect, cat: &GlyphCatalog) -> bool {
    let n = target.width();
    let mut observed = vec![0u16; n];
    let mut other = vec![0u16; n];
    let Some((paper, _)) = fit(im, d, target) else {
        return false;
    };
    for (x, y) in pts(target) {
        let p = im.pixel(x, y).unwrap();
        let b = 1 << (y - target.top);
        if p == d.shade {
            observed[x - target.left] |= b;
        } else if p != paper {
            other[x - target.left] |= b;
        }
    }
    // The shadow colour is not a primary ink in a legitimate donor.
    let mut only = BTreeSet::new();
    let Some(shapes) = cat.shapes.get(&(n as u8)) else {
        return false;
    };
    for sh in shapes {
        for v in &sh.variants {
            if sh.clipped
                || v.missing_column != 0
                || !v.cropped_bottom.is_empty()
                || v.advance != n as i16
                || v.bearing < 0
                || v.bearing as usize + sh.columns.len() > n
            {
                continue;
            }
            let bearing = v.bearing as usize;
            let col = |i: usize| {
                i.checked_sub(bearing)
                    .and_then(|j| sh.columns.get(j))
                    .copied()
                    .unwrap_or(0)
            };
            let matches = (0..n).all(|x| {
                let a = col(x);
                let b = if x > 0 { col(x - 1) << 1 } else { 0 };
                a & (1 << (n - 1)) == 0
                    && (x + 1 != n || a == 0)
                    && observed[x] == b & !a
                    && other[x] & !a == 0
            });
            if matches {
                // Hidden source ink must be uniquely determined, not just
                // the spelling. Distinct complete advance-cell geometries
                // stay competing even if they have the same Unicode and
                // observationally identical visible cast.
                only.insert((v.ch, (0..n).map(col).collect::<Vec<_>>()));
                if only.len() > 1 {
                    return false;
                }
            }
        }
    }
    let donor_cell = (0..n)
        .map(|x| {
            (0..n).fold(0u16, |c, y| {
                c | (u16::from(d.ink.get(d.r.left + x, d.r.top + y)) << y)
            })
        })
        .collect::<Vec<_>>();
    only.len() == 1 && only.contains(&(d.g.ch().unwrap(), donor_cell))
}
fn donors_from<'a>(
    im: &ScanImage,
    lines: impl Iterator<Item = &'a Line>,
    cat: &GlyphCatalog,
    roles: &[RoleEvidence],
) -> BTreeMap<Rect, Donor> {
    let mut set = BTreeMap::new();
    let mut amb = BTreeSet::new();
    for l in lines {
        for g in &l.letters {
            let Some(r) = rect_for(g) else { continue };
            if restricted(roles, r) || amb.contains(&r) {
                continue;
            }
            let Some(d) = donor(im, g, cat, true) else {
                continue;
            };
            if let Some(old) = set.get(&r) {
                if !same_donor(old, &d) {
                    set.remove(&r);
                    amb.insert(r);
                } else if preferred_donor(&d, old) {
                    set.insert(r, d);
                }
            } else {
                set.insert(r, d);
            }
        }
    }
    set
}
/// Discover colour-segmented donors within an independently outlined cell.
/// The complete normal pen can have any number of colours; only the paper
/// and the real, fully visible (1,1) shadow must each be a single colour.
/// There is no partition by filename/face words, only original colours,
/// literal masks, advance and a unique installed canonical outline.
fn cell_donor(im: &ScanImage, r: Rect, cat: &GlyphCatalog) -> Option<Donor> {
    rail(im, r)?;
    let mut colors = Vec::new();
    for (x, y) in pts(r) {
        let c = im.pixel(x, y)?;
        if !colors.contains(&c) {
            colors.push(c);
        }
    }
    if colors.len() < 3 {
        return None;
    }
    let n = r.width();
    let mut accepted: Option<Donor> = None;
    for &shade in &colors {
        if (r.left..r.right).any(|x| im.pixel(x, r.top) == Some(shade))
            || (r.top..r.bottom).any(|y| im.pixel(r.left, y) == Some(shade))
        {
            continue;
        }
        for &bg in &colors {
            if bg.rgba == shade.rgba {
                continue;
            }
            let mut cols = vec![0u16; n];
            for (x, y) in pts(r) {
                let c = im.pixel(x, y)?;
                if c != bg && c != shade {
                    cols[x - r.left] |= 1 << (y - r.top);
                }
            }
            let Some(a) = cols.iter().position(|&v| v != 0) else {
                continue;
            };
            let b = cols.iter().rposition(|&v| v != 0)? + 1;
            for shape in cat.exact_shapes(n as u8, &cols[a..b]) {
                if shape.clipped {
                    continue;
                }
                for v in &shape.variants {
                    if v.kind != VariantKind::Exact
                        || v.bearing != a as i16
                        || v.advance != n as i16
                    {
                        continue;
                    }
                    let g = Letter {
                        hit: GlyphHit {
                            top: r.top as i32,
                            baseline: r.top as i32,
                            line_size: n as u8,
                            left: r.left + a,
                            right: r.left + b,
                            shape: shape.clone(),
                            planes: vec![],
                        },
                        variant: Some(v.clone()),
                        dy: 0,
                        unresolved: false,
                    };
                    if let Some(d) = donor(im, &g, cat, false) {
                        if accepted.as_ref().is_some_and(|q| !same_donor(q, &d)) {
                            return None;
                        }
                        if accepted.as_ref().is_none_or(|q| preferred_donor(&d, q)) {
                            accepted = Some(d);
                        }
                    }
                }
            }
        }
    }
    accepted
}
pub(crate) fn recover(
    im: &ScanImage,
    proved: &[ProvedLine],
    cat: &GlyphCatalog,
    roles: &[RoleEvidence],
    source: &str,
) -> Result<Vec<ProvedLine>> {
    let mut donors = donors_from(im, proved.iter().map(|q| &q.line), cat, roles);
    if donors.is_empty() {
        return Ok(vec![]);
    }
    let mut examined = BTreeSet::new();
    let mut direct_boxes = BTreeSet::new();
    let mut recovered = BTreeMap::<Rect, ProvedLine>::new();
    let mut conflicts = BTreeSet::new();
    let seed_boxes = donors.keys().copied().collect::<Vec<_>>();
    for b in seed_boxes {
        for axis in [false, true] {
            if !examined.insert((b, axis)) {
                continue;
            }
            let cells = corridor(im, b, axis);
            examined.extend(cells.iter().map(|&r| (r, axis)));
            if cells.len() < 3 {
                continue;
            }
            for &r in &cells {
                if !donors.contains_key(&r) && !restricted(roles, r) {
                    if let Some(d) = cell_donor(im, r, cat) {
                        donors.insert(r, d);
                    }
                }
            }
            let sources = cells
                .iter()
                .filter_map(|r| donors.get(r))
                .collect::<Vec<_>>();
            if sources.len() < 2 {
                continue;
            }
            direct_boxes.extend(sources.iter().map(|s| s.r));
            for &r in &cells {
                if donors.contains_key(&r)
                    || conflicts.contains(&r)
                    || restricted(roles, r)
                    || proved.iter().any(|p| {
                        p.line.letters.len() > 1
                            && p.issue.is_none()
                            && p.rect.intersect(r).is_some()
                    })
                {
                    continue;
                }
                let mut possible = Vec::new();
                for d in &sources {
                    if let Some((bg, actual)) = fit(im, d, r) {
                        possible.push((*d, bg, actual));
                    }
                }
                let Some((d, bg, actual)) = possible.first() else {
                    continue;
                };
                if possible
                    .iter()
                    .any(|(q, b, m)| q.g.ch() != d.g.ch() || *b != *bg || m != actual)
                    || !unique_geometry(im, d, r, cat)
                {
                    continue;
                }
                let w = as_witness(d, r, *bg, &cells);
                let p = restored(im, w, actual.clone(), source)?;
                if recovered
                    .get(&r)
                    .is_some_and(|old| old.line.text() != p.line.text() || old.ink != p.ink)
                {
                    recovered.remove(&r);
                    conflicts.insert(r);
                } else {
                    recovered.insert(r, p);
                }
            }
        }
    }
    for r in direct_boxes {
        if !proved
            .iter()
            .any(|p| p.line.letters.len() > 1 && p.issue.is_none() && p.rect.intersect(r).is_some())
        {
            recovered.insert(r, direct(im, &donors[&r], source)?);
        }
    }
    Ok(recovered.into_values().collect())
}
/// Replace only another observation of the *same complete physical cell*;
/// do not make multiple records for the same visible ink and do not cut a
/// word that crosses this cell. Use for both natural and manual entry points.
fn same_full_cell(g: &Letter, p: &ProvedLine) -> bool {
    let Some(first) = p.line.letters.first() else {
        return false;
    };
    rect_for(g) == Some(p.rect)
        && p.line.letters.len() == 1
        && !g.unresolved
        && g.hit.left == first.hit.left
        && g.hit.right == first.hit.right
        && g.hit.top == first.hit.top
        && g.hit.shape.columns == first.hit.shape.columns
        && g.ch() == first.ch()
}
pub(crate) fn integrate(rows: &mut Vec<ProvedLine>, additions: Vec<ProvedLine>) -> Vec<Issue> {
    let mut notes = vec![];
    // A failed proposal spanning two boxes is *not* an alternative word
    // when every single observed source glyph is accounted at exactly its
    // original location by another independently bounded complete cell.
    // Real unknown ink and successful multi-cell source proofs stay intact.
    rows.retain(|old| {
        let mut cells=BTreeSet::new();
        let redundant=old.issue.is_some() && old.line.letters.len()>1 && old.line.unread.is_empty()
          && old.line.letters.iter().all(|g|additions.iter().find(|n|same_full_cell(g,n)).is_some_and(|n|cells.insert(n.rect)))
          && cells.len()>=2;
        if redundant {notes.push(Issue{stage:"grid".into(),reason:"unproved multi-cell proposal replaced by exact, physically separate original cells".into(),rect:Some(old.rect)});}
        !redundant
    });
    for new in additions {
        let r = new.rect;
        let same = |old: &ProvedLine| {
            old.line.letters.len() == 1 && rect_for(&old.line.letters[0]) == Some(r)
        };
        let conflicting = |old: &ProvedLine| {
            if old.rect.intersect(r).is_none() {
                return false;
            }
            if same(old) {
                return old.issue.is_none()
                    && old.line.confirmed_text() != new.line.confirmed_text();
            }
            if old.issue.is_none() || old.line.unread.iter().any(|u| u.intersect(r).is_some()) {
                return true;
            }
            old.line
                .letters
                .iter()
                .any(|g| g.hit.rect().intersect(r).is_some() && !same_full_cell(g, &new))
        };
        if rows.iter().any(conflicting) {
            continue;
        }
        rows.retain(|old| !same(old));
        rows.push(new);
    }
    notes
}
/// A weak shape cannot seed an ordinary scan, but a measured rectangular
/// single-label keyboard/menu can provide a real label role independently
/// of how distinctive the letter's strokes are. Its source must still be
/// a complete, explicitly bounded and re-proved glyph.
pub(crate) fn supports_label(im: &ScanImage, p: &ProvedLine, rows: &[ProvedLine]) -> bool {
    let Some(g) = p.line.letters.first() else {
        return false;
    };
    if p.line.letters.len() != 1
        || p.issue.is_some()
        || p.line.column_start != p.rect.left
        || p.line.column_end != Some(p.rect.right)
        || g.unresolved
        || rect_for(g) != Some(p.rect)
        || g.variant
            .as_ref()
            .is_none_or(|v| v.kind != VariantKind::Exact)
        || !p.layers.iter().any(|l| l.kind == LayerKind::Primary)
        || !p.layers.iter().any(|l| l.kind == LayerKind::Shadow)
    {
        return false;
    }
    [false, true].into_iter().any(|axis| {
        let band = corridor(im, p.rect, axis);
        band.len() >= 3
            && rows
                .iter()
                .filter(|q| {
                    q.rect != p.rect
                        && q.line.letters.len() == 1
                        && q.line.letters[0].hit.shape.anchor
                        && q.issue.is_none()
                        && q.grid.is_none()
                        && q.line.column_start == q.rect.left
                        && q.line.column_end == Some(q.rect.right)
                        && q.line.confirmed_text().is_some()
                        && band.contains(&q.rect)
                })
                .map(|q| q.rect)
                .collect::<BTreeSet<_>>()
                .len()
                >= 2
    })
}
/// Verify all physically used source evidence. The catalog-bound writer
/// additionally calls verify_with_catalog; a record cannot attest to its
/// own spelling or hide a rival by editing its donor list.
pub(crate) fn verify(im: &ScanImage, w: &GridWitness, actual: &PixelMask) -> Result<()> {
    let n = usize::from(w.size);
    ensure!(
        (5..=16).contains(&n)
            && w.donor.width() == n
            && w.target.width() == n
            && rail(im, w.donor).is_some()
            && rail(im, w.target).is_some(),
        "源字格非实体封闭框"
    );
    ensure!(
        w.donor != w.target
            && w.cells.len() >= 3
            && w.cells.contains(&w.donor)
            && w.cells.contains(&w.target)
            && [false, true]
                .into_iter()
                .any(|a| corridor(im, w.donor, a) == w.cells),
        "源参照并非同一连续格带"
    );
    ensure!(
        w.donor_ink.rect == w.donor
            && w.donor_shadow.rect == w.donor
            && actual.rect == w.target
            && [&w.donor_ink, &w.donor_shadow, actual]
                .iter()
                .all(|m| m.bits.len() == n * n && m.bits.iter().all(|v| *v <= 1)),
        "格见证掩模无效"
    );
    ensure!(
        w.donor_origin == w.donor.left as i32
            && w.donor_top == w.donor.top as i32
            && w.donor_baseline == w.donor_top
            && w.donor_left >= w.donor.left
            && w.donor_left
                .checked_add(w.donor_columns.len())
                .is_some_and(|l| l <= w.donor.right)
            && !w.donor_columns.is_empty()
            && w.donor_columns.iter().all(|v| (*v as usize) < 1 << (n - 1)),
        "参照字形原位置不符"
    );
    let mut ink = 0;
    let mut shadow = 0;
    let mut paper = 0;
    let mut hidden = 0;
    for (sx, sy) in pts(w.donor) {
        let x = w.target.left + (sx - w.donor.left);
        let y = w.target.top + (sy - w.donor.top);
        let a = w.donor_ink.get(sx, sy);
        let c = w.donor_shadow.get(sx, sy);
        let source = im.pixel(sx, sy).context("供体越界")?;
        let target = im.pixel(x, y).context("目标越界")?;
        ensure!(
            a == (sx
                .checked_sub(w.donor_left)
                .and_then(|j| w.donor_columns.get(j))
                .is_some_and(|v| (v & (1 << (sy - w.donor.top))) != 0))
                && c == (sx > w.donor.left
                    && sy > w.donor.top
                    && w.donor_ink.get(sx - 1, sy - 1)
                    && !a),
            "源格墨/原影不相符"
        );
        if a {
            ink += 1;
            ensure!(
                sx + 1 < w.donor.right
                    && sy + 1 < w.donor.bottom
                    && source.rgba != w.shade.rgba
                    && source.rgba != w.donor_paper.rgba,
                "原笔不完整"
            );
        } else if c {
            shadow += 1;
            ensure!(source == w.shade, "原投影不符");
        } else {
            paper += 1;
            ensure!(source == w.donor_paper, "供体底纸不符");
        }
        ensure!(
            target == if a || c { source } else { w.target_paper },
            "同格实际原像素不同"
        );
        ensure!(
            actual.get(x, y) == (target.rgba != w.target_paper.rgba),
            "不可擦写与底纸同色的隐笔"
        );
        if a && target.rgba == w.target_paper.rgba {
            ensure!(target == w.target_paper, "底色调色索引歧义");
            hidden += 1
        }
    }
    ensure!(
        ink > 0
            && shadow > 0
            && paper > 0
            && hidden > 0
            && actual.count() > 0
            && w.donor_paper.rgba != w.shade.rgba
            && w.target_paper.rgba != w.shade.rgba
            && w.target_paper.rgba != w.donor_paper.rgba,
        "无独立可见墨与影"
    );
    Ok(())
}
pub(crate) fn verify_with_catalog(
    im: &ScanImage,
    w: &GridWitness,
    actual: &PixelMask,
    cat: &GlyphCatalog,
) -> Result<()> {
    verify_with_catalog_roles(im, w, actual, cat, &[])
}
pub(crate) fn verify_with_catalog_roles(
    im: &ScanImage,
    w: &GridWitness,
    actual: &PixelMask,
    cat: &GlyphCatalog,
    roles: &[RoleEvidence],
) -> Result<()> {
    ensure!(
        !restricted(roles, w.donor) && !restricted(roles, w.target),
        "当前原格或供体已属于保护角色"
    );
    verify(im, w, actual)?;
    let hits = locator::locate(im, cat)?;
    let ls = joining::join(im, &hits, cat)?;
    let mut donors = donors_from(im, ls.iter(), cat, roles);
    ensure!(
        w.cells.iter().any(|r| donors.contains_key(r)),
        "需从自然引擎先独立得到实际格入口"
    );
    for &r in &w.cells {
        if !donors.contains_key(&r) && !restricted(roles, r) {
            if let Some(d) = cell_donor(im, r, cat) {
                donors.insert(r, d);
            }
        }
    }
    let d = donors.get(&w.donor).context("供体读法未能从原字模重现")?;
    ensure!(
        w == &as_witness(d, w.target, w.target_paper, &w.cells)
            && unique_geometry(im, d, w.target, cat),
        "同格字形不唯一"
    );
    let mut count = 0;
    for r in &w.cells {
        if let Some(q) = donors.get(r) {
            count += 1;
            if let Some((bg, m)) = fit(im, q, w.target) {
                ensure!(
                    q.g.ch() == Some(w.ch) && m == *actual && bg == w.target_paper,
                    "存在其他同格读法"
                );
            }
        }
    }
    ensure!(count >= 2, "缺少独立的已证单字格");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{glyph::GlyphCell, paper};
    use super::*;

    fn cells() -> Vec<GlyphCell> {
        [
            ('林', [0x4e, 0x58, 0x7f, 0x34, 0x7e, 0x49, 0x42, 0]),
            ('谷', [0x24, 0x56, 0x65, 0x5a, 0x65, 0x56, 0x24, 0]),
        ]
        .into_iter()
        .map(|(ch, columns)| GlyphCell {
            ch,
            face: 0,
            height: 8,
            columns: columns.to_vec(),
        })
        .collect()
    }
    fn scene(users: &[GlyphCell], multicolour: bool) -> ScanImage {
        let (w, h, n, t) = (61, 23, 8, 7);
        let pal = vec![
            [32, 36, 52, 255],
            [149, 175, 154, 255],
            [235, 226, 199, 255],
            [83, 76, 114, 255],
            [165, 113, 70, 255],
        ];
        let mut ix = vec![0u8; w * h];
        for (j, x) in [8, 21, 34].into_iter().enumerate() {
            let bg = if j == 2 { 2 } else { 1 };
            let c = &users[usize::from(j == 1)];
            for v in 0..n {
                for u in 0..n {
                    let ink = c.columns[u] & (1 << v) != 0;
                    let shade = u > 0 && v > 0 && c.columns[u - 1] & (1 << (v - 1)) != 0;
                    ix[(t + v) * w + x + u] = if ink {
                        if multicolour && j != 1 && v >= 4 {
                            4
                        } else {
                            2
                        }
                    } else if shade {
                        3
                    } else {
                        bg
                    };
                }
            }
        }
        ScanImage::new(
            w,
            h,
            ix.iter().map(|&v| pal[usize::from(v)]).collect(),
            Some(ix),
            pal,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap()
    }
    fn automatic(im: &ScanImage, cat: &GlyphCatalog) -> Vec<ProvedLine> {
        let hits = locator::locate(im, cat).unwrap();
        let ls = joining::join(im, &hits, cat).unwrap();
        let rows = ls
            .iter()
            .map(|l| paper::prove_line(im, l, &SystemTables::default(), "fixture"))
            .collect::<Vec<_>>();
        recover(im, &rows, cat, &[], "fixture").unwrap()
    }
    fn set(im: &mut ScanImage, x: usize, y: usize, k: u8) {
        let i = y * im.width + x;
        im.indices.as_mut().unwrap()[i] = k;
        im.rgba[i] = im.palette[usize::from(k)];
    }
    #[test]
    fn equal_provider_aliases_do_not_conflict_but_distinct_complete_ink_still_does() {
        let original = cells();
        let im = scene(&original, false);
        let target = Rect::new(34, 7, 42, 15);
        let base = GlyphCatalog::from_cells(original.clone(), vec![]);
        let base_rows = automatic(&im, &base);
        let source = base_rows
            .iter()
            .find(|p| p.rect == target && p.grid.is_some())
            .unwrap();
        let witness = source.grid.as_ref().unwrap();
        let donors = |rows: &[ProvedLine]| {
            rows.iter()
                .map(|p| (p.rect, p.line.text()))
                .collect::<BTreeSet<_>>()
        };
        // Two providers measured the exact same full Unicode/advance cell;
        // duplicate provider metadata cannot remove the original physical labels.
        let mut equivalent = original.clone();
        equivalent.extend(original.iter().cloned().map(|mut g| {
            g.face = 3;
            g
        }));
        for reverse in [false, true] {
            if reverse {
                equivalent.reverse();
            }
            let cat = GlyphCatalog::from_cells(equivalent.clone(), vec![]);
            let rows = automatic(&im, &cat);
            assert_eq!(donors(&rows), donors(&base_rows));
            let row = rows
                .iter()
                .find(|p| p.rect == target && p.grid.is_some())
                .unwrap();
            assert_eq!(row.grid.as_ref(), Some(witness));
            assert_eq!(row.ink, source.ink);
            // The same actual live-catalog writer guard must remeasure the
            // stable representative, rather than trust a persisted face ID.
            verify_with_catalog_roles(&im, witness, &row.ink, &cat, &[]).unwrap();
            let mut forged = witness.clone();
            forged.face = 3;
            assert!(verify_with_catalog_roles(&im, &forged, &row.ink, &cat, &[]).is_err());
        }
        // Different Unicode with the very same physical full-cell pen is
        // still a real ambiguity even if the provider happened to differ.
        let mut rival = original[0].clone();
        rival.face = 3;
        rival.ch = '宮';
        let different_reading =
            GlyphCatalog::from_cells(original.iter().cloned().chain([rival]).collect(), vec![]);
        assert!(!automatic(&im, &different_reading)
            .iter()
            .any(|p| p.rect == target && p.grid.is_some()));
        assert!(
            verify_with_catalog_roles(&im, witness, &source.ink, &different_reading, &[]).is_err()
        );
        // Same Unicode but physically different hidden full-cell pen with
        // the identical visible cast must also remain ambiguous. Removing
        // one isolated diagonal-start pen pixel leaves its cast unchanged.
        let mut rival = original[0].clone();
        rival.face = 3;
        let mut altered = false;
        for x in 1..6 {
            for y in 1..6 {
                if !altered
                    && rival.columns[x] & (1 << y) != 0
                    && rival.columns[x - 1] & (1 << (y - 1)) == 0
                    && rival.columns[x + 1] & (1 << (y + 1)) != 0
                {
                    rival.columns[x] &= !(1 << y);
                    altered = true;
                }
            }
        }
        assert!(altered);
        let cast = |cols: &[u16]| {
            (0..cols.len())
                .map(|x| {
                    if x == 0 {
                        0
                    } else {
                        (cols[x - 1] << 1) & !cols[x] & 0xff
                    }
                })
                .collect::<Vec<_>>()
        };
        assert_ne!(rival.columns, original[0].columns);
        assert_eq!(cast(&rival.columns), cast(&original[0].columns));
        let different_ink =
            GlyphCatalog::from_cells(original.iter().cloned().chain([rival]).collect(), vec![]);
        assert!(!automatic(&im, &different_ink)
            .iter()
            .any(|p| p.rect == target && p.grid.is_some()));
        assert!(verify_with_catalog_roles(&im, witness, &source.ink, &different_ink, &[]).is_err());
        // The equivalence exception never permits a protected actual donor.
        let cat = GlyphCatalog::from_cells(equivalent, vec![]);
        let role = RoleEvidence {
            kind: RoleKind::RuntimeGlyphBank,
            rect: Some(witness.donor),
            mask: None,
            detail: "protected actual donor".into(),
        };
        assert!(verify_with_catalog_roles(&im, witness, &source.ink, &cat, &[role]).is_err());
    }

    #[test]
    fn masked_grid_reading_requires_one_exact_cast_font_and_independent_genuine_boxes() {
        let normal = cells();
        let cat = GlyphCatalog::from_cells(normal.clone(), vec![]);
        let scene0 = scene(&normal, false);
        let natural = automatic(&scene0, &cat);
        let target = Rect::new(34, 7, 42, 15);
        let row = natural
            .iter()
            .find(|p| p.rect == target && p.grid.is_some())
            .unwrap_or_else(|| {
                panic!(
                    "natural source: {:?}",
                    natural
                        .iter()
                        .map(|p| (p.line.text(), p.rect, p.grid.is_some()))
                        .collect::<Vec<_>>()
                )
            });
        let w = row.grid.as_ref().unwrap();
        assert_eq!(w.ch, '林');
        assert!(
            w.cells.contains(&Rect::new(8, 7, 16, 15))
                && w.cells.contains(&Rect::new(21, 7, 29, 15))
        );
        assert_eq!(row.line.text(), "林");
        verify_with_catalog(&scene0, w, &row.ink, &cat).unwrap();
        // The same reading contract applies to a vertical physical table;
        // in these slots the glyph itself is not rotated.
        let w2 = 23;
        let h2 = 61;
        let mut vix = vec![0u8; w2 * h2];
        for x in [8, 21, 34] {
            for dy in 0..8 {
                for dx in 0..8 {
                    vix[(x + dy) * w2 + 7 + dx] =
                        scene0.indices.as_ref().unwrap()[(7 + dy) * scene0.width + x + dx];
                }
            }
        }
        let pal = scene0.palette.clone();
        let vert = ScanImage::new(
            w2,
            h2,
            vix.iter().map(|&c| pal[usize::from(c)]).collect(),
            Some(vix),
            pal,
            true,
            scene0.transform,
        )
        .unwrap();
        assert!(automatic(&vert, &cat)
            .iter()
            .any(|p| p.grid.is_some() && p.rect == Rect::new(7, 34, 15, 42)));
        // Here only lower strokes stay coloured; do not promote the
        // upper invisible primary strokes into the source write mask.
        let partial = scene(&normal, true);
        let pieces = automatic(&partial, &cat);
        let partly = pieces
            .iter()
            .find(|p| p.grid.is_some() && p.rect == target)
            .unwrap();
        assert!(partly.ink.count() > row.ink.count());
        for (x, y) in pts(target) {
            assert_eq!(
                partly.ink.get(x, y),
                partial.indices.as_ref().unwrap()[partial.width * y + x] != 2
            );
        }
        let actual = scene0.indices.as_ref().unwrap();
        for (x, y) in pts(target) {
            assert_eq!(row.ink.get(x, y), actual[y * scene0.width + x] == 3);
        }
        // A formerly failed hypothesis spanning two real boxes has no
        // extra support once its full set of exactly observed glyphs are
        // available as independently enclosed originals. Keep its audit
        // record; never leave two writable records for the same ink.
        let a = natural.iter().find(|p| p.rect.left == 8).unwrap();
        let b = natural.iter().find(|p| p.rect.left == 21).unwrap();
        let mut broad = a.clone();
        broad.line.letters.extend(b.line.letters.clone());
        broad.rect = a.rect.union(b.rect);
        broad.issue = Some("incomplete source surface".into());
        let mut combined = vec![broad.clone()];
        let notes = integrate(&mut combined, natural.clone());
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].rect, Some(broad.rect));
        let fields = super::super::fields::fields(&scene0, combined, &[]).unwrap();
        assert_eq!(fields.len(), 3);
        assert!(fields.iter().all(|q| q.status == FieldStatus::Confirmed));
        // But an actually conflicting/unresolved word cannot be withdrawn
        // merely because one of its neighbours belongs to a proven box.
        broad.line.unread.push(a.rect);
        let mut rows = vec![broad.clone()];
        let notes = integrate(&mut rows, natural.clone());
        assert!(notes.is_empty());
        assert!(rows.iter().any(|q| q == &broad));
        assert!(!rows.iter().any(|q| q.rect == a.rect));
        // A perfectly plausible but unobserved reader alias with one less
        // initial pixel on an existing diagonal has exactly the same shadow.
        let mut alias = normal[0].clone();
        alias.ch = '宮';
        let mut changed = false;
        for x in 1..6 {
            for y in 1..6 {
                if alias.columns[x] & (1 << y) != 0
                    && alias.columns[x - 1] & (1 << (y - 1)) == 0
                    && alias.columns[x + 1] & (1 << (y + 1)) != 0
                    && !changed
                {
                    alias.columns[x] ^= 1 << y;
                    changed = true;
                }
            }
        }
        assert!(changed);
        let alt =
            GlyphCatalog::from_cells(normal.clone().into_iter().chain([alias]).collect(), vec![]);
        assert!(verify_with_catalog(&scene0, w, &row.ink, &alt).is_err());
        assert!(!automatic(&scene0, &alt).iter().any(|p| p.grid.is_some()));
        // The canonical name, raw source shade and the original connecting
        // rail are independent inputs, not editable descriptions of a glyph.
        let mut bad = w.clone();
        bad.ch = '谷';
        assert!(verify_with_catalog(&scene0, &bad, &row.ink, &cat).is_err());
        let (px, py) = pts(target).find(|&(x, y)| row.ink.get(x, y)).unwrap();
        let mut pix = scene0.clone();
        set(&mut pix, px, py, 2);
        assert!(!automatic(&pix, &cat).iter().any(|p| p.grid.is_some()));
        let mut cut = scene0.clone();
        set(&mut cut, 31, 6, 4);
        assert!(!automatic(&cut, &cat).iter().any(|p| p.grid.is_some()));
        let mut lone = scene0.clone();
        for (x, y) in pts(Rect::new(21, 7, 29, 15)) {
            set(&mut lone, x, y, 1);
        }
        assert!(!automatic(&lone, &cat).iter().any(|p| p.grid.is_some()));
        let hs = locator::locate(&scene0, &cat).unwrap();
        let ls = joining::join(&scene0, &hs, &cat).unwrap();
        let ps = ls
            .iter()
            .map(|l| paper::prove_line(&scene0, l, &SystemTables::default(), "fixture"))
            .collect::<Vec<_>>();
        let role = RoleEvidence {
            kind: RoleKind::RuntimeGlyphBank,
            rect: Some(target),
            mask: None,
            detail: "fixture: actual runtime role".into(),
        };
        assert!(
            verify_with_catalog_roles(&scene0, w, &row.ink, &cat, std::slice::from_ref(&role))
                .is_err()
        );
        let mut other = role.clone();
        other.rect = Some(Rect::new(21, 7, 29, 15));
        assert!(verify_with_catalog_roles(&scene0, w, &row.ink, &cat, &[other]).is_err());
        assert!(!recover(&scene0, &ps, &cat, &[role], "fixture")
            .unwrap()
            .iter()
            .any(|p| p.grid.is_some()));
    }
}
