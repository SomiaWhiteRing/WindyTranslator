//! Semantic grouping on *one source frame*. No file names, translated strings or
//! prior layout enter these decisions. Proposed groups own their constituent
//! source rows, rather than treating a display line break as an export boundary.

use super::types::LayerKind;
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
    text.ends_with(['。', '｡', '！', '？', '!', '?'])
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
            .any(|s| s.contains(['，', '。', '｡', '！', '？', '!', '?', '、', '；']))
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
fn projected(im: &ScanImage, p: &ProvedLine, x: usize, y: usize) -> Option<PixelColor> {
    let r = p.rect;
    let q = p.paper.as_ref()?;
    match q.kind {
        PaperKind::Solid | PaperKind::TransparentSolid => q.pixels.first().copied(),
        PaperKind::SharedWitness => {
            if r.contains(x, y) {
                return base_at(p, x, y);
            }
            // finish_shared has already agreed on every mutually visible
            // original sample; writeback reopens the independently identified
            // sources. A local edge colour must never substitute for a peer.
            let band = Rect::new(0, r.top, im.width, r.bottom);
            if q.shared.len() < 2
                || !band.contains(x, y)
                || q.shared.iter().any(|p| {
                    p.band != band || p.visible.rect != band || p.source.fingerprint.is_empty()
                })
            {
                return None;
            }
            let mut first = None;
            for p in &q.shared {
                if !p.visible.get(x, y) {
                    continue;
                }
                if first.is_some_and(|s| s != p.source.fingerprint.as_str()) {
                    return im.pixel(x, y);
                }
                first = Some(p.source.fingerprint.as_str());
            }
            None
        }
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
            let ca = projected(im, a, x, y);
            let cb = projected(im, b, x, y);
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
    if pa.kind.uniform() && pb.kind.uniform() && pa.pixels.first() != pb.pixels.first() {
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
fn meaningful_single_context(chars: &[char]) -> bool {
    let v: Vec<_> = chars.iter().copied().map(syntax).collect();
    let cjk = |c: char| ('㐀'..='鿿').contains(&c);
    let jp = v.iter().filter(|&&c| japanese(c)).count();
    if jp != 1 {
        return false;
    }
    if v.iter().any(|c| c.is_numeric()) {
        return true;
    }
    match &v[..] {
        ['【', c, '】'] | ['『', c, '』'] | ['「', c, '」'] if cjk(*c) => return true,
        [c, k] if cjk(*c) && (*k == ':' || ('α'..='ω').contains(k)) => return true,
        [c, 'ー'] if ('ァ'..='ヺ').contains(c) => return true,
        _ => (),
    }
    if let Some((&end, prefix)) = v.split_last() {
        if japanese(end)
            && prefix.len() > 1
            && prefix.last() == Some(&':')
            && prefix[..prefix.len() - 1].iter().all(|c| *c == '?')
        {
            return true;
        }
    }
    false
}
/// A single exact square may be a sprite or a runtime bank. It needs
/// independent layout evidence: a measured slot, whole-image account, or a
/// repeated aligned column containing a longer, proved companion.
fn legitimate_short(
    im: &ScanImage,
    rs: &[ProvedLine],
    i: usize,
    roles: &[RoleEvidence],
    independent_fixed: &[bool],
    column_cache: &mut [Option<Option<ColumnEvidence>>],
) -> bool {
    let p = &rs[i];
    let txt = p.line.text();
    let chars: Vec<_> = txt.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.is_empty() {
        return false;
    }
    if !p.line.letters.iter().any(|l| l.hit.shape.anchor)
        && !(chars.len() == 1 && japanese(chars[0]) && super::grid::supports_label(im, p, rs))
    {
        return false;
    }
    if chars.len() > 1 {
        // A source-supported Latin label in a measured slot is legitimate.
        let jp = chars.iter().filter(|&&c| japanese(c)).count();
        let english_heading = txt.rsplit_once(' ').is_some_and(|(left, right)| {
            left.chars()
                .next()
                .is_some_and(|c| syntax(c).is_ascii_alphabetic())
                && left
                    .chars()
                    .map(syntax)
                    .all(|c| c.is_ascii_alphabetic() || " .-".contains(c))
                && right.chars().count() == 1
                && right.chars().all(|c| ('㐀'..='鿿').contains(&c))
        });
        let repeated_kana = chars
            .iter()
            .filter(|&&c| ('ｦ'..='ﾝ').contains(&c))
            .copied()
            .collect::<Vec<_>>();
        if repeated_kana.len() >= 2
            && repeated_kana.iter().all(|c| c == &repeated_kana[0])
            && chars
                .iter()
                .all(|c| *c == repeated_kana[0] || !c.is_alphanumeric())
        {
            return false;
        }
        return (jp >= 2
            && (chars.iter().filter(|c| !"。！？".contains(**c)).count() == 2
                || p.line
                    .letters
                    .iter()
                    .filter(|g| {
                        g.hit.shape.area >= usize::from(p.line.size)
                            && g.ch().is_some_and(char::is_alphanumeric)
                    })
                    .count()
                    >= 2))
            || meaningful_single_context(&chars)
            || english_heading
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
        .filter(|q| q.kind.uniform())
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
    if let Some(bg) = p
        .paper
        .as_ref()
        .filter(|q| q.kind.uniform())
        .and_then(|q| q.pixels.first())
        .copied()
    {
        let (l, r, _) = lane(im, p);
        if l > 0
            && r < im.width
            && (l + r).abs_diff(p.rect.left + p.rect.right) <= 2
            && (p.rect.top..p.rect.bottom).all(|y| {
                (l..r).all(|x| {
                    im.pixel(x, y) == Some(bg)
                        || p.ink.get(x, y)
                        || p.layers.iter().any(|m| m.mask.get(x, y))
                })
            })
        {
            return true;
        }
        // Two rows cannot estimate a pitch statistically. Instead account
        // for the entire raster, and require an independent complete
        // neighbour on exactly the same column (or matching isolated slots).
        if rs.len() == 2 {
            let q = &rs[1 - i];
            let pair = q.line.size == p.line.size
                && q.paper
                    .as_ref()
                    .is_some_and(|v| v.kind.uniform() && v.pixels.first() == Some(&bg))
                && q.issue.is_none()
                && q.line.confirmed_text().is_some()
                && ((q.line.letters.len() > 1
                    && q.rect.left == p.rect.left
                    && (sz..=2 * sz).contains(&q.rect.top.abs_diff(p.rect.top)))
                    || (im.height == sz
                        && q.line.letters.len() == 1
                        && q.rect.left != p.rect.left
                        && (q.rect.left + p.rect.right).abs_diff(im.width) <= 1
                        && 2 * q.rect.left.abs_diff(p.rect.left) == im.width));
            if pair
                && (0..im.height).all(|y| {
                    (0..im.width).all(|x| {
                        im.pixel(x, y) == Some(bg)
                            || [q, p].iter().any(|o| {
                                o.ink.get(x, y) || o.layers.iter().any(|m| m.mask.get(x, y))
                            })
                    })
                })
            {
                return true;
            }
        }
    }
    continuous_column(im, rs, i, roles, independent_fixed, column_cache)
}

/// One actual, independently complete row eligible to witness list ownership.
/// Shade is a measured pixel layer (including the native palette index), not
/// an assumed default. Alternative font providers are only equivalent when
/// the very same selected source codepoint and physical metrics are proved.
#[derive(Clone)]
struct ColumnEvidence {
    lane: (usize, usize, u8),
    limits: (usize, Option<usize>),
    paper: PaperKind,
    effects: (Option<PixelColor>, Option<PixelColor>),
    faces: BTreeSet<(u8, bool)>,
    multi: bool,
}
fn column_member(
    im: &ScanImage,
    rows: &[ProvedLine],
    i: usize,
    roles: &[RoleEvidence],
    independent_fixed: &[bool],
) -> Option<ColumnEvidence> {
    // A readable row of a different field (including a whole paragraph
    // member) is not an independent longer list item, and cannot lend its
    // ownership to a neighbouring single glyph. Likewise a raw reading
    // with an unclosed actual source field is not an ownership witness.
    if !independent_fixed.get(i).copied().unwrap_or(false) {
        return None;
    }
    let p = &rows[i];
    let paper = p.paper.as_ref()?;
    let text = p.line.confirmed_text()?;
    if text.contains([UNKNOWN, INLINE])
        || !literal_complete(im, rows, &[i], &text)
        || p.issue.is_some()
        || p.grid.is_some()
        || !p.protected.is_empty()
        || roles
            .iter()
            .any(|r| (protects(r.kind) || unsettled(r.kind)) && role_hits_source(r, p))
        || super::joining::reserved_control(i, rows)
        || crosses_baseline(im, p)
        || !proof_ok(im, p)
        || !complete_side(im, p, roles, true)
        || !complete_side(im, p, roles, false)
    {
        return None;
    }
    let mut effects = (None, None);
    for layer in &p.layers {
        let dest = match layer.kind {
            LayerKind::Primary => continue,
            LayerKind::Shadow => &mut effects.0,
            LayerKind::Outline => &mut effects.1,
            _ => return None,
        };
        let color = *layer.colors.first()?;
        if dest.is_some() || !layer.colors.iter().all(|&c| c == color) {
            return None;
        }
        *dest = Some(color);
    }
    let mut faces: Option<BTreeSet<_>> = None;
    let mut glyphs = 0;
    for g in &p.line.letters {
        let v = g.variant.as_ref()?;
        if g.hit.shape.area == 0 && v.ch.is_whitespace() {
            continue;
        }
        if g.hit.shape.area == 0 {
            return None;
        }
        let equivalents = g
            .hit
            .shape
            .variants
            .iter()
            .filter(|u| {
                u.ch == v.ch
                    && u.advance == v.advance
                    && u.bearing == v.bearing
                    && u.bold == v.bold
                    && u.missing_column == v.missing_column
                    && u.cropped_bottom == v.cropped_bottom
                    && u.kind == v.kind
            })
            .map(|u| (u.face, u.bold))
            .collect::<BTreeSet<_>>();
        let common = faces.get_or_insert_with(|| equivalents.clone());
        common.retain(|f| equivalents.contains(f));
        if common.is_empty() {
            return None;
        }
        glyphs += usize::from(v.ch.is_alphanumeric());
    }
    if glyphs == 0 || !p.line.letters.iter().any(|g| g.hit.shape.anchor) {
        return None;
    }
    Some(ColumnEvidence {
        lane: lane(im, p),
        limits: (p.line.column_start, p.line.column_end),
        paper: paper.kind,
        effects,
        faces: faces?,
        multi: glyphs > 1,
    })
}
fn column_cached(
    im: &ScanImage,
    rows: &[ProvedLine],
    i: usize,
    roles: &[RoleEvidence],
    independent_fixed: &[bool],
    cache: &mut [Option<Option<ColumnEvidence>>],
) -> Option<ColumnEvidence> {
    cache[i]
        .get_or_insert_with(|| column_member(im, rows, i, roles, independent_fixed))
        .clone()
}
fn same_column_domain(a: &ColumnEvidence, b: &ColumnEvidence) -> bool {
    a.lane == b.lane && a.limits == b.limits && a.paper == b.paper && a.effects == b.effects
}
fn column_gap_clear(
    im: &ScanImage,
    a: &ProvedLine,
    b: &ProvedLine,
    roles: &[RoleEvidence],
) -> bool {
    if !same_surface(im, a, b) || horizontal_wall(im, a, b) {
        return false;
    }
    let union = a.rect.union(b.rect);
    let corridor = Rect::new(union.left, a.rect.bottom, union.right, b.rect.top);
    !corridor.valid()
        || !roles.iter().any(|r| {
            if !protects(r.kind) && !unsettled(r.kind) {
                return false;
            }
            let Some(inter) = r.rect.unwrap_or(corridor).intersect(corridor) else {
                return false;
            };
            (inter.top..inter.bottom).any(|y| (inter.left..inter.right).any(|x| effect_at(r, x, y)))
        })
}
/// Port the old continuous equal-pitch column warrant: a single visually
/// complete longer label can establish the field ownership of distant short
/// entries in the SAME actual list. A local window of three rows is not the
/// entire list. The relation is not paragraph grouping or a reading override.
fn continuous_column(
    im: &ScanImage,
    rs: &[ProvedLine],
    i: usize,
    roles: &[RoleEvidence],
    independent_fixed: &[bool],
    cache: &mut [Option<Option<ColumnEvidence>>],
) -> bool {
    let p = &rs[i];
    let sz = usize::from(p.line.size);
    let Some(target) = column_cached(im, rs, i, roles, independent_fixed, cache) else {
        return false;
    };
    // Don't pre-filter bad rows (or a different shade) out of the physical
    // lane: they break a chain rather than disappearing into an artificial gap.
    let column: Vec<_> = rs
        .iter()
        .enumerate()
        .filter(|(_, q)| q.line.size == p.line.size && q.rect.left.abs_diff(p.rect.left) <= 2)
        .map(|(j, _)| j)
        .collect();
    let Some(pos) = column.iter().position(|&j| j == i) else {
        return false;
    };
    if !column.iter().any(|&j| {
        rs[j]
            .line
            .letters
            .iter()
            .filter(|g| g.hit.shape.area > 0 && g.ch().is_some_and(char::is_alphanumeric))
            .count()
            > 1
    }) {
        return false;
    }
    let duplicate = |j: usize| {
        j.checked_sub(1)
            .is_some_and(|k| rs[column[k]].line.top.abs_diff(rs[column[j]].line.top) <= 1)
            || j + 1 < column.len()
                && rs[column[j + 1]].line.top.abs_diff(rs[column[j]].line.top) <= 1
    };
    if duplicate(pos) {
        return false;
    }
    for start in 0..=pos.min(column.len().saturating_sub(2)) {
        if start + 2 >= column.len() {
            break;
        }
        let (a, b) = (column[start], column[start + 1]);
        // Whole-column tolerance is relative to the first source row, not
        // an accumulating +/-1 drift at every step.
        let first = rs[a].rect.top;
        let pitch = rs[b].rect.top.saturating_sub(first);
        if !(sz..=sz * 3 / 2).contains(&pitch) {
            continue;
        }
        let Some(head) = column_cached(im, rs, a, roles, independent_fixed, cache) else {
            continue;
        };
        if duplicate(start) || !same_column_domain(&target, &head) {
            continue;
        }
        let mut common = head.faces.clone();
        let mut multi = head.multi;
        let mut prev = a;
        for j in start + 1..column.len() {
            let k = column[j];
            if duplicate(j)
                || rs[k]
                    .rect
                    .top
                    .abs_diff(first.saturating_add((j - start).saturating_mul(pitch)))
                    > 1
            {
                break;
            }
            let Some(next) = column_cached(im, rs, k, roles, independent_fixed, cache) else {
                break;
            };
            if !same_column_domain(&target, &next)
                || !column_gap_clear(im, &rs[prev], &rs[k], roles)
            {
                break;
            }
            common.retain(|f| next.faces.contains(f));
            if common.is_empty() {
                break;
            }
            multi |= next.multi;
            if j - start >= 2 && j >= pos && multi {
                return true;
            }
            prev = k;
        }
    }
    false
}

fn crosses_baseline(im: &ScanImage, p: &ProvedLine) -> bool {
    for l in &p.line.letters {
        let g = &l.hit;
        let n = usize::from(p.line.size);
        if g.shape.anchor || !(n.saturating_sub(1)..=n).contains(&g.shape.area) {
            continue;
        }
        let mut stroke = vec![];
        for dy in 0..usize::from(g.shape.height) {
            for (dx, &c) in g.shape.columns.iter().enumerate() {
                if c & (1 << dy) != 0 {
                    stroke.push((g.left as i32 + dx as i32, g.top + dy as i32));
                }
            }
        }
        if stroke.len() < 3 {
            continue;
        }
        let step = (stroke[1].0 - stroke[0].0, stroke[1].1 - stroke[0].1);
        if step.1 != 1
            || !stroke
                .windows(2)
                .all(|v| (v[1].0 - v[0].0, v[1].1 - v[0].1) == step)
        {
            continue;
        }
        let k = stroke.len() - 1;
        for ((x, y), s) in [(stroke[0], -1), (stroke[k], 1)] {
            let xx = x + s * step.0;
            let yy = y + s;
            if xx >= 0
                && yy >= 0
                && x >= 0
                && y >= 0
                && im
                    .pixel(xx as usize, yy as usize)
                    .is_some_and(|a| Some(a) == im.pixel(x as usize, y as usize))
            {
                return true;
            }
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
            im.pixel(x, y) == Some(first)
                && projected(im, p, x, y).is_some_and(|base| first != base)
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
            let Some(bg) = projected(im, p, x, y).or_else(|| {
                (p.paper.as_ref()?.kind != PaperKind::SharedWitness)
                    .then(|| base_at(p, if left { r.left } else { r.right - 1 }, y))
                    .flatten()
            }) else {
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
/// Proof rectangles may extend one blank pixel for source cast verification.
/// A vertical glyph still occupies its actual advance cell; require that
/// every owned pen/cast pixel fits *that* cell and that both sides and the
/// paper inside it are independently observed.
fn vertical_cell(im: &ScanImage, p: &ProvedLine) -> Option<(Rect, PixelColor, PixelColor)> {
    if p.line.letters.len() != 1
        || p.line.column_end.is_some()
        || p.line.column_start != 0
        || p.issue.is_some()
        || p.grid.is_some()
        || !p.protected.is_empty()
    {
        return None;
    }
    let g = &p.line.letters[0];
    let v = g.variant.as_ref()?;
    let n = usize::from(p.line.size);
    let x = usize::try_from(g.origin()).ok()?;
    let y = usize::try_from(p.line.top).ok()?;
    let r = Rect::new(x, y, x.checked_add(n)?, y.checked_add(n)?);
    if g.unresolved
        || !g.ch().is_some_and(japanese)
        || v.advance != n as i16
        || g.dy != 0
        || !r.within(im.width, im.height)
        || !p.rect.contains_rect(r)
        || p.layers.iter().any(|l| {
            !matches!(l.kind, LayerKind::Primary | LayerKind::Shadow)
                || (l.mask.rect.top..l.mask.rect.bottom).any(|yy| {
                    (l.mask.rect.left..l.mask.rect.right)
                        .any(|xx| l.mask.get(xx, yy) && !r.contains(xx, yy))
                })
        })
    {
        return None;
    }
    let shade = p.layers.iter().find(|l| l.kind == LayerKind::Shadow)?;
    let s = *shade.colors.first()?;
    if !shade.colors.iter().all(|c| *c == s) {
        return None;
    }
    let paper = p.paper.as_ref()?;
    if !paper.rect.contains_rect(r) {
        return None;
    }
    let c = base_at(p, x, y)?;
    if !(r.top..r.bottom).all(|yy| {
        (r.left..r.right).all(|xx| base_at(p, xx, yy) == Some(c))
            && [
                r.left.checked_sub(1),
                (r.right < im.width).then_some(r.right),
            ]
            .into_iter()
            .flatten()
            .all(|xx| im.pixel(xx, yy) == Some(c))
    }) {
        return None;
    }
    Some((r, c, s))
}
fn vertical_chains(
    im: &ScanImage,
    rows: &[ProvedLine],
    ids: &[usize],
    words: &[String],
) -> Vec<(Vec<usize>, FieldKind)> {
    let mut live = BTreeMap::<(usize, usize), Vec<usize>>::new();
    let mut proof = BTreeMap::new();
    for &i in ids {
        if let Some(p) = vertical_cell(im, &rows[i]) {
            proof.insert(i, p);
        }
    }
    for &i in ids {
        let Some(&(r, bg, shade)) = proof.get(&i) else {
            continue;
        };
        let n = r.height();
        let mut options = BTreeSet::new();
        for pitch in [n, 16] {
            let Some(top) = r.top.checked_sub(pitch) else {
                continue;
            };
            for x in r.left.saturating_sub(1)..=r.left + 1 {
                let Some(run) = live.get(&(x, top)) else {
                    continue;
                };
                let (a, old, c) = proof[run.last().unwrap()];
                let first = proof[&run[0]].0;
                if old != bg
                    || c != shade
                    || r.top - a.top != pitch
                    || first.left.abs_diff(r.left) > 1
                    || r.top - first.top != pitch * run.len()
                {
                    continue;
                }
                let lo = r.left.min(a.left).saturating_sub(1);
                let hi = (r.right.max(a.right) + 1).min(im.width);
                if (a.bottom..r.top).all(|yy| (lo..hi).all(|xx| im.pixel(xx, yy) == Some(bg))) {
                    options.insert((x, top));
                }
            }
        }
        let mut group = if options.len() == 1 {
            live.remove(options.first().unwrap()).unwrap()
        } else {
            vec![]
        };
        group.push(i);
        live.insert((r.left, r.top), group);
    }
    live.into_values()
        .filter(|g| {
            g.len() >= 2
                && (proof[&g[0]].0.bottom == proof[&g[1]].0.top
                    || g.len() >= 3
                        && g.iter()
                            .any(|i| words[*i].chars().any(|c| ('ぁ'..='ヺ').contains(&c))))
        })
        .map(|v| (v, FieldKind::Vertical))
        .collect()
}
/// Recover the old actual panel edge observation, including an edge at
/// x=0 or x=width-1. `rail_spans` deliberately looks for internal two-sided
/// dividers; a real exterior wall has no pixels on its other side.
fn measured_panel(im: &ScanImage, p: &ProvedLine, continuation: bool) -> Option<(usize, usize)> {
    let paper = p.paper.as_ref()?;
    let r = p.rect;
    if !p.protected.is_empty()
        || p.issue.is_some()
        || r.left == 0
        || r.right == im.width
        || !r.within(im.width, im.height)
        || !matches!(paper.kind, PaperKind::Solid | PaperKind::RowGradient)
    {
        return None;
    }
    let mut reference = Vec::new();
    for y in r.top..r.bottom {
        let c = base_at(p, r.left, y)?;
        if (r.left..r.right).any(|x| base_at(p, x, y) != Some(c)) {
            return None;
        }
        reference.push(c);
    }
    let count = |x: usize| {
        (r.top..r.bottom)
            .filter(|&y| im.pixel(x, y) != Some(reference[y - r.top]))
            .count()
    };
    let a = (0..r.left).rev().find(|&x| count(x) > 0)?;
    let b = (r.right..im.width).find(|&x| count(x) > 0)?;
    if count(b) != r.height() || (!continuation && count(a) != r.height()) || a + 1 >= b {
        return None;
    }
    Some((a + 1, b))
}
/// A complete unpunctuated continuation in a real measured source pane.
/// Width is a physical wrap constraint, not a dictionary of final words;
/// a short list or a repeated label must not become a paragraph solely
/// because the next baseline has the same x coordinate.
fn panel_runs(
    im: &ScanImage,
    rows: &[ProvedLine],
    words: &[String],
    ids: &[usize],
    groups: &mut Vec<Vec<usize>>,
) {
    let mut run = Vec::<usize>::new();
    let mut panel = None;
    let mut pitch = None;
    let close =
        |run: &mut Vec<usize>, pnl: Option<(usize, usize)>, groups: &mut Vec<Vec<usize>>| {
            if let Some((l, r)) = pnl {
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
                {
                    let x = rows[run[0]].rect.left;
                    let column = rows.iter().filter(|p| p.rect.left.abs_diff(x) <= 1);
                    let first = column.clone().map(|p| p.rect.top).min().unwrap_or(0);
                    let last = column.map(|p| p.rect.bottom).max().unwrap_or(0);
                    if last.saturating_sub(first) <= r - l {
                        groups.push(run.clone())
                    }
                }
            }
            run.clear();
        };
    for &i in ids {
        let p = &rows[i];
        let word = &words[i];
        let same_y = ids
            .iter()
            .any(|&j| j != i && rows[j].line.top == p.line.top);
        let eligible = !same_y
            && !layout_signal(p)
            && !personal_slot(word)
            && !word.contains([
                '。', '｡', '！', '？', '!', '?', '・', '●', '「', '」', '『', '』', '=', '＝',
                '〔', '〕', UNKNOWN,
            ])
            && n(word) >= 5;
        if !eligible {
            close(&mut run, panel, groups);
            panel = None;
            pitch = None;
            continue;
        }
        let extends = run.last().is_some_and(|&j| {
            let a = &rows[j];
            let Some((l, r)) = panel else { return false };
            let size = usize::from(p.line.size);
            let dy = p.line.top - a.line.top;
            let rail = (a.rect.bottom..p.rect.top).all(|y| {
                im.pixel(r, y)
                    .is_some_and(|c| im.pixel(r - 1, y).is_some_and(|inside| c != inside))
            });
            let yes = measured_panel(im, p, true) == panel
                && (size as i32..=2 * size as i32).contains(&dy)
                && pitch.is_none_or(|prior: i32| prior.abs_diff(dy) <= 1)
                && a.rect.left.abs_diff(p.rect.left) <= 2
                && a.rect.left.saturating_sub(l) <= size
                && p.rect.left.saturating_sub(l) <= size
                && a.rect.right + 2 * size >= r
                && rail
                && !horizontal_wall(im, a, p)
                && same_surface(im, a, p);
            if yes {
                pitch = Some(dy)
            }
            yes
        });
        if !extends {
            close(&mut run, panel, groups);
            panel = measured_panel(im, p, false);
            pitch = None;
        }
        if panel.is_some() {
            run.push(i)
        }
    }
    close(&mut run, panel, groups);
}

/// Competing/unknown ink keeps its whole paragraph pending. Do not use
/// that rule to swallow an independently proposed pair of complete
/// adjacent multi-line sentences: the whole band must be accounted for,
/// and every physical cut must follow an actual observed sentence mark.
fn terminal_cut(im: &ScanImage, p: &ProvedLine, word: &str) -> bool {
    if !finish(word) {
        return false;
    }
    let Some(g) = p.line.letters.last() else {
        return false;
    };
    let ends = |c: char| matches!(c, '。' | '｡' | '！' | '？' | '!' | '?');
    if !g.ch().is_some_and(ends)
        || g.hit.shape.area == 0
        || g.hit.shape.clipped
        || (g.unresolved && !g.hit.shape.variants.iter().all(|v| ends(v.ch)))
        || p.line.unread.iter().any(|r| r.right > g.hit.left)
    {
        return false;
    }
    if p.paper.is_some() {
        return complete_side(im, p, &[], false);
    }
    // Another unknown character in the row can prevent the complete
    // plate proof. A cut is still observable if the actual terminal
    // glyph and its independent exposed tail prove their own boundary.
    let Ok(y0) = usize::try_from(p.line.top) else {
        return false;
    };
    let Ok(start) = usize::try_from(g.origin()) else {
        return false;
    };
    let Ok(x) = usize::try_from(g.end().max(g.hit.right as i32)) else {
        return false;
    };
    let size = usize::from(p.line.size);
    let y1 = (y0 + size).min(im.height);
    let limit = p.line.column_end.unwrap_or(im.width).min(im.width);
    if y1 - y0 != size || x > limit || start >= x {
        return false;
    }
    if x == limit {
        return limit == im.width || p.line.column_end.is_some();
    }
    let right = (x + size).min(limit);
    let ink = |u: usize, v: usize| {
        let dy = v as i32 - g.hit.top;
        g.hit.left <= u
            && u < g.hit.right
            && dy >= 0
            && dy < i32::from(g.hit.shape.height)
            && g.hit.shape.columns[u - g.hit.left] & (1u16 << dy) != 0
    };
    (y0..y1).all(|v| {
        im.pixel(x, v).is_some_and(|c| {
            (x..right).all(|u| im.pixel(u, v) == Some(c))
                && (start..x).any(|u| {
                    im.pixel(u, v) == Some(c)
                        && !ink(u, v)
                        && !(u > 0 && v > 0 && ink(u - 1, v - 1))
                })
        })
    })
}
fn fully_partitioned_sentences(
    im: &ScanImage,
    rows: &[ProvedLine],
    band: &[usize],
    groups: &[Vec<usize>],
    words: &[String],
) -> bool {
    let mut k = 0;
    let mut parts = 0;
    while k < band.len() {
        let Some(g) = groups
            .iter()
            .filter(|g| g.len() >= 2 && g.len() < band.len() && band[k..].starts_with(g.as_slice()))
            .filter(|g| {
                k + g.len() == band.len()
                    || terminal_cut(im, &rows[*g.last().unwrap()], &words[*g.last().unwrap()])
            })
            .max_by_key(|g| g.len())
        else {
            return false;
        };
        k += g.len();
        parts += 1;
    }
    parts >= 2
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
                if !fully_partitioned_sentences(im, rows, band, groups, words) {
                    groups.push(band.clone());
                }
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
        // Old `_panel_groups` measured actual source paper to both
        // physical edges; frame-edge rails are valid walls as well.
        panel_runs(im, rows, words, &ids, &mut groups);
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
        unions.extend(vertical_chains(im, rows, &ids, words));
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
/// A caption is measured from the actual occupied scanlines *before* deciding
/// if all of those rows have a reading. In particular an entire missing row
/// is not represented by a locator hit; absence of hits is not blank paper.
struct MeasuredBlock {
    members: Vec<usize>,
    missing_rows: Vec<Rect>,
    extra_ink: Vec<Rect>,
}
fn observed_bands(im: &ScanImage, region: Rect, bg: PixelColor, size: usize) -> Option<Vec<Rect>> {
    let mut bands: Vec<(Rect, usize)> = Vec::new();
    for y in region.top..region.bottom {
        let mut first = region.right;
        let mut right = region.left;
        for x in region.left..region.right {
            if im.pixel(x, y) != Some(bg) {
                first = first.min(x);
                right = x + 1;
            }
        }
        if first >= right {
            continue;
        }
        // A physical wall, window border, mixed paper or attached artwork is
        // not an unread text row. Require exposed original paper at both ends.
        if first == region.left || right == region.right {
            return None;
        }
        let r = Rect::new(first, y, right, y + 1);
        if let Some((prev, ink_rows)) = bands.last_mut() {
            if y - prev.bottom <= 1 {
                *prev = prev.union(r);
                *ink_rows += 1;
                continue;
            }
        }
        bands.push((r, 1));
    }
    if bands
        .iter()
        .any(|(r, n)| *n < size / 2 || r.height() > size + 1 || r.width() <= size)
    {
        return None;
    }
    Some(bands.into_iter().map(|(r, _)| r).collect())
}
fn measurable_text(p: &ProvedLine, text: &str) -> bool {
    // The independently measured centred terminal graphic belongs *inside*
    // this paragraph. Do not restore the old split into separate source lines
    // merely because its captured original is a placeholder rather than text.
    let text = text
        .strip_suffix(INLINE)
        .filter(|prefix| {
            p.line.size == 12
                && p.line.column_end.is_none()
                && !prefix.contains(INLINE)
                && prefix.chars().any(|c| ('ぁ'..='ゖ').contains(&c))
                && p.line
                    .letters
                    .last()
                    .is_some_and(|g| g.ch() == Some(INLINE) && g.hit.shape.area > 0)
                && p.layers.iter().any(|q| q.kind == LayerKind::InlineArt)
        })
        .unwrap_or(text);
    !p.line.strip
        && !text.contains([
            INLINE, ':', '：', '◆', '★', '※', '［', '］', '[', ']', '→', '←', '↑', '↓',
        ])
        && !(text.contains('【') && text.contains('】'))
        && !bullet(text)
}
/// All numbers here are in the observed glyph grid, not in filenames,
/// fixed window coordinates, or a dictionary of captions.
fn raster_blocks(im: &ScanImage, rows: &[ProvedLine], words: &[String]) -> Vec<MeasuredBlock> {
    let mut by_lane = BTreeMap::<(usize, usize, u8), Vec<usize>>::new();
    for (i, p) in rows.iter().enumerate() {
        by_lane.entry(lane(im, p)).or_default().push(i);
    }
    let mut blocks = vec![];
    for ((l, r, sz), ids) in by_lane {
        let s = usize::from(sz);
        let w = r - l;
        let h = im.height;
        if s == 0
            || w < 3 * s
            || h <= 2 * s
            || h > w
            || ids.is_empty()
            || !ids
                .iter()
                .all(|&i| measurable_text(&rows[i], &words[i]) && rows[i].line.top >= 0)
            || !ids.iter().any(|&i| {
                rows[i].line.letters.iter().any(|v| v.hit.shape.anchor) && n(&words[i]) >= 3
            })
        {
            continue;
        }
        // One independently witnessed solid surface; non-solid proofs use
        // the ordinary graph, not an invented flat border.
        let mut sols = ids.iter().filter_map(|&i| rows[i].paper.as_ref());
        let Some(first) = sols.next() else {
            continue;
        };
        let Some(&bg) = first.pixels.first() else {
            continue;
        };
        if first.kind != PaperKind::Solid
            || sols.any(|p| p.kind != PaperKind::Solid || p.pixels.first() != Some(&bg))
        {
            continue;
        }
        let framed = l > 0 || r < im.width;
        let outer_uniform = (l..r)
            .all(|x| im.pixel(x, 0) == Some(bg) && im.pixel(x, h - 1) == Some(bg))
            && (0..h).all(|y| im.pixel(l, y) == Some(bg) && im.pixel(r - 1, y) == Some(bg));
        let compact = h <= 3 * s && (l + 1..r).all(|x| im.pixel(x, 0) == im.pixel(l, 0));
        let crop = if compact && !outer_uniform { s / 2 } else { 0 };
        let Some(bands) = observed_bands(im, Rect::new(l + crop, 0, r - crop, h), bg, s) else {
            continue;
        };
        if bands.len() < 2 || !(h > 3 * s && outer_uniform || compact || framed) {
            continue;
        }
        let gaps: Vec<_> = bands.windows(2).map(|rs| rs[1].top - rs[0].top).collect();
        if gaps.iter().any(|&d| d < s || d > 2 * s + 2)
            || gaps.iter().max().unwrap() - gaps.iter().min().unwrap() > 3
        {
            continue;
        }
        let center_x = bands
            .iter()
            .all(|b| (b.left + b.right).abs_diff(l + r) <= s);
        let center_y = (bands[0].top + bands.last().unwrap().bottom).abs_diff(h) <= s / 2 + 1;
        let left_x = bands.iter().map(|b| b.left).max().unwrap()
            - bands.iter().map(|b| b.left).min().unwrap()
            <= 2;
        let kana = ids
            .iter()
            .filter(|&&i| words[i].chars().any(|c| ('ぁ'..='ゖ').contains(&c)))
            .count();
        let centered = outer_uniform && center_x && center_y && kana * 2 >= ids.len();
        let tight = compact
            && bands.len() == 2
            && left_x
            && bands[0].left <= l + crop + 3
            && center_y
            && gaps[0] < 2 * s;
        // The old text-grid pass was limited to a standalone centred/compact
        // bitmap. An independently walled lane can supply the same scope,
        // but generic equally spaced menu words alone still do not.
        let panel = framed
            && left_x
            && bands.len() >= 3
            && ids.len() >= 2
            && kana * 2 >= ids.len()
            && ids
                .iter()
                .any(|&i| n(&words[i]) >= 6 && words[i].contains(['。', '、', '！', '？']));
        if !centered && !tight && !panel {
            continue;
        }
        let mut matches = vec![Vec::new(); bands.len()];
        let mut valid = true;
        for &i in &ids {
            let p = &rows[i];
            let top = p.line.top as usize;
            let which = bands.iter().position(|b| {
                b.top.abs_diff(top) <= 2
                    && b.top < top + s
                    && b.bottom <= top + s + 1
                    && b.left < p.rect.right
                    && p.rect.left < b.right
            });
            if let Some(j) = which {
                matches[j].push(i);
            } else {
                valid = false;
                break;
            }
        }
        if !valid {
            continue;
        }
        // Independently complete same-y slots are not one caption solely
        // because they are centred in combination (e.g. buttons in a row).
        if matches.iter().any(|g| {
            g.len() > 1
                && g.iter()
                    .all(|&i| rows[i].issue.is_none() && rows[i].line.confirmed_text().is_some())
        }) {
            continue;
        }
        let mut missing = Vec::new();
        let mut extra = Vec::new();
        for (b, g) in bands.iter().zip(&matches) {
            if g.is_empty() {
                missing.push(*b);
                continue;
            }
            // Every nonpaper sample must have a source owner. A stray stroke
            // beside a plausible surviving suffix must stay pending.
            let mut excess: Option<Rect> = None;
            for y in b.top..b.bottom {
                for x in b.left..b.right {
                    if im.pixel(x, y) != Some(bg)
                        && !g.iter().any(|&i| {
                            let p = &rows[i];
                            p.ink.get(x, y) || p.layers.iter().any(|q| q.mask.get(x, y))
                        })
                    {
                        let pt = Rect::new(x, y, x + 1, y + 1);
                        excess = Some(excess.map_or(pt, |e| e.union(pt)));
                    }
                }
            }
            if let Some(region) = excess {
                extra.push(region);
            }
        }
        // A walled pane with independently complete aligned labels is not
        // promoted into a single paragraph without prose/continuation
        // structure. The existing word graph already covers the clear case.
        if panel && !centered && !tight && missing.is_empty() && extra.is_empty() {
            continue;
        }
        blocks.push(MeasuredBlock {
            members: ids,
            missing_rows: missing,
            extra_ink: extra,
        });
    }
    blocks.sort_by_key(|b| std::cmp::Reverse(b.members.len()));
    blocks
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
    let mut used = BTreeSet::new();
    let mut groups: Vec<(Vec<usize>, FieldKind, Vec<Rect>, Vec<Rect>)> = Vec::new();
    for b in raster_blocks(im, &rows, &words) {
        if b.members.iter().any(|i| used.contains(i)) {
            continue;
        }
        used.extend(b.members.iter().copied());
        groups.push((b.members, FieldKind::Paragraph, b.missing_rows, b.extra_ink));
    }
    for (members, kind) in field_groups(im, &rows, &words) {
        if members.iter().all(|i| !used.contains(i)) {
            groups.push((members, kind, vec![], vec![]));
        } else {
            for i in members {
                if !used.contains(&i) {
                    groups.push((vec![i], FieldKind::Fixed, vec![], vec![]));
                }
            }
        }
    }
    groups.sort_by_key(|(ids, _, _, _)| ids[0]);
    let mut independent_fixed = vec![false; rows.len()];
    for (ids, kind, missing, extra) in &groups {
        if ids.len() == 1 && *kind == FieldKind::Fixed && missing.is_empty() && extra.is_empty() {
            independent_fixed[ids[0]] = true;
        }
    }
    let mut result = Vec::new();
    let mut column_cache = vec![None; rows.len()];
    for (members, proposed_kind, missing, extra) in groups {
        let rect = members
            .iter()
            .map(|&i| rows[i].rect)
            .chain(missing.iter().chain(&extra).copied())
            .reduce(Rect::union)
            .unwrap();
        let mut issues = Vec::new();
        let mut order = members
            .iter()
            .map(|&i| (rows[i].line.top, rows[i].rect.left, words[i].clone()))
            .collect::<Vec<_>>();
        for &r in &missing {
            issues.push(why(
                "reading",
                "an entire observed source row has no reliable reading",
                r,
            ));
            order.push((r.top as i32, r.left, UNKNOWN.to_string()));
        }
        for &r in &extra {
            issues.push(why(
                "boundary",
                "visible source ink outside the complete caption proof",
                r,
            ));
        }
        order.sort_by_key(|(y, x, _)| (*y, *x));
        let text = order
            .into_iter()
            .map(|(_, _, t)| t)
            .collect::<Vec<_>>()
            .join("\n");
        let mut protected = Vec::new();
        let mut blocked = false;
        for &i in &members {
            let p = &rows[i];
            for role in roles.iter().chain(&p.protected) {
                if protects(role.kind)
                    && (p.protected.contains(role)
                        || role.rect.is_none_or(|r| r.intersect(rect).is_some()))
                {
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
            if crosses_baseline(im, p) {
                issues.push(why(
                    "boundary",
                    "a non-anchor stroke continues beyond its supposed glyph cell",
                    p.rect,
                ));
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
            if members.len() == 1
                && !legitimate_short(im, &rows, i, roles, &independent_fixed, &mut column_cache)
            {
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
        let control = members.len() == 1 && super::joining::reserved_control(members[0], &rows);
        if control {
            blocked = true;
            issues.push(why(
                "ownership",
                "independently measured control slot",
                rect,
            ));
        }
        if reserve {
            blocked = true;
            issues.push(why(
                "ownership",
                "reserved independently aligned numeric value",
                rect,
            ));
        }
        let kind = if control {
            FieldKind::Input
        } else if reserve {
            FieldKind::Price
        } else if members.len() > 1 || !missing.is_empty() {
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
            grid: None,
        }
    }
    #[test]
    fn one_glyph_labels_need_a_real_boundary_or_an_accounted_companion() {
        let mut im = image(90, 38);
        let a = add(&mut im, 7, 5, "木");
        let b = add(&mut im, 7, 17, "広場");
        let rows = [a, b];
        assert!(legitimate_short(
            &im,
            &rows,
            0,
            &[],
            &vec![true; rows.len()],
            &mut vec![None; rows.len()]
        ));
        im.rgba[2] = PEN;
        assert!(!legitimate_short(
            &im,
            &rows,
            0,
            &[],
            &vec![true; rows.len()],
            &mut vec![None; rows.len()]
        ));
        assert!(meaningful_single_context(&['【', '木', '】']));
        assert!(!meaningful_single_context(&['━', '木', '】']));
        assert!(meaningful_single_context(&['ア', 'ー']));
        assert!(!meaningful_single_context(&['━', '一']));
    }
    #[test]
    fn a_weak_diagonal_connected_beyond_the_cell_stays_a_drawing() {
        let mut im = image(40, 30);
        let mut p = add(&mut im, 8, 5, "木");
        let g = &mut p.line.letters[0].hit;
        let sh = Arc::make_mut(&mut g.shape);
        sh.anchor = false;
        sh.area = 8;
        sh.columns = (0..8).map(|v| 1u16 << v).collect();
        g.right = g.left + 8;
        for dy in 0..8 {
            im.rgba[(5 + dy) * 40 + 8 + dy] = PEN;
        }
        assert!(!crosses_baseline(&im, &p));
        im.rgba[13 * 40 + 16] = PEN;
        assert!(crosses_baseline(&im, &p));
        Arc::make_mut(&mut p.line.letters[0].hit.shape).anchor = true;
        assert!(!crosses_baseline(&im, &p));
    }
    #[test]
    fn shared_paper_side_requires_two_distinct_matching_visible_originals_at_that_pixel() {
        let mut im = image(36, 18);
        let mut p = add(&mut im, 12, 4, "原文");
        let r = p.rect;
        let b = Rect::new(0, r.top, im.width, r.bottom);
        let mk = |id: &str| PeerWitness {
            source: SourceIdentity {
                relative_path: format!("{id}.png"),
                fingerprint: id.to_owned(),
                format: SourceFormat::Png {
                    color_type: 3,
                    depth: 8,
                },
                width: im.width,
                height: im.height,
            },
            frame: FrameSpec {
                rect: im.bounds(),
                grid: None,
                number: None,
            },
            transform: im.transform,
            band: b,
            visible: PixelMask::new(b, vec![1; b.area().unwrap()]).unwrap(),
        };
        p.paper.as_mut().unwrap().kind = PaperKind::SharedWitness;
        p.paper.as_mut().unwrap().shared = vec![mk("a"), mk("b")];
        let (x, y) = (r.left - 1, r.top + 2);
        assert_eq!(projected(&im, &p, x, y), im.pixel(x, y));
        assert!(complete_side(&im, &p, &[], true));
        p.paper.as_mut().unwrap().shared[1].source.fingerprint = "a".into();
        assert_eq!(projected(&im, &p, x, y), None);
        assert!(!complete_side(&im, &p, &[], true));
        p.paper.as_mut().unwrap().shared[1] = mk("b");
        p.paper.as_mut().unwrap().shared[1].visible.bits[(y - b.top) * b.width() + x] = 0;
        assert_eq!(projected(&im, &p, x, y), None);
        let peer = &mut p.paper.as_mut().unwrap().shared[1];
        peer.visible.bits.fill(1);
        peer.band.top += 1;
        assert_eq!(projected(&im, &p, x, y), None);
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
    use super::INLINE;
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
    // Real licensed 8px cells; the source has an independently observed +1
    // cast. No game text or prepared glyph hits enters the detector.
    fn column_source(mode: &str) -> (ScanImage, GlyphCatalog, Vec<(usize, usize, &'static str)>) {
        let (x, start, pitch) = (14, 5, 12);
        let labels = [
            "森", "海", "鳥", "雲", "雪", "確認", "風", "花", "道", "星", "月",
        ];
        let mut items: Vec<_> = labels
            .iter()
            .enumerate()
            .map(|(i, &word)| {
                (
                    x,
                    start + pitch * i,
                    match (mode, i) {
                        ("all-short", 5) => "城",
                        ("paragraph-seed", 5) => "森（海",
                        ("paragraph-seed", 6) => "雪）",
                        ("unclosed-seed", 5) => "確認）",
                        _ => word,
                    },
                )
            })
            .collect();
        if mode == "missing" {
            items.remove(3);
        }
        let cat = inventory("森海鳥雲雪確認風花道星月城（）");
        let base = photo(&cat, &items, 89, 145);
        let (w, h) = (base.width, base.height);
        let mut palette = base.palette.clone();
        palette.extend([[44, 71, 60, 255], [52, 82, 92, 255], [206, 129, 45, 255]]);
        let ink = base.indices.as_ref().unwrap();
        let mut pixels = ink.clone();
        for y in 1..h {
            for x in 1..w {
                let i = y * w + x;
                if ink[i] == 0 && ink[i - w - 1] == 1 {
                    pixels[i] =
                        if mode == "cast" && (start + 3 * pitch..start + 4 * pitch).contains(&y) {
                            4
                        } else {
                            3
                        };
                }
            }
        }
        if mode == "damaged" {
            // Damage one real cell but leave the neighbouring original
            // labels and even its external cast untouched.
            for yy in start + 3 * pitch + 2..start + 3 * pitch + 6 {
                for xx in x + 1..x + 7 {
                    pixels[yy * w + xx] = 0;
                }
            }
        }
        if mode == "wall" {
            for x in 0..w {
                pixels[(start + 2 * pitch + 9) * w + x] = 5;
            }
        }
        let im = ScanImage::new(
            w,
            h,
            pixels.iter().map(|&i| palette[i as usize]).collect(),
            Some(pixels),
            palette,
            true,
            base.transform,
        )
        .unwrap();
        (im, cat, items)
    }
    #[test]
    fn distant_exact_cells_require_one_independently_proved_continuous_label_column() {
        for mode in [
            "intact",
            "missing",
            "damaged",
            "cast",
            "wall",
            "all-short",
            "protected",
            "uncertain-role",
            "protected-gap",
        ] {
            let (im, cat, items) = column_source(mode);
            let hits = locator::locate(&im, &cat).unwrap();
            let lines = joining::join(&im, &hits, &cat).unwrap();
            let rows: Vec<_> = lines
                .iter()
                .map(|l| paper::prove_line(&im, l, &SystemTables::default(), "synthetic-column"))
                .collect();
            let roles = match mode {
                "protected" | "uncertain-role" | "protected-gap" => vec![RoleEvidence {
                    kind: if mode == "uncertain-role" {
                        RoleKind::Unknown
                    } else {
                        RoleKind::ProgramCell
                    },
                    rect: Some(if mode == "protected-gap" {
                        Rect::new(14, 38, 22, 40)
                    } else {
                        Rect::new(14, 65, 31, 74)
                    }),
                    mask: None,
                    detail: "independent source control".into(),
                }],
                _ => vec![],
            };
            let fields = super::fields(&im, rows, &roles).unwrap();
            let first_y = match mode {
                "missing" | "damaged" | "cast" => 53,
                "wall" | "protected-gap" => 41,
                "intact" => 5,
                _ => usize::MAX,
            };
            let expected = items
                .iter()
                .filter(|r| r.1 >= first_y)
                .map(|&(x, y, word)| (x, y, word))
                .collect::<Vec<_>>();
            // Each exact slot is an independent fixed field, never a
            // paragraph or a speculative merged set of visible characters.
            let confirmed = fields
                .iter()
                .filter(|f| f.status == FieldStatus::Confirmed)
                .collect::<Vec<_>>();
            assert_eq!(
                confirmed
                    .iter()
                    .map(|f| (f.rect.left, f.rect.top, f.text.as_str()))
                    .collect::<Vec<_>>(),
                expected,
                "{mode}: {:?}",
                fields
                    .iter()
                    .map(|f| (&f.text, f.rect, f.status, &f.issues))
                    .collect::<Vec<_>>()
            );
            for f in confirmed {
                assert_eq!(f.lines.len(), 1, "{mode}");
                assert!(f.issues.is_empty(), "{mode}");
                let row = &f.lines[0];
                assert!(super::proof_ok(&im, row));
                let x0 = f.rect.left;
                let y0 = f.rect.top;
                let x1 = x0 + 8 * f.text.chars().count();
                let y1 = y0 + 8;
                let shadow = row
                    .layers
                    .iter()
                    .find(|v| v.kind == LayerKind::Shadow)
                    .unwrap();
                // The complete visible original source primary (& cast)
                // must be exactly the native raster in this real slot.
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let ix = im.pixel(x, y).unwrap().index.unwrap();
                        assert_eq!(row.ink.get(x, y), ix == 1, "primary {mode} ({x},{y})");
                        assert_eq!(
                            shadow.mask.get(x, y),
                            matches!(ix, 3 | 4),
                            "cast {mode} ({x},{y})"
                        );
                    }
                }
            }
            if mode == "protected" {
                assert!(fields
                    .iter()
                    .any(|f| f.text == "確認" && f.status == FieldStatus::Protected));
            }
        }
    }
    #[test]
    fn only_independent_closed_fixed_rows_can_witness_another_single_cell_owner() {
        for mode in ["paragraph-seed", "unclosed-seed"] {
            let (im, cat, _) = column_source(mode);
            let fields = scan(&im, &cat);
            let confirmed = fields
                .iter()
                .filter(|f| f.status == FieldStatus::Confirmed)
                .map(|f| (f.text.as_str(), f.kind))
                .collect::<Vec<_>>();
            if mode == "paragraph-seed" {
                // Both readable members belong to the existing, separately
                // complete original paragraph; no distant short label can
                // borrow either as an independent fixed seed.
                assert_eq!(confirmed, vec![("森（海\n雪）", FieldKind::Paragraph)]);
            } else {
                assert!(confirmed.is_empty());
                assert!(fields.iter().any(|f| f.text == "確認）"
                    && f.status == FieldStatus::Pending
                    && f.issues
                        .iter()
                        .any(|v| v.reason == "unclosed measured field")));
            }
            assert!(fields
                .iter()
                .filter(|f| f.text.chars().count() == 1)
                .all(|f| f.kind == FieldKind::Fixed
                    && f.status == FieldStatus::Pending
                    && f.issues.iter().any(|i| i.stage == "ownership")));
        }
    }
    #[test]
    fn duplicate_physical_baselines_cannot_carry_column_ownership() {
        let (im, cat, _) = column_source("intact");
        let hits = locator::locate(&im, &cat).unwrap();
        let mut rows: Vec<_> = joining::join(&im, &hits, &cat)
            .unwrap()
            .iter()
            .map(|l| paper::prove_line(&im, l, &SystemTables::default(), "synthetic-column"))
            .collect();
        rows.sort_by_key(|p| (p.rect.top, p.rect.left));
        rows.insert(3, rows[3].clone());
        let mut cache = vec![None; rows.len()];
        let independent = vec![true; rows.len()];
        assert!(!super::continuous_column(
            &im,
            &rows,
            0,
            &[],
            &independent,
            &mut cache
        ));
        assert!(!super::continuous_column(
            &im,
            &rows,
            3,
            &[],
            &independent,
            &mut cache
        ));
        assert!(!super::continuous_column(
            &im,
            &rows,
            4,
            &[],
            &independent,
            &mut cache
        ));
        assert!(super::continuous_column(
            &im,
            &rows,
            rows.len() - 1,
            &[],
            &independent,
            &mut cache
        ));
    }
    fn twelve_source(
        rows: &[(usize, usize, &str)],
        w: usize,
        h: usize,
        edges: bool,
        wall: Option<usize>,
        damaged: Option<(usize, usize)>,
    ) -> (ScanImage, GlyphCatalog) {
        let chars = rows
            .iter()
            .flat_map(|r| r.2.chars())
            .collect::<BTreeSet<_>>();
        let cells = chars
            .into_iter()
            .enumerate()
            .map(|(i, ch)| {
                let mut c = vec![0u16; 12];
                let mut state = (i as u32 + 1).wrapping_mul(0x9e3779b9);
                for x in 1..11 {
                    for y in 1..10 {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        if state % 5 < 2 {
                            c[x] |= 1 << y
                        }
                    }
                }
                c[1] |= 1 << 1;
                c[10] |= 1 << 9;
                GlyphCell {
                    face: 2,
                    ch,
                    height: 12,
                    columns: c,
                }
            })
            .collect::<Vec<_>>();
        let cat = GlyphCatalog::from_cells(cells.clone(), vec![]);
        let mut pen = vec![false; w * h];
        for &(x, y, text) in rows {
            for (i, ch) in text.chars().enumerate() {
                let g = cells.iter().find(|c| c.ch == ch).unwrap();
                for (dx, &bits) in g.columns.iter().enumerate() {
                    for dy in 0..12 {
                        if bits & (1 << dy) != 0 {
                            pen[(y + dy) * w + x + 12 * i + dx] = true
                        }
                    }
                }
            }
        }
        if let Some((x, y)) = damaged {
            for dy in 0..12 {
                for dx in 0..12 {
                    pen[(y + dy) * w + x + dx] = dx < 4 && dy > 2 && dy < 8 && ((dx + dy) % 3 != 0)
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
        if edges {
            for y in 0..h {
                ix[y * w] = 3;
                ix[y * w + w - 1] = 3
            }
        }
        if let Some(y) = wall {
            for x in 0..w {
                ix[y * w + x] = 3
            }
        }
        let pal = vec![
            [32, 112, 40, 255],
            [240, 216, 184, 255],
            [34, 44, 35, 255],
            [244, 249, 247, 255],
        ];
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
        (im, cat)
    }
    #[test]
    fn genuine_exterior_panel_edges_and_wrapped_width_own_one_unpunctuated_description() {
        let a = "長い旅を終えたはずだったのだが";
        let b = "かすかな音を頼りに洞窟を奥へ進む";
        for (edges, wall, expected) in [
            (true, None, true),
            (false, None, false),
            (true, Some(49), false),
        ] {
            let (im, cat) = twelve_source(
                &[(5, 3, "見出し"), (5, 19, "道標"), (8, 35, a), (8, 51, b)],
                208,
                92,
                edges,
                wall,
                None,
            );
            let fields = scan(&im, &cat);
            let grouped = fields.iter().any(|f| {
                f.status == FieldStatus::Confirmed
                    && f.kind == FieldKind::Paragraph
                    && f.text == format!("{a}\n{b}")
            });
            assert_eq!(
                grouped,
                expected,
                "{edges} {wall:?}: {:?}",
                fields
                    .iter()
                    .map(|f| (&f.text, f.status, &f.issues))
                    .collect::<Vec<_>>()
            );
        }
        let (im, cat) = twelve_source(
            &[(8, 35, "静かな森"), (8, 51, "小さな駅")],
            208,
            92,
            true,
            None,
            None,
        );
        let f = scan(&im, &cat);
        assert!(f.iter().all(|x| x.kind != FieldKind::Paragraph));
    }
    #[test]
    fn observed_period_class_preserves_two_multirow_owners_without_rewriting_codepoints() {
        let a = "遠い森から歩いてきた旅人";
        let b = "静かな月の光が山に落ちる｡";
        let c = "風にゆれる花の色が";
        let d = "遠い町まで続いているのは";
        let e = "昔の誰かが植えたためだ｡";
        let rows = [(8, 1, a), (8, 17, b), (8, 33, c), (8, 49, d), (8, 65, e)];
        let (im, cat) = twelve_source(&rows, 208, 128, false, None, Some((8 + 4 * 12, 49)));
        let fs = scan(&im, &cat);
        assert!(
            fs.iter().any(|f| f.kind == FieldKind::Paragraph
                && f.text == format!("{a}\n{b}")
                && f.status == FieldStatus::Confirmed),
            "{:?}",
            fs.iter()
                .map(|f| (&f.text, f.status, &f.issues))
                .collect::<Vec<_>>()
        );
        assert!(
            fs.iter().any(|f| f.kind == FieldKind::Paragraph
                && f.status == FieldStatus::Pending
                && f.text.starts_with(c)
                && f.text.ends_with(e)),
            "{:?}",
            fs.iter()
                .map(|f| (&f.text, f.status, &f.issues))
                .collect::<Vec<_>>()
        );
        let mut cells = cat.cells.clone();
        let original = cells.iter().find(|g| g.ch == '｡').unwrap().clone();
        cells.push(GlyphCell {
            ch: '丸',
            ..original
        });
        let ambiguous = GlyphCatalog::from_cells(cells, vec![]);
        let fs = scan(&im, &ambiguous);
        assert!(
            !fs.iter().any(|f| f.status == FieldStatus::Confirmed
                && (f.text.starts_with(a) || f.text.starts_with(c))),
            "an actual non-terminal competing codepoint cannot authorize the cut: {:?}",
            fs.iter()
                .map(|f| (&f.text, f.status, &f.issues))
                .collect::<Vec<_>>()
        );
        // The very same terminator may still have unaccounted original
        // ink beside it. Neither its chosen reading nor the intact later
        // rows can supply the missing ownership proof.
        let hit = locator::locate(&im, &cat).unwrap();
        let lines = joining::join(&im, &hit, &cat).unwrap();
        let terminal = lines.iter().find(|l| l.top == 17 && l.text() == b).unwrap();
        let proved = paper::prove_line(
            &im,
            terminal,
            &SystemTables::default(),
            "terminal source tail fixture",
        );
        assert!(super::terminal_cut(&im, &proved, b));
        let mut unread = proved.clone();
        let x = unread.line.letters.last().unwrap().hit.right;
        unread
            .line
            .unread
            .push(Rect::new(x, 18, (x + 3).min(im.width), 22));
        assert!(!super::terminal_cut(&im, &unread, b));
        let b2 = "静かな月の光が山に落ちる";
        let (im, cat) = twelve_source(
            &[(8, 1, a), (8, 17, b2), (8, 33, c), (8, 49, d), (8, 65, e)],
            208,
            128,
            false,
            None,
            Some((8 + 4 * 12, 49)),
        );
        let fs = scan(&im, &cat);
        assert!(
            !fs.iter()
                .any(|f| f.status == FieldStatus::Confirmed && f.text.starts_with(a)),
            "no observed sentence cut may release intact prefix: {:?}",
            fs.iter()
                .map(|f| (&f.text, f.status, &f.issues))
                .collect::<Vec<_>>()
        );
    }
    #[test]
    fn a_whole_unlocated_bitmap_row_belongs_to_its_original_caption_not_the_two_survivors() {
        let a = "遠い町が見えた。";
        let b = "冬の雲が流れる。";
        let cat = inventory(&(a.to_owned() + b));
        let (w, h) = (104, 42);
        let mut im = photo(&cat, &[(20, 3, a), (20, 31, b)], w, h);
        let paint = |im: &mut ScanImage, x, y: usize, k: usize| {
            im.rgba[y * w + x] = im.palette[k];
            im.indices.as_mut().unwrap()[y * w + x] = k as u8;
        };
        let mut split = im.clone();
        // A fully unknown custom face supplies original raster bands but
        // none of the inventory's letters; no synthetic Line is fed in.
        for c in 0..7 {
            for dy in 0..7 {
                for dx in 0..6 {
                    if (dx + 2 * dy + c) % 4 < 2 {
                        paint(&mut im, 24 + c * 8 + dx, 17 + dy, 1);
                    }
                }
            }
        }
        let hits = locator::locate(&im, &cat).unwrap();
        let joined = joining::join(&im, &hits, &cat).unwrap();
        assert!(!joined.iter().any(|l| (15..26).contains(&l.top)));
        let f = scan(&im, &cat);
        assert_eq!(
            f.len(),
            1,
            "{:?}",
            f.iter().map(|p| (&p.status, &p.text)).collect::<Vec<_>>()
        );
        assert_eq!(
            (f[0].status, f[0].kind),
            (FieldStatus::Pending, FieldKind::Paragraph)
        );
        assert_eq!(f[0].text, format!("{a}\n�\n{b}"));
        assert!(f[0]
            .issues
            .iter()
            .any(|i| i.reason.contains("entire observed")
                && i.rect.is_some_and(|r| r.top == 17 && r.left == 24)));
        // An actual continuous wall at the same y leaves the two rows
        // independent instead of silently turning that wall into a text row.
        for x in 0..w {
            for y in 18..20 {
                paint(&mut split, x, y, 2);
            }
        }
        let f = scan(&split, &cat);
        assert_eq!(
            f.iter()
                .filter(|r| r.status == FieldStatus::Confirmed)
                .count(),
            2
        );
        assert!(!f.iter().any(|r| r.text.contains('�')));
    }
    #[test]
    fn a_contained_independently_coloured_graphic_is_a_whole_source_cell_never_a_guessed_letter() {
        let c = inventory("森（　）と川辺木");
        let mut im = photo(&c, &[(12, 4, "森（　）と川辺")], 104, 24);
        im.palette
            .extend([[54, 161, 197, 255], [180, 77, 190, 255]]);
        let original = im.clone();
        let paint = |im: &mut ScanImage, x: usize, y: usize, k: usize| {
            let p = y * im.width + x;
            im.rgba[p] = im.palette[k];
            im.indices.as_mut().unwrap()[p] = k as u8;
        };
        let l = 28;
        let top = 4;
        // An asymmetric colourful six-row original icon.
        let shape = [0b001010u8, 0b011111, 0b110111, 0b111101, 0b011110, 0b001010];
        for (dy, row) in shape.into_iter().enumerate() {
            for dx in 0..6 {
                if row & (1 << dx) != 0 {
                    paint(&mut im, l + 1 + dx, top + 1 + dy, 2 + (dx + dy) % 3);
                }
            }
        }
        let f = scan(&im, &c);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].text, "森（￼）と川辺");
        assert_eq!(f[0].status, FieldStatus::Confirmed);
        let art = f[0].lines[0]
            .line
            .letters
            .iter()
            .find(|l| l.ch() == Some(INLINE))
            .unwrap();
        assert_eq!(
            (art.hit.left, art.hit.right, art.end()),
            (l, l + 8, (l + 8) as i32)
        );
        assert_eq!(
            art.hit.shape.area,
            shape.iter().map(|v| v.count_ones() as usize).sum::<usize>()
        );
        // Outside pixels belong to the original artwork, not the movable slot.
        paint(&mut im, l + 3, top + 8, 3);
        assert!(!scan(&im, &c)
            .iter()
            .any(|f| f.status == FieldStatus::Confirmed && f.text.contains(INLINE)));
        let mut glyph = original;
        let letter = c.cells.iter().find(|v| v.ch == '木').unwrap();
        for (dx, &column) in letter.columns.iter().enumerate() {
            for dy in 0..8 {
                if column & (1 << dy) != 0 {
                    paint(&mut glyph, l + dx, top + dy, 2 + (dx + dy) % 3);
                }
            }
        }
        assert!(!scan(&glyph, &c).iter().any(|f| f.text.contains(INLINE)));
    }
    #[test]
    fn two_original_mono_sprites_need_independent_real_slots_and_all_their_ink_and_cast() {
        let cat = inventory("海（　）出発木冒険開始");
        let symbolic = [
            0b0011100u8,
            0b0101010,
            0b1110111,
            0b1011101,
            0b1110111,
            0b0101010,
            0b0011100,
        ];
        fn rasterize(im: &mut ScanImage, ys: usize, xs: &[usize], pattern: &[u8]) {
            let w = im.width;
            let h = im.height;
            let ix = im.indices.as_mut().unwrap();
            for &x in xs {
                for (dy, &row) in pattern.iter().enumerate() {
                    for dx in 0..7 {
                        if row & (1 << dx) != 0 {
                            ix[(ys + dy) * w + x + dx] = 1;
                        }
                    }
                }
            }
            for y in 1..h {
                for x in 1..w {
                    let i = y * w + x;
                    if ix[i] == 0 && ix[i - w - 1] == 1 {
                        ix[i] = 2;
                    }
                }
            }
            for (rgba, &idx) in im.rgba.iter_mut().zip(ix.iter()) {
                *rgba = im.palette[usize::from(idx)];
            }
        }
        let y = 7;
        for (t, xs, positive) in [
            ("海（　）海（　）出発", vec![24, 56], true),
            ("海（　）海（　）出発", vec![24], false),
            ("海（　）海（木）出発", vec![24], false),
        ] {
            let mut im = photo(&cat, &[(8, y, t)], 104, 24);
            rasterize(&mut im, y, &xs, &symbolic);
            let rows = scan(&im, &cat);
            assert_eq!(rows.len(), 1, "{t}");
            assert_eq!(
                rows[0].status == FieldStatus::Confirmed,
                positive,
                "{t}: {:?}",
                rows[0].issues
            );
            if !positive {
                assert!(!rows[0].text.contains(INLINE));
                continue;
            }
            assert_eq!(rows[0].text, "海（￼）海（￼）出発");
            let p = &rows[0].lines[0];
            let art = p
                .layers
                .iter()
                .find(|l| l.kind == LayerKind::InlineArt)
                .unwrap();
            let ix = im.indices.as_ref().unwrap();
            for yy in p.rect.top..p.rect.bottom {
                for xx in p.rect.left..p.rect.right {
                    let in_slot = xs.iter().any(|&x| x <= xx && xx < x + 8);
                    assert_eq!(art.mask.get(xx, yy), in_slot && ix[yy * im.width + xx] != 0);
                }
            }
        }
        // In this arrangement the consecutive slot origins differ from the
        // preceding ordinary glyph's nominal advance by one original pixel.
        let mut im = photo(&cat, &[(22, y, "冒険開始"), (65, y, "冒険開始")], 116, 24);
        rasterize(&mut im, y, &[12, 55], &symbolic);
        let rs = scan(&im, &cat);
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].status, FieldStatus::Confirmed, "{:?}", rs[0].issues);
        assert_eq!(rs[0].text, "￼冒険開始￼冒険開始");
        let xs = rs[0].lines[0]
            .line
            .letters
            .iter()
            .filter(|g| g.ch() == Some(INLINE))
            .map(|g| (g.origin(), g.end()))
            .collect::<Vec<_>>();
        assert_eq!(xs, vec![(12, 22), (55, 65)]);
    }
    #[test]
    fn close_cursors_need_their_whole_physical_silhouette_not_just_a_gutter() {
        let cat = inventory("森の街木");
        let y = 6;
        let paint = |im: &mut ScanImage, x: usize, yy: usize, k: u8| {
            let i = yy * im.width + x;
            im.indices.as_mut().unwrap()[i] = k;
            im.rgba[i] = im.palette[usize::from(k)];
        };
        let mut good = photo(&cat, &[(26, y, "森の街")], 76, 22);
        // A solid same-ink menu arrow: the body of the shaft is narrower
        // than its distinct head, with two true blank columns before the word.
        for dy in 0usize..7 {
            for dx in 0usize..7 {
                let d = dy.abs_diff(3);
                if (dx < 3 && d <= 1) || (dx >= 3 && d + dx - 3 < 4) {
                    paint(&mut good, 17 + dx, y + dy, 1);
                }
            }
        }
        let mut damaged = good.clone();
        paint(&mut damaged, 17 + 5, y + 3, 0);
        let mut foreign = photo(&cat, &[(26, y, "森の街")], 76, 22);
        // Not a backdrop prefix: a damaged genuine font cell at the same slot.
        let prior = cat.cells.iter().find(|g| g.ch == '木').unwrap();
        for (dx, &col) in prior.columns.iter().enumerate() {
            for dy in 0..8 {
                if col & (1 << dy) != 0 && (dx, dy) != (3, 3) {
                    paint(&mut foreign, 17 + dx, y + dy, 1);
                }
            }
        }
        for (im, clean) in [(good, true), (damaged, false), (foreign, false)] {
            let hits = locator::locate(&im, &cat).unwrap();
            let lines = joining::join(&im, &hits, &cat).unwrap();
            let candidate = lines.iter().find(|l| l.text() == "森の街").unwrap();
            let mut proof = paper::prove_line(&im, candidate, &SystemTables::default(), "synth");
            assert!(proof.issue.is_none(), "{:?}", proof.issue);
            assert!(!super::complete_side(&im, &proof, &[], true));
            let guards = joining::edge_guards(&im, &proof, &cat);
            assert_eq!(guards.len(), usize::from(clean));
            if !clean {
                continue;
            }
            let role = guards.first().unwrap();
            assert_eq!(role.kind, RoleKind::Decoration);
            let mask = role.mask.as_ref().unwrap();
            for yy in 0..im.height {
                for xx in 0..26 {
                    assert_eq!(
                        mask.get(xx, yy),
                        im.indices.as_ref().unwrap()[im.width * yy + xx] != 0
                    );
                }
            }
            proof.protected.extend(guards.clone());
            let fields = super::fields(&im, vec![proof], &[]).unwrap();
            assert_eq!(
                fields[0].status,
                FieldStatus::Confirmed,
                "{:?}",
                fields[0].issues
            );
            assert_eq!(fields[0].text, "森の街");
            assert!(fields[0].protected.contains(role));
        }
    }
    #[test]
    fn separate_control_slots_preserve_rating_values_framed_names_and_literal_prose() {
        let cat = inventory("天候：★★★速度重量157MPH■山川森田確認種類合図");
        let labels = photo(&cat, &[(8, 4, "天候：★★★"), (8, 20, "速度：★★")], 98, 36);
        let fields = scan(&labels, &cat);
        let pairs = fields
            .iter()
            .map(|p| (p.text.as_str(), p.status))
            .collect::<Vec<_>>();
        for text in ["天候：", "速度："] {
            assert!(pairs.contains(&(text, FieldStatus::Confirmed)), "{pairs:?}");
        }
        for text in ["★★★", "★★"] {
            assert!(pairs.contains(&(text, FieldStatus::Protected)), "{pairs:?}");
        }
        // Identical source ink without a style or a second control row does
        // not prove that literal stars at the end of prose are a rating.
        let literal = scan(&photo(&cat, &[(8, 4, "天候：★★★")], 98, 20), &cat);
        assert!(!literal
            .iter()
            .any(|q| q.text == "天候：" || q.status == FieldStatus::Protected));
        let mut separated = labels.clone();
        for x in 0..separated.width {
            let i = 15 * separated.width + x;
            separated.rgba[i] = separated.palette[2];
            separated.indices.as_mut().unwrap()[i] = 2;
        }
        let guarded = scan(&separated, &cat);
        assert!(
            !guarded
                .iter()
                .any(|q| q.text == "天候：" || q.status == FieldStatus::Protected),
            "{:?}",
            guarded.iter().map(|q| &q.text).collect::<Vec<_>>()
        );
        let far = scan(
            &photo(&cat, &[(8, 4, "天候：★★★"), (8, 46, "速度：★★")], 98, 62),
            &cat,
        );
        assert!(!far
            .iter()
            .any(|q| q.text == "天候：" || q.status == FieldStatus::Protected));
        let mut accented = photo(&cat, &[(8, 4, "天候：★★★")], 98, 20);
        for y in 4..12 {
            for x in 32..56 {
                let i = y * accented.width + x;
                if accented.indices.as_ref().unwrap()[i] == 1 {
                    accented.indices.as_mut().unwrap()[i] = 2;
                    accented.rgba[i] = accented.palette[2];
                }
            }
        }
        let single = scan(&accented, &cat);
        assert!(!single
            .iter()
            .any(|q| q.text == "天候：" || q.status == FieldStatus::Protected));
        let units = scan(
            &photo(&cat, &[(8, 4, "重：15MP"), (8, 20, "量：57HP")], 100, 38),
            &cat,
        );
        let p = units
            .iter()
            .map(|p| (p.text.as_str(), p.status))
            .collect::<Vec<_>>();
        for s in ["重：", "量："] {
            assert!(p.contains(&(s, FieldStatus::Confirmed)), "{p:?}");
        }
        for s in ["15MP", "57HP"] {
            assert!(p.contains(&(s, FieldStatus::Protected)), "{p:?}");
        }
        let flags = scan(
            &photo(
                &cat,
                &[(8, 4, "■山川■確認"), (8, 20, "■森田■種類")],
                100,
                36,
            ),
            &cat,
        );
        let ps = flags
            .iter()
            .map(|p| (p.text.as_str(), p.status))
            .collect::<Vec<_>>();
        for s in ["山川", "確認", "森田", "種類"] {
            assert!(ps.contains(&(s, FieldStatus::Confirmed)), "{ps:?}");
        }
        assert_eq!(
            ps.iter()
                .filter(|&&(t, s)| t == "■" && s == FieldStatus::Protected)
                .count(),
            4
        );
    }
    #[test]
    fn paired_source_selectors_leave_both_arrows_outside_three_independent_ready_labels() {
        let cat = inventory("<先へ[確認]戻る>次合図進む");
        let im = photo(
            &cat,
            &[(8, 4, "<先へ[確認]戻る>"), (8, 20, "<次へ[合図]進む>")],
            120,
            40,
        );
        let f = scan(&im, &cat);
        let p = f
            .iter()
            .map(|p| (p.text.as_str(), p.status))
            .collect::<Vec<_>>();
        for s in ["先へ", "[確認]", "戻る", "次へ", "[合図]", "進む"] {
            assert!(p.contains(&(s, FieldStatus::Confirmed)), "{p:?}");
        }
        for s in ["<", ">"] {
            assert_eq!(
                p.iter()
                    .filter(|&&(q, v)| q == s && v == FieldStatus::Protected)
                    .count(),
                2,
                "{p:?}"
            );
        }
        let literal = scan(&photo(&cat, &[(8, 4, "<先へ[確認]戻る>")], 120, 22), &cat);
        assert!(!literal
            .iter()
            .any(|p| p.text == "先へ" || p.status == FieldStatus::Protected));
    }
    #[test]
    fn simultaneous_vertical_columns_use_each_physical_pitch_and_only_their_own_clear_paper() {
        let cat = inventory("森あ道雨ゆ庭");
        let scan_scene = |pitch: usize, wall: bool| {
            let delta = usize::from(pitch == 16);
            let mut im = photo(
                &cat,
                &[
                    (10, 4, "森"),
                    (48, 4, "雨"),
                    (10 + delta, 4 + pitch, "あ"),
                    (48 + delta, 4 + pitch, "ゆ"),
                    (10, 4 + 2 * pitch, "道"),
                    (48, 4 + 2 * pitch, "庭"),
                ],
                75,
                54,
            );
            im.palette.push([117, 83, 110, 255]);
            let w = im.width;
            let ix = im.indices.as_mut().unwrap();
            for y in 1..im.height {
                for x in 1..w {
                    let i = y * w + x;
                    if ix[i] == 0 && ix[i - w - 1] == 1 {
                        ix[i] = 2;
                    }
                }
            }
            if wall {
                for x in 4..25 {
                    ix[17 * w + x] = 3;
                }
            }
            for (c, &i) in im.rgba.iter_mut().zip(ix.iter()) {
                *c = im.palette[usize::from(i)];
            }
            scan(&im, &cat)
                .into_iter()
                .filter(|p| p.kind == FieldKind::Vertical && p.status == FieldStatus::Confirmed)
                .map(|p| {
                    (
                        p.text,
                        p.lines
                            .iter()
                            .map(|q| q.line.letters[0].origin())
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for pitch in [8, 16] {
            let d = i32::from(pitch == 16);
            assert_eq!(
                scan_scene(pitch, false),
                vec![
                    ("森\nあ\n道".into(), vec![10, 10 + d, 10]),
                    ("雨\nゆ\n庭".into(), vec![48, 48 + d, 48])
                ]
            );
        }
        assert_eq!(
            scan_scene(16, true),
            vec![("雨\nゆ\n庭".into(), vec![48, 49, 48])]
        );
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
