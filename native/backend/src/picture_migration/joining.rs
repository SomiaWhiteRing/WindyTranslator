//! Resolve competing *observed* glyphs into physically ordered rows. No text
//! model or word list is involved. Keep ties so that an uncertain reading
//! can block its statement without hiding independently witnessed neighbours.

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Interval {
    left: i32,
    right: i32,
    area: u32,
    anchor: bool,
}
#[derive(Debug, PartialEq, Eq)]
struct Chosen {
    index: usize,
    /// Another optimal, incompatible segmentation covers this interval.
    /// A spelling must never be exported solely by breaking that tie.
    contested: bool,
}
fn score(h: Interval) -> u64 {
    u64::from(h.area).pow(2) + 15 * u64::from(h.anchor)
}
fn select_disjoint(hits: &[Interval]) -> Vec<Chosen> {
    let mut ids: Vec<_> = (0..hits.len())
        .filter(|&i| hits[i].right > hits[i].left && hits[i].area > 0)
        .collect();
    ids.sort_by_key(|&i| (hits[i].right, hits[i].left, i));
    let len = ids.len();
    let mut left_dp = vec![0u64; len + 1];
    let mut left_of = vec![0usize; len];
    for (k, &i) in ids.iter().enumerate() {
        let h = hits[i];
        let j = ids[..k].partition_point(|&i| hits[i].right <= h.left);
        left_of[k] = j;
        left_dp[k + 1] = left_dp[k].max(left_dp[j] + score(h));
    }
    let mut selected = Vec::new();
    let mut k = len;
    while k > 0 {
        let j = k - 1;
        if left_dp[k] > left_dp[j] {
            selected.push(ids[j]);
            k = left_of[j];
        } else {
            k = j
        }
    }
    selected.reverse();
    // Find *all* optimal intervals without enumerating optimal segmentations.
    // An equal-scoring alternative only taints the overlapping chosen span.
    let mut starts = ids.clone();
    starts.sort_by_key(|&i| (hits[i].left, hits[i].right, i));
    let mut right_dp = vec![0u64; len + 1];
    for i in (0..len).rev() {
        let h = hits[starts[i]];
        let next = starts.partition_point(|&j| hits[j].left < h.right);
        right_dp[i] = right_dp[i + 1].max(score(h) + right_dp[next]);
    }
    let mut chosen_flags = vec![false; hits.len()];
    for &id in &selected {
        chosen_flags[id] = true;
    }
    let mut disputed = vec![false; selected.len()];
    for (k, &i) in ids.iter().enumerate() {
        if chosen_flags[i] {
            continue;
        }
        let h = hits[i];
        let right_of = starts.partition_point(|&j| hits[j].left < h.right);
        if left_dp[left_of[k]] + score(h) + right_dp[right_of] != left_dp[len] {
            continue;
        }
        let start = selected.partition_point(|&j| hits[j].right <= h.left);
        for pos in start..selected.len() {
            let other = hits[selected[pos]];
            if other.left >= h.right {
                break;
            }
            disputed[pos] = true;
        }
    }
    selected
        .into_iter()
        .zip(disputed)
        .map(|(index, contested)| Chosen { index, contested })
        .collect()
}

/// Project a source face variant to its measurable origin, advance and weight;
/// there is no canonical spelling without the observed mask and the rival
/// variants from the same source pixels. This DP retains the index of every
/// equal best spelling at each position, not just one arbitrary reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    ch: char,
    face: u8,
    bold: bool,
    bearing: i32,
    advance: i32,
}
#[derive(Debug, PartialEq, Eq)]
struct Path {
    primary: Vec<usize>,
    rivals: Vec<Vec<usize>>,
}
fn transition(left: i32, right: i32, prev: Reading, next: Reading) -> i64 {
    let gap = i64::from(right) - i64::from(next.bearing) - i64::from(left)
        + i64::from(prev.bearing)
        - i64::from(prev.advance);
    gap.abs().min(6) + 2 * i64::from(prev.face != next.face) + 4 * i64::from(prev.bold != next.bold)
}
fn best_readings(seq: &[(i32, Vec<Reading>)]) -> Option<Path> {
    if seq.is_empty() || seq.iter().any(|(_, r)| r.is_empty()) {
        return None;
    }
    let mut costs: Vec<Vec<i64>> = Vec::with_capacity(seq.len());
    let mut prev: Vec<Vec<usize>> = Vec::with_capacity(seq.len());
    costs.push(vec![0; seq[0].1.len()]);
    prev.push(vec![]);
    for i in 1..seq.len() {
        let (x, ref a) = seq[i - 1];
        let (y, ref b) = seq[i];
        let mut local = Vec::with_capacity(b.len());
        let mut from = Vec::with_capacity(b.len());
        for &v in b {
            let (c, j) = a
                .iter()
                .enumerate()
                .map(|(j, &p)| (costs[i - 1][j] + transition(x, y, p, v), j))
                .min()?;
            local.push(c);
            from.push(j);
        }
        costs.push(local);
        prev.push(from);
    }
    let last = seq.len() - 1;
    let (&min_cost, mut index) = costs[last].iter().enumerate().map(|(j, c)| (c, j)).min()?;
    let mut primary = vec![0; seq.len()];
    for i in (0..=last).rev() {
        primary[i] = index;
        if i > 0 {
            index = prev[i][index];
        }
    }
    let mut rivals: Vec<Vec<usize>> = vec![vec![]; seq.len()];
    let mut tails = vec![0i64; seq[last].1.len()];
    for i in (0..=last).rev() {
        rivals[i] = (0..tails.len())
            .filter(|&j| costs[i][j] + tails[j] == min_cost)
            .collect();
        if i > 0 {
            let (x, ref a) = seq[i - 1];
            let (y, ref b) = seq[i];
            tails = a
                .iter()
                .map(|&p| {
                    b.iter()
                        .enumerate()
                        .map(|(k, &v)| tails[k] + transition(x, y, p, v))
                        .min()
                        .unwrap()
                })
                .collect();
        }
    }
    Some(Path { primary, rivals })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detailed_observation_beats_intersecting_fragments() {
        let h = |l, r, a| Interval {
            left: l,
            right: r,
            area: a,
            anchor: true,
        };
        assert_eq!(
            select_disjoint(&[h(1, 5, 9), h(1, 3, 4), h(3, 5, 5), h(5, 8, 6)]),
            vec![
                Chosen {
                    index: 0,
                    contested: false
                },
                Chosen {
                    index: 3,
                    contested: false
                }
            ]
        );
    }
    #[test]
    fn ties_mark_only_the_affected_span_never_a_nearby_option() {
        let h = |l, r| Interval {
            left: l,
            right: r,
            area: 5,
            anchor: true,
        };
        let s = select_disjoint(&[h(0, 4), h(1, 5), h(12, 16)]);
        assert_eq!(
            s,
            vec![
                Chosen {
                    index: 0,
                    contested: true
                },
                Chosen {
                    index: 2,
                    contested: false
                }
            ]
        );
    }
    #[test]
    fn selected_face_bearing_and_advance_use_the_following_observation() {
        let v = |ch, face, advance| Reading {
            ch,
            face,
            bold: false,
            bearing: 0,
            advance,
        };
        let seq = vec![
            (2, vec![v('A', 0, 4), v('Ａ', 1, 8)]),
            (10, vec![v('字', 1, 8)]),
        ];
        assert_eq!(
            best_readings(&seq),
            Some(Path {
                primary: vec![1, 0],
                rivals: vec![vec![1], vec![0]]
            })
        );
    }
    #[test]
    fn identical_ink_spacing_and_face_do_not_decide_zero_vs_letter() {
        let v = |ch| Reading {
            ch,
            face: 0,
            bold: false,
            bearing: 0,
            advance: 6,
        };
        let seq = vec![(12, vec![v('０'), v('Ｏ')]), (18, vec![v('字')])];
        assert_eq!(
            best_readings(&seq).unwrap().rivals,
            vec![vec![0, 1], vec![0]]
        );
    }
}

use super::types::{
    GlyphHit, GlyphShape, GlyphVariant, Letter, Line, Rect, ScanImage, VariantKind,
};
use anyhow::{ensure, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

fn strong_letter(h: &GlyphHit) -> bool {
    h.shape.anchor
}
fn ambiguous_spelling(
    chars: &BTreeSet<char>,
    before: Option<char>,
    after: Option<char>,
) -> Option<char> {
    if chars.len() == 1 {
        return chars.first().copied();
    }
    let numeric = |c: char| c.is_ascii_digit() || ('０'..='９').contains(&c);
    let latin = |c: char| {
        c.is_ascii_alphabetic() || ('Ａ'..='Ｚ').contains(&c) || ('ａ'..='ｚ').contains(&c)
    };
    if chars.iter().all(|c| "０0OＯΟО".contains(*c)) {
        let d = before.is_some_and(numeric) && after.is_some_and(numeric)
            || before.is_some_and(|c| "+＋-－".contains(c)) && after.is_some_and(numeric);
        let a = before.is_some_and(latin) && after.is_some_and(latin);
        let keep = chars
            .iter()
            .copied()
            .filter(|c| (d && numeric(*c)) || (a && matches!(c, 'O' | 'Ｏ')))
            .collect::<Vec<_>>();
        if keep.len() == 1 {
            return Some(keep[0]);
        }
    }
    None
}
// Only an opted-in bounded source-frame test records actual reading rivals.
// No alternative reading is recomputed for the sake of the trace.
#[cfg(test)]
thread_local! {
    static READING_RIVALS_TRACE:std::cell::RefCell<Option<(Vec<serde_json::Value>,bool)>>=const{std::cell::RefCell::new(None)};
}
#[cfg(test)]
pub(super) fn start_reading_rivals_trace(enabled: bool) {
    READING_RIVALS_TRACE.with(|q| *q.borrow_mut() = enabled.then(|| (Vec::new(), false)));
}
#[cfg(test)]
pub(super) fn take_reading_rivals_trace() -> Option<serde_json::Value> {
    READING_RIVALS_TRACE.with(|q|q.borrow_mut().take().map(|(records,truncated)|serde_json::json!({"records":records,"truncated":truncated,"max_records":4096})))
}
#[cfg(test)]
fn trace_reading_rivals(h: &GlyphHit, contested: bool, chosen: usize, rivals: &[usize]) {
    READING_RIVALS_TRACE.with(|q|{
        let mut prior=q.borrow_mut();let Some((records,truncated))=prior.as_mut()else{return};
        if records.len()>=4096{*truncated=true;return}
        let v=|v:&GlyphVariant|serde_json::json!({"ch":v.ch,"face":v.face,"bearing":v.bearing,"advance":v.advance,"bold":v.bold,"kind":v.kind,"cropped_bottom":v.cropped_bottom,"missing_column":v.missing_column});
        records.push(serde_json::json!({"left":h.left,"right":h.right,"top":h.top,"baseline":h.baseline,"line_size":h.line_size,
            "height":h.shape.height,"columns":h.shape.columns,"area":h.shape.area,"contested":contested,
            "selected":v(&h.shape.variants[chosen]),"actual_best_rivals":rivals.iter().map(|&i|v(&h.shape.variants[i])).collect::<Vec<_>>() }));
    });
}

fn resolve(part: &[(GlyphHit, bool)]) -> Option<Vec<Letter>> {
    let seq: Vec<_> = part
        .iter()
        .map(|(h, _)| {
            (
                h.left as i32,
                h.shape
                    .variants
                    .iter()
                    .map(|v| Reading {
                        ch: v.ch,
                        face: v.face,
                        bold: v.bold,
                        bearing: i32::from(v.bearing),
                        advance: i32::from(v.advance),
                    })
                    .collect(),
            )
        })
        .collect();
    let p = best_readings(&seq)?;
    let set: Vec<BTreeSet<_>> = p
        .rivals
        .iter()
        .enumerate()
        .map(|(i, r)| r.iter().map(|&j| seq[i].1[j].ch).collect())
        .collect();
    let unamb = |i: usize| {
        set.get(i)
            .and_then(|s| (s.len() == 1).then(|| *s.first().unwrap()))
    };
    let mut letters = Vec::with_capacity(part.len());
    for (i, (h, contested)) in part.iter().enumerate() {
        let picked = ambiguous_spelling(&set[i], i.checked_sub(1).and_then(unamb), unamb(i + 1));
        let v = picked
            .and_then(|c| p.rivals[i].iter().copied().find(|&j| seq[i].1[j].ch == c))
            .unwrap_or(p.primary[i]);
        #[cfg(test)]
        if *contested || set[i].len() != 1 {
            trace_reading_rivals(h, *contested, v, &p.rivals[i]);
        }
        letters.push(Letter {
            hit: h.clone(),
            variant: Some(h.shape.variants[v].clone()),
            dy: h.top - h.baseline,
            // A Latin or numeric neighbour gives a useful review spelling,
            // not another observed pixel: W0RD and WORD can use precisely
            // the same face, advances and ink. Never publish that guess.
            unresolved: *contested || set[i].len() != 1,
        });
    }
    Some(letters)
}
#[cfg(test)]
mod literal_ambiguity {
    use super::*;
    fn observation(x: usize, chars: &[char]) -> (GlyphHit, bool) {
        let variants = chars
            .iter()
            .map(|&ch| GlyphVariant {
                face: 0,
                ch,
                bearing: 0,
                advance: 8,
                bold: false,
                cropped_bottom: vec![],
                missing_column: 0,
                kind: VariantKind::Exact,
            })
            .collect();
        (
            GlyphHit {
                top: 0,
                baseline: 0,
                line_size: 8,
                left: x,
                right: x + 4,
                shape: Arc::new(GlyphShape {
                    height: 8,
                    columns: vec![14, 81, 72, 46],
                    variants,
                    area: 12,
                    anchor: true,
                    clipped: false,
                }),
                planes: vec![],
            },
            false,
        )
    }
    #[test]
    fn alphabetic_and_decimal_neighbors_cannot_disambiguate_an_identical_raw_cell() {
        for context in [['W', 'R'], ['1', '2']] {
            let sequence = [
                observation(0, &context[..1]),
                observation(8, &['0', 'O']),
                observation(16, &context[1..]),
            ];
            start_reading_rivals_trace(true);
            let letters = resolve(&sequence).unwrap();
            let receipt = take_reading_rivals_trace().unwrap();
            let rs = receipt["records"].as_array().unwrap();
            assert_eq!(rs.len(), 1);
            assert_eq!(rs[0]["left"], 8);
            assert_eq!(rs[0]["contested"], false);
            let raw = rs[0]["actual_best_rivals"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["ch"].as_str().unwrap())
                .collect::<BTreeSet<_>>();
            assert_eq!(raw, BTreeSet::from(["0", "O"]));
            assert_eq!(receipt["truncated"], false);
            assert!(take_reading_rivals_trace().is_none());
            assert!(letters[1].unresolved);
            assert!(!letters[0].unresolved && !letters[2].unresolved);
            assert_eq!(
                letters[1].ch(),
                Some(if context[0] == 'W' { 'O' } else { '0' })
            );
        }
    }
}
fn index_or_rgba(im: &ScanImage, x: usize, y: usize) -> u64 {
    let i = y * im.width + x;
    im.indices.as_ref().map_or_else(
        || u64::from(u32::from_le_bytes(im.rgba[i])),
        |v| u64::from(v[i]),
    )
}
fn visible_codepoint(ch: char) -> bool {
    ('ぁ'..='ヺ').contains(&ch) || ('㐀'..='鿿').contains(&ch) || ('ｦ'..='ﾝ').contains(&ch)
}
fn space(x: i32, gap: i32, top: i32, size: u8, face: u8, ch: char) -> Option<Letter> {
    if x < 0 || gap <= 0 || gap > i32::from(i16::MAX) {
        return None;
    }
    let variant = GlyphVariant {
        face,
        ch,
        bearing: 0,
        advance: gap as i16,
        bold: false,
        cropped_bottom: Vec::new(),
        missing_column: 0,
        kind: VariantKind::Exact,
    };
    let shape = GlyphShape {
        height: size,
        columns: vec![],
        variants: vec![variant.clone()],
        area: 0,
        anchor: false,
        clipped: false,
    };
    Some(Letter {
        hit: GlyphHit {
            top,
            baseline: top,
            line_size: size,
            left: x as usize,
            right: x as usize,
            shape: Arc::new(shape),
            planes: Vec::new(),
        },
        variant: Some(variant),
        dy: 0,
        unresolved: false,
    })
}
/// Return the *measured source columns* of a physical divider, not the
/// edges of the glyphs that happen to be on either side. The glyph's
/// full nominal advance and its real cast still belong to its own side
/// of the divider. Truncating the proof at tight primary ink would discard
/// a legitimate external cast before the paper solver can inspect it.
fn vertical_rail(
    im: &ScanImage,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
) -> Option<(usize, usize)> {
    if right <= left + 2 || top >= bottom || bottom > im.height || right > im.width {
        return None;
    }
    let mut rails = (left + 1..right - 1).filter(|&x| {
        let col = index_or_rgba(im, x, top);
        (top..bottom).all(|y| index_or_rgba(im, x, y) == col)
            && (top..bottom).all(|y| index_or_rgba(im, x - 1, y) != col)
            && (top..bottom).all(|y| index_or_rgba(im, x + 1, y) != col)
    });
    let first = rails.next()?;
    let last = rails.last().unwrap_or(first);
    Some((first, last + 1))
}
/// A low score cannot make an alternative spelling impossible. Check for
/// a contiguous competing sequence that accounts for exactly the same ink
/// as the winner and whose measured advance and face actually connect.
fn decomposable(h: &GlyphHit, all: &[GlyphHit]) -> bool {
    if h.shape.width() < 3 {
        return false;
    }
    let options: Vec<_> = all
        .iter()
        .filter(|a| {
            h.left <= a.left
                && a.right <= h.right
                && (a.left > h.left || a.right < h.right)
                && a.shape.height == h.shape.height
                && a.top == h.top
                && a.shape.columns == h.shape.columns[a.left - h.left..a.right - h.left]
        })
        .collect();
    if options.len() < 2 {
        return false;
    }
    let mut reachable: BTreeSet<(usize, i32, u8, bool)> = BTreeSet::new();
    for a in options {
        let start = a.left - h.left;
        for v in &a.shape.variants {
            let origin = a.left as i32 - i32::from(v.bearing);
            let previous = reachable.iter().any(|&(r, end, face, bold)| {
                r <= a.left
                    && h.shape.columns[r - h.left..start].iter().all(|&x| x == 0)
                    && face == v.face
                    && bold == v.bold
                    && origin == end
            });
            if !previous && (a.left != h.left || !a.shape.anchor) {
                continue;
            }
            if previous && a.right == h.right {
                return true;
            }
            reachable.insert((a.right, origin + i32::from(v.advance), v.face, v.bold));
        }
    }
    false
}
fn by_baseline(im: &ScanImage, hits: &[GlyphHit]) -> Result<BTreeMap<(i32, u8), Vec<GlyphHit>>> {
    let mut rows: BTreeMap<(i32, u8), Vec<GlyphHit>> = BTreeMap::new();
    for h in hits {
        // Reject malformed scanner evidence, do not truncate masks or coerce
        // invalid input into a glyph-looking rectangle.
        let s = &h.shape;
        ensure!(
            h.left < h.right
                && h.right <= im.width
                && h.top < i32::try_from(im.height).unwrap_or(i32::MAX)
                && h.top >= -16
                && h.right - h.left == s.width()
                && (1..=16).contains(&s.height)
                && !s.variants.is_empty()
                && s.variants.iter().all(|v| v.advance > 0),
            "invalid glyph observation"
        );
        let mut allowed = 0u16;
        for dy in 0..usize::from(s.height) {
            let y = i64::from(h.top) + dy as i64;
            if y >= 0 && y < im.height as i64 {
                allowed |= 1u16 << dy;
            }
        }
        if s.columns.iter().any(|&col| col & !allowed != 0) {
            continue;
        }
        ensure!(
            (1..=16).contains(&h.line_size),
            "invalid nominal glyph size"
        );
        rows.entry((h.baseline, h.line_size))
            .or_default()
            .push(h.clone());
    }
    for row in rows.values_mut() {
        row.sort_by(|a, b| {
            (a.left, a.right, a.top, &a.shape.columns).cmp(&(
                b.left,
                b.right,
                b.top,
                &b.shape.columns,
            ))
        });
        let mut unique: Vec<GlyphHit> = Vec::with_capacity(row.len());
        for h in row.drain(..) {
            if let Some(prev) = unique.last_mut().filter(|p| {
                p.left == h.left
                    && p.right == h.right
                    && p.top == h.top
                    && p.shape.columns == h.shape.columns
            }) {
                let shape = Arc::make_mut(&mut prev.shape);
                shape.variants.extend(h.shape.variants.iter().cloned());
                shape.variants.sort();
                shape.variants.dedup();
                shape.anchor |= h.shape.anchor;
                shape.clipped &= h.shape.clipped;
                prev.planes.extend(h.planes);
                prev.planes.sort();
                prev.planes.dedup();
            } else {
                unique.push(h);
            }
        }
        *row = unique;
    }
    Ok(rows)
}
fn gap_min(prev: &GlyphHit, next: &GlyphHit) -> i64 {
    let dx = next.left as i64 - prev.left as i64;
    next.shape
        .variants
        .iter()
        .flat_map(|v| {
            prev.shape.variants.iter().map(move |p| {
                (dx - i64::from(v.bearing) + i64::from(p.bearing) - i64::from(p.advance)).abs()
            })
        })
        .min()
        .unwrap_or(i64::MAX)
}
fn glyph_ink_at(h: &GlyphHit, x: usize, y: usize) -> bool {
    x >= h.left
        && x < h.right
        && (y as i64) >= i64::from(h.top)
        && (y as i64) - i64::from(h.top) < i64::from(h.shape.height)
        && (h.shape.columns[x - h.left] & (1u16 << ((y as i64) - i64::from(h.top)))) != 0
}
fn side_ink(im: &ScanImage, a: &GlyphHit, b: &GlyphHit, top: usize, sz: usize) -> Option<Rect> {
    let (l, r) = (a.right, b.left);
    if r <= l || top + sz > im.height {
        return None;
    }
    let mut marks = Vec::new();
    let mut rows = BTreeSet::new();
    let mut cols = BTreeSet::new();
    for y in top..top + sz {
        let inks: BTreeSet<_> = (a.left..a.right)
            .filter(|&x| glyph_ink_at(a, x, y))
            .map(|x| index_or_rgba(im, x, y))
            .collect();
        let common: BTreeSet<_> = (b.left..b.right)
            .filter(|&x| glyph_ink_at(b, x, y))
            .map(|x| index_or_rgba(im, x, y))
            .filter(|c| inks.contains(c))
            .collect();
        for x in l..r {
            if common.contains(&index_or_rgba(im, x, y)) {
                marks.push((x, y));
                rows.insert(y);
                cols.insert(x);
            }
        }
    }
    if marks.len() < 8 || rows.len() < 4 || cols.len() < 3 {
        return None;
    }
    Some(Rect::new(
        *cols.first()?,
        *rows.first()?,
        cols.last()? + 1,
        rows.last()? + 1,
    ))
}
fn make_line(
    im: &ScanImage,
    part: &[(GlyphHit, bool)],
    top: i32,
    size: u8,
    begin: usize,
    end: Option<usize>,
) -> Option<Line> {
    let first = part.first()?;
    let letters = resolve(part)?;
    let mut out = vec![letters[0].clone()];
    let mut unread = Vec::new();
    for pair in letters.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let gap = b.origin() - a.end();
        // Complete originals with a physically witnessed gap keep that space.
        // Unknown foreground is evidence of an unresolved cell, not a delimiter.
        if gap >= i32::from(size) / 3 {
            if let Some(rect) = side_ink(im, &a.hit, &b.hit, top.max(0) as usize, usize::from(size))
            {
                unread.push(rect);
            } else if !a.ch()?.is_whitespace() && !b.ch()?.is_whitespace() {
                let c = if gap <= i32::from(size) / 2 {
                    ' '
                } else {
                    '　'
                };
                if let Some(v) = space(a.end(), gap, top, size, first.0.shape.variants[0].face, c) {
                    out.push(v);
                }
            }
        }
        out.push(b.clone());
    }
    Some(Line {
        top,
        size,
        letters: out,
        column_start: begin,
        column_end: end,
        strip: false,
        unread,
    })
}
fn stepped(lines: Vec<Line>) -> Vec<Line> {
    let mut ordered = lines;
    ordered.sort_by_key(|l| (l.rect().map(|r| r.left), l.top));
    let mut out: Vec<Line> = Vec::new();
    'line: for mut line in ordered {
        for prev in &mut out {
            if prev.size != line.size
                || prev.column_end.is_some()
                || line.column_start != 0
                || line.column_end.is_some()
            {
                continue;
            }
            let Some(last) = prev.letters.last() else {
                continue;
            };
            let Some(first) = line.letters.first() else {
                continue;
            };
            if last.hit.top.abs_diff(first.hit.top) != 1 {
                continue;
            }
            let right = last.hit.right;
            let common = line
                .letters
                .iter()
                .take_while(|c| c.hit.right <= right)
                .count();
            if common >= line.letters.len() || common > prev.letters.len() {
                continue;
            }
            let next = &line.letters[common];
            let overlaps = prev
                .letters
                .iter()
                .skip(prev.letters.len() - common)
                .zip(line.letters.iter())
                .all(|(a, b)| {
                    !a.hit.shape.anchor && a.hit.left == b.hit.left && a.hit.right == b.hit.right
                });
            if !overlaps
                || next.hit.left < right
                || next.hit.left - right > usize::from(line.size) / 2
            {
                continue;
            }
            if common == 0
                && next.origin().abs_diff(last.end()) > 1
                && !prev
                    .letters
                    .iter()
                    .chain(line.letters.iter())
                    .all(|c| c.variant.as_ref().is_some_and(|v| v.bold))
            {
                continue;
            }
            let min_top = prev.top.min(line.top);
            let max_bottom = prev.rect().unwrap().bottom.max(line.rect().unwrap().bottom) as i64;
            if max_bottom - i64::from(min_top) > i64::from(line.size) + 2 {
                continue;
            }
            prev.letters.extend(line.letters.drain(common..));
            prev.top = min_top;
            for c in &mut prev.letters {
                c.dy = c.hit.top - min_top;
            }
            prev.unread.extend(line.unread);
            continue 'line;
        }
        out.push(line);
    }
    out
}
/// Identify an independently bounded *graphic*, not an arbitrary missing
/// source glyph. In a bracketed exact cell require exposed solid paper on
/// all four sides, no protrusion and independent graphic colour evidence.
fn enclosed_art(
    im: &ScanImage,
    a: &Letter,
    b: &Letter,
    top: i32,
    size: u8,
    cat: &super::glyph::GlyphCatalog,
) -> Option<Letter> {
    if !matches!((a.ch()?, b.ch()?), ('(', ')') | ('（', '）'))
        || a.unresolved
        || b.unresolved
        || top < 0
    {
        return None;
    }
    let l = usize::try_from(a.end()).ok()?;
    let r = usize::try_from(b.origin()).ok()?;
    let h = usize::from(size);
    let y = top as usize;
    if r <= l || r - l != h || h < 8 || r > im.width || y + h > im.height {
        return None;
    }
    let bg = index_or_rgba(im, l, y);
    if !(l..r).all(|x| index_or_rgba(im, x, y) == bg && index_or_rgba(im, x, y + h - 1) == bg)
        || !(y..y + h)
            .all(|yy| index_or_rgba(im, l, yy) == bg && index_or_rgba(im, r - 1, yy) == bg)
    {
        return None;
    }
    // Exposed padding inside the slot does not prove a picture fits if a
    // protruding source stroke or adjacent graphic continues immediately
    // outside its horizontal sides. Never clip it into a movable token.
    if [y.checked_sub(1), (y + h < im.height).then_some(y + h)]
        .into_iter()
        .flatten()
        .any(|yy| (l..r).any(|xx| index_or_rgba(im, xx, yy) != bg))
    {
        return None;
    }
    let pen = a.hit.left..a.hit.right;
    let mut glyph_ink = BTreeSet::new();
    for x in pen.chain(b.hit.left..b.hit.right) {
        for yy in y..y + h {
            if glyph_ink_at(&a.hit, x, yy) || glyph_ink_at(&b.hit, x, yy) {
                glyph_ink.insert(index_or_rgba(im, x, yy));
            }
        }
    }
    let mut colors = BTreeSet::new();
    let mut rows_by_color = BTreeMap::<u64, BTreeSet<usize>>::new();
    let mut by_row = vec![BTreeSet::new(); h];
    let mut cols = vec![0u16; h];
    for dx in 0..h {
        for dy in 0..h {
            let c = index_or_rgba(im, l + dx, y + dy);
            if c != bg {
                colors.insert(c);
                rows_by_color.entry(c).or_default().insert(dy);
                by_row[dy].insert(c);
                cols[dx] |= 1 << dy;
            }
        }
    }
    if colors.len() < 2 || !colors.iter().any(|c| !glyph_ink.contains(c)) {
        return None;
    }
    let start = cols.iter().position(|v| *v != 0)?;
    let end = cols.iter().rposition(|v| *v != 0)? + 1;
    let tight = &cols[start..end];
    let area = cols.iter().map(|x| x.count_ones() as usize).sum::<usize>();
    let union = tight.iter().fold(0u16, |u, c| u | *c);
    let used_rows = 16 - union.leading_zeros() - union.trailing_zeros();
    let symmetric = tight.iter().eq(tight.iter().rev());
    // True independently coloured illustrations need not be mirror images.
    // A per-row text gradient, one damaged pixel or a changed glyph colour
    // is insufficient: two foreign inks must recur on separate rows and
    // actually appear together horizontally on an observed scanline.
    let independent = rows_by_color
        .iter()
        .filter(|(c, ys)| !glyph_ink.contains(c) && ys.len() >= 2)
        .map(|(c, _)| *c)
        .collect::<BTreeSet<_>>();
    let graphic = independent.len() >= 2
        && by_row
            .iter()
            .any(|s| s.intersection(&independent).count() >= 2);
    let face = a.variant.as_ref()?.face;
    let plausible_letter = cat.cells.iter().any(|c| {
        c.face == face
            && c.height == h
            && c.columns.len() == h
            && cols
                .iter()
                .zip(&c.columns)
                .all(|(&v, &original)| v & !original == 0)
            && 2 * area
                >= c.columns
                    .iter()
                    .map(|v| v.count_ones() as usize)
                    .sum::<usize>()
    });
    if tight.len() < 3
        || used_rows < 3
        || 2 * area < tight.len() * used_rows as usize
        || !(symmetric || graphic)
        || plausible_letter
        || !cat.exact_shapes(size, tight).is_empty()
        || cat.measured_cell(size, tight, size).is_some()
    {
        return None;
    }
    let v = GlyphVariant {
        face: a.variant.as_ref()?.face,
        ch: super::fields::INLINE,
        bearing: 0,
        advance: h as i16,
        bold: false,
        cropped_bottom: vec![],
        missing_column: 0,
        kind: VariantKind::Exact,
    };
    let hit = GlyphHit {
        top,
        baseline: top,
        line_size: size,
        left: l,
        right: r,
        shape: Arc::new(GlyphShape {
            height: size,
            columns: cols,
            area,
            anchor: false,
            clipped: false,
            variants: vec![v.clone()],
        }),
        planes: vec![],
    };
    Some(Letter {
        hit,
        variant: Some(v),
        dy: 0,
        unresolved: false,
    })
}
struct InitialLayer {
    left: usize,
    width: usize,
    face: u8,
    layer: Vec<u8>,
    shade: u64,
}
/// Independent ink, cast and flat paper for an already occupied single-line
/// strip. A clipped leading cell has its own observed residual shadow; that
/// shadow is important evidence and is not an excuse to restore missing ink.
fn initial_layer(im: &ScanImage, letters: &[Letter], top: i32, size: u8) -> Option<InitialLayer> {
    let n = usize::from(size);
    let first = letters.first()?;
    let last = letters.last()?;
    let face = first.variant.as_ref()?.face;
    if top != 0 || im.height != n || letters.len() < 2 || !matches!(face, 2 | 4) {
        return None;
    }
    let off = first.origin() - i32::from(size);
    if (off < i32::from(size) && off != -1)
        || usize::try_from(last.end()).ok()? > im.width
        || letters.iter().enumerate().any(|(i, l)| {
            l.unresolved
                || l.hit.top != 0
                || l.origin() != off + (i as i32 + 1) * i32::from(size)
                || l.variant
                    .as_ref()
                    .is_none_or(|v| v.face != face || v.advance != i16::from(size))
        })
    {
        return None;
    }
    let l = off.max(0) as usize;
    let start = usize::try_from(first.origin()).ok()?;
    let end = usize::try_from(last.end()).ok()?;
    let w = start.checked_sub(l)?;
    if w == 0 || start >= end {
        return None;
    }
    let body = |x: usize, y: usize| letters.iter().any(|g| glyph_ink_at(&g.hit, x, y));
    let mut paper = None;
    let mut shade = None;
    let mut pens = BTreeSet::new();
    for y in 0..n {
        for x in start..end {
            let c = index_or_rgba(im, x, y);
            if body(x, y) {
                if im.pixel(x, y)?.rgba[3] != 255 {
                    return None;
                }
                pens.insert(c);
                continue;
            }
            let cast = x > 0 && y > 0 && body(x - 1, y - 1);
            let dst = if cast { &mut shade } else { &mut paper };
            if dst.is_some_and(|p| p != c) {
                return None;
            }
            *dst = Some(c);
        }
    }
    let bg = paper?;
    let shadow = shade?;
    if pens.is_empty() || bg == shadow || pens.contains(&bg) || pens.contains(&shadow) {
        return None;
    }
    let mut layer = Vec::with_capacity(w * n);
    for y in 0..n {
        for x in l..start {
            let v = index_or_rgba(im, x, y);
            layer.push(if v == bg {
                0
            } else if v == shadow {
                2
            } else if pens.contains(&v) && im.pixel(x, y)?.rgba[3] == 255 {
                1
            } else {
                return None;
            });
        }
    }
    Some(InitialLayer {
        left: l,
        width: w,
        face,
        layer,
        shade: shadow,
    })
}
fn clipped_initial(
    im: &ScanImage,
    line: &Line,
    cat: &super::glyph::GlyphCatalog,
) -> Option<Letter> {
    let q = initial_layer(im, &line.letters, line.top, line.size)?;
    let ch = cat.initial(q.face, &q.layer)?;
    let h = usize::from(line.size);
    let cols: Vec<u16> = (0..q.width)
        .map(|x| {
            (0..h).fold(0, |m, y| {
                m | (u16::from(q.layer[y * q.width + x] == 1) << y)
            })
        })
        .collect();
    let area = cols.iter().map(|v| v.count_ones() as usize).sum();
    if area == 0 {
        return None;
    }
    let v = GlyphVariant {
        face: q.face,
        ch,
        bearing: 0,
        advance: i16::try_from(q.width).ok()?,
        bold: false,
        cropped_bottom: vec![],
        missing_column: 0,
        kind: VariantKind::InitialImprint,
    };
    Some(Letter {
        hit: GlyphHit {
            top: line.top,
            baseline: line.top,
            line_size: line.size,
            left: q.left,
            right: q.left + q.width,
            shape: Arc::new(GlyphShape {
                height: line.size,
                columns: cols,
                variants: vec![v.clone()],
                area,
                anchor: false,
                clipped: true,
            }),
            planes: vec![],
        },
        variant: Some(v),
        dy: 0,
        unresolved: false,
    })
}
/// Exact source cast for the previously catalog-bound leading imprint.
/// All other letters use the normal +1 horizontal, +1 vertical cast. A
/// changed physical source (including a changed shade sample) is refused.
pub(crate) fn initial_cast(
    im: &ScanImage,
    line: &Line,
    r: Rect,
) -> Option<super::types::PixelMask> {
    let first = line.letters.first()?;
    if first.variant.as_ref()?.kind != VariantKind::InitialImprint || !r.within(im.width, im.height)
    {
        return None;
    }
    let q = initial_layer(im, &line.letters[1..], line.top, line.size)?;
    let h = usize::from(line.size);
    if first.hit.left != q.left || first.hit.right != q.left + q.width || first.hit.top != 0 {
        return None;
    }
    let r0 = Rect::new(q.left, 0, q.left + q.width, h);
    if !r.contains_rect(r0) {
        return None;
    }
    let ink = |x: usize, y: usize| line.letters.iter().any(|l| glyph_ink_at(&l.hit, x, y));
    let mut mask = super::types::PixelMask::zeros(r).ok()?;
    for y in r.top..r.bottom {
        for x in r.left..r.right {
            let on = if r0.contains(x, y) {
                let obs = q.layer[y * q.width + x - q.left];
                if (obs == 1) != glyph_ink_at(&first.hit, x, y) {
                    return None;
                }
                obs == 2
            } else {
                x > 0 && y > 0 && ink(x - 1, y - 1) && !ink(x, y)
            };
            if on {
                if index_or_rgba(im, x, y) != q.shade {
                    return None;
                }
                mask.bits[(y - r.top) * r.width() + x - r.left] = 1;
            }
        }
    }
    (mask.count() > 0).then_some(mask)
}
/// Tiny marks cannot start searches. Recover them only from a gap bounded by
/// established source glyphs, with the same observed pen, real baseline and an
/// exact catalog mask (or the old measured-cell imprint with witnessed width).
fn gap_marks(im: &ScanImage, mut line: Line, catalog: &super::glyph::GlyphCatalog) -> Line {
    if line.top < 0 || line.top + i32::from(line.size) > im.height as i32 {
        return line;
    }
    let top = line.top as usize;
    let sz = usize::from(line.size);
    let real: Vec<_> = line
        .letters
        .iter()
        .enumerate()
        .filter(|(_, l)| l.hit.shape.area != 0)
        .map(|(i, _)| i)
        .collect();
    for pair in real.windows(2).rev() {
        let (i, j) = (pair[0], pair[1]);
        let (a, b) = (&line.letters[i], &line.letters[j]);
        if let Some(art) = enclosed_art(im, a, b, line.top, line.size, catalog) {
            let r = art.hit.rect();
            line.letters.splice(i + 1..j, [art]);
            line.unread.retain(|q| !r.contains_rect(*q));
            continue;
        }
        let (x, end) = (a.hit.right, b.hit.left);
        if x >= end || end - x > sz + 2 || a.hit.top != line.top || b.hit.top != line.top {
            continue;
        }
        let (Some(av), Some(bv)) = (&a.variant, &b.variant) else {
            continue;
        };
        if av.face != bv.face || a.unresolved || b.unresolved {
            continue;
        }
        let pen = |h: &GlyphHit| -> BTreeSet<u64> {
            (0..sz)
                .flat_map(|dy| {
                    (h.left..h.right)
                        .filter(move |&xx| glyph_ink_at(h, xx, top + dy))
                        .map(move |xx| index_or_rgba(im, xx, top + dy))
                })
                .collect()
        };
        let pa = pen(&a.hit);
        let pb = pen(&b.hit);
        let colors = pa.intersection(&pb).copied().collect::<BTreeSet<_>>();
        if colors.is_empty() || colors.len() > 4 {
            continue;
        }
        let cols = (x..end)
            .map(|xx| {
                (0..sz).fold(0u16, |m, dy| {
                    m | (u16::from(colors.contains(&index_or_rgba(im, xx, top + dy))) << dy)
                })
            })
            .collect::<Vec<_>>();
        let Some(lo) = cols.iter().position(|&c| c != 0) else {
            continue;
        };
        let hi = 1 + cols.iter().rposition(|&c| c != 0).unwrap();
        let mask = &cols[lo..hi];
        // A lost right and left rubbing column is their actual bitwise
        // union, not an additional punctuation glyph.
        if cols.len() == 1
            && av.missing_column > 0
            && bv.missing_column < 0
            && i32::from(cols[0]) == (i32::from(av.missing_column) | -i32::from(bv.missing_column))
        {
            let a = &mut line.letters[i];
            let sh = Arc::make_mut(&mut a.hit.shape);
            sh.columns.push(cols[0]);
            sh.area += cols[0].count_ones() as usize;
            a.hit.right += 1;
            continue;
        }
        let measured_width = b.origin() - a.end();
        let has_anchors = a.hit.shape.anchor && b.hit.shape.anchor;
        let exact = catalog.exact_shapes(line.size, mask);
        let mut vars = exact
            .iter()
            .flat_map(|sh| sh.variants.iter())
            .filter(|v| {
                // Punctuation may be narrower than an ordinary space; other
                // characters require a fully measured vacant cell between anchors.
                let mark = "、。・､｡.，,・！!?？:：".contains(v.ch);
                let left = x as i32 + lo as i32 - i32::from(v.bearing);
                (v.face == av.face || mark)
                    && (mark || has_anchors && measured_width >= i32::from(line.size) / 2)
                    && (left - a.end()).abs() <= 1
                    && (left + i32::from(v.advance) - b.origin()).abs() <= 1
            })
            .cloned()
            .collect::<Vec<_>>();
        vars.sort();
        vars.dedup();
        let mut kinds: BTreeSet<_> = vars.iter().map(|v| v.ch).collect();
        if let Some(ch) = (vars.is_empty()
            && has_anchors
            && (measured_width == i32::from(line.size)
                || measured_width == i32::from(line.size) / 2))
            .then(|| catalog.measured_cell(line.size, mask, measured_width as u8))
            .flatten()
        {
            vars.push(GlyphVariant {
                face: av.face,
                ch,
                bearing: (x as i32 + lo as i32 - a.end()) as i16,
                advance: measured_width as i16,
                bold: av.bold,
                cropped_bottom: Vec::new(),
                missing_column: 0,
                kind: VariantKind::Compressed,
            });
            kinds.insert(ch);
        }
        if vars.is_empty() {
            continue;
        }
        let left = x + lo;
        let right = x + hi;
        let shape = Arc::new(GlyphShape {
            height: line.size,
            columns: mask.to_vec(),
            variants: vars.clone(),
            area: mask.iter().map(|c| c.count_ones() as usize).sum(),
            anchor: false,
            clipped: false,
        });
        let fill = Letter {
            hit: GlyphHit {
                top: line.top,
                baseline: line.top,
                line_size: line.size,
                left,
                right,
                shape,
                planes: vec![],
            },
            variant: Some(vars[0].clone()),
            dy: 0,
            unresolved: kinds.len() != 1,
        };
        if (i + 1..j).all(|k| line.letters[k].hit.shape.area == 0) {
            line.letters.splice(i + 1..j, [fill]);
            line.unread
                .retain(|q| q.left < left || q.right > right || q.top < top || q.bottom > top + sz);
        }
    }
    line
}
/// Very weak complete source cells cannot seed localization. The real
/// loaded advance-cell inventory can nevertheless certify one after a
/// witnessed baseline, including a *row-varying* foreground. This is
/// narrower than sampling a colour seen anywhere on the previous glyph.
fn profiled_periods(
    im: &ScanImage,
    mut line: Line,
    catalog: &super::glyph::GlyphCatalog,
) -> (Line, Vec<Rect>) {
    let mut blocked = Vec::new();
    if line.size != 12
        || line.strip
        || line.top < 0
        || line.top + 12 > im.height as i32
        || !line
            .letters
            .iter()
            .any(|g| g.hit.shape.anchor && !g.unresolved)
    {
        return (line, blocked);
    }
    let y = line.top as usize;
    let real = line
        .letters
        .iter()
        .enumerate()
        .filter(|(_, g)| g.hit.shape.area > 0)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    for (k, &i) in real.iter().enumerate().rev() {
        let a = &line.letters[i];
        let Some(v) = a.variant.as_ref() else {
            continue;
        };
        let j = real.get(k + 1).copied();
        let next = j.map(|j| &line.letters[j]);
        if a.dy != 0
            || a.hit.top != line.top
            || a.hit.shape.clipped
            || !v.ch.is_ascii_digit() && v.ch != '%' && !(next.is_some() && v.ch.is_alphanumeric())
        {
            continue;
        }
        let Some(x) = usize::try_from(a.end())
            .ok()
            .filter(|&x| x >= a.hit.right && x < im.width)
        else {
            continue;
        };
        let gap = next.and_then(|b| usize::try_from(b.origin() - a.end()).ok());
        if next.is_some() && gap.is_none_or(|w| w == 0 || w > 4) {
            continue;
        }
        if line.letters[i + 1..j.unwrap_or(line.letters.len())]
            .iter()
            .any(|g| g.hit.shape.area > 0)
        {
            continue;
        }
        let faces = a
            .hit
            .shape
            .variants
            .iter()
            .filter(|q| {
                q.ch == v.ch
                    && q.bearing == v.bearing
                    && q.advance == v.advance
                    && !q.bold
                    && q.kind == VariantKind::Exact
            })
            .map(|q| q.face)
            .collect::<BTreeSet<_>>();
        if faces.is_empty() {
            continue;
        }
        let profiles = || {
            catalog
                .cells
                .iter()
                .filter(|g| {
                    g.ch == '.'
                        && g.height == 12
                        && faces.contains(&g.face)
                        && !g.columns.is_empty()
                        && g.columns.len() <= 4
                })
                .filter(|g| {
                    let area = g.columns.iter().map(|c| c.count_ones()).sum::<u32>();
                    area > 0 && area <= 4
                })
                .collect::<Vec<_>>()
        };
        let Some(right_witness) = next.or_else(|| k.checked_sub(1).map(|k| &line.letters[real[k]]))
        else {
            continue;
        };
        if right_witness.dy != 0
            || right_witness.hit.top != line.top
            || right_witness.hit.shape.clipped
        {
            continue;
        }
        let limit = line.column_end.unwrap_or(im.width).min(im.width);
        let end = next.map_or_else(|| (x + 6).min(limit), |b| b.origin().max(0) as usize);
        if end <= x || end > limit || next.is_some_and(|b| end > b.hit.left) {
            continue;
        }
        let slot = Rect::new(x, y, end, y + 12);
        let ink = |u: usize, w: usize| line.letters.iter().any(|g| glyph_ink_at(&g.hit, u, w));
        let known_cast = |u: usize, w: usize| u > 0 && w > 0 && ink(u - 1, w - 1) && !ink(u, w);
        let bounds = |g: &Letter| {
            let l = g.origin().max(0) as usize;
            let r = g.end().max(g.hit.right as i32).max(0) as usize;
            l.min(im.width)..r.min(im.width)
        };
        let previous_colors = (y..y + 12)
            .flat_map(|yy| {
                bounds(a)
                    .filter(move |&u| glyph_ink_at(&a.hit, u, yy))
                    .map(move |u| index_or_rgba(im, u, yy))
            })
            .collect::<BTreeSet<_>>();
        // The unknown mark may cast exactly into the next cell's first
        // physical column. Do not use that single *possible* effect pixel
        // as a paper witness before the full catalog cell is verified.
        let potential_cast = |u: usize, yy: usize| {
            next.is_some()
                && u == end
                && yy > y
                && previous_colors.contains(&index_or_rgba(im, u - 1, yy - 1))
        };
        let colors = |g: &Letter, yy: usize, primary: bool| {
            bounds(g)
                .filter(|&u| {
                    if primary {
                        glyph_ink_at(&g.hit, u, yy)
                    } else {
                        !ink(u, yy) && !known_cast(u, yy) && !potential_cast(u, yy)
                    }
                })
                .map(|u| index_or_rgba(im, u, yy))
                .collect::<BTreeSet<_>>()
        };
        let plausible = (x..end).any(|u| {
            (y..y + 12)
                .any(|yy| !known_cast(u, yy) && previous_colors.contains(&index_or_rgba(im, u, yy)))
        });
        let mut paper = Vec::new();
        let mut shared = Vec::new();
        let mut acceptable = true;
        for dy in 0..12 {
            let left = colors(a, y + dy, false);
            let right = colors(right_witness, y + dy, false);
            if left.len() > 1 || right.len() > 1 || left.is_empty() && right.is_empty() {
                acceptable = false;
                break;
            }
            let c = left.first().or_else(|| right.first()).copied().unwrap();
            if !left.is_empty() && !right.is_empty() {
                if left != right {
                    acceptable = false;
                    break;
                }
                shared.push(c);
            }
            paper.push(c);
        }
        // A single missing exposed bearing is okay only on a genuinely
        // constant surface independently shown by both neighbours across
        // the other rows, not an extrapolation of a row gradient.
        if shared.len() != 12 && (shared.len() < 6 || paper.iter().any(|c| *c != shared[0])) {
            acceptable = false
        }
        let mut strokes = Vec::new();
        if acceptable {
            for g in [a, right_witness] {
                let s = (0..12)
                    .flat_map(|dy| {
                        bounds(g)
                            .filter(move |&u| known_cast(u, y + dy))
                            .map(move |u| (u, dy))
                    })
                    .filter_map(|(u, dy)| {
                        let c = index_or_rgba(im, u, y + dy);
                        (c != paper[dy]).then_some(c)
                    })
                    .collect::<BTreeSet<_>>();
                strokes.push(s);
            }
            if strokes[0] != strokes[1] || strokes[0].len() > 1 {
                acceptable = false
            }
        }
        if !acceptable {
            if plausible && !profiles().is_empty() {
                blocked.push(slot);
                line.unread.push(slot)
            }
            continue;
        }
        let shade = strokes[0].first().copied();
        let residual = (x..end).any(|u| {
            (0..12).any(|dy| {
                let expected = if known_cast(u, y + dy) {
                    shade.unwrap_or(paper[dy])
                } else {
                    paper[dy]
                };
                index_or_rgba(im, u, y + dy) != expected
            })
        });
        if !residual {
            continue;
        }
        // Blank metric gaps do not scan the full advance inventory. Only
        // a real residual source point invokes the weak-cell lookup.
        let profiles = profiles();
        if profiles.is_empty() {
            continue;
        }
        let fits = |cell: &super::glyph::GlyphCell| {
            if next.is_some() && gap != Some(cell.columns.len()) || x + cell.columns.len() > end {
                return false;
            }
            let at = |u: usize, dy: usize| {
                u >= x && u - x < cell.columns.len() && cell.columns[u - x] & (1 << dy) != 0
            };
            for dy in 0..12 {
                let lit = cell.columns.iter().any(|c| c & (1 << dy) != 0);
                let pen = if lit {
                    let ca = colors(a, y + dy, true);
                    let cb = colors(right_witness, y + dy, true);
                    if ca.len() != 1 || ca != cb || ca.contains(&paper[dy]) {
                        return false;
                    }
                    ca.first().copied()
                } else {
                    None
                };
                for u in x..end {
                    let expected = if at(u, dy) {
                        pen.unwrap()
                    } else if known_cast(u, y + dy) || u > 0 && dy > 0 && at(u - 1, dy - 1) {
                        shade.unwrap_or(paper[dy])
                    } else {
                        paper[dy]
                    };
                    if index_or_rgba(im, u, y + dy) != expected {
                        return false;
                    }
                }
            }
            if next.is_some() && end == x + cell.columns.len() && end < im.width {
                let last = *cell.columns.last().unwrap();
                for dy in 0..11 {
                    if last & (1 << dy) != 0 && !ink(end, y + dy + 1) {
                        if index_or_rgba(im, end, y + dy + 1) != shade.unwrap_or(paper[dy + 1]) {
                            return false;
                        }
                    }
                }
            }
            true
        };
        let matching = profiles
            .iter()
            .copied()
            .filter(|g| fits(g))
            .collect::<Vec<_>>();
        let first = matching.first().copied();
        if let Some(first) = first.filter(|g| matching.iter().all(|q| q.columns == g.columns)) {
            let cols = &first.columns;
            let lo = cols.iter().position(|&c| c != 0).unwrap();
            let hi = cols.iter().rposition(|&c| c != 0).unwrap() + 1;
            // Discovery uses the measured compatible preceding provider;
            // competition covers *all* loaded complete cells of this size
            // and advance. Mixed-font text can have physically identical
            // marks from a different font. Same-codepoint duplicates are
            // equivalent, but a nearby number does not choose other codepoints.
            let variants = catalog
                .cells
                .iter()
                .filter(|g| g.height == 12 && g.columns == *cols)
                .map(|g| GlyphVariant {
                    face: g.face,
                    ch: g.ch,
                    bearing: lo as i16,
                    advance: cols.len() as i16,
                    bold: false,
                    cropped_bottom: vec![],
                    missing_column: 0,
                    kind: VariantKind::Exact,
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let Some(chosen) = variants
                .iter()
                .find(|v| v.face == first.face && v.ch == '.')
                .cloned()
            else {
                continue;
            };
            let unresolved = a.unresolved
                || right_witness.unresolved
                || variants.iter().any(|v| v.ch != chosen.ch);
            let g = Letter {
                hit: GlyphHit {
                    top: line.top,
                    baseline: line.top,
                    line_size: 12,
                    left: x + lo,
                    right: x + hi,
                    shape: Arc::new(GlyphShape {
                        height: 12,
                        columns: cols[lo..hi].to_vec(),
                        variants,
                        area: cols.iter().map(|c| c.count_ones() as usize).sum(),
                        anchor: false,
                        clipped: false,
                    }),
                    planes: vec![],
                },
                variant: Some(chosen),
                dy: 0,
                unresolved,
            };
            if line
                .unread
                .iter()
                .any(|r| r.intersect(slot).is_some() && !slot.contains_rect(*r))
            {
                blocked.push(slot);
                line.unread.push(slot);
                continue;
            }
            line.letters
                .splice(i + 1..j.unwrap_or(line.letters.len()), [g]);
            line.unread.retain(|r| !slot.contains_rect(*r));
        } else {
            blocked.push(slot);
            line.unread.push(slot);
        }
    }
    (line, blocked)
}

/// Legacy 12-pixel proportional type can put a terminal dot one row below
/// its ordinary baseline; a 2×2 raised centre dot occupies a six-pixel
/// advance. Neither can seed localization. Bind tiny imprints to complete
/// adjacent original cells, and retain wrong-position near-misses as unread.
fn metric_marks(im: &ScanImage, line: Line, catalog: &super::glyph::GlyphCatalog) -> Line {
    let (mut line, blocked) = profiled_periods(im, line, catalog);
    let size = line.size;
    if size != 12
        || line.strip
        || line.top < 0
        || line.top + 12 > im.height as i32
        || line
            .letters
            .iter()
            .filter(|l| {
                l.hit.shape.anchor
                    && !l.unresolved
                    && l.ch().is_some_and(char::is_alphanumeric)
                    && l.variant.as_ref().is_some_and(|v| v.face == 3)
            })
            .count()
            < 2
    {
        return line;
    }
    let y = line.top as usize;
    let known = line
        .letters
        .iter()
        .enumerate()
        .filter(|(_, l)| l.hit.shape.area > 0)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    for (k, &i) in known.iter().enumerate().rev() {
        let a = &line.letters[i];
        let Some(v) = &a.variant else { continue };
        if a.unresolved || v.face != 3 || a.dy != 0 || a.hit.top != line.top {
            continue;
        }
        let Some(x) = usize::try_from(a.end())
            .ok()
            .filter(|&q| q >= a.hit.right && q < im.width)
        else {
            continue;
        };
        if blocked.iter().any(|r| r.left <= x && x < r.right) {
            continue;
        }
        let j = known.get(k + 1).copied();
        let next = j.map(|j| &line.letters[j]);
        if next.is_some_and(|b| {
            b.unresolved
                || b.dy != 0
                || b.hit.top != line.top
                || b.variant.as_ref().is_none_or(|u| u.face != v.face)
        }) {
            continue;
        }
        if line.letters[i + 1..j.unwrap_or(line.letters.len())]
            .iter()
            .any(|g| {
                g.hit.shape.area > 0
                    || g.ch()
                        .is_none_or(|ch| !ch.is_whitespace() && ch != super::fields::UNKNOWN)
            })
        {
            continue;
        }
        let gap = next.map(|b| b.origin() - x as i32);
        let middle = gap == Some(6);
        let period = (v.ch.is_ascii_digit() || v.ch == '%')
            && (gap.is_none() || gap == Some(1) || gap == Some(2))
            || gap == Some(2) && v.ch.is_alphanumeric();
        if !middle && !period {
            continue;
        }
        let end = next.map_or_else(
            || (x + 2).min(im.width),
            |b| b.hit.left.min(b.origin().max(0) as usize),
        );
        if end <= x || end - x > 12 || (middle && end - x < 5) {
            continue;
        }
        let mut colors = BTreeSet::new();
        for xx in a.hit.left..a.hit.right {
            for dy in 0..12 {
                if glyph_ink_at(&a.hit, xx, y + dy) {
                    colors.insert(index_or_rgba(im, xx, y + dy));
                }
            }
        }
        if colors.len() != 1 {
            continue;
        }
        let color = *colors.first().unwrap();
        if next.is_some_and(|b| {
            (b.hit.left..b.hit.right).any(|xx| {
                (0..12).any(|dy| {
                    glyph_ink_at(&b.hit, xx, y + dy) && index_or_rgba(im, xx, y + dy) != color
                })
            })
        }) {
            continue;
        }
        let imprints = (x..end)
            .map(|xx| {
                (0..12).fold(0u16, |col, dy| {
                    col | (u16::from(index_or_rgba(im, xx, y + dy) == color) << dy)
                })
            })
            .collect::<Vec<_>>();
        let Some(lo) = imprints.iter().position(|&col| col != 0) else {
            continue;
        };
        let hi = imprints.iter().rposition(|&col| col != 0).unwrap() + 1;
        let c = &imprints[lo..hi];
        let (ch, adv) = if middle && lo == 1 && c == [3 << 5, 3 << 5] {
            ('・', 6)
        } else if period && lo < 2 && c.len() == 1 && matches!(c[0], 512 | 1024) {
            ('.', lo + 1)
        } else {
            // Do not certify a surviving numerical prefix while quietly
            // throwing away an observed near-period in its margin.
            if (period || middle) && c.iter().map(|x| x.count_ones()).sum::<u32>() <= 4 {
                line.unread.push(Rect::new(x + lo, y, x + hi, y + 12));
            }
            continue;
        };
        if next.is_some() && !middle && gap.is_none_or(|w| w < adv as i32 || w > 2) {
            continue;
        }
        let v = GlyphVariant {
            face: v.face,
            ch,
            bearing: lo as i16,
            advance: adv as i16,
            bold: v.bold,
            cropped_bottom: vec![],
            missing_column: 0,
            kind: VariantKind::Exact,
        };
        let g = Letter {
            hit: GlyphHit {
                top: line.top,
                baseline: line.top,
                line_size: size,
                left: x + lo,
                right: x + hi,
                shape: Arc::new(GlyphShape {
                    height: size,
                    columns: c.to_vec(),
                    variants: vec![v.clone()],
                    area: c.iter().map(|m| m.count_ones() as usize).sum(),
                    anchor: false,
                    clipped: false,
                }),
                planes: vec![],
            },
            variant: Some(v),
            dy: 0,
            unresolved: false,
        };
        let r = Rect::new(x, y, end, y + 12);
        line.letters
            .splice(i + 1..j.unwrap_or(line.letters.len()), [g]);
        line.unread.retain(|q| !r.contains_rect(*q));
    }
    line
}
fn aligned_runs(im: &ScanImage, mut lines: Vec<Line>) -> Vec<Line> {
    lines.sort_by_key(|l| (l.top, l.size, l.letters[0].hit.left));
    let mut support = BTreeMap::<(u8, i32, i32), BTreeSet<i32>>::new();
    for pair in lines.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if a.top == b.top && a.size == b.size {
            support
                .entry((a.size, a.letters[0].origin(), b.letters[0].origin()))
                .or_default()
                .insert(a.top);
        }
    }
    let mut out: Vec<Line> = Vec::new();
    'next: for line in lines {
        if let Some(prev) = out.last_mut() {
            if prev.top == line.top
                && prev.size == line.size
                && prev.column_end.is_none()
                && line.column_start == 0
            {
                let a = prev.letters.last().unwrap();
                let b = &line.letters[0];
                let sz = i32::from(line.size);
                let gap = b.origin() - a.end();
                let support = support
                    .get(&(line.size, prev.letters[0].origin(), b.origin()))
                    .map_or(0, |s| s.len());
                let t = prev.text() + &line.text();
                let enclosed = (t.starts_with('「') && t.ends_with('」')
                    || t.starts_with('『') && t.ends_with('』'))
                    && t.chars().filter(|c| "「」『』".contains(*c)).count() == 2;
                let prose = t.chars().any(|c| ('ぁ'..='ゖ').contains(&c))
                    && !t.contains([
                        ':', '：', '→', '←', '↑', '↓', '◆', '★', '※', '【', '】', '［', '］', '[',
                        ']',
                    ]);
                let clear_side = a.ch().is_some_and(|c| !"。！？」』".contains(c)) || enclosed;
                let quoted_icon = a
                    .ch()
                    .zip(b.ch())
                    .is_some_and(|(c, d)| matches!((c, d), ('(', ')') | ('（', '）')));
                if support < 2
                    && gap > sz / 2
                    && gap <= sz
                    && a.variant
                        .as_ref()
                        .zip(b.variant.as_ref())
                        .is_some_and(|(a, b)| a.face == b.face)
                    && (prose || quoted_icon)
                    && clear_side
                    && vertical_rail(
                        im,
                        a.hit.right,
                        b.hit.left,
                        line.top.max(0) as usize,
                        (line.top + sz).max(0).min(im.height as i32) as usize,
                    )
                    .is_none()
                {
                    let l = a.end().max(0) as usize;
                    let r = b.origin().max(0) as usize;
                    let y = line.top.max(0) as usize;
                    let h = (line.top + sz).max(0).min(im.height as i32) as usize;
                    let clean = l < r
                        && r <= im.width
                        && (y..h)
                            .all(|yy| (l + 1..r).all(|xx| im.pixel(l, yy) == im.pixel(xx, yy)));
                    let mut unread = line.unread.clone();
                    if !clean {
                        unread.push(Rect::new(l, y, r, h));
                    }
                    if let Some(v) = space(
                        a.end(),
                        gap,
                        prev.top,
                        prev.size,
                        a.variant.as_ref().unwrap().face,
                        if clean { '　' } else { super::fields::UNKNOWN },
                    ) {
                        prev.letters.push(v);
                    }
                    prev.letters.extend(line.letters);
                    prev.unread.extend(unread);
                    prev.column_end = line.column_end;
                    continue 'next;
                }
            }
        }
        out.push(line);
    }
    out
}
/// A repeated monochrome icon may use the same pen and (1,1) shadow as the
/// type. One symmetric mark alone is not enough: first measure all three
/// literal palette values from known type outside the sprite slots.
fn row_paints(im: &ScanImage, lines: &[Line], slots: &[Rect]) -> Option<(u64, u64, u64)> {
    let real = lines
        .iter()
        .flat_map(|l| &l.letters)
        .filter(|g| {
            g.hit.shape.area > 0
                && !g.unresolved
                && g.ch()
                    .is_some_and(|c| c != super::fields::INLINE && c != super::fields::UNKNOWN)
        })
        .collect::<Vec<_>>();
    let mut body = BTreeSet::new();
    let mut samples = BTreeSet::new();
    for g in &real {
        for dy in 0..usize::from(g.hit.line_size) {
            let y = usize::try_from(g.hit.top).ok()?.checked_add(dy)?;
            if y >= im.height {
                return None;
            }
            let l = usize::try_from(g.origin()).ok()?;
            let r = usize::try_from(g.end()).ok()?;
            if r > im.width {
                return None;
            }
            for x in l..r {
                if !slots.iter().any(|r| r.contains(x, y)) {
                    samples.insert((x, y));
                }
            }
        }
        for (dx, &c) in g.hit.shape.columns.iter().enumerate() {
            for dy in 0..usize::from(g.hit.shape.height) {
                if c & (1 << dy) != 0 {
                    body.insert((g.hit.left + dx, usize::try_from(g.hit.top).ok()? + dy));
                }
            }
        }
    }
    let mut paints = [None; 3];
    for (x, y) in samples {
        let k = if body.contains(&(x, y)) {
            1
        } else if x > 0 && y > 0 && body.contains(&(x - 1, y - 1)) {
            2
        } else {
            0
        };
        let c = index_or_rgba(im, x, y);
        if im.pixel(x, y)?.rgba[3] != 255 || paints[k].is_some_and(|v| v != c) {
            return None;
        }
        paints[k] = Some(c);
    }
    let shades = (paints[0]?, paints[1]?, paints[2]?);
    (shades.0 != shades.1 && shades.1 != shades.2 && shades.2 != shades.0).then_some(shades)
}
fn monochrome_art(
    im: &ScanImage,
    r: Rect,
    size: u8,
    face: u8,
    (bg, pen, shadow): (u64, u64, u64),
    trim_left: bool,
    cat: &super::glyph::GlyphCatalog,
) -> Option<(Vec<u8>, Letter)> {
    let n = usize::from(size);
    if !r.within(im.width, im.height) || r.height() != n || r.width() < n || r.width() > 3 * n / 2 {
        return None;
    }
    for y in [
        r.top.checked_sub(1),
        (r.bottom < im.height).then_some(r.bottom),
    ]
    .into_iter()
    .flatten()
    {
        if (r.left..r.right).any(|x| index_or_rgba(im, x, y) != bg) {
            return None;
        }
    }
    let mut ink = vec![0u16; r.width()];
    let mut all = ink.clone();
    let mut signature = vec![0; r.area()?];
    for dx in 0..r.width() {
        for dy in 0..n {
            let c = index_or_rgba(im, r.left + dx, r.top + dy);
            let v = if c == bg {
                0
            } else if c == pen {
                1
            } else if c == shadow {
                2
            } else {
                return None;
            };
            signature[dy * r.width() + dx] = v;
            if v > 0 {
                all[dx] |= 1 << dy;
            }
            if v == 1 {
                ink[dx] |= 1 << dy;
            }
        }
    }
    // Prove the complete original effect, not only its overall colour count.
    // A cast from a final occupied row/column would leave the sprite slot.
    let final_row = 1u16 << (n - 1);
    if ink.iter().any(|v| v & final_row != 0) || ink.last() != Some(&0) {
        return None;
    }
    for y in 0..n {
        for x in 0..r.width() {
            let shadow =
                y > 0 && x > 0 && (ink[x - 1] & (1 << (y - 1)) != 0) && (ink[x] & (1 << y) == 0);
            if (signature[y * r.width() + x] == 2) != shadow {
                return None;
            }
        }
    }
    let left = ink.iter().position(|&c| c != 0)?;
    let right = ink.iter().rposition(|&c| c != 0)? + 1;
    let tight = &ink[left..right];
    let rows = tight.iter().fold(0u16, |m, v| m | v);
    let h = 16 - rows.leading_zeros() - rows.trailing_zeros();
    let area = tight.iter().map(|c| c.count_ones() as usize).sum::<usize>();
    if tight.len() < n - 1
        || h < (n - 1) as u32
        || 2 * area < tight.len() * h as usize
        || !tight.iter().eq(tight.iter().rev())
    {
        return None;
    }
    // Another rectangle containing a known (possibly compressed) character
    // does not corroborate an artistic shape. Exact symbols can remain text.
    if !cat.exact_shapes(size, tight).is_empty() || cat.measured_cell(size, tight, size).is_some() {
        return None;
    }
    let cut = if trim_left {
        all.iter().position(|v| *v != 0)?
    } else {
        0
    };
    let origin = r.left + cut;
    let observed = all[cut..].to_vec();
    let v = GlyphVariant {
        face,
        ch: super::fields::INLINE,
        bearing: 0,
        advance: i16::try_from(r.right - origin).ok()?,
        bold: false,
        cropped_bottom: vec![],
        missing_column: 0,
        kind: VariantKind::Exact,
    };
    let g = Letter {
        hit: GlyphHit {
            top: r.top as i32,
            baseline: r.top as i32,
            line_size: size,
            left: origin,
            right: r.right,
            shape: Arc::new(GlyphShape {
                height: size,
                area: observed.iter().map(|c| c.count_ones() as usize).sum(),
                columns: observed,
                variants: vec![v.clone()],
                anchor: false,
                clipped: false,
            }),
            planes: vec![],
        },
        variant: Some(v),
        dy: 0,
        unresolved: false,
    };
    Some((signature, g))
}
fn repeated_art(im: &ScanImage, mut ls: Vec<Line>, cat: &super::glyph::GlyphCatalog) -> Vec<Line> {
    ls.sort_by_key(|l| (l.top, l.size, l.letters[0].hit.left));
    let mut bins = BTreeMap::<(i32, u8), Vec<Line>>::new();
    for l in ls {
        bins.entry((l.top, l.size)).or_default().push(l);
    }
    let mut out = Vec::new();
    let mut multi = BTreeMap::<(u8, i32, i32), usize>::new();
    for ((_, size), runs) in &bins {
        for z in runs.windows(2) {
            *multi
                .entry((*size, z[0].letters[0].origin(), z[1].letters[0].origin()))
                .or_default() += 1;
        }
    }
    for ((top, size), mut runs) in bins {
        let n = usize::from(size);
        let Ok(y) = usize::try_from(top) else {
            out.extend(runs);
            continue;
        };
        if y + n > im.height {
            out.extend(runs);
            continue;
        }
        // Multiple independently bracketed cells: never upgrade one icon
        // because another bracket is blank or contains actual text.
        for line in &mut runs {
            let mut slots = vec![];
            for (i, triple) in line.letters.windows(3).enumerate() {
                let (a, m, b) = (&triple[0], &triple[1], &triple[2]);
                if !matches!(
                    (a.ch(), b.ch()),
                    (Some('('), Some(')')) | (Some('（'), Some('）'))
                ) || m.ch() != Some(super::fields::UNKNOWN)
                    || m.hit.shape.area != 0
                {
                    continue;
                }
                let (Ok(l), Ok(r)) = (usize::try_from(a.end()), usize::try_from(b.origin())) else {
                    continue;
                };
                if r.checked_sub(l) == Some(n) {
                    slots.push((i + 1, Rect::new(l, y, r, y + n)));
                }
            }
            if slots.len() < 2 {
                continue;
            }
            let rects = slots.iter().map(|(_, r)| *r).collect::<Vec<_>>();
            let Some(paints) = row_paints(im, std::slice::from_ref(line), &rects) else {
                continue;
            };
            let mut found = BTreeMap::<Vec<u8>, Vec<(usize, Rect, Letter)>>::new();
            for (i, r) in slots {
                if let Some((key, g)) = monochrome_art(
                    im,
                    r,
                    size,
                    line.letters[i - 1].variant.as_ref().unwrap().face,
                    paints,
                    false,
                    cat,
                ) {
                    found.entry(key).or_default().push((i, r, g));
                }
            }
            for matches in found.into_values().filter(|m| m.len() >= 2) {
                for (i, r, g) in matches {
                    line.letters[i] = g;
                    line.unread.retain(|q| !r.contains_rect(*q));
                }
            }
        }
        // Measured original repeated phrase, with two equal leading slots
        // wider than a glyph. Equal prefix text alone does not suffice: both
        // original typed prefixes and both entire graphic layers must match.
        if runs.len() == 2 {
            let (a, b) = (&runs[0], &runs[1]);
            let plain = |l: &Line| {
                !l.strip && l.column_start == 0 && l.column_end.is_none() && l.unread.is_empty()
            };
            let matches = a
                .letters
                .iter()
                .zip(&b.letters)
                .take_while(|(x, q)| {
                    x.hit.shape.anchor
                        && q.hit.shape.anchor
                        && !x.unresolved
                        && !q.unresolved
                        && x.ch() == q.ch()
                        && x.hit.shape.columns == q.hit.shape.columns
                })
                .count();
            if plain(a) && plain(b) && matches >= 2 {
                let x1 = a.letters[0].origin();
                let end = a.letters.last().unwrap().end();
                let x2 = b.letters[0].origin();
                let w = x2 - end;
                if w > i32::from(size)
                    && w <= 3 * i32::from(size) / 2
                    && x1 >= w
                    && end >= 0
                    && x2 <= im.width as i32
                {
                    let rects = [
                        Rect::new((x1 - w) as usize, y, x1 as usize, y + n),
                        Rect::new(end as usize, y, x2 as usize, y + n),
                    ];
                    if let Some(paints) = row_paints(im, &runs, &rects) {
                        let face = a.letters[0].variant.as_ref().unwrap().face;
                        let p = monochrome_art(im, rects[0], size, face, paints, true, cat);
                        let q = monochrome_art(im, rects[1], size, face, paints, true, cat);
                        if let (Some((key1, g)), Some((key2, h))) = (p, q) {
                            if key1 == key2 {
                                let distinct_columns =
                                    multi.get(&(size, x1, x2)).copied().unwrap_or(0) >= 2;
                                runs[0].letters.insert(0, g);
                                runs[1].letters.insert(0, h);
                                if !distinct_columns {
                                    let mut b = runs.pop().unwrap();
                                    runs[0].letters.append(&mut b.letters);
                                }
                            }
                        }
                    }
                }
            }
        }
        out.extend(runs);
    }
    out
}
/// A whole-height source may place a separate non-font illustration in
/// its leading glyph-sized tile. Its own colours and cast need not be the
/// printed caption's colours and cast. Do not infer this from a left gap
/// alone: the visible source tile must rule out a damaged/styled font cell.
fn framed_prefix_art(
    im: &ScanImage,
    p: &super::types::ProvedLine,
    cat: &super::glyph::GlyphCatalog,
    bg: super::types::PixelColor,
    x: usize,
) -> Option<super::types::RoleEvidence> {
    use super::types::{PixelMask, RoleEvidence, RoleKind};
    let n = usize::from(p.line.size);
    if !(6..=16).contains(&n)
        || p.line.top != 0
        || im.height != n
        || p.rect.top != 0
        || p.rect.bottom != n
        || x < n + 2
        || x > n + n / 2
        || bg.rgba[3] != 255
        || (n..x).any(|u| (0..n).any(|v| im.pixel(u, v) != Some(bg)))
    {
        return None;
    }
    let caption_colors: std::collections::HashSet<_> = p
        .layers
        .iter()
        .flat_map(|layer| layer.colors.iter().map(|c| c.rgba))
        .collect();
    let slot = Rect::new(0, 0, n, n);
    let mut actual = PixelMask::zeros(slot).ok()?;
    let mut cols = vec![0u16; n];
    let mut hues = BTreeSet::new();
    for v in 0..n {
        for u in 0..n {
            let c = im.pixel(u, v)?;
            if c != bg {
                actual.bits[v * n + u] = 1;
                cols[u] |= 1 << v;
                if c.rgba[3] == 255 && !caption_colors.contains(&c.rgba) && c.rgba != bg.rgba {
                    hues.insert(c.rgba);
                }
            }
        }
    }
    // Multiple visible colours actually independent of the measured
    // caption are required. Palette aliases (or transparent hidden RGB)
    // cannot alone establish the illustrated slot as a visual object.
    if hues.len() < 2 || actual.count() < n || cols.iter().filter(|&&c| c != 0).count() < n / 3 {
        return None;
    }
    if possible_prefix_glyph(im, cat, &cols, n) {
        return None;
    }
    Some(RoleEvidence{kind:RoleKind::Decoration,rect:Some(slot),mask:Some(actual),
        detail:"independent complete source illustration slot; whole original paper gutter; no compatible font/cast".into()})
}

// Private bounded test trace. It captures an actual first veto, not an
// inferred font or a second recognition pass. The isolated runner alone
// enables the thread-local, before the natural edge_guards invocation.
#[cfg(test)]
thread_local! {
    static PREFIX_VETO_TRACE:std::cell::RefCell<Option<Vec<serde_json::Value>>>=const{std::cell::RefCell::new(None)};
}
#[cfg(test)]
pub(super) fn start_prefix_veto_trace(enabled: bool) {
    PREFIX_VETO_TRACE.with(|q| *q.borrow_mut() = enabled.then(Vec::new));
}
#[cfg(test)]
pub(super) fn take_prefix_veto_trace() -> Option<Vec<serde_json::Value>> {
    PREFIX_VETO_TRACE.with(|q| q.borrow_mut().take())
}
#[cfg(test)]
fn record_prefix_veto(
    reason: &str,
    shape: &GlyphShape,
    left: i32,
    actual: &[u16],
    placed: &[u16],
    outside: &[u16],
    envelope: &[u16],
    cast: &[u16],
    exterior: &[&[u16; 16]],
    hues: &BTreeMap<[u8; 4], [u16; 16]>,
) {
    PREFIX_VETO_TRACE.with(|q|{
        let mut q=q.borrow_mut();let Some(v)=q.as_mut()else{return};
        if v.len()>=3{return}
        let intersection=actual.iter().zip(placed).map(|(&a,&b)|a&b).collect::<Vec<_>>();
        let count=|cs:&[u16]|cs.iter().map(|c|c.count_ones()as usize).sum::<usize>();
        v.push(serde_json::json!({"branch":reason,"shape_height":shape.height,"loaded_shape_columns":shape.columns,
            "actual_variant_count":shape.variants.len(),"actual_loaded_variants":shape.variants.iter().take(16).map(|g|serde_json::json!({"ch":g.ch,"face":g.face,"bearing":g.bearing,"advance":g.advance,"bold":g.bold,"kind":g.kind,"cropped_bottom":g.cropped_bottom,"missing_column":g.missing_column})).collect::<Vec<_>>(),
            "variants_truncated":shape.variants.len()>16,"shape_clipped":shape.clipped,"shape_anchor":shape.anchor,
            "placement_x":left,"slot_original_columns":actual,"placed_candidate_columns":placed,
            "original_intersection_columns":intersection,"intersection_points":count(&intersection),
            "placed_candidate_points":count(placed),"original_outside_columns":outside,"original_outside_points":count(outside),
            "legacy_envelope_candidate":envelope,"legacy_cast_candidate":cast,
            "actual_slot_hues":hues.iter().map(|(rgba,m)|serde_json::json!({"rgba":rgba,"columns":m})).collect::<Vec<_>>(),
            "actual_exterior_hues":hues.iter().filter(|(_,m)|exterior.iter().any(|&q|std::ptr::eq(q,*m)))
                .map(|(rgba,m)|serde_json::json!({"rgba":rgba,"columns":m})).collect::<Vec<_>>() }));
    });
}

/// Reject an apparent illustration if its visible marks still admit a
/// legal font, including a partial cell and its own colour-independent
/// cast/outline. The check is a veto only; it never invents missing ink.
fn possible_prefix_glyph(
    im: &ScanImage,
    cat: &super::glyph::GlyphCatalog,
    cols: &[u16],
    n: usize,
) -> bool {
    let Some(shapes) = cat.shapes.get(&(n as u8)) else {
        return true;
    };
    let full = if n == 16 { u16::MAX } else { (1u16 << n) - 1 };
    // Per-colour physical columns avoid revisiting original pixels for
    // every catalog shape. Palette aliases of one visible hue share a
    // mask, but the final protection still retains native indices.
    let mut hue_planes: BTreeMap<[u8; 4], [u16; 16]> = BTreeMap::new();
    for (x, &bits) in cols.iter().enumerate() {
        for y in 0..n {
            if bits & (1 << y) != 0 {
                let Some(c) = im.pixel(x, y) else { return true };
                hue_planes.entry(c.rgba).or_insert([0; 16])[x] |= 1 << y;
            }
        }
    }
    let compatible = |outside: &[u16], expanded: &[u16], cast: &[u16], exterior: &[&[u16; 16]]| {
        // A plain cast or outline has a single actual source colour. A
        // second shell colour is credible only when its extra pixels all
        // lie along the actual translated/cast direction.
        outside.iter().zip(expanded).all(|(&o, &e)| o & !e == 0)
            && (exterior.len() <= 1
                || exterior.iter().any(|colors| {
                    outside
                        .iter()
                        .zip(colors.iter())
                        .zip(cast)
                        .all(|((&o, &c), &s)| o & c & !s == 0)
                }))
    };
    for s in shapes {
        if s.area == 0 || s.columns.is_empty() || s.columns.len() > n + 1 {
            continue;
        }
        // A whole original tile may contain a narrower, horizontally
        // shifted proportional character, including an edge-clipped one.
        // A source paper gutter is not a proof that this first character
        // was decoration. Try all placements inside the original tile,
        // not just the dominant face or a preferred spelling.
        for left in -1i32..n as i32 {
            let mut m = [0u16; 16];
            for (i, &c) in s.columns.iter().enumerate() {
                let x = left + i as i32;
                if x >= 0 && x < n as i32 {
                    m[x as usize] = c & full;
                }
            }
            let area = m[..n].iter().map(|v| v.count_ones()).sum::<u32>();
            if area == 0 {
                continue;
            }
            let observed = cols
                .iter()
                .zip(&m)
                .map(|(o, v)| (o & v).count_ones())
                .sum::<u32>();
            if observed * 2 < area || observed == 0 {
                continue;
            }
            let mut outside = [0u16; 16];
            for x in 0..n {
                outside[x] = cols[x] & !m[x]
            }
            if outside[..n].iter().all(|&v| v == 0) {
                #[cfg(test)]
                record_prefix_veto(
                    "visible_primary_subset",
                    s,
                    left,
                    cols,
                    &m[..n],
                    &outside[..n],
                    &[],
                    &[],
                    &[],
                    &hue_planes,
                );
                return true;
            }
            let exterior = hue_planes
                .values()
                .filter(|plane| {
                    outside[..n]
                        .iter()
                        .zip(plane.iter())
                        .any(|(&o, &c)| o & c != 0)
                })
                .take(3)
                .collect::<Vec<_>>();
            if exterior.len() > 2 {
                continue;
            }
            let mut cast = [0u16; 16];
            for x in 1..n {
                cast[x] = (m[x - 1] << 1) & full;
            }
            if compatible(&outside[..n], &cast[..n], &cast[..n], &exterior) {
                #[cfg(test)]
                record_prefix_veto(
                    "visible_cast_envelope_subset",
                    s,
                    left,
                    cols,
                    &m[..n],
                    &outside[..n],
                    &cast[..n],
                    &cast[..n],
                    &exterior,
                    &hue_planes,
                );
                return true;
            }
            // Independently protect a potentially outlined glyph as well.
            // Its own actual shell may be one or two pixels wide; all other
            // colours must fit the same real geometric shell/cast, not just
            // the bounding rectangle or a percentage-of-ink heuristic.
            let mut dil = m;
            for _radius in 1..=2 {
                let old = dil;
                for x in 0..n {
                    let here = old[x]
                        | if x > 0 { old[x - 1] } else { 0 }
                        | if x + 1 < n { old[x + 1] } else { 0 };
                    dil[x] = (here | (here << 1) | (here >> 1)) & full;
                }
                let mut shifted = [0u16; 16];
                for x in 1..n {
                    shifted[x] = (dil[x - 1] << 1) & full;
                }
                let mut expanded = dil;
                for x in 0..n {
                    expanded[x] |= shifted[x];
                }
                if compatible(&outside[..n], &expanded[..n], &shifted[..n], &exterior) {
                    #[cfg(test)]
                    record_prefix_veto(
                        if _radius == 1 {
                            "visible_outline_radius1_envelope_subset"
                        } else {
                            "visible_outline_radius2_envelope_subset"
                        },
                        s,
                        left,
                        cols,
                        &m[..n],
                        &outside[..n],
                        &expanded[..n],
                        &shifted[..n],
                        &exterior,
                        &hue_planes,
                    );
                    return true;
                }
            }
        }
    }
    false
}

/// A close neighbour is *not* automatically part of this caption: retain
/// only the actual pixels of an independently identifiable graphic, never
/// clear the rectangle between it and the text. A partial ordinary glyph
/// in exactly the same position must remain a completeness failure.
pub(crate) fn edge_guards(
    im: &ScanImage,
    p: &super::types::ProvedLine,
    cat: &super::glyph::GlyphCatalog,
) -> Vec<super::types::RoleEvidence> {
    use super::types::{LayerKind, PaperKind, PixelMask, RoleEvidence, RoleKind};
    let verified = || -> Option<RoleEvidence> {
        let paper = p.paper.as_ref()?;
        let bg = *paper.pixels.first()?;
        if p.issue.is_some()
            || paper.kind != PaperKind::Solid
            || !p.line.unread.is_empty()
            || p.line.letters.iter().any(|g| g.unresolved)
            || !paper.pixels.iter().all(|c| *c == bg)
            || p.layers
                .iter()
                .any(|l| !matches!(l.kind, LayerKind::Primary | LayerKind::Shadow))
        {
            return None;
        }
        let source_pen = p.layers.iter().find(|l| l.kind == LayerKind::Primary)?;
        let y = usize::try_from(p.line.top).ok()?;
        let n = usize::from(p.line.size);
        let x = usize::try_from(p.line.letters.first()?.origin())
            .ok()?
            .min(p.rect.left);
        if let Some(v) = framed_prefix_art(im, p, cat, bg, x) {
            return Some(v);
        }
        let shade = if let Some(l) = p.layers.iter().find(|l| l.kind == LayerKind::Shadow) {
            let val = *l.colors.first()?;
            if !l.colors.iter().all(|c| *c == val) {
                return None;
            }
            Some(val)
        } else {
            None
        };
        if x < n || y + n > im.height || n < 5 {
            return None;
        }
        let t = x.saturating_sub(n * 3 / 2);
        // A rail must physically extend above/below the letter. A vertical
        // stroke that merely fills its font tile cannot bound this group.
        let rail = (t..x).rev().find(|&u| {
            let c = im.pixel(u, y);
            c != Some(bg)
                && (y.saturating_sub(1)..(y + n + 1).min(im.height)).all(|v| im.pixel(u, v) == c)
        });
        let a = rail.map_or(t, |u| u + 1);
        if a >= x {
            return None;
        }
        let mut marks = BTreeSet::new();
        for v in y..y + n {
            for u in a..x {
                if im.pixel(u, v)? != bg {
                    marks.insert((u, v));
                }
            }
        }
        let l = marks.iter().map(|q| q.0).min()?;
        let r = marks.iter().map(|q| q.0).max()? + 1;
        let top = marks.iter().map(|q| q.1).min()?;
        let bottom = marks.iter().map(|q| q.1).max()? + 1;
        // Complete gutter one or more pixels on both sides, with actual
        // neighbouring mark close enough to have raised a boundary issue.
        if l <= a
            || r >= x
            || x - r >= n / 2
            || r - l > n
            || (l..r).any(|u| {
                y.checked_sub(1)
                    .is_some_and(|yy| im.pixel(u, yy) != Some(bg))
                    || (y + n < im.height && im.pixel(u, y + n) != Some(bg))
            })
        {
            return None;
        }
        let mut cols = vec![0u16; r - l];
        let mut hues = BTreeSet::new();
        for &(u, v) in &marks {
            let c = im.pixel(u, v)?;
            if Some(c) != shade {
                cols[u - l] |= 1 << (v - y);
                hues.insert(index_or_rgba(im, u, v));
            }
        }
        if cols.iter().all(|&v| v == 0) {
            return None;
        }
        let begin = cols.iter().position(|&v| v != 0)?;
        let end = cols.iter().rposition(|&v| v != 0)? + 1;
        let body = &cols[begin..end];
        // A canonical glyph/symbol with plausible source bearings is not a
        // drawing merely because it has bilateral strokes.
        if !cat.exact_shapes(p.line.size, body).is_empty()
            || (1..=p.line.size)
                .any(|advance| cat.measured_cell(p.line.size, body, advance).is_some())
        {
            return None;
        }
        let w = r - l;
        let h = bottom - top;
        if shade.is_none() {
            let head = h / 2 + 1;
            if hues.len() != 1
                || h % 2 != 1
                || head < 3
                || head > w
                || (w == head && rail.is_none())
            {
                return None;
            }
            let shaft = w - head;
            let reach = (0..h).filter(|&dy| marks.contains(&(l, top + dy))).count();
            if shaft > 0 && (reach == 0 || reach % 2 != 1 || reach >= h) {
                return None;
            }
            for dy in 0..h {
                for dx in 0..w {
                    let d = dy.abs_diff(h / 2);
                    let on = if dx < shaft {
                        d <= reach / 2
                    } else {
                        d + dx - shaft < head
                    };
                    if on != marks.contains(&(l + dx, top + dy)) {
                        return None;
                    }
                }
            }
        } else {
            // Independent multi-colour drawing: every original cast point
            // and only those points have the measured shadow of the source
            // row. Two colours absent from the caption rule out ordinary
            // same-ink artwork and simple glyph-shaped faults here.
            let pen: BTreeSet<_> = p
                .line
                .letters
                .iter()
                .filter(|g| g.hit.shape.area > 0)
                .flat_map(|g| {
                    g.hit
                        .shape
                        .columns
                        .iter()
                        .enumerate()
                        .flat_map(move |(dx, &c)| {
                            (0..usize::from(g.hit.shape.height))
                                .filter(move |&dy| c & (1 << dy) != 0)
                                .map(move |dy| (g.hit.left + dx, g.hit.top + dy as i32))
                        })
                })
                .filter_map(|(u, v)| Some(index_or_rgba(im, u, usize::try_from(v).ok()?)))
                .collect();
            if source_pen.colors.is_empty() || hues.difference(&pen).count() < 2 {
                return None;
            }
            let body_at = |u: usize, v: usize| {
                l <= u && u < r && y <= v && v < y + n && cols[u - l] & (1 << (v - y)) != 0
            };
            for v in y..(y + n + 1).min(im.height) {
                for u in l..=(r.min(im.width - 1)) {
                    let cast = u > 0 && v > 0 && body_at(u - 1, v - 1) && !body_at(u, v);
                    if (im.pixel(u, v) == shade) != cast {
                        return None;
                    }
                }
            }
        }
        let rect = Rect::new(l, top, r, bottom);
        let mut mask = PixelMask::zeros(rect).ok()?;
        for (u, v) in marks {
            mask.bits[(v - top) * w + u - l] = 1;
        }
        Some(RoleEvidence{kind:RoleKind::Decoration,rect:Some(rect),mask:Some(mask),
            detail:"adjacent independent source graphic: complete silhouette, colour, gutter and original pixels".into()})
    };
    verified().into_iter().collect()
}
/// A centred, multi-row caption can finish with a *single* graphic rather
/// than a repeated graphic or a bracketed slot. The entire original frame
/// supplies its separate geometric corroboration. Do not guess an isolated
/// icon, a damaged glyph, an off-centre element or a missing cast.
fn centered_terminal_art(
    im: &ScanImage,
    mut lines: Vec<Line>,
    cat: &super::glyph::GlyphCatalog,
) -> Vec<Line> {
    use unicode_general_category::{get_general_category, GeneralCategory::OtherSymbol};
    const N: usize = 12;
    if lines.len() < 2
        || lines.iter().any(|l| {
            l.size != N as u8
                || l.top < 0
                || l.strip
                || l.column_start != 0
                || l.column_end.is_some()
                || !l.unread.is_empty()
                || l.letters.iter().any(|g| g.unresolved)
                || l.text().contains(['←', '↑', '→', '↓'])
        })
    {
        return lines;
    }
    lines.sort_by_key(|l| l.top);
    if lines
        .windows(2)
        .any(|v| !(13..=17).contains(&(v[1].top - v[0].top)))
        || lines
            .iter()
            .filter(|l| l.text().chars().any(|c| ('ぁ'..='ゖ').contains(&c)))
            .count()
            * 2
            < lines.len()
    {
        return lines;
    }
    let Some(paper) = im.pixel(0, 0) else {
        return lines;
    };
    if paper.rgba[3] != 255 {
        return lines;
    }
    let bg = index_or_rgba(im, 0, 0);
    let mut band = vec![false; im.height];
    let mut lefts = vec![];
    for l in &lines {
        let top = l.top as usize;
        let Some(b) = top.checked_add(N).filter(|&b| b <= im.height) else {
            return lines;
        };
        band[top..(b + 1).min(im.height)].fill(true);
        let marks = (0..im.width)
            .filter(|&x| (top..(b + 1).min(im.height)).any(|y| im.pixel(x, y) != Some(paper)));
        let mut pos = marks;
        let Some(left) = pos.next() else { return lines };
        let right = pos.last().unwrap_or(left) + 1;
        if right - left <= N || (left + right).abs_diff(im.width) > N {
            return lines;
        }
        lefts.push(left);
    }
    if band
        .iter()
        .enumerate()
        .any(|(y, &covered)| !covered && (0..im.width).any(|x| im.pixel(x, y) != Some(paper)))
    {
        return lines;
    }
    for (l, &first) in lines.iter_mut().zip(&lefts) {
        let n = l.letters.len();
        let Some(last) = l.letters.last() else {
            continue;
        };
        let Some(v) = &last.variant else { continue };
        let known = get_general_category(v.ch) == OtherSymbol && v.ch != super::fields::INLINE;
        if n <= usize::from(known) + 1 || last.dy != 0 || (known && v.advance != N as i16) {
            continue;
        }
        let Some(left) = usize::try_from(if known { last.origin() } else { last.end() }).ok()
        else {
            continue;
        };
        let Some(right) = left.checked_add(N).filter(|&x| x <= im.width) else {
            continue;
        };
        if (first + right).abs_diff(im.width) > 2 {
            continue;
        }
        let top = l.top as usize;
        let r = Rect::new(left, top, right, top + N);
        if (right..im.width)
            .any(|x| (top..(top + N + 1).min(im.height)).any(|y| im.pixel(x, y) != Some(paper)))
        {
            continue;
        }
        let mut typed = l.clone();
        if known {
            typed.letters.pop();
        }
        let Some((p, pen, shade)) = row_paints(im, std::slice::from_ref(&typed), &[r]) else {
            continue;
        };
        if p != bg {
            continue;
        }
        let mut body = [0u16; N];
        let mut all = [0u16; N];
        let mut valid = true;
        for y in 0..N {
            for x in 0..N {
                let actual = index_or_rgba(im, left + x, top + y);
                let is_pen = actual == pen;
                if is_pen {
                    body[x] |= 1 << y;
                }
                let cast = x > 0 && y > 0 && body[x - 1] & (1 << (y - 1)) != 0 && !is_pen;
                if is_pen && (x + 1 == N || y + 1 == N)
                    || (!is_pen && !cast && actual != bg)
                    || (cast && actual != shade)
                {
                    valid = false;
                }
                if known && is_pen != glyph_ink_at(&last.hit, left + x, top + y) {
                    valid = false;
                }
                if is_pen || cast {
                    all[x] |= 1 << y;
                }
            }
        }
        if !valid || body.iter().all(|&c| c == 0) {
            continue;
        }
        let lo = body.iter().position(|&c| c != 0).unwrap();
        let hi = body.iter().rposition(|&c| c != 0).unwrap() + 1;
        let mask = &body[lo..hi];
        if !known {
            let area = body.iter().map(|c| c.count_ones() as usize).sum::<usize>();
            if 2 * area < N * (N - 1)
                || !body[..N - 1].iter().eq(body[..N - 1].iter().rev())
                || !cat.exact_shapes(N as u8, mask).is_empty()
                || cat.measured_cell(N as u8, mask, N as u8).is_some()
            {
                continue;
            }
            // A submask of any plausible full text glyph is a damaged
            // reading, not art. Check its original advance and bearing too.
            if cat.shapes.get(&(N as u8)).is_some_and(|set| {
                set.iter().any(|s| {
                    !s.clipped
                        && s.area >= area
                        && s.variants.iter().any(|q| {
                            if !q.ch.is_alphanumeric() || q.advance != N as i16 || q.bearing < 0 {
                                return false;
                            }
                            let a = q.bearing as usize;
                            a + s.columns.len() <= N
                                && (0..N).all(|x| {
                                    body[x]
                                        & !x.checked_sub(a)
                                            .and_then(|i| s.columns.get(i))
                                            .copied()
                                            .unwrap_or(0)
                                        == 0
                                })
                        })
                })
            }) {
                continue;
            }
        }
        let art = GlyphVariant {
            face: v.face,
            ch: super::fields::INLINE,
            bearing: 0,
            advance: N as i16,
            bold: false,
            cropped_bottom: vec![],
            missing_column: 0,
            kind: VariantKind::Exact,
        };
        let letter = Letter {
            hit: GlyphHit {
                top: l.top,
                baseline: l.top,
                line_size: N as u8,
                left,
                right,
                planes: vec![],
                shape: Arc::new(GlyphShape {
                    height: N as u8,
                    columns: all.to_vec(),
                    variants: vec![art.clone()],
                    area: all.iter().map(|c| c.count_ones() as usize).sum(),
                    anchor: false,
                    clipped: false,
                }),
            },
            variant: Some(art),
            dy: 0,
            unresolved: false,
        };
        if known {
            l.letters.pop();
        }
        l.letters.push(letter);
    }
    lines
}
fn bracket(ch: char) -> Option<char> {
    Some(match ch {
        '[' => ']',
        '［' => '］',
        '【' => '】',
        '「' => '」',
        '『' => '』',
        '(' => ')',
        '（' => '）',
        _ => return None,
    })
}
/// Source controls are separate rectangles, not translatable suffixes.
/// Syntax only proposes a boundary. Require actual glyphs on both sides
/// without shared strokes and an independent aligned control row
/// with uninterrupted local paper between the two aligned control rows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Widget {
    Rate,
    Unit,
    Framed,
    Selector,
}
struct Control {
    kind: Widget,
    spans: Vec<(usize, usize, bool)>,
    anchors: Vec<i32>,
}
fn cjk(c: char) -> bool {
    ('㐀'..='鿿').contains(&c)
}
fn ascii_unit(c: char) -> bool {
    c.is_ascii_alphabetic() || ('Ａ'..='Ｚ').contains(&c) || ('ａ'..='ｚ').contains(&c)
}
fn unit_value(cs: &[char]) -> bool {
    let i = cs
        .iter()
        .take_while(|c| c.is_ascii_digit() || ('０'..='９').contains(c))
        .count();
    i > 0 && i < cs.len() && cs[i..].iter().all(|&c| ascii_unit(c))
}
fn control(l: &Line) -> Option<Control> {
    if l.strip
        || !l.unread.is_empty()
        || l.letters
            .iter()
            .any(|q| q.unresolved || q.hit.shape.area == 0)
    {
        return None;
    }
    let cs = l
        .letters
        .iter()
        .map(|g| g.ch())
        .collect::<Option<Vec<_>>>()?;
    let n = cs.len();
    let ends =
        |v: &[(usize, usize, bool)]| v.iter().map(|&(a, _, _)| l.letters[a].origin()).collect();
    let spec = if let Some(i) = cs.iter().rposition(|c| matches!(*c, ':' | '：')) {
        if i == 0
            || i + 1 == n
            || !cs[..i]
                .iter()
                .any(|&c| cjk(c) || ('ぁ'..='ヺ').contains(&c))
        {
            return None;
        }
        let tail = &cs[i + 1..];
        let stars = tail.iter().all(|&c| c == '★')
            && l.letters[i + 1..].windows(2).all(|w| {
                w[0].hit.shape.columns == w[1].hit.shape.columns && w[0].end() == w[1].origin()
            });
        if !stars && !unit_value(tail) {
            return None;
        }
        let v = vec![(0, i + 1, false), (i + 1, n, true)];
        Control {
            kind: if stars { Widget::Rate } else { Widget::Unit },
            anchors: ends(&v),
            spans: v,
        }
    } else if n >= 4 && matches!(cs[0], '■' | '●' | '◆') {
        let j = cs[1..].iter().position(|&c| c == cs[0])? + 1;
        if j <= 1
            || j + 1 >= n
            || !cs[1..j].iter().any(|c| c.is_alphanumeric())
            || !cs[j + 1..].iter().all(|&c| cjk(c))
            || l.letters[0].hit.shape.columns != l.letters[j].hit.shape.columns
        {
            return None;
        }
        let v = vec![
            (0, 1, true),
            (1, j, false),
            (j, j + 1, true),
            (j + 1, n, false),
        ];
        Control {
            kind: Widget::Framed,
            anchors: ends(&v),
            spans: v,
        }
    } else if n >= 7 && matches!((cs[0], cs[n - 1]), ('<', '>') | ('＜', '＞')) {
        let i = cs.iter().position(|&c| matches!(c, '[' | '［'))?;
        let j = cs.iter().rposition(|&c| matches!(c, ']' | '］'))?;
        if i <= 1
            || j <= i + 1
            || j + 1 >= n - 1
            || cs
                .iter()
                .filter(|&&c| matches!(c, '[' | '［' | ']' | '］'))
                .count()
                != 2
            || !cs[1..i].iter().any(|c| c.is_alphanumeric())
            || !cs[i + 1..j].iter().all(|c| c.is_alphanumeric())
            || !cs[j + 1..n - 1].iter().any(|c| c.is_alphanumeric())
        {
            return None;
        }
        let v = vec![
            (0, 1, true),
            (1, i, false),
            (i, j + 1, false),
            (j + 1, n - 1, false),
            (n - 1, n, true),
        ];
        Control {
            kind: Widget::Selector,
            anchors: ends(&v),
            spans: v,
        }
    } else {
        return None;
    };
    for &(_, b, _) in &spec.spans[..spec.spans.len() - 1] {
        let (a, next) = (&l.letters[b - 1], &l.letters[b]);
        if a.end() > next.origin()
            || a.hit.right as i32 > next.origin()
            || (next.hit.left as i32) < a.end()
        {
            return None;
        }
    }
    Some(spec)
}
/// Observe the common paper of candidate controls independently of the
/// text/marker colours. Do not project across a border or use a matching
/// format on another screen region as evidence for a control.
fn control_surface(im: &ScanImage, l: &Line) -> Option<(Rect, super::types::PixelColor)> {
    let n = usize::from(l.size);
    let y = usize::try_from(l.top).ok()?;
    let x = usize::try_from(l.letters.first()?.origin()).ok()?;
    let end = usize::try_from(l.letters.last()?.end()).ok()?;
    let r = Rect::new(x, y, end, y.checked_add(n)?);
    if !r.within(im.width, im.height) {
        return None;
    }
    let mut occupied = vec![false; r.area()?];
    for g in &l.letters {
        for (dx, &col) in g.hit.shape.columns.iter().enumerate() {
            for dy in 0..usize::from(g.hit.shape.height) {
                if col & (1 << dy) == 0 {
                    continue;
                }
                let u = g.hit.left + dx;
                let v = usize::try_from(g.hit.top + dy as i32).ok()?;
                if !r.contains(u, v) {
                    return None;
                }
                for (xx, yy) in [(u, v), (u + 1, v + 1)] {
                    if r.contains(xx, yy) {
                        occupied[(yy - y) * r.width() + xx - x] = true;
                    }
                }
            }
        }
    }
    let mut paper = None;
    for (i, excluded) in occupied.into_iter().enumerate() {
        if !excluded {
            let c = im.pixel(x + i % r.width(), y + i / r.width())?;
            if c.rgba[3] != 255 || paper.is_some_and(|p| p != c) {
                return None;
            }
            paper = Some(c);
        }
    }
    Some((r, paper?))
}
fn neighboring_controls(
    im: &ScanImage,
    a: (Rect, super::types::PixelColor),
    b: (Rect, super::types::PixelColor),
) -> bool {
    let ((a, c), (b, d)) = if a.0.top <= b.0.top { (a, b) } else { (b, a) };
    if c != d
        || a.height() != b.height()
        || b.top <= a.top
        || b.top < a.bottom
        || b.top - a.top > 2 * a.height()
    {
        return false;
    }
    let x = a.left.min(b.left).saturating_sub(1);
    let end = (a.right.max(b.right) + 1).min(im.width);
    (a.bottom..b.top).all(|v| (x..end).all(|u| im.pixel(u, v) == Some(c)))
}
fn control_slots(im: &ScanImage, ls: Vec<Line>) -> Vec<Line> {
    let specs = ls.iter().map(control).collect::<Vec<_>>();
    let papers = specs
        .iter()
        .zip(&ls)
        .map(|(s, l)| s.as_ref().and_then(|_| control_surface(im, l)))
        .collect::<Vec<_>>();
    let mut out = vec![];
    for (i, line) in ls.iter().enumerate() {
        let Some(s) = &specs[i] else {
            out.push(line.clone());
            continue;
        };
        let sibling = specs.iter().enumerate().any(|(j, v)| {
            i != j
                && ls[j].top != line.top
                && ls[j].size == line.size
                && ls[j].text() != line.text()
                && v.as_ref().is_some_and(|o| {
                    s.kind == o.kind
                        && s.anchors.len() == o.anchors.len()
                        && s.anchors
                            .iter()
                            .zip(&o.anchors)
                            .all(|(a, b)| a.abs_diff(*b) <= 1)
                })
                && papers[i]
                    .zip(papers[j])
                    .is_some_and(|(a, b)| neighboring_controls(im, a, b))
        });
        // Accent colour alone is commonplace in prose. A single coloured
        // line has no independently measured control-row ownership here.
        if !sibling {
            out.push(line.clone());
            continue;
        }
        for &(a, b, _) in &s.spans {
            let mut l = line.clone();
            l.letters = l.letters[a..b].to_vec();
            let left = l.letters[0].origin().max(0) as usize;
            let right = l.letters.last().unwrap().end().max(0) as usize;
            if left >= right || right > im.width {
                continue;
            }
            l.column_start = left;
            l.column_end = Some(right);
            out.push(l);
        }
    }
    out
}
/// For diagnostics, a proven numeric-unit/rating slot and measured arrow /
/// paired bullets remain visible as protected records instead of disappearing.
pub(crate) fn reserved_control(i: usize, rows: &[super::types::ProvedLine]) -> bool {
    let p = &rows[i];
    let l = &p.line;
    if l.column_end.is_none() || l.letters.is_empty() || l.unread.len() > 0 {
        return false;
    }
    let chars = l.text().chars().collect::<Vec<_>>();
    let before = rows.iter().filter(|q| {
        q.line.top == l.top
            && q.line.column_end.is_some()
            && q.rect.right <= p.rect.left
            && q.rect.right.abs_diff(p.rect.left) <= usize::from(l.size) / 2
    });
    if chars.iter().all(|&c| c == '★') || unit_value(&chars) {
        return before.clone().any(|q| q.line.text().ends_with([':', '：']));
    }
    if chars.len() != 1 || !matches!(chars[0], '■' | '●' | '◆' | '<' | '>' | '＜' | '＞') {
        return false;
    }
    let paired = |c| match c {
        '<' => '>',
        '>' => '<',
        '＜' => '＞',
        '＞' => '＜',
        x => x,
    };
    rows.iter().any(|q| {
        q.rect != p.rect
            && q.line.top == l.top
            && q.line.size == l.size
            && q.line.column_end.is_some()
            && q.line.letters.len() == 1
            && q.line.letters[0].ch().is_some_and(|c| {
                let expected = paired(chars[0]);
                c == expected
                    || matches!(
                        (c, expected),
                        ('<', '＜') | ('＜', '<') | ('>', '＞') | ('＞', '>')
                    )
            })
    }) && rows.iter().any(|q| {
        q.line.top == l.top
            && q.line.column_end.is_some()
            && q.line.text().chars().any(char::is_alphanumeric)
    })
}
/// Literal bracket variants can disagree in codepoint while depicting
/// the same physical *kind* of control boundary. Folding these classes
/// proposes owners only: each Letter and its unresolved state is retained.
fn fence_kind(c: char) -> Option<(u8, bool)> {
    Some(match c {
        '[' | '［' => (0, true),
        ']' | '］' => (0, false),
        '【' => (1, true),
        '】' => (1, false),
        '(' | '（' => (2, true),
        ')' | '）' => (2, false),
        _ => return None,
    })
}
fn full_paper_gutter(im: &ScanImage, l: &Line, a: &Letter, b: &Letter) -> Option<(usize, usize)> {
    let n = usize::from(l.size);
    let y = usize::try_from(l.top).ok()?;
    if a.hit.right >= b.hit.left
        || b.hit.left > im.width
        || y + n > im.height
        || b.hit.left - a.hit.right < n
    {
        return None;
    }
    let bottom = (y + n + 1).min(im.height);
    // A row-varying paper is possible, but the entire actual interval
    // must contain identical source columns, beyond the preceding cast.
    let mut start = a.hit.right;
    let mut best = None;
    for x in a.hit.right + 1..=b.hit.left {
        if x == b.hit.left || (y..bottom).any(|yy| im.pixel(x, yy) != im.pixel(start, yy)) {
            if x - start >= n && best.is_none_or(|(p, q)| x - start > q - p) {
                best = Some((start, x))
            }
            start = x;
        }
    }
    best.filter(|&(x, r)| {
        if l.unread.iter().any(|q| q.left < r && x < q.right) {
            return false;
        }
        // Equal columns can also be a painted rule or a long horizontal
        // stroke. At each source row, the gutter's actual colour must be
        // witnessed independently in uninked bearings on both sides.
        let left = x.saturating_sub(n);
        let right = (r + n).min(im.width);
        let sample = |lo: usize, hi: usize, yy: usize, c: super::types::PixelColor| {
            (lo..hi).any(|u| {
                im.pixel(u, yy) == Some(c)
                    && !l.unread.iter().any(|q| q.contains(u, yy))
                    && !l.letters.iter().any(|g| {
                        glyph_ink_at(&g.hit, u, yy)
                            || (u > 0 && yy > 0 && glyph_ink_at(&g.hit, u - 1, yy - 1))
                    })
            })
        };
        (y..bottom).all(|yy| {
            im.pixel(x, yy)
                .is_some_and(|c| sample(left, x, yy, c) && sample(r, right, yy, c))
        })
    })
}
/// Recover independent measured button/selector slots before trying the
/// older literal paired-mark shortcut. A wide gap alone could be a space
/// in prose: require visible repeated closed units or the symmetric
/// physical selector frame around three separate actual portions.
fn raster_control_slots(im: &ScanImage, line: &Line) -> Option<Vec<Line>> {
    if line.strip {
        return None;
    }
    let letters = &line.letters;
    let glyphs = letters
        .iter()
        .enumerate()
        .filter(|(_, g)| g.hit.shape.area != 0)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    if glyphs.len() < 5 {
        return None;
    }
    let mut parts = Vec::new();
    let mut cuts = Vec::new();
    let mut start = glyphs[0];
    for w in glyphs.windows(2) {
        if let Some((l, r)) = full_paper_gutter(im, line, &letters[w[0]], &letters[w[1]]) {
            parts.push((start, w[0] + 1));
            cuts.push(l + (r - l) / 2);
            start = w[1];
        }
    }
    parts.push((start, glyphs.last()? + 1));
    if parts.len() < 2 {
        return None;
    }
    let closed = |a: usize, b: usize| {
        if b - a < 3 {
            return None;
        }
        let (kind, opening) = fence_kind(letters[a].ch()?)?;
        let (k, closing) = fence_kind(letters[b - 1].ch()?)?;
        (opening
            && !closing
            && kind == k
            && letters[a + 1..b - 1]
                .iter()
                .any(|g| g.hit.shape.area > 0 && g.ch().is_some_and(char::is_alphanumeric)))
        .then_some(kind)
    };
    let kinds = parts.iter().map(|&(a, b)| closed(a, b)).collect::<Vec<_>>();
    let independent_small = |a: usize, b: usize| {
        let cs = letters[a..b]
            .iter()
            .filter(|g| g.hit.shape.area > 0)
            .collect::<Vec<_>>();
        !cs.is_empty()
            && cs.len() <= 4
            && cs.iter().all(|g| g.ch().is_some_and(char::is_alphanumeric))
    };
    let n = i32::from(line.size);
    let repeated = kinds.iter().flatten().count() >= 2
        && kinds.windows(2).any(|v| v[0].is_some() && v[0] == v[1])
        && parts
            .iter()
            .enumerate()
            .all(|(i, &(a, b))| kinds[i].is_some() || independent_small(a, b));
    let left_arrow = |c: char| matches!(c, '<' | '＜');
    let right_arrow = |c: char| matches!(c, '>' | '＞');
    let selector = if parts.len() == 3 && kinds[1].is_some() {
        let (a, b) = parts[0];
        let (c, d) = parts[2];
        let x = letters[a].origin();
        let r = letters[d - 1].end();
        b - a >= 2
            && d - c >= 2
            && letters[a].ch().is_some_and(left_arrow)
            && letters[d - 1].ch().is_some_and(right_arrow)
            && x >= 0
            && x <= n / 2
            && r <= im.width as i32
            && r >= im.width as i32 - n / 2
            && independent_small(a + 1, b)
            && independent_small(c, d - 1)
            && letters[a].hit.right <= letters[a + 1].hit.left
            && letters[d - 2].hit.right <= letters[d - 1].hit.left
            && letters[a].end() <= letters[a + 1].origin() + 1
            && letters[d - 2].end() <= letters[d - 1].origin() + 1
    } else {
        false
    };
    if !repeated && !selector {
        return None;
    }
    // One real row containing multiple independently separated owners. A
    // cell may remain ambiguous/pending, but ambiguity is not a reason
    // to merge its raw pixels with the adjacent actual button.
    let mut spans = Vec::new();
    for (i, &(a, b)) in parts.iter().enumerate() {
        let l = if i == 0 {
            line.column_start
        } else {
            cuts[i - 1]
        };
        let r = if i + 1 == parts.len() {
            line.column_end
        } else {
            Some(cuts[i])
        };
        if selector && i == 0 {
            let end = letters[a + 1]
                .origin()
                .max(letters[a].hit.right as i32)
                .max(0) as usize;
            spans.push((a, a + 1, l, Some(end)));
            spans.push((a + 1, b, end, r));
        } else if selector && i + 1 == parts.len() {
            let start = letters[b - 1]
                .origin()
                .max(letters[b - 2].hit.right as i32)
                .max(0) as usize;
            spans.push((a, b - 1, l, Some(start)));
            spans.push((b - 1, b, start, Some(im.width)));
        } else {
            spans.push((a, b, l, r))
        }
    }
    let mut output = Vec::new();
    for (a, b, l, r) in spans {
        let mut v = line.clone();
        v.letters = letters[a..b].to_vec();
        // Inter-control metric spacer letters are not user text and own
        // no original ink. Only trim them at the witnessed cut itself.
        while v.letters.first().is_some_and(|g| g.hit.shape.area == 0) {
            v.letters.remove(0);
        }
        while v.letters.last().is_some_and(|g| g.hit.shape.area == 0) {
            v.letters.pop();
        }
        if v.letters.is_empty() {
            return None;
        }
        let limit = r.unwrap_or(im.width);
        if v.letters
            .iter()
            .any(|g| g.hit.shape.area != 0 && (g.hit.left < l || g.hit.right > limit))
        {
            return None;
        }
        if line
            .unread
            .iter()
            .any(|u| u.left < limit && l < u.right && (u.left < l || u.right > limit))
        {
            return None;
        }
        v.column_start = l;
        v.column_end = r;
        v.unread.retain(|u| u.left < limit && l < u.right);
        output.push(v);
    }
    Some(output)
}
fn closed_buttons(line: &Line) -> Option<Vec<Line>> {
    let mut i = 0;
    let mut parts = Vec::new();
    let ls = &line.letters;
    while i < ls.len() {
        while i < ls.len() && ls[i].ch()?.is_whitespace() {
            i += 1;
        }
        if i == ls.len() {
            break;
        }
        let closing = bracket(ls[i].ch()?)?;
        let j = ls
            .iter()
            .enumerate()
            .skip(i + 1)
            .find(|(_, c)| c.ch() == Some(closing))
            .map(|(j, _)| j)?;
        if j <= i + 1
            || ls[i + 1..j].iter().any(|c| {
                c.ch()
                    .is_none_or(|c| bracket(c).is_some() || "：:".contains(c))
            })
        {
            return None;
        }
        parts.push((i, j + 1));
        i = j + 1;
    }
    if parts.len() < 2 {
        return None;
    }
    Some(
        parts
            .into_iter()
            .map(|(a, b)| {
                let mut l = line.clone();
                l.letters = line.letters[a..b].to_vec();
                let x = l.letters.first().unwrap().origin().max(0) as usize;
                let r = l.letters.last().unwrap().end().max(0) as usize;
                l.column_start = x;
                l.column_end = Some(r);
                l.unread.retain(|v| v.left < r && x < v.right);
                l
            })
            .collect(),
    )
}
fn fixed_strip(lines: Vec<Line>, im: &ScanImage) -> Vec<Line> {
    let Some(base) = lines.first() else {
        return lines;
    };
    let size = base.size;
    let top = base.top;
    if im.height > 2 * usize::from(size)
        || im.width < 3 * im.height
        || lines
            .iter()
            .any(|l| l.top != top || size != l.size || l.column_end.is_some())
    {
        return lines;
    }
    let mut all: Vec<_> = lines.iter().flat_map(|l| l.letters.iter()).collect();
    all.sort_by_key(|l| l.hit.left);
    let mut starts: BTreeMap<char, Vec<usize>> = BTreeMap::new();
    for c in &all {
        if let Some(open) = c.ch().filter(|c| bracket(*c).is_some()) {
            starts.entry(open).or_default().push(c.hit.left);
        }
    }
    let Some(markers) = starts
        .values()
        .max_by_key(|v| v.len())
        .filter(|v| v.len() >= 3)
    else {
        return lines;
    };
    let step = markers[1] - markers[0];
    if step <= usize::from(size) * 2
        || im.width % step != 0
        || markers[0] % step >= usize::from(size)
        || markers.windows(2).any(|w| w[1] - w[0] != step)
    {
        return lines;
    }
    let mut cells = BTreeMap::<usize, Vec<Letter>>::new();
    for c in all {
        let slot = c.hit.left / step;
        if c.hit.right > (slot + 1) * step {
            return lines;
        }
        let group = cells.entry(slot).or_default();
        if let Some(prev) = group.last() {
            let gap = c.origin() - prev.end();
            if gap > i32::from(size) * 2 {
                return lines;
            }
            if gap > i32::from(size) / 2 && prev.ch() != Some('　') && c.ch() != Some('　') {
                if let Some(v) = space(
                    prev.end(),
                    gap,
                    top,
                    size,
                    c.variant.as_ref().map_or(0, |v| v.face),
                    '　',
                ) {
                    group.push(v);
                }
            }
        }
        group.push(c.clone());
    }
    if cells.len() != markers.len() {
        return lines;
    }
    cells
        .into_iter()
        .map(|(i, letters)| {
            let l = i * step;
            let r = l + step;
            let unread = lines
                .iter()
                .flat_map(|line| line.unread.iter())
                .filter(|q| l < q.right && q.left < r)
                .copied()
                .collect();
            Line {
                top,
                size,
                letters,
                column_start: l,
                column_end: Some(r),
                strip: true,
                unread,
            }
        })
        .collect()
}
pub(super) fn numeric_run(line: &Line) -> bool {
    let text = line.text();
    let mut cs = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<Vec<_>>();
    if cs.last().is_some_and(|c| !c.is_numeric()) {
        cs.pop();
    }
    !cs.is_empty()
        && cs
            .iter()
            .all(|c| c.is_numeric() || matches!(c, ',' | '.' | '，' | '．'))
}
/// Build ordered, still unproved line candidates inside exactly one ScanImage.
/// T is currently only used by the bounded-gap repair pass; a generic
/// argument lets a synthetic inventory exercise the same geometry path.
pub(crate) fn join(
    im: &ScanImage,
    hits: &[GlyphHit],
    catalog: &super::glyph::GlyphCatalog,
) -> Result<Vec<Line>> {
    let rows = by_baseline(im, hits)?;
    let mut choices = Vec::new();
    let mut values = Vec::new();
    for (&(top, size), row) in &rows {
        let intervals: Vec<_> = row
            .iter()
            .map(|h| Interval {
                left: h.left as i32,
                right: h.right as i32,
                area: h.shape.area as u32,
                anchor: h.shape.anchor,
            })
            .collect();
        let mut winners = Vec::new();
        for c in select_disjoint(&intervals) {
            let h = &row[c.index];
            if !h.shape.anchor
                && [top.checked_sub(1), top.checked_add(1)]
                    .into_iter()
                    .flatten()
                    .any(|y| {
                        rows.get(&(y, size)).is_some_and(|others| {
                            others
                                .iter()
                                .any(|o| o.shape.anchor && o.left <= h.left && o.right >= h.right)
                        })
                    })
            {
                continue;
            }
            // Search only hits intersecting this word, not all rows / the image.
            let first = row.partition_point(|v| v.left < h.left);
            let stop = row.partition_point(|v| v.left < h.right);
            winners.push((h.clone(), c.contested || decomposable(h, &row[first..stop])));
        }
        let mut start = 0;
        let mut begin = 0;
        for j in 1..=winners.len() {
            let last = j == winners.len();
            let mut rail = None;
            if !last {
                let (a, b) = (&winners[j - 1].0, &winners[j].0);
                rail = vertical_rail(
                    im,
                    a.right,
                    b.left,
                    top.max(0) as usize,
                    (top + i32::from(size)).max(0).min(im.height as i32) as usize,
                );
                if rail.is_none() && (b.left <= a.right + 1 || gap_min(a, b) <= i64::from(size) / 2)
                {
                    continue;
                }
            }
            let slice = &winners[start..j];
            let end = rail.map(|(left, _)| left);
            if let Some(line) = make_line(im, slice, top, size, begin, end) {
                if slice.iter().any(|(h, _)| strong_letter(h)) {
                    let score = slice
                        .iter()
                        .map(|(h, _)| {
                            h.shape.area + usize::from(size) * usize::from(h.shape.anchor)
                        })
                        .sum::<usize>();
                    choices.push((score, line));
                } else if slice.len() >= 2 && numeric_run(&line) {
                    values.push(line);
                }
            }
            if !last {
                begin = rail.map_or(0, |(_, right)| right);
            }
            start = j;
        }
    }
    choices.sort_by_key(|(score, l)| (std::cmp::Reverse(*score), l.rect(), l.text()));
    let mut selected: Vec<Rect> = Vec::new();
    let mut lines = Vec::new();
    for (_, line) in choices {
        let r = line.rect().unwrap();
        let mut anchors = line.letters.iter().filter(|l| l.hit.shape.anchor);
        let Some(a) = anchors.next() else { continue };
        let end = anchors.last().map_or(a.hit.right, |x| x.hit.right);
        let strong = Rect::new(a.hit.left, r.top, end, r.bottom);
        if selected.iter().any(|&o| {
            strong.intersect(o).is_some_and(|q| {
                q.width() * 2 >= strong.width().min(o.width())
                    && q.height() * 2 >= strong.height().min(o.height())
            })
        }) {
            continue;
        }
        selected.push(r);
        lines.push(line);
    }
    // A weak standalone price never seeds a text search. Its repeated right
    // edge and measured suffix identify a reserved value slot across rows.
    let mut numeric_keys = BTreeMap::<(u8, usize, char), BTreeSet<i32>>::new();
    for v in &values {
        let last = v.letters.last().unwrap();
        numeric_keys
            .entry((v.size, last.hit.right, last.ch().unwrap_or(' ')))
            .or_default()
            .insert(v.top);
    }
    for mut v in values {
        let last = v.letters.last().unwrap();
        if numeric_keys[&(v.size, last.hit.right, last.ch().unwrap_or(' '))].len() >= 2
            && lines.iter().any(|other| {
                other.top == v.top && other.rect().unwrap().right <= v.letters[0].hit.left
            })
        {
            let left = v.letters[0].origin().max(0) as usize;
            for l in &mut lines {
                if l.top == v.top && l.rect().unwrap().right <= left {
                    l.column_end = Some(l.column_end.map_or(left, |x| x.min(left)));
                }
            }
            v.column_start = left;
            v.column_end = Some(last.end().max(0) as usize);
            lines.push(v);
        }
    }
    let joined = aligned_runs(im, stepped(lines))
        .into_iter()
        .map(|l| metric_marks(im, gap_marks(im, l, catalog), catalog))
        .collect();
    let mut lines: Vec<_> = control_slots(
        im,
        fixed_strip(
            centered_terminal_art(im, repeated_art(im, joined, catalog), catalog),
            im,
        ),
    )
    .into_iter()
    .flat_map(|l| {
        raster_control_slots(im, &l)
            .or_else(|| closed_buttons(&l))
            .unwrap_or_else(|| vec![l])
    })
    .collect();
    if lines.len() == 1 && !lines[0].strip && lines[0].column_end.is_none() {
        let source = &lines[0];
        let mut initial = None;
        for i in 0..source.letters.len().saturating_sub(1) {
            let mut tail = source.clone();
            tail.letters = source.letters[i..].to_vec();
            if let Some(c) = clipped_initial(im, &tail, catalog) {
                if source.letters[..i]
                    .iter()
                    .all(|v| c.hit.left <= v.hit.left && v.hit.right <= c.hit.right)
                {
                    let bounds = c.hit.rect();
                    tail.letters.insert(0, c);
                    tail.unread.retain(|r| !bounds.contains_rect(*r));
                    initial = Some(tail);
                    break;
                }
            }
            // A previous full measured cell cannot be a fragment of the
            // single missing initial slot before any later anchor.
            if i > 0
                && source.letters[i]
                    .hit
                    .left
                    .saturating_sub(source.letters[0].hit.left)
                    >= usize::from(source.size)
            {
                break;
            }
        }
        if let Some(line) = initial {
            lines[0] = line;
        }
    }
    lines.sort_by_key(|l| (l.top, l.letters.first().map(|c| c.hit.left)));
    Ok(lines)
}

#[cfg(test)]
mod initial_tests {
    use super::super::{
        glyph::{GlyphCatalog, GlyphCell},
        locator,
        types::*,
    };
    use super::*;
    fn test_cell(ch: char, seed: usize) -> GlyphCell {
        let mut cols = vec![0u16; 12];
        for x in 1..10 {
            for y in 1..10 {
                if (x * 17 + y * 13 + x * y * 3 + seed * (x + 2 * y + 5)) % 19 < 8 {
                    cols[x] |= 1 << y;
                }
            }
        }
        cols[1] |= 0x12;
        GlyphCell {
            face: 2,
            ch,
            height: 12,
            columns: cols,
        }
    }
    #[test]
    fn independent_button_owners_use_full_paper_gutters_not_raw_bracket_spelling() {
        use super::super::{fields, paper};
        let mut cells = "赤青山川海雪重さ文中"
            .chars()
            .enumerate()
            .map(|(i, c)| test_cell(c, i + 2))
            .collect::<Vec<_>>();
        // Deliberately distinct raw bracket codepoints have wide bearings.
        // Their physically large gap is not a distance between nominal
        // glyph origins; the older literal pairing would keep them joined.
        for (ch, left, bits) in [
            ('[', 8, 0b0111111110u16),
            ('［', 8, 0b0111111100),
            (']', 1, 0b0111111110),
            ('］', 1, 0b0111111100),
        ] {
            let mut cols = vec![0; 12];
            cols[left] = bits;
            cols[left + 1] = bits & 0b0100000010;
            cols[left + 2] = 0b0100000010;
            cells.push(GlyphCell {
                face: 2,
                ch,
                height: 12,
                columns: cols,
            });
        }
        for mode in 0..3 {
            let mut fonts = cells.clone();
            if mode == 2 {
                let open = fonts.iter().find(|g| g.ch == '[').unwrap().columns.clone();
                let close = fonts.iter().find(|g| g.ch == ']').unwrap().columns.clone();
                fonts.iter_mut().find(|g| g.ch == '［').unwrap().columns = open;
                fonts.iter_mut().find(|g| g.ch == '］').unwrap().columns = close;
            }
            let cat = GlyphCatalog::from_cells(fonts.clone(), vec![]);
            let (w, h) = (204usize, 16usize);
            let y = 2;
            let texts = ["[赤青］", "［山川]", "[海雪］"];
            let starts = [8usize, 60, 112];
            let mut mask = vec![false; w * h];
            for (x, text) in starts.into_iter().zip(texts) {
                for (i, ch) in text.chars().enumerate() {
                    let g = fonts.iter().find(|g| g.ch == ch).unwrap();
                    for (dx, &bits) in g.columns.iter().enumerate() {
                        for dy in 0..12 {
                            if bits & (1 << dy) != 0 {
                                mask[(y + dy) * w + x + 12 * i + dx] = true;
                            }
                        }
                    }
                }
            }
            if mode == 1 {
                for y in 3..11 {
                    for x in 51..60 {
                        mask[y * w + x] = (x + y) % 3 != 0;
                    }
                }
            }
            let pal = vec![[18, 22, 30, 255], [230, 220, 190, 255], [48, 49, 52, 255]];
            let ix = (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| {
                    if mask[y * w + x] {
                        1
                    } else if x > 0 && y > 0 && mask[(y - 1) * w + x - 1] {
                        2
                    } else {
                        0
                    }
                })
                .collect::<Vec<u8>>();
            let im = ScanImage::new(
                w,
                h,
                ix.iter().map(|&i| pal[i as usize]).collect(),
                Some(ix),
                pal,
                true,
                FrameTransform {
                    origin_x: 0,
                    origin_y: 0,
                    scale: 1,
                },
            )
            .unwrap();
            let hits = locator::locate(&im, &cat).unwrap();
            let rows = join(&im, &hits, &cat).unwrap();
            if mode == 0 {
                assert_eq!(
                    rows.len(),
                    3,
                    "{:?}",
                    rows.iter().map(|l| l.text()).collect::<Vec<_>>()
                );
                assert!(
                    rows.iter().zip(texts).all(|(r, t)| r.text() == t),
                    "no bracket normalization {:?}",
                    rows.iter().map(|l| l.text()).collect::<Vec<_>>()
                );
            } else if mode == 2 {
                assert_eq!(
                    rows.len(),
                    3,
                    "one codepoint ambiguity must not merge physical owners"
                );
                assert!(
                    rows.iter().any(|r| r.letters.iter().any(|g| g.unresolved)),
                    "do not guess same-shape spelling"
                );
            }
            let proved = rows
                .iter()
                .map(|l| {
                    paper::prove_line(&im, l, &SystemTables::default(), "separate buttons fixture")
                })
                .collect();
            let fs = fields::fields(&im, proved, &[]).unwrap();
            if mode == 0 {
                assert_eq!(fs.len(), 3);
                assert!(
                    fs.iter().all(|f| f.status == FieldStatus::Confirmed),
                    "{:?}",
                    fs.iter()
                        .map(|p| (&p.text, p.status, &p.issues))
                        .collect::<Vec<_>>()
                );
            } else if mode == 1 {
                assert!(!fs
                    .iter()
                    .any(|f| f.status == FieldStatus::Confirmed && f.text == texts[0]));
            } else {
                assert!(fs.iter().any(|f| f.status == FieldStatus::Pending));
            }
        }
    }
    #[test]
    fn the_physical_selector_edges_own_arrows_separately_from_three_labels() {
        use super::super::{fields, paper};
        let mut cells = "赤青山川海雪<>＜＞"
            .chars()
            .enumerate()
            .map(|(i, c)| test_cell(c, i + 2))
            .collect::<Vec<_>>();
        for (ch, left, bits) in [('[', 8, 0b0111111110u16), ('］', 1, 0b0111111100)] {
            let mut cols = vec![0; 12];
            cols[left] = bits;
            cols[left + 1] = bits & 0b0100000010;
            cols[left + 2] = 0b0100000010;
            cells.push(GlyphCell {
                face: 2,
                ch,
                height: 12,
                columns: cols,
            });
        }
        let cat = GlyphCatalog::from_cells(cells.clone(), vec![]);
        let (w, h) = (200usize, 16usize);
        let y = 2;
        let middle = "[海雪赤青山川海雪］";
        for paired in [true, false] {
            let mut ink = vec![false; w * h];
            let tail = if paired { "山川＞" } else { "山川青" };
            for (x, text) in [(0, "<赤青"), (40, middle), (164, tail)] {
                for (i, ch) in text.chars().enumerate() {
                    let g = cells.iter().find(|g| g.ch == ch).unwrap();
                    for (dx, &bits) in g.columns.iter().enumerate() {
                        for dy in 0..12 {
                            if bits & (1 << dy) != 0 {
                                ink[(y + dy) * w + x + 12 * i + dx] = true;
                            }
                        }
                    }
                }
            }
            let pal = vec![[18, 22, 30, 255], [230, 220, 190, 255], [48, 49, 52, 255]];
            let ix = (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| {
                    if ink[y * w + x] {
                        1
                    } else if x > 0 && y > 0 && ink[(y - 1) * w + x - 1] {
                        2
                    } else {
                        0
                    }
                })
                .collect::<Vec<u8>>();
            let im = ScanImage::new(
                w,
                h,
                ix.iter().map(|&i| pal[i as usize]).collect(),
                Some(ix),
                pal,
                true,
                FrameTransform {
                    origin_x: 0,
                    origin_y: 0,
                    scale: 1,
                },
            )
            .unwrap();
            let hs = locator::locate(&im, &cat).unwrap();
            let ls = join(&im, &hs, &cat).unwrap();
            let ps = ls
                .iter()
                .map(|l| {
                    paper::prove_line(
                        &im,
                        l,
                        &SystemTables::default(),
                        "physical selector fixture",
                    )
                })
                .collect();
            let fs = fields::fields(&im, ps, &[]).unwrap();
            if paired {
                for t in ["赤青", middle, "山川"] {
                    assert!(
                        fs.iter()
                            .any(|f| f.text == t && f.status == FieldStatus::Confirmed),
                        "{t} {:?}",
                        fs.iter()
                            .map(|f| (&f.text, f.status, &f.issues))
                            .collect::<Vec<_>>()
                    );
                }
                for t in ["<", "＞"] {
                    assert!(fs
                        .iter()
                        .any(|f| f.text == t && f.status == FieldStatus::Protected));
                }
            } else {
                assert!(!fs
                    .iter()
                    .any(|f| f.text == "<" && f.status == FieldStatus::Protected));
            }
        }
    }
    #[test]
    fn bounded_prefix_trace_reports_the_actual_veto_without_changing_it() {
        let g = test_cell('木', 4);
        let cat = GlyphCatalog::from_cells(vec![g.clone()], vec![]);
        let n = 12;
        let mut ix = vec![0u8; n * n];
        for (x, &col) in g.columns.iter().enumerate() {
            for y in 0..n {
                if col & (1 << y) != 0 {
                    ix[y * n + x] = 1 + ((x + y) % 3) as u8
                }
            }
        }
        let pal = vec![
            [20, 22, 24, 255],
            [220, 180, 190, 255],
            [180, 90, 110, 255],
            [60, 130, 160, 255],
        ];
        let im = ScanImage::new(
            n,
            n,
            ix.iter().map(|&i| pal[i as usize]).collect(),
            Some(ix),
            pal,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap();
        assert!(possible_prefix_glyph(&im, &cat, &g.columns, n));
        assert!(take_prefix_veto_trace().is_none());
        start_prefix_veto_trace(true);
        assert!(possible_prefix_glyph(&im, &cat, &g.columns, n));
        let v = take_prefix_veto_trace().unwrap();
        assert_eq!(v.len(), 1);
        assert!(v[0]["actual_loaded_variants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["ch"] == "木"));
        assert!(v[0]["intersection_points"].as_u64().unwrap() > 0);
        assert!(v[0]["slot_original_columns"].is_array());
        start_prefix_veto_trace(false);
        assert!(possible_prefix_glyph(&im, &cat, &g.columns, n));
        assert!(take_prefix_veto_trace().is_none());
    }
    #[test]
    fn a_full_height_original_illustration_has_its_own_color_and_cast() {
        use super::super::{fields, paper};
        let glyphs = "道標確認装備変更木"
            .chars()
            .enumerate()
            .map(|(i, c)| test_cell(c, i + 2))
            .collect::<Vec<_>>();
        let cat = GlyphCatalog::from_cells(glyphs.clone(), vec![]);
        let (w, h) = (80usize, 12usize);
        for (id, text) in [(0, "道標確認"), (1, "装備変更")] {
            for kind in 0..7 {
                let mut primary = vec![false; w * h];
                for (i, c) in text.chars().enumerate() {
                    let g = glyphs.iter().find(|g| g.ch == c).unwrap();
                    for (x, &bits) in g.columns.iter().enumerate() {
                        for y in 0..h {
                            if bits & (1 << y) != 0 {
                                primary[y * w + 14 + 12 * i + x] = true;
                            }
                        }
                    }
                }
                let mut ix = vec![0u8; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let i = y * w + x;
                        ix[i] = if primary[i] {
                            1
                        } else if x > 0 && y > 0 && primary[i - w - 1] {
                            2
                        } else {
                            0
                        };
                    }
                }
                let mut art = vec![0u8; w * h];
                // 0: independent shadowless picture touching left image edge;
                // 1: same picture with its own cast; 2: true font/colour;
                // 3: damaged multicolour font; 4: damaged same-ink font;
                // 5: real artwork but it crosses the original paper gutter;
                // 6: plain text without a preceding object.
                if (2..=4).contains(&kind) {
                    let g = glyphs.iter().find(|g| g.ch == '木').unwrap();
                    let mut removed = false;
                    for (x, &bits) in g.columns.iter().enumerate() {
                        for y in 0..h {
                            if bits & (1 << y) == 0 {
                                continue;
                            }
                            if kind >= 3 && y > 2 && x > 2 && !removed {
                                removed = true;
                                continue;
                            }
                            art[y * w + x] = if kind == 4 {
                                1
                            } else {
                                3 + ((x + 2 * y) % 3) as u8
                            };
                        }
                    }
                } else if kind != 6 {
                    for y in 1usize..10 {
                        for x in 0usize..10 {
                            if if id == 0 {
                                x.abs_diff(4) + y.abs_diff(5) <= 6
                            } else {
                                (x <= 7 && (2..=8).contains(&y))
                                    || (x <= 2)
                                    || (x == 8 && (4..=6).contains(&y))
                            } {
                                art[y * w + x] = 3 + ((x * 3 + y + id) % 3) as u8;
                            }
                        }
                    }
                    art[5 * w] = 3;
                    art[6 * w] = 4;
                    if kind == 5 {
                        for x in 11..15 {
                            art[5 * w + x] = 4;
                        }
                    }
                }
                if matches!(kind, 1..=5) {
                    for y in (1..h).rev() {
                        for x in (1..w).rev() {
                            let i = y * w + x;
                            if art[i] == 0 && art[i - w - 1] != 0 {
                                art[i] = 2;
                            }
                        }
                    }
                }
                for (dst, &src) in ix.iter_mut().zip(&art) {
                    if src != 0 {
                        *dst = src
                    }
                }
                let pal = vec![
                    [24, 35, 40, 255],
                    [230, 222, 200, 255],
                    [63, 68, 61, 255],
                    [170, 52, 101, 255],
                    [38, 158, 199, 255],
                    [192, 178, 62, 255],
                ];
                let im = ScanImage::new(
                    w,
                    h,
                    ix.iter().map(|&i| pal[i as usize]).collect(),
                    Some(ix.clone()),
                    pal,
                    true,
                    FrameTransform {
                        origin_x: 0,
                        origin_y: 0,
                        scale: 1,
                    },
                )
                .unwrap();
                let hit = locator::locate(&im, &cat).unwrap();
                let lines = join(&im, &hit, &cat).unwrap();
                let ps = lines
                    .iter()
                    .map(|line| {
                        let mut proof = paper::prove_line(
                            &im,
                            line,
                            &SystemTables::default(),
                            "generated original strip",
                        );
                        let guards = edge_guards(&im, &proof, &cat);
                        if matches!(kind, 0 | 1) && proof.line.text() == text {
                            assert_eq!(guards.len(), 1, "{id} {kind}");
                            assert_eq!(guards[0].kind, RoleKind::Decoration);
                            let m = guards[0].mask.as_ref().unwrap();
                            for y in 0..h {
                                for x in 0..w {
                                    assert_eq!(
                                        m.get(x, y),
                                        art[y * w + x] != 0,
                                        "{id} {kind} {x} {y}"
                                    );
                                }
                            }
                        }
                        proof.protected.extend(guards);
                        proof
                    })
                    .collect();
                let fs = fields::fields(&im, ps, &[]).unwrap();
                let full = fs
                    .iter()
                    .find(|f| f.status == FieldStatus::Confirmed && f.text == text);
                if matches!(kind, 0 | 1 | 6) {
                    let full = full.unwrap_or_else(|| panic!("missing {id} {kind}: {:?}", fs));
                    assert_eq!(full.rect.left, 14);
                    assert!(full.lines.iter().all(|p| p.ink.rect.left >= 14));
                } else {
                    assert!(
                        full.is_none(),
                        "a neighbouring font or unclosed gutter cannot be discarded: {id} {kind}"
                    );
                }
            }
        }
    }
    #[test]
    fn a_centered_terminal_ornament_stays_one_original_inside_the_whole_caption() {
        use super::super::{fields, paper};
        let glyphs = "森あ道雨ゆ庭♪"
            .chars()
            .enumerate()
            .map(|(i, c)| test_cell(c, i + 2))
            .collect::<Vec<_>>();
        let cat = GlyphCatalog::from_cells(glyphs.clone(), vec![]);
        let (w, h) = (96, 36);
        for (kind, shift, damaged, expected) in [
            ("unknown", 0, false, Some("森あ道\n雨ゆ庭￼")),
            ("known", 0, false, Some("森あ道\n雨ゆ庭￼")),
            ("font", 0, false, Some("森あ道\n雨ゆ庭森")),
            ("unknown", 4, false, None),
            ("unknown", 0, true, None),
        ] {
            let mut pen = vec![false; w * h];
            let ax = 60 + shift;
            let sy = 18;
            for (x, y, text) in [
                (30, 2, "森あ道"),
                (24 + shift, sy, "雨ゆ庭"),
                (
                    ax,
                    sy,
                    if kind == "known" {
                        "♪"
                    } else if kind == "font" {
                        "森"
                    } else {
                        ""
                    },
                ),
            ] {
                for (i, ch) in text.chars().enumerate() {
                    let shape = glyphs.iter().find(|g| g.ch == ch).unwrap();
                    for (dx, &col) in shape.columns.iter().enumerate() {
                        for dy in 0..12 {
                            if col & (1 << dy) != 0 {
                                pen[(y + dy) * w + x + i * 12 + dx] = true;
                            }
                        }
                    }
                }
            }
            if kind == "unknown" {
                for dy in 0usize..11 {
                    for dx in 0usize..11 {
                        if dy.abs_diff(5) + dx.abs_diff(5) <= 7 {
                            pen[(sy + dy) * w + ax + dx] = true;
                        }
                    }
                }
            }
            let mut ix = vec![0u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    ix[i] = if pen[i] {
                        1
                    } else if x > 0 && y > 0 && pen[i - w - 1] {
                        2
                    } else {
                        0
                    };
                }
            }
            if damaged {
                let (x, y) = (sy..sy + 12)
                    .flat_map(|y| (ax..ax + 12).map(move |x| (x, y)))
                    .find(|(x, y)| ix[y * w + x] == 2)
                    .unwrap();
                ix[y * w + x] = 0;
            }
            let pal = vec![[18, 24, 30, 255], [242, 230, 215, 255], [66, 70, 79, 255]];
            let im = ScanImage::new(
                w,
                h,
                ix.iter().map(|&v| pal[usize::from(v)]).collect(),
                Some(ix.clone()),
                pal,
                true,
                FrameTransform {
                    origin_x: 0,
                    origin_y: 0,
                    scale: 1,
                },
            )
            .unwrap();
            let hits = locator::locate(&im, &cat).unwrap();
            let lines = join(&im, &hits, &cat).unwrap();
            let proofs = lines
                .iter()
                .map(|l| paper::prove_line(&im, l, &SystemTables::default(), "full caption"))
                .collect();
            let f = fields::fields(&im, proofs, &[]).unwrap();
            assert_eq!(f.len(), 1);
            assert_eq!(f[0].kind, FieldKind::Paragraph);
            assert_eq!(
                f[0].status == FieldStatus::Confirmed,
                expected.is_some(),
                "{kind} {:?}",
                f[0].issues
            );
            if let Some(s) = expected {
                assert_eq!(f[0].text, s);
                if kind != "font" {
                    let layer = f[0].lines[1]
                        .layers
                        .iter()
                        .find(|l| l.kind == LayerKind::InlineArt)
                        .unwrap();
                    for y in 0..h {
                        for x in 0..w {
                            assert_eq!(
                                layer.mask.get(x, y),
                                x >= ax
                                    && x < ax + 12
                                    && y >= sy
                                    && y < sy + 12
                                    && ix[y * w + x] != 0
                            );
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn a_complete_proportional_period_uses_both_original_same_row_pens() {
        use super::super::{fields, paper};
        let mut base = "森高道雨雪123"
            .chars()
            .enumerate()
            .map(|(i, ch)| {
                let w = if ch.is_ascii_digit() { 6 } else { 12 };
                let mut columns = vec![0u16; w];
                let mut state = (i as u32 + 20).wrapping_mul(0x9e3779b9);
                for y in 1..10 {
                    for x in 1..w - 1 {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        if state % 5 < 2 {
                            columns[x] |= 1 << y;
                        }
                    }
                }
                columns[1] |= (1 << 1) | (1 << 9);
                columns[w - 2] |= 1 << 9;
                GlyphCell {
                    face: 3,
                    ch,
                    height: 12,
                    columns,
                }
            })
            .collect::<Vec<_>>();
        base.push(GlyphCell {
            face: 3,
            ch: '.',
            height: 12,
            columns: vec![0, 1 << 9],
        });
        base.push(GlyphCell {
            face: 3,
            ch: '・',
            height: 12,
            columns: vec![0, 3 << 5, 3 << 5, 0, 0, 0],
        });
        for (mode, word, confirmed) in [
            (0, "森高1.2道", Some("森高1.2道")),
            (0, "雨雪3.", Some("雨雪3.")),
            (0, "森高・道", Some("森高・道")),
            (1, "森高1.2道", Some("森高1.2道")),
            (2, "森高1.2道", None),
            (3, "森高1.2道", None),
            (4, "森高1.2道", None),
            (5, "森高1.2道", Some("森高12道")),
            (6, "森高1.2道", None),
            (7, "森高1.2道", None),
            (8, "森高1.2道", None),
            (9, "森高1.2道", Some("森高1.2道")),
        ] {
            let mut cells = base.clone();
            if matches!(mode, 6 | 8 | 9) {
                cells.push(GlyphCell {
                    face: if mode == 6 { 3 } else { 4 },
                    ch: if mode == 9 { '.' } else { 'x' },
                    height: 12,
                    columns: vec![0, 1 << 9],
                });
            }
            let cat = GlyphCatalog::from_cells(cells.clone(), vec![]);
            let (w, h) = (100usize, 25usize);
            let mut x = 9;
            let top = 4;
            let mut body = vec![0u8; w * h];
            let mut marks = vec![];
            for ch in word.chars() {
                let g = cells.iter().find(|g| g.ch == ch).unwrap();
                for (dx, &c) in g.columns.iter().enumerate() {
                    for dy in 0..12 {
                        if c & (1u16 << dy) == 0 || ch == '.' && mode == 5 {
                            continue;
                        }
                        let actual_y = if ch == '.' && mode == 3 { dy - 1 } else { dy };
                        let color = if mode == 1 {
                            2
                        } else if ch == '.' && mode == 2 {
                            6
                        } else if ch == '2' && mode == 7 {
                            14 + dy as u8
                        } else {
                            2 + dy as u8
                        };
                        body[(top + actual_y) * w + x + dx] = color;
                        if ch == '.' {
                            marks.push((x + dx, top + actual_y, color))
                        }
                    }
                }
                if ch == '.' && mode == 4 {
                    body[(top + 4) * w + x] = 6
                }
                x += g.columns.len();
            }
            let mut pal = vec![[65, 12, 8, 255], [0, 0, 0, 255]];
            pal.extend((0..12).map(|i| [248 - 3 * i, 248 - 3 * i, 248 - 3 * i, 255]));
            pal.extend((0..12).map(|i| [170, 205 - 5 * i, 240 - 4 * i, 255]));
            let ix = (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| {
                    if body[y * w + x] != 0 {
                        body[y * w + x]
                    } else if x > 0 && y > 0 && body[(y - 1) * w + x - 1] != 0 {
                        1
                    } else {
                        0
                    }
                })
                .collect::<Vec<_>>();
            let im = ScanImage::new(
                w,
                h,
                ix.iter().map(|&i| pal[i as usize]).collect(),
                Some(ix),
                pal,
                true,
                FrameTransform {
                    origin_x: 0,
                    origin_y: 0,
                    scale: 1,
                },
            )
            .unwrap();
            let hits = locator::locate(&im, &cat).unwrap();
            let lines = join(&im, &hits, &cat).unwrap();
            assert!(
                hits.iter().all(|g| g.shape.area > 1),
                "one original dot must never seed a line"
            );
            let proved = lines
                .iter()
                .map(|l| {
                    paper::prove_line(&im, l, &SystemTables::default(), "gradient metric fixture")
                })
                .collect();
            let fs = fields::fields(&im, proved, &[]).unwrap();
            if let Some(text) = confirmed {
                let p = fs
                    .iter()
                    .find(|p| p.status == FieldStatus::Confirmed && p.text == text)
                    .unwrap_or_else(|| {
                        panic!(
                            "{mode} {word}: {:?}",
                            fs.iter()
                                .map(|p| (&p.text, p.status, &p.issues))
                                .collect::<Vec<_>>()
                        )
                    });
                for &(x, y, color) in &marks {
                    let l = &p.lines[0];
                    assert!(l.ink.get(x, y));
                    let glyph = l
                        .line
                        .letters
                        .iter()
                        .find(|g| g.hit.shape.area == 1 && g.hit.rect().contains(x, y))
                        .unwrap();
                    assert_eq!(glyph.ch(), Some('.'));
                    assert_eq!(glyph.variant.as_ref().unwrap().advance, 2);
                    assert_eq!(im.pixel(x, y).unwrap().index, Some(color));
                }
            } else {
                assert!(
                    !fs.iter().any(|p| p.status == FieldStatus::Confirmed),
                    "{mode} wrongly formal: {:?}",
                    fs.iter()
                        .map(|p| (&p.text, p.status, &p.issues))
                        .collect::<Vec<_>>()
                );
                if matches!(mode, 6 | 8) {
                    assert!(lines
                        .iter()
                        .flat_map(|l| &l.letters)
                        .any(|g| g.hit.shape.area == 1
                            && g.unresolved
                            && g.hit.shape.variants.iter().any(|v| v.ch == 'x')));
                }
            }
        }
    }
    #[cfg(windows)]
    #[test]
    fn real_ms_pgothic_twelve_pixel_gradient_period_obeys_loaded_raw_cell() {
        use super::super::{fields, paper};
        let path = std::env::var_os("WINDY_TEST_MODULES")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules")
            });
        let cat = GlyphCatalog::build(&path).unwrap();
        let pick = |ch| {
            cat.cells
                .iter()
                .find(|g| g.face == 3 && g.height == 12 && g.ch == ch)
                .unwrap()
        };
        let dot = pick('.');
        assert_eq!(
            dot.columns,
            vec![0, 1 << 9],
            "actual provider is the real installed proportional cell"
        );
        let digits = ['2', '3', '4', '5', '1', '0']
            .into_iter()
            .filter(|&c| {
                let g = pick(c);
                g.columns.len() == 6 && g.columns.iter().any(|v| v & (1 << 9) != 0)
            })
            .take(2)
            .collect::<Vec<_>>();
        assert_eq!(
            digits.len(),
            2,
            "two measured real digits must supply same-y primary evidence"
        );
        let word = format!("森高{}.{}道", digits[0], digits[1]);
        let (w, h) = (104usize, 24usize);
        let top = 4;
        for mode in 0..4 {
            let mut x = 9;
            let mut mark = None;
            let mut body = vec![0u8; w * h];
            for ch in word.chars() {
                let g = pick(ch);
                for (dx, &bits) in g.columns.iter().enumerate() {
                    for dy in 0..12 {
                        if bits & (1 << dy) == 0 {
                            continue;
                        }
                        let yy = if ch == '.' && mode == 1 { dy - 1 } else { dy };
                        let tone = if ch == '.' && mode == 2 {
                            6
                        } else {
                            2 + dy as u8
                        };
                        body[(top + yy) * w + x + dx] = tone;
                        if ch == '.' {
                            mark = Some((x + dx, top + yy, tone))
                        }
                    }
                }
                if ch == '.' && mode == 3 {
                    body[(top + 4) * w + x] = 6
                }
                x += g.columns.len();
            }
            let pal = std::iter::once([65, 12, 8, 255])
                .chain(std::iter::once([0, 0, 0, 255]))
                .chain((0..12).map(|i| [248 - 3 * i, 248 - 3 * i, 248 - 3 * i, 255]))
                .collect::<Vec<_>>();
            let ix = (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| {
                    if body[y * w + x] != 0 {
                        body[y * w + x]
                    } else if x > 0 && y > 0 && body[(y - 1) * w + x - 1] != 0 {
                        1
                    } else {
                        0
                    }
                })
                .collect::<Vec<_>>();
            let im = ScanImage::new(
                w,
                h,
                ix.iter().map(|&i| pal[i as usize]).collect(),
                Some(ix.clone()),
                pal,
                true,
                FrameTransform {
                    origin_x: 0,
                    origin_y: 0,
                    scale: 1,
                },
            )
            .unwrap();
            let hits = locator::locate(&im, &cat).unwrap();
            let lines = join(&im, &hits, &cat).unwrap();
            let ps = lines
                .iter()
                .map(|l| {
                    paper::prove_line(
                        &im,
                        l,
                        &SystemTables::default(),
                        "actual MS PGothic source fixture",
                    )
                })
                .collect();
            let fs = fields::fields(&im, ps, &[]).unwrap();
            if mode == 0 {
                let f = fs
                    .iter()
                    .find(|p| p.status == FieldStatus::Confirmed && p.text == word)
                    .unwrap_or_else(|| {
                        panic!(
                            "{} {:?}",
                            word,
                            fs.iter()
                                .map(|p| (&p.text, p.status, &p.issues))
                                .collect::<Vec<_>>()
                        )
                    });
                let (mx, my, c) = mark.unwrap();
                let q = &f.lines[0];
                assert!(q.ink.get(mx, my));
                let letter = q
                    .line
                    .letters
                    .iter()
                    .find(|g| g.ch() == Some('.') && g.hit.rect().contains(mx, my))
                    .unwrap();
                assert_eq!(letter.hit.shape.area, 1);
                assert_eq!(letter.variant.as_ref().unwrap().advance, 2);
                assert_eq!(im.pixel(mx, my).unwrap().index, Some(c));
                if ix[(my + 1) * w + mx + 1] == 1 {
                    assert!(q
                        .layers
                        .iter()
                        .any(|l| l.kind == LayerKind::Shadow && l.mask.get(mx + 1, my + 1)));
                }
            } else {
                assert!(
                    !fs.iter().any(|p| p.status == FieldStatus::Confirmed
                        && (p.text.contains(digits[0]) || p.text.contains(digits[1]))),
                    "mode {mode}: {:?}",
                    fs.iter()
                        .map(|p| (&p.text, p.status, &p.issues))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    #[test]
    fn proportional_marks_are_measured_from_real_source_neighbors_not_standalone_dots() {
        use super::super::{fields, paper};
        let cells = [('森', 2), ('高', 3), ('2', 7), ('道', 11)].map(|(c, s)| {
            let mut g = test_cell(c, s);
            g.face = 3;
            g
        });
        let catalog = GlyphCatalog::from_cells(cells.to_vec(), vec![]);
        let raster = |letters: &[(usize, usize)], marks: &[(usize, usize)]| {
            let (w, h, top) = (100, 24, 5);
            let pal = vec![[35, 47, 52, 255], [203, 222, 194, 255]];
            let mut ix = vec![0u8; w * h];
            for &(i, x) in letters {
                for (dx, &bits) in cells[i].columns.iter().enumerate() {
                    for dy in 0..12 {
                        if bits & (1 << dy) != 0 {
                            ix[(top + dy) * w + x + dx] = 1;
                        }
                    }
                }
            }
            for &(x, y) in marks {
                ix[(top + y) * w + x] = 1;
            }
            ScanImage::new(
                w,
                h,
                ix.iter().map(|&i| pal[usize::from(i)]).collect(),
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
        };
        let scan = |im: &ScanImage| {
            let h = locator::locate(im, &catalog).unwrap();
            let ls = join(im, &h, &catalog).unwrap();
            let ps = ls
                .iter()
                .map(|l| paper::prove_line(im, l, &SystemTables::default(), "metric"))
                .collect();
            fields::fields(im, ps, &[]).unwrap()
        };
        let before = [(0, 10), (1, 22), (2, 34)];
        for dy in [9, 10] {
            let f = scan(&raster(&before, &[(47, dy)]));
            assert_eq!(f.len(), 1);
            assert_eq!(f[0].text, "森高2.");
            assert_eq!(f[0].status, FieldStatus::Confirmed, "{:?}", f[0].issues);
            let q = &f[0].lines[0];
            assert!(q.ink.get(47, 5 + dy));
            assert_eq!(q.line.letters.last().unwrap().hit.shape.area, 1);
        }
        let ls = [(0, 10), (1, 22), (3, 40)];
        let good = [(35, 5), (36, 5), (35, 6), (36, 6)];
        let f = scan(&raster(&ls, &good));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].text, "森高・道");
        assert_eq!(f[0].status, FieldStatus::Confirmed, "{:?}", f[0].issues);
        let wrong = scan(&raster(&before, &[(47, 4)]));
        assert!(!wrong.iter().any(|q| q.status == FieldStatus::Confirmed));
        let weak = scan(&raster(&[], &good));
        assert!(weak.is_empty());
    }
    #[test]
    fn clipped_first_imprint_uses_retained_source_shadow_without_reconstructing_missing_ink() {
        let cells = vec![
            test_cell('初', 1),
            test_cell('森', 3),
            test_cell('坂', 6),
            test_cell('月', 8),
        ];
        let cat = GlyphCatalog::from_cells(cells.clone(), vec![]);
        let (w, h) = (70, 12);
        let pal = vec![[15, 20, 25, 255], [239, 220, 205, 255], [83, 62, 43, 255]];
        let mut idx = vec![0u8; w * h];
        let mut original = vec![false; w * h];
        for (i, c) in cells.iter().enumerate() {
            let x = 12 + i * 12;
            for (dx, &col) in c.columns.iter().enumerate() {
                for y in 0..h {
                    if col & (1 << y) != 0 {
                        original[y * w + x + dx] = true;
                    }
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let k = y * w + x;
                idx[k] = if original[k] {
                    1
                } else if x > 0 && y > 0 && original[k - w - 1] {
                    2
                } else {
                    0
                };
            }
        }
        let l = 12 + cells[0].columns.iter().position(|v| *v != 0).unwrap();
        let mut missing = Vec::new();
        for y in 0..h {
            if idx[y * w + l] == 1 {
                idx[y * w + l] = 0;
                missing.push((l, y));
            }
        }
        let mut im = ScanImage::new(
            w,
            h,
            idx.iter().map(|v| pal[usize::from(*v)]).collect(),
            Some(idx),
            pal,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap();
        let scan = |im: &ScanImage| {
            let hits = locator::locate(im, &cat).unwrap();
            join(im, &hits, &cat).unwrap()
        };
        let lines = scan(&im);
        let line = lines
            .iter()
            .find(|l| {
                l.letters.first().is_some_and(|g| {
                    g.variant
                        .as_ref()
                        .is_some_and(|v| v.kind == VariantKind::InitialImprint)
                })
            })
            .unwrap_or_else(|| {
                panic!(
                    "{:?}",
                    lines
                        .iter()
                        .map(|l| (l.text(), l.rect()))
                        .collect::<Vec<_>>()
                )
            });
        assert_eq!(line.text(), "初森坂月");
        let g = &line.letters[0];
        assert!(missing.iter().all(|&(x, y)| !glyph_ink_at(&g.hit, x, y)));
        let r = Rect::new(12, 0, 60, h);
        let cast = initial_cast(&im, line, r).unwrap();
        for y in 0..h {
            for x in r.left..r.right {
                assert_eq!(cast.get(x, y), im.indices.as_ref().unwrap()[y * w + x] == 2);
            }
        }
        // A solid change in the shadow, not a change of text or filename,
        // invalidates the exact two-layer capture.
        let mut pixel = None;
        for y in 0..h {
            for x in 12..24 {
                if cast.get(x, y) {
                    pixel = Some(y * w + x);
                    break;
                }
            }
        }
        let i = pixel.unwrap();
        im.rgba[i] = im.palette[0];
        im.indices.as_mut().unwrap()[i] = 0;
        assert!(!scan(&im).iter().any(|l| l.letters.iter().any(|g| g
            .variant
            .as_ref()
            .is_some_and(|v| v.kind == VariantKind::InitialImprint))));
    }
}
