//! Direct transcription of f788 core/engines/picture/joining.py.
//! These functions propose the original reading; they do not decide whether
//! a native source can safely be overwritten.
use super::types::{Hit, Letter, Line, Matrix, Rows, Shape, Variant};
use indexmap::IndexMap;
use regex::Regex;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use unicode_general_category::{get_general_category, GeneralCategory};
use unicode_normalization::UnicodeNormalization;

pub(crate) const UNKNOWN: char = '\u{fffd}';
static BUTTON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\[［][^\[\]［］]+[\]］]").unwrap());
static ENUMERATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-ZＡ-Ｚ0-9０-９][.．、)）]").unwrap());

// Only record actual discarded cells from the original accepted column
// selection. No new candidate, marker classification, or score is added.
// The opt-in collector is scoped to the outer natural recognition call;
// later inner grid ROIs have their own coordinate systems and never enter.
#[derive(Default)]
struct OriginalExclusions {
    active: bool,
    scale: i32,
    boxes: Vec<super::types::Bounds>,
}
thread_local! {
    static SOURCE_EXCLUSIONS:std::cell::RefCell<Option<OriginalExclusions>>=const{std::cell::RefCell::new(None)};
}
pub(crate) fn capture_original_exclusions<T>(
    f: impl FnOnce() -> T,
) -> (T, Vec<super::types::Bounds>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SOURCE_EXCLUSIONS.with(|s| {
                s.borrow_mut().take();
            });
        }
    }
    SOURCE_EXCLUSIONS.with(|s| {
        assert!(s.borrow().is_none());
        *s.borrow_mut() = Some(OriginalExclusions::default());
    });
    let _reset = Reset;
    let result = f();
    let boxes = SOURCE_EXCLUSIONS.with(|s| s.borrow_mut().take().unwrap().boxes);
    (result, boxes)
}
fn observing_source_exclusions() -> bool {
    SOURCE_EXCLUSIONS.with(|s| s.borrow().as_ref().is_some_and(|v| v.active))
}
fn observe_removed_cell(l: &Line, letter: &Letter, pixels: &Matrix<u8>) {
    SOURCE_EXCLUSIONS.with(|s| {
        let mut s = s.borrow_mut();
        let Some(v) = s.as_mut().filter(|x| x.active) else {
            return;
        };
        let left = letter.origin().min(letter.hit.left).max(0);
        let right = letter.end().max(letter.hit.right).min(pixels.width as i32);
        let top = l.top.min(l.top + letter.dy).max(0);
        let bottom = (l.top + l.size as i32)
            .max(l.top + letter.dy + letter.hit.shape.height as i32)
            .min(pixels.height as i32);
        if letter.hit.shape.area > 0 && left < right && top < bottom {
            v.boxes
                .push([left, top, right, bottom].map(|x| x * v.scale));
        }
    });
}
pub(crate) fn natural_candidates(
    rows: &Rows,
    pixels: &Matrix<u8>,
    index: &super::font::LegacyFontIndex,
    scale: u8,
) -> Vec<Line> {
    SOURCE_EXCLUSIONS.with(|s| {
        if let Some(v) = s.borrow_mut().as_mut() {
            v.active = true;
            v.scale = i32::from(scale);
        }
    });
    let result = candidates(rows, pixels, index);
    SOURCE_EXCLUSIONS.with(|s| {
        if let Some(v) = s.borrow_mut().as_mut() {
            v.active = false;
        }
    });
    result
}

type Marks = IndexMap<(usize, bool), Vec<(i32, i32)>>;
type Values = IndexMap<(usize, i32, Vec<u8>), Vec<(i32, i32)>>;

fn decimal(c: char) -> bool {
    get_general_category(c) == GeneralCategory::DecimalNumber
}
fn alpha(c: char) -> bool {
    matches!(
        get_general_category(c),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
    )
}
fn alnum(c: char) -> bool {
    alpha(c) || c.is_numeric()
}
fn space_char(c: char) -> bool {
    c.is_whitespace() || ('\u{001c}'..='\u{001f}').contains(&c)
}
fn has_end(line: &Line) -> bool {
    line.column_end.is_some_and(|v| v != 0)
}
fn variant(face: u8, ch: char, bearing: i32, advance: i32) -> Variant {
    Variant {
        face,
        ch,
        bearing,
        advance,
        bold: false,
        cropped_bottom: vec![],
        missing_column: 0,
    }
}
fn letter(hit: Hit, variant: Variant) -> Letter {
    Letter {
        hit,
        variant,
        dy: 0,
    }
}
fn line(top: i32, size: usize, letters: Vec<Letter>) -> Line {
    Line {
        top,
        size,
        letters,
        column_end: None,
        column_start: 0,
        strip: false,
    }
}
fn text(letters: &[Letter]) -> String {
    letters.iter().map(|c| c.variant.ch).collect()
}
fn rows_uniform(a: &Matrix<u8>) -> bool {
    (0..a.height).all(|y| a.row(y).windows(2).all(|w| w[0] == w[1]))
}
fn varied(a: &Matrix<u8>) -> bool {
    a.data
        .first()
        .is_some_and(|p| a.data.iter().any(|c| c != p))
}
fn band(pixels: &Matrix<u8>, top: i32, bottom: i32) -> Matrix<u8> {
    pixels.crop([0, top, pixels.width as i32, bottom])
}
fn unique<T: Eq + std::hash::Hash + Copy>(data: &[T]) -> HashSet<T> {
    data.iter().copied().collect()
}
fn columns(mask: &Matrix<bool>) -> Vec<u8> {
    (0..mask.width)
        .flat_map(|x| {
            (0..mask.height)
                .fold(0u16, |m, y| m | (u16::from(mask[(y, x)]) << y))
                .to_le_bytes()
        })
        .collect()
}
fn _disjoint(hits: &[Hit]) -> Vec<Hit> {
    let mut candidates: Vec<_> = hits.iter().collect();
    candidates.sort_by(|a, b| {
        (a.right, a.left, &a.shape.columns).cmp(&(b.right, b.left, &b.shape.columns))
    });
    let mut costs = vec![0u64];
    let mut back = vec![];
    for (i, h) in candidates.iter().enumerate() {
        let j = candidates[..i].partition_point(|p| p.right <= h.left);
        let value = costs[j] + (h.shape.area as u64).pow(2) + 15 * u64::from(h.shape.anchor);
        back.push((value > *costs.last().unwrap()).then_some(j));
        costs.push(value.max(*costs.last().unwrap()));
    }
    let mut row = vec![];
    let mut i = back.len();
    while i > 0 {
        i -= 1;
        if let Some(j) = back[i] {
            row.push(candidates[i].clone());
            i = j;
        }
    }
    row.reverse();
    row
}

fn _variants(part: &[Hit]) -> Vec<Letter> {
    if part.is_empty() {
        return vec![];
    }
    // dict comprehensions preserve the first insertion order of equal keys;
    // min(key=cost) keeps the first tied candidate in that exact order.
    let mut costs: IndexMap<Variant, i64> = part[0]
        .shape
        .variants
        .iter()
        .cloned()
        .map(|v| (v, 0))
        .collect();
    let mut trace: Vec<IndexMap<Variant, (i64, Variant)>> = vec![];
    for pair in part.windows(2) {
        let (prev, hit) = (&pair[0], &pair[1]);
        let mut step = IndexMap::new();
        for v in &hit.shape.variants {
            let d = i64::from(hit.left - v.bearing - prev.left);
            let (p, c) = costs
                .iter()
                .min_by_key(|(p, c)| {
                    **c + (d + i64::from(p.bearing - p.advance)).abs().min(6)
                        + 2 * i64::from(p.face != v.face)
                        + 4 * i64::from(p.bold != v.bold)
                })
                .unwrap();
            let cost = *c
                + (d + i64::from(p.bearing - p.advance)).abs().min(6)
                + 2 * i64::from(p.face != v.face)
                + 4 * i64::from(p.bold != v.bold);
            step.insert(v.clone(), (cost, p.clone()));
        }
        costs = step
            .iter()
            .map(|(v, (cost, _))| (v.clone(), *cost))
            .collect();
        trace.push(step);
    }
    let mut path = vec![costs.iter().min_by_key(|(_, c)| **c).unwrap().0.clone()];
    for step in trace.iter().rev() {
        path.push(step.get(path.last().unwrap()).unwrap().1.clone());
    }
    let mut letters: Vec<_> = part
        .iter()
        .cloned()
        .zip(path.into_iter().rev())
        .map(|(h, v)| letter(h, v))
        .collect();
    // f788's post-DP literal readings only choose from the same source shape
    // and do not switch the measured face or advance with the spelling.
    let source: Vec<_> = letters.iter().map(|c| c.variant.ch).collect();
    for (i, l) in letters.iter_mut().enumerate() {
        let c = l.variant.ch;
        if !"０OＯ‖｡､х".contains(c) && !('Α'..='Я').contains(&c) && !('Ａ'..='ｚ').contains(&c)
        {
            continue;
        }
        let choices: HashSet<_> = l.hit.shape.variants.iter().map(|v| v.ch).collect();
        let before = i.checked_sub(1).map(|j| source[j]);
        let after = source.get(i + 1).copied();
        let neighbors = before.into_iter().chain(after).collect::<Vec<_>>();
        let prefer: Vec<char> = if "０OＯΟО".contains(c) {
            if before.is_some_and(decimal)
                || after.is_some_and(decimal)
                || before.is_some_and(|v| "+＋-－".contains(v))
            {
                "０0".chars().collect()
            } else if before.is_some_and(|v| v.is_ascii() && alpha(v))
                && after.is_some_and(|v| v.is_ascii() && alpha(v))
            {
                "OＯ".chars().collect()
            } else {
                vec![if "ΟО".contains(c) { 'Ｏ' } else { c }]
            }
        } else if ('Ａ'..='ｚ').contains(&c) && neighbors.iter().any(|v| v.is_ascii() && alpha(*v))
        {
            c.to_string().nfkc().collect()
        } else if c == 'х' && after.is_some_and(decimal) {
            vec!['×']
        } else if ('А'..='Я').contains(&c)
            && choices.iter().any(|v| decimal(*v))
            && !neighbors.iter().any(|v| ('А'..='Я').contains(v))
        {
            let mut a: Vec<_> = choices.iter().copied().filter(|v| decimal(*v)).collect();
            a.sort();
            a
        } else if c == '‖' {
            vec!['Ⅱ']
        } else if "｡､".contains(c) {
            c.to_string().nfkc().collect()
        } else {
            let mut a: Vec<_> = choices
                .iter()
                .copied()
                .filter(|v| ('Ａ'..='Ｚ').contains(v) || ('A'..='Z').contains(v))
                .collect();
            a.sort_by(|a, b| b.cmp(a));
            a
        };
        if let Some(alias) = prefer.into_iter().find(|c| choices.contains(c)) {
            l.variant.ch = alias;
        }
    }
    letters
}

pub(crate) fn spacer(x: i32, width: i32, face: u8, size: usize, ch: char) -> Letter {
    let v = variant(face, ch, 0, width);
    letter(
        Hit {
            left: x,
            right: x,
            shape: Arc::new(Shape {
                height: size,
                columns: vec![],
                variants: vec![v.clone()],
                area: 0,
                anchor: false,
                clipped: false,
            }),
        },
        v,
    )
}
pub(crate) fn _observed(x: i32, mask: &Matrix<bool>, v: Variant) -> Letter {
    let s = Shape {
        height: mask.height,
        columns: columns(mask),
        variants: vec![v.clone()],
        area: mask.data.iter().filter(|&&b| b).count(),
        anchor: false,
        clipped: false,
    };
    letter(
        Hit {
            left: x,
            right: x + mask.width as i32,
            shape: Arc::new(s),
        },
        v,
    )
}
fn _slot(top: i32, size: usize, letters: Vec<Letter>) -> Line {
    let start = letters[0].origin();
    let end = letters.last().unwrap().end();
    Line {
        column_start: start,
        column_end: Some(end),
        ..line(top, size, letters)
    }
}

fn _counter_labels(
    parts: &[Vec<Hit>],
    top: i32,
    size: usize,
    pixels: &Matrix<u8>,
) -> Option<Vec<Line>> {
    static PERCENT_RUN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[\d%％]*[一-鿿]?[\d%％]*\z").unwrap());
    static BRACKET_VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[A-Za-z/＋+％%]*[＋+％%]】\z").unwrap());
    if parts.len() < 2
        || !(parts.last()?.len() == 1
            || parts
                .last()?
                .last()?
                .shape
                .variants
                .iter()
                .any(|v| "%％】".contains(v.ch)))
    {
        return None;
    }
    let runs: Vec<_> = parts.iter().map(|p| _variants(p)).collect();
    let words: Vec<_> = runs.iter().map(|p| text(p)).collect();
    let last = words.last()?;
    let groups = if last.ends_with(['%', '％']) && words.iter().all(|w| PERCENT_RUN.is_match(w)) {
        runs.iter()
            .flatten()
            .filter(|c| c.hit.shape.anchor)
            .map(|c| vec![c.clone()])
            .collect()
    } else if words.len() == 2 && matches!(words[1].as_str(), "%" | "％") {
        vec![runs[0].clone()]
    } else if words.len() % 2 == 0
        && last.chars().count() == 1
        && last.chars().all(|c| ('一'..='鿿').contains(&c))
        && words.iter().skip(1).step_by(2).all(|u| u == last)
    {
        for (w, p) in words.iter().step_by(2).zip(runs.chunks_exact(2)) {
            if w == "×" {
                continue;
            }
            let (start, end) = (p[0].last()?.end(), p[1][0].origin());
            if end - start < size as i32
                || !rows_uniform(&pixels.crop([start, top, end, top + size as i32]))
            {
                return None;
            }
            if !(w.starts_with('【') && w.ends_with('】'))
                && (i64::from(end - start) * 2 > 3 * size as i64
                    || words.len() == 2 && w.chars().count() == 1)
            {
                return None;
            }
        }
        runs.clone()
    } else if words[0].chars().filter(|&c| c == '【').count() == 1
        && !words[0].starts_with('【')
        && BRACKET_VALUE.is_match(&words[1..].concat())
    {
        let cut = words[0].chars().position(|c| c == '【')?;
        vec![runs[0][..cut].to_vec(), runs[0][cut + 1..].to_vec()]
    } else {
        return None;
    };
    Some(
        groups
            .into_iter()
            .filter(|p| p.iter().any(|c| c.hit.shape.anchor))
            .map(|p| _slot(top, size, p))
            .collect(),
    )
}

fn _parts(top: i32, height: usize, hits: &[Hit], rows: &Rows, marks: &mut Marks) -> Vec<Vec<Hit>> {
    let other: Vec<_> = [top - 1, top + 1]
        .iter()
        .flat_map(|&y| rows.get(&(y, height)).into_iter().flatten())
        .filter(|h| h.shape.anchor)
        .collect();
    let mut parts = vec![vec![]];
    for hit in _disjoint(hits) {
        if !hit.shape.anchor
            && other
                .iter()
                .any(|a| a.left <= hit.left && a.right >= hit.right)
        {
            continue;
        }
        let ch = hit.shape.variants[0].ch;
        if "○×х".contains(ch) {
            marks
                .entry((height, ch == '○'))
                .or_default()
                .push((hit.left, top));
        }
        if let Some(prev) = parts.last().unwrap().last() {
            let prev: &Hit = prev;
            if hit.left - prev.right > 1 {
                let gap = hit
                    .shape
                    .variants
                    .iter()
                    .flat_map(|v| {
                        prev.shape.variants.iter().map(move |p| {
                            (hit.left - v.bearing - (prev.left - p.bearing + p.advance)).abs()
                        })
                    })
                    .min()
                    .unwrap();
                if gap > height as i32 / 2 {
                    parts.push(vec![]);
                }
            }
        }
        parts.last_mut().unwrap().push(hit);
    }
    if parts[0].is_empty() {
        return vec![];
    }
    if parts.len() > 1 && !parts[0].iter().any(|h| h.shape.anchor) {
        let head = _variants(&parts[0]);
        if text(&head).starts_with("\\>") {
            let body = _variants(&parts[1]);
            let last = head.last().unwrap();
            let gap = body[0].origin() - last.end();
            if 0 < gap && gap <= height as i32 && body.iter().any(|c| c.hit.shape.anchor) {
                let mark = if gap == height as i32 && "「『".contains(last.variant.ch) {
                    '\u{fffc}'
                } else {
                    '　'
                };
                let cell = spacer(last.end(), gap, last.variant.face, height, mark);
                let mut p = parts.remove(0);
                p.push(cell.hit);
                p.extend(parts.remove(0));
                parts.insert(0, p);
            }
        }
    }
    parts
}

fn _column_label(mut l: Line, values: &Values, marks: &Marks) -> Line {
    static PRICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d+[^\d\s]?\z").unwrap());
    let last = l.letters.last().unwrap();
    if let Some(column) = values
        .get(&(
            l.size,
            l.bounds().unwrap()[2],
            last.hit.shape.columns.clone(),
        ))
        .filter(|v| v.len() >= 2)
    {
        let starts: HashSet<_> = column.iter().map(|&(_, start)| start).collect();
        let min = *starts.iter().min().unwrap();
        let txt: Vec<_> = l.text().chars().collect();
        for (j, c) in l.letters.iter().enumerate().skip(1) {
            let prev = &l.letters[j - 1];
            let suffix: String = txt[j..].iter().collect();
            if c.hit.left <= prev.hit.right || !PRICE.is_match(&suffix) {
                continue;
            }
            let spaced =
                c.origin() > prev.end() || c.origin() == min && c.hit.left > prev.hit.right + 1;
            if spaced
                && l.letters[j..]
                    .iter()
                    .any(|d| decimal(d.variant.ch) && starts.contains(&d.origin()))
            {
                l.column_end = Some(c.origin().max(prev.hit.right + 1));
                l.letters.truncate(j);
                return l;
            }
        }
    }
    for (first, symbols) in [(true, "○"), (false, "×х")] {
        let c = if first {
            &l.letters[0]
        } else {
            l.letters.last().unwrap()
        };
        if symbols.contains(c.variant.ch)
            && l.letters.len() > 1
            && marks.get(&(l.size, first)).is_some_and(|m| {
                m.iter().any(|&(x, y)| {
                    c.hit.left.abs_diff(x) <= 1 && l.top.abs_diff(y) >= l.size as u32
                })
            })
        {
            if first {
                l.column_start = c.end().min(l.letters[1].hit.left);
                l.letters.remove(0);
            } else {
                l.column_end = Some(c.hit.left);
                l.letters.pop();
            }
        }
    }
    l
}

fn _stepped(mut ordered: Vec<Line>) -> Vec<Line> {
    ordered.sort_by_key(|v| v.bounds().unwrap()[0]);
    let mut shifted: Vec<Line> = vec![];
    let mut yielded = vec![];
    'next: for l in ordered {
        if has_end(&l) {
            yielded.push(l);
            continue;
        }
        for prev in &mut shifted {
            let top = prev.top.min(l.top);
            let a = prev.bounds().unwrap();
            let b = l.bounds().unwrap();
            if prev.size != l.size
                || l.column_start != 0
                || has_end(prev)
                || (prev.top + prev.letters.last().unwrap().dy - l.top).abs() != 1
                || a[3].max(b[3]) - top > l.size as i32 + 2
            {
                continue;
            }
            let common = l.letters.iter().filter(|c| c.hit.right <= a[2]).count();
            let inc = &l.letters[common..];
            if inc.is_empty() {
                continue;
            }
            if common > 0
                && prev.letters[prev.letters.len().saturating_sub(common)..]
                    .iter()
                    .zip(&l.letters)
                    .any(|(a, b)| {
                        (a.hit.left, a.hit.right) != (b.hit.left, b.hit.right) || a.hit.shape.anchor
                    })
            {
                continue;
            }
            let gap = inc[0].hit.left - a[2];
            let last = prev.letters.last().unwrap();
            if 0 <= gap
                && gap <= l.size as i32 / 2
                && (common != 0
                    || (inc[0].origin() - last.end()).abs() <= 1
                    || prev
                        .letters
                        .iter()
                        .chain(inc.iter())
                        .all(|c| c.variant.bold))
            {
                let mut v = prev.letters.clone();
                for c in &mut v {
                    c.dy += prev.top - top;
                }
                v.extend(inc.iter().cloned().map(|mut c| {
                    c.dy += l.top - top;
                    c
                }));
                prev.top = top;
                prev.letters = v;
                continue 'next;
            }
        }
        shifted.push(l);
    }
    yielded.extend(shifted);
    yielded
}

use super::font::LegacyFontIndex;

fn mask_values(tile: &Matrix<u8>, mask: &Matrix<bool>) -> Vec<u8> {
    assert_eq!((tile.width, tile.height), (mask.width, mask.height));
    tile.data
        .iter()
        .zip(&mask.data)
        .filter_map(|(&v, &m)| m.then_some(v))
        .collect()
}
fn mask_colors(tile: &Matrix<u8>, colors: &HashSet<u8>) -> Matrix<bool> {
    Matrix {
        width: tile.width,
        height: tile.height,
        data: tile.data.iter().map(|p| colors.contains(p)).collect(),
    }
}
fn mask_equal(tile: &Matrix<u8>, color: u8) -> Matrix<bool> {
    Matrix {
        width: tile.width,
        height: tile.height,
        data: tile.data.iter().map(|&p| p == color).collect(),
    }
}
fn bottom_mask(h: &Hit, size: usize) -> Matrix<bool> {
    let m = h.shape.mask();
    m.crop([
        0,
        m.height as i32 - size as i32,
        m.width as i32,
        m.height as i32,
    ])
}
fn coordinates(mask: &Matrix<bool>) -> Vec<(usize, usize)> {
    mask.coords().filter(|&p| mask[p]).collect()
}
fn mask_count(mask: &Matrix<bool>) -> usize {
    mask.data.iter().filter(|&&p| p).count()
}
fn mask_rows(mask: &Matrix<bool>) -> usize {
    (0..mask.height)
        .filter(|&y| mask.row(y).iter().any(|&v| v))
        .count()
}
fn mask_cols(mask: &Matrix<bool>) -> Vec<usize> {
    (0..mask.width)
        .filter(|&x| (0..mask.height).any(|y| mask[(y, x)]))
        .collect()
}
fn uniform<T: Eq>(v: &[T]) -> bool {
    v.windows(2).all(|p| p[0] == p[1])
}
fn hstack(a: &Matrix<bool>, b: &Matrix<bool>) -> Matrix<bool> {
    assert_eq!(a.height, b.height);
    Matrix {
        width: a.width + b.width,
        height: a.height,
        data: (0..a.height)
            .flat_map(|y| a.row(y).iter().chain(b.row(y)).copied())
            .collect(),
    }
}
fn char_at_byte(text: &str, byte: usize) -> usize {
    text[..byte].chars().count()
}
fn re_ranges(re: &Regex, text: &str) -> Vec<(usize, usize)> {
    re.find_iter(text)
        .map(|m| (char_at_byte(text, m.start()), char_at_byte(text, m.end())))
        .collect()
}

fn _tight_letters(mut l: Line, pixels: &Matrix<u8>, index: &LegacyFontIndex) -> Line {
    if l.top < 0 || i64::from(l.top) + l.size as i64 > pixels.height as i64 || l.letters.len() < 2 {
        return l;
    }
    let size = l.size;
    let band = band(pixels, l.top, l.top + size as i32);
    for i in (0..l.letters.len() - 1).rev() {
        let mut a = l.letters[i].clone();
        let mut j = i + 1;
        if l.letters[j].variant.ch == '　' {
            j += 1;
        }
        if a.hit.shape.area == 0 || j == l.letters.len() {
            continue;
        }
        let b = l.letters[j].clone();
        if ('Α'..='Я').contains(&a.variant.ch)
            && b.origin() < a.end()
            && a.hit.right - a.hit.left <= size as i32 / 2
            && b.hit.shape.anchor
        {
            if let Some(key) = index
                .measured_cell(&a.hit.shape.mask(), size / 2)
                .filter(|c| c.is_ascii_uppercase())
            {
                a.variant.ch = key;
                l.letters[i] = a.clone();
            }
        }
        let (x, end) = (a.hit.right, b.hit.left);
        if b.hit.shape.area == 0
            || !(0 < end - x && end - x <= size as i32 + 2)
            || a.variant.face != b.variant.face
        {
            continue;
        }
        let mark = band.crop([x, 0, end, size as i32]);
        if !varied(&mark) {
            continue;
        }
        let pen = mask_values(
            &band.crop([a.hit.left, 0, x, size as i32]),
            &bottom_mask(&a.hit, size),
        );
        let other = mask_values(
            &band.crop([end, 0, b.hit.right, size as i32]),
            &bottom_mask(&b.hit, size),
        );
        if pen.is_empty() || !uniform(&pen) || !other.iter().all(|&v| v == pen[0]) {
            continue;
        }
        let mask = mask_equal(&mark, pen[0]);
        if !mask.data.iter().any(|&v| v) {
            continue;
        }
        if end == x + 1 && a.variant.missing_column > 0 && b.variant.missing_column < 0 {
            let union = a.variant.missing_column | -b.variant.missing_column;
            let c = u16::from_le_bytes(columns(&mask)[..2].try_into().unwrap()) as i32;
            if c == union {
                l.letters[i] = _observed(
                    a.hit.left,
                    &hstack(&a.hit.shape.mask(), &mask),
                    a.variant.clone(),
                );
            }
            continue;
        }
        if !a.hit.shape.anchor {
            continue;
        }
        let non = mask_cols(&mask);
        let (left, right) = (*non.first().unwrap(), *non.last().unwrap());
        let patch = mask.crop([left as i32, 0, right as i32 + 1, mask.height as i32]);
        let mut v = None;
        if decimal(b.variant.ch) && patch.width <= size / 2 && mask_rows(&patch) >= size / 2 {
            if let Some(ch) = index.measured_cell(&patch, size / 2) {
                v = Some(variant(a.variant.face, ch, 0, size as i32 / 2));
            }
        }
        if v.is_none() {
            if !b.hit.shape.anchor {
                continue;
            }
            if patch.width < 3 {
                let data = columns(&patch);
                if let Some(mut q) = index
                    .exact_shapes(size, &data)
                    .iter()
                    .filter(|s| s.columns.len() == data.len())
                    .flat_map(|s| s.variants.iter())
                    .find(|v| "、。".contains(v.ch))
                    .cloned()
                {
                    q.bearing = 0;
                    v = Some(q);
                }
            } else if j > i + 1 {
                if let Some(ch) = index.measured_cell(&patch, size) {
                    v = Some(variant(a.variant.face, ch, 0, size as i32));
                }
            }
        }
        if let Some(v) = v {
            l.letters
                .splice(i + 1..j, [_observed(x + left as i32, &patch, v)]);
        }
    }
    l
}

pub(crate) fn unresolved(mut l: Line, pixels: &Matrix<u8>) -> Line {
    let bottom = l.bounds().unwrap()[3];
    if l.top < 0 || bottom > pixels.height as i32 {
        return l;
    }
    let band = band(pixels, l.top, bottom);
    let size = l.size;
    if band.height != size {
        for i in 0..l.letters.len().saturating_sub(1) {
            let (a, b) = (&l.letters[i], &l.letters[i + 1]);
            if a.dy == 0 || a.variant.missing_column <= 0 || !b.hit.shape.anchor {
                continue;
            }
            let (left, right) = (a.hit.left, b.hit.left);
            let tile = band.crop([left, 0, right, band.height as i32]);
            if right - left > size as i32 + 2 || unique(&tile.data).len() != 2 {
                continue;
            }
            let pen = mask_values(
                &tile.crop([0, a.dy, a.hit.right - left, a.dy + size as i32]),
                &a.hit.shape.mask(),
            );
            if uniform(&pen)
                && !pen.is_empty()
                && tile
                    .crop([0, 0, tile.width as i32, a.dy])
                    .data
                    .contains(&pen[0])
            {
                l.letters[i] = _observed(
                    left,
                    &mask_equal(&tile, pen[0]),
                    variant(a.variant.face, UNKNOWN, 0, right - left),
                );
                return l;
            }
        }
        return l;
    }
    let chars: Vec<_> = l.text().chars().collect();
    for i in 0..l.letters.len().saturating_sub(1) {
        let (a, b) = (&l.letters[i], &l.letters[i + 1]);
        if a.end() > b.origin()
            && a.hit.shape.clipped
            && chars[i..i + 2].iter().all(|c| ('ｦ'..='ﾝ').contains(c))
            && i > 0
            && chars[..i].iter().any(|c| ('ァ'..='ヺ').contains(c))
        {
            let (left, right) = (a.hit.left, b.hit.right);
            if a.hit.right <= b.hit.left && right - left <= size as i32 {
                let mut cell = Matrix::filled((right - left) as usize, size, false);
                for v in [a, b] {
                    let mask = v.hit.shape.mask();
                    assert_eq!(mask.height, size);
                    let start = (v.hit.left - left) as usize;
                    for y in 0..size {
                        cell.row_mut(y)[start..start + mask.width].copy_from_slice(mask.row(y));
                    }
                }
                let v = variant(a.variant.face, UNKNOWN, 0, right - left);
                l.letters.splice(i..i + 2, [_observed(left, &cell, v)]);
                return l;
            }
        }
        if !a.hit.shape.anchor || a.end() < a.hit.right {
            continue;
        }
        let stop = if b.variant.ch == '　' { i + 2 } else { i + 1 };
        if stop >= l.letters.len() {
            continue;
        }
        let c = &l.letters[stop];
        let mut end = c.origin();
        let gap = c.hit.left - a.end();
        if decimal(c.variant.ch) && (size as i32 / 2 <= gap && gap < size as i32) {
            end = c.hit.left;
        } else if !c.hit.shape.anchor || ![size as i32 / 2, size as i32].contains(&(end - a.end()))
        {
            continue;
        }
        if end > c.hit.left || c.variant.face != a.variant.face {
            continue;
        }
        let width = end - a.end();
        let pa = unique(&mask_values(
            &band.crop([a.hit.left, 0, a.hit.right, size as i32]),
            &a.hit.shape.mask(),
        ));
        let pc = unique(&mask_values(
            &band.crop([c.hit.left, 0, c.hit.right, size as i32]),
            &c.hit.shape.mask(),
        ));
        let common = pa.intersection(&pc).copied().collect::<HashSet<_>>();
        let cell = band.crop([a.end(), 0, end, size as i32]);
        let mark = mask_colors(&cell, &common);
        if mask_count(&mark) >= 8 && mask_rows(&mark) >= 4 && mask_cols(&mark).len() >= 3 {
            let v = variant(a.variant.face, UNKNOWN, 0, width);
            l.letters
                .splice(i + 1..stop, [_observed(a.end(), &mark, v)]);
            return l;
        }
    }
    l
}

fn _filled_cell(cell: Letter, mark: &Matrix<bool>, index: &LegacyFontIndex) -> Letter {
    let data = columns(mark);
    let cs: Vec<_> = data
        .chunks_exact(2)
        .map(|v| u16::from_le_bytes([v[0], v[1]]))
        .collect();
    let left = cs.iter().position(|&v| v != 0).unwrap();
    let right = cs.iter().rposition(|&v| v != 0).unwrap();
    let body = &cs[left..=right];
    if let Some(ch) = index.measured_cell(mark, mark.height) {
        let mut v = cell.variant.clone();
        v.ch = ch;
        let h = Hit {
            left: cell.origin(),
            right: cell.end(),
            shape: Arc::new(Shape {
                height: mark.height,
                columns: data,
                variants: vec![v.clone()],
                area: mask_count(mark),
                anchor: false,
                clipped: false,
            }),
        };
        return letter(h, v);
    }
    if body.len() >= mark.height - 1
        && body.iter().eq(body.iter().rev())
        && mask_rows(mark) >= mark.height - 1
    {
        return spacer(
            cell.origin(),
            mark.height as i32,
            cell.variant.face,
            mark.height,
            '\u{fffc}',
        );
    }
    cell
}

pub(crate) fn punctuation(mut l: Line, pixels: &Matrix<u8>, index: &LegacyFontIndex) -> Line {
    if l.size == 10 {
        l = _tight_letters(l, pixels, index);
        let lift = l
            .letters
            .iter()
            .map(|c| c.hit.shape.height as i32)
            .max()
            .unwrap()
            - l.size as i32;
        if lift != 0 {
            for c in &mut l.letters {
                c.dy += lift + l.size as i32 - c.hit.shape.height as i32;
            }
            l.top -= lift;
        }
        return l;
    }
    if l.size != 12 || l.top < 0 || l.top + 12 > pixels.height as i32 {
        return l;
    }
    let band = band(pixels, l.top, l.top + 12);
    let mut letters: Vec<Letter> = vec![];
    for (i, original) in l.letters.iter().enumerate() {
        let mut pen = original.clone();
        if pen.variant.ch == '　' && pen.variant.advance == 12 && i > 0 {
            let prev = &letters.last().unwrap().hit;
            let colors = mask_values(
                &band.crop([prev.left, 0, prev.right, 12]),
                &prev.shape.mask(),
            );
            if !colors.is_empty() && uniform(&colors) {
                let mark = mask_equal(&band.crop([pen.origin(), 0, pen.end(), 12]), colors[0]);
                if mask_count(&mark) > 0 {
                    pen = _filled_cell(pen, &mark, index);
                }
            }
        }
        if pen.variant.ch == 'O'
            && letters
                .last()
                .is_some_and(|a| decimal(a.variant.ch) && a.end() == pen.origin())
            && pen.variant.advance == 6
            && index.measured_cell(&pen.hit.shape.mask(), 6) == Some('0')
        {
            pen.variant.ch = '0';
        }
        letters.push(pen.clone());
        if pen.hit.shape.area == 0 || pen.dy != 0 {
            continue;
        }
        let x = pen.end();
        let following = l.letters.get(i + 1);
        let stop = following.map_or((x + 2).min(band.width as i32), |f| f.hit.left);
        if x < pen.hit.right || stop <= x || stop - x > 12 {
            continue;
        }
        let middle = following.is_some_and(|f| f.origin() - x == 6);
        let period = "0123456789%".contains(pen.variant.ch)
            || following.is_some_and(|f| f.origin() - x == 2 && alnum(pen.variant.ch));
        let half = following.is_some_and(|f| stop - x == 6 && alpha(f.variant.ch));
        if !half && (pen.variant.face != 3 || (!middle && !period)) {
            continue;
        }
        let colors = unique(&mask_values(
            &band.crop([pen.hit.left, 0, pen.hit.right, 12]),
            &pen.hit.shape.mask(),
        ));
        let mark = mask_colors(&band.crop([x, 0, stop, 12]), &colors);
        let points = coordinates(&mark);
        let output = if half && points.len() >= 8 {
            index.measured_cell(&mark, 6).map(|ch| {
                (
                    variant(pen.variant.face, ch, 0, 6),
                    columns(&mark),
                    points.len(),
                )
            })
        } else {
            None
        };
        let output = output.or_else(|| {
            if middle && points == vec![(5, 1), (5, 2), (6, 1), (6, 2)] {
                Some((
                    variant(3, '・', 1, 6),
                    (3u16 << 5).to_le_bytes().repeat(2),
                    4,
                ))
            } else if period
                && points.len() == 1
                && [9, 10].contains(&points[0].0)
                && points[0].1 < 2
            {
                let (y, x) = points[0];
                Some((
                    variant(3, '.', x as i32, x as i32 + 1),
                    (1u16 << y).to_le_bytes().to_vec(),
                    1,
                ))
            } else {
                None
            }
        });
        if let Some((v, data, area)) = output {
            let left = x + v.bearing;
            let right = left + data.len() as i32 / 2;
            letters.push(letter(
                Hit {
                    left,
                    right,
                    shape: Arc::new(Shape {
                        height: 12,
                        columns: data,
                        variants: vec![v.clone()],
                        area,
                        anchor: false,
                        clipped: false,
                    }),
                },
                v,
            ));
        }
    }
    l.letters = letters;
    l
}

pub(crate) fn text_rows(lines: &[Line]) -> Vec<Line> {
    use std::collections::BTreeMap;
    let mut by_top = BTreeMap::<i32, Vec<Letter>>::new();
    for l in lines {
        by_top
            .entry(l.top)
            .or_default()
            .extend(l.letters.iter().cloned());
    }
    let size = lines[0].size;
    let mut rows = vec![];
    for (top, mut run) in by_top {
        run.sort_by_key(|c| c.hit.left);
        let continuous = run
            .windows(2)
            .filter(|p| (p[1].origin() - p[0].end()).abs() <= 1)
            .count()
            * 2
            >= run.len();
        let mut word = vec![run[0].clone()];
        for p in run.windows(2) {
            let (prev, c) = (&p[0], &p[1]);
            let gap = c.origin() - prev.end();
            if gap > size as i32 || c.hit.left < prev.hit.right {
                return vec![];
            }
            if continuous
                && gap >= size as i32 / 3
                && !space_char(prev.variant.ch)
                && !space_char(c.variant.ch)
            {
                word.push(spacer(
                    prev.end(),
                    gap,
                    c.variant.face,
                    size,
                    if gap <= size as i32 / 2 { ' ' } else { '　' },
                ));
            }
            word.push(c.clone());
        }
        rows.push(line(top, size, word));
    }
    rows
}

fn _words(group: Vec<Line>, pixels: &Matrix<u8>) -> Vec<Line> {
    static NUM_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d[％%]?[）)]?$").unwrap());
    if group.len() < 2
        || group.iter().any(|l| {
            l.letters.len() < 2 || has_end(l) || l.bounds().unwrap()[3] != l.top + l.size as i32
        })
    {
        return group;
    }
    if group.len() == 2
        && group[0]
            .text()
            .chars()
            .take(2)
            .eq(group[1].text().chars().take(2))
    {
        let (first, second) = (&group[0], &group[1]);
        let last = first.letters.last().unwrap();
        let width = second.letters[0].origin() - last.end();
        let x = first.letters[0].origin() - width;
        let b = band(pixels, first.top, first.top + first.size as i32);
        if (first.size as i32) < width
            && i64::from(width) * 2 <= 3 * first.size as i64
            && x >= 0
            && b.height == first.size
            && [x, last.end()]
                .iter()
                .all(|&start| !rows_uniform(&b.crop([start, 0, start + width, b.height as i32])))
        {
            let face = first.letters[0].variant.face;
            let mut out = first.clone();
            let mut ls = vec![spacer(x, width, face, first.size, '\u{fffc}')];
            ls.extend(first.letters.iter().cloned());
            ls.push(spacer(last.end(), width, face, first.size, '\u{fffc}'));
            ls.extend(second.letters.iter().cloned());
            out.letters = ls;
            return vec![out];
        }
    }
    let words = group.iter().map(|l| l.text()).collect::<Vec<_>>();
    let text = words.concat();
    if NUM_TAIL.is_match(&words[0]) && words[1].contains([':', '：', '+', '＋', '－', '-']) {
        let joined = text_rows(&group);
        return if joined.is_empty() { group } else { joined };
    }
    if !text.chars().any(|c| ('ぁ'..='ゖ').contains(&c))
        || text.contains([
            ':', '：', '→', '←', '↑', '↓', '◆', '★', '※', '【', '】', '［', '］', '[', ']',
        ])
    {
        return group;
    }
    let chars: Vec<_> = text.chars().collect();
    let enclosed = matches!(
        (chars[0], chars[chars.len() - 1]),
        ('「', '」') | ('『', '』')
    ) && !chars[1..chars.len() - 1]
        .iter()
        .any(|c| "「」『』".contains(*c));
    let first = &group[0];
    let mut word = first.letters.clone();
    for l in group.iter().skip(1) {
        let mut prev = word.last().unwrap().clone();
        let nxt = &l.letters[0];
        let mut x = prev.end();
        let mut gap = nxt.origin() - x;
        if gap > first.size as i32 {
            if let Some(v) = prev.hit.shape.variants.iter().find(|v| {
                v.ch == prev.variant.ch
                    && nxt.origin() - (prev.hit.left - v.bearing + v.advance) == first.size as i32
            }) {
                prev = letter(prev.hit.clone(), v.clone());
                *word.last_mut().unwrap() = prev.clone();
                x = prev.end();
                gap = first.size as i32;
            }
        }
        if !(first.size as i32 / 2 < gap && gap <= first.size as i32)
            || prev.variant.face != nxt.variant.face
            || ("。！？」』".contains(prev.variant.ch) && !enclosed)
        {
            return group;
        }
        let sprite = first.size == 12
            && matches!((prev.variant.ch, nxt.variant.ch), ('(', ')') | ('（', '）'));
        if !sprite && text.contains(['(', ')', '（', '）']) && !words[0].starts_with('・') {
            return group;
        }
        word.push(spacer(
            x,
            gap,
            prev.variant.face,
            first.size,
            if sprite { '\u{fffc}' } else { '　' },
        ));
        word.extend(l.letters.iter().cloned());
    }
    let mut out = first.clone();
    out.letters = word;
    vec![out]
}

fn _columns(groups: Vec<Vec<Line>>, pixels: &Matrix<u8>, index: &LegacyFontIndex) -> Vec<Line> {
    let mut starts = IndexMap::<(usize, char), HashSet<(i32, i32)>>::new();
    for row in &groups {
        for l in row {
            let text = l.text();
            let ranges = re_ranges(&ENUMERATOR, &text);
            if ranges.first().is_some_and(|&(a, _)| a == 0) {
                for (a, _) in ranges {
                    starts
                        .entry((l.size, l.letters[a + 1].variant.ch))
                        .or_default()
                        .insert((l.top, l.letters[a].origin()));
                }
            }
        }
    }
    let mut out = vec![];
    for row in groups {
        if row.len() == 2 && row[0].size == 10 && row.iter().any(|r| r.letters.len() == 1) {
            let (a, b) = (&row[0], &row[1]);
            let (prev, nxt) = (a.letters.last().unwrap(), &b.letters[0]);
            let gap = nxt.origin() - prev.end();
            if 0 < gap && gap <= a.size as i32 && !has_end(a) && b.column_start == 0 {
                let space = spacer(prev.end(), gap, prev.variant.face, a.size, '　');
                let mut joined = a.clone();
                joined.letters.push(space.clone());
                joined.letters.extend(b.letters.iter().cloned());
                let joined = _tight_letters(joined, pixels, index);
                if !joined.letters.contains(&space) {
                    out.push(joined);
                    continue;
                }
            }
        }
        for l in _words(row, pixels) {
            let text = l.text();
            let ranges = re_ranges(&ENUMERATOR, &text);
            let Some((0, _)) = ranges.first().copied() else {
                out.push(l);
                continue;
            };
            let Some(peers) = starts
                .get(&(l.size, l.letters[1].variant.ch))
                .filter(|_| l.letters.len() >= 4)
            else {
                out.push(l);
                continue;
            };
            let mut cuts = vec![0];
            for (at, _) in ranges {
                if at == 0 || l.letters[at + 1].variant.ch != l.letters[1].variant.ch {
                    continue;
                }
                let x = l.letters[at].origin();
                if peers.iter().any(|&(y, left)| {
                    y != l.top
                        && left.abs_diff(x) <= 2
                        && peers.contains(&(y, l.letters[0].origin()))
                }) {
                    cuts.push(at);
                }
            }
            if cuts.len() == 1 {
                out.push(l);
                continue;
            }
            cuts.push(l.letters.len());
            for p in cuts.windows(2) {
                let (a, b) = (p[0], p[1]);
                let mut ls = l.letters[a..b].to_vec();
                if ls.last().is_some_and(|c| space_char(c.variant.ch)) {
                    ls.pop();
                }
                let mut item = l.clone();
                item.column_start = ls[0].origin();
                item.column_end = if b < l.letters.len() {
                    Some(ls.last().unwrap().end())
                } else {
                    l.column_end
                };
                item.letters = ls;
                out.push(item);
            }
        }
    }
    out
}

pub(crate) fn lines(rows: &Rows, pixels: &Matrix<u8>, index: &LegacyFontIndex) -> Vec<Line> {
    let mut choices: Vec<(usize, Line)> = vec![];
    let mut values = Values::new();
    let mut slots = vec![];
    let mut marks = Marks::new();
    for (&(top, height), hits) in rows {
        let parts = _parts(top, height, hits, rows, &mut marks);
        if let Some(counters) =
            _counter_labels(&parts, top, height, pixels).filter(|v| !v.is_empty())
        {
            for l in counters {
                let score = l
                    .letters
                    .iter()
                    .map(|c| c.hit.shape.area + height * usize::from(c.hit.shape.anchor))
                    .sum();
                choices.push((score, l));
            }
            continue;
        }
        for (i, part) in parts.iter().enumerate() {
            if !part.iter().any(|h| h.shape.anchor) {
                if i + 1 < parts.len() && part.len() >= 2 && parts[i + 1].len() >= 2 {
                    let pair: Vec<_> = part[part.len() - 2..]
                        .iter()
                        .chain(parts[i + 1][..2].iter())
                        .collect();
                    if pair
                        .iter()
                        .all(|h| h.shape.variants[0].ch.is_ascii_alphabetic())
                    {
                        slots.push((top, height, pair[1].right, pair[2].left));
                    }
                }
                if part.len() >= 2
                    && part[..part.len() - 1]
                        .iter()
                        .all(|h| decimal(h.shape.variants[0].ch))
                {
                    let start = _variants(part)[0].origin();
                    let last = part.last().unwrap();
                    let v = values
                        .entry((height, last.right, last.shape.columns.clone()))
                        .or_default();
                    if !v.contains(&(top, start)) {
                        v.push((top, start));
                    }
                }
                continue;
            }
            let score = part
                .iter()
                .map(|h| h.shape.area + height * usize::from(h.shape.anchor))
                .sum();
            choices.push((score, line(top, height, _variants(part))));
        }
    }
    choices.sort_by_key(|(score, l)| (std::cmp::Reverse(*score), l.bounds().unwrap()));
    let mut selected = vec![];
    let mut ordered = vec![];
    for (_, mut l) in choices {
        let [left, top, right, bottom] = l.bounds().unwrap();
        if l.letters.len() == 1
            && slots.iter().any(|&(y, h, a, z)| {
                top.abs_diff(y) == 1
                    && l.size == h
                    && a <= left
                    && right <= z
                    && (z - a) as i64 * 2 <= 3 * h as i64
            })
        {
            l = _slot(top, l.size, l.letters);
        }
        let before = observing_source_exclusions().then(|| l.clone());
        l = _column_label(l, &values, &marks);
        let anchors: Vec<_> = l
            .letters
            .iter()
            .filter(|c| c.hit.shape.anchor)
            .map(|c| &c.hit)
            .collect();
        if anchors.is_empty() {
            continue;
        }
        let (start, end) = (anchors[0].left, anchors.last().unwrap().right);
        if !selected.iter().any(|&[x, y, r, b]: &[i32; 4]| {
            2 * (end.min(r) - start.max(x)) >= (end - start).min(r - x)
                && 2 * (bottom.min(b) - top.max(y)) >= (bottom - top).min(b - y)
        }) {
            if let Some(before) = before {
                for letter in &before.letters {
                    if !l.letters.contains(letter) {
                        observe_removed_cell(&before, letter, pixels);
                    }
                }
            }
            selected.push(l.bounds().unwrap());
            ordered.push(l);
        }
    }
    let baselines = _stepped(ordered);
    let mut starts = IndexMap::<i32, i32>::new();
    for l in &baselines {
        let left = l.bounds().unwrap()[0];
        starts
            .entry(l.top)
            .and_modify(|x| *x = (*x).min(left))
            .or_insert(left);
    }
    let mut tags = IndexMap::<(usize, i32), usize>::new();
    for l in &baselines {
        let x = l.bounds().unwrap()[0];
        let t = l.text();
        if l.column_start == 0 && starts[&l.top] < x && t.starts_with('【') && t.contains('】') {
            *tags.entry((l.size, x)).or_default() += 1;
        }
    }
    let mut out = vec![];
    let mut by_row = IndexMap::<(i32, usize), Vec<Line>>::new();
    for l in baselines {
        let cs: Vec<_> = l.text().chars().collect();
        if let Some(j) = cs.iter().rposition(|&c| c == '【') {
            let left = l.letters[j].hit.left;
            if cs[j..].contains(&'】') && tags.get(&(l.size, left)).copied().unwrap_or(0) >= 2 {
                let edge = if j > 0 && l.letters[j - 1].hit.right >= left - 1 {
                    left
                } else {
                    left - 1
                };
                if j > 0 {
                    let mut a = l.clone();
                    a.letters = l.letters[..j].to_vec();
                    a.column_end = Some(edge);
                    out.push(a);
                }
                let mut b = l.clone();
                b.letters = l.letters[j..].to_vec();
                b.column_start = l.column_start.max(edge);
                out.push(b);
                continue;
            }
        }
        by_row.entry((l.top, l.size)).or_default().push(l);
    }
    out.extend(_columns(by_row.into_values().collect(), pixels, index));
    out
}

fn _strip_cells(runs: &[Line], width: usize, height: usize) -> Option<Vec<Line>> {
    let first = runs.first()?;
    if height > 2 * first.size
        || width < 3 * height
        || runs
            .iter()
            .any(|r| r.top != first.top || r.size != first.size || has_end(r))
    {
        return None;
    }
    let mut glyphs: Vec<_> = runs
        .iter()
        .flat_map(|l| l.letters.iter().cloned())
        .collect();
    glyphs.sort_by_key(|c| c.hit.left);
    let mut openings = IndexMap::<char, usize>::new();
    for c in &glyphs {
        if get_general_category(c.variant.ch) == GeneralCategory::OpenPunctuation {
            *openings.entry(c.variant.ch).or_default() += 1;
        }
    }
    let (&marker, &count) = openings
        .iter()
        .fold(None, |best: Option<(&char, &usize)>, v| {
            if best.is_none_or(|(_, n)| v.1 > n) {
                Some(v)
            } else {
                best
            }
        })?;
    if count < 3 {
        return None;
    }
    let starts: Vec<_> = glyphs
        .iter()
        .filter(|c| c.variant.ch == marker)
        .map(|c| c.hit.left)
        .collect();
    let step = starts[1] - starts[0];
    if step <= 2 * first.size as i32
        || width as i32 % step != 0
        || starts[0].rem_euclid(step) >= first.size as i32
        || starts.windows(2).any(|v| v[1] - v[0] != step)
    {
        return None;
    }
    let mut cells = IndexMap::<i32, Vec<Letter>>::new();
    for c in glyphs {
        let slot = c.hit.left.div_euclid(step);
        if c.hit.right > (slot + 1) * step {
            return None;
        }
        let part = cells.entry(slot).or_default();
        if let Some(prev) = part.last() {
            let gap = c.origin() - prev.end();
            if gap > 2 * first.size as i32 {
                return None;
            }
            if gap > first.size as i32 / 2 {
                part.push(spacer(prev.end(), gap, c.variant.face, first.size, '　'));
            }
        }
        part.push(c);
    }
    if cells.len() != starts.len() {
        return None;
    }
    Some(
        cells
            .into_iter()
            .map(|(i, part)| Line {
                column_start: i * step,
                column_end: Some((i + 1) * step),
                strip: true,
                ..line(first.top, first.size, part)
            })
            .collect(),
    )
}

pub(crate) fn candidates(rows: &Rows, pixels: &Matrix<u8>, index: &LegacyFontIndex) -> Vec<Line> {
    let runs = lines(rows, pixels, index);
    let runs = if runs.is_empty() {
        runs
    } else {
        _strip_cells(&runs, pixels.width, pixels.height).unwrap_or(runs)
    };
    let mut signs = IndexMap::<(usize, i32, char), usize>::new();
    for r in &runs {
        if r.letters.len() > 1 {
            let last = r.letters.last().unwrap();
            if "+＋-－".contains(last.variant.ch) {
                *signs
                    .entry((r.size, last.origin(), last.variant.ch))
                    .or_default() += 1;
            }
        }
    }
    let mut out = vec![];
    for raw in &runs {
        let mut l = punctuation(raw.clone(), pixels, index);
        let last = l.letters.last().unwrap();
        if l.letters.len() > 1
            && signs
                .get(&(l.size, last.origin(), last.variant.ch))
                .copied()
                .unwrap_or(0)
                >= 2
            && l.top >= 0
            && l.bounds().unwrap()[3] <= pixels.height as i32
            && l.letters.iter().all(|c| c.dy == 0)
        {
            let b = band(pixels, l.top, l.top + l.size as i32);
            let prior = &l.letters[l.letters.len() - 2].hit;
            let body = mask_values(
                &b.crop([prior.left, 0, prior.right, l.size as i32]),
                &prior.shape.mask(),
            );
            let sign = mask_values(
                &b.crop([last.hit.left, 0, last.hit.right, l.size as i32]),
                &last.hit.shape.mask(),
            );
            if !body.is_empty() && !sign.is_empty() && sign.iter().all(|v| !body.contains(v)) {
                // Original multicolor repeated sign was actually removed.
                // Record its full original slot, not a new recognition rule.
                observe_removed_cell(&l, last, pixels);
                l.column_end = Some(last.origin());
                l.letters.pop();
            }
        }
        if l.letters
            .iter()
            .any(|c| c.hit.shape.clipped && ('ｦ'..='ﾝ').contains(&c.variant.ch))
        {
            l = unresolved(l, pixels);
        }
        let text = l.text();
        if text.starts_with(['「', '『'])
            && !text.ends_with(['」', '』'])
            && text.contains('　')
            && runs.iter().any(|other| {
                l.size as i32 <= other.top - l.top
                    && other.top - l.top <= 2 * l.size as i32
                    && other.text().ends_with(['」', '』'])
            })
        {
            let at = text.chars().position(|c| c == '　').unwrap();
            if at + 1 < l.letters.len() {
                let mut a = l.clone();
                a.column_end = Some(l.letters[at].origin());
                a.letters = l.letters[..at].to_vec();
                out.push(a);
                let mut b = l.clone();
                b.column_start = l.letters[at + 1].origin();
                b.letters = l.letters[at + 1..].to_vec();
                out.push(b);
                continue;
            }
        }
        out.push(l);
    }
    out
}

fn _button(mut l: Line, start: usize, stop: usize) -> Line {
    l.letters = l.letters[start..stop].to_vec();
    for j in [0, l.letters.len() - 1] {
        let c = l.letters[j].clone();
        if let Some(v) = c
            .hit
            .shape
            .variants
            .iter()
            .filter(|v| "[]".contains(v.ch))
            .min_by_key(|v| (v.advance != l.size as i32 / 2, v.face != c.variant.face))
        {
            l.letters[j] = letter(c.hit.clone(), v.clone());
        }
    }
    l.column_start = l.letters[0].origin();
    l.column_end = Some(l.letters.last().unwrap().end());
    l
}
fn _controls(mut l: Line) -> Vec<Line> {
    let text = l.text();
    let chars: Vec<_> = text.chars().collect();
    // f788's original two anchored regular-expression alternatives, with
    // their precedence and the greedy final-colon match preserved.
    let first_caption = if chars.len() > 2
        && ('一'..='鿿').contains(&chars[0])
        && ":：".contains(chars[1])
    {
        let digits = chars[2..].iter().take_while(|&&c| decimal(c)).count();
        digits > 0
            && 2 + digits < chars.len()
            && chars[2 + digits..].iter().all(|&c| {
                c.is_ascii_alphabetic() || ('ａ'..='ｚ').contains(&c) || ('Ａ'..='Ｚ').contains(&c)
            })
    } else {
        false
    };
    let caption_end = if first_caption {
        Some(2)
    } else {
        chars
            .iter()
            .enumerate()
            .rev()
            .find(|&(i, &c)| ":：".contains(c) && chars[i + 1..].iter().all(|&v| v == '★'))
            .map(|(i, _)| i + 1)
    };
    if let Some(end) = caption_end {
        l.letters.truncate(end);
        l.column_end = Some(l.letters.last().unwrap().end());
        return vec![l];
    }
    if chars.first().is_some_and(|&c| "■●◆".contains(c)) {
        if let Some(j) = (2..chars.len().saturating_sub(1)).find(|&j| {
            chars[j] == chars[0] && chars[j + 1..].iter().all(|c| ('一'..='鿿').contains(c))
        }) {
            return vec![
                _slot(l.top, l.size, l.letters[1..j].to_vec()),
                _slot(l.top, l.size, l.letters[j + 1..].to_vec()),
            ];
        }
    }
    let buttons = re_ranges(&BUTTON, &text);
    if buttons.len() >= 2
        && !buttons
            .iter()
            .any(|&(a, b)| chars[a..b].iter().any(|&c| ":：".contains(c)))
        && chars.iter().enumerate().all(|(i, c)| {
            buttons.iter().any(|&(a, b)| a <= i && i < b)
                || !('ぁ'..='ヿ').contains(c) && !('一'..='鿿').contains(c)
        })
    {
        return buttons
            .into_iter()
            .map(|(a, b)| _button(l.clone(), a, b))
            .collect();
    }
    if buttons.len() == 1 && text.starts_with('<') && text.ends_with('>') {
        let (first, last) = buttons[0];
        if first > 1 && last < chars.len() - 1 {
            let mut prefix = l.clone();
            prefix.letters = l.letters[1..first].to_vec();
            prefix.column_start = l.size as i32;
            let mut suffix = l.clone();
            suffix.letters = l.letters[last..l.letters.len() - 1].to_vec();
            suffix.column_end = Some(l.letters[l.letters.len() - 2].end());
            return vec![prefix, _button(l, first, last), suffix];
        }
    }
    if l.letters.iter().any(|c| c.variant.ch.is_ascii_alphabetic()) {
        let mut ls = vec![l.letters[0].clone()];
        for pair in l.letters.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let gap = b.origin() - a.end();
            if l.size as i32 / 3 <= gap
                && gap <= l.size as i32 / 2
                && (b.variant.ch.is_ascii_alphabetic()
                    || "「『".contains(b.variant.ch)
                    || (a.variant.ch.is_ascii_alphabetic() && b.hit.shape.anchor))
            {
                ls.push(spacer(a.end(), gap, a.variant.face, l.size, ' '));
            }
            ls.push(b.clone());
        }
        l.letters = ls;
    }
    vec![l]
}

pub(crate) fn without_art(l: &Line, pixels: &Matrix<u8>) -> Option<Line> {
    let band = band(pixels, l.top, l.top + l.size as i32);
    if band.height != l.size || l.letters.len() < 3 {
        return None;
    }
    for end in [false, true] {
        let mut letters = l.letters.clone();
        if end {
            letters.reverse();
        }
        for i in 0..letters.len() - 2 {
            let c = &letters[i];
            if c.hit.shape.anchor
                || c.hit.shape.clipped
                || decimal(c.variant.ch)
                || c.hit.shape.area == 0
            {
                break;
            }
            let nxt = &letters[i + 1];
            let (a, b) = (c.hit.left, c.hit.right);
            let patch = if end {
                band.crop([a, 0, a + l.size as i32, l.size as i32])
            } else {
                band.crop([(b - l.size as i32).max(0), 0, b, l.size as i32])
            };
            if unique(&patch.data).len() < 4 {
                break;
            }
            let mark = mask_values(&band.crop([a, 0, b, l.size as i32]), &c.hit.shape.mask());
            let neighbor = unique(
                &band
                    .crop([nxt.hit.left, 0, nxt.hit.right, l.size as i32])
                    .data,
            );
            if mark.iter().all(|v| neighbor.contains(v)) && nxt.variant.ch != '】' {
                break;
            }
            if nxt.hit.shape.anchor || decimal(nxt.variant.ch) || "【】".contains(nxt.variant.ch)
            {
                let mut part = letters[i + 1..].to_vec();
                if end {
                    part.reverse();
                }
                let mut new = l.clone();
                new.letters = part;
                return Some(new);
            }
        }
    }
    None
}

pub(crate) fn field_lines(l: &Line, pixels: &Matrix<u8>) -> Vec<Line> {
    static VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9０-９]+([一-鿿])[A-Za-z0-9０-９]+\z").unwrap());
    let band = band(pixels, l.top.max(0), l.bounds().unwrap()[3]);
    let text = l.text();
    let chars: Vec<_> = text.chars().collect();
    if pixels.height == l.size
        && text.starts_with('【')
        && chars[..chars.len() - 1].contains(&'】')
        && l.letters[0].origin() < l.size as i32
        && l.size as i32 <= l.bounds().unwrap()[0]
        && unique(&band.crop([0, 0, l.size as i32, band.height as i32]).data).len() > 3
    {
        let stop = chars.iter().position(|&c| c == '】').unwrap() + 1;
        let (left, right) = (&l.letters[stop - 1], &l.letters[stop]);
        let gap = band.crop([left.hit.right + 1, 0, right.hit.left, band.height as i32]);
        if gap.width >= l.size / 2 && rows_uniform(&gap) {
            let mut a = l.clone();
            let mut b = l.clone();
            a.letters = l.letters[..stop].to_vec();
            a.column_start = l.bounds().unwrap()[0];
            a.column_end = Some(left.hit.right + 1);
            b.letters = l.letters[stop..].to_vec();
            b.column_start = right.origin();
            return vec![a, b];
        }
    }
    let mut cuts = vec![0];
    let mut slots = HashSet::new();
    for (i, p) in l.letters.windows(2).enumerate() {
        let j = i + 1;
        let (left, right) = (&p[0], &p[1]);
        if left.end() < right.origin()
            && left.hit.shape.anchor
            && right.hit.shape.anchor
            && left.variant.advance == l.size as i32
            && right.variant.advance == l.size as i32
        {
            for cell in [left, right] {
                let (x, r) = (cell.origin(), cell.end());
                if 0 < x && x < r && r < band.width as i32 {
                    let paper = band[(0, r as usize)];
                    let rails = (0..band.height).all(|y| {
                        band[(y, (x - 1) as usize)] == paper && band[(y, r as usize)] == paper
                    });
                    if rails
                        && !band
                            .crop([x, 0, r, band.height as i32])
                            .data
                            .contains(&paper)
                    {
                        slots.insert(j - 1);
                        slots.insert(j);
                        cuts.push(j);
                        break;
                    }
                }
            }
            if cuts.last() == Some(&j) {
                continue;
            }
        }
        if right.hit.left - left.hit.right < 4 {
            continue;
        }
        let gap = band.crop([
            left.hit.right + 1,
            0,
            right.hit.left - 1,
            band.height as i32,
        ]);
        if !uniform(gap.row(0))
            && (0..gap.width).all(|x| (1..gap.height).all(|y| gap[(y, x)] == gap[(0, x)]))
        {
            let edges: HashSet<_> = (0..band.height)
                .flat_map(|y| {
                    [
                        band[(y, (left.hit.right - 1) as usize)],
                        band[(y, right.hit.left as usize)],
                    ]
                })
                .collect();
            if !gap.row(0).iter().all(|v| edges.contains(v)) {
                cuts.push(j);
            }
        }
    }
    cuts.push(l.letters.len());
    let mut out = vec![];
    for p in cuts.windows(2) {
        let (start, end) = (p[0], p[1]);
        let mut run = l.clone();
        run.letters = l.letters[start..end].to_vec();
        if cuts.len() > 2 {
            if run.letters.len() == 1 && slots.contains(&start) {
                out.push(_slot(l.top, l.size, run.letters));
                continue;
            }
            let rt = run.text();
            if let Some(v) = VALUE.captures(&rt).and_then(|c| c.get(1)) {
                let i = char_at_byte(&rt, v.start());
                let c = &run.letters[i];
                if run.letters[i - 1].end() < c.origin() && c.end() < run.letters[i + 1].origin() {
                    out.push(_slot(l.top, l.size, vec![c.clone()]));
                    continue;
                }
            }
        }
        out.extend(_controls(run));
    }
    out
}

pub(crate) fn interrupted(lines: &[Line]) -> bool {
    use std::collections::BTreeSet;
    let Some(first) = lines.first() else {
        return false;
    };
    let size = first.size;
    let tops: BTreeSet<_> = lines.iter().map(|l| l.top).collect();
    let tops: Vec<_> = tops.into_iter().collect();
    tops.len() > 1
        && tops.windows(2).all(|w| w[1] - w[0] == size as i32)
        && lines
            .iter()
            .all(|l| l.size == size && l.text().chars().any(|c| ('ぁ'..='ゖ').contains(&c)))
}

pub(crate) type TextRow = (i32, i32, String);
fn _finish(s: &str) -> bool {
    s.ends_with(['。', '！', '？'])
}
fn _quote(s: &str) -> bool {
    s.contains(['「', '」', '『', '』'])
}
fn _prose(rows: &[TextRow], group: &[usize]) -> bool {
    static PAREN_SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r".+[（(][^()（）]+[）)]$").unwrap());
    if group.len() < 2 {
        return false;
    }
    let values: Vec<_> = group.iter().map(|&i| rows[i].2.as_str()).collect();
    let markers = values.iter().filter(|s| s.starts_with(['・', '･'])).count();
    if markers == values.len() {
        return false;
    }
    if markers == 0 && values.iter().all(|s| _finish(s)) {
        let mut endings = IndexMap::<Vec<char>, usize>::new();
        for s in &values {
            let v: Vec<_> = s.chars().rev().take(4).collect();
            *endings.entry(v).or_default() += 1;
        }
        if endings.values().max().unwrap() * 2 > values.len() {
            return false;
        }
    }
    let first = values[0];
    let last = *values.last().unwrap();
    if first
        .rfind(['(', '（'])
        .is_some_and(|i| !first[i..].contains(['）', ')']))
        && last.ends_with(['）', ')'])
    {
        return true;
    }
    if first.starts_with(['「', '『']) {
        return last.ends_with(['」', '』', '？', '！', '。', '!', '?']);
    }
    if values.iter().any(|s| _quote(s)) {
        return false;
    }
    if values.iter().filter(|s| PAREN_SUFFIX.is_match(s)).count() >= 2 {
        return false;
    }
    values[..values.len() - 1]
        .iter()
        .all(|s| s.chars().count() >= 4)
        && (last.chars().count() >= 4 || _finish(last))
        && values.iter().any(|s| s.chars().count() >= 7)
        && values
            .iter()
            .any(|s| s.contains(['，', '。', '！', '？', '、', '；']))
        && (group.len() >= 3 || !_finish(first))
}
fn _sentences(rows: &[TextRow], mut group: &[usize], out: &mut Vec<Vec<usize>>) {
    if group.len() < 2 {
        return;
    }
    let values: Vec<_> = group.iter().map(|&i| rows[i].2.as_str()).collect();
    if values.iter().any(|s| s.contains(UNKNOWN))
        && values[..values.len() - 1].iter().any(|s| _finish(s))
    {
        let mut start = 0;
        while start < group.len() {
            let missing = rows[group[start]].2.contains(UNKNOWN);
            let mut end = start + 1;
            while end < group.len() && rows[group[end]].2.contains(UNKNOWN) == missing {
                end += 1;
            }
            if !missing {
                _sentences(rows, &group[start..end], out);
            }
            start = end;
        }
        return;
    }
    if values.iter().any(|s| _quote(s)) {
        let last = *values.last().unwrap();
        let term = |s: &str| _finish(s) || s.strip_suffix(['」', '』']).is_some_and(_finish);
        if _finish(last)
            && group
                .iter()
                .all(|&i| (rows[i].0 - rows[group[0]].0).abs() <= 2)
            && values[..values.len() - 1]
                .iter()
                .all(|s| s.chars().count() >= 4 && !term(s))
            && !values.iter().any(|s| s.starts_with(['・', '･']))
        {
            out.push(group.to_vec());
            return;
        }
        let mut start = 0;
        for (i, p) in values.windows(2).enumerate() {
            let end = i + 1;
            if p[0].ends_with(['」', '』']) || p[1].starts_with(['「', '『']) {
                if _prose(rows, &group[start..end]) {
                    out.push(group[start..end].to_vec());
                }
                start = end;
            }
        }
        group = &group[start..];
    }
    if !_prose(rows, group) {
        return;
    }
    if !group
        .iter()
        .any(|&i| rows[i].2.contains(['「', '『', '（', '(']))
    {
        for i in 2..group.len().saturating_sub(1) {
            if _finish(&rows[group[i - 1]].2)
                && _prose(rows, &group[..i])
                && _prose(rows, &group[i..])
            {
                out.push(group[..i].to_vec());
                group = &group[i..];
                break;
            }
        }
    }
    out.push(group.to_vec());
}

pub(crate) fn paragraphs(rows: &[TextRow]) -> Vec<Vec<usize>> {
    let mut out = vec![];
    let mut group: Vec<usize> = vec![];
    let mut delimiters: Option<(char, char, i32)> = None;
    for (i, (x, y, text)) in rows.iter().enumerate() {
        let value: String = text.nfkc().collect();
        let shared = (i > 0 && rows[i - 1].1 == *y) || rows.get(i + 1).is_some_and(|r| r.1 == *y);
        let depth = |left, right| {
            value.chars().filter(|&c| c == left).count() as i32
                - value.chars().filter(|&c| c == right).count() as i32
        };
        if let Some((left, right, mut d)) = delimiters {
            if !shared
                && *y - rows[i - 1].1 == 16
                && (*x - rows[group[0]].0).abs() <= 12
                && !text.starts_with(['・', '●', '◆', '★', '【'])
            {
                group.push(i);
                d += depth(left, right);
                if d <= 0 {
                    out.push(std::mem::take(&mut group));
                    delimiters = None;
                } else {
                    delimiters = Some((left, right, d));
                }
                continue;
            }
            if group.len() > 1 {
                out.push(std::mem::take(&mut group));
            }
            group.clear();
            delimiters = None;
        }
        if text.ends_with(['、', '､', '，']) {
            for j in i + 1..rows.len() {
                let (xx, yy, _) = &rows[j];
                if *yy - *y >= 16 {
                    break;
                }
                if *yy - *y >= 12 && (*xx - *x).abs() <= 1 {
                    out.push(vec![i, j]);
                    break;
                }
            }
        }
        if !shared {
            for (left, right) in [('(', ')'), ('【', '】')] {
                let d = depth(left, right);
                if d > 0
                    && value
                        .rfind(left)
                        .is_some_and(|at| !value[at..].contains(right))
                {
                    _sentences(rows, &group, &mut out);
                    group = vec![i];
                    delimiters = Some((left, right, d));
                    break;
                }
            }
            if delimiters.is_some() {
                continue;
            }
        }
        let eligible = !shared
            && (text.starts_with(['「', '『'])
                || !text.contains([
                    ':', '：', '→', '←', '↑', '↓', '◆', '★', '※', '【', '】', '［', '］', '[', ']',
                ]));
        if let Some(&j) = group.last() {
            let dx = *x - rows[group[0]].0;
            let open = text.starts_with(['「', '『']) && !text.contains(['」', '』']);
            if !eligible || *y - rows[j].1 != 16 || !(-1..=12).contains(&dx) || open {
                _sentences(rows, &group, &mut out);
                group.clear();
            }
        }
        if eligible {
            group.push(i);
        }
    }
    _sentences(rows, &group, &mut out);
    out
}

#[cfg(test)]
mod oracle_tests {
    use super::*;
    use serde_json::{json, Value};
    fn decode_hit(v: &Value) -> Hit {
        Hit {
            left: v["left"].as_i64().unwrap() as i32,
            right: v["right"].as_i64().unwrap() as i32,
            shape: Arc::new(serde_json::from_value(v["shape"].clone()).unwrap()),
        }
    }
    fn hit(h: &Hit) -> Value {
        json!({"left":h.left,"right":h.right,"shape":&*h.shape})
    }
    fn glyph(c: &Letter) -> Value {
        json!({"hit":hit(&c.hit),"variant":&c.variant,"dy":c.dy})
    }
    fn value(l: &Line) -> Value {
        json!({"top":l.top,"size":l.size,"letters":l.letters.iter().map(glyph).collect::<Vec<_>>(),"column_end":l.column_end,"column_start":l.column_start,"strip":l.strip,"box":l.bounds(),"text":l.text()})
    }
    fn decode_line(v: &Value) -> Line {
        Line {
            top: v["top"].as_i64().unwrap() as i32,
            size: v["size"].as_u64().unwrap() as usize,
            letters: v["letters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| Letter {
                    hit: decode_hit(&c["hit"]),
                    variant: serde_json::from_value(c["variant"].clone()).unwrap(),
                    dy: c["dy"].as_i64().unwrap() as i32,
                })
                .collect(),
            column_end: v["column_end"].as_i64().map(|n| n as i32),
            column_start: v["column_start"].as_i64().unwrap() as i32,
            strip: v["strip"].as_bool().unwrap(),
        }
    }
    fn pairs(v: &Value) -> Vec<(i32, i32)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_i64().unwrap() as i32, p[1].as_i64().unwrap() as i32))
            .collect()
    }
    fn decode_marks(v: &Value) -> Marks {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    (a[0].as_u64().unwrap() as usize, a[1].as_bool().unwrap()),
                    pairs(&a[2]),
                )
            })
            .collect()
    }
    fn decode_values(v: &Value) -> Values {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    (
                        a[0].as_u64().unwrap() as usize,
                        a[1].as_i64().unwrap() as i32,
                        serde_json::from_value(a[2].clone()).unwrap(),
                    ),
                    pairs(&a[3]),
                )
            })
            .collect()
    }
    fn inputs(row: &Value) -> Vec<Hit> {
        row["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(decode_hit)
            .collect()
    }
    fn indexed(v: &Value) -> Matrix<u8> {
        let rows = v.as_array().unwrap();
        let width = rows.first().unwrap().as_array().unwrap().len();
        Matrix::new(
            width,
            rows.len(),
            rows.iter()
                .flat_map(|row| {
                    row.as_array()
                        .unwrap()
                        .iter()
                        .map(|i| i.as_u64().unwrap() as u8)
                })
                .collect(),
        )
        .unwrap()
    }
    fn source_records() -> Vec<Value> {
        let name = std::env::var_os("WINDY_LEGACY_JOINING_ORACLE")
            .or_else(|| std::env::var_os("WINDY_LEGACY_J1_ORACLE"))
            .expect("private actual frozen Python joining oracle path");
        serde_json::from_reader::<_, Value>(std::fs::File::open(name).unwrap()).unwrap()["records"]
            .as_array()
            .unwrap()
            .clone()
    }
    #[test]
    #[ignore = "requires the private actual frozen Python natural/physical-hit oracle"]
    fn f788_actual_source_disjoint_variants_parts_and_counters_equal_the_python_oracle() {
        let records = source_records();
        let mut count = 0;
        let mut hits = 0;
        let mut indexed_sources = 0;
        let mut old_natural = 0;
        for rec in records {
            let mut map = Rows::new();
            for source in rec["rows"].as_array().unwrap() {
                let top = source["top"].as_i64().unwrap() as i32;
                let size = source["size"].as_u64().unwrap() as usize;
                map.insert((top, size), inputs(source));
            }
            let p = rec.get("pixels").map(indexed);
            if p.is_some() {
                indexed_sources += 1;
            }
            if rec["kind"] == "legacy_natural_original_crop_misaki" {
                old_natural += 1;
            }
            let mut marks = Marks::new();
            for source in rec["rows"].as_array().unwrap() {
                let k = (
                    source["top"].as_i64().unwrap() as i32,
                    source["size"].as_u64().unwrap() as usize,
                );
                let h = &map[&k];
                count += 1;
                hits += h.len();
                let info = || format!("{} {} row {k:?}", rec["kind"], rec["source_id"]);
                assert_eq!(
                    json!(_disjoint(h).iter().map(hit).collect::<Vec<_>>()),
                    source["disjoint"],
                    "disjoint {}",
                    info()
                );
                let parts = _parts(k.0, k.1, h, &map, &mut marks);
                assert_eq!(
                    json!(parts
                        .iter()
                        .map(|p| p.iter().map(hit).collect::<Vec<_>>())
                        .collect::<Vec<_>>()),
                    source["parts"],
                    "parts {}",
                    info()
                );
                let reads = parts
                    .iter()
                    .map(|a| _variants(a).iter().map(glyph).collect::<Vec<_>>())
                    .collect::<Vec<_>>();
                assert_eq!(json!(reads), source["variants"], "variants {}", info());
                if let Some(p) = p.as_ref() {
                    let counters = _counter_labels(&parts, k.0, k.1, p)
                        .map(|l| l.iter().map(value).collect::<Vec<_>>());
                    assert_eq!(
                        json!(counters),
                        source["counter"],
                        "counter labels {}",
                        info()
                    );
                }
            }
            assert_eq!(
                json!(marks
                    .iter()
                    .map(|(&(h, b), v)| json!([h, b, v]))
                    .collect::<Vec<_>>()),
                rec["marks"],
                "marks {}",
                rec["source_id"]
            );
        }
        assert!(
            count > 0 && hits > 0,
            "provide actual ordered source Hit inputs"
        );
        eprintln!(
            "actual source rows {count}, hits {hits}, native indexed inputs {indexed_sources}, independent legacy native crop reads {old_natural}"
        );
    }
    #[test]
    #[ignore = "requires the private actual original source Python trace"]
    fn f788_actual_column_label_and_stepped_match_the_original_called_functions() {
        let mut columns = 0;
        let mut steps = 0;
        for rec in source_records() {
            if let Some(calls) = rec.get("column_calls").and_then(Value::as_array) {
                for c in calls {
                    let input = decode_line(&c["input"]);
                    let values = decode_values(&c["values"]);
                    let marks = decode_marks(&c["marks"]);
                    assert_eq!(
                        value(&_column_label(input, &values, &marks)),
                        c["output"],
                        "column_label {}",
                        rec["source_id"]
                    );
                    columns += 1;
                }
            }
            if let Some(calls) = rec.get("step_calls").and_then(Value::as_array) {
                for c in calls {
                    let input = c["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(decode_line)
                        .collect();
                    assert_eq!(
                        json!(_stepped(input).iter().map(value).collect::<Vec<_>>()),
                        c["output"],
                        "stepped {}",
                        rec["source_id"]
                    );
                    steps += 1;
                }
            }
        }
        assert!(
            columns > 0 && steps > 0,
            "provide actual pixel-dependent old function call records"
        );
        eprintln!("actual old calls: column_label {columns}, stepped {steps}");
    }
    #[test]
    #[ignore = "requires actual original-index inputs and frozen Python line/candidate results"]
    fn f788_actual_original_lines_and_candidates_match_the_old_natural_pipeline() {
        let index = LegacyFontIndex::build(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules"),
        )
        .unwrap();
        let mut frames = 0;
        let mut candidates_seen = 0;
        let mut actual = 0;
        for rec in source_records() {
            let Some(raw) = rec.get("pixels") else {
                continue;
            };
            let pixels = indexed(raw);
            let mut rows = Rows::new();
            for source in rec["rows"].as_array().unwrap() {
                rows.insert(
                    (
                        source["top"].as_i64().unwrap() as i32,
                        source["size"].as_u64().unwrap() as usize,
                    ),
                    inputs(source),
                );
            }
            let a = lines(&rows, &pixels, &index);
            let b = candidates(&rows, &pixels, &index);
            assert_eq!(
                json!(a.iter().map(value).collect::<Vec<_>>()),
                rec["lines"],
                "original joining.lines {}",
                rec["source_id"]
            );
            assert_eq!(
                json!(b.iter().map(value).collect::<Vec<_>>()),
                rec["candidates"],
                "original joining.candidates {}",
                rec["source_id"]
            );
            frames += 1;
            candidates_seen += b.len();
            if rec["kind"] == "legacy_natural_original_crop_misaki" {
                actual += 1;
            }
        }
        assert!(frames > 0, "provide actual indexed source input records");
        eprintln!("actual indexed input frames {frames}, old candidate outputs {candidates_seen}, independent natural old bitmap frames {actual}");
    }
    #[test]
    #[ignore = "requires actual indexed input and original Python text-row/field-line oracle"]
    fn f788_actual_field_segments_unread_retry_and_paragraphs_match_the_old_oracle() {
        let index = LegacyFontIndex::build(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules"),
        )
        .unwrap();
        let mut frames = 0;
        let mut candidate_count = 0;
        let mut segments = 0;
        let mut row_inputs = 0;
        let mut row_groups = 0;
        let mut groups = 0;
        let mut multi_groups = 0;
        for rec in source_records() {
            if let Some(raw) = rec.get("pixels") {
                let pixels = indexed(raw);
                let records = rec["rows"].as_array().unwrap();
                let rows: Rows = records
                    .iter()
                    .map(|source| {
                        (
                            (
                                source["top"].as_i64().unwrap() as i32,
                                source["size"].as_u64().unwrap() as usize,
                            ),
                            inputs(source),
                        )
                    })
                    .collect();
                let a = candidates(&rows, &pixels, &index);
                let f: Vec<_> = a
                    .iter()
                    .map(|l| {
                        field_lines(l, &pixels)
                            .iter()
                            .map(value)
                            .collect::<Vec<_>>()
                    })
                    .collect();
                segments += f.iter().map(Vec::len).sum::<usize>();
                assert_eq!(
                    json!(f),
                    rec["field_lines"],
                    "field_lines {}",
                    rec["source_id"]
                );
                assert_eq!(
                    json!(a
                        .iter()
                        .map(|l| value(&unresolved(l.clone(), &pixels)))
                        .collect::<Vec<_>>()),
                    rec["unresolved"],
                    "unresolved {}",
                    rec["source_id"]
                );
                assert_eq!(
                    json!(a
                        .iter()
                        .map(|l| without_art(l, &pixels).as_ref().map(value))
                        .collect::<Vec<_>>()),
                    rec["without_art"],
                    "without_art {}",
                    rec["source_id"]
                );
                if !a.is_empty() {
                    assert_eq!(
                        json!(interrupted(&a)),
                        rec["interrupted"],
                        "interrupted {}",
                        rec["source_id"]
                    );
                }
                frames += 1;
                candidate_count += a.len();
            }
            if let Some(q) = rec.get("text_rows") {
                let rows: Vec<TextRow> = serde_json::from_value(q.clone()).unwrap();
                let result = paragraphs(&rows);
                assert_eq!(
                    json!(result),
                    rec["paragraphs"],
                    "paragraphs {}",
                    rec["source_id"]
                );
                row_inputs += rows.len();
                groups += result.len();
                multi_groups += result.iter().filter(|g| g.len() >= 2).count();
                row_groups += 1;
            }
        }
        assert!(
            frames > 0 && candidate_count > 0 && row_groups > 0 && groups > 0,
            "provide actual field and multi-row records"
        );
        eprintln!("old field line inputs {frames} frames, {candidate_count} candidates, {segments} field-line output segments; original paragraph function {row_groups} ordered groups of input, {row_inputs} input rows, {groups} yielded, {multi_groups} multi-row");
    }
    #[test]
    #[ignore = "requires explicit original Python positional field-line input records"]
    fn f788_supplied_field_line_inputs_match_original_control_and_art_split() {
        let mut count = 0;
        let mut split_count = 0;
        let mut art_count = 0;
        for rec in source_records() {
            let Some(raw) = rec.get("field_pixels") else {
                continue;
            };
            let pixels = indexed(raw);
            for case in rec["field_inputs"].as_array().unwrap() {
                let input = decode_line(&case["input"]);
                let actual = field_lines(&input, &pixels);
                let art = without_art(&input, &pixels);
                assert_eq!(
                    json!(actual.iter().map(value).collect::<Vec<_>>()),
                    case["output"],
                    "field inputs {}",
                    rec["source_id"]
                );
                assert_eq!(
                    json!(art.as_ref().map(value)),
                    case["without_art"],
                    "without_art inputs {}",
                    rec["source_id"]
                );
                count += 1;
                split_count += usize::from(actual.len() > 1);
                art_count += usize::from(art.is_some());
            }
        }
        assert!(
            count > 0 && split_count > 0 && art_count > 0,
            "provide explicit field inputs exercising original split and edge-art branches"
        );
        eprintln!("explicit same-input field cases {count}, multi-field splits {split_count}, edge-art retries {art_count}");
    }
}
