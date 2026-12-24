//! Recover exact text runs where the paper can be inferred from neighbouring
//! blank columns, independently of any glyphs. Never infer a colour under
//! unknown artwork, and require the entire original cell and shadow to agree.
use super::*;

type Paper = [u32; 12];
type GlyphWidths<'a> = [(usize, &'a HashMap<Vec<u16>, char>)];
const MAX_SPAN: usize = 512;
const MAX_OVERLAPPING_PAPERS: usize = 12;
const MARGIN: usize = 2;

#[derive(Clone, PartialEq, Eq)]
struct Line {
    area: [i32; 4],
    text: String,
    advances: Vec<usize>,
    rows: Vec<u32>,
    shadow: Option<u32>,
    paper: Vec<u32>,
    mask: Vec<u8>,
    ink: Vec<u32>,
    size: usize,
    tracking: usize,
    window: Option<[usize; 2]>,
}
impl Line {
    fn layout(self, img: &Raster, name: &str) -> Result<Value> {
        let [l, t, r, b] = self.area;
        let (w, h) = ((r - l) as usize, (b - t) as usize);
        let local = if img.direct_color() {
            Some(img.local_colors(self.area)?.1)
        } else {
            None
        };
        let index = |v: u32| -> Result<u8> {
            if let Some(colors) = &local {
                Ok(u8::try_from(
                    colors
                        .iter()
                        .position(|n| *n == v)
                        .context("缺少局部源色")?,
                )?)
            } else {
                Ok(u8::try_from(v)?)
            }
        };
        let paper = self
            .paper
            .into_iter()
            .map(index)
            .collect::<Result<Vec<_>>>()?;
        let ink = self
            .ink
            .into_iter()
            .map(index)
            .collect::<Result<Vec<_>>>()?;
        let rows = self
            .rows
            .into_iter()
            .map(index)
            .collect::<Result<Vec<_>>>()?;
        let shadow = self.shadow.map(index).transpose()?;
        let mut padded_paper = paper.clone();
        padded_paper.extend(std::iter::repeat_n(
            *paper.last().context("缺少底色")?,
            w * (16 - h),
        ));
        let mut result = json!({
            "file":name,"x":l,"y":t,"width":w,"height":h,"scale":1,
            "font_size":self.size,"kind":"fixed","text":self.text,"advances":[self.advances],
            "ink":packed(&self.mask)?,"ink_palette":packed(&ink)?,
            "background":packed(&padded_paper)?,"source_background":packed(&paper)?,
            "source_ink_rows":rows,"source_tracking":self.tracking,"shadow":shadow,"atlas":null,"styles":{},
            "limits":self.area,"placement":{"align":"left","bounds":self.area},
            "exact_local":true
        });
        if let Some(domain) = self.window {
            result["source_window"] = json!(domain);
        }
        if let Some(colors) = local {
            result["local_colors"] = json!(colors);
        }
        Ok(result)
    }
}
pub(super) fn valid_japanese(text: &str) -> bool {
    let jp = |c: char| matches!(c,'ぁ'..='ゖ'|'ァ'..='ヺ'|'一'..='鿿'|'ｦ'..='ﾝ');
    let latin =
        |c: char| c.is_ascii_alphanumeric() || matches!(c,'Ａ'..='Ｚ'|'ａ'..='ｚ'|'０'..='９');
    let digit = |c: char| c.is_ascii_digit() || matches!(c, '０'..='９');
    let link = |c: char| matches!(c, '-' | '－' | '−');
    let chars: Vec<_> = text.chars().collect();
    let n = chars.iter().filter(|v| jp(**v)).count();
    let a = chars.iter().filter(|v| latin(**v)).count();
    if !(n >= 2 || n >= 1 && a >= 1) {
        return false;
    }
    for (i, &c) in chars.iter().enumerate() {
        if link(c)
            && (i == 0
                || i + 1 >= chars.len()
                || !(jp(chars[i - 1]) || latin(chars[i - 1]))
                || !(jp(chars[i + 1]) || latin(chars[i + 1])))
        {
            return false;
        }
    }
    // A one-character code followed by an alphanumeric identifier is not a
    // Japanese sentence to send for translation (e.g. fixture labels or IDs).
    if n == 1
        && chars.iter().any(|v| link(*v))
        && chars.iter().any(|v| digit(*v))
        && chars.iter().all(|v| jp(*v) || latin(*v) || link(*v))
    {
        return false;
    }
    true
}

fn ink_points(r: &Line) -> Vec<(i32, i32)> {
    let w = (r.area[2] - r.area[0]) as usize;
    (0..(r.area[3] - r.area[1]) as usize)
        .flat_map(|y| {
            (0..w).filter_map(move |x| {
                let i = y * w + x;
                (r.mask[i / 8] & (128 >> (i % 8)) != 0)
                    .then_some((r.area[0] + x as i32, r.area[1] + y as i32))
            })
        })
        .collect()
}
fn equivalent(a: &Line, b: &Line) -> bool {
    a.text == b.text
        && a.size == b.size
        && a.area[1] == b.area[1]
        && a.area[3] == b.area[3]
        && a.tracking == b.tracking
        && a.rows == b.rows
        && a.shadow == b.shadow
        && a.ink == b.ink
        && a.paper
            .chunks_exact((a.area[2] - a.area[0]) as usize)
            .map(|r| r[0])
            .eq(b
                .paper
                .chunks_exact((b.area[2] - b.area[0]) as usize)
                .map(|r| r[0]))
        && ink_points(a) == ink_points(b)
}
fn overlaps(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}
fn opaque(img: &Raster, x: usize, y: usize) -> bool {
    img.image.get_pixel(x as u32, y as u32)[3] == 255
}
fn candidate(
    img: &Raster,
    source: &[u32],
    w: usize,
    y: usize,
    size: usize,
    start: usize,
    end: usize,
    paper: &Paper,
    mask: &[u16],
    base_x: usize,
    shadow: Option<u32>,
    text: String,
    advances: Vec<usize>,
    tracking: usize,
) -> Option<Line> {
    let need_bottom =
        shadow.is_some() && (start..end).any(|x| mask[x - base_x] & (1 << (size - 1)) != 0);
    let need_right = usize::from(shadow.is_some() && mask[end - 1 - base_x] != 0);
    // A source glyph may not use the last raster row, but its replacement
    // can. Prefer a single additional independently proven paper row/column
    // for its shadow; fall back atomically if the source contains anything else.
    let variants = if shadow.is_some() {
        vec![
            (true, 1),
            (true, need_right),
            (need_bottom, 1),
            (need_bottom, need_right),
        ]
    } else {
        vec![(false, 0)]
    };
    let mut tried = Vec::new();
    for (bottom, right) in variants {
        if tried.contains(&(bottom, right)) {
            continue;
        }
        tried.push((bottom, right));
        if let Some(line) = candidate_extent(
            img,
            source,
            w,
            y,
            size,
            start,
            end,
            paper,
            mask,
            base_x,
            shadow,
            text.clone(),
            advances.clone(),
            tracking,
            bottom,
            right,
        ) {
            return Some(line);
        }
    }
    None
}
fn candidate_extent(
    img: &Raster,
    source: &[u32],
    w: usize,
    y: usize,
    size: usize,
    start: usize,
    end: usize,
    paper: &Paper,
    mask: &[u16],
    base_x: usize,
    shadow: Option<u32>,
    text: String,
    advances: Vec<usize>,
    tracking: usize,
    extends: bool,
    extra_x: usize,
) -> Option<Line> {
    let h = img.image.height() as usize;
    // The full inferred paper must be visible on both sides, not just in
    // gaps selected by a guessed glyph. Shadow is geometrically checked.
    let (r, b) = (end + extra_x, y + size + usize::from(extends));
    if r > w || b > h {
        return None;
    }
    let pixel = |xx: usize, yy: usize| -> Option<u32> {
        (xx < w && yy < h && opaque(img, xx, yy)).then(|| source[yy * w + xx])
    };
    let height = b - y;
    let mut row_paper = paper[..size].to_vec();
    let mut window = None;
    let bilateral = if start >= MARGIN && r + MARGIN <= w {
        let mut v = row_paper.clone();
        if extends {
            v.push(source[(b - 1) * w + start - 1]);
        }
        if (start - MARGIN..start)
            .chain(r..r + MARGIN)
            .all(|xx| (0..height).all(|j| pixel(xx, y + j) == Some(v[j])))
        {
            row_paper = v;
            true
        } else {
            false
        }
    } else {
        false
    };
    if !bilateral {
        if extends {
            let [dl, dr] = window_top(pixel, w, y, start, paper[0])?;
            // Bottom colour is learned only from a raw blank column pair
            // continuing the pre-existing full-height paper vector.
            let mut possible = Vec::new();
            for x in dl..dr.saturating_sub(1) {
                if (0..size).all(|j| {
                    pixel(x, y + j) == Some(paper[j]) && pixel(x + 1, y + j) == Some(paper[j])
                }) {
                    if let Some(c) = pixel(x, b - 1).filter(|c| pixel(x + 1, b - 1) == Some(*c)) {
                        if !possible.contains(&c) {
                            possible.push(c);
                        }
                    }
                }
            }
            let mut proven = possible.into_iter().filter_map(|c| {
                let mut v = row_paper.clone();
                v.push(c);
                window_paper(pixel, w, [start, y, r, b], &v, size).map(|domain| (v, domain))
            });
            let (v, domain) = proven.next()?;
            if proven.next().is_some() {
                return None;
            }
            row_paper = v;
            window = Some(domain);
        } else {
            window = Some(window_paper(pixel, w, [start, y, r, b], &row_paper, size)?);
        }
    }
    let width = r - start;
    let mut raw = vec![0u8; 2 * width];
    let mut back = vec![];
    let mut ink = vec![];
    let mut foreground = vec![None; size];
    let mut shadow_seen = false;
    for j in 0..height {
        for x in start..r {
            let i = j * width + x - start;
            let value = source[(y + j) * w + x];
            if !opaque(img, x, y + j) {
                return None;
            }
            back.push(row_paper[j]);
            let glyph = j < size && x < end && mask[x - base_x] & (1 << j) != 0;
            let casts = shadow.is_some()
                && j > 0
                && x > start
                && x - 1 < end
                && mask[x - 1 - base_x] & (1 << (j - 1)) != 0;
            if glyph {
                if value == row_paper[j] || shadow == Some(value) {
                    return None;
                }
                if foreground[j].is_some_and(|old| old != value) {
                    return None;
                }
                foreground[j] = Some(value);
                raw[i / 8] |= 128 >> (i % 8);
                ink.push(value);
            } else if casts {
                if Some(value) != shadow || value == row_paper[j] {
                    return None;
                }
                shadow_seen = true;
            } else if value != row_paper[j] {
                return None;
            }
        }
    }
    if ink.is_empty() || (shadow.is_some() && !shadow_seen) {
        return None;
    }
    if window.is_some_and(|domain| {
        !window_boundary_not_ink(pixel, w, [start, y, r, b], domain, &ink, shadow)
    }) {
        return None;
    }

    // A nearby same-style mark is unresolved continuation, not a proven
    // independent field. Whitespace up to a cell width can occur within a
    // sentence. Known tracking is parsed before this check.
    for adjacent in [
        (start.saturating_sub(size + 2)..start)
            .rev()
            .collect::<Vec<_>>(),
        (r..(r + size + 2).min(w)).collect(),
    ] {
        for xx in adjacent {
            if window.is_some_and(|[l, r]| xx < l || xx >= r) {
                break;
            }
            let mut same_style = false;
            let mut nonpaper = 0;
            let first = source[y * w + xx];
            let mut constant = true;
            for j in 0..height {
                let v = source[(y + j) * w + xx];
                constant &= v == first;
                if v != row_paper[j] {
                    nonpaper += 1;
                    let main = foreground.get(j).copied().flatten() == Some(v);
                    // A shared shadow colour alone is not evidence of a
                    // neighbouring word. Verify the actual +1,+1 source
                    // of the shadow uses this row's original foreground.
                    let source_shadow = shadow == Some(v)
                        && j > 0
                        && xx > 0
                        && foreground.get(j - 1).copied().flatten()
                            == Some(source[(y + j - 1) * w + xx - 1]);
                    same_style |= main || source_shadow;
                }
            }
            if nonpaper == height && constant {
                // A genuine column wall extends past this font band. A
                // same-colour vertical glyph stroke within the band is not
                // enough to establish a separate visual field.
                let mut t = y;
                let mut b = y + height;
                while t > 0 && source[(t - 1) * w + xx] == first {
                    t -= 1;
                }
                while b < h && source[b * w + xx] == first {
                    b += 1;
                }
                if !same_style || b - t >= 2 * size {
                    break;
                }
            }
            if same_style {
                return None;
            }
            if nonpaper == height {
                break;
            }
        }
    }
    // A row with no source ink is not a palette observation. Fill it only
    // from the nearest observed row; never synthesize an unobserved colour.
    let rows = foreground
        .iter()
        .enumerate()
        .map(|(j, c)| {
            c.unwrap_or_else(|| {
                foreground
                    .iter()
                    .enumerate()
                    .filter_map(|(k, c)| c.map(|v| (j.abs_diff(k), v)))
                    .min_by_key(|p| p.0)
                    .unwrap()
                    .1
            })
        })
        .collect();
    Some(Line {
        area: [start as i32, y as i32, r as i32, b as i32],
        text,
        advances,
        rows,
        shadow,
        paper: back,
        mask: raw,
        ink,
        size,
        tracking,
        window,
    })
}
fn columns(
    source: &[u32],
    w: usize,
    y: usize,
    size: usize,
    left: usize,
    right: usize,
    paper: &Paper,
    shadow: Option<u32>,
) -> Vec<u16> {
    (left..right)
        .map(|x| {
            (0..size).fold(0u16, |m, j| {
                let v = source[(y + j) * w + x];
                m | u16::from(v != paper[j] && Some(v) != shadow) << j
            })
        })
        .collect()
}
fn unresolved_adjacent_glyph(
    cols: &[u16],
    start: usize,
    end: usize,
    size: usize,
    widths: &GlyphWidths<'_>,
    is_wall: impl Fn(usize, usize) -> bool,
) -> bool {
    let semantic = |c: char| {
        c == '\0'
            || c.is_alphanumeric()
            || matches!(c,'ぁ'..='ゖ'|'ァ'..='ヺ'|'一'..='鿿'|'ｦ'..='ﾝ')
    };
    let adjacent = |at: usize, width: usize, gap: usize, font: &HashMap<Vec<u16>, char>| {
        (!is_wall(at, width))
            .then(|| cols.get(at..at + width))
            .flatten()
            .and_then(|m| font.get(m))
            .is_some_and(|&c| semantic(c) || gap == 0)
    };
    for gap in 0..=size / 2 {
        for (width, font) in widths {
            if adjacent(end + gap, *width, gap, font) {
                return true;
            }
            if let Some(at) = start.checked_sub(gap + width) {
                if adjacent(at, *width, gap, font) {
                    return true;
                }
            }
        }
    }
    false
}
fn read_mask(
    img: &Raster,
    source: &[u32],
    w: usize,
    y: usize,
    size: usize,
    left: usize,
    right: usize,
    paper: &Paper,
    shadow: Option<u32>,
    widths: &GlyphWidths<'_>,
    out: &mut Vec<Line>,
) {
    let cols = columns(source, w, y, size, left, right, paper, shadow);
    let height = img.image.height() as usize;
    let is_wall = |at: usize, width: usize| -> bool {
        let Some(m) = cols.get(at..at + width) else {
            return false;
        };
        let mut n = 0;
        for (i, mask) in m.iter().enumerate() {
            if *mask == 0 {
                continue;
            }
            if *mask != (1u16 << size) - 1 {
                return false;
            }
            let xx = left + at + i;
            let color = source[y * w + xx];
            if (0..size).any(|j| source[(y + j) * w + xx] != color) {
                return false;
            }
            let mut t = y;
            let mut b = y + size;
            while t > 0 && source[(t - 1) * w + xx] == color {
                t -= 1;
            }
            while b < height && source[b * w + xx] == color {
                b += 1;
            }
            if b - t < 2 * size {
                return false;
            }
            n += 1;
        }
        n > 0
    };
    let mut offset = 0;
    while offset < cols.len() {
        // In a normal field the first glyph starts after background. Starting
        // in existing ink would allow a false suffix of an unrecognised word.
        if cols[offset] == 0 || offset > 0 && cols[offset - 1] != 0 {
            offset += 1;
            continue;
        }
        // GDI cells may have leading blank columns. Try each of at most two
        // before the first ink, while retaining the independent side proof.
        let first = offset;
        for pad in 0..=2.min(first) {
            let start = first - pad;
            if cols[start..first].iter().any(|v| *v != 0) {
                continue;
            }
            for tracking in 0..=2 {
                let mut x = start;
                let mut text = String::new();
                let mut advances: Vec<usize> = vec![];
                loop {
                    let previous = !advances.is_empty();
                    let gap = if previous { tracking } else { 0 };
                    if cols
                        .get(x..x + gap)
                        .is_none_or(|v| v.iter().any(|c| *c != 0))
                    {
                        break;
                    }
                    let at = x + gap;
                    let Some((advance, c)) = widths.iter().find_map(|(width, font)| {
                        let c = *font.get(cols.get(at..at + width)?)?;
                        (c != '\0').then_some((*width, c))
                    }) else {
                        break;
                    };
                    if previous {
                        *advances.last_mut().unwrap() += gap;
                    }
                    x = at + advance;
                    text.push(c);
                    advances.push(advance);
                }
                if !valid_japanese(&text)
                    || tracking != 0 && advances.len() < 3
                    || unresolved_adjacent_glyph(&cols, start, x, size, widths, &is_wall)
                {
                    continue;
                }
                if let Some(line) = candidate(
                    img,
                    source,
                    w,
                    y,
                    size,
                    left + start,
                    left + x,
                    paper,
                    &cols,
                    left,
                    shadow,
                    text,
                    advances,
                    tracking,
                ) {
                    out.push(line);
                }
            }
        }
        offset += 1;
    }
}
// Pair identical full-height blank columns on both sides of a candidate.
// A flat colour is one special case; row-wise colours can represent a
// System-style vertical gradient. We cap span/candidates to bound work on
// noisy texture atlases rather than enumerate unsupported backgrounds.
fn papers(source: &[u32], w: usize, y: usize, size: usize) -> Vec<(Paper, usize, usize)> {
    let mut anchors: HashMap<Paper, Vec<usize>> = HashMap::new();
    let mut run_start = None;
    for x in 1..=w {
        let equal =
            x < w && (0..size).all(|j| source[(y + j) * w + x] == source[(y + j) * w + x - 1]);
        if equal {
            run_start.get_or_insert(x - 1);
        } else if let Some(l) = run_start.take() {
            let mut p = [0; 12];
            for j in 0..size {
                p[j] = source[(y + j) * w + l];
            }
            anchors.entry(p).or_default().extend(l..x - 1);
        }
    }
    fn append_spans(
        p: Paper,
        starts: &[usize],
        spans: &mut Vec<(usize, Paper, usize, usize)>,
        size: usize,
    ) {
        let mut a = 0;
        while a < starts.len() {
            let mut b = a + 1;
            while b < starts.len()
                && starts[b] - starts[b - 1] <= MAX_SPAN
                && starts[b] - starts[a] <= MAX_SPAN
            {
                b += 1;
            }
            if b - a >= 2 {
                let (l, r) = (starts[a], starts[b - 1] + 2);
                if r - l >= size + 2 * MARGIN && starts[b - 1] - starts[a] > b - a - 1 {
                    spans.push((b - a, p, l, r));
                }
            }
            if b == starts.len() {
                break;
            }
            a = if b - a > 1 { b - 1 } else { b };
        }
    }
    let mut top_domains = vec![[0usize; 2]; w];
    let mut l = 0;
    while l < w {
        let mut r = l + 1;
        while r < w && source[y * w + r] == source[y * w + l] {
            r += 1;
        }
        top_domains[l..r].fill([l, r]);
        l = r;
    }
    let mut spans = vec![];
    for (p, starts) in anchors {
        append_spans(p, &starts, &mut spans, size);
        // Crossing an unrelated physical top stripe can bias the shadow
        // colour vote. Independently examine each same-paper domain using
        // raw top-row walls, not proposed characters or image/file names.
        let mut domains = BTreeMap::<[usize; 2], Vec<usize>>::new();
        for x in starts {
            let domain = top_domains[x];
            if domain[1] - domain[0] >= size + 2 * MARGIN {
                domains.entry(domain).or_default().push(x);
            }
        }
        if domains.len() > 1 {
            let ordered: Vec<_> = domains.iter().collect();
            for (i, (domain, local)) in ordered.iter().enumerate() {
                let [l, r] = **domain;
                let neighbour = [
                    i.checked_sub(1).map(|j| (ordered[j].0[1], l)),
                    ordered.get(i + 1).map(|j| (r, j.0[0])),
                ];
                // Only neighbouring top domains matter; distant unrelated
                // spans may not make a field independent by themselves.
                let separated = neighbour.into_iter().flatten().any(|(a, b)| {
                    let mut across = 0;
                    let height = source.len() / w;
                    for x in a..b {
                        if (0..size).all(|j| source[(y + j) * w + x] != p[j]) {
                            across += 1;
                            if across > size + 1 {
                                return true;
                            }
                            let c = source[y * w + x];
                            if (0..size).all(|j| source[(y + j) * w + x] == c) {
                                let mut t = y;
                                let mut b = y + size;
                                while t > 0 && source[(t - 1) * w + x] == c {
                                    t -= 1;
                                }
                                while b < height && source[b * w + x] == c {
                                    b += 1;
                                }
                                if b - t >= 2 * size {
                                    return true;
                                }
                            }
                        } else {
                            across = 0;
                        }
                    }
                    false
                });
                if separated {
                    append_spans(p, local, &mut spans, size);
                }
            }
        }
    }
    spans.sort_unstable();
    spans.dedup();
    spans.sort_unstable_by_key(|t| (std::cmp::Reverse(t.0), t.2, t.3, t.1));
    // Budget competing paper hypotheses at each column, never cap disjoint
    // windows just because another part of a wide image contains text.
    let mut occupied = vec![0usize; w];
    spans.retain(|&(_, _, l, r)| {
        if occupied[l..r].iter().any(|&n| n >= MAX_OVERLAPPING_PAPERS) {
            false
        } else {
            occupied[l..r].iter_mut().for_each(|n| *n += 1);
            true
        }
    });
    spans.into_iter().map(|(_, p, l, r)| (p, l, r)).collect()
}
pub(super) fn scan(
    img: &Raster,
    name: &str,
    fonts: &Fonts,
    legacy: &[([i32; 4], String)],
) -> Result<Vec<Value>> {
    let (w, h) = (img.image.width() as usize, img.image.height() as usize);
    let source = img.recognition_colors();
    if source.len() != w * h {
        return Ok(vec![]);
    }
    let uniform_rows: Vec<_> = source
        .chunks_exact(w)
        .map(|r| r.iter().all(|&c| c == r[0]))
        .collect();
    let mut results: Vec<Line> = vec![];
    for size in [12usize, 10, 8] {
        if size > h {
            continue;
        }
        let mut widths: Vec<_> = fonts
            .iter()
            .filter(|((s, _), _)| *s == size)
            .map(|((_, w), f)| (*w, f))
            .collect();
        widths.sort_unstable_by_key(|(w, _)| std::cmp::Reverse(*w));
        if widths.is_empty() {
            continue;
        }
        for y in 0..=h - size {
            if uniform_rows[y..y + size].iter().all(|u| *u) {
                continue;
            }
            let mut here = vec![];
            for (paper, mut left, mut right) in papers(&source, w, y, size) {
                if let Some([l, r]) =
                    window_top(|x, j| Some(source[j * w + x]), w, y, left, paper[0])
                {
                    if l <= left && r >= right {
                        left = l;
                        right = r;
                    }
                }
                // Flat uncontaminated source fields first. Optional shadow
                // trials are constrained by observed nonpaper colours.
                let mut freq: HashMap<u32, usize> = HashMap::new();
                let mut any = false;
                for x in left..right {
                    for j in 0..size {
                        let p = source[(y + j) * w + x];
                        if p != paper[j] {
                            *freq.entry(p).or_default() += 1;
                            any = true;
                        }
                    }
                }
                if !any {
                    continue;
                }
                read_mask(
                    img, &source, w, y, size, left, right, &paper, None, &widths, &mut here,
                );
                let mut choices: Vec<_> = freq
                    .iter()
                    .filter(|(_, n)| **n >= 5)
                    .map(|(c, n)| (std::cmp::Reverse(*n), *c))
                    .collect();
                choices.sort_unstable();
                choices.truncate(2);
                if choices.len() > 1 {
                    for (_, s) in choices {
                        read_mask(
                            img,
                            &source,
                            w,
                            y,
                            size,
                            left,
                            right,
                            &paper,
                            Some(s),
                            &widths,
                            &mut here,
                        );
                    }
                }
            }
            for c in here {
                if !legacy
                    .iter()
                    .any(|(a, text)| overlaps(*a, c.area) && (*a != c.area || *text != c.text))
                {
                    if let Some(existing) = results
                        .iter_mut()
                        .find(|r| overlaps(r.area, c.area) && equivalent(r, &c))
                    {
                        if (c.area[2] - c.area[0], c.area[0])
                            < (existing.area[2] - existing.area[0], existing.area[0])
                        {
                            *existing = c;
                        }
                    } else if !results.contains(&c) {
                        results.push(c);
                    }
                }
            }
        }
    }
    let keep: Vec<bool> = results
        .iter()
        .enumerate()
        .map(|(i, c)| {
            !results
                .iter()
                .enumerate()
                .any(|(j, b)| j != i && overlaps(c.area, b.area))
        })
        .collect();
    let mut results: Vec<_> = results
        .into_iter()
        .zip(keep)
        .filter_map(|(r, k)| k.then_some(r))
        .collect();
    results.sort_unstable_by_key(|r| (r.area[1], r.area[0]));
    Ok(results
        .into_iter()
        .filter_map(|r| r.layout(img, name).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(gradient: bool, shadow: bool, contamination: bool) -> (Raster, Fonts) {
        let (w, h) = (96, 30);
        // Narrow synthetic field in a contrasting surrounding image. The
        // synthetic glyphs are deliberately asymmetric to avoid accidental
        // recognition at another y or character boundary.
        let a = vec![
            0b0011011100,
            0b0110110110,
            0b0010111000,
            0b0011111100,
            0b0101011100,
            0,
        ];
        let b = vec![
            0b0101011100,
            0b0011101100,
            0b0001111100,
            0b0110101100,
            0b0010110100,
            0,
        ];
        let mut fonts = Fonts::new();
        insert(&mut fonts, 12, '通', a.clone());
        insert(&mut fonts, 12, '常', b.clone());
        let mut px = vec![0u8; w * h];
        for y in 4..24 {
            for x in 20..67 {
                px[y * w + x] = if gradient { (y % 3 + 1) as u8 } else { 1 };
            }
        }
        let masks: Vec<_> = a.into_iter().chain(b).collect();
        for (x, m) in masks.iter().enumerate() {
            for y in 0..12 {
                if m & (1 << y) != 0 && shadow {
                    px[(7 + y + 1) * w + 29 + x + 1] = 4;
                }
            }
        }
        for (x, m) in masks.iter().enumerate() {
            for y in 0..12 {
                if m & (1 << y) != 0 {
                    px[(7 + y) * w + 29 + x] = if gradient { (5 + y % 3) as u8 } else { 5 };
                }
            }
        }
        if contamination {
            px[10 * w + 33] = 8;
        }
        let f = tempfile::NamedTempFile::new().unwrap();
        let mut p = png::Encoder::new(f.reopen().unwrap(), w as u32, h as u32);
        p.set_color(png::ColorType::Indexed);
        p.set_depth(png::BitDepth::Eight);
        p.set_palette(
            (0..9)
                .flat_map(|v| [v * 23, v * 23, v * 23])
                .collect::<Vec<u8>>(),
        );
        p.write_header().unwrap().write_image_data(&px).unwrap();
        (Raster::read(f.path()).unwrap(), fonts)
    }
    #[test]
    fn independent_local_paper_recovers_exact_run() {
        let (img, fonts) = fixture(false, false, false);
        let rows = super::scan(&img, "test.png", &fonts, &[]).unwrap();
        let r = rows
            .iter()
            .find(|v| v["text"] == "通常")
            .expect("missing exact local run");
        assert_eq!(r["limits"], json!([29, 7, 41, 19]));
        assert_eq!(r["exact_local"], true);
    }
    #[test]
    fn independent_row_gradient_and_shifted_shadow() {
        let (img, fonts) = fixture(true, true, false);
        let rows = super::scan(&img, "test.png", &fonts, &[]).unwrap();
        let r = rows
            .iter()
            .find(|v| v["text"] == "通常")
            .expect("missing exact gradient/shadow run");
        assert_eq!(r["limits"], json!([29, 7, 42, 20]));
        assert_eq!(r["shadow"], 4);
        assert_eq!(r["source_ink_rows"].as_array().unwrap().len(), 12);
    }
    #[test]
    fn equal_ink_with_different_font_bearings_is_one_field() {
        let (img, mut fonts) = fixture(false, false, false);
        let mask = fonts
            .get(&(12, 6))
            .unwrap()
            .iter()
            .find_map(|(m, c)| (*c == '通').then_some(m.clone()))
            .unwrap();
        let mut padded = vec![0];
        padded.extend(mask);
        insert(&mut fonts, 12, '通', padded);
        let r = super::scan(&img, "test.png", &fonts, &[]).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["text"], "通常");
        assert_eq!(r[0]["limits"], json!([29, 7, 41, 19]));
    }
    #[test]
    fn disjoint_paper_hypotheses_are_not_globally_truncated() {
        let (w, h) = (640, 30);
        let mut px = vec![0u8; w * h];
        let a = vec![
            0b0011011100,
            0b0110110110,
            0b0010111000,
            0b0011111100,
            0b0101011100,
            0,
        ];
        let b = vec![
            0b0101011100,
            0b0011101100,
            0b0001111100,
            0b0110101100,
            0b0010110100,
            0,
        ];
        let mut fonts = Fonts::new();
        insert(&mut fonts, 12, '通', a.clone());
        insert(&mut fonts, 12, '常', b.clone());
        for i in 0..13 {
            let l = i * 48 + 5;
            for y in 4..24 {
                for x in l..l + 32 {
                    px[y * w + x] = 1 + i as u8;
                }
            }
            for (x, m) in a.iter().chain(&b).enumerate() {
                for y in 0..12 {
                    if m & (1 << y) != 0 {
                        px[(7 + y) * w + l + 9 + x] = 200;
                    }
                }
            }
        }
        let f = tempfile::NamedTempFile::new().unwrap();
        let mut e = png::Encoder::new(f.reopen().unwrap(), w as u32, h as u32);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()
            .unwrap()
            .write_image_data(&px.iter().flat_map(|&v| [v, v, v]).collect::<Vec<_>>())
            .unwrap();
        let r = super::scan(&Raster::read(f.path()).unwrap(), "13-panels", &fonts, &[]).unwrap();
        assert_eq!(r.len(), 13);
        assert!(r.iter().all(|v| v["text"] == "通常"));
    }
    #[test]
    fn unexpected_pixel_is_not_a_writable_glyph() {
        let (img, fonts) = fixture(true, true, true);
        let rows = super::scan(&img, "test.png", &fonts, &[]).unwrap();
        assert!(rows.is_empty());
    }
}

// Independent constructed controls: physical paper domains, absolute ink and
// source reconstruction, and complete semantic runs with sparse connectors.
#[cfg(test)]
mod d_physical_domains {
    use super::*;

    const H: usize = 42;
    const W: usize = 224;
    const Y: usize = 13;
    const SIZE: usize = 12;
    const SHADOW: u8 = 8;

    fn glyphs() -> [Vec<u16>; 4] {
        [
            vec![
                0b0011011100,
                0b0110110110,
                0b0010111000,
                0b0011111100,
                0b0101011100,
                0,
            ],
            vec![
                0b0101011100,
                0b0011101100,
                0b0001111100,
                0b0110101100,
                0b0010110100,
                0,
            ],
            vec![
                0b0010101110,
                0b0110100110,
                0b0100011010,
                0b0111110100,
                0b0000111000,
                0,
            ],
            vec![
                0b0111011000,
                0b0010110100,
                0b0101111100,
                0b0010110010,
                0b0111101010,
                0,
            ],
        ]
    }

    fn make_rgb(px: &[u8]) -> Raster {
        let f = tempfile::NamedTempFile::new().unwrap();
        let mut encoder = png::Encoder::new(f.reopen().unwrap(), W as u32, H as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let raw: Vec<_> = px.iter().flat_map(|&v| [v, v, v]).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&raw)
            .unwrap();
        Raster::read(f.path()).unwrap()
    }

    fn paper(y: usize) -> u8 {
        1 + ((y / 2) % 6) as u8
    }
    fn panel(px: &mut [u8], l: usize, r: usize) {
        for y in 4..38 {
            for x in l..r {
                px[y * W + x] = paper(y);
            }
        }
    }
    fn paint(px: &mut [u8], x0: usize, masks: &[Vec<u16>], shadow: bool) {
        let cols: Vec<_> = masks.iter().flatten().copied().collect();
        if shadow {
            for (x, &m) in cols.iter().enumerate() {
                for y in 0..SIZE {
                    if m & (1 << y) != 0 {
                        px[(Y + y + 1) * W + x0 + x + 1] = SHADOW;
                    }
                }
            }
        }
        for (x, &m) in cols.iter().enumerate() {
            for y in 0..SIZE {
                if m & (1 << y) != 0 {
                    px[(Y + y) * W + x0 + x] = 40 + y as u8;
                }
            }
        }
    }
    fn bank() -> (Fonts, [Vec<u16>; 4]) {
        let gs = glyphs();
        let mut table = Fonts::new();
        for (ch, mask) in ['通', '常', '行', '動'].into_iter().zip(&gs) {
            insert(&mut table, SIZE, ch, mask.clone());
        }
        (table, gs)
    }

    /// Each field has exactly the same independently repeatable row paper
    /// and per-row ink style. The foreign 48-pixel domain between them has two
    /// high-frequency colors, so selecting global top2 shadow hypotheses
    /// incorrectly omits the common genuine shadow color.
    fn separated(contaminated: bool) -> (Raster, Fonts) {
        let (fonts, gs) = bank();
        let mut px = vec![0u8; W * H];
        panel(&mut px, 12, 88);
        panel(&mut px, 136, 212);
        for y in 4..38 {
            for x in 88..136 {
                px[y * W + x] = if x < 112 { 70 } else { 71 };
            }
        }
        paint(&mut px, 35, &gs[0..2], true);
        paint(&mut px, 159, &gs[2..4], true);
        if contaminated {
            // One source-paper point inside the first field that is neither
            // original glyph nor its (+1,+1) shadow.
            let (x, y) = (Y + 3..Y + 10)
                .flat_map(|y| (35..47).map(move |x| (x, y)))
                .find(|&(x, y)| px[y * W + x] == paper(y))
                .unwrap();
            // Deliberately keep the top-row physical-domain evidence intact.
            px[y * W + x] = 99;
        }
        (make_rgb(&px), fonts)
    }

    fn boxes(rows: &[Value]) -> Vec<(String, [i32; 4])> {
        rows.iter()
            .map(|r| {
                (
                    r["text"].as_str().unwrap().to_owned(),
                    serde_json::from_value(r["limits"].clone()).unwrap(),
                )
            })
            .collect()
    }

    fn decode(v: &Value) -> Vec<u8> {
        use std::io::Read;
        let s = v.as_str().unwrap();
        let packed: Vec<_> = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect();
        let mut bytes = vec![];
        flate2::read::ZlibDecoder::new(packed.as_slice())
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }
    fn assert_source_reconstruction(img: &Raster, r: &Value, expected_cols: &[u16]) {
        let bounds: [i32; 4] = serde_json::from_value(r["limits"].clone()).unwrap();
        let [l, t, rr, b] = bounds;
        let (w, h) = ((rr - l) as usize, (b - t) as usize);
        let p = decode(&r["source_background"]);
        let mask = decode(&r["ink"]);
        let ink = decode(&r["ink_palette"]);
        let palette = r["local_colors"].as_array().unwrap();
        let shadow = r["shadow"].as_u64().map(|v| v as u8);
        let bit = |k: usize| mask[k / 8] & (128 >> (k % 8)) != 0;
        assert_eq!(p.len(), w * h);
        let mut n = 0;
        for y in 0..h {
            for x in 0..w {
                let k = y * w + x;
                let expected = expected_cols
                    .get(x)
                    .is_some_and(|m| y < SIZE && m & (1 << y) != 0);
                assert_eq!(
                    bit(k),
                    expected,
                    "absolute original ink mismatch at {},{}",
                    l + x as i32,
                    t + y as i32
                );
                let v = if bit(k) {
                    let c = ink[n];
                    n += 1;
                    c
                } else if let Some(c) = shadow.filter(|_| x > 0 && y > 0 && bit(k - w - 1)) {
                    c
                } else {
                    p[k]
                };
                assert_eq!(
                    img.image
                        .get_pixel(l as u32 + x as u32, t as u32 + y as u32)
                        .0,
                    (palette[v as usize].as_u64().unwrap() as u32).to_le_bytes(),
                    "source exact reconstruction differed at {},{}",
                    l + x as i32,
                    t + y as i32
                );
            }
        }
        assert_eq!(n, ink.len());
    }

    fn assert_shadow_fields(img: &Raster, rows: &[Value], expected: &[(&str, [i32; 4])]) {
        let actual = boxes(rows);
        assert_eq!(
            actual.len(),
            expected.len(),
            "unexpected candidate count: {actual:?}"
        );
        for (i, ((text, box_xyxy), (expected_text, base))) in
            actual.iter().zip(expected).enumerate()
        {
            assert_eq!(text, expected_text);
            let [l, t, r, b] = *box_xyxy;
            assert_eq!([l, t], [base[0], base[1]]);
            assert!((base[2]..=base[2] + 1).contains(&r));
            assert!((base[3]..=base[3] + 1).contains(&b));
            // These synthetic glyphs never cast ink into an extra right or
            // bottom row. Reserving that single row for translated glyphs is
            // allowed only if every added source pixel is exact original paper.
            for y in t..b {
                for x in l..r {
                    if x >= base[2] || y >= base[3] {
                        assert_eq!(
                            img.image.get_pixel(x as u32, y as u32).0,
                            [paper(y as usize), paper(y as usize), paper(y as usize), 255]
                        );
                    }
                }
            }
            let g = glyphs();
            let cols: Vec<_> = match expected_text {
                &"通常" => g[..2].iter().flatten().copied().collect(),
                &"行動" => g[2..].iter().flatten().copied().collect(),
                &"通常行動" => g.iter().flatten().copied().collect(),
                _ => unreachable!(),
            };
            assert_source_reconstruction(img, &rows[i], &cols);
            let shadow = rows[i]["shadow"].as_u64().unwrap() as usize;
            let palette = rows[i]["local_colors"].as_array().unwrap();
            assert_eq!(
                (palette[shadow].as_u64().unwrap() as u32).to_le_bytes(),
                [SHADOW, SHADOW, SHADOW, 255]
            );
        }
    }

    #[test]
    fn separated_same_paper_two_hidden_shadow_ranks() {
        let (img, fonts) = separated(false);
        let pixels = img.recognition_colors();
        let frequencies = |l: usize, r: usize| {
            let mut counts = HashMap::new();
            for x in l..r {
                for j in 0..SIZE {
                    let value = pixels[(Y + j) * W + x].to_le_bytes()[0];
                    if value != paper(Y + j) {
                        *counts.entry(value).or_insert(0usize) += 1;
                    }
                }
            }
            let mut ordered = counts
                .into_iter()
                .map(|(v, n)| (std::cmp::Reverse(n), v))
                .collect::<Vec<_>>();
            ordered.sort_unstable();
            ordered
        };
        let global = frequencies(12, 212);
        let left = frequencies(12, 88);
        let right = frequencies(136, 212);
        println!(
            "frequency ranks global={:?} left={:?} right={:?}",
            &global[..3],
            left[0],
            right[0]
        );
        assert_eq!([global[0].1, global[1].1, global[2].1], [70, 71, SHADOW]);
        assert_eq!(left[0].1, SHADOW);
        assert_eq!(right[0].1, SHADOW);
        let rows = super::scan(&img, "synthetic", &fonts, &[]).unwrap();
        println!("independent same-paper fields {:?}", boxes(&rows));
        assert_shadow_fields(
            &img,
            &rows,
            &[
                ("通常", [35, Y as i32, 47, Y as i32 + 12]),
                ("行動", [159, Y as i32, 171, Y as i32 + 12]),
            ],
        );
    }
    #[test]
    fn separated_same_paper_one_contaminated_field_rejected() {
        let (img, fonts) = separated(true);
        let rows = super::scan(&img, "synthetic", &fonts, &[]).unwrap();
        println!("one-point contaminated {:?}", boxes(&rows));
        assert_shadow_fields(
            &img,
            &rows,
            &[("行動", [159, Y as i32, 171, Y as i32 + 12])],
        );
    }
    #[test]
    fn uninterrupted_paper_full_word_not_split() {
        let (fonts, gs) = bank();
        let mut px = vec![0u8; W * H];
        panel(&mut px, 12, 212);
        // No physical divider; a single continuous four-character word.
        paint(&mut px, 89, &gs, true);
        let img = make_rgb(&px);
        let rows = super::scan(&img, "synthetic", &fonts, &[]).unwrap();
        println!("one uninterrupted field {:?}", boxes(&rows));
        assert_shadow_fields(
            &img,
            &rows,
            &[("通常行動", [89, Y as i32, 113, Y as i32 + 12])],
        );
    }

    fn hyphens(text: &str, unknown_suffix: bool) -> (Raster, Fonts) {
        let gs = glyphs();
        let hyphen = vec![0b0001000000, 0b0001000000, 0b0001000000, 0];
        let mut lookup = HashMap::new();
        for (c, m) in [
            ('モ', gs[0].clone()),
            ('通', gs[0].clone()),
            ('常', gs[1].clone()),
            ('行', gs[2].clone()),
            ('動', gs[3].clone()),
            ('-', hyphen),
            ('3', gs[1].clone()),
            ('9', gs[2].clone()),
            ('b', gs[3].clone()),
        ] {
            lookup.insert(c, m);
        }
        let mut fonts = Fonts::new();
        for c in text.chars().collect::<std::collections::BTreeSet<_>>() {
            insert(&mut fonts, SIZE, c, lookup[&c].clone());
        }
        let mut px = vec![0u8; W * H];
        panel(&mut px, 12, 212);
        let ms: Vec<_> = text.chars().map(|c| lookup[&c].clone()).collect();
        let len: usize = ms.iter().map(|m| m.len()).sum();
        paint(&mut px, 76, &ms, false);
        if unknown_suffix {
            let x = 76 + len + 4;
            for j in 2..SIZE - 1 {
                px[(Y + j) * W + x] = 40 + j as u8;
            }
            px[(Y + 4) * W + x + 1] = 44;
        }
        (make_rgb(&px), fonts)
    }
    #[test]
    fn sparse_hyphen_inside_complete_japanese_alnum_run() {
        let (img, fonts) = hyphens("通常-行動", false);
        let rows = super::scan(&img, "synthetic", &fonts, &[]).unwrap();
        println!("sparse hyphen connector {:?}", boxes(&rows));
        assert_eq!(
            boxes(&rows),
            vec![("通常-行動".into(), [76, Y as i32, 104, Y as i32 + 12])]
        );
        let g = glyphs();
        let cols: Vec<_> = g[0]
            .iter()
            .chain(&g[1])
            .chain([0b0001000000, 0b0001000000, 0b0001000000, 0].iter())
            .chain(&g[2])
            .chain(&g[3])
            .copied()
            .collect();
        assert_source_reconstruction(&img, &rows[0], &cols);
    }
    #[test]
    fn exact_neighbour_symbol_requires_real_tall_wall_to_be_a_divider() {
        let (mut f, g) = bank();
        insert(
            &mut f,
            SIZE,
            '┃',
            vec![0, 0, 0, 0, 0xfff, 0xfff, 0, 0, 0, 0, 0, 0],
        );
        for tall in [true, false] {
            let mut px = vec![0u8; W * H];
            panel(&mut px, 12, 212);
            for y in if tall { 4..38 } else { Y..Y + SIZE } {
                px[y * W + 68] = 70;
                px[y * W + 69] = 71;
            }
            paint(&mut px, 76, &g[0..2], false);
            let img = make_rgb(&px);
            let rows = super::scan(&img, "synthetic", &f, &[]).unwrap();
            if tall {
                assert_eq!(
                    boxes(&rows),
                    vec![("通常".into(), [76, Y as i32, 88, Y as i32 + 12])]
                );
            } else {
                assert!(
                    rows.is_empty(),
                    "short exact neighbour symbol is not a verified wall"
                );
            }
        }
    }
    #[test]
    fn sparse_hyphen_no_semantic_seed_or_unknown_suffix() {
        for (text, adjacent) in [
            ("-", false),
            ("モ-", false),
            ("モ-39b", false),
            ("通常-行動", true),
        ] {
            let (img, fonts) = hyphens(text, adjacent);
            let rows = super::scan(&img, "synthetic", &fonts, &[]).unwrap();
            println!(
                "sparse negative {text} unknown={adjacent} {:?}",
                boxes(&rows)
            );
            assert!(rows.is_empty());
        }
    }
}
