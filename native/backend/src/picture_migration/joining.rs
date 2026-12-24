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
        letters.push(Letter {
            hit: h.clone(),
            variant: Some(h.shape.variants[v].clone()),
            dy: h.top - h.baseline,
            unresolved: *contested || picked.is_none(),
        });
    }
    Some(letters)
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
fn vertical_rail(im: &ScanImage, left: usize, right: usize, top: usize, bottom: usize) -> bool {
    if right <= left + 2 || top >= bottom || bottom > im.height || right > im.width {
        return false;
    }
    for x in left + 1..right - 1 {
        let col = index_or_rgba(im, x, top);
        if (top..bottom).all(|y| index_or_rgba(im, x, y) == col)
            && (top..bottom).all(|y| index_or_rgba(im, x - 1, y) != col)
            && (top..bottom).all(|y| index_or_rgba(im, x + 1, y) != col)
        {
            return true;
        }
    }
    false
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
/// Build ordered, still unproved line candidates inside exactly one ScanImage.
/// T is currently only used by the bounded-gap repair pass; a generic
/// argument lets a synthetic inventory exercise the same geometry path.
pub(super) fn join<T>(im: &ScanImage, hits: &[GlyphHit], _catalog: &T) -> Result<Vec<Line>> {
    let rows = by_baseline(im, hits)?;
    let mut choices = Vec::new();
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
            let mut rail = false;
            if !last {
                let (a, b) = (&winners[j - 1].0, &winners[j].0);
                rail = vertical_rail(
                    im,
                    a.right,
                    b.left,
                    top.max(0) as usize,
                    (top + i32::from(size)).max(0).min(im.height as i32) as usize,
                );
                if !rail && (b.left <= a.right + 1 || gap_min(a, b) <= i64::from(size) / 2) {
                    continue;
                }
            }
            let slice = &winners[start..j];
            let end = if !last && rail {
                Some(winners[j - 1].0.right)
            } else {
                None
            };
            if slice.iter().any(|(h, _)| strong_letter(h)) {
                if let Some(line) = make_line(im, slice, top, size, begin, end) {
                    let score = slice
                        .iter()
                        .map(|(h, _)| {
                            h.shape.area + usize::from(size) * usize::from(h.shape.anchor)
                        })
                        .sum::<usize>();
                    choices.push((score, line));
                }
            }
            if !last {
                begin = if rail { winners[j].0.left } else { 0 };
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
    let mut lines = stepped(lines);
    lines.sort_by_key(|l| (l.top, l.letters.first().map(|c| c.hit.left)));
    Ok(lines)
}
