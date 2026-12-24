//! Direct transcription of f788 `rm_small_text.py` glyph and font-index stages.
//! Ordered Python dicts are IndexMaps; duplicate alternatives are retained
//! wherever the original `append` did not explicitly suppress them.
use super::types::{Matrix, Shape, Variant};
use anyhow::{anyhow, bail, Context, Result};
use freetype::{bitmap::PixelMode, face::LoadFlag, Face, Library};
use indexmap::IndexMap;
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    io::Read,
    path::Path,
    sync::Arc,
};
use unicode_general_category::{get_general_category as category, GeneralCategory as Gc};
use unicode_normalization::UnicodeNormalization;

const SYMBOLS: &str = "+＋－×÷≠=＝<>＜＞≦≧~～%％○☆★→↓↑←●◎△□■◆∞♪";
pub(crate) fn is_japanese(c: char) -> bool {
    matches!(c,'\u{3041}'..='\u{3096}'|'\u{309d}'..='\u{309f}'|'\u{30a1}'..='\u{30fa}'|'\u{30fd}'..='\u{30ff}'|'\u{31f0}'..='\u{31ff}'|'\u{ff66}'..='\u{ff9d}'|'\u{3400}'..='\u{9fff}')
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
fn decimal(c: char) -> bool {
    category(c) == Gc::DecimalNumber
}
fn accepted(c: char) -> bool {
    alpha(c)
        || matches!(
            category(c),
            Gc::DecimalNumber
                | Gc::LetterNumber
                | Gc::OtherNumber
                | Gc::ConnectorPunctuation
                | Gc::DashPunctuation
                | Gc::OpenPunctuation
                | Gc::ClosePunctuation
                | Gc::InitialPunctuation
                | Gc::FinalPunctuation
                | Gc::OtherPunctuation
                | Gc::CurrencySymbol
        )
        || SYMBOLS.contains(c)
}
fn printable(c: char) -> bool {
    c == ' '
        || !matches!(
            category(c),
            Gc::Control
                | Gc::Format
                | Gc::PrivateUse
                | Gc::Surrogate
                | Gc::Unassigned
                | Gc::LineSeparator
                | Gc::ParagraphSeparator
                | Gc::SpaceSeparator
        )
}
fn nfkc(c: char) -> String {
    c.to_string().nfkc().collect()
}
fn cols_bytes(cols: &[u16]) -> Vec<u8> {
    cols.iter().flat_map(|&c| c.to_le_bytes()).collect()
}
fn bytes_cols(cols: &[u8]) -> Vec<u16> {
    cols.chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect()
}
fn matrix_cols(cell: &Matrix<u8>, left: usize, right: usize) -> Vec<u16> {
    (left..right)
        .map(|x| (0..cell.height).fold(0u16, |v, y| v | (u16::from(cell[(y, x)]) << y)))
        .collect()
}
fn cols_matrix(height: usize, cols: &[u16]) -> Matrix<u8> {
    Matrix {
        height,
        width: cols.len(),
        data: (0..height)
            .flat_map(|y| cols.iter().map(move |&c| ((c >> y) & 1) as u8))
            .collect(),
    }
}
fn tight(cell: &Matrix<u8>) -> Option<(usize, usize)> {
    let l = (0..cell.width).find(|&x| (0..cell.height).any(|y| cell[(y, x)] != 0))?;
    let r = (0..cell.width).rfind(|&x| (0..cell.height).any(|y| cell[(y, x)] != 0))? + 1;
    Some((l, r))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyGlyphCell {
    pub face: u8,
    pub ch: char,
    pub cell: Matrix<u8>,
}
// Original Python `_glyphs` enumerates the whole printable CP932 repertoire;
// the narrower shape character filter belongs in `_font_shapes`, not here.
fn chars_cp932() -> Vec<char> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for code in (32u16..256).chain(0x8100..0xfd00) {
        let b = code.to_be_bytes();
        let Some(t) = encoding_rs::SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(&b[usize::from(code < 256)..])
        else {
            continue;
        };
        let mut it = t.chars();
        let Some(c) = it.next() else { continue };
        if it.next().is_none() && printable(c) && !c.is_whitespace() && seen.insert(c) {
            out.push(c);
        }
    }
    out
}
fn ft_pixel(x: i64) -> i64 {
    (x + 32) >> 6
}
fn python_round_26_6(x: i64) -> i64 {
    let n = x.div_euclid(64);
    let r = x.rem_euclid(64);
    if r > 32 || r == 32 && n % 2 != 0 {
        n + 1
    } else {
        n
    }
}
/// Same previously measured Pillow BASIC getmask2/getlength primitive. Old
/// `_glyphs` does not filter a missing cmap entry or trim bearing; load index
/// zero naturally when the original font supplies its missing-glyph bitmap.
fn freetype_cell(face: &Face, height: usize, ch: char) -> Result<Option<Matrix<u8>>> {
    face.load_char(ch as usize, LoadFlag::DEFAULT)
        .map_err(|e| anyhow!("font advance: {e:?}"))?;
    let advance_26_6 = face.glyph().metrics().horiAdvance as i64;
    let advance = python_round_26_6(advance_26_6);
    if advance <= 0 {
        return Ok(None);
    }
    face.load_char(ch as usize, LoadFlag::TARGET_MONO)
        .map_err(|e| anyhow!("font glyph: {e:?}"))?;
    let slot = face.glyph();
    let bbox = slot
        .get_glyph()
        .map_err(|e| anyhow!("font bounds: {e:?}"))?
        .get_cbox(freetype::ffi::FT_GLYPH_BBOX_PIXELS);
    let xmin = (bbox.xMin as i64).min(0);
    let xmax = (bbox.xMax as i64).max(0).max(ft_pixel(advance_26_6));
    let ymin = (bbox.yMin as i64).min(0);
    let ymax = (bbox.yMax as i64).max(0);
    let ascender = ft_pixel(
        face.size_metrics()
            .context("font size metrics unavailable")?
            .ascender as i64,
    );
    let mask_width = xmax - xmin;
    let mask_height = ymax - ymin;
    if mask_width <= 0 || mask_height <= 0 {
        return Ok(None);
    }
    face.load_char(ch as usize, LoadFlag::TARGET_MONO | LoadFlag::RENDER)
        .map_err(|e| anyhow!("font monochrome render: {e:?}"))?;
    let slot = face.glyph();
    let bx = slot.bitmap_left() as i64;
    let by = slot.bitmap_top() as i64;
    let mask_x = bx - bx.min(0);
    let mask_y = by.max(0) - by;
    let cell_x = xmin + mask_x;
    let cell_y = ascender - ymax - 1 + mask_y;
    let bitmap = slot.bitmap();
    let mode = bitmap
        .pixel_mode()
        .map_err(|e| anyhow!("font pixel mode: {e:?}"))?;
    let pitch = bitmap.pitch();
    let mut out = Matrix::filled(advance as usize, height, 0u8);
    if bitmap.width() <= 0 || bitmap.rows() <= 0 {
        return Ok(Some(out));
    }
    if pitch <= 0 {
        bail!("unsupported negative-pitch real source font bitmap")
    }
    let data = bitmap.buffer();
    let stride = pitch as usize;
    for y in 0..bitmap.rows() as usize {
        if mask_y + y as i64 >= mask_height
            || cell_y + (y as i64) < 0
            || cell_y + y as i64 >= height as i64
        {
            continue;
        }
        let raw = &data[y * stride..(y + 1) * stride];
        for x in 0..bitmap.width() as usize {
            if mask_x + x as i64 >= mask_width
                || cell_x + (x as i64) < 0
                || cell_x + x as i64 >= advance
            {
                continue;
            }
            let bit = match mode {
                PixelMode::Mono => raw.get(x / 8).copied().unwrap_or(0) & (0x80 >> (x % 8)),
                PixelMode::Gray2 => (raw.get(x / 4).copied().unwrap_or(0) >> (6 - 2 * (x % 4))) & 3,
                PixelMode::Gray4 => {
                    (raw.get(x / 2).copied().unwrap_or(0) >> (4 - 4 * (x % 2))) & 15
                }
                PixelMode::Gray => raw.get(x).copied().unwrap_or(0),
                _ => bail!("unsupported real glyph pixel mode"),
            };
            if bit != 0 {
                out[((cell_y + y as i64) as usize, (cell_x + x as i64) as usize)] = 1;
            }
        }
    }
    Ok(Some(out))
}
pub(crate) fn glyph_cells(
    modules: &Path,
    wanted: Option<&HashSet<char>>,
) -> Result<Vec<LegacyGlyphCell>> {
    let mut cells = Vec::new();
    let path = modules.join("PictureFonts/misaki-gothic.zip");
    let mut z = zip::ZipArchive::new(
        std::fs::File::open(&path).with_context(|| format!("font archive {}", path.display()))?,
    )?;
    for ed in ["2021", "2012"] {
        let mut bytes = Vec::new();
        z.by_name(&format!("{ed}.columns"))?
            .read_to_end(&mut bytes)?;
        ensure_mult(&bytes, 13)?;
        for row in bytes.chunks_exact(13) {
            let ch = char::from_u32(u32::from_le_bytes(row[..4].try_into()?))
                .context("invalid Misaki codepoint")?;
            let n = usize::from(row[4]).min(8);
            if n == 0 || wanted.is_some_and(|s| !s.contains(&ch)) {
                continue;
            }
            let cols = row[5..5 + n]
                .iter()
                .map(|b| u16::from(b.reverse_bits()))
                .collect::<Vec<_>>();
            cells.push(LegacyGlyphCell {
                face: 0,
                ch,
                cell: cols_matrix(8, &cols),
            });
        }
    }
    let folder = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:/Windows".into())
        .join("Fonts");
    let specs = [
        ("msgothic.ttc", 0isize, 10usize),
        ("msgothic.ttc", 0, 12),
        ("msgothic.ttc", 2, 12),
        ("msmincho.ttc", 0, 12),
    ];
    let library = Library::init().map_err(|e| anyhow!("FreeType: {e:?}"))?;
    let chars = chars_cp932();
    for (i, (name, index, height)) in specs.into_iter().enumerate() {
        let p = folder.join(name);
        if !p.is_file() {
            continue;
        }
        let face = library
            .new_face(&p, index)
            .map_err(|e| anyhow!("font face: {e:?}"))?;
        face.set_pixel_sizes(0, height as u32)
            .map_err(|e| anyhow!("font size: {e:?}"))?;
        for &ch in &chars {
            if wanted.is_some_and(|s| !s.contains(&ch)) {
                continue;
            }
            if let Some(cell) = freetype_cell(&face, height, ch)? {
                cells.push(LegacyGlyphCell {
                    face: (i + 1) as u8,
                    ch,
                    cell,
                });
            }
        }
    }
    Ok(cells)
}
fn ensure_mult(b: &[u8], n: usize) -> Result<()> {
    if b.len() % n != 0 {
        bail!("legacy font column bytes truncated")
    }
    Ok(())
}

// f788 `_narrow_masks`: the Cartesian product order is observable through
// fallback insertion, including repeated identical cuts in the 12px case.
fn narrow_masks(columns: &[u16], height: usize, half: bool) -> Vec<Vec<u16>> {
    let mut out = vec![];
    if height == 8 || half {
        let mut runs: Vec<(u16, usize)> = vec![];
        for &c in columns {
            if let Some(last) = runs.last_mut().filter(|v| v.0 == c) {
                last.1 += 1
            } else {
                runs.push((c, 1))
            }
        }
        fn rec(
            r: &[(u16, usize)],
            i: usize,
            tmp: &mut Vec<u16>,
            n: usize,
            out: &mut Vec<Vec<u16>>,
        ) {
            if i == r.len() {
                if (4..n).contains(&tmp.len()) {
                    out.push(tmp.clone())
                }
                return;
            }
            let (c, count) = r[i];
            let start = tmp.len();
            for width in if c == 0 { count..=count } else { 1..=count } {
                tmp.resize(start + width, c);
                rec(r, i + 1, tmp, n, out);
                tmp.truncate(start);
            }
        }
        rec(&runs, 0, &mut vec![], columns.len(), &mut out);
    } else if height == 12 && columns.len() >= 7 {
        for i in 1..columns.len() {
            if columns[i] == columns[i - 1] {
                let mut m = columns.to_vec();
                m.remove(i);
                out.push(m)
            }
        }
    }
    out
}
fn imprint(cell: &Matrix<u8>) -> Matrix<u8> {
    let mut d = Matrix::filled(cell.width, cell.height, 0);
    for y in 1..cell.height {
        for x in 1..cell.width {
            d[(y, x)] = 2 * cell[(y - 1, x - 1)];
        }
    }
    for (y, x) in cell.coords() {
        if cell[(y, x)] != 0 {
            d[(y, x)] = 1
        }
    }
    d
}
fn strokes(cell: &Matrix<u8>) -> Option<(usize, usize, Vec<usize>, Vec<u32>)> {
    let (l, r) = tight(cell)?;
    let top = (0..cell.height).find(|&y| cell.row(y).iter().any(|&v| v != 0))?;
    let bot = (0..cell.height).rfind(|&y| cell.row(y).iter().any(|&v| v != 0))? + 1;
    let rows = (top..bot)
        .map(|y| (l..r).fold(0u32, |v, x| v | (u32::from(cell[(y, x)]) << (x - l))))
        .collect::<Vec<_>>();
    let mut order = vec![];
    let mut ends = vec![];
    for b in rows {
        let a = b & !(b << 1);
        let n = a.count_ones() as usize;
        if order.last() != Some(&n) {
            order.push(n)
        }
        ends.push(a | ((b & !(b >> 1)) << 16));
    }
    Some((bot - top, r - l, order, ends))
}
fn crossbars(cell: &Matrix<u8>, left: usize, right: usize) -> Vec<Vec<u8>> {
    let h = cell.height;
    let rows = (0..h)
        .map(|y| (0..cell.width).fold(0u32, |v, x| v | (u32::from(cell[(y, x)]) << x)))
        .collect::<Vec<_>>();
    let mut out = vec![];
    for y in 2..h.saturating_sub(2) {
        let stem = rows[y - 1];
        if stem != 0
            && rows[y - 2] == stem
            && rows[y + 1] == stem
            && rows[y + 2] == stem
            && rows[y] & stem == stem
            && rows[y].count_ones() as usize >= h / 2
        {
            for yy in [y - 1, y + 1] {
                let mut moved = cell.clone();
                for x in left..right {
                    let a = moved[(y, x)];
                    moved[(y, x)] = moved[(yy, x)];
                    moved[(yy, x)] = a;
                }
                out.push(cols_bytes(&matrix_cols(&moved, left, right)));
            }
        }
    }
    out
}
type ShapeMap = IndexMap<(usize, Vec<u8>), Vec<Variant>>;
type Initials = IndexMap<(u8, Vec<u8>), Option<char>>;
type Runs = IndexMap<(usize, usize, usize, Vec<usize>), HashSet<(char, Vec<u32>)>>;
type Digits = IndexMap<Vec<u8>, char>;
fn edge_shapes(
    v: &Variant,
    cell: &Matrix<u8>,
    cols: &[u16],
    fallback: &mut ShapeMap,
    clipped: &mut ShapeMap,
    runs: &mut Runs,
) {
    let h = cell.height;
    let advance = cell.width;
    let ch = v.ch;
    let left = v.bearing as usize;
    if h == 12
        && (decimal(ch)
            || ":：+＋・、。×".contains(ch)
            || v.face == 3 && (ch.is_ascii() || ('α'..='ω').contains(&ch)) && alpha(ch))
    {
        if !cell.row(h - 1).iter().any(|&a| a != 0) {
            fallback
                .entry((
                    h,
                    cols_bytes(&cols.iter().map(|&c| c << 1).collect::<Vec<_>>()),
                ))
                .or_default()
                .push(v.clone());
        }
        if !cell.row(0).iter().any(|&a| a != 0) {
            fallback
                .entry((
                    h,
                    cols_bytes(&cols.iter().map(|&c| c >> 1).collect::<Vec<_>>()),
                ))
                .or_default()
                .push(v.clone());
        }
    }
    if ch == '、' && cols.len() == 3 {
        fallback
            .entry((h, cols_bytes(&cols[..cols.len() - 1])))
            .or_default()
            .push(v.clone());
    }
    let western = advance * 2 == h && (decimal(ch) || h == 10 && ch.is_ascii() && alpha(ch));
    if matches!(h, 10 | 12) && (western || advance == h && is_japanese(ch)) {
        if let Some((a, b, o, e)) = strokes(cell) {
            runs.entry((advance, a, b, o)).or_default().insert((ch, e));
        }
    }
    if cols.len() >= 5 && (is_japanese(ch) || ('Ａ'..='Ｚ').contains(&ch)) {
        let mut q = v.clone();
        q.bearing += 1;
        q.missing_column = -i32::from(cols[0]);
        clipped
            .entry((h, cols_bytes(&cols[1..])))
            .or_default()
            .push(q);
        let mut q = v.clone();
        q.missing_column = i32::from(*cols.last().unwrap());
        clipped
            .entry((h, cols_bytes(&cols[..cols.len() - 1])))
            .or_default()
            .push(q);
        for edge in [0, h - 1] {
            if cell.row(edge).iter().any(|&a| a != 0) {
                let data = cols
                    .iter()
                    .map(|&c| c & ((1u16 << h) - 1 - (1u16 << edge)))
                    .collect::<Vec<_>>();
                let mut q = v.clone();
                if edge != 0 {
                    q.cropped_bottom = cell.row(h - 1)[left..left + cols.len()].to_vec();
                }
                clipped.entry((h, cols_bytes(&data))).or_default().push(q);
            }
        }
        if h == 12 && cols.contains(&0) {
            let cut = cols.iter().position(|&c| c == 0).unwrap();
            if !cols[..cut].iter().any(|&c| c >> (h - 1) != 0) {
                let mut moved = cols.to_vec();
                for c in &mut moved[..cut] {
                    *c <<= 1
                }
                fallback
                    .entry((h, cols_bytes(&moved)))
                    .or_default()
                    .push(v.clone());
            }
        }
    }
}
fn voiced_shapes(kana: &IndexMap<char, Matrix<u8>>, fallback: &mut ShapeMap) {
    for (&ch, cell) in kana {
        let s = ch.to_string().nfd().collect::<Vec<_>>();
        if s.len() != 2 {
            continue;
        }
        let Some(base) = kana.get(&s[0]) else {
            continue;
        };
        let mark: &[u16] = match s[1] {
            '\u{3099}' => &[1, 2, 1, 2],
            '\u{309a}' => &[2, 5, 2],
            _ => continue,
        };
        let body = Matrix {
            height: cell.height,
            width: cell.width,
            data: base
                .data
                .iter()
                .zip(&cell.data)
                .map(|(&a, &b)| a & b)
                .collect(),
        };
        let Some((l, r)) = tight(&body) else { continue };
        let cols = matrix_cols(&body, l, r)
            .into_iter()
            .map(|v| v << 2)
            .collect::<Vec<_>>();
        let v = Variant {
            face: 1,
            ch,
            bearing: l as i32,
            advance: 10,
            bold: false,
            cropped_bottom: vec![],
            missing_column: 0,
        };
        for overlap in 1..=3 {
            for dy in 0..4 {
                let mut data = cols.clone();
                data.resize(cols.len() + mark.len() - overlap, 0);
                let n = data.len() - mark.len();
                for (i, &m) in mark.iter().enumerate() {
                    data[n + i] |= m << dy
                }
                fallback
                    .entry((12, cols_bytes(&data)))
                    .or_default()
                    .push(v.clone());
            }
        }
    }
}
fn font_shapes(cells: &[LegacyGlyphCell]) -> (ShapeMap, Initials, ShapeMap, Runs, Digits) {
    let mut shapes = ShapeMap::new();
    let mut fallback = ShapeMap::new();
    let mut clipped = ShapeMap::new();
    let mut initials = Initials::new();
    let mut runs = Runs::new();
    let mut digits = IndexMap::<Vec<u8>, HashSet<char>>::new();
    let mut kana = IndexMap::new();
    let mut fixed = HashMap::<char, Matrix<u8>>::new();
    let mut level = IndexMap::<(usize, Vec<u8>), Variant>::new();
    for g in cells {
        let (ch, face, cell) = (g.ch, g.face, &g.cell);
        if !accepted(ch) {
            continue;
        }
        let (h, advance) = (cell.height, cell.width);
        let Some((l, r)) = tight(cell) else { continue };
        let cols = matrix_cols(cell, l, r);
        let key = (h, cols_bytes(&cols));
        let v = Variant {
            face,
            ch,
            bearing: l as i32,
            advance: advance as i32,
            bold: false,
            cropped_bottom: vec![],
            missing_column: 0,
        };
        let opts = shapes.entry(key).or_default();
        if !opts.contains(&v) {
            opts.push(v.clone())
        };
        edge_shapes(&v, cell, &cols, &mut fallback, &mut clipped, &mut runs);
        if h == 10 && ('ぁ'..='ヺ').contains(&ch) {
            kana.insert(ch, cell.clone());
        }
        if h == 12 && ('０'..='９').contains(&ch) {
            for m in narrow_masks(&cols, h, true) {
                if m.len() <= h / 2 {
                    digits
                        .entry(cols_bytes(&m))
                        .or_default()
                        .insert(nfkc(ch).chars().next().unwrap());
                }
            }
        }
        let letter = is_japanese(ch) || ('Ａ'..='Ｚ').contains(&ch);
        if letter || ch == 'ー' {
            for m in narrow_masks(&cols, h, false) {
                let mut q = v.clone();
                q.advance += m.len() as i32 - cols.len() as i32;
                let opts = fallback.entry((h, cols_bytes(&m))).or_default();
                if !opts.contains(&q) {
                    opts.push(q);
                }
            }
            if matches!(face, 2 | 4)
                && advance == h
                && cols.iter().filter(|&&c| c != 0).count() >= 5
            {
                let layer = imprint(cell);
                let mut crop = layer.clone();
                for y in 0..h {
                    if cell[(y, l)] != 0 {
                        crop[(y, l)] = 0
                    }
                }
                let key = (face, crop.data);
                let val = if initials.contains_key(&key) {
                    None
                } else {
                    Some(ch)
                };
                initials.insert(key, val);
                if face == 2 {
                    fixed.insert(ch, cell.clone());
                    for data in crossbars(cell, l, r) {
                        fallback.entry((h, data)).or_default().push(v.clone());
                    }
                } else if let Some(old) = fixed.get(&ch) {
                    let upper = imprint(old);
                    let mut mixed = vec![];
                    for y in 0..h {
                        for x in 0..h - 1 {
                            let a = upper[(y, x + 1)];
                            mixed.push(if a != 0 { a } else { layer[(y, x)] });
                        }
                    }
                    let key = (2, mixed);
                    let val = if initials.contains_key(&key) {
                        None
                    } else {
                        Some(ch)
                    };
                    initials.insert(key, val);
                    let union = Matrix {
                        height: h,
                        width: advance,
                        data: old
                            .data
                            .iter()
                            .zip(&cell.data)
                            .map(|(&a, &b)| a | b)
                            .collect(),
                    };
                    let (a, b) = tight(&union).unwrap();
                    let mut q = v.clone();
                    q.bearing = a as i32;
                    fallback
                        .entry((h, cols_bytes(&matrix_cols(&union, a, b))))
                        .or_default()
                        .push(q);
                }
            }
        }
        if h == 12 {
            let mut stroke = vec![0u16; cols.len() + 1];
            stroke[..cols.len()].copy_from_slice(&cols);
            for (i, &c) in cols.iter().enumerate() {
                stroke[i + 1] |= c;
            }
            let mut q = v.clone();
            q.bold = true;
            shapes.entry((h, cols_bytes(&stroke))).or_default().push(q);
        }
        if "ーｰ一".contains(ch) && cols.iter().filter(|&&c| c != *cols.last().unwrap()).count() == 1
        {
            level.insert((h, cols_bytes(&vec![*cols.last().unwrap(); cols.len()])), v);
        }
    }
    voiced_shapes(&kana, &mut fallback);
    for (k, vals) in fallback {
        if vals
            .iter()
            .map(|v| nfkc(v.ch))
            .collect::<HashSet<_>>()
            .len()
            == 1
        {
            if vals[0].ch == '×' && shapes.contains_key(&k) {
                shapes[&k].extend(vals);
            } else {
                shapes.entry(k).or_insert(vals);
            }
        }
    }
    for (k, v) in level {
        shapes.entry(k).or_insert(vec![v]);
    }
    let digits = digits
        .into_iter()
        .filter_map(|(k, c)| {
            (c.len() == 1 && !shapes.contains_key(&(12, k.clone())))
                .then(|| (k, *c.iter().next().unwrap()))
        })
        .collect();
    (shapes, initials, clipped, runs, digits)
}

/// f788 `core/engines/exact_patterns.py` fallback's exact automaton; direct
/// pattern before suffix outputs (the same long-to-short match ordering as
/// pyahocorasick). The trie is built in original dict word order.
#[derive(Debug, Clone)]
struct Node<T> {
    edges: IndexMap<u16, usize>,
    outputs: Vec<T>,
    failure: usize,
}
impl<T> Default for Node<T> {
    fn default() -> Self {
        Self {
            edges: IndexMap::new(),
            outputs: vec![],
            failure: 0,
        }
    }
}
#[derive(Debug, Clone)]
pub(crate) struct Automaton<T> {
    nodes: Vec<Node<T>>,
}
impl<T: Clone> Automaton<T> {
    fn new() -> Self {
        Self {
            nodes: vec![Node::default()],
        }
    }
    fn add_word(&mut self, word: &[u16], value: T) {
        let mut node = 0;
        for &ch in word {
            let child = if let Some(&i) = self.nodes[node].edges.get(&ch) {
                i
            } else {
                let i = self.nodes.len();
                self.nodes.push(Node::default());
                self.nodes[node].edges.insert(ch, i);
                i
            };
            node = child;
        }
        self.nodes[node].outputs = vec![value];
    }
    fn make_automaton(&mut self) {
        let mut q = VecDeque::from_iter(self.nodes[0].edges.values().copied());
        while let Some(node) = q.pop_front() {
            let edges = self.nodes[node].edges.clone();
            for (ch, child) in edges {
                let mut tail = self.nodes[node].failure;
                while tail != 0 && !self.nodes[tail].edges.contains_key(&ch) {
                    tail = self.nodes[tail].failure;
                }
                tail = self.nodes[tail].edges.get(&ch).copied().unwrap_or(0);
                self.nodes[child].failure = tail;
                let suffix = self.nodes[tail].outputs.clone();
                self.nodes[child].outputs.extend(suffix);
                q.push_back(child);
            }
        }
    }
    pub(crate) fn matches<I: IntoIterator<Item = u16>>(&self, text: I) -> Vec<(usize, &T)> {
        let mut out = vec![];
        let mut node = 0;
        for (at, ch) in text.into_iter().enumerate() {
            while node != 0 && !self.nodes[node].edges.contains_key(&ch) {
                node = self.nodes[node].failure;
            }
            node = self.nodes[node].edges.get(&ch).copied().unwrap_or(0);
            for v in &self.nodes[node].outputs {
                out.push((at, v));
            }
        }
        out
    }
}
#[derive(Debug)]
pub(crate) struct LegacyFontIndex {
    pub(crate) anchor: Automaton<(usize, Vec<usize>)>,
    pub(crate) full: IndexMap<usize, Automaton<Arc<Shape>>>,
    pub(crate) initials: Initials,
    pub(crate) runs: Runs,
    pub(crate) digits: Digits,
    pub(crate) shapes: Vec<Arc<Shape>>,
    pub(crate) seeds: IndexMap<Vec<u16>, BTreeSet<usize>>,
}
impl LegacyFontIndex {
    pub(crate) fn build(modules: &Path) -> Result<Self> {
        Ok(Self::from_cells(&glyph_cells(modules, None)?))
    }
    pub(crate) fn from_cells(cells: &[LegacyGlyphCell]) -> Self {
        let (shapes, initials, clipped, runs, digits) = font_shapes(cells);
        let mut seeds = IndexMap::<Vec<u16>, BTreeSet<usize>>::new();
        let mut full = IndexMap::<usize, Automaton<Arc<Shape>>>::new();
        let mut records = vec![];
        for ((h, data), vs) in &shapes {
            let key = bytes_cols(data);
            let area = key.iter().map(|c| c.count_ones() as usize).sum::<usize>();
            if area < 2 {
                continue;
            }
            let rows = key.iter().fold(0u16, |r, &c| r | c);
            let count = rows.count_ones() as usize;
            let strong = count >= 4
                && key.iter().filter(|&&c| c != 0).count() >= 4
                && area >= 9.max(count + 2)
                && key.iter().copied().collect::<HashSet<_>>().len() >= 3
                && vs.iter().any(|v| is_japanese(v.ch));
            if strong {
                let shift = (h - 8) / 2;
                seeds
                    .entry(key.iter().map(|&c| (c >> shift) & 255).collect())
                    .or_default()
                    .insert(*h);
                if *h == 12 && vs[0].face == 1 {
                    seeds
                        .entry(key.iter().map(|&c| (c >> 3) & 255).collect())
                        .or_default()
                        .insert(10);
                }
            }
            let rec = Arc::new(Shape {
                height: *h,
                columns: data.clone(),
                variants: vs.clone(),
                area,
                anchor: strong,
                clipped: false,
            });
            full.entry(*h)
                .or_insert_with(Automaton::new)
                .add_word(&key, rec.clone());
            records.push(rec);
        }
        for ((h, data), vs) in clipped {
            if shapes.contains_key(&(h, data.clone()))
                || vs.iter().map(|v| v.ch).collect::<HashSet<_>>().len() != 1
            {
                continue;
            }
            let key = bytes_cols(&data);
            let area = key.iter().map(|c| c.count_ones() as usize).sum::<usize>();
            if area >= 8
                && key.iter().copied().collect::<HashSet<_>>().len() >= 2
                && key[0] != 0
                && *key.last().unwrap() != 0
            {
                let rec = Arc::new(Shape {
                    height: h,
                    columns: data,
                    variants: vs,
                    area,
                    anchor: false,
                    clipped: true,
                });
                full.entry(h)
                    .or_insert_with(Automaton::new)
                    .add_word(&key, rec.clone());
                records.push(rec);
            }
        }
        let mut anchor = Automaton::new();
        for (key, h) in &seeds {
            anchor.add_word(key, (key.len(), h.iter().copied().collect()));
        }
        anchor.make_automaton();
        for t in full.values_mut() {
            t.make_automaton();
        }
        Self {
            anchor,
            full,
            initials,
            runs,
            digits,
            shapes: records,
            seeds,
        }
    }
    pub(crate) fn exact_shapes(&self, size: usize, columns: &[u8]) -> Vec<Arc<Shape>> {
        let Some(t) = self.full.get(&size) else {
            return vec![];
        };
        t.matches(bytes_cols(columns))
            .into_iter()
            .filter_map(|(_, s)| (s.columns.len() == columns.len()).then(|| s.clone()))
            .collect()
    }
    pub(crate) fn measured_cell(&self, mask: &Matrix<bool>, advance: usize) -> Option<char> {
        let cell = Matrix {
            height: mask.height,
            width: mask.width,
            data: mask.data.iter().map(|&v| u8::from(v)).collect(),
        };
        if advance == 6 && mask.height == 12 {
            let (l, r) = tight(&cell)?;
            if let Some(&d) = self.digits.get(&cols_bytes(&matrix_cols(&cell, l, r))) {
                return Some(d);
            }
        }
        let (h, w, order, seen) = strokes(&cell)?;
        fn covers(src: &[u32], dst: &[u32]) -> bool {
            src.iter().enumerate().all(|(i, &stroke)| {
                let near = i
                    .checked_sub(1)
                    .and_then(|j| dst.get(j))
                    .copied()
                    .unwrap_or(0)
                    | dst.get(i).copied().unwrap_or(0)
                    | dst.get(i + 1).copied().unwrap_or(0);
                stroke & !(near | (near << 1) | (near >> 1)) == 0
            })
        }
        for span in [w, w.saturating_sub(1)] {
            if let Some(cands) = self.runs.get(&(advance, h, span, order.clone())) {
                let cs = cands
                    .iter()
                    .filter_map(|(ch, r)| (covers(r, &seen) && covers(&seen, r)).then_some(*ch))
                    .collect::<HashSet<_>>();
                if !cs.is_empty() {
                    return if cs.len() == 1 {
                        cs.iter().next().copied()
                    } else {
                        None
                    };
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    fn hash<T: serde::Serialize>(v: &T) -> String {
        format!("{:x}", Sha256::digest(serde_json::to_vec(v).unwrap()))
    }
    fn hex(data: &[u8]) -> String {
        data.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn variant(v: &Variant) -> Value {
        json!([
            v.face,
            v.ch,
            v.bearing,
            v.advance,
            v.bold,
            hex(&v.cropped_bottom),
            v.missing_column
        ])
    }
    fn oracle(cells: &[LegacyGlyphCell], i: &LegacyFontIndex) -> IndexMap<&'static str, Value> {
        let cell_rows = cells
            .iter()
            .map(|c| json!([c.face, c.ch, c.cell.width, c.cell.height, hex(&c.cell.data)]))
            .collect::<Vec<_>>();
        let shapes = i
            .shapes
            .iter()
            .map(|s| {
                json!([
                    s.height,
                    hex(&s.columns),
                    s.variants.iter().map(variant).collect::<Vec<_>>(),
                    s.area,
                    s.anchor,
                    s.clipped
                ])
            })
            .collect::<Vec<_>>();
        let seeds = i
            .seeds
            .iter()
            .map(|(k, h)| json!([k, h]))
            .collect::<Vec<_>>();
        let initials = i
            .initials
            .iter()
            .map(|((f, k), v)| json!([f, hex(k), v]))
            .collect::<Vec<_>>();
        let runs = i
            .runs
            .iter()
            .map(|((a, h, w, o), r)| {
                let mut v = r.iter().collect::<Vec<_>>();
                v.sort();
                json!([a, h, w, o, v])
            })
            .collect::<Vec<_>>();
        let digits = i
            .digits
            .iter()
            .map(|(k, c)| json!([hex(k), c]))
            .collect::<Vec<_>>();
        IndexMap::from([
            ("cells", json!(cell_rows)),
            ("shapes", json!(shapes)),
            ("seeds", json!(seeds)),
            ("initials", json!(initials)),
            ("runs", json!(runs)),
            ("digits", json!(digits)),
        ])
    }
    #[test]
    fn exact_cp932_printable_and_recognizer_repertoire() {
        let chars = chars_cp932();
        let all: String = chars.iter().collect();
        let a: String = chars.iter().filter(|&&c| accepted(c)).collect();
        assert_eq!(
            (chars.len(), format!("{:x}", Sha256::digest(all.as_bytes()))),
            (
                7482,
                "6a37bacaf50936fa06c4cc4ae8961efc57771f54c92a020f701ca972d361f40e".into()
            )
        );
        assert_eq!(
            (
                a.chars().count(),
                format!("{:x}", Sha256::digest(a.as_bytes()))
            ),
            (
                7350,
                "458cc601b868b35841dddc16fd9ffe66930f429f930a4aabe5ab2c000eb9c022".into()
            )
        );
    }
    #[test]
    fn original_misaki_ordered_inventory_oracle() {
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let cells = glyph_cells(&modules, None)
            .unwrap()
            .into_iter()
            .filter(|c| c.face == 0)
            .collect::<Vec<_>>();
        let index = LegacyFontIndex::from_cells(&cells);
        let parts = oracle(&cells, &index);
        // Frozen f788 Python / NumPy 1.26.4 / actual Aho oracle on the
        // two repository-bundled Misaki editions; not generated by this port.
        let empty = "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";
        let expected = [
            (
                "cells",
                14047,
                "f319a408018d3966932069fe85a4a2faab852a902266ef436d20a859a2b4b79c",
            ),
            (
                "shapes",
                26502,
                "82f19b4ef5aa88d2a39a94435c0de704284e8e4b35c1bc0de7efdc6375e949e2",
            ),
            (
                "seeds",
                7417,
                "7e005fdd6a2e666c882bbff0c91293d501792f86d4eb913fec4ca42aa98e296f",
            ),
            ("initials", 0, empty),
            ("runs", 0, empty),
            ("digits", 0, empty),
        ];
        for (k, n, digest) in expected {
            assert_eq!(parts[k].as_array().unwrap().len(), n, "{k} count");
            assert_eq!(hash(&parts[k]), digest, "{k} ordered content");
            println!("F788_FONT {k} {n} {digest}");
        }
    }
    #[test]
    fn original_non_misaki_variant_rules_synthetic_oracle() {
        // Original f788 reference consumed these entirely synthetic cells;
        // no system-font pixels or candidate-produced expectation. In addition
        // to basic shapes, exercises clipped/raised voicing, crossbars,
        // overprint/double-face initials, proportional forms and half digits.
        let rows: &[(u8, char, usize, &[u16])] = &[
            (1, 'か', 10, &[0, 0, 36, 126, 32, 508, 164, 260, 0, 0]),
            (1, 'が', 10, &[0, 0, 36, 126, 32, 508, 164, 261, 5, 2]),
            (1, 'は', 10, &[0, 28, 162, 62, 196, 884, 324, 232, 0, 0]),
            (1, 'ば', 10, &[0, 28, 162, 62, 196, 884, 324, 232, 3, 5]),
            (1, 'ぱ', 10, &[0, 28, 162, 62, 196, 884, 324, 232, 5, 2]),
            (1, 'X', 10, &[0, 257, 36, 16, 36]),
            (1, '7', 10, &[1, 3, 24, 96, 384]),
            (1, 'ア', 10, &[0, 129, 129, 510, 4, 64, 64, 16, 0, 0]),
            (
                2,
                '日',
                12,
                &[0, 0, 4095, 513, 513, 513, 513, 513, 513, 513, 4095, 0],
            ),
            (
                2,
                '本',
                12,
                &[0, 64, 64, 96, 64, 4095, 64, 96, 64, 64, 64, 0],
            ),
            (
                2,
                '学',
                12,
                &[0, 4, 32, 80, 272, 160, 512, 1024, 0, 3, 1536, 0],
            ),
            (
                2,
                '０',
                12,
                &[0, 240, 258, 258, 258, 258, 258, 258, 258, 240, 0, 0],
            ),
            (
                2,
                '１',
                12,
                &[0, 0, 16, 16, 252, 252, 252, 252, 252, 128, 0, 0],
            ),
            (2, 'ー', 12, &[0, 32, 64, 64, 64, 64, 64, 64, 64, 64, 64, 0]),
            (2, '。', 12, &[0, 512, 1024, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            (2, '、', 12, &[0, 256, 512, 1024, 0, 0, 0, 0, 0, 0, 0, 0]),
            (2, '×', 12, &[0, 1, 8, 16, 8, 1, 0, 0, 0, 0, 0, 0]),
            (
                2,
                'Ａ',
                12,
                &[0, 0, 129, 64, 32, 4095, 32, 64, 129, 0, 0, 0],
            ),
            (3, 'a', 12, &[0, 32, 80, 80, 256, 0]),
            (3, 'α', 12, &[0, 96, 144, 144, 256, 0]),
            (3, ':', 12, &[0, 136, 0, 0]),
            (3, '2', 12, &[0, 1, 129, 64, 24, 7]),
            (
                4,
                '日',
                12,
                &[0, 0, 4095, 513, 513, 257, 513, 513, 513, 513, 4095, 0],
            ),
            (
                4,
                '本',
                12,
                &[0, 64, 64, 96, 64, 4095, 64, 96, 64, 64, 64, 0],
            ),
            (
                4,
                '学',
                12,
                &[0, 4, 32, 80, 272, 160, 512, 1024, 0, 3, 1536, 0],
            ),
            (
                4,
                '月',
                12,
                &[0, 129, 64, 32, 4095, 32, 64, 129, 0, 0, 0, 0],
            ),
        ];
        let cells = rows
            .iter()
            .map(|&(face, ch, h, cols)| LegacyGlyphCell {
                face,
                ch,
                cell: Matrix {
                    width: cols.len(),
                    height: h,
                    data: (0..h)
                        .flat_map(|y| cols.iter().map(move |c| ((c >> y) & 1) as u8))
                        .collect(),
                },
            })
            .collect::<Vec<_>>();
        let parts = oracle(&cells, &LegacyFontIndex::from_cells(&cells));
        for (k, n, digest) in [
            (
                "cells",
                26,
                "445f00c905ef8ace1e72cbc511f9849968f72acf3cd7dd885f6c3c50f5432bc5",
            ),
            (
                "shapes",
                132,
                "31eb0323c6577512281907a61747f85d1846c6246d067934a85c9545ff7e72fb",
            ),
            (
                "seeds",
                83,
                "1cd56cbe9e14fb2cca1aa8777d97cf60bd36871ba74b9c647cb255ceddd74864",
            ),
            (
                "initials",
                12,
                "00fa2a3c8ac91a26257b8a2bec8b0ee1bd4e03f9eb27b844f911f3b592ef3b68",
            ),
            (
                "runs",
                13,
                "dd71f159068a96cc78ede4a13cbfb230ef0f60416da11cb52df8a9e8b8a43776",
            ),
            (
                "digits",
                9,
                "01d1e008ad4fe2e74e982073d96413b35698b2254cb4a808aeb775c1d5202230",
            ),
        ] {
            assert_eq!(parts[k].as_array().unwrap().len(), n, "{k} count");
            assert_eq!(hash(&parts[k]), digest, "{k} content and order");
        }
    }
    #[test]
    #[ignore = "requires fixed f788 Python oracle and actual installed Windows TTC fonts"]
    fn original_windows_complete_font_inventory_oracle() {
        let path = std::env::var_os("WINDY_LEGACY_FONT_ORACLE").expect("WINDY_LEGACY_FONT_ORACLE");
        let expected = serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap();
        let provider = &expected["provider"];
        assert_eq!(provider["pillow"], "10.4.0", "historical Pillow profile");
        assert_eq!(
            provider["freetype"], "2.13.2",
            "historical FreeType profile"
        );
        assert_eq!(provider["raqm"], false, "historical BASIC profile");
        assert_eq!(provider["numpy"], "1.26.4", "historical NumPy profile");
        assert_eq!(provider["synthetic"], false);
        assert_eq!(provider["automaton"], "<class 'ahocorasick.Automaton'>");
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let cells = glyph_cells(&modules, None).unwrap();
        for face in 0..5 {
            let count = cells.iter().filter(|c| c.face == face).count();
            assert!(count > 0, "actual face {face} missing");
            assert_eq!(
                provider["cell_counts_by_face"][face.to_string()],
                json!(count)
            );
        }
        for name in ["msgothic.ttc", "msmincho.ttc"] {
            let fontdir = std::path::PathBuf::from(
                std::env::var_os("WINDIR").expect("actual Windows font directory"),
            )
            .join("Fonts");
            let actual = format!(
                "{:x}",
                Sha256::digest(std::fs::read(fontdir.join(name)).unwrap())
            );
            assert_eq!(
                provider["font_sha256"][name], actual,
                "font source identity {name}"
            );
        }
        let index = LegacyFontIndex::from_cells(&cells);
        for (k, v) in oracle(&cells, &index) {
            let n = v.as_array().unwrap().len();
            let digest = hash(&v);
            println!("F788_WINDOWS_FONT {k} {n} {digest}");
            assert_eq!(expected[k]["count"], json!(n), "{k} count");
            assert_eq!(expected[k]["sha256"], json!(digest), "{k} ordered content");
        }
    }
}
