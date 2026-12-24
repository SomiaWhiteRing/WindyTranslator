//! Semantic grouping on *one source frame*. No file names, translated strings or
//! prior layout enter these decisions. Proposed groups own their constituent
//! source rows, rather than treating a display line break as an export boundary.

use std::collections::HashMap;

/// Lightweight geometry projection for semantic grouping. Rows must be sorted
/// by physical (top, left). Readings are literal source codepoints, never
/// normalised or reconstructed in the result.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextRow<'a> {
    pub left: i32,
    pub top: i32,
    pub text: &'a str,
}

pub(crate) const UNKNOWN: char = '\u{fffd}';
pub(crate) const INLINE: char = '\u{fffc}';

// Fold for delimiter *recognition only*, never for the serialized reading.
fn syntax(c: char) -> char {
    match c {
        '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        '｢' => '「',
        '｣' => '」',
        _ => c,
    }
}
fn n(text: &str) -> usize {
    text.chars().count()
}
fn bullet(text: &str) -> bool {
    text.starts_with(['・', '･'])
}
fn finish(text: &str) -> bool {
    text.ends_with(['。', '！', '？'])
}
fn close_quote(text: &str) -> bool {
    text.ends_with(['」', '』'])
}
fn open_quote(text: &str) -> bool {
    text.starts_with(['「', '『'])
}
fn has_quote(text: &str) -> bool {
    text.contains(['「', '」', '『', '』'])
}
fn personal_slot(text: &str) -> bool {
    text.contains([
        ':', '：', '→', '←', '↑', '↓', '◆', '★', '※', '【', '】', '［', '］', '[', ']',
    ])
}
fn depth(text: &str, left: char, right: char) -> i32 {
    text.chars()
        .map(syntax)
        .map(|c| i32::from(c == left) - i32::from(c == right))
        .sum()
}
pub(super) fn balanced(text: &str, quotes: bool) -> bool {
    // Matching counts alone admit ")(...": require nesting as well. A
    // deliberately open quotation may join another measured line first.
    let mut stack = Vec::new();
    for c in text.chars().map(syntax) {
        match c {
            '(' | '【' | '[' => stack.push(c),
            '「' | '『' if quotes => stack.push(c),
            ')' | '】' | ']' => {
                if stack.pop()
                    != Some(match c {
                        ')' => '(',
                        '】' => '【',
                        _ => '[',
                    })
                {
                    return false;
                }
            }
            '」' | '』' if quotes => {
                if stack.pop() != Some(if c == '」' { '「' } else { '『' }) {
                    return false;
                }
            }
            _ => (),
        }
    }
    stack.is_empty()
}
fn suffix_parenthetical(text: &str) -> bool {
    let s: String = text.chars().map(syntax).collect();
    s.strip_suffix(')')
        .and_then(|v| v.rsplit_once('('))
        .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains(['(', ')']))
}
fn quote_ended_sentence(text: &str) -> bool {
    finish(text) || text.strip_suffix(['」', '』']).is_some_and(finish)
}
fn prose(rows: &[TextRow<'_>], span: &[usize]) -> bool {
    if span.len() < 2 {
        return false;
    }
    let texts = span.iter().map(|&i| rows[i].text).collect::<Vec<_>>();
    let first = texts[0];
    let last = texts[texts.len() - 1];
    let marks = texts.iter().filter(|s| bullet(s)).count();
    if marks == texts.len() {
        return false;
    }
    if marks == 0 && texts.iter().all(|s| finish(s)) {
        let mut endings = HashMap::<String, usize>::new();
        for t in &texts {
            let ending = t.chars().rev().take(4).collect::<String>();
            if {
                let count = endings.entry(ending).or_default();
                *count += 1;
                *count
            } * 2
                > texts.len()
            {
                return false;
            }
        }
    }
    let normalized = first.chars().map(syntax).collect::<String>();
    if normalized
        .rsplit_once('(')
        .is_some_and(|(_, rest)| !rest.contains(')'))
        && last.ends_with(['）', ')'])
    {
        return true;
    }
    if open_quote(first) {
        return last.ends_with(['」', '』', '？', '！', '。', '!', '?']);
    }
    if texts.iter().any(|t| has_quote(t))
        || texts.iter().filter(|t| suffix_parenthetical(t)).count() >= 2
    {
        return false;
    }
    texts[..texts.len() - 1].iter().all(|s| n(s) >= 4)
        && (n(last) >= 4 || finish(last))
        && texts.iter().any(|s| n(s) >= 7)
        && texts
            .iter()
            .any(|s| s.contains(['，', '。', '！', '？', '、', '；']))
        && (span.len() >= 3 || !finish(first))
}
fn sentences(rows: &[TextRow<'_>], group: &[usize], out: &mut Vec<Vec<usize>>) {
    if group.len() < 2 {
        return;
    }
    let first = rows[group[0]];
    let last = rows[*group.last().unwrap()].text;
    // Unknown ink is neither a sentence terminator nor an owner boundary.
    // Keep it inside a supported paragraph proposal; the evidence pass will
    // keep the *entire* proposal pending. Actual rails/columns remain separate.
    let mut rest = group;
    if group.iter().any(|&i| has_quote(rows[i].text)) {
        if finish(last)
            && group
                .iter()
                .all(|&i| (rows[i].left - first.left).abs() <= 2)
            && group[..group.len() - 1]
                .iter()
                .all(|&i| n(rows[i].text) >= 4 && !quote_ended_sentence(rows[i].text))
            && !group.iter().any(|&i| bullet(rows[i].text))
        {
            out.push(group.to_vec());
            return;
        }
        let mut start = 0;
        for j in 1..group.len() {
            if close_quote(rows[group[j - 1]].text) || open_quote(rows[group[j]].text) {
                if prose(rows, &group[start..j]) {
                    out.push(group[start..j].to_vec());
                }
                start = j;
            }
        }
        rest = &group[start..];
    }
    if !prose(rows, rest) {
        return;
    }
    if !rest
        .iter()
        .any(|&i| rows[i].text.contains(['「', '『', '（', '(']))
    {
        for i in 2..rest.len().saturating_sub(1) {
            if finish(rows[rest[i - 1]].text) && prose(rows, &rest[..i]) && prose(rows, &rest[i..])
            {
                out.push(rest[..i].to_vec());
                rest = &rest[i..];
                break;
            }
        }
    }
    out.push(rest.to_vec());
}

/// Old paragraphs/_sentences/_prose semantics, including compact captions,
/// visible side-by-side choices and discontinuous row pitch. A returned group
/// is still only a proposal: erasure/surfaces/other owners are separate proof.
pub(super) fn paragraphs(rows: &[TextRow<'_>]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut group: Vec<usize> = Vec::new();
    let mut delimiter: Option<(char, char, i32)> = None;
    for (i, row) in rows.iter().enumerate() {
        let shared = (i > 0 && rows[i - 1].top == row.top)
            || rows.get(i + 1).is_some_and(|r| r.top == row.top);
        if let Some((l, r, d)) = delimiter {
            if !shared
                && i > 0
                && row.top - rows[i - 1].top == 16
                && (row.left - rows[group[0]].left).abs() <= 12
                && !row.text.starts_with(['・', '●', '◆', '★', '【'])
            {
                group.push(i);
                let d = d + depth(row.text, l, r);
                if d <= 0 {
                    out.push(std::mem::take(&mut group));
                    delimiter = None;
                } else {
                    delimiter = Some((l, r, d));
                }
                continue;
            }
            if group.len() > 1 {
                out.push(std::mem::take(&mut group));
            }
            group.clear();
            delimiter = None;
        }
        if row.text.ends_with(['、', '､', '，']) {
            for (j, next) in rows.iter().enumerate().skip(i + 1) {
                if next.top - row.top >= 16 {
                    break;
                }
                if next.top - row.top >= 12 && (next.left - row.left).abs() <= 1 {
                    out.push(vec![i, j]);
                    break;
                }
            }
        }
        if !shared {
            for (left, right) in [('(', ')'), ('【', '】')] {
                let d = depth(row.text, left, right);
                let normalized = row.text.chars().map(syntax).collect::<String>();
                if d > 0
                    && normalized
                        .rsplit_once(left)
                        .is_some_and(|(_, t)| !t.contains(right))
                {
                    sentences(rows, &group, &mut out);
                    group.clear();
                    group.push(i);
                    delimiter = Some((left, right, d));
                    break;
                }
            }
            if delimiter.is_some() {
                continue;
            }
        }
        let eligible = !shared && (open_quote(row.text) || !personal_slot(row.text));
        if let Some(last) = group.last() {
            let dx = row.left - rows[group[0]].left;
            if !eligible
                || row.top - rows[*last].top != 16
                || !(-1..=12).contains(&dx)
                || (open_quote(row.text) && !row.text.contains(['」', '』']))
            {
                sentences(rows, &group, &mut out);
                group.clear();
            }
        }
        if eligible {
            group.push(i);
        }
    }
    sentences(rows, &group, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r(x: i32, y: i32, text: &str) -> TextRow<'_> {
        TextRow {
            left: x,
            top: y,
            text,
        }
    }
    #[test]
    fn source_paragraph_keeps_all_five_rows_but_stops_at_columns_and_gaps() {
        let text = [
            "暗い夜が明けるまで",
            "小道に並んだ灯を",
            "ひとつずつ数えながら",
            "その場所に向かって",
            "二人は歩いていた。",
        ];
        let rows: Vec<_> = text
            .iter()
            .enumerate()
            .map(|(j, t)| r(5, 16 * j as i32, t))
            .collect();
        assert_eq!(paragraphs(&rows), vec![vec![0, 1, 2, 3, 4]]);
        assert!(paragraphs(&[r(2, 0, text[0]), r(130, 0, "別の欄"), r(2, 16, text[4])]).is_empty());
        assert!(paragraphs(&[r(2, 0, text[0]), r(2, 32, text[4])]).is_empty());
    }
    #[test]
    fn keeps_list_items_speakers_and_controls_independent() {
        let controls = [
            r(1, 0, "・朝には進む。"),
            r(1, 16, "・夜には進む。"),
            r(1, 32, "・川辺を進む。"),
        ];
        assert!(paragraphs(&controls).is_empty());
        let speaker = [r(1, 0, "「ここで待つ」"), r(1, 16, "『どこへ行くの』")];
        assert!(paragraphs(&speaker).is_empty());
        assert!(paragraphs(&[r(1, 0, "表示される値は"), r(1, 16, "価格：百円")]).is_empty());
    }
    #[test]
    fn compact_continuation_only_joins_matching_column() {
        let rows = [
            r(4, 20, "短い答え、"),
            r(48, 26, "見出し"),
            r(5, 33, "次の行"),
        ];
        assert_eq!(paragraphs(&rows), vec![vec![0, 2]]);
    }
    #[test]
    fn fullwidth_delimiter_is_evidence_but_reading_is_unchanged() {
        let rows = [
            r(5, 0, "注（青い"),
            r(7, 16, "山の上）"),
            r(7, 32, "別の項目"),
        ];
        assert_eq!(paragraphs(&rows), vec![vec![0, 1]]);
        assert!(balanced(&format!("{}{}", rows[0].text, rows[1].text), true));
        assert!(!balanced("（］", true));
        assert!(!balanced("）（", false));
        assert!(!balanced("「本文", true));
        assert_eq!(rows[0].text, "注（青い");
    }
}

use super::types::{
    FieldKind, FieldProposal, FieldStatus, Issue, PaperKind, PixelColor, ProvedLine, Rect,
    RoleEvidence, RoleKind, ScanImage,
};
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};
fn why(stage: &str, reason: &str, rect: Rect) -> Issue {
    Issue {
        stage: stage.into(),
        reason: reason.into(),
        rect: Some(rect),
    }
}
fn effect_at(role: &RoleEvidence, x: usize, y: usize) -> bool {
    role.rect.is_none_or(|r| r.contains(x, y)) && role.mask.as_ref().is_none_or(|m| m.get(x, y))
}
fn protects(k: RoleKind) -> bool {
    matches!(
        k,
        RoleKind::RuntimeGlyphBank
            | RoleKind::RuntimeNumberBank
            | RoleKind::ProgramCell
            | RoleKind::Decoration
            | RoleKind::UserProtected
    )
}
fn unsettled(k: RoleKind) -> bool {
    matches!(
        k,
        RoleKind::Unknown | RoleKind::UnsupportedFrame | RoleKind::AmbiguousResource
    )
}
fn role_hits_source(role: &RoleEvidence, q: &ProvedLine) -> bool {
    if role.rect.is_none() && role.mask.is_none() {
        return true;
    }
    let r = role.rect.unwrap_or(q.rect);
    let Some(r) = r.intersect(q.rect) else {
        return false;
    };
    (r.top..r.bottom).any(|y| {
        (r.left..r.right).any(|x| {
            effect_at(role, x, y) && (q.ink.get(x, y) || q.layers.iter().any(|l| l.mask.get(x, y)))
        })
    })
}
fn proof_ok(im: &ScanImage, p: &ProvedLine) -> bool {
    // Rendering, correction, export and this graph share the same proof gate.
    if super::paper::validate_line(im, p).is_err() {
        return false;
    }
    // Source glyph masks, not a re-rendered guess, must all fit the proof.
    for l in &p.line.letters {
        let h = &l.hit;
        for (dx, &col) in h.shape.columns.iter().enumerate() {
            for dy in 0..usize::from(h.shape.height) {
                if col & (1 << dy) != 0 {
                    let y = h.top as i64 + dy as i64;
                    if y < 0 || !p.ink.get(h.left + dx, y as usize) {
                        return false;
                    }
                }
            }
        }
    }
    true
}
fn base_at(p: &ProvedLine, x: usize, y: usize) -> Option<PixelColor> {
    let q = p.paper.as_ref()?;
    if !q.rect.contains(x, y) {
        return None;
    }
    q.pixels
        .get((y - q.rect.top) * q.rect.width() + x - q.rect.left)
        .copied()
}
fn projected(p: &ProvedLine, x: usize, y: usize) -> Option<PixelColor> {
    let r = p.rect;
    let q = p.paper.as_ref()?;
    match q.kind {
        PaperKind::Solid => q.pixels.first().copied(),
        PaperKind::RowGradient if (r.top..r.bottom).contains(&y) => base_at(p, r.left, y),
        // height=0 means independent exact x-periods, one table per
        // measured source scanline. Do not project it in the y dimension.
        PaperKind::Periodic { width, height: 0 }
            if width > 0 && r.width() >= width && (r.top..r.bottom).contains(&y) =>
        {
            let dx = (x % width + width - r.left % width) % width;
            base_at(p, r.left + dx, y)
        }
        PaperKind::Periodic { width, height }
            if width > 0 && height > 0 && r.width() >= width && r.height() >= height =>
        {
            let dx = (x % width + width - r.left % width) % width;
            let dy = (y % height + height - r.top % height) % height;
            base_at(p, r.left + dx, r.top + dy)
        }
        _ => None,
    }
}
/// May the rows have one owner? This is an independent source-pixel check,
/// not a property inferred from their Japanese text or common x coordinate.
fn same_surface(im: &ScanImage, a: &ProvedLine, b: &ProvedLine) -> bool {
    if !a.rect.valid() || !b.rect.valid() || b.rect.top <= a.rect.top {
        return false;
    }
    let Some(pa) = a.paper.as_ref() else {
        return false;
    };
    let Some(pb) = b.paper.as_ref() else {
        return false;
    };
    let union = a.rect.union(b.rect);
    if a.rect.bottom > b.rect.top {
        // Ink touching at a stepped baseline belongs to one Line. Two
        // independently proved lines with genuinely overlapping bodies must
        // not be promoted as a clean paragraph.
        return false;
    }
    if !a.protected.is_empty() || !b.protected.is_empty() {
        return false;
    }
    for y in a.rect.bottom..b.rect.top {
        for x in union.left..union.right {
            let c = im.pixel(x, y);
            let ca = projected(a, x, y);
            let cb = projected(b, x, y);
            if ca.is_some() && cb.is_some() {
                if ca != cb || c != ca {
                    return false;
                }
            } else if ca.is_some() || cb.is_some() {
                if c != ca.or(cb) {
                    return false;
                }
            } else {
                // For a smooth row-gradient, an unowned horizontal line
                // must not masquerade as interline paper. Verify each channel
                // lies between witnessed endpoints (no intensity excursion).
                if pa.kind != PaperKind::RowGradient || pb.kind != PaperKind::RowGradient {
                    return false;
                }
                let upper = base_at(a, a.rect.left, a.rect.bottom - 1).unwrap();
                let lower = base_at(b, b.rect.left, b.rect.top).unwrap();
                let Some(col) = c else {
                    return false;
                };
                if col != im.pixel(union.left, y).unwrap()
                    || !(0..4).all(|k| {
                        (upper.rgba[k].min(lower.rgba[k])..=upper.rgba[k].max(lower.rgba[k]))
                            .contains(&col.rgba[k])
                    })
                {
                    return false;
                }
            }
        }
    }
    // Adjacent or tight rows still cannot cross a change of paper owner.
    if pa.kind == PaperKind::Solid
        && pb.kind == PaperKind::Solid
        && pa.pixels.first() != pb.pixels.first()
    {
        return false;
    }
    true
}
fn layout_signal(row: &ProvedLine) -> bool {
    let s = row.line.text();
    row.line.strip
        || row.line.column_end.is_some()
        || row.line.column_start > 0
        || s.starts_with(['・', '･', '◆', '★', '●', '【'])
}
fn japanese(c: char) -> bool {
    ('ぁ'..='ヺ').contains(&c) || ('㐀'..='鿿').contains(&c) || ('ｦ'..='ﾝ').contains(&c)
}
/// A single exact square may be a sprite or a runtime bank. It needs
/// independent layout evidence: a measured slot, whole-image account, or a
/// repeated aligned column containing a longer, proved companion.
fn legitimate_short(im: &ScanImage, rs: &[ProvedLine], i: usize) -> bool {
    let p = &rs[i];
    let txt = p.line.text();
    let chars: Vec<_> = txt.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.is_empty() || !p.line.letters.iter().any(|l| l.hit.shape.anchor) {
        return false;
    }
    if chars.len() > 1 {
        // A source-supported Latin label in a measured slot is legitimate.
        return chars.iter().filter(|&&c| japanese(c)).count() >= 2
            || (chars.iter().any(|&c| japanese(c))
                && (chars.iter().any(|c| c.is_numeric())
                    || chars.iter().any(|c| "【】「」『』？?：:αβγー".contains(*c))))
            || ((p.line.column_end.is_some() || p.line.strip)
                && chars
                    .iter()
                    .all(|&c| c.is_ascii_alphabetic() || " .-".contains(c))
                && chars.iter().any(|c| c.is_ascii_alphabetic()));
    }
    if !japanese(chars[0]) {
        return false;
    }
    if p.line.column_end.is_some() && (p.line.column_start > 0 || p.line.strip) {
        return true;
    }
    let sz = usize::from(p.line.size);
    if let Some(col) = p
        .paper
        .as_ref()
        .filter(|q| q.kind == PaperKind::Solid)
        .and_then(|q| q.pixels.first())
    {
        if im.height <= 2 * sz
            && rs.len() == 1
            && (0..im.height).all(|y| {
                (0..im.width).all(|x| p.rect.contains(x, y) || im.pixel(x, y) == Some(*col))
            })
        {
            return true;
        }
    }
    let column: Vec<_> = rs
        .iter()
        .enumerate()
        .filter(|(_, q)| {
            q.line.size == p.line.size
                && q.rect.left.abs_diff(p.rect.left) <= 2
                && q.paper.as_ref().map(|b| b.kind) == p.paper.as_ref().map(|b| b.kind)
        })
        .collect();
    for group in column.windows(3) {
        let a = group[0].1;
        let b = group[1].1;
        let c = group[2].1;
        let pitch = b.rect.top.saturating_sub(a.rect.top);
        if group.iter().any(|(j, _)| *j == i)
            && group.iter().any(|(_, r)| r.line.letters.len() > 1)
            && (sz..=sz * 3 / 2).contains(&pitch)
            && c.rect.top.saturating_sub(b.rect.top).abs_diff(pitch) <= 1
            && same_surface(im, a, b)
            && same_surface(im, b, c)
        {
            return true;
        }
    }
    false
}
fn complete_side(im: &ScanImage, p: &ProvedLine, roles: &[RoleEvidence], left: bool) -> bool {
    let r = p.rect;
    let sz = usize::from(p.line.size);
    if (left && r.left == 0) || (!left && r.right == im.width) {
        return true;
    }
    if (left && p.line.column_start > 0 && r.left <= p.line.column_start)
        || (!left && p.line.column_end.is_some_and(|lim| lim <= r.right))
    {
        return true;
    }
    let mut pixels = 0;
    let mut ys = BTreeSet::new();
    for d in 0..sz / 2 {
        let x = if left {
            let Some(x) = r.left.checked_sub(d + 1) else {
                break;
            };
            x
        } else {
            let x = r.right + d;
            if x >= im.width {
                break;
            }
            x
        };
        let Some(first) = im.pixel(x, r.top) else {
            return false;
        };
        let wall = (r.top..r.bottom).all(|y| {
            im.pixel(x, y) == Some(first) && projected(p, x, y).is_some_and(|base| first != base)
        }) && ((r.top == 0 || im.pixel(x, r.top - 1) == Some(first))
            && (r.bottom == im.height || im.pixel(x, r.bottom) == Some(first)));
        if wall {
            break;
        }
        for y in r.top..r.bottom {
            if roles
                .iter()
                .chain(&p.protected)
                .any(|role| protects(role.kind) && effect_at(role, x, y))
            {
                continue;
            }
            let Some(bg) = projected(p, x, y)
                .or_else(|| base_at(p, if left { r.left } else { r.right - 1 }, y))
            else {
                return false;
            };
            if im.pixel(x, y) == Some(bg) {
                continue;
            }
            // An immediate +1 cast can legitimately spill out of a nominal
            // source rectangle. It must be accounted by the layered proof.
            if p.layers.iter().any(|l| l.mask.get(x, y)) {
                continue;
            }
            pixels += 1;
            ys.insert(y);
        }
        if pixels >= 2 && ys.len() >= 2 {
            return false;
        }
    }
    true
}
/// Absolute, two-sided separator spanning this row and continuing beyond
/// its body. A one-pixel character can share its hue; hue alone is not a wall.
fn rail_spans(im: &ScanImage, r: Rect) -> Vec<(usize, usize)> {
    if r.height() < 4 || !r.within(im.width, im.height) {
        return vec![];
    }
    let t = r.top.saturating_sub(1);
    let b = (r.bottom + 1).min(im.height);
    let mut out = Vec::new();
    let flat = |x: usize| {
        let c = im.pixel(x, t)?;
        (t + 1..b).all(|y| im.pixel(x, y) == Some(c)).then_some(c)
    };
    let mut l = 0;
    while l < im.width {
        let Some(c) = flat(l) else {
            l += 1;
            continue;
        };
        let mut e = l + 1;
        while e < im.width && flat(e) == Some(c) {
            e += 1;
        }
        if l > 0
            && e < im.width
            && (r.top..r.bottom).all(|y| im.pixel(l - 1, y) != Some(c) && im.pixel(e, y) != Some(c))
        {
            out.push((l, e));
        }
        l = e;
    }
    out
}
fn lane(im: &ScanImage, p: &ProvedLine) -> (usize, usize, u8) {
    let mut l = 0;
    let mut r = im.width;
    for (a, b) in rail_spans(im, p.rect) {
        if b <= p.rect.left {
            l = b;
        } else if a >= p.rect.right {
            r = a;
            break;
        }
    }
    (l, r, p.line.size)
}
fn horizontal_wall(im: &ScanImage, a: &ProvedLine, b: &ProvedLine) -> bool {
    if b.rect.top <= a.rect.bottom {
        return false;
    }
    let u = a.rect.union(b.rect);
    let x = u.left.saturating_sub(2);
    let right = (u.right + 2).min(im.width);
    let row = |y: usize| {
        let c = im.pixel(x, y)?;
        (x + 1..right)
            .all(|xx| im.pixel(xx, y) == Some(c))
            .then_some(c)
    };
    let mut y = a.rect.bottom;
    while y < b.rect.top {
        let Some(c) = row(y) else {
            y += 1;
            continue;
        };
        let mut e = y + 1;
        while e < b.rect.top && row(e) == Some(c) {
            e += 1;
        }
        if y > 0
            && e < im.height
            && (x..right).all(|xx| im.pixel(xx, y - 1) != Some(c) && im.pixel(xx, e) != Some(c))
            && (x..right).any(|xx| im.pixel(xx, y - 1) == im.pixel(xx, e))
        {
            return true;
        }
        y = e;
    }
    false
}
fn same_or_unmeasured_surface(im: &ScanImage, a: &ProvedLine, b: &ProvedLine) -> bool {
    if horizontal_wall(im, a, b) {
        return false;
    }
    a.paper.is_none() || b.paper.is_none() || same_surface(im, a, b)
}
fn literal_complete(im: &ScanImage, rows: &[ProvedLine], group: &[usize], text: &str) -> bool {
    if balanced(text, true) {
        return true;
    }
    let first = &rows[group[0]];
    let last = &rows[*group.last().unwrap()];
    let sz = usize::from(last.line.size);
    let r = last.rect;
    let clear_tail = r.right + sz <= im.width
        && (r.top..r.bottom).all(|y| {
            (r.right..r.right + sz).all(|x| im.pixel(x, y) == base_at(last, r.right - 1, y))
        });
    let reading = text.trim_end();
    if let Some(rest) = reading.strip_prefix(['「', '【']) {
        if balanced(rest, true) && clear_tail {
            if reading.starts_with('【') {
                return true;
            }
            return r.bottom + sz <= im.height
                && (r.bottom..r.bottom + sz).all(|y| {
                    let bg = im.pixel(r.left, y);
                    (r.left + 1..r.right).all(|x| im.pixel(x, y) == bg)
                });
        }
    }
    if balanced(&(reading.to_owned() + ")"), true) {
        let (l, e, _) = lane(im, last);
        return l > 0
            && e < im.width
            && e.saturating_sub(r.right) < sz
            && (l + e).abs_diff(r.left + r.right) <= 2;
    }
    if group.len() == 1
        && r.right == im.width
        && first
            .line
            .letters
            .last()
            .is_some_and(|v| v.end() > r.right as i32)
        && reading.contains('[')
        && balanced(&(reading.to_owned() + "]"), true)
    {
        return true;
    }
    false
}
fn explicit_vertical(im: &ScanImage, a: &ProvedLine, b: &ProvedLine) -> bool {
    let sz = usize::from(a.line.size);
    a.line.letters.len() == 1
        && b.line.letters.len() == 1
        && a.line.size == b.line.size
        && a.line.column_end.is_none()
        && b.line.column_end.is_none()
        && a.rect.top < b.rect.top
        && a.rect.left.abs_diff(b.rect.left) <= 1
        && a.rect.width() == sz
        && b.rect.width() == sz
        && a.rect.height() == sz
        && b.rect.height() == sz
        && a.paper.as_ref().is_some_and(|p| p.kind == PaperKind::Solid)
        && b.paper.as_ref().is_some_and(|p| p.kind == PaperKind::Solid)
        && (b.rect.top - a.rect.top == sz || b.rect.top - a.rect.top == 16)
        && [&a, &b].iter().all(|p| {
            let bg = p.paper.as_ref().unwrap().pixels.first().copied();
            [
                p.rect.left.checked_sub(1),
                (p.rect.right < im.width).then_some(p.rect.right),
            ]
            .into_iter()
            .flatten()
            .all(|x| (p.rect.top..p.rect.bottom).all(|y| im.pixel(x, y) == bg))
        })
        && same_surface(im, a, b)
}
fn field_groups(
    im: &ScanImage,
    rows: &[ProvedLine],
    words: &[String],
) -> Vec<(Vec<usize>, FieldKind)> {
    let mut lanes = BTreeMap::<(usize, usize, u8), Vec<usize>>::new();
    for (i, p) in rows.iter().enumerate() {
        lanes.entry(lane(im, p)).or_default().push(i);
    }
    let mut unions = Vec::new();
    for ((left, right, size), ids) in lanes {
        // Semantic source decisions use actual, independently measured lanes.
        // Normalise a *witnessed* local pitch for the old prose grouping
        // model. Missing rows / pitch breaks remain gaps (never rescaled away).
        let tops = ids
            .iter()
            .map(|&i| rows[i].line.top)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut map = BTreeMap::new();
        let mut y = 0;
        let mut pitch = None;
        for (j, t) in tops.iter().enumerate() {
            if j > 0 {
                let dy = *t - tops[j - 1];
                if (i32::from(size)..=i32::from(size) + 8).contains(&dy)
                    && pitch.is_none_or(|p: i32| dy.abs_diff(p) <= 1)
                {
                    pitch = Some(dy);
                    y += 16;
                } else {
                    y += 48;
                    pitch = None;
                }
            }
            map.insert(*t, y);
        }
        let view: Vec<_> = ids
            .iter()
            .map(|&i| TextRow {
                left: rows[i].rect.left as i32,
                top: map[&rows[i].line.top],
                text: &words[i],
            })
            .collect();
        let mut groups = paragraphs(&view)
            .into_iter()
            .map(|g| g.into_iter().map(|j| ids[j]).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        // Detect a continuation whose one broken row already prevents a clear
        // transcription. Its intact prefix/suffix must not become independent
        // merely because punctuation or an unknown failed the text heuristic.
        let mut band = Vec::new();
        let mut band_pitch: Option<i32> = None;
        let close_band = |band: &mut Vec<usize>, groups: &mut Vec<Vec<usize>>| {
            if band.len() >= 2
                && band
                    .iter()
                    .any(|&i| rows[i].line.confirmed_text().is_none() || rows[i].issue.is_some())
                && band
                    .iter()
                    .filter(|&&i| words[i].chars().any(japanese))
                    .count()
                    >= 2
                && band.iter().any(|&i| words[i].chars().count() >= 4)
            {
                groups.push(band.clone());
            }
            band.clear();
        };
        for &i in &ids {
            let q = &rows[i];
            let same_y = ids
                .iter()
                .any(|&j| i != j && rows[j].line.top == q.line.top);
            let connects = band.last().is_none_or(|&j: &usize| {
                let p = &rows[j];
                let dy = q.line.top - p.line.top;
                let c = (i32::from(size)..=i32::from(size) + 8).contains(&dy)
                    && band_pitch.is_none_or(|s| dy.abs_diff(s) <= 1)
                    && q.rect.left.abs_diff(p.rect.left) <= usize::from(size)
                    && (same_or_unmeasured_surface(im, p, q));
                if c {
                    band_pitch = Some(dy);
                }
                c
            });
            if !connects || same_y || layout_signal(q) || personal_slot(&words[i]) {
                close_band(&mut band, &mut groups);
                band_pitch = None;
            }
            if !same_y && !layout_signal(q) && !personal_slot(&words[i]) {
                band.push(i);
            }
        }
        close_band(&mut band, &mut groups);
        // Unpunctuated menu descriptions need *real enclosing walls*, not
        // just a series of short text rows with similar left coordinates.
        if left > 0 && right < im.width {
            let mut run: Vec<usize> = Vec::new();
            let close = |run: &mut Vec<usize>, groups: &mut Vec<Vec<usize>>| {
                if run.len() >= 2
                    && run.iter().all(|&i| {
                        n(&words[i]) >= 5 && words[i].chars().any(|c| ('ぁ'..='ゖ').contains(&c))
                    })
                    && run.iter().any(|&i| {
                        let chars = words[i].chars().collect::<Vec<_>>();
                        chars
                            .windows(2)
                            .any(|p| p.iter().all(|c| ('ぁ'..='ゖ').contains(c)))
                    })
                    && run.iter().map(|&i| rows[i].rect.width()).max().unwrap_or(0) * 3
                        >= (right - left) * 2
                {
                    groups.push(run.clone());
                }
                run.clear();
            };
            for &i in &ids {
                if layout_signal(&rows[i])
                    || personal_slot(&words[i])
                    || words[i].contains(['。', '！', '？', '・', '●', '「', '」'])
                    || run.last().is_some_and(|&j| {
                        rows[i].line.top - rows[j].line.top != 16
                            || rows[i].rect.left.abs_diff(rows[j].rect.left) > 2
                            || !same_surface(im, &rows[j], &rows[i])
                    })
                {
                    close(&mut run, &mut groups);
                }
                if !layout_signal(&rows[i]) && !personal_slot(&words[i]) {
                    run.push(i);
                }
            }
            close(&mut run, &mut groups);
        }
        for group in groups {
            let mut run: Vec<usize> = Vec::new();
            for i in group {
                if run
                    .last()
                    .is_some_and(|&j| !same_or_unmeasured_surface(im, &rows[j], &rows[i]))
                {
                    if run.len() > 1 {
                        unions.push((std::mem::take(&mut run), FieldKind::Paragraph));
                    } else {
                        run.clear();
                    }
                }
                run.push(i);
            }
            if run.len() > 1 {
                unions.push((run, FieldKind::Paragraph));
            }
        }
        let mut v: Vec<usize> = Vec::new();
        let mut pitch = None;
        let close = |v: &mut Vec<usize>, out: &mut Vec<(Vec<usize>, FieldKind)>| {
            if v.len() >= 2
                && (rows[v[0]].rect.bottom == rows[v[1]].rect.top
                    || (v.len() >= 3
                        && v.iter()
                            .any(|&i| words[i].chars().any(|c| ('ぁ'..='ヺ').contains(&c)))))
            {
                out.push((v.clone(), FieldKind::Vertical));
            }
            v.clear();
        };
        for i in ids {
            if let Some(&j) = v.last() {
                let dy = rows[i].line.top - rows[j].line.top;
                if !explicit_vertical(im, &rows[j], &rows[i]) || pitch.is_some_and(|d| d != dy) {
                    close(&mut v, &mut unions);
                    pitch = None;
                } else {
                    pitch = Some(dy);
                }
            }
            v.push(i);
        }
        close(&mut v, &mut unions);
    }
    unions.sort_by_key(|(g, _)| (std::cmp::Reverse(g.len()), g[0]));
    let mut used = vec![false; rows.len()];
    let mut out = Vec::new();
    for (g, k) in unions {
        if g.iter().all(|&i| !used[i]) {
            for &i in &g {
                used[i] = true;
            }
            out.push((g, k));
        }
    }
    for (i, u) in used.into_iter().enumerate() {
        if !u {
            out.push((vec![i], FieldKind::Fixed));
        }
    }
    out.sort_by_key(|(g, _)| g[0]);
    out
}
/// Derive explicit paper-backed or pending fields from row proposals. A
/// single bad observation may block its own full group, never erase all
/// other proven owners in the frame.
pub(super) fn fields(
    im: &ScanImage,
    mut rows: Vec<ProvedLine>,
    roles: &[RoleEvidence],
) -> Result<Vec<FieldProposal>> {
    rows.sort_by_key(|p| (p.rect.top, p.rect.left, p.rect.bottom, p.rect.right));
    ensure!(
        rows.iter().all(|p| p.rect.within(im.width, im.height)),
        "field proof outside scan frame"
    );
    let words: Vec<String> = rows.iter().map(|r| r.line.text()).collect();
    let groups = field_groups(im, &rows, &words);
    let mut result = Vec::new();
    for (members, proposed_kind) in groups {
        let rect = members
            .iter()
            .map(|&i| rows[i].rect)
            .reduce(Rect::union)
            .unwrap();
        let mut issues = Vec::new();
        let text = members
            .iter()
            .map(|&i| words[i].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut protected = Vec::new();
        let mut blocked = false;
        for &i in &members {
            let p = &rows[i];
            for role in roles.iter().chain(&p.protected) {
                if protects(role.kind) && role.rect.is_none_or(|r| r.intersect(rect).is_some()) {
                    if !protected.contains(role) {
                        protected.push(role.clone());
                    }
                    if role_hits_source(role, p) {
                        blocked = true;
                    }
                } else if unsettled(role.kind) && role_hits_source(role, p) {
                    issues.push(why(
                        "ownership",
                        "unsupported or ambiguous source role",
                        p.rect,
                    ));
                }
            }
            if !proof_ok(im, p) {
                issues.push(why("proof", "source ink or paper is incomplete", p.rect));
            }
            if let Some(e) = &p.issue {
                issues.push(why("line", e, p.rect));
            }
            if p.line.confirmed_text().is_none() || words[i].contains(UNKNOWN) {
                issues.push(why(
                    "reading",
                    "unknown cell or competing equal evidence in the field",
                    p.rect,
                ));
            }
            if p.paper.is_some()
                && (!complete_side(im, p, roles, true) || !complete_side(im, p, roles, false))
            {
                issues.push(why(
                    "boundary",
                    "unexplained neighbouring source ink",
                    p.rect,
                ));
            }
            if members.len() == 1 && !legitimate_short(im, &rows, i) {
                issues.push(why(
                    "ownership",
                    "isolated cell has no warranted field boundary",
                    p.rect,
                ));
            }
        }
        if !literal_complete(im, &rows, &members, &text) {
            issues.push(why("boundary", "unclosed measured field", rect));
        }
        let reserve = members.len() == 1 && {
            let p = &rows[members[0]];
            p.line.column_end.is_some()
                && p.line.column_start > 0
                && super::joining::numeric_run(&p.line)
                && rows.iter().any(|s| {
                    s.line.top != p.line.top
                        && s.line.size == p.line.size
                        && s.line.column_end.is_some()
                        && s.rect.right.abs_diff(p.rect.right) <= 1
                        && super::joining::numeric_run(&s.line)
                })
        };
        if reserve {
            blocked = true;
            issues.push(why(
                "ownership",
                "reserved independently aligned numeric value",
                rect,
            ));
        }
        let kind = if reserve {
            FieldKind::Price
        } else if members.len() > 1 {
            proposed_kind
        } else if rows[members[0]].line.strip {
            FieldKind::Label
        } else if text.starts_with(['・', '●', '◆']) {
            FieldKind::Option
        } else {
            FieldKind::Fixed
        };
        let status = if blocked {
            FieldStatus::Protected
        } else if !issues.is_empty() {
            FieldStatus::Pending
        } else {
            FieldStatus::Confirmed
        };
        result.push(FieldProposal {
            rect,
            lines: members.iter().map(|&i| rows[i].clone()).collect(),
            kind,
            status,
            text,
            issues,
            protected,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod field_evidence_tests {
    use super::super::types::*;
    use super::*;
    use std::sync::Arc;
    const PAPER: Rgba = [18, 21, 30, 255];
    const PEN: Rgba = [225, 221, 180, 255];
    fn color(rgba: Rgba) -> PixelColor {
        PixelColor { rgba, index: None }
    }
    fn image(w: usize, h: usize) -> ScanImage {
        ScanImage::new(
            w,
            h,
            vec![PAPER; w * h],
            None,
            Vec::new(),
            false,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap()
    }
    fn add(im: &mut ScanImage, x: usize, y: usize, text: &str) -> ProvedLine {
        let mut letters = Vec::new();
        let cs = text.chars().collect::<Vec<_>>();
        let r = Rect::new(x, y, x + cs.len() * 6, y + 8);
        let mut bits = vec![0; r.area().unwrap()];
        for (i, &ch) in cs.iter().enumerate() {
            let v = GlyphVariant {
                face: 1,
                ch,
                bearing: 0,
                advance: 6,
                bold: false,
                cropped_bottom: vec![],
                missing_column: 0,
                kind: VariantKind::Exact,
            };
            let cols = vec![0x7e, 0x54, 0x28, 0x7e];
            let shape = Arc::new(GlyphShape {
                height: 8,
                area: cols.iter().map(|&c: &u16| c.count_ones() as usize).sum(),
                columns: cols,
                variants: vec![v.clone()],
                anchor: true,
                clipped: false,
            });
            let h = GlyphHit {
                top: y as i32,
                baseline: y as i32,
                line_size: 8,
                left: x + i * 6,
                right: x + i * 6 + 4,
                shape,
                planes: vec![],
            };
            for (dx, c) in h.shape.columns.iter().enumerate() {
                for dy in 0..8 {
                    if c & (1u16 << dy) != 0 {
                        bits[dy * r.width() + i * 6 + dx] = 1;
                        im.rgba[(y + dy) * im.width + x + i * 6 + dx] = PEN;
                    }
                }
            }
            letters.push(Letter {
                hit: h,
                variant: Some(v),
                dy: 0,
                unresolved: ch == UNKNOWN,
            });
        }
        let mask = PixelMask::new(r, bits.clone()).unwrap();
        ProvedLine {
            line: Line {
                top: y as i32,
                size: 8,
                letters,
                column_start: 0,
                column_end: None,
                strip: false,
                unread: vec![],
            },
            rect: r,
            ink: mask.clone(),
            paper: Some(PaperProof {
                rect: r,
                kind: PaperKind::Solid,
                shared: vec![],
                pixels: vec![color(PAPER); bits.len()],
                exposed: PixelMask::new(r, bits.iter().map(|&x| 1 - x).collect()).unwrap(),
                shared: vec![],
                witnesses: vec![Witness {
                    asset: "self-generated".into(),
                    rect: r,
                    purpose: "uniform uncovered surrounding paper".into(),
                }],
            }),
            layers: vec![LayerProof {
                kind: LayerKind::Primary,
                mask: mask.clone(),
                colors: vec![color(PEN); mask.count()],
            }],
            protected: vec![],
            issue: None,
        }
    }
    #[test]
    fn field_graph_uses_paper_and_outside_ink_not_just_transcription_or_pitch() {
        let rows = ["遠い海を眺めながら", "灯りを静かに消す。"];
        for step in [13, 16] {
            let mut im = image(110, 48);
            let a = add(&mut im, 12, 3, rows[0]);
            let b = add(&mut im, 12, 3 + step, rows[1]);
            let proofs = vec![a, b];
            let good = fields(&im, proofs.clone(), &[]).unwrap();
            assert_eq!(good.len(), 1);
            assert_eq!(good[0].kind, FieldKind::Paragraph);
            assert_eq!(good[0].status, FieldStatus::Confirmed);
            assert_eq!(good[0].text, rows.join("\n"));
            for x in 0..im.width {
                im.rgba[12 * im.width + x] = [200, 40, 55, 255];
            }
            let separated = fields(&im, proofs.clone(), &[]).unwrap();
            assert_eq!(separated.len(), 2);
            assert!(separated.iter().all(|p| p.status == FieldStatus::Confirmed));
            im.rgba[4 * im.width + 11] = PEN;
            im.rgba[5 * im.width + 11] = PEN;
            let partial = fields(&im, proofs, &[]).unwrap();
            assert_eq!(partial[0].status, FieldStatus::Pending);
            assert_eq!(partial[1].status, FieldStatus::Confirmed);
        }
    }
    #[test]
    fn one_unread_cell_keeps_whole_question_pending_without_swallowing_choices() {
        let mut im = image(180, 92);
        for y in 0..im.height {
            for x in 104..107 {
                im.rgba[y * im.width + x] = [55, 77, 99, 255];
            }
        }
        let left = [
            "記録はここに残した。",
            "けれど山の向こうに",
            "朝の光が�くまで",
            "誰にも渡さないで",
            "戸口で待っていて。",
        ];
        let options = ["北口", "西口", "南口", "東口"];
        let mut rows = Vec::new();
        for (j, t) in left.iter().enumerate() {
            rows.push(add(&mut im, 8, 3 + j * 16, t));
        }
        for (j, t) in options.iter().enumerate() {
            rows.push(add(&mut im, 118, 3 + j * 16, t));
        }
        let f = fields(&im, rows, &[]).unwrap();
        assert_eq!(f.len(), 5, "{f:#?}");
        assert_eq!(f[0].lines.len(), 5);
        assert_eq!(f[0].status, FieldStatus::Pending);
        assert_eq!(f[0].text, left.join("\n"));
        assert!(f[1..]
            .iter()
            .all(|p| p.status == FieldStatus::Confirmed && p.rect.left == 118));
    }
    #[test]
    fn false_layers_and_protected_roles_cannot_publish_but_unreferenced_is_not_a_veto() {
        let mut im = image(80, 18);
        let q = add(&mut im, 8, 4, "星明かり");
        let role = |kind| RoleEvidence {
            kind,
            rect: Some(q.rect),
            mask: None,
            detail: "synthetic role".into(),
        };
        let x = fields(&im, vec![q.clone()], &[role(RoleKind::Unreferenced)]).unwrap();
        assert_eq!(x[0].status, FieldStatus::Confirmed);
        let x = fields(&im, vec![q.clone()], &[role(RoleKind::RuntimeGlyphBank)]).unwrap();
        assert_eq!(x[0].status, FieldStatus::Protected);
        let x = fields(&im, vec![q.clone()], &[role(RoleKind::AmbiguousResource)]).unwrap();
        assert_eq!(x[0].status, FieldStatus::Pending);
        let mut bad = q;
        bad.layers[0].colors[0] = color([1, 2, 3, 255]);
        assert_eq!(
            fields(&im, vec![bad], &[]).unwrap()[0].status,
            FieldStatus::Pending
        );
    }
}

#[cfg(test)]
mod pipeline_regressions {
    use super::super::{
        glyph::{GlyphCatalog, GlyphCell},
        joining, locator, paper,
        types::*,
    };
    use std::{collections::BTreeSet, fs::File, io::Read, path::PathBuf};
    /// Exercise the natural inventory → source glyphs → field proof, with
    /// original bitmap face records from the repository's licensed archive.
    /// The generated strings and pictures are not extracted game assets.
    fn inventory(chars: &str) -> GlyphCatalog {
        let path = std::env::var_os("WINDY_TEST_MODULES")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules"));
        let zip = File::open(path.join("PictureFonts/misaki-gothic.zip")).unwrap();
        let mut archive = zip::ZipArchive::new(zip).unwrap();
        let wanted: BTreeSet<_> = chars.chars().filter(|c| !c.is_whitespace()).collect();
        let mut cells = Vec::new();
        for year in ["2021", "2012"] {
            let mut bytes = Vec::new();
            archive
                .by_name(&format!("{year}.columns"))
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(bytes.len() % 13, 0);
            for row in bytes.chunks_exact(13) {
                let Some(ch) = char::from_u32(u32::from_le_bytes(row[..4].try_into().unwrap()))
                else {
                    continue;
                };
                let w = usize::from(row[4]);
                if wanted.contains(&ch) && w > 0 {
                    cells.push(GlyphCell {
                        face: 0,
                        ch,
                        height: 8,
                        columns: row[5..5 + w]
                            .iter()
                            .map(|b| u16::from(b.reverse_bits()))
                            .collect(),
                    });
                }
            }
        }
        assert!(wanted.iter().all(|ch| cells.iter().any(|c| c.ch == *ch)));
        GlyphCatalog::from_cells(cells, vec![])
    }
    fn photo(cat: &GlyphCatalog, rows: &[(usize, usize, &str)], w: usize, h: usize) -> ScanImage {
        let pal = vec![[13, 16, 18, 255], [241, 244, 236, 255], [223, 189, 80, 255]];
        let mut ix = vec![0u8; w * h];
        for &(mut x, y, text) in rows {
            for ch in text.chars() {
                if ch.is_whitespace() {
                    x += if ch.is_ascii() { 4 } else { 8 };
                    continue;
                }
                let c = cat.cells.iter().find(|c| c.ch == ch).unwrap();
                for (dx, &col) in c.columns.iter().enumerate() {
                    for dy in 0..8 {
                        if col & (1u16 << dy) != 0 {
                            ix[(y + dy) * w + x + dx] = 1;
                        }
                    }
                }
                x += c.columns.len();
            }
        }
        ScanImage::new(
            w,
            h,
            ix.iter().map(|i| pal[usize::from(*i)]).collect(),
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
    fn scan(im: &ScanImage, cat: &GlyphCatalog) -> Vec<FieldProposal> {
        let hits = locator::locate(im, cat).unwrap();
        let lines = joining::join(im, &hits, cat).unwrap();
        let rows = lines
            .iter()
            .map(|l| paper::prove_line(im, l, &SystemTables::default(), "synthetic"))
            .collect();
        super::fields(im, rows, &[]).unwrap()
    }
    #[test]
    fn real_misaki_spacing_prices_and_independent_labels_scan_without_hand_supplied_lines() {
        let text = "風の声　耳をすます乾いた草15G丸い石101G山の糸80G";
        let cat = inventory(text);
        let im = photo(&cat, &[(12, 2, "風の声　耳をすます")], 130, 18);
        let f = scan(&im, &cat);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].status, FieldStatus::Confirmed);
        assert_eq!(f[0].text, "風の声　耳をすます");
        let im = photo(
            &cat,
            &[
                (12, 2, "乾いた草"),
                (116, 2, "15G"),
                (12, 18, "丸い石"),
                (112, 18, "101G"),
                (12, 34, "山の糸"),
                (116, 34, "80G"),
            ],
            160,
            50,
        );
        let f = scan(&im, &cat);
        let eligible = f
            .iter()
            .filter(|p| p.status == FieldStatus::Confirmed)
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(eligible, vec!["乾いた草", "丸い石", "山の糸"]);
        let protected = f
            .iter()
            .filter(|p| p.status == FieldStatus::Protected && p.kind == FieldKind::Price)
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(protected, vec!["15G", "101G", "80G"]);
    }
}
