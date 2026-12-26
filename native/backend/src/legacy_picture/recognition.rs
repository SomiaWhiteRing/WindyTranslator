//! Direct transcription of f788 recognition.py. Reading proposals and
//! their original order are independent of native writable certification.
use super::{
    background::{self, ExposedBand},
    bitmap::cast_shadow,
    font::{is_japanese, LegacyFontIndex},
    joining,
    types::*,
};
use indexmap::IndexMap;
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};
use unicode_general_category::{get_general_category as category, GeneralCategory as Gc};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone)]
pub(crate) struct PendingField {
    pub line: Line,
    pub bounds: Bounds,
    pub ink: Matrix<bool>,
    pub band: ExposedBand,
}
fn nz(m: &Matrix<bool>) -> Vec<(usize, usize)> {
    m.coords().filter(|&p| m[p]).collect()
}
fn count(m: &Matrix<bool>) -> usize {
    m.data.iter().filter(|&&v| v).count()
}
fn all_equal<T: PartialEq>(v: &[T]) -> bool {
    v.windows(2).all(|p| p[0] == p[1])
}
fn unique(v: impl IntoIterator<Item = u8>) -> BTreeSet<u8> {
    v.into_iter().collect()
}
fn selected(tile: &Matrix<u8>, mask: &Matrix<bool>, yes: bool) -> Vec<u8> {
    assert_eq!(
        (tile.width, tile.height),
        (mask.width, mask.height),
        "original NumPy mask shape"
    );
    tile.data
        .iter()
        .zip(&mask.data)
        .filter_map(|(&v, &m)| (m == yes).then_some(v))
        .collect()
}
fn column<T: Copy>(m: &Matrix<T>, x: usize) -> Vec<T> {
    (0..m.height).map(|y| m[(y, x)]).collect()
}
fn end_bound(l: &Line) -> bool {
    l.column_end.is_some_and(|v| v != 0)
}
fn alpha(c: char) -> bool {
    matches!(
        category(c),
        Gc::UppercaseLetter
            | Gc::LowercaseLetter
            | Gc::TitlecaseLetter
            | Gc::ModifierLetter
            | Gc::OtherLetter
    )
}
fn alnum(c: char) -> bool {
    alpha(c) || c.is_numeric()
}
fn digit(c: char) -> bool {
    category(c) == Gc::DecimalNumber
        || matches!(c,'\u{00b2}'|'\u{00b3}'|'\u{00b9}'|'\u{1369}'..='\u{1371}'|'\u{19da}'|'\u{2070}'|'\u{2074}'..='\u{2079}'|'\u{2080}'..='\u{2089}'|'\u{2460}'..='\u{2468}'|'\u{2474}'..='\u{247c}'|'\u{2488}'..='\u{2490}'|'\u{24ea}'|'\u{24f5}'..='\u{24fd}'|'\u{24ff}'|'\u{2776}'..='\u{277e}'|'\u{2780}'..='\u{2788}'|'\u{278a}'..='\u{2792}'|'\u{10a40}'..='\u{10a43}'|'\u{10e60}'..='\u{10e68}'|'\u{11052}'..='\u{1105a}'|'\u{1f100}'..='\u{1f10a}')
}
fn kana_in(s: &str) -> bool {
    s.chars().any(|c| ('ぁ'..='ヺ').contains(&c))
}
// recognition.py:45. The first exclusion is Python \W* repeated halfwidth
// kana \W*: the repeated letter is the only word-character run.
pub(crate) fn substantial(line: &Line) -> bool {
    let text = line.text();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() == 1 {
        return line.letters[0].hit.shape.anchor && is_japanese(chars[0]);
    }
    let word = |c: char| alnum(c) || c == '_';
    let core = chars
        .iter()
        .copied()
        .skip_while(|&c| !word(c))
        .collect::<Vec<_>>();
    let n = core.iter().take_while(|&&c| word(c)).count();
    if n >= 2
        && ('ｦ'..='ﾝ').contains(&core[0])
        && core[..n].iter().all(|&c| c == core[0])
        && !core[n..].iter().copied().any(word)
    {
        return false;
    }
    static LATIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z .-]+$").unwrap());
    if line.column_start != 0 && end_bound(line) && LATIN.is_match(&text) {
        return true;
    }
    if chars.iter().filter(|&&c| is_japanese(c)).count() < 2 {
        static LABEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z .\-]+ [一-鿿]$").unwrap());
        static SHORT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"^(?:[ァ-ヺ]ー|【[一-鿿]】|『[一-鿿]』|[一-鿿][α-ω:：]|[?？]+[:：][ぁ-ヺ一-鿿])$",
            )
            .unwrap()
        });
        return line.letters.iter().any(|c| c.hit.shape.anchor)
            && (chars.iter().copied().any(digit)
                || LABEL.is_match(&text.nfkc().collect::<String>())
                || SHORT.is_match(&text));
    }
    text.trim_end_matches(['。', '！', '？']).chars().count() == 2
        || line
            .letters
            .iter()
            .filter(|c| c.hit.shape.area >= line.size && alnum(c.variant.ch))
            .count()
            >= 2
}
// recognition.py:68
pub(crate) fn in_column(proof: &ProvedRow, rows: &[ProvedRow]) -> bool {
    let [x, y, _, _] = proof.bounds;
    let size = proof.line.size as i32;
    let col: Vec<_> = rows
        .iter()
        .filter(|q| {
            (q.bounds[0] - x).abs() <= 2
                && q.line.size == proof.line.size
                && q.plate.shade == proof.plate.shade
        })
        .map(|q| (q.bounds[1], q.line.letters.len()))
        .collect();
    for i in 0..col.len().saturating_sub(2) {
        let first = col[i].0;
        let pitch = col[i + 1].0 - first;
        if first > y || pitch < size || 2 * pitch > 3 * size {
            continue;
        }
        for j in i + 2..col.len() {
            if (col[j].0 - first - (j - i) as i32 * pitch).abs() > 1 {
                break;
            }
            if col[j].0 >= y && col[i..=j].iter().any(|&(_, n)| n > 1) {
                return true;
            }
        }
    }
    false
}
// recognition.py:91, stable Python dict iteration.
pub(crate) fn vertical_runs(
    proofs: &[ProvedRow],
    pixels: &Matrix<u8>,
) -> IndexMap<Bounds, Vec<usize>> {
    let mut ends = IndexMap::<((usize, u8, u8), i32, i32), Vec<usize>>::new();
    for (i, p) in proofs.iter().enumerate() {
        let [x, y, r, b] = p.bounds;
        let l = &p.line;
        let a = &p.plate;
        let size = l.size as i32;
        if l.letters.len() != 1
            || end_bound(l)
            || a.shade.is_none()
            || a.source_only
            || !a.protected.is_empty()
            || a.outline != 0
            || r - x != size
            || b - y != size
            || !all_equal(&a.pixels.data)
            || a.pixels.data.is_empty()
        {
            continue;
        }
        let paper = a.pixels.data[0];
        if (x != 0
            && pixels
                .crop([x - 1, y, x, b])
                .data
                .iter()
                .any(|&v| v != paper))
            || (r < pixels.width as i32
                && pixels
                    .crop([r, y, r + 1, b])
                    .data
                    .iter()
                    .any(|&v| v != paper))
        {
            continue;
        }
        let key = (l.size, paper, a.shade.unwrap());
        let mut run = vec![];
        for (pitch, dx) in [(size, 0), (16, 0), (16, -1), (16, 1)] {
            let prev = (key, x + dx, y - pitch);
            if let Some(seq) = ends.get(&prev) {
                let f = &proofs[seq[0]];
                if (f.bounds[0] - x).abs() <= 1
                    && y - f.bounds[1] == pitch * seq.len() as i32
                    && pixels
                        .crop([(x - 1).max(0), y - pitch + size, r + 1, y])
                        .data
                        .iter()
                        .all(|&v| v == paper)
                {
                    run = ends.shift_remove(&prev).unwrap();
                    break;
                }
            }
        }
        run.push(i);
        ends.insert((key, x, y), run);
    }
    let mut out = IndexMap::new();
    for run in ends.into_values() {
        if run.len() > 1
            && (proofs[run[0]].bounds[3] == proofs[run[1]].bounds[1]
                || run.len() >= 3 && run.iter().any(|&i| kana_in(&proofs[i].line.text())))
        {
            for &i in &run {
                out.insert(proofs[i].bounds, run.clone());
            }
        }
    }
    out
}
// recognition.py:121
pub(crate) fn short_label(p: &ProvedRow, rows: &[ProvedRow], pixels: &Matrix<u8>) -> bool {
    let l = &p.line;
    let a = &p.plate;
    let [x, y, r, b] = p.bounds;
    let size = l.size as i32;
    let w = pixels.width as i32;
    if (l.column_start != 0 && end_bound(l)) || (l.letters.len() > 1 && substantial(l)) {
        return true;
    }
    if l.letters.len() == 1
        && !l
            .text()
            .chars()
            .next()
            .is_some_and(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
    {
        return false;
    }
    if in_column(p, rows) {
        return true;
    }
    if a.shade.is_none() || !all_equal(&a.pixels.data) || a.pixels.data.is_empty() {
        return false;
    }
    let paper = a.pixels.data[0];
    let strip = rows.len() == 1
        && pixels.height
            <= if a.outline != 0 {
                3 * l.size
            } else {
                2 * l.size
            };
    let pair = rows.len() == 2
        && rows.iter().any(|q| {
            let [qx, qy, qr, _] = q.bounds;
            let o = &q.line;
            o.size == l.size
                && q.plate.shade == a.shade
                && q.plate.pixels.data.iter().all(|&v| v == paper)
                && ((o.letters.len() > 1 && qx == x && (size..=2 * size).contains(&(qy - y).abs()))
                    || (pixels.height == l.size
                        && o.letters.len() == 1
                        && qx != x
                        && (x + qr - w).abs() <= 1
                        && (qx - x).abs() * 2 == w))
        });
    if (strip || pair)
        && pixels.data.iter().filter(|&&v| v != paper).count()
            == rows
                .iter()
                .map(|q| count(&q.ink) + count(&q.plate.shadow))
                .sum::<usize>()
    {
        return true;
    }
    let band = pixels.crop([0, y, w, b]);
    if l.letters.len() > 1 {
        return icon_edge(&band, x, l.size, &p.ink, r);
    }
    if rows.iter().any(|q| {
        q.line.column_start != 0
            && end_bound(&q.line)
            && q.line.letters.len() == 1
            && q.line.size == l.size
            && (q.bounds[1] - y).abs() == 16
            && (q.bounds[0] - x).abs() <= size / 2
    }) {
        return true;
    }
    let rails: Vec<i32> = (0..band.width)
        .filter(|&x| {
            let c = column(&band, x);
            !c.is_empty() && all_equal(&c) && c[0] != paper
        })
        .map(|x| x as i32)
        .collect();
    if let (Some(a0), Some(b0)) = (rails.first(), rails.last()) {
        if *a0 < x && *b0 >= r {
            let left = rails.iter().copied().filter(|&v| v < x).last().unwrap() + 1;
            let right = rails.iter().copied().find(|&v| v >= r).unwrap();
            return (left + right - x - r).abs() <= 2
                && band
                    .crop([left, 0, right, band.height as i32])
                    .data
                    .iter()
                    .filter(|&&v| v != paper)
                    .count()
                    == count(&p.ink) + count(&a.shadow);
        }
    }
    false
}
// recognition.py:228–294
pub(crate) fn balanced(text: &str, quotes: bool) -> bool {
    let s = text.nfkc().collect::<String>();
    let mut pairs = vec![('(', ')'), ('【', '】'), ('[', ']')];
    if quotes {
        pairs.extend([('「', '」'), ('『', '』')]);
    }
    pairs
        .iter()
        .all(|&(a, b)| s.matches(a).count() == s.matches(b).count())
}
fn empty_tail(p: &ProvedRow, pixels: &Matrix<u8>) -> bool {
    let [_, y, r, b] = p.bounds;
    let tail = pixels.crop([r, y, r + p.line.size as i32, b]);
    tail.width == p.line.size
        && tail.height == p.plate.pixels.height
        && tail
            .coords()
            .all(|(y, x)| tail[(y, x)] == p.plate.pixels[(y, p.plate.pixels.width - 1)])
}
pub(crate) fn panel(p: &ProvedRow, pixels: &Matrix<u8>, continuation: bool) -> Option<(i32, i32)> {
    let [x, y, r, b] = p.bounds;
    let a = &p.plate;
    if !a.protected.is_empty()
        || a.pixels.width == 0
        || (0..a.pixels.height).any(|y| !all_equal(a.pixels.row(y)))
        || x == 0
        || r == pixels.width as i32
    {
        return None;
    }
    let band = pixels.crop([0, y, pixels.width as i32, b]);
    let occupied = |x: usize, y: usize| band[(y, x)] != a.pixels[(y, 0)];
    let left = (0..x as usize)
        .rev()
        .find(|&x| (0..band.height).any(|y| occupied(x, y)))?;
    let right = (r as usize..band.width).find(|&x| (0..band.height).any(|y| occupied(x, y)))?;
    ((0..band.height).all(|y| occupied(right, y))
        && (continuation || (0..band.height).all(|y| occupied(left, y))))
    .then_some((left as i32 + 1, right as i32))
}
pub(crate) fn complete(p: &ProvedRow, pixels: &Matrix<u8>) -> bool {
    let l = &p.line;
    let [x, _, r, b] = p.bounds;
    let t = l.text();
    if l.strip || balanced(&t, true) {
        return true;
    }
    if balanced(&(t.clone() + ")"), true) {
        if let Some((left, end)) = panel(p, pixels, false) {
            if end - r < l.size as i32 && (left + end - x - r).abs() <= 2 {
                return true;
            }
        }
    }
    if r == pixels.width as i32
        && l.letters.last().is_some_and(|c| c.end() > r)
        && t.contains('[')
        && balanced(&(t.clone() + "]"), true)
    {
        return true;
    }
    if !t.starts_with(['「', '【']) || !balanced(&t[t.chars().next().unwrap().len_utf8()..], true)
    {
        return false;
    }
    if t.starts_with('【') {
        return empty_tail(p, pixels);
    }
    let below = pixels.crop([x, b, r, b + l.size as i32]);
    below.height == l.size
        && empty_tail(p, pixels)
        && (0..below.height).all(|y| all_equal(below.row(y)))
}
// Original assignment (not Boolean union) preserves overlapping cell order.
pub(crate) fn ink(line: &Line, bounds: Bounds) -> Option<Matrix<bool>> {
    let [x, y, r, b] = bounds;
    if b < y || r < x {
        return None;
    }
    let mut out = Matrix::filled((r - x) as usize, (b - y) as usize, false);
    for c in &line.letters {
        let m = c.hit.shape.mask();
        let offset = line.top - y + c.dy;
        let lo = 0.max(-offset);
        let hi = (m.height as i32).min(out.height as i32 - offset);
        for (yy, xx) in m.coords() {
            if m[(yy, xx)] && ((yy as i32) < lo || yy as i32 >= hi) {
                return None;
            }
        }
        if hi < lo {
            continue;
        }
        let (a, z) = py_slice(c.hit.left - x, c.hit.right - x, out.width);
        if z - a != m.width {
            return None;
        }
        if offset + lo < 0 || offset + hi > out.height as i32 {
            return None;
        }
        for yy in lo..hi {
            for xx in 0..m.width {
                out[((offset + yy) as usize, a + xx)] = m[(yy as usize, xx)];
            }
        }
    }
    Some(out)
}
// recognition.py:295–330
pub(crate) fn crosses_baseline(l: &Line, pixels: &Matrix<u8>) -> bool {
    let size = l.size;
    for c in &l.letters {
        let h = &c.hit;
        if h.shape.anchor || h.shape.area < size.saturating_sub(1) || h.shape.area > size {
            continue;
        }
        let p = nz(&h.shape.mask());
        if p.len() < 2 {
            continue;
        }
        let dx: Vec<_> = p
            .windows(2)
            .map(|v| v[1].1 as i32 - v[0].1 as i32)
            .collect();
        if !p.windows(2).all(|v| v[1].0 == v[0].0 + 1) || !all_equal(&dx) {
            continue;
        }
        let pos = |i: usize| (p[i].0 as i32 + l.top + c.dy, p[i].1 as i32 + h.left);
        for (i, j) in [(0, 1), (p.len() - 1, p.len() - 2)] {
            let (y, x) = pos(i);
            let (yy, xx) = pos(j);
            let (py, px) = (2 * y - yy, 2 * x - xx);
            if (0..pixels.height as i32).contains(&py)
                && (0..pixels.width as i32).contains(&px)
                && (0..pixels.height as i32).contains(&y)
                && (0..pixels.width as i32).contains(&x)
                && pixels[(py as usize, px as usize)] == pixels[(y as usize, x as usize)]
            {
                return true;
            }
        }
    }
    false
}
pub(crate) fn adjacent(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    ink: &Matrix<bool>,
    size: usize,
    protected: i32,
    column_end: Option<i32>,
) -> bool {
    let [x, y, r, b] = bounds;
    let w = pixels.width as i32;
    let tile = pixels.crop(bounds);
    let mut active = vec![[false; 256]; ink.height];
    for (a, z) in nz(ink) {
        active[a][tile[(a, z)] as usize] = true;
    }
    let paper = unique(selected(&tile, ink, false));
    let stop = column_end
        .filter(|&v| v != 0)
        .unwrap_or(w)
        .min(r + size as i32 / 2);
    let left = pixels.crop([protected.max(x - size as i32 / 2), y, x, b]);
    let right = pixels.crop([r, y, stop, b]);
    for (side, reverse) in [(left, true), (right, false)] {
        let mut n = 0;
        for i in 0..side.width {
            let xx = if reverse { side.width - 1 - i } else { i };
            let col = column(&side, xx);
            if !col.iter().any(|v| paper.contains(v)) {
                break;
            }
            n += col
                .iter()
                .enumerate()
                .filter(|&(y, &v)| active[y][v as usize])
                .count();
        }
        if n >= 2 {
            return true;
        }
    }
    false
}
// recognition.py:333–394.
pub(crate) fn icon_edge(
    band: &Matrix<u8>,
    x: i32,
    size: usize,
    ink: &Matrix<bool>,
    right: i32,
) -> bool {
    let s = size as i32;
    if x < s || band.height != size || count(ink) == 0 {
        return false;
    }
    let tile = band.crop([x, 0, right, s]);
    let cast = cast_shadow(ink);
    let paper: Vec<_> = tile
        .coords()
        .filter(|&p| !ink[p] && !cast[p])
        .map(|p| tile[p])
        .collect();
    if paper.is_empty() || !all_equal(&paper) {
        return false;
    }
    let bg = paper[0];
    let shades: Vec<_> = tile
        .coords()
        .filter(|&p| cast[p] && tile[p] != bg)
        .map(|p| tile[p])
        .collect();
    let mut neighbour = band.crop([x - s, 0, x, s]);
    let col_rails = |a: &Matrix<u8>| {
        (0..a.width)
            .filter(|&x| {
                let c = column(a, x);
                all_equal(&c) && !c.is_empty() && c[0] != bg
            })
            .collect::<Vec<_>>()
    };
    let to_mask = |a: &Matrix<u8>, f: &dyn Fn(u8) -> bool| Matrix {
        width: a.width,
        height: a.height,
        data: a.data.iter().map(|&v| f(v)).collect::<Vec<_>>(),
    };
    let mask_box = |m: &Matrix<bool>| -> Option<Bounds> {
        let pts = nz(m);
        Some([
            pts.iter().map(|p| p.1).min()? as i32,
            pts.iter().map(|p| p.0).min()? as i32,
            pts.iter().map(|p| p.1).max()? as i32 + 1,
            pts.iter().map(|p| p.0).max()? as i32 + 1,
        ])
    };
    if shades.is_empty() {
        neighbour = band.crop([(x - s * 3 / 2).max(0), 0, x, s]);
        let rails = col_rails(&neighbour);
        let gutter = neighbour.crop([
            rails.last().map_or(0, |&v| v as i32 + 1),
            0,
            neighbour.width as i32,
            s,
        ]);
        let mark = to_mask(&gutter, &|v| v != bg);
        let Some(bounds) = mask_box(&mark) else {
            return false;
        };
        if bounds[0] == 0
            || bounds[2] == gutter.width as i32
            || !all_equal(&selected(&gutter, &mark, true))
        {
            return false;
        }
        let cursor = mark.crop(bounds);
        let h = cursor.height;
        let w = cursor.width;
        let head = h / 2 + 1;
        if h % 2 == 0 || head < 3 || head > w || w > size {
            return false;
        }
        if (0..h)
            .any(|y| (0..head).any(|z| cursor[(y, w - head + z)] != (y.abs_diff(h / 2) + z < head)))
        {
            return false;
        }
        if w == head {
            return !rails.is_empty();
        }
        let shaft = column(&cursor, 0).iter().filter(|&&v| v).count();
        return (0..h)
            .all(|y| (0..w - head).all(|z| cursor[(y, z)] == (y.abs_diff(h / 2) <= shaft / 2)));
    }
    if !all_equal(&shades) {
        return false;
    }
    let shade = shades[0];
    let pen = unique(selected(&tile, ink, true));
    let colors = unique(tile.data.iter().copied());
    let foreign = to_mask(&neighbour, &|v| !colors.contains(&v));
    let quarter = (size + 3) / 4;
    let foreign_tail = foreign
        .coords()
        .any(|(y, z)| z >= size - quarter && foreign[(y, z)]);
    if foreign_tail && unique(selected(&neighbour, &foreign, true)).len() > 2 {
        let last = nz(&foreign).iter().map(|p| p.1).max().unwrap();
        if neighbour
            .coords()
            .all(|p| p.1 <= last || !pen.contains(&neighbour[p]))
            && tile.coords().all(|p| (tile[p] == shade) == cast[p])
            && shade != bg
        {
            return true;
        }
    }
    let stop = (s - 1).max(x - 3);
    for end in ((stop + 1)..=x).rev() {
        if end < x && column(band, end as usize).iter().any(|&v| v != bg) {
            break;
        }
        let icon = band.crop([end - s, 0, end, s]);
        let body = to_mask(&icon, &|v| v != bg && v != shade);
        let Some(bounds) = mask_box(&body) else {
            continue;
        };
        let colors = selected(&icon, &body, true);
        if end == s && !icon.data.contains(&shade) && colors.iter().any(|v| !pen.contains(v)) {
            return true;
        }
        let mark = body.crop(bounds);
        if count(&mark) * 3 >= mark.len()
            && mark
                .coords()
                .all(|(y, z)| mark[(y, z)] == mark[(y, mark.width - 1 - z)])
            && (cast_shadow(&body) == to_mask(&icon, &|v| v == shade)
                || (end == s && unique(colors).len() > 2))
        {
            return true;
        }
    }
    false
}
// recognition.py:397
pub(crate) fn include_sprites(
    tile: &Matrix<u8>,
    ink: &mut Matrix<bool>,
    cells: &[(i32, i32)],
) -> bool {
    let pen = unique(selected(tile, ink, true));
    if pen.len() == 1 {
        let p = *pen.iter().next().unwrap();
        let body = Matrix {
            width: tile.width,
            height: tile.height,
            data: tile.data.iter().map(|&v| v == p).collect(),
        };
        let cast = cast_shadow(&body);
        let paper: Vec<_> = tile
            .coords()
            .filter(|&q| !body[q] && !cast[q])
            .map(|q| tile[q])
            .collect();
        let shade = selected(tile, &cast, true);
        if count(&cast) > 0
            && !paper.is_empty()
            && all_equal(&paper)
            && all_equal(&shade)
            && paper[0] != shade[0]
            && cells
                .iter()
                .all(|&(x, w)| count(&body.crop([x, 0, x + w, tile.height as i32])) > 0)
        {
            for &(x, w) in cells {
                let (a, b) = py_slice(x, x + w, tile.width);
                for y in 0..tile.height {
                    for z in a..b {
                        ink[(y, z)] = body[(y, z)];
                    }
                }
            }
            return true;
        }
    }
    let mut free = ink.clone();
    for v in &mut free.data {
        *v = !*v;
    }
    for &(x, w) in cells {
        let (a, b) = py_slice(x, x + w, tile.width);
        for y in 0..tile.height {
            for z in a..b {
                free[(y, z)] = false;
            }
        }
    }
    let paper = unique(selected(tile, &free, true));
    if paper.len() != 1 {
        return false;
    }
    let bg = *paper.iter().next().unwrap();
    for &(x, w) in cells {
        let (a, b) = py_slice(x, x + w, tile.width);
        let patch = tile.crop([x, 0, x + w, tile.height as i32]);
        if !patch.data.contains(&bg)
            || patch
                .data
                .iter()
                .filter(|&&v| v != bg)
                .all(|v| pen.contains(v))
        {
            return false;
        }
        for y in 0..tile.height {
            for z in a..b {
                ink[(y, z)] = tile[(y, z)] != bg;
            }
        }
    }
    true
}

// recognition.py:598–634. Original incomplete initial is measured using the
// actual font index, preserving the originally observed shadow and prefix.
pub(crate) fn clipped_initial(
    line: &Line,
    pixels: &Matrix<u8>,
    alpha: &[bool; 256],
    index: &LegacyFontIndex,
) -> Option<ProvedRow> {
    let size = line.size as i32;
    let first = line.letters.first()?;
    let last = line.letters.last()?;
    let offset = first.origin() - size;
    let face = first.variant.face;
    if line.top != 0
        || pixels.height != line.size
        || (offset < size && offset != -1)
        || !matches!(face, 2 | 4)
        || line.letters.len() < 2
        || last.end() > pixels.width as i32
        || line.letters.iter().enumerate().any(|(i, c)| {
            c.origin() != offset + (i as i32 + 1) * size
                || c.variant.face != face
                || c.variant.advance != size
        })
    {
        return None;
    }
    let start = offset.max(0);
    let width = first.origin() - start;
    let bounds = [start, 0, last.end(), size];
    let tile = pixels.crop(bounds);
    let mut mask = ink(line, bounds)?;
    let mut shadow = cast_shadow(&mask);
    let shades = selected(&tile, &shadow, true);
    let paper: Vec<_> = tile
        .coords()
        .filter(|&(y, x)| x >= width as usize && !mask[(y, x)] && !shadow[(y, x)])
        .map(|p| tile[p])
        .collect();
    if paper.is_empty()
        || !all_equal(&paper)
        || shades.is_empty()
        || !all_equal(&shades)
        || paper[0] == shades[0]
    {
        return None;
    }
    let first = tile.crop([0, 0, width, size]);
    let mut key = vec![];
    let pen = unique(selected(&tile, &mask, true));
    for p in first.coords() {
        let value = first[p];
        let v = value != paper[0] && value != shades[0];
        if v && !pen.contains(&value) {
            return None;
        }
        shadow[p] = value == shades[0];
        key.push(u8::from(v) + 2 * u8::from(shadow[p]));
        mask[p] = v;
    }
    let ch = index.initials.get(&(face, key)).copied().flatten()?;
    if selected(&tile, &mask, true)
        .iter()
        .any(|&v| v == paper[0] || v == shades[0] || alpha[v as usize])
    {
        return None;
    }
    let mut l = line.clone();
    l.letters
        .insert(0, joining::spacer(start, width, face, l.size, ch));
    Some(ProvedRow {
        line: l,
        bounds,
        ink: mask,
        plate: Plate::new(
            Matrix::filled(tile.width, tile.height, paper[0]),
            Some(shades[0]),
            shadow,
            0,
        ),
    })
}
// Python re.match with the two original lookaheads evaluated explicitly.
pub(crate) fn without_prefix(original: &Line, pixels: &Matrix<u8>) -> (Line, i32) {
    let mut line = original.clone();
    let text = line.text();
    let chars: Vec<_> = text.chars().collect();
    let mut protected = line.column_start.max(0);
    if chars.is_empty() {
        return (line, protected);
    }
    let mut prefix = chars.iter().take_while(|&&c| "◆●■←→↑↓".contains(c)).count();
    if prefix == 0 {
        let latin = |c: char| {
            c.is_ascii_alphabetic() || ('Ａ'..='Ｚ').contains(&c) || ('ａ'..='ｚ').contains(&c)
        };
        let n = chars.iter().take(6).take_while(|&&c| latin(c)).count();
        if n > 0
            && n < chars.len()
            && ((matches!(chars[n], ':' | '：')
                && !chars
                    .get(n + 1)
                    .is_some_and(|c| category(*c) == Gc::DecimalNumber))
                || (matches!(chars[n], '+' | '＋')
                    && chars.get(n + 1).is_some_and(|c| "←↑→↓".contains(*c))))
        {
            prefix = n + 1;
        }
    }
    if line.letters.len() > 1
        && text.starts_with([':', '：'])
        && line.bounds().unwrap()[0] > line.size as i32
    {
        protected = protected.max(line.letters[0].hit.right);
        line.letters.remove(0);
    } else if prefix > 0 {
        protected = protected.max(line.letters[prefix - 1].hit.right);
        line.letters.drain(..prefix);
    } else if pixels.height == line.size
        && line.letters.len() > 1
        && matches!(
            category(chars[0]),
            Gc::ConnectorPunctuation
                | Gc::DashPunctuation
                | Gc::OpenPunctuation
                | Gc::ClosePunctuation
                | Gc::InitialPunctuation
                | Gc::FinalPunctuation
                | Gc::OtherPunctuation
        )
        && line.letters[0].origin() >= line.size as i32 / 2
        && line.letters[0].hit.right <= line.size as i32
        && (line.size as i32) < line.letters[1].origin()
        && all_equal(
            &pixels
                .crop([
                    line.size as i32,
                    0,
                    line.letters[1].origin(),
                    pixels.height as i32,
                ])
                .data,
        )
        && unique(
            pixels
                .crop([0, 0, line.size as i32, pixels.height as i32])
                .data,
        )
        .len()
            > 3
    {
        protected = line.size as i32;
        line.letters.remove(0);
    } else if text.starts_with(['・', '･']) && line.letters.len() > 1 {
        let mark = &line.letters[0];
        let next = &line.letters[1];
        if !mark.hit.shape.variants.iter().any(|v| {
            matches!(v.ch, '・' | '･')
                && mark.hit.left - v.bearing + v.advance + i32::from(v.bold) == next.origin()
        }) && mark.end() != next.origin()
        {
            protected = mark.hit.right;
            line.letters.remove(0);
        }
    }
    (line, protected)
}
// Original three outline proposals, occupied ordering, and fallback order.
pub(crate) fn prove_line(
    original: &Line,
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    occupied: &[Bounds],
    alpha: &[bool; 256],
    mut pending: Option<&mut Vec<PendingField>>,
    tables: Option<&SystemTables>,
) -> Option<ProvedRow> {
    let (mut line, protected) = without_prefix(original, pixels);
    if !substantial(&line) || crosses_baseline(&line, pixels) {
        return None;
    }
    let h = pixels.height as i32;
    let w = pixels.width as i32;
    let [l, top, r, end] = line.bounds()?;
    let (first, last) = (line.letters.first()?, line.letters.last()?);
    let band = pixels.crop([0, top.max(0), w, end]);
    let mut left = protected.max(first.origin());
    let limit = line.column_end.filter(|&v| v != 0).unwrap_or(w).min(w);
    let mut right = limit.min((r + 1).max(last.end()));
    let text = line.text();
    if line.column_start != 0 && text.starts_with('【') && text.ends_with('】') {
        if right > r + 1 && !all_equal(&band.crop([r + 1, 0, right, band.height as i32]).data) {
            right = r + 1;
        }
        line.column_end = Some(right);
    }
    for col in (left..l).rev() {
        let a = column(&band, col as usize);
        let b = column(&band, col as usize + 1);
        if !a.iter().any(|v| b.contains(v)) {
            left = col + 1;
            break;
        }
    }
    for col in r..right {
        let a = column(&band, col as usize);
        let b = band.crop([l.max(col - 2), 0, col, band.height as i32]);
        if !a.iter().any(|v| b.data.contains(v)) {
            right = col;
            break;
        }
    }
    let cells: Vec<_> = line
        .letters
        .iter()
        .filter(|c| c.variant.ch == '\u{fffc}')
        .map(|c| (c.origin() - left, c.variant.advance))
        .collect();
    let outlines: &[usize] = if cells.is_empty() { &[2, 1, 0] } else { &[0] };
    for &outline in outlines {
        let edge = outline as i32;
        let bounds = if outline > 0 {
            [
                protected.max(l - edge),
                0.max(top - edge),
                limit.min(r + edge),
                h.min(end + edge - 1),
            ]
        } else {
            [left, 0.max(top), right, h.min(end)]
        };
        let [x, y, stop, bottom] = bounds;
        if bottom - y < 8
            || occupied
                .iter()
                .any(|&[ll, tt, rr, bb]| x < rr && ll < stop && y < bb && tt < bottom)
        {
            continue;
        }
        let Some(mut mask) = ink(&line, bounds) else {
            continue;
        };
        let tile = pixels.crop(bounds);
        if (tile.height, tile.width) != (mask.height, mask.width) {
            continue;
        }
        if selected(&tile, &mask, true)
            .iter()
            .any(|&v| alpha[v as usize])
        {
            continue;
        }
        if adjacent(pixels, bounds, &mask, line.size, protected, line.column_end)
            && (outline != 0
                || !icon_edge(&pixels.crop([0, y, w, bottom]), x, line.size, &mask, stop)
                || adjacent(pixels, bounds, &mask, line.size, x, line.column_end))
        {
            continue;
        }
        if !cells.is_empty()
            && (tile.height != line.size || !include_sprites(&tile, &mut mask, &cells))
        {
            return None;
        }
        let mut plate =
            background::prove_background(pixels, bounds, &mask, palette, outline, tables);
        #[cfg(test)]
        super::stage_oracle::plate(bounds, &mask, outline, plate.as_ref());
        let pen = selected(&tile, &mask, true);
        if plate.is_none() && outline == 0 && cells.is_empty() && !pen.is_empty() && all_equal(&pen)
        {
            let all_pen = Matrix {
                width: tile.width,
                height: tile.height,
                data: tile.data.iter().map(|&v| v == pen[0]).collect(),
            };
            let extra: Vec<_> = all_pen
                .coords()
                .filter(|&p| all_pen[p] && !mask[p])
                .collect();
            if let (Some(&(y0, x0)), Some(&(y1, _))) = (extra.first(), extra.last()) {
                if extra.iter().all(|&(_, x)| x == x0)
                    && y1 - y0 + 1 == extra.len()
                    && count(&mask.crop([
                        x0.saturating_sub(1) as i32,
                        y0.saturating_sub(1) as i32,
                        x0 as i32 + 2,
                        y1 as i32 + 2,
                    ])) > 0
                {
                    mask = all_pen;
                    plate = background::prove_background(pixels, bounds, &mask, palette, 0, tables);
                    #[cfg(test)]
                    super::stage_oracle::plate(bounds, &mask, 0, plate.as_ref());
                }
            }
        }
        if let Some(p) = plate {
            if outline == 0 && p.shade.is_some() && line.letters.iter().any(|c| c.hit.shape.clipped)
            {
                let cast = cast_shadow(&mask);
                let missing = Matrix {
                    width: mask.width,
                    height: mask.height,
                    data: cast
                        .data
                        .iter()
                        .zip(&p.shadow.data)
                        .map(|(&v, &s)| v && !s)
                        .collect(),
                };
                if line.letters.iter().any(|c| {
                    c.hit.shape.clipped
                        && count(&missing.crop([
                            c.hit.left - x + 1,
                            0,
                            c.hit.right - x,
                            missing.height as i32,
                        ])) > 0
                }) {
                    return None;
                }
            }
            return Some(ProvedRow {
                line,
                bounds,
                ink: mask,
                plate: p,
            });
        }
        if outline == 0 && line.letters.len() > 1 && balanced(&line.text(), true) {
            if let Some(dst) = pending.as_deref_mut() {
                if let Some(band) = ExposedBand::measure(pixels, palette, bounds, &mask) {
                    dst.push(PendingField {
                        line: line.clone(),
                        bounds,
                        ink: mask,
                        band,
                    });
                }
            }
        }
    }
    None
}

// decoration.py:10 and :32, called at the original end of prove_rows.
pub(crate) fn control_surface(pixels: &Matrix<u8>, palette: &[Rgb]) -> Option<u8> {
    let light: Vec<u16> = palette
        .iter()
        .map(|p| p.iter().map(|&v| v as u16).sum())
        .collect();
    let neutral: Vec<_> = palette
        .iter()
        .map(|p| p.iter().max().unwrap() - p.iter().min().unwrap() <= 8)
        .collect();
    let mut faces = vec![];
    for a in [pixels.clone(), pixels.transpose()] {
        let mut stripes = 0;
        let mut counts = [0usize; 256];
        for y in 0..a.height.saturating_sub(3) {
            let mut v = vec![];
            for x in 0..a.width {
                let p = a[(y, x)] as usize;
                let l = a[(y + 1, x)] as usize;
                let h = a[(y + 2, x)] as usize;
                if p == a[(y + 3, x)] as usize
                    && neutral[p]
                    && neutral[l]
                    && neutral[h]
                    && light[l] < light[p]
                    && light[p] < light[h]
                {
                    v.push(p);
                }
            }
            if v.len() >= 12 {
                stripes += 1;
                for p in v {
                    counts[p] += 1;
                }
            }
        }
        if stripes < 2 {
            return None;
        }
        let face = counts
            .iter()
            .enumerate()
            .max_by_key(|&(i, v)| (*v, std::cmp::Reverse(i)))
            .unwrap()
            .0 as u8;
        faces.push(face);
    }
    (faces[0] == faces[1]).then_some(faces[0])
}
pub(crate) fn independent_value(
    pixels: &Matrix<u8>,
    bounds: Bounds,
    paper: &Matrix<u8>,
    face: u8,
) -> bool {
    let [x, y, r, b] = bounds;
    if paper.data.is_empty()
        || !all_equal(&paper.data)
        || paper.data[0] == face
        || y < 3
        || b == pixels.height as i32
    {
        return false;
    }
    let surface = paper.data[0];
    if pixels
        .crop([x, b, r, b + 1])
        .data
        .iter()
        .any(|&v| v != surface)
    {
        return false;
    }
    let rails = pixels.crop([x, y - 3, r, y]);
    if rails.width == 0
        || (0..rails.height).any(|y| !all_equal(rails.row(y)))
        || (0..rails.height)
            .filter(|&y| rails[(y, 0)] != surface)
            .count()
            < 2
    {
        return false;
    }
    let after = pixels.crop([r, y, pixels.width as i32, b]);
    if let Some(edge) = (0..after.width).find(|&x| column(&after, x).iter().any(|&v| v != surface))
    {
        let rim = after.crop([edge as i32, 0, edge as i32 + b - y, after.height as i32]);
        return (0..rim.width).all(|x| all_equal(&column(&rim, x)));
    }
    true
}

// recognition.py:167. Re-locate each actual enclosed cell, then attempt the
// original unique fully observed copy; not the newer grid recognition path.
fn grid_labels(
    proofs: &[ProvedRow],
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    alpha: &[bool; 256],
    occupied: &[Bounds],
    index: &LegacyFontIndex,
) -> anyhow::Result<Vec<ProvedRow>> {
    let mut labels: Vec<_> = proofs
        .iter()
        .filter(|p| {
            p.line.letters.len() == 1 && p.ink.width == p.line.size && p.ink.height == p.line.size
        })
        .cloned()
        .collect();
    let mut cells = IndexMap::<Bounds, Matrix<u8>>::new();
    for (axis, raster) in [pixels.transpose(), pixels.clone()].iter().enumerate() {
        let mut bands = IndexMap::<(i32, usize), usize>::new();
        for p in &labels {
            *bands.entry((p.bounds[axis], p.line.size)).or_default() += 1;
        }
        for ((start, size), freq) in bands {
            let s = size as i32;
            if freq < 2 || start <= 0 || start >= raster.height as i32 - s {
                continue;
            }
            let band = raster.crop([0, start - 1, raster.width as i32, start + s + 1]);
            let rails: Vec<_> = (0..band.width)
                .filter(|&x| all_equal(&column(&band, x)))
                .collect();
            for pair in rails.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if b - a != size + 1
                    || !(a..=b).all(|x| {
                        band[(0, x)] == band[(0, a)] && band[(band.height - 1, x)] == band[(0, a)]
                    })
                {
                    continue;
                }
                let (x, y) = if axis != 0 {
                    (a as i32 + 1, start)
                } else {
                    (start, a as i32 + 1)
                };
                let r = x + s;
                let bottom = y + s;
                let bounds = [x, y, r, bottom];
                let tile = pixels.crop(bounds);
                if tile.data.contains(&band[(0, a)])
                    || occupied
                        .iter()
                        .any(|&[l, t, rr, bb]| x < rr && l < r && y < bb && t < bottom)
                {
                    continue;
                }
                cells.insert(bounds, tile);
            }
        }
    }
    let mut matches = IndexMap::<Bounds, (Line, Matrix<bool>, Plate)>::new();
    for (&bounds, tile) in &cells {
        let size = tile.height;
        let rows = super::locator::locate(tile, palette, index)?;
        let lines = joining::lines(&rows, tile, index);
        if let Some(l) = lines
            .iter()
            .find(|l| l.size == size && l.top == 0 && l.letters.len() == 1)
        {
            if let Some(p) = prove_line(l, tile, palette, &[], alpha, None, None) {
                if p.bounds == [0, 0, size as i32, size as i32] {
                    matches.insert(bounds, (l.clone(), p.ink.clone(), p.plate.clone()));
                    labels.push(ProvedRow {
                        line: l.clone(),
                        bounds,
                        ink: p.ink,
                        plate: p.plate,
                    });
                }
            }
        }
    }
    // The old set difference has no prescribed row order; these hidden copies
    // never become further donors. prove_rows sorts the resulting unique boxes.
    for (&bounds, tile) in &cells {
        if matches.contains_key(&bounds) {
            continue;
        }
        let mut copies = IndexMap::<String, (Line, Matrix<bool>, Plate)>::new();
        for p in &labels {
            let a = &p.plate;
            if p.ink.width != tile.width
                || p.ink.height != tile.height
                || a.shade.is_none()
                || a.outline != 0
                || !all_equal(&a.pixels.data)
            {
                continue;
            }
            let stroke = Matrix {
                width: tile.width,
                height: tile.height,
                data: p
                    .ink
                    .data
                    .iter()
                    .zip(&a.shadow.data)
                    .map(|(&i, &s)| i || s)
                    .collect(),
            };
            let paper = selected(tile, &stroke, false);
            if !paper.is_empty()
                && all_equal(&paper)
                && Some(paper[0]) != a.shade
                && selected(tile, &p.ink, true).contains(&paper[0])
                && selected(tile, &stroke, true) == selected(&pixels.crop(p.bounds), &stroke, true)
            {
                let mut base = a.clone();
                base.pixels = Matrix::filled(tile.width, tile.height, paper[0]);
                copies.insert(p.line.text(), (p.line.clone(), p.ink.clone(), base));
            }
        }
        if copies.len() == 1 {
            matches.insert(bounds, copies.into_values().next().unwrap());
        }
    }
    let mut out = vec![];
    for (bounds, (mut line, ink, plate)) in matches {
        let [x, y, r, _] = bounds;
        let c = &mut line.letters[0];
        let dx = x - c.origin();
        c.hit.left += dx;
        c.hit.right += dx;
        line.top = y;
        line.column_end = Some(r);
        line.column_start = x;
        line.strip = false;
        out.push(ProvedRow {
            line,
            bounds,
            ink,
            plate,
        });
    }
    Ok(out)
}
// recognition.py:945. In particular, UNKNOWN is not an early absence of
// possession: it remains in its full original line to witness ownership.
pub(crate) fn prove_rows(
    lines: &[Line],
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    tables: Option<&SystemTables>,
    alpha: &[bool; 256],
    sheet: bool,
    mut pending: Option<&mut Vec<PendingField>>,
    index: &LegacyFontIndex,
) -> anyhow::Result<Vec<ProvedRow>> {
    let mut occupied = vec![];
    let mut proved = vec![];
    for line in lines {
        let unknown = line.text().contains(joining::UNKNOWN);
        let mut result = if lines.len() == 1 && !sheet && !unknown {
            clipped_initial(line, pixels, alpha, index)
        } else {
            None
        };
        if result.is_none() {
            let share = if unknown {
                None
            } else {
                pending.as_deref_mut()
            };
            result = prove_line(line, pixels, palette, &occupied, alpha, share, tables);
        }
        if result.is_none() {
            if let Some(trimmed) = joining::without_art(line, pixels) {
                result = prove_line(&trimmed, pixels, palette, &occupied, alpha, None, tables);
            }
        }
        if result.is_none() && lines.len() > 1 {
            let measured = joining::unresolved(line.clone(), pixels);
            if &measured != line {
                result = prove_line(&measured, pixels, palette, &occupied, alpha, None, tables);
            }
        }
        if let Some(p) = result {
            occupied.push(p.bounds);
            proved.push(p);
        }
    }
    let control = if !proved.is_empty() || pending.as_ref().is_some_and(|v| !v.is_empty()) {
        control_surface(pixels, palette)
    } else {
        None
    };
    if let Some(face) = control {
        if let Some(p) = pending {
            p.clear();
        }
        proved.retain(|p| independent_value(pixels, p.bounds, &p.plate.pixels, face));
    } else if proved.len() > 1 && !sheet {
        proved.extend(grid_labels(
            &proved, pixels, palette, alpha, &occupied, index,
        )?);
    }
    proved.sort_by_key(|p| (p.bounds[1], p.bounds[0]));
    Ok(proved)
}

// recognition.py:773 original block detection tri-state: None is not a
// block, Some(None) means observed incomplete block, Some(Some(..)) owns it.
fn text_grid(
    pixels: &Matrix<u8>,
    lines: &[Line],
) -> Option<Option<(Vec<Line>, &'static str, i32)>> {
    let h = pixels.height;
    let w = pixels.width;
    let size = lines.first()?.size;
    if h <= size * 2 || h > w || w < 3 * size {
        return None;
    }
    let mut centered = h > 32
        && all_equal(&[pixels.row(0), pixels.row(h - 1)].concat())
        && all_equal(&[column(pixels, 0), column(pixels, w - 1)].concat());
    let mut compact = h <= 3 * size && all_equal(pixels.row(0));
    if !(compact || centered) || !lines.iter().any(substantial) {
        return None;
    }
    if lines.iter().any(|l| {
        l.size != size
            || end_bound(l)
            || l.top < 0
            || l.bounds()
                .is_none_or(|b| b[3] != l.top + size as i32 || b[3] > h as i32)
            || l.text()
                .contains(['\u{fffc}', ':', '：', '◆', '★', '※', '［', '］', '[', ']'])
            || (l.text().contains('【') && l.text().contains('】'))
    }) {
        return None;
    }
    let body = if compact {
        pixels.crop([(size / 2) as i32, 0, (w - size / 2) as i32, h as i32])
    } else {
        pixels.clone()
    };
    let yy: Vec<_> = (0..body.height)
        .filter(|&y| !all_equal(body.row(y)))
        .collect();
    if yy.is_empty()
        || (yy[0] as i32 + *yy.last().unwrap() as i32 + 1 - h as i32).unsigned_abs() as usize
            > size / 2
    {
        return None;
    }
    let mut bands: Vec<Vec<usize>> = vec![];
    for y in yy {
        if bands
            .last()
            .is_none_or(|b| y - b.last().unwrap() > if compact { 1 } else { 2 })
        {
            bands.push(vec![y]);
        } else {
            bands.last_mut().unwrap().push(y);
        }
    }
    if bands
        .iter()
        .any(|b| b.len() < size / 2 || b.len() > size + 1)
        || bands
            .windows(2)
            .any(|p| p[1][0] - p[0][0] < size || p[1][0] - p[0][0] > 18)
    {
        return None;
    }
    compact = compact && bands.len() == 2 && bands[1][0] - bands[0][0] < 16;
    for band in &bands {
        let xs: Vec<_> = (0..body.width.saturating_sub(1))
            .filter(|&x| band.iter().any(|&y| body[(y, x)] != body[(y, x + 1)]))
            .collect();
        let (&a, &b) = (xs.first()?, xs.last()?);
        if b - a < size {
            return None;
        }
        centered = centered
            && (a as i32 + b as i32 + 2 - body.width as i32).unsigned_abs() as usize <= size;
        compact = compact && a <= 2;
    }
    let tops: BTreeSet<_> = lines.iter().map(|l| l.top).collect();
    if centered && bands.len() > 1 {
        let prose: BTreeSet<_> = lines
            .iter()
            .filter(|l| l.text().chars().any(|c| ('ぁ'..='ゖ').contains(&c)))
            .map(|l| l.top)
            .collect();
        centered = prose.len() * 2 >= tops.len();
    }
    if !(centered || compact)
        || (centered
            && lines
                .iter()
                .any(|l| l.text().contains(['→', '←', '↑', '↓'])))
    {
        return None;
    }
    if tops.len() != bands.len()
        || bands
            .iter()
            .zip(&tops)
            .any(|(b, &y)| (b[0] as i32 - y).abs() > 2)
    {
        return Some(None);
    }
    let tops: Vec<_> = tops.into_iter().collect();
    let steps: Vec<_> = tops.windows(2).map(|p| p[1] - p[0]).collect();
    if steps.iter().any(|&s| s <= size as i32 || s > 17)
        || (compact && steps.first().is_some_and(|&s| s >= 16))
    {
        return None;
    }
    Some(Some((
        joining::text_rows(lines),
        if compact { "left" } else { "center" },
        16.min(steps.into_iter().max().unwrap_or(16)),
    )))
}
// recognition.py:822.
fn end_ornament(
    line: &Line,
    band: &Matrix<u8>,
    paper: u8,
    pen: u8,
) -> Option<(Line, i32, Matrix<bool>)> {
    let last = line.letters.last()?;
    let known = category(last.variant.ch) == Gc::OtherSymbol;
    let start = if known { last.origin() } else { last.end() };
    let end = start + line.size as i32;
    if start < 0
        || end > band.width as i32
        || (line.bounds()?[0] + end - band.width as i32).abs() > 2
        || band
            .crop([end, 0, band.width as i32, band.height as i32])
            .data
            .iter()
            .any(|&v| v != paper)
    {
        return None;
    }
    let cell = band.crop([start, 0, end, line.size as i32]);
    let mark = Matrix {
        width: cell.width,
        height: cell.height,
        data: cell.data.iter().map(|&v| v == pen).collect(),
    };
    let shadow = Matrix {
        width: cell.width,
        height: cell.height,
        data: cell.data.iter().map(|&v| v != paper && v != pen).collect(),
    };
    if count(&mark) == 0 || cast_shadow(&mark) != shadow {
        return None;
    }
    let body = mark.crop([0, 0, mark.width as i32 - 1, mark.height as i32]);
    if !known
        && (count(&body) * 2 < body.len()
            || body
                .coords()
                .any(|(y, x)| body[(y, x)] != body[(y, body.width - 1 - x)]))
    {
        return None;
    }
    let mut l = line.clone();
    if known {
        l.letters.pop();
    }
    l.letters.push(joining::spacer(
        start,
        line.size as i32,
        last.variant.face,
        line.size,
        '\u{fffc}',
    ));
    Some((l, end, mark))
}
// recognition.py:845.
fn caption(lines: &[Line], pixels: &Matrix<u8>, alpha: &[bool; 256]) -> Vec<ProvedRow> {
    let h = pixels.height as i32;
    let w = pixels.width as i32;
    let paper = pixels[(0, 0)];
    let Some(first) = lines.first() else {
        return vec![];
    };
    let size = first.size;
    let mut remaining: Vec<_> = (0..pixels.height)
        .map(|y| pixels.row(y).iter().any(|&v| v != paper))
        .collect();
    for l in lines {
        let (a, b) = py_slice(l.top, l.top + size as i32 + 1, pixels.height);
        remaining[a..b].fill(false);
    }
    if remaining.contains(&true) {
        return vec![];
    }
    let mut parts = vec![];
    for original in lines {
        let mut line = original.clone();
        let top = line.top;
        let bottom = h.min(top + size as i32 + 1);
        let band = pixels.crop([0, top, w, bottom]);
        let cols: Vec<_> = (0..band.width)
            .filter(|&x| column(&band, x).iter().any(|&v| v != paper))
            .map(|x| x as i32)
            .collect();
        let (Some(&x), Some(&last)) = (cols.first(), cols.last()) else {
            return vec![];
        };
        let mut r = last + 1;
        if (x + last + 1 - w).abs() > size as i32 {
            return vec![];
        }
        let Some(b) = line.bounds() else {
            return vec![];
        };
        if x > b[0] || r < b[2] {
            return vec![];
        }
        let Some(mut mask) = ink(&line, [x, top, r, bottom]) else {
            return vec![];
        };
        if crosses_baseline(&line, pixels) {
            return vec![];
        }
        let mut tile = band.crop([x, 0, r, band.height as i32]);
        let pen = selected(&tile, &mask, true);
        if pen.is_empty() || pen.contains(&paper) || pen.iter().any(|&v| alpha[v as usize]) {
            return vec![];
        }
        if size == 12 && lines.len() > 1 && all_equal(&pen) {
            if let Some((l, end, mark)) = end_ornament(&line, &band, paper, pen[0]) {
                line = l;
                if end > r {
                    let mut larger = Matrix::filled((end - x) as usize, mask.height, false);
                    for p in mask.coords() {
                        larger[p] = mask[p];
                    }
                    mask = larger;
                    r = end;
                    tile = band.crop([x, 0, r, band.height as i32]);
                }
                if mask.width < size || mask.height < size {
                    return vec![];
                }
                let off = mask.width - size;
                for p in mark.coords() {
                    mask[(p.0, off + p.1)] = mark[p];
                }
            }
        }
        let shadow = Matrix {
            width: tile.width,
            height: tile.height,
            data: tile
                .data
                .iter()
                .zip(&mask.data)
                .map(|(&v, &m)| v != paper && !m)
                .collect(),
        };
        let cast = cast_shadow(&mask);
        let shade = if count(&shadow) > 0 {
            let shades = selected(&tile, &shadow, true);
            let s = shades[0];
            let overlap = Matrix {
                width: tile.width,
                height: tile.height,
                data: shadow
                    .data
                    .iter()
                    .zip(&cast.data)
                    .map(|(&a, &b)| a && b)
                    .collect(),
            };
            if !all_equal(&shades) || pen.contains(&s) || count(&overlap) * 2 < count(&cast) {
                return vec![];
            }
            let trail = cast_shadow(&overlap);
            if shadow.coords().any(|p| shadow[p] && !cast[p] && !trail[p]) {
                return vec![];
            }
            Some(s)
        } else {
            None
        };
        let plate = Plate::new(
            Matrix::filled(tile.width, tile.height, paper),
            shade,
            shadow,
            0,
        );
        parts.push(ProvedRow {
            line,
            bounds: [x, top, r, bottom],
            ink: mask,
            plate,
        });
    }
    parts
}

// recognition.py:929
fn quoted_parts(proved: &[ProvedRow]) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for i in 0..proved.len().saturating_sub(2) {
        let first = &proved[i];
        let [x, y, right, _] = first.bounds;
        let t = first.line.text();
        if !t.starts_with(['「', '『']) || balanced(&t, true) {
            continue;
        }
        let middle = &proved[i + 1];
        let last = &proved[i + 2];
        let size = first.line.size as i32;
        if middle.bounds[1] == y
            && middle.bounds[0] - right >= size / 2
            && (size..=size * 2).contains(&(last.bounds[1] - y))
            && (last.bounds[0] - x).abs() <= size * 2
            && last.line.text().ends_with(['」', '』'])
            && balanced(&(t + &middle.line.text() + &last.line.text()), true)
        {
            out.extend(i..=i + 2);
        }
    }
    out
}
// recognition.py:975
fn panel_groups(
    proved: &[ProvedRow],
    grouped: &IndexMap<usize, Vec<usize>>,
    pixels: &Matrix<u8>,
) -> Vec<(Vec<usize>, &'static str)> {
    let taken: BTreeSet<_> = grouped.values().flatten().copied().collect();
    let mut counts = IndexMap::<i32, usize>::new();
    let mut columns = IndexMap::<i32, (i32, i32)>::new();
    for p in proved {
        let [x, y, _, b] = p.bounds;
        *counts.entry(y).or_default() += 1;
        let a = columns.get(&x).map_or(y, |p| p.0);
        columns.insert(x, (a, b));
    }
    let mut runs: Vec<((i32, i32), Vec<usize>)> = vec![];
    let mut previous = None;
    let mut current = None;
    for (i, p) in proved.iter().enumerate() {
        let l = &p.line;
        let t = l.text();
        let y = p.bounds[1];
        if taken.contains(&i)
            || counts[&y] != 1
            || end_bound(l)
            || l.column_start != 0
            || t.chars().count() < 3
            || t.chars().any(|c| {
                ":：=＝〔〕【】「」『』。！？・●◆★※→←↑↓".contains(c) || c == joining::UNKNOWN
            })
        {
            previous = None;
            continue;
        }
        if previous.is_some_and(|v| y - v == 16) && current == panel(p, pixels, true) {
            if let Some(last) = runs.last_mut() {
                last.1.push(i);
            }
        } else {
            current = panel(p, pixels, false);
            if let Some(panel) = current {
                runs.push((panel, vec![i]));
            }
        }
        previous = current.map(|_| y);
    }
    let mut out = vec![];
    for ((left, end), g) in runs {
        if g.len() < 2 {
            continue;
        }
        let boxes: Vec<_> = g.iter().map(|&i| proved[i].bounds).collect();
        let starts: Vec<_> = boxes.iter().map(|b| b[0]).collect();
        if starts.iter().max().unwrap() - starts.iter().min().unwrap() > 2 {
            if g.len() == 2
                && boxes
                    .iter()
                    .all(|b| (b[0] + b[2] - pixels.width as i32).abs() <= 2)
            {
                out.push((g, "center"));
            }
            continue;
        }
        let (top, bottom) = columns[&starts[0]];
        if bottom - top > end - left
            || boxes.iter().map(|b| (b[2] - b[0]) * 3).max().unwrap() < 2 * (end - left)
        {
            continue;
        }
        let text: Vec<_> = g.iter().map(|&i| proved[i].line.text()).collect();
        let hira = |c: char| ('ぁ'..='ゖ').contains(&c);
        if text
            .iter()
            .all(|s| s.chars().count() >= 5 && s.chars().any(hira))
            && text.iter().any(|s| {
                s.chars()
                    .collect::<Vec<_>>()
                    .windows(2)
                    .any(|p| hira(p[0]) && hira(p[1]))
            })
        {
            out.push((g, "left"));
        }
    }
    out
}

#[cfg(test)]
mod oracle_tests {
    use super::*;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    fn m(v: &Value) -> Matrix<u8> {
        let rows: Vec<Vec<u8>> = serde_json::from_value(v.clone()).unwrap();
        Matrix::new(
            rows[0].len(),
            rows.len(),
            rows.into_iter().flatten().collect(),
        )
        .unwrap()
    }
    fn sha(b: &[u8]) -> String {
        format!("{:x}", Sha256::digest(b))
    }
    fn matrix_bool(m: &Matrix<bool>) -> Value {
        json!({"width":m.width,"height":m.height,"sha256":sha(&m.data.iter().map(|&v|u8::from(v)).collect::<Vec<_>>())})
    }
    fn matrix_u8(m: &Matrix<u8>) -> Value {
        json!({"width":m.width,"height":m.height,"sha256":sha(&m.data)})
    }
    fn line_value(l: &Line) -> Value {
        json!({"top":l.top,"size":l.size,"letters":l.letters.iter().map(|c|json!({"hit":{"left":c.hit.left,"right":c.hit.right,"shape":&*c.hit.shape},"variant":c.variant,"dy":c.dy})).collect::<Vec<_>>(),"column_end":l.column_end,"column_start":l.column_start,"strip":l.strip,"box":l.bounds(),"text":l.text()})
    }
    fn proof_value(p: Option<&ProvedRow>) -> Value {
        p.map_or(Value::Null,|p|json!({"line":line_value(&p.line),"bounds":p.bounds,"ink":matrix_bool(&p.ink),"plate":{"pixels":matrix_u8(&p.plate.pixels),"shade":p.plate.shade,"shadow":matrix_bool(&p.plate.shadow),"outline":p.plate.outline,"protected":p.plate.protected,"source_only":p.plate.source_only,"sampled_repeat":p.plate.sampled_repeat,"inner_shadow":p.plate.inner_shadow}}))
    }
    fn candidate(l: &Line, p: &Matrix<u8>, palette: &[Rgb], alpha: &[bool; 256]) -> Value {
        let (trimmed, protected) = without_prefix(l, p);
        let prefix = if trimmed.letters.is_empty() {
            Value::Null
        } else {
            line_value(&trimmed)
        };
        let proof = prove_line(l, p, palette, &[], alpha, None, None);
        json!({"line":line_value(l),"prefix":[prefix,protected],"substantial":substantial(l),"crosses":crosses_baseline(l,p),"ink":ink(l,l.bounds().unwrap()).map(|m|matrix_bool(&m)),"proof":proof_value(proof.as_ref())})
    }
    #[test]
    #[ignore = "requires original f788 numeric recognition oracle"]
    fn original_natural_proof_and_ownership_oracle() {
        let path = std::env::var_os("WINDY_F788_RECOGNITION_ORACLE")
            .expect("provide explicit oracle JSONL");
        let modules = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let index = LegacyFontIndex::build(&modules).unwrap();
        let f = std::fs::read_to_string(path).unwrap();
        let mut counts = [0usize; 3];
        for rec in f.lines() {
            let v: Value = serde_json::from_str(rec).unwrap();
            let p = m(&v["pixels"]);
            let palette: Vec<Rgb> = serde_json::from_value(v["palette"].clone()).unwrap();
            let alpha: Vec<bool> = serde_json::from_value(v["alpha"].clone()).unwrap();
            let alpha: [bool; 256] = alpha.try_into().unwrap();
            let sheet = v["sheet"].as_bool().unwrap();
            let id = &v["id"];
            let rows = super::super::locator::locate(&p, &palette, &index).unwrap();
            let ls = joining::candidates(&rows, &p, &index);
            let fields: Vec<_> = ls
                .iter()
                .flat_map(|l| joining::field_lines(l, &p))
                .collect();
            let old_collect = |lines: &[Line]| {
                Value::Array(
                    lines
                        .iter()
                        .map(|l| candidate(l, &p, &palette, &alpha))
                        .collect(),
                )
            };
            assert_eq!(old_collect(&ls), v["candidates"], "candidate proof {id}");
            assert_eq!(old_collect(&fields), v["field_lines"], "field proof {id}");
            let proofs =
                prove_rows(&fields, &p, &palette, None, &alpha, sheet, None, &index).unwrap();
            assert_eq!(
                Value::Array(proofs.iter().map(|p| proof_value(Some(p))).collect()),
                v["proved"],
                "proved rows {id}"
            );
            let short: Vec<_> = proofs
                .iter()
                .map(|v0| short_label(v0, &proofs, &p))
                .collect();
            assert_eq!(json!(short), v["short"], "short {id}");
            let vertical = vertical_runs(&proofs, &p);
            assert_eq!(
                json!(vertical
                    .iter()
                    .map(|(b, run)| json!([
                        b,
                        run.iter().map(|&i| proofs[i].bounds).collect::<Vec<_>>()
                    ]))
                    .collect::<Vec<_>>()),
                v["vertical"],
                "vertical {id}"
            );
            let final_rows: Vec<_> = proofs
                .iter()
                .zip(short)
                .filter(|(p0, b)| *b || vertical.contains_key(&p0.bounds))
                .map(|(p0, _)| p0.clone())
                .collect();
            assert_eq!(
                json!(final_rows
                    .iter()
                    .map(|x| complete(x, &p))
                    .collect::<Vec<_>>()),
                v["complete"],
                "complete {id}"
            );
            assert_eq!(
                json!(final_rows
                    .iter()
                    .map(|x| panel(x, &p, false))
                    .collect::<Vec<_>>()),
                v["panel"],
                "panel {id}"
            );
            assert_eq!(json!(quoted_parts(&final_rows)), v["quoted"], "quoted {id}");
            let block = match text_grid(&p, &ls) {
                None => Value::Null,
                Some(None) => json!([]),
                Some(Some((lines, align, pitch))) => {
                    json!({"lines":lines.iter().map(line_value).collect::<Vec<_>>(),"align":align,"pitch":pitch,"caption":if align=="center"{json!(caption(&lines,&p,&alpha).iter().map(|p|proof_value(Some(p))).collect::<Vec<_>>())}else{Value::Null}})
                }
            };
            assert_eq!(block, v["block"], "block {id}");
            let groups: IndexMap<_, _> = joining::paragraphs(
                &final_rows
                    .iter()
                    .map(|p| (p.bounds[0], p.bounds[1], p.line.text()))
                    .collect::<Vec<_>>(),
            )
            .into_iter()
            .map(|g| (g[0], g))
            .collect();
            assert_eq!(
                json!(panel_groups(&final_rows, &groups, &p)),
                v["panel_groups"],
                "panel groups {id}"
            );
            assert_eq!(
                json!(control_surface(&p, &palette)),
                v["control"],
                "control {id}"
            );
            if v.get("regions").is_some() {
                use std::io::Read;
                let transp =
                    Transparency::Bytes(alpha.iter().map(|&v| if v { 0 } else { 255 }).collect());
                let regs = super::fields(
                    &p,
                    &palette,
                    &ls,
                    &SystemTables::default(),
                    &transp,
                    sheet,
                    None,
                    Mode::P,
                    &index,
                )
                .unwrap();
                let mut normalized = regs.clone();
                for r in &mut normalized {
                    for key in [
                        "ink",
                        "ink_palette",
                        "background",
                        "source_shadow",
                        "source_background",
                        "source_shadow_colors",
                    ] {
                        if let Some(hex) = r.get(key).and_then(Value::as_str) {
                            let bytes = (0..hex.len())
                                .step_by(2)
                                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                                .collect::<Vec<_>>();
                            let mut decoded = vec![];
                            flate2::read::ZlibDecoder::new(bytes.as_slice())
                                .read_to_end(&mut decoded)
                                .unwrap();
                            r[key] = sha(&decoded).into();
                        }
                    }
                }
                assert_eq!(json!(normalized), v["regions"], "complete fields {id}");
                assert_eq!(
                    json!(unread(&ls, &regs, 1, &p)),
                    v["review"],
                    "old review {id}"
                );
            }
            counts[0] += 1;
            counts[1] += ls.len();
            counts[2] += proofs.len();
        }
        eprintln!("old natural proof-stage parity: {:?}", counts);
    }
}

// recognition.py:749. No alternate banner/witness detector here.
fn banner(
    proof: &ProvedRow,
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    tables: &SystemTables,
) -> anyhow::Result<Option<serde_json::Value>> {
    let [left, top, right, bottom] = proof.bounds;
    let line = &proof.line;
    let plate = &proof.plate;
    if line.size != 12
        || line.text().contains('\u{fffc}')
        || plate.outline != 0
        || !plate.protected.is_empty()
        || pixels.height != 32
        || pixels.width as i32 != right + 8
        || [left, top, bottom] != [8, 10, 22]
    {
        return Ok(None);
    }
    let mut paper = pixels.crop([left, 8, right, 24]);
    if [0, 1, paper.height - 2, paper.height - 1]
        .into_iter()
        .any(|y| !all_equal(paper.row(y)))
    {
        return Ok(None);
    }
    let mut shadow = Matrix::filled(paper.width, paper.height, false);
    let mut ink = shadow.clone();
    for p in proof.plate.pixels.coords() {
        let q = (p.0 + 2, p.1);
        paper[q] = proof.plate.pixels[p];
        shadow[q] = proof.plate.shadow[p];
        ink[q] = proof.ink[p];
    }
    let mut p = proof.clone();
    p.bounds = [left, 8, right, 24];
    p.ink = ink;
    p.plate.pixels = paper;
    p.plate.shadow = shadow;
    let mut row = super::region::region(&[p], pixels, palette, tables, "left", 16)
        .ok_or_else(|| anyhow::anyhow!("legacy banner region returned None"))?;
    row.as_object_mut().unwrap().remove("kind");
    Ok(Some(row))
}
fn block_fields(
    candidates: &[Line],
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    tables: &SystemTables,
    alpha: &[bool; 256],
) -> Option<Vec<serde_json::Value>> {
    let Some(block) = text_grid(pixels, candidates) else {
        return None;
    };
    let Some((lines, align, pitch)) = block else {
        return Some(vec![]);
    };
    if lines.is_empty() || !balanced(&lines.iter().map(Line::text).collect::<String>(), true) {
        return Some(vec![]);
    }
    let parts = if align == "center" {
        caption(&lines, pixels, alpha)
    } else {
        let mut v = vec![];
        for l in &lines {
            if let Some(p) = prove_line(l, pixels, palette, &[], alpha, None, Some(tables)) {
                v.push(p);
            } else {
                return Some(vec![]);
            }
        }
        v
    };
    if parts.is_empty() {
        return Some(vec![]);
    }
    if let Some(row) = super::region::region(&parts, pixels, palette, tables, align, pitch) {
        return Some(vec![row]);
    }
    if align == "left" {
        None
    } else {
        Some(vec![])
    }
}
// recognition.py:1019. The original block-first/retry/owner sequence is kept
// intact. A later native write certificate will not be inferred from Value.
pub(crate) fn fields(
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    candidates: &[Line],
    tables: &SystemTables,
    transparency: &Transparency,
    sheet: bool,
    pending: Option<&mut Vec<PendingField>>,
    mode: Mode,
    index: &LegacyFontIndex,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let alpha = super::bitmap::transparency_mask(transparency, mode);
    if !candidates.is_empty() && !sheet {
        if let Some(regions) = block_fields(candidates, pixels, palette, tables, &alpha) {
            return Ok(regions);
        }
    }
    let lines: Vec<_> = candidates
        .iter()
        .flat_map(|l| {
            let result = joining::field_lines(l, pixels);
            #[cfg(test)]
            super::stage_oracle::field_line(l, &result);
            result
        })
        .collect();
    let all = prove_rows(
        &lines,
        pixels,
        palette,
        Some(tables),
        &alpha,
        sheet,
        pending,
        index,
    )?;
    #[cfg(test)]
    super::stage_oracle::proved(&all);
    let vertical = if sheet {
        IndexMap::new()
    } else {
        vertical_runs(&all, pixels)
    };
    let proved: Vec<_> = all
        .iter()
        .filter(|p| vertical.contains_key(&p.bounds) || short_label(p, &all, pixels))
        .cloned()
        .collect();
    if !proved.is_empty()
        && joining::interrupted(&lines)
        && (proved.len() < lines.len()
            || proved.iter().any(|p| {
                p.line.text().contains(joining::UNKNOWN) || !balanced(&p.line.text(), false)
            }))
    {
        return Ok(vec![]);
    }
    if !sheet && proved.len() == 1 && balanced(&proved[0].line.text(), true) {
        if let Some(row) = banner(&proved[0], pixels, palette, tables)? {
            return Ok(vec![row]);
        }
    }
    let rows: Vec<_> = proved
        .iter()
        .map(|p| (p.bounds[0], p.bounds[1], p.line.text()))
        .collect();
    let quoted = quoted_parts(&proved);
    let mut groups: IndexMap<_, _> = joining::paragraphs(&rows)
        .into_iter()
        .map(|g| (g[0], g))
        .collect();
    let mut alignment = IndexMap::new();
    if proved.len() > 1 {
        for (g, align) in panel_groups(&proved, &groups, pixels) {
            alignment.insert(g[0], align);
            groups.insert(g[0], g);
        }
    }
    let mut regions = vec![];
    let mut used = BTreeSet::new();
    let one = |p: &ProvedRow| {
        super::region::region(std::slice::from_ref(p), pixels, palette, tables, "left", 16)
            .ok_or_else(|| anyhow::anyhow!("legacy complete field region returned None"))
    };
    for (i, p) in proved.iter().enumerate() {
        if quoted.contains(&i) {
            let mut row = one(p)?;
            if i + 1 < rows.len() && rows[i + 1].1 == rows[i].1 {
                row["preserve_right_margin"] = true.into();
            } else if rows[(i + rows.len() - 1) % rows.len()].1 == rows[i].1 {
                row["preserve_left_margin"] = true.into();
            }
            regions.push(row);
            continue;
        }
        if let Some(run) = vertical.get(&p.bounds) {
            if p.bounds == all[run[0]].bounds {
                let column: Vec<_> = run.iter().map(|&j| all[j].clone()).collect();
                let pitch = column[1].bounds[1] - column[0].bounds[1];
                let mut row =
                    super::region::region(&column, pixels, palette, tables, "left", pitch)
                        .ok_or_else(|| anyhow::anyhow!("legacy vertical region returned None"))?;
                row["vertical"] = true.into();
                row["preserve_right_margin"] = true.into();
                regions.push(row);
            }
            continue;
        }
        if used.contains(&i) {
            continue;
        }
        if let Some(group) = groups.get(&i) {
            if group.iter().all(|j| !used.contains(j)) {
                let text: String = group.iter().map(|&j| rows[j].2.as_str()).collect();
                let end = *group.last().unwrap();
                let complete = balanced(&text, false)
                    || (text.starts_with('・')
                        && balanced(&(text + ")"), false)
                        && end + 1 < rows.len()
                        && rows[end + 1].1 - rows[end].1 == 16
                        && rows[end + 1].2.starts_with(['・', '【', '★'])
                        && empty_tail(&proved[end], pixels));
                let pitch = rows[group[1]].1 - rows[i].1;
                if complete {
                    let parts: Vec<_> = group.iter().map(|&j| proved[j].clone()).collect();
                    if let Some(block) = super::region::region(
                        &parts,
                        pixels,
                        palette,
                        tables,
                        alignment.get(&i).copied().unwrap_or("left"),
                        pitch,
                    ) {
                        regions.push(block);
                        used.extend(group.iter().copied());
                        continue;
                    }
                }
            }
        }
        if complete(p, pixels) {
            regions.push(one(p)?);
        }
    }
    Ok(regions)
}

// recognition.py:1090; original review data stays separate from a field.
fn region_bounds(r: &serde_json::Value) -> Bounds {
    let n = |k: &str| r[k].as_i64().unwrap_or(0) as i32;
    let x = n("x");
    let y = n("y");
    [x, y, x + n("width"), y + n("height")]
}
fn uncovered(lines: &[Line], regions: &[serde_json::Value]) -> Vec<Line> {
    let mut out = vec![];
    for l in lines {
        let Some([x, y, r, _]) = l.bounds() else {
            continue;
        };
        let covered: Vec<_> = regions
            .iter()
            .filter_map(|reg| {
                let [a, b, c, d] = region_bounds(reg);
                (a < r && x < c && b <= y + l.size as i32 / 2 && y + l.size as i32 / 2 < d)
                    .then_some((a, c))
            })
            .collect();
        if covered.is_empty() {
            if substantial(l) {
                out.push(l.clone());
            }
        } else if !covered.iter().any(|&(a, b)| a <= x && r <= b) {
            let vis = |c: &Letter| {
                !covered.iter().any(|&(a, b)| {
                    let center = (c.hit.left + c.hit.right).div_euclid(2);
                    a <= center && center < b
                })
            };
            let mut part = vec![];
            for c in &l.letters {
                if vis(c) {
                    part.push(c.clone());
                } else if !part.is_empty() {
                    if part.iter().any(|c| c.hit.shape.anchor) {
                        let mut line = l.clone();
                        line.letters = std::mem::take(&mut part);
                        out.push(line);
                    }
                    part.clear();
                }
            }
            if part.iter().any(|c| c.hit.shape.anchor) {
                let mut line = l.clone();
                line.letters = part;
                out.push(line);
            }
        }
    }
    out
}
fn unread(
    lines: &[Line],
    regions: &[serde_json::Value],
    scale: u8,
    pixels: &Matrix<u8>,
) -> Vec<serde_json::Value> {
    use serde_json::json;
    static COLOR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]").unwrap());
    let s = scale as i32;
    let mut out = vec![];
    for r in regions {
        if let Some(text) = r["text"].as_str() {
            if text.contains(joining::UNKNOWN) {
                out.push(json!({"box":region_bounds(r).map(|v|v*s),"text":COLOR.replace_all(text,""),"size":r["font_size"].as_u64().unwrap_or(12),"scale":scale,"blocking":true,"reason":"reading"}));
            }
        }
    }
    for original in uncovered(lines, regions) {
        let b = original.bounds().unwrap();
        let line = joining::unresolved(original, pixels);
        let anchors = line.letters.iter().filter(|c| c.hit.shape.anchor).count();
        let text = line.text();
        let mut item =
            json!({"box":b.map(|v|0.max(v*s)),"text":text,"size":line.size,"scale":scale});
        if text.contains(joining::UNKNOWN) || anchors >= 3 {
            item["blocking"] = true.into();
            item["reason"] = (if text.contains(joining::UNKNOWN) {
                "reading"
            } else {
                "incomplete"
            })
            .into();
        }
        out.push(item);
    }
    out
}
// recognition.py:1147, original whole/opaque/single-candidate shared scope.
pub(crate) fn recognize(
    image: &DecodedBitmap,
    tables: &SystemTables,
    sheet: bool,
    pending: Option<&mut Vec<PendingField>>,
    review: Option<&mut Vec<serde_json::Value>>,
    index: &LegacyFontIndex,
) -> anyhow::Result<Option<(u8, Vec<serde_json::Value>)>> {
    let raster = super::bitmap::raster(image, !sheet)?;
    #[cfg(test)]
    super::stage_oracle::raster(raster.as_ref());
    let Some(r) = raster else {
        return Ok(None);
    };
    let hits = super::locator::locate(&r.pixels, &r.palette, index)?;
    #[cfg(test)]
    super::stage_oracle::located(&hits);
    let candidates = joining::natural_candidates(&hits, &r.pixels, index, r.scale);
    #[cfg(test)]
    super::stage_oracle::candidates(&candidates);
    let share = pending.is_some()
        && candidates.len() == 1
        && image.mode == Mode::P
        && r.scale == 1
        && image.transparency == Transparency::None
        && !sheet;
    let mut regions = fields(
        &r.pixels,
        &r.palette,
        &candidates,
        tables,
        &r.transparency,
        sheet,
        if share { pending } else { None },
        image.mode,
        index,
    )?;
    #[cfg(test)]
    super::stage_oracle::fields(&regions);
    let s = r.scale as i32;
    if regions
        .iter()
        .any(|p| p["sampled_repeat"].as_bool() == Some(true))
    {
        let missing = unread(&candidates, &regions, r.scale, &r.pixels);
        regions.retain(|p| {
            let [x, y, _, _] = region_bounds(p);
            p["sampled_repeat"].as_bool() != Some(true)
                || !missing.iter().any(|m| {
                    let size = m["size"].as_i64().unwrap_or(0) as i32 * s;
                    let mx = m["box"][0].as_i64().unwrap_or(0) as i32;
                    let my = m["box"][1].as_i64().unwrap_or(0) as i32;
                    m["blocking"].as_bool() == Some(true)
                        && (mx - x * s).abs() <= size
                        && (my - y * s).abs() <= size * 2
                })
        });
    }
    // Numeric HUD values can end in an icon or an unrecognised operator.
    // Prove the complete label independently and leave the value untouched.
    if !sheet && r.scale == 1 && !regions.is_empty() {
        let alpha = super::bitmap::transparency_mask(&r.transparency, image.mode);
        let mut occupied: Vec<_> = regions.iter().map(region_bounds).collect();
        for candidate in uncovered(&candidates, &regions) {
            let mut line = joining::unresolved(candidate, &r.pixels);
            let Some(end) = line
                .letters
                .iter()
                .position(|c| matches!(c.variant.ch, '：' | ':'))
            else {
                continue;
            };
            if end < 3
                || end + 1 == line.letters.len()
                || line.letters[..end]
                    .iter()
                    .any(|c| !is_japanese(c.variant.ch) && c.variant.ch != 'ー')
                || !line.letters[end + 1..]
                    .iter()
                    .all(|c| c.variant.ch.is_ascii_digit() || matches!(c.variant.ch, '０'..='９'))
            {
                continue;
            }
            let stop = line.letters[end + 1].origin();
            if stop < line.letters[end].hit.right || stop >= r.pixels.width as i32 {
                continue;
            }
            line.letters.truncate(end + 1);
            line.column_end = Some(stop);
            if let Some(proved) = prove_line(
                &line,
                &r.pixels,
                &r.palette,
                &occupied,
                &alpha,
                None,
                Some(tables),
            ) {
                if proved.bounds[2] > stop || proved.line.text() != line.text() {
                    continue;
                }
                if let Some(row) =
                    super::region::region(&[proved], &r.pixels, &r.palette, tables, "left", 16)
                {
                    occupied.push(region_bounds(&row));
                    regions.push(row);
                }
            }
        }
    }
    if let Some(review) = review {
        review.extend(unread(&candidates, &regions, r.scale, &r.pixels));
    }
    regions.retain(|p| {
        p["text"]
            .as_str()
            .is_some_and(|t| !t.contains(joining::UNKNOWN))
    });
    Ok((!regions.is_empty()).then_some((r.scale, regions)))
}
impl PendingField {
    pub(crate) fn finish(
        &self,
        image: &DecodedBitmap,
        paper: &Matrix<Rgb>,
        tables: &SystemTables,
    ) -> Option<serde_json::Value> {
        let pixels = image.indices.as_ref()?;
        let palette = &image.palette;
        let [x, y, r, b] = self.bounds;
        let band = pixels.crop([0, y, pixels.width as i32, b]);
        let visible = &self.band.visible;
        let exposed = selected(&band, visible, true);
        let mut covered = visible.crop([x, 0, r, visible.height as i32]);
        for v in &mut covered.data {
            *v = !*v;
        }
        let tile = pixels.crop(self.bounds);
        let p = background::plate_from_rgb(
            &tile,
            palette,
            &exposed,
            &covered,
            &paper.crop([x, 0, r, paper.height as i32]),
            &self.band.shadow,
        )?;
        super::region::region(
            &[ProvedRow {
                line: self.line.clone(),
                bounds: self.bounds,
                ink: self.ink.clone(),
                plate: p,
            }],
            pixels,
            palette,
            tables,
            "left",
            16,
        )
    }
}
