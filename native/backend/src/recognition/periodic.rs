//! Exact horizontal period proposals. No font matching or painting here.
//! A source code is an original palette index or lossless packed RGBA.
//! The verifier's pixel closure must return None for transparent/unavailable pixels.
use std::collections::HashMap;

const MAX_SPAN: usize = 514;
const MAX_OVERLAP: usize = 12;
const EDGE: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PeriodEvidence {
    Bilateral,
    WindowTop,
    WindowBottom,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PeriodProfile {
    pub period: usize,
    pub left: usize,
    pub right: usize,
    /// Row-major; ABSOLUTE original x % period, never crop-relative phase.
    pub cols: Vec<u32>,
    pub evidence: PeriodEvidence,
}
impl PeriodProfile {
    pub fn color(&self, x: usize, row: usize) -> Option<u32> {
        if !(2..=4).contains(&self.period) {
            return None;
        }
        self.cols
            .get(row.checked_mul(self.period)? + x % self.period)
            .copied()
    }
}

fn minimal(profile: &[u32], p: usize) -> bool {
    (2..=4).contains(&p)
        && !profile.is_empty()
        && profile.len() % p == 0
        && !(1..p).any(|d| {
            profile
                .chunks_exact(p)
                .all(|row| (0..p).all(|x| row[x] == row[(x + d) % p]))
        })
}

// Learn only from predetermined raw geometric samples, never a majority or
// a proposed glyph mask. Every row/phase must have at least one sample.
fn sampled(
    pixel: &impl Fn(usize, usize) -> Option<u32>,
    xs: &[usize],
    t: usize,
    b: usize,
    p: usize,
) -> Option<Vec<u32>> {
    if b <= t || !(2..=4).contains(&p) {
        return None;
    }
    let mut out = Vec::with_capacity((b - t) * p);
    for y in t..b {
        let mut phases = [None; 4];
        for &x in xs {
            let v = pixel(x, y)?;
            let s = &mut phases[x % p];
            if s.is_some_and(|c| c != v) {
                return None;
            }
            *s = Some(v);
        }
        for v in &phases[..p] {
            out.push((*v)?);
        }
    }
    Some(out)
}

fn runs(w: usize, p: usize, equal: impl Fn(usize, usize) -> bool) -> Vec<(usize, usize)> {
    let Some(end) = w.checked_sub(p) else {
        return vec![];
    };
    let mut out = vec![];
    let mut start = None;
    for x in 0..=end {
        if x < end && equal(x, x + p) {
            start.get_or_insert(x);
        } else if let Some(l) = start.take() {
            let r = x + p;
            if r - l >= 2 * p {
                out.push((l, r));
            }
        }
    }
    out
}

fn inner_samples(dl: usize, dr: usize, nl: usize, nr: usize) -> Option<Vec<usize>> {
    if dr.checked_sub(dl)? < nl.checked_add(nr)? {
        return None;
    }
    Some((dl..dl + nl).chain(dr - nr..dr).collect())
}

fn exact_column(
    pixel: &impl Fn(usize, usize) -> Option<u32>,
    p: &PeriodProfile,
    x: usize,
    t: usize,
    b: usize,
) -> bool {
    (t..b).all(|y| pixel(x, y).is_some_and(|v| p.color(x, y - t) == Some(v)))
}

// A real image edge is a boundary. Otherwise require the immediately
// adjacent raw column to be entirely foreign. If there is not a second
// foreign outer column, the first must be a constant opaque physical wall.
// A distant unrelated colour is not allowed to shorten the witness.
fn foreign_sides(
    pixel: &impl Fn(usize, usize) -> Option<u32>,
    w: usize,
    t: usize,
    b: usize,
    p: &PeriodProfile,
) -> bool {
    let foreign =
        |x: usize| (t..b).all(|y| pixel(x, y).is_some_and(|v| p.color(x, y - t) != Some(v)));
    let wall = |x: usize| pixel(x, t).is_some_and(|v| (t..b).all(|y| pixel(x, y) == Some(v)));
    let left = p.left == 0
        || (foreign(p.left - 1) && (wall(p.left - 1) || p.left >= 2 && foreign(p.left - 2)));
    let right = p.right == w
        || (foreign(p.right) && (wall(p.right) || p.right + 1 < w && foreign(p.right + 1)));
    left && right
}

fn raw_edge(
    pixel: &impl Fn(usize, usize) -> Option<u32>,
    t: usize,
    edge_y: usize,
    p: &PeriodProfile,
) -> bool {
    (p.left..p.right).all(|x| pixel(x, edge_y).is_some_and(|v| p.color(x, edge_y - t) == Some(v)))
}

/// Propose from independent bilateral raw column runs, or from a real
/// raw top/bottom edge stripe and short in-window exterior samples. No
/// glyphs, word names, hidden background or RGB quantisation are consulted.
pub(crate) fn propose(
    source: &[u32],
    w: usize,
    h: usize,
    y: usize,
    size: usize,
) -> Vec<PeriodProfile> {
    if w < 8
        || size == 0
        || size > 16
        || y.checked_add(size).is_none_or(|b| b > h)
        || w.checked_mul(h) != Some(source.len())
    {
        return vec![];
    }
    let b = y + size;
    let pixel = |x: usize, yy: usize| (x < w && yy < h).then(|| source[yy * w + x]);
    let mut spans: Vec<(usize, PeriodProfile)> = vec![];
    for p in 2..=4 {
        // Most noisy columns fail at the first compared pixel. Materialize
        // complete signatures only for visible repeated raw cycles.
        let mut groups: HashMap<Vec<u32>, Vec<(usize, usize)>> = HashMap::new();
        for (l, r) in runs(w, p, |a, c| {
            (y..b).all(|j| source[j * w + a] == source[j * w + c])
        }) {
            let xs: Vec<_> = (l..l + p).collect();
            if let Some(cols) = sampled(&pixel, &xs, y, b, p).filter(|v| minimal(v, p)) {
                let a = groups.entry(cols).or_default();
                if let Some(last) = a.last_mut().filter(|v| v.1 >= l) {
                    last.1 = last.1.max(r);
                } else {
                    a.push((l, r));
                }
            }
        }
        for (cols, intervals) in groups {
            let mut i = 0;
            while i + 1 < intervals.len() {
                let l = intervals[i].0;
                let mut j = i + 1;
                while j < intervals.len() && intervals[j].1 - l <= MAX_SPAN {
                    j += 1;
                }
                if j > i + 1 {
                    let r = intervals[j - 1].1;
                    let support = intervals[i..j].iter().map(|(l, r)| r - l).sum();
                    spans.push((
                        support,
                        PeriodProfile {
                            period: p,
                            left: l,
                            right: r,
                            cols: cols.clone(),
                            evidence: PeriodEvidence::Bilateral,
                        },
                    ));
                    i = j - 1;
                } else {
                    i += 1;
                }
            }
        }
        for (edge_y, evidence) in [
            (y, PeriodEvidence::WindowTop),
            (b - 1, PeriodEvidence::WindowBottom),
        ] {
            for (l, r) in runs(w, p, |a, c| {
                source[edge_y * w + a] == source[edge_y * w + c]
            }) {
                // Two side samples outside each potential candidate, plus
                // at least 2 cells of minimum supported advance (3 each).
                if r - l < 2 * EDGE + 6 || r - l > MAX_SPAN {
                    continue;
                }
                // A tight window can have two columns on one side and
                // more on the other: enumerate only geometrically available
                // 2..p border columns; verify() will re-learn using the
                // candidate's actual available exterior, never its ink.
                for nl in EDGE..=p {
                    for nr in EDGE..=p {
                        let Some(xs) = inner_samples(l, r, nl, nr) else {
                            continue;
                        };
                        let Some(cols) = sampled(&pixel, &xs, y, b, p).filter(|v| minimal(v, p))
                        else {
                            continue;
                        };
                        let q = PeriodProfile {
                            period: p,
                            left: l,
                            right: r,
                            cols,
                            evidence,
                        };
                        if raw_edge(&pixel, y, edge_y, &q) && foreign_sides(&pixel, w, y, b, &q) {
                            spans.push((r - l, q));
                        }
                    }
                }
            }
        }
    }
    spans.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
    spans.dedup_by(|a, b| a.1 == b.1);
    // Prefer raw bilateral evidence if otherwise identical. Keep top and
    // bottom distinct until scanning; actual glyph mask may obscure one.
    spans.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut occupied = vec![0usize; w];
    spans
        .into_iter()
        .filter_map(|(_, q)| {
            if occupied[q.left..q.right].iter().any(|&n| n >= MAX_OVERLAP) {
                None
            } else {
                occupied[q.left..q.right].iter_mut().for_each(|n| *n += 1);
                Some(q)
            }
        })
        .collect()
}

fn witness_samples(width: usize, area: [usize; 4], q: &PeriodProfile) -> Option<Vec<usize>> {
    let [l, _, r, _] = area;
    let p = q.period;
    match q.evidence {
        PeriodEvidence::Bilateral => {
            if l < 2 * p
                || r.checked_add(2 * p)? > width
                || l - 2 * p < q.left
                || r + 2 * p > q.right
            {
                return None;
            }
            Some((l - 2 * p..l).chain(r..r + 2 * p).collect())
        }
        PeriodEvidence::WindowTop | PeriodEvidence::WindowBottom => {
            let nl = l.checked_sub(q.left)?.min(p);
            let nr = q.right.checked_sub(r)?.min(p);
            if nl < EDGE || nr < EDGE {
                return None;
            }
            inner_samples(q.left, q.right, nl, nr)
        }
    }
}

/// Learn an optional extra shadow row from the identical independent
/// witness geometry; caller must verify the entire expanded profile.
pub(crate) fn extend_bottom(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    area: [usize; 4],
    font_size: usize,
    q: &PeriodProfile,
) -> Option<PeriodProfile> {
    let [l, t, r, b] = area;
    if !(2..=4).contains(&q.period)
        || l >= r
        || r > width
        || b.checked_sub(t)? != font_size.checked_add(1)?
        || q.cols.len() != font_size.checked_mul(q.period)?
    {
        return None;
    }
    let xs = witness_samples(width, area, q)?;
    let mut out = q.clone();
    out.cols.extend(sampled(&pixel, &xs, b - 1, b, q.period)?);
    Some(out)
}

/// Re-prove exact original paper from outside the candidate and independent
/// within-box holdouts. Source glyph/影 masks must come from font+shadow
/// evidence and be checked separately against the exact original source.
/// The predicate is in absolute ORIGINAL coordinates, never a crop offset.
pub(crate) fn verify(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    area: [usize; 4],
    font_size: usize,
    q: &PeriodProfile,
    is_ink_or_shadow: impl Fn(usize, usize) -> bool,
) -> bool {
    let [l, t, r, b] = area;
    let p = q.period;
    if !(2..=4).contains(&p)
        || l >= r
        || t >= b
        || r > width
        || font_size == 0
        || b - t < font_size
        || b - t > font_size.saturating_add(1)
        || q.left > l
        || r > q.right
        || q.right > width
        || q.cols.len() != (b - t) * p
        || !minimal(&q.cols, p)
    {
        return false;
    }
    let Some(xs) = witness_samples(width, area, q) else {
        return false;
    };
    if sampled(&pixel, &xs, t, b, p).as_deref() != Some(&q.cols[..]) {
        return false;
    }
    match q.evidence {
        PeriodEvidence::Bilateral => {
            // Each side contains independent two complete cycles, not
            // samples chosen from a candidate's mask.
            if !(l - 2 * p..l)
                .chain(r..r + 2 * p)
                .all(|x| exact_column(&pixel, q, x, t, b))
            {
                return false;
            }
        }
        PeriodEvidence::WindowTop | PeriodEvidence::WindowBottom => {
            let edge_y = if q.evidence == PeriodEvidence::WindowBottom {
                t + font_size - 1
            } else {
                t
            };
            if !raw_edge(&pixel, t, edge_y, q) || !foreign_sides(&pixel, width, t, b, q) {
                return false;
            }
            // Fixed, separated first/last thirds: every phase of every row
            // needs a real exposed source-paper witness in BOTH holdouts.
            let third = (r - l) / 3;
            if third < p {
                return false;
            }
            for yy in t..b {
                for zone in [l..l + third, r - third..r] {
                    let mut seen = [false; 4];
                    for x in zone {
                        if !is_ink_or_shadow(x, yy) {
                            if pixel(x, yy).is_none_or(|v| q.color(x, yy - t) != Some(v)) {
                                return false;
                            }
                            seen[x % p] = true;
                        }
                    }
                    if !seen[..p].iter().all(|&v| v) {
                        return false;
                    }
                }
            }
        }
    }
    // All source pixels in the proposed writing domain must be present and
    // opaque. Unknown exposed nonpaper is unconditionally rejected.
    (t..b).all(|yy| {
        (l..r).all(|x| {
            pixel(x, yy).is_some_and(|v| is_ink_or_shadow(x, yy) || q.color(x, yy - t) == Some(v))
        })
    })
}

/// The independently witnessed window divider must not merely be cropped
/// text sharing the original field's ink/影. Verify with the same raw colour
/// codes in recognition and before writeback. The two immediate existing
/// exterior columns are checked; remote objects remain outside the write box.
pub(crate) fn boundary_not_ink(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    area: [usize; 4],
    q: &PeriodProfile,
    ink: &[u32],
    shadow: Option<u32>,
) -> bool {
    if q.evidence == PeriodEvidence::Bilateral {
        return true;
    }
    let [l, t, r, b] = area;
    if l >= r || t >= b || q.left > l || r > q.right || q.right > width {
        return false;
    }
    let walls = [q.left.checked_sub(1), (q.right < width).then_some(q.right)];
    walls.into_iter().flatten().all(|x| {
        (t..b).all(|y| pixel(x, y).is_some_and(|v| Some(v) != shadow && !ink.contains(&v)))
    })
}
// A palette alias cannot manufacture a visual wall. Call with a profile
// and pixels using actual opaque RGBA, after separately checking source
// colour codes/absolute phase in verify().
pub(crate) fn visible_boundary(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    area: [usize; 4],
    q: &PeriodProfile,
    ink: &[u32],
    shadow: Option<u32>,
) -> bool {
    if q.evidence == PeriodEvidence::Bilateral {
        return true;
    }
    foreign_sides(&pixel, width, area[1], area[3], q)
        && boundary_not_ink(pixel, width, area, q, ink, shadow)
}
#[cfg(test)]
mod tests {
    use super::*;
    const W: usize = 96;
    const H: usize = 32;
    const Y: usize = 7;
    const SIZE: usize = 12;
    fn paper(p: usize, x: usize, y: usize) -> u32 {
        // Row-varying phase colours, including a diagonal phase shift. This
        // deliberately cannot be represented by one horizontal solid or
        // a hard-coded 2D tile copied from another part of the image.
        let phase = (x + y % p) % p;
        u32::from_le_bytes([
            33 + phase as u8 * 23,
            17 + y as u8 * 3,
            90 + phase as u8 * 7,
            255,
        ])
    }
    fn fixture(
        p: usize,
        domain: Option<(usize, usize)>,
        l: usize,
        r: usize,
    ) -> (Vec<u32>, Vec<u32>, Vec<bool>, [usize; 4]) {
        let mut bg = vec![0; W * H];
        for y in 0..H {
            for x in 0..W {
                bg[y * W + x] = paper(p, x, y);
            }
        }
        if let Some((dl, dr)) = domain {
            // One actual constant-colour foreign border each side. The
            // surrounding image has other periodic background again.
            for y in 2..H - 2 {
                for x in [dl - 1, dr] {
                    bg[y * W + x] = u32::from_le_bytes([7, 22, 44, 255]);
                }
            }
        }
        let mut src = bg.clone();
        let mut mask = vec![false; W * H];
        for y in 0..SIZE - 1 {
            // A sparse true glyph-mask fixture; first row has ink, bottom
            // row is entirely raw paper. Each third retains every phase.
            for x in l..r {
                if (x - l) % 12 == 5 && y % 3 != 2 {
                    mask[(Y + y) * W + x] = true;
                    src[(Y + y) * W + x] = u32::from_le_bytes([200 - y as u8, 220, 240, 255]);
                }
            }
        }
        (bg, src, mask, [l, Y, r, Y + SIZE])
    }
    fn pixel(src: &[u32], x: usize, y: usize) -> Option<u32> {
        if x >= W || y >= H {
            return None;
        }
        let v = src[y * W + x];
        (v.to_le_bytes()[3] == 255).then_some(v)
    }
    fn proofs(src: &[u32], mask: &[bool], area: [usize; 4]) -> Vec<PeriodProfile> {
        propose(src, W, H, area[1], SIZE)
            .into_iter()
            .filter(|q| {
                verify(
                    |x, y| pixel(src, x, y),
                    W,
                    area,
                    SIZE,
                    q,
                    |x, y| mask[y * W + x],
                )
            })
            .collect()
    }
    fn assert_paper(bg: &[u32], area: [usize; 4], q: &PeriodProfile) {
        for y in area[1]..area[3] {
            for x in area[0]..area[2] {
                assert_eq!(q.color(x, y - area[1]), Some(bg[y * W + x]));
            }
        }
    }
    #[test]
    fn bilateral_periods_and_absolute_phase() {
        for p in 2..=4 {
            let (bg, src, mask, area) = fixture(p, None, 27, 65);
            let qs = proofs(&src, &mask, area);
            let q = qs
                .iter()
                .find(|q| q.period == p && q.evidence == PeriodEvidence::Bilateral)
                .unwrap_or_else(|| panic!("failed bilateral p={p}, profiles={qs:?}"));
            assert!(qs.iter().all(|v| v.period == p));
            assert_paper(&bg, area, q);
        }
    }
    #[test]
    fn tight_two_columns_each_side_bottom_edge() {
        // Absolute phases from sides are x=18,19 and 68,69: all four
        // covered once; neither side supplies even one entire period.
        let (bg, src, mask, area) = fixture(4, Some((18, 70)), 20, 68);
        let qs = proofs(&src, &mask, area);
        let q = qs
            .iter()
            .find(|q| q.period == 4 && q.evidence == PeriodEvidence::WindowBottom)
            .unwrap_or_else(|| panic!("tight boundary failed: {qs:?}"));
        assert_eq!((q.left, q.right), (18, 70));
        assert_paper(&bg, area, q);
    }
    #[test]
    fn one_pixel_wall_and_asymmetric_available_samples() {
        // First/last two domain columns alone omit phases 1 and 2.
        // The actual field leaves five raw columns each side.
        let (bg, src, mask, area) = fixture(4, Some((13, 71)), 18, 66);
        let qs = proofs(&src, &mask, area);
        let q = qs
            .iter()
            .find(|q| q.period == 4 && q.evidence == PeriodEvidence::WindowBottom)
            .unwrap_or_else(|| panic!("wider tight boundary failed: {qs:?}"));
        assert_eq!((q.left, q.right), (13, 71));
        assert_paper(&bg, area, q);
    }
    #[test]
    fn exact_model_rejects_visible_contamination_wrong_phase_and_transparency() {
        let (_, src, mask, area) = fixture(4, Some((18, 70)), 20, 68);
        let q = proofs(&src, &mask, area)
            .into_iter()
            .find(|q| q.evidence == PeriodEvidence::WindowBottom)
            .unwrap();
        let valid = |src: &[u32], m: &[bool], q: &PeriodProfile| {
            verify(
                |x, y| pixel(src, x, y),
                W,
                area,
                SIZE,
                q,
                |x, y| m[y * W + x],
            )
        };
        assert!(valid(&src, &mask, &q));
        let mut bad = src.clone();
        bad[(Y + 2) * W + area[0] + 1] ^= 0x11;
        assert!(!mask[(Y + 2) * W + area[0] + 1]);
        assert!(!valid(&bad, &mask, &q));
        let mut bad = src.clone();
        bad[(Y + 2) * W + 18] &= 0x00ff_ffff;
        assert!(!valid(&bad, &mask, &q));
        let mut bad = src.clone();
        let i = mask.iter().position(|m| *m).unwrap();
        bad[i] &= 0x00ff_ffff;
        assert!(!valid(&bad, &mask, &q));
        let mut wrong = q.clone();
        for row in wrong.cols.chunks_exact_mut(4) {
            row.rotate_left(1);
        }
        assert!(!valid(&src, &mask, &wrong));
        // Holdout exposure missing for one complete row/phase in one zone,
        // even though outside samples and every visible pixel still match.
        let mut absent = mask.clone();
        for x in area[0]..area[0] + (area[2] - area[0]) / 3 {
            if x % 4 == 0 {
                absent[(Y + 3) * W + x] = true;
            }
        }
        assert!(!valid(&src, &absent, &q));
        // Structural boundary ceases to be foreign; matching one local
        // mask/side profile cannot silently imply an independent window.
        let mut bad = src.clone();
        bad[(Y + 3) * W + 17] = paper(4, 17, Y + 3);
        assert!(!valid(&bad, &mask, &q));
    }
    #[test]
    fn extra_shadow_row_uses_same_witnesses() {
        let (bg, src, mask, area) = fixture(3, None, 26, 62);
        let q = proofs(&src, &mask, area)
            .into_iter()
            .find(|q| q.period == 3 && q.evidence == PeriodEvidence::Bilateral)
            .unwrap();
        let expanded = [area[0], area[1], area[2], area[3] + 1];
        let x = extend_bottom(|x, y| pixel(&src, x, y), W, expanded, SIZE, &q).unwrap();
        assert_paper(&bg, expanded, &x);
        assert!(verify(
            |x, y| pixel(&src, x, y),
            W,
            expanded,
            SIZE,
            &x,
            |x, y| mask[y * W + x]
        ));
        let mut bad = src.clone();
        bad[area[3] * W + area[2] + 1] ^= 1;
        assert!(extend_bottom(|x, y| pixel(&bad, x, y), W, expanded, SIZE, &q).is_none());
    }
    #[test]
    fn window_edge_cannot_share_ink_or_shadow() {
        let (_, src, mask, area) = fixture(4, Some((18, 70)), 20, 68);
        let q = proofs(&src, &mask, area)
            .into_iter()
            .find(|q| q.evidence == PeriodEvidence::WindowBottom)
            .unwrap();
        let wall = src[Y * W + 17];
        let fg: Vec<_> = src
            .iter()
            .zip(&mask)
            .filter_map(|(&c, &b)| b.then_some(c))
            .collect();
        let px = |x, y| pixel(&src, x, y);
        assert!(boundary_not_ink(px, W, area, &q, &fg, None));
        assert!(!boundary_not_ink(px, W, area, &q, &[wall], None));
        assert!(!boundary_not_ink(px, W, area, &q, &fg, Some(wall)));
    }
    #[test]
    fn no_redundant_minimal_period_and_per_column_budget() {
        let (_, src, _, area) = fixture(2, None, 27, 65);
        assert!(
            propose(&src, W, H, area[1], SIZE)
                .iter()
                .all(|q| q.period != 4)
        );
        assert!(propose(&vec![77; W * H], W, H, Y, SIZE).is_empty());
        let (w, h) = (1024, 32);
        // Controlled overlapping repeated-column patterns, not a game.
        let noisy: Vec<_> = (0..w * h).map(|i| ((i % w) % 512 / 2) as u32).collect();
        let p = propose(&noisy, w, h, 3, 12);
        let mut count = vec![0usize; w];
        for q in p {
            for c in &mut count[q.left..q.right] {
                *c += 1;
            }
        }
        assert!(count.iter().all(|&c| c <= MAX_OVERLAP));
    }
}
