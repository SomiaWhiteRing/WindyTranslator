//! Recover exact text runs where the paper can be inferred from neighbouring
//! blank columns, independently of any glyphs. Never infer a colour under
//! unknown artwork, and require the entire original cell and shadow to agree.
use super::*;

type Paper = [u32; 12];
type GlyphWidths<'a> = [(usize, &'a HashMap<Vec<u16>, char>)];
const MAX_SPAN: usize = 512;
const MAX_PAPERS: usize = 12;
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
            "source_ink_rows":rows,"shadow":shadow,"atlas":null,"styles":{},
            "limits":self.area,"placement":{"align":"left","bounds":self.area},
            "exact_local":true
        });
        if let Some(colors) = local {
            result["local_colors"] = json!(colors);
        }
        Ok(result)
    }
}
pub(super) fn valid_japanese(text: &str) -> bool {
    let jp = text
        .chars()
        .filter(|c| matches!(*c,'ぁ'..='ヿ'|'一'..='鿿'|'ｦ'..='ﾟ'))
        .count();
    let alnum = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, 'Ａ'..='Ｚ'|'ａ'..='ｚ'|'０'..='９'))
        .count();
    jp >= 2 || jp >= 1 && alnum >= 1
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
) -> Option<Line> {
    let h = img.image.height() as usize;
    // The full inferred paper must be visible on both sides, not just in
    // gaps selected by a guessed glyph. Shadow is geometrically checked.
    let extends =
        shadow.is_some() && (start..end).any(|x| mask[x - base_x] & (1 << (size - 1)) != 0);
    let extra_x = usize::from(shadow.is_some() && mask[end - 1 - base_x] != 0);
    let (r, b) = (end + extra_x, y + size + usize::from(extends));
    if start < MARGIN || r + MARGIN > w || b > h {
        return None;
    }
    let mut row_paper = paper[..size].to_vec();
    if extends {
        row_paper.push(source[(b - 1) * w + start - 1]);
    }
    let height = b - y;
    for x in start - MARGIN..start {
        for j in 0..height {
            if source[(y + j) * w + x] != row_paper[j] || !opaque(img, x, y + j) {
                return None;
            }
        }
    }
    for x in r..r + MARGIN {
        for j in 0..height {
            if source[(y + j) * w + x] != row_paper[j] || !opaque(img, x, y + j) {
                return None;
            }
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
    for j in 0..height {
        for xx in (start.saturating_sub(3)..start).chain(r..(r + 3).min(w)) {
            let v = source[(y + j) * w + xx];
            if v != row_paper[j]
                && (shadow == Some(v) || foreground.get(j).copied().flatten() == Some(v))
            {
                return None;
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
            let mut x = start;
            let mut text = String::new();
            let mut advances = Vec::new();
            while let Some((advance, c)) = widths.iter().find_map(|(width, font)| {
                let c = *font.get(cols.get(x..x + width)?)?;
                (c != '\0').then_some((*width, c))
            }) {
                x += advance;
                text.push(c);
                advances.push(advance);
            }
            if !valid_japanese(&text) {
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
            ) {
                out.push(line);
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
    let mut previous = None;
    for x in 0..w {
        let mut p = [0; 12];
        for j in 0..size {
            p[j] = source[(y + j) * w + x];
        }
        if previous == Some(p) {
            anchors.entry(p).or_default().push(x - 1);
        }
        previous = Some(p);
    }
    let mut spans = vec![];
    for (p, starts) in anchors {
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
    spans.sort_unstable_by_key(|t| (std::cmp::Reverse(t.0), t.2, t.3, t.1));
    spans.truncate(MAX_PAPERS);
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
    let mut results = vec![];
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
            let mut here = vec![];
            for (paper, left, right) in papers(&source, w, y, size) {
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
                    && !results.contains(&c)
                {
                    results.push(c);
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
        assert_eq!(r["limits"], json!([29, 7, 41, 19]));
        assert_eq!(r["shadow"], 4);
        assert_eq!(r["source_ink_rows"].as_array().unwrap().len(), 12);
    }
    #[test]
    fn unexpected_pixel_is_not_a_writable_glyph() {
        let (img, fonts) = fixture(true, true, true);
        let rows = super::scan(&img, "test.png", &fonts, &[]).unwrap();
        assert!(rows.is_empty());
    }
}
