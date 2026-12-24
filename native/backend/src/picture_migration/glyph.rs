//! Source bitmap faces and the f788 template-variant inventory.
//!
//! A variant is evidence for one physical drawing, never a resolved OCR character.
//! Natural cells, overprint and independently constrained weak shapes are indexed
//! separately; clipping and uncertainty survive until the field/geometry stage.

use super::locator::LocatorIndex;
use super::types::{GlyphShape as Shape, GlyphVariant as Variant, VariantKind};
use anyhow::{anyhow, bail, Context, Result};
use freetype::{bitmap::PixelMode, face::LoadFlag, Face, Library};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use unicode_general_category::{get_general_category as category, GeneralCategory as Gc};
use unicode_normalization::UnicodeNormalization;

const SUPPORTED_SYMBOLS: &str = "+＋－×÷≠=＝<>＜＞≦≧~～%％○☆★→↓↑←●◎△□■◆∞♪";
type MaskKey = (usize, Vec<u16>);
type Alternatives = BTreeMap<MaskKey, Vec<Variant>>;
type RunKey = (usize, usize, usize, Vec<u32>);
type RunTable = HashMap<RunKey, BTreeSet<(char, Vec<u32>)>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GlyphCell {
    pub face: u8,
    pub ch: char,
    pub height: usize,
    /// Whole advance cell (including blank bearings); bit zero is the top row.
    pub columns: Vec<u16>,
}

#[derive(Debug, Clone)]
pub(crate) struct FontSource {
    pub face: u8,
    pub height: usize,
    pub edition: String,
    pub provider: String,
    pub sha256: String,
    pub loaded: bool,
}

/// Separate full-mask, central-byte seed, constrained initial, measured-cell and
/// unmodified advance-cell inventories. No intermediate reading forces one char.
#[derive(Debug)]
pub(crate) struct GlyphCatalog {
    pub shapes: BTreeMap<u8, Vec<Arc<Shape>>>,
    by_mask: HashMap<(u8, Vec<u16>), Arc<Shape>>,
    pub seeds: BTreeMap<Vec<u16>, BTreeSet<u8>>,
    pub initials: HashMap<(u8, Vec<u8>), Option<char>>,
    runs: RunTable,
    digits: HashMap<Vec<u16>, char>,
    pub cells: Vec<GlyphCell>,
    pub sources: Vec<FontSource>,
    pub(super) locator: OnceLock<LocatorIndex>,
}

pub(crate) fn is_japanese(c: char) -> bool {
    matches!(c,
        '\u{3041}'..='\u{3096}' | '\u{309d}'..='\u{309f}' |
        '\u{30a1}'..='\u{30fa}' | '\u{30fd}'..='\u{30ff}' |
        '\u{31f0}'..='\u{31ff}' | '\u{ff66}'..='\u{ff9d}' |
        '\u{3400}'..='\u{9fff}')
}

fn decimal(c: char) -> bool {
    category(c) == Gc::DecimalNumber
}

fn accepted(c: char) -> bool {
    matches!(
        category(c),
        Gc::UppercaseLetter
            | Gc::LowercaseLetter
            | Gc::TitlecaseLetter
            | Gc::ModifierLetter
            | Gc::OtherLetter
            | Gc::DecimalNumber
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
    ) || SUPPORTED_SYMBOLS.contains(c)
}

fn nfkc(c: char) -> String {
    c.to_string().nfkc().collect()
}

fn chars_cp932() -> Vec<char> {
    // The source enumerates the byte repertoire (in its original order), not
    // Unicode ranges guessed from glyph availability. Space and unprintable
    // controls/private-use values are never added as shape candidates.
    let mut chars = Vec::new();
    let mut seen = HashSet::new();
    for code in (32u16..256).chain(0x8100..0xfd00) {
        let bytes = code.to_be_bytes();
        let Some(text) = encoding_rs::SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(&bytes[usize::from(code < 256)..])
        else {
            continue;
        };
        let mut cs = text.chars();
        let Some(c) = cs.next() else { continue };
        if cs.next().is_none() && !c.is_whitespace() && accepted(c) && seen.insert(c) {
            chars.push(c);
        }
    }
    chars
}

fn read_misaki(
    modules: &Path,
    cells: &mut Vec<GlyphCell>,
    sources: &mut Vec<FontSource>,
) -> Result<()> {
    let path = modules.join("PictureFonts/misaki-gothic.zip");
    let file = fs::File::open(&path)
        .with_context(|| format!("open installed bitmap archive {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)?;
    for edition in ["2021", "2012"] {
        let mut bytes = Vec::new();
        zip.by_name(&format!("{edition}.columns"))?
            .read_to_end(&mut bytes)?;
        if bytes.len() % 13 != 0 {
            bail!("invalid Misaki column file {edition}");
        }
        sources.push(FontSource {
            face: 0,
            height: 8,
            edition: format!("Misaki Gothic {edition}"),
            provider: "installed bitmap columns".into(),
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            loaded: true,
        });
        for row in bytes.chunks_exact(13) {
            let ch = char::from_u32(u32::from_le_bytes(row[..4].try_into()?))
                .ok_or_else(|| anyhow!("invalid Unicode scalar in Misaki {edition}"))?;
            let advance = row[4] as usize;
            if advance == 0 {
                continue;
            }
            if advance > 8 {
                bail!("invalid Misaki advance in {edition}");
            }
            cells.push(GlyphCell {
                face: 0,
                ch,
                height: 8,
                columns: row[5..5 + advance]
                    .iter()
                    .map(|x| x.reverse_bits() as u16)
                    .collect(),
            });
        }
    }
    Ok(())
}

fn ft_pixel(x: i64) -> i64 {
    // _imagingft.c PIXEL: grid-rounded signed 26.6 coordinate.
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

/// Reproduce old getmask2(mode="1") anchored at the ascender, followed by
/// placement into the fixed advance cell with the old one-pixel top offset.
/// getlength() uses unhinted advance (default RAQM layout), not the MONO mask advance, and Python integer rounding.
fn freetype_cell(face: &Face, height: usize, ch: char) -> Result<Option<Vec<u16>>> {
    if face.get_char_index(ch as usize).is_none() {
        // Do not index the font's .notdef rectangle as a real source character.
        return Ok(None);
    }
    face.load_char(ch as usize, LoadFlag::DEFAULT)
        .map_err(|e| anyhow!("font advance: {e:?}"))?;
    // The modern Pillow default is RAQM/HarfBuzz. For a single printable
    // codepoint without shaping context its advance is the unhinted 26.6
    // advance; BASIC instead uses the grid-hinted slot advance. A raw
    // FreeType bitmap-only strike can lack a linear outline metric, in
    // which case the actual bitmap advance is the only valid measurement.
    let default_slot = face.glyph();
    let linear = default_slot.linear_hori_advance() as i64;
    let advance_26_6 = if linear > 0 {
        (linear + 512) >> 10 // FreeType 16.16 to HarfBuzz's 26.6 grid.
    } else {
        default_slot.metrics().horiAdvance as i64
    };
    let advance = python_round_26_6(advance_26_6);
    if !(1..=32).contains(&advance) {
        return Ok(None);
    }
    face.load_char(ch as usize, LoadFlag::TARGET_MONO)
        .map_err(|e| anyhow!("font glyph: {e:?}"))?;
    let slot = face.glyph();
    let mono_advance = ft_pixel(advance_26_6);
    let bbox = slot
        .get_glyph()
        .map_err(|e| anyhow!("font bounds: {e:?}"))?
        .get_cbox(freetype::ffi::FT_GLYPH_BBOX_PIXELS);
    let xmin = (bbox.xMin as i64).min(0);
    let xmax = (bbox.xMax as i64).max(0).max(mono_advance);
    let ymin = (bbox.yMin as i64).min(0);
    let ymax = (bbox.yMax as i64).max(0);
    let ascender = ft_pixel(
        face.size_metrics()
            .ok_or_else(|| anyhow!("font size metrics unavailable"))?
            .ascender as i64,
    );
    let mask_width = xmax - xmin;
    let mask_height = ymax - ymin;
    if mask_width <= 0 || mask_height <= 0 {
        return Ok(None);
    }
    // Pillow allocates from outline CBox but offsets the rendered bitmap using
    // the pen bounds from its render pass. Preserve even the rare discrepancy
    // between CBox and a hinted bitmap rather than trimming the visible glyph.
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
    // FreeType normal glyph buffers flow down; for an exotic negative-pitch
    // strike refuse rather than dereference across an unknown buffer origin.
    if pitch <= 0 || bitmap.width() <= 0 || bitmap.rows() <= 0 {
        return Ok(None);
    }
    let data = bitmap.buffer();
    let stride = pitch as usize;
    let mut out = vec![0u16; advance as usize];
    for y in 0..bitmap.rows() as usize {
        if mask_y + y as i64 >= mask_height
            || cell_y + (y as i64) < 0
            || cell_y + y as i64 >= height as i64
        {
            continue;
        }
        let target_y = (cell_y + y as i64) as usize;
        let raw = &data[y * stride..(y + 1) * stride];
        for x in 0..bitmap.width() as usize {
            if mask_x + x as i64 >= mask_width
                || cell_x + (x as i64) < 0
                || cell_x + x as i64 >= advance
            {
                continue;
            }
            let value = match mode {
                PixelMode::Mono => raw.get(x / 8).copied().unwrap_or(0) & (0x80 >> (x % 8)),
                PixelMode::Gray2 => (raw.get(x / 4).copied().unwrap_or(0) >> (6 - 2 * (x % 4))) & 3,
                PixelMode::Gray4 => {
                    (raw.get(x / 2).copied().unwrap_or(0) >> (4 - 4 * (x % 2))) & 15
                }
                PixelMode::Gray => raw.get(x).copied().unwrap_or(0),
                _ => return Ok(None),
            };
            if value != 0 {
                out[(cell_x + x as i64) as usize] |= 1 << target_y;
            }
        }
    }
    Ok(Some(out))
}

fn normalized_face(s: &str) -> String {
    s.nfkc()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn freetype_version(library: &Library) -> String {
    let mut major = 0;
    let mut minor = 0;
    let mut patch = 0;
    // The upstream binding does not expose FreeType’s public version query.
    unsafe extern "C" {
        #[link_name = "FT_Library_Version"]
        fn ft_library_version(
            library: freetype::ffi::FT_Library,
            major: *mut i32,
            minor: *mut i32,
            patch: *mut i32,
        );
    }
    // SAFETY: the library remains live and the three C int out parameters are valid.
    unsafe {
        ft_library_version(library.raw(), &mut major, &mut minor, &mut patch);
    }
    format!("{major}.{minor}.{patch}")
}

fn read_windows_faces(cells: &mut Vec<GlyphCell>, sources: &mut Vec<FontSource>) -> Result<()> {
    let specs = [
        (
            "msgothic.ttc",
            0isize,
            10usize,
            "MS Gothic",
            "ＭＳ ゴシック",
        ),
        ("msgothic.ttc", 0, 12, "MS Gothic", "ＭＳ ゴシック"),
        ("msgothic.ttc", 2, 12, "MS PGothic", "ＭＳ Ｐゴシック"),
        ("msmincho.ttc", 0, 12, "MS Mincho", "ＭＳ 明朝"),
    ];
    let folder = if cfg!(windows) {
        std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("C:/Windows"))
            .join("Fonts")
    } else {
        std::path::PathBuf::new()
    };
    let library = Library::init().map_err(|e| anyhow!("initialize FreeType: {e:?}"))?;
    let provider = format!(
        "FreeType {} (Pillow/RAQM source single-cell mode)",
        freetype_version(&library)
    );
    let chars = chars_cp932();
    for (i, (basename, face_index, height, expected, localized)) in specs.into_iter().enumerate() {
        let id = (i + 1) as u8;
        let path = folder.join(basename);
        let mut source = FontSource {
            face: id,
            height,
            edition: format!("{expected} TTC {face_index}"),
            provider: provider.clone(),
            sha256: String::new(),
            loaded: false,
        };
        if cfg!(windows) && path.is_file() {
            source.sha256 = format!("{:x}", Sha256::digest(fs::read(&path)?));
            let face = library
                .new_face(&path, face_index)
                .map_err(|e| anyhow!("open expected Windows face {expected}: {e:?}"))?;
            let actual = face.family_name().unwrap_or_default();
            let name = normalized_face(&actual);
            if name != normalized_face(expected) && name != normalized_face(localized) {
                bail!("expected {expected} TTC {face_index}, actual FreeType family {actual:?}");
            }
            face.set_pixel_sizes(0, height as u32)
                .map_err(|e| anyhow!("set bitmap cell size: {e:?}"))?;
            source.loaded = true;
            for &ch in &chars {
                if let Some(columns) = freetype_cell(&face, height, ch)? {
                    cells.push(GlyphCell {
                        face: id,
                        ch,
                        height,
                        columns,
                    });
                }
            }
        }
        sources.push(source);
    }
    Ok(())
}

fn tight(columns: &[u16]) -> Option<(usize, usize)> {
    let a = columns.iter().position(|v| *v != 0)?;
    let b = columns.iter().rposition(|v| *v != 0)? + 1;
    Some((a, b))
}

fn with_kind(v: &Variant, kind: VariantKind) -> Variant {
    let mut v = v.clone();
    v.kind = kind;
    v
}

fn append_unique(table: &mut Alternatives, key: MaskKey, v: Variant) {
    let options = table.entry(key).or_default();
    if !options.contains(&v) {
        options.push(v);
    }
}

fn narrowed(columns: &[u16], height: usize, half: bool) -> Vec<Vec<u16>> {
    if height == 8 || half {
        // Only contract repeated non-empty columns. A real blank bearing/run
        // cannot disappear; different strokes cannot be merged.
        let mut runs: Vec<(u16, usize)> = Vec::new();
        for &c in columns {
            if let Some(last) = runs.last_mut().filter(|x| x.0 == c) {
                last.1 += 1;
            } else {
                runs.push((c, 1));
            }
        }
        let mut all = vec![Vec::new()];
        for (c, n) in runs {
            let mut more = Vec::new();
            for prefix in all {
                for width in if c == 0 { n..=n } else { 1..=n } {
                    let mut m = prefix.clone();
                    m.extend(std::iter::repeat_n(c, width));
                    more.push(m);
                }
            }
            all = more;
        }
        all.retain(|v| (4..columns.len()).contains(&v.len()));
        all
    } else if height == 12 && columns.len() >= 7 {
        (1..columns.len())
            .filter(|&i| columns[i] == columns[i - 1])
            .map(|i| {
                columns[..i]
                    .iter()
                    .chain(&columns[i + 1..])
                    .copied()
                    .collect()
            })
            .collect()
    } else {
        vec![]
    }
}

fn rows_of(columns: &[u16], height: usize) -> Vec<u32> {
    (0..height)
        .map(|y| {
            columns
                .iter()
                .enumerate()
                .fold(0, |a, (x, c)| a | (u32::from((c >> y) & 1) << x))
        })
        .collect()
}

fn strokes(columns: &[u16], height: usize) -> Option<(usize, usize, Vec<u32>, Vec<u32>)> {
    let (a, b) = tight(columns)?;
    let cols = &columns[a..b];
    // A stroke interval occupies at most half of this 32-bit representation.
    if cols.len() > 16 {
        return None;
    }
    let full = cols.iter().fold(0u16, |v, c| v | c);
    let top = full.trailing_zeros() as usize;
    let bottom = (16 - full.leading_zeros()) as usize;
    if bottom > height {
        return None;
    }
    let rows = rows_of(cols, height);
    let mut order = Vec::new();
    let mut ends = Vec::new();
    for row in &rows[top..bottom] {
        let start = row & !(row << 1);
        let count = start.count_ones();
        if order.last() != Some(&count) {
            order.push(count);
        }
        ends.push(start | ((row & !(row >> 1)) << 16));
    }
    Some((bottom - top, cols.len(), order, ends))
}

fn covers(src: &[u32], dst: &[u32]) -> bool {
    if src.len() != dst.len() {
        return false;
    }
    src.iter().enumerate().all(|(i, &source)| {
        let near = dst[i]
            | i.checked_sub(1).map(|j| dst[j]).unwrap_or(0)
            | dst.get(i + 1).copied().unwrap_or(0);
        source & !(near | (near << 1) | (near >> 1)) == 0
    })
}

fn imprint(columns: &[u16], h: usize) -> Vec<u8> {
    let w = columns.len();
    let mut layer = vec![0u8; h * w];
    for y in 0..h {
        for x in 0..w {
            if x > 0 && y > 0 && (columns[x - 1] >> (y - 1)) & 1 != 0 {
                layer[y * w + x] = 2;
            }
            if (columns[x] >> y) & 1 != 0 {
                layer[y * w + x] = 1;
            }
        }
    }
    layer
}

fn crossbars(cell: &[u16], h: usize, a: usize, b: usize) -> Vec<Vec<u16>> {
    let rows = rows_of(cell, h);
    let mut out = Vec::new();
    for y in 2..h.saturating_sub(2) {
        let stem = rows[y - 1];
        if stem != 0
            && rows[y - 2] == stem
            && rows[y + 1] == stem
            && rows[y + 2] == stem
            && rows[y] & stem == stem
            && rows[y].count_ones() >= (h / 2) as u32
        {
            for other in [y - 1, y + 1] {
                let mut c = cell[a..b].to_vec();
                for col in &mut c {
                    let diff = ((*col >> y) ^ (*col >> other)) & 1;
                    *col ^= (diff << y) | (diff << other);
                }
                out.push(c);
            }
        }
    }
    out
}

fn edge_shapes(
    v: &Variant,
    cell: &[u16],
    h: usize,
    cols: &[u16],
    fallback: &mut Alternatives,
    clipped: &mut Alternatives,
    runs: &mut RunTable,
) {
    let ch = v.ch;
    let a = v.bearing as usize;
    let advance = cell.len();
    if h == 12
        && (decimal(ch)
            || ":：+＋・、。×".contains(ch)
            || v.face == 3 && (ch.is_ascii() || ('α'..='ω').contains(&ch)) && ch.is_alphabetic())
    {
        if cell.iter().all(|c| c & (1 << (h - 1)) == 0) {
            append_unique(
                fallback,
                (h, cols.iter().map(|c| c << 1).collect()),
                with_kind(v, VariantKind::Composed),
            );
        }
        if cell.iter().all(|c| c & 1 == 0) {
            append_unique(
                fallback,
                (h, cols.iter().map(|c| c >> 1).collect()),
                with_kind(v, VariantKind::Composed),
            );
        }
    }
    if ch == '、' && cols.len() == 3 {
        append_unique(
            fallback,
            (h, cols[..2].to_vec()),
            with_kind(v, VariantKind::Cropped),
        );
    }
    let western = advance * 2 == h && (decimal(ch) || h == 10 && ch.is_ascii_alphabetic());
    if matches!(h, 10 | 12) && (western || advance == h && is_japanese(ch)) {
        if let Some((height, width, order, ends)) = strokes(cell, h) {
            runs.entry((advance, height, width, order))
                .or_default()
                .insert((ch, ends));
        }
    }
    if cols.len() >= 5 && (is_japanese(ch) || ('Ａ'..='Ｚ').contains(&ch)) {
        let mut left = with_kind(v, VariantKind::Cropped);
        left.bearing += 1;
        left.missing_column = -(cols[0] as i16);
        append_unique(clipped, (h, cols[1..].to_vec()), left);
        let mut right = with_kind(v, VariantKind::Cropped);
        right.missing_column = *cols.last().unwrap() as i16;
        append_unique(clipped, (h, cols[..cols.len() - 1].to_vec()), right);
        for edge in [0, h - 1] {
            if cell.iter().any(|c| (c >> edge) & 1 != 0) {
                let mut cut = with_kind(v, VariantKind::Cropped);
                if edge != 0 {
                    cut.cropped_bottom = cell[a..a + cols.len()]
                        .iter()
                        .map(|c| ((c >> (h - 1)) & 1) as u8)
                        .collect();
                }
                append_unique(
                    clipped,
                    (h, cols.iter().map(|c| c & !(1 << edge)).collect()),
                    cut,
                );
            }
        }
        if h == 12 {
            if let Some(cut) = cols.iter().position(|c| *c == 0) {
                if cols[..cut].iter().all(|c| c >> (h - 1) == 0) {
                    let mut moved = cols.to_vec();
                    moved[..cut].iter_mut().for_each(|c| *c <<= 1);
                    append_unique(fallback, (h, moved), with_kind(v, VariantKind::Composed));
                }
            }
        }
    }
}

fn voiced_shapes(kana: &BTreeMap<char, Vec<u16>>, fallback: &mut Alternatives) {
    for (&ch, cell) in kana {
        let norm: Vec<char> = ch.to_string().nfd().collect();
        if norm.len() != 2 {
            continue;
        }
        let Some(base) = kana.get(&norm[0]) else {
            continue;
        };
        let mark: &[u16] = match norm[1] {
            '\u{3099}' => &[1, 2, 1, 2],
            '\u{309a}' => &[2, 5, 2],
            _ => continue,
        };
        // The original 10px composition compares aligned full cells and
        // considers up to three overlapping columns. Incompatible advances
        // or a body narrower than that evidence are not reconstructible by
        // this operation; keep any real natural glyph but don't compose it.
        if base.len() != cell.len() {
            continue;
        }
        let body: Vec<u16> = base.iter().zip(cell).map(|(a, b)| a & b).collect();
        let Some((l, r)) = tight(&body) else { continue };
        if r - l < 3 {
            continue;
        }
        let columns: Vec<u16> = body[l..r].iter().map(|c| c << 2).collect();
        let v = Variant {
            face: 1,
            ch,
            bearing: l as i16,
            advance: 10,
            bold: false,
            cropped_bottom: vec![],
            missing_column: 0,
            kind: VariantKind::Composed,
        };
        for overlap in 1..=3 {
            for dy in 0..4 {
                let mut data = columns.clone();
                data.resize(data.len() + mark.len() - overlap, 0);
                if data.len() < mark.len() {
                    continue;
                }
                let at = data.len() - mark.len();
                for (a, b) in data[at..].iter_mut().zip(mark) {
                    *a |= b << dy;
                }
                append_unique(fallback, (12, data), v.clone());
            }
        }
    }
}

fn choose_initial(
    table: &mut HashMap<(u8, Vec<u8>), Option<char>>,
    face: u8,
    image: Vec<u8>,
    ch: char,
) {
    table
        .entry((face, image))
        .and_modify(|v| *v = None)
        .or_insert(Some(ch));
}

impl GlyphCatalog {
    pub(crate) fn build(modules: &Path) -> Result<Self> {
        let mut cells = Vec::new();
        let mut sources = Vec::new();
        read_misaki(modules, &mut cells, &mut sources)?;
        read_windows_faces(&mut cells, &mut sources)?;
        Ok(Self::from_cells(cells, sources))
    }

    pub(crate) fn from_cells(cells: Vec<GlyphCell>, sources: Vec<FontSource>) -> Self {
        let mut exact = Alternatives::new();
        let mut fallback = Alternatives::new();
        let mut clipped = Alternatives::new();
        let mut initials = HashMap::new();
        let mut runs = RunTable::new();
        let mut digits_raw: HashMap<Vec<u16>, BTreeSet<char>> = HashMap::new();
        let mut kana = BTreeMap::new();
        let mut fixed = HashMap::new();
        let mut level: BTreeMap<MaskKey, Variant> = BTreeMap::new();
        for glyph in &cells {
            let (face, ch, h, cell) = (glyph.face, glyph.ch, glyph.height, &glyph.columns);
            if !accepted(ch) || !matches!(h, 8 | 10 | 12) || cell.is_empty() || cell.len() > 16 {
                continue;
            }
            let Some((a, b)) = tight(cell) else { continue };
            let cols = &cell[a..b];
            let v = Variant {
                face,
                ch,
                bearing: a as i16,
                advance: cell.len() as i16,
                bold: false,
                cropped_bottom: vec![],
                missing_column: 0,
                kind: VariantKind::Exact,
            };
            append_unique(&mut exact, (h, cols.to_vec()), v.clone());
            edge_shapes(&v, cell, h, cols, &mut fallback, &mut clipped, &mut runs);
            if h == 10 && ('ぁ'..='ヺ').contains(&ch) {
                kana.insert(ch, cell.clone());
            }
            if h == 12 && ('０'..='９').contains(&ch) {
                for mask in narrowed(cols, h, true)
                    .into_iter()
                    .filter(|x| x.len() <= h / 2)
                {
                    if let Some(num) = nfkc(ch).chars().next() {
                        digits_raw.entry(mask).or_default().insert(num);
                    }
                }
            }
            if is_japanese(ch) || ('Ａ'..='Ｚ').contains(&ch) || ch == 'ー' {
                for mask in narrowed(cols, h, false) {
                    let mut adjusted = with_kind(&v, VariantKind::Compressed);
                    adjusted.advance -= (cols.len() - mask.len()) as i16;
                    append_unique(&mut fallback, (h, mask), adjusted);
                }
            }
            if (is_japanese(ch) || ('Ａ'..='Ｚ').contains(&ch) || ch == 'ー')
                && matches!(face, 2 | 4)
                && cell.len() == h
                && cols.iter().filter(|v| **v != 0).count() >= 5
            {
                let layer = imprint(cell, h);
                let mut crop = layer.clone();
                for y in 0..h {
                    if cell[a] >> y & 1 != 0 {
                        crop[y * h + a] = 0;
                    }
                }
                choose_initial(&mut initials, face, crop, ch);
                if face == 2 {
                    fixed.insert(ch, cell.clone());
                    for mask in crossbars(cell, h, a, b) {
                        append_unique(
                            &mut fallback,
                            (h, mask),
                            with_kind(&v, VariantKind::Composed),
                        );
                    }
                } else if let Some(gothic) = fixed.get(&ch) {
                    let upper = imprint(gothic, h);
                    let mut im = Vec::with_capacity(h * (h - 1));
                    for y in 0..h {
                        for x in 0..h - 1 {
                            let up = upper[y * h + x + 1];
                            im.push(if up != 0 { up } else { layer[y * h + x] });
                        }
                    }
                    choose_initial(&mut initials, 2, im, ch);
                    let union: Vec<u16> = gothic.iter().zip(cell).map(|(a, b)| a | b).collect();
                    if let Some((l, r)) = tight(&union) {
                        let mut both = with_kind(&v, VariantKind::Composed);
                        both.bearing = l as i16;
                        append_unique(&mut fallback, (h, union[l..r].to_vec()), both);
                    }
                }
            }
            if h == 12 {
                let mut bold = vec![0; cols.len() + 1];
                for (i, &c) in cols.iter().enumerate() {
                    bold[i] |= c;
                    bold[i + 1] |= c;
                }
                let mut b = with_kind(&v, VariantKind::Bold);
                b.bold = true;
                append_unique(&mut exact, (h, bold), b);
            }
            if "ーｰ一".contains(ch)
                && cols.iter().filter(|c| **c != *cols.last().unwrap()).count() == 1
            {
                level.insert(
                    (h, vec![*cols.last().unwrap(); cols.len()]),
                    with_kind(&v, VariantKind::Compressed),
                );
            }
        }
        voiced_shapes(&kana, &mut fallback);
        for (key, variants) in fallback {
            if variants
                .iter()
                .map(|v| nfkc(v.ch))
                .collect::<BTreeSet<_>>()
                .len()
                != 1
            {
                continue;
            }
            if variants[0].ch == '×' && exact.contains_key(&key) {
                for v in variants {
                    append_unique(&mut exact, key.clone(), v);
                }
            } else {
                exact.entry(key).or_insert(variants);
            }
        }
        for (key, v) in level {
            exact.entry(key).or_insert(vec![v]);
        }
        let digits = digits_raw
            .into_iter()
            .filter_map(|(cols, c)| {
                if c.len() == 1 && !exact.contains_key(&(12, cols.clone())) {
                    Some((cols, *c.iter().next().unwrap()))
                } else {
                    None
                }
            })
            .collect();
        let mut seeds: BTreeMap<Vec<u16>, BTreeSet<u8>> = BTreeMap::new();
        let mut shapes: BTreeMap<u8, Vec<Arc<Shape>>> = BTreeMap::new();
        for ((h, cols), variants) in &exact {
            let area = cols.iter().map(|c| c.count_ones()).sum::<u32>();
            if area < 2 {
                continue;
            }
            let rows = cols.iter().fold(0u16, |a, c| a | c).count_ones();
            let strong = rows >= 4
                && cols.iter().filter(|v| **v != 0).count() >= 4
                && area >= 9.max(rows + 2)
                && cols.iter().collect::<BTreeSet<_>>().len() >= 3
                && variants.iter().any(|v| is_japanese(v.ch));
            if strong {
                let shift = (*h - 8) / 2;
                seeds
                    .entry(cols.iter().map(|v| (v >> shift) & 255).collect())
                    .or_default()
                    .insert(*h as u8);
                if *h == 12 && variants[0].face == 1 {
                    seeds
                        .entry(cols.iter().map(|v| (v >> 3) & 255).collect())
                        .or_default()
                        .insert(10);
                }
            }
            shapes.entry(*h as u8).or_default().push(Arc::new(Shape {
                height: *h as u8,
                columns: cols.clone(),
                variants: variants.clone(),
                area: area as usize,
                anchor: strong,
                clipped: false,
            }));
        }
        for ((h, cols), variants) in clipped {
            if exact.contains_key(&(h, cols.clone()))
                || variants.iter().map(|v| v.ch).collect::<BTreeSet<_>>().len() != 1
            {
                continue;
            }
            let area = cols.iter().map(|c| c.count_ones()).sum::<u32>();
            if area >= 8
                && cols.iter().collect::<BTreeSet<_>>().len() >= 2
                && cols.first() != Some(&0)
                && cols.last() != Some(&0)
            {
                shapes.entry(h as u8).or_default().push(Arc::new(Shape {
                    height: h as u8,
                    columns: cols,
                    variants,
                    area: area as usize,
                    anchor: false,
                    clipped: true,
                }));
            }
        }
        let by_mask = shapes
            .values()
            .flatten()
            .map(|shape| ((shape.height, shape.columns.clone()), Arc::clone(shape)))
            .collect();
        Self {
            shapes,
            by_mask,
            seeds,
            initials,
            runs,
            digits,
            cells,
            sources,
            locator: OnceLock::new(),
        }
    }

    /// Bitmap-only runtime-bank oracle. Exact original cells only; neither
    /// compressed nor derived/cropped/overprinted candidates can authorize a
    /// role. Different character/face identities may share this silhouette.
    pub(crate) fn cell_silhouettes(&self) -> BTreeSet<(usize, usize, Vec<bool>)> {
        self.cells
            .iter()
            .filter_map(|cell| {
                let (left, right) = tight(&cell.columns)?;
                let cols = &cell.columns[left..right];
                let union = cols.iter().fold(0u16, |a, c| a | c);
                let top = union.trailing_zeros() as usize;
                let bottom = (16 - union.leading_zeros()) as usize;
                if top >= bottom || bottom > cell.height {
                    return None;
                }
                let pixels = (top..bottom)
                    .flat_map(|y| cols.iter().map(move |c| c >> y & 1 != 0))
                    .collect();
                Some((right - left, bottom - top, pixels))
            })
            .collect()
    }

    pub(crate) fn exact_shapes(&self, height: u8, columns: &[u16]) -> Vec<Arc<Shape>> {
        self.exact(height, columns).into_iter().collect()
    }

    pub(crate) fn exact(&self, height: u8, columns: &[u16]) -> Option<Arc<Shape>> {
        self.by_mask.get(&(height, columns.to_vec())).cloned()
    }

    /// Exact constrained initial image (row-major zero/fill, 1/ink, 2/shadow).
    /// Ambiguity must survive: there is no default first reading.
    pub(crate) fn initial(&self, face: u8, layer: &[u8]) -> Option<char> {
        self.initials
            .get(&(face, layer.to_vec()))
            .copied()
            .flatten()
    }

    pub(crate) fn measured_cell(&self, height: u8, columns: &[u16], advance: u8) -> Option<char> {
        let height = usize::from(height);
        let advance = usize::from(advance);
        if advance == 6 && height == 12 {
            let (a, b) = tight(columns)?;
            if let Some(ch) = self.digits.get(&columns[a..b]) {
                return Some(*ch);
            }
        }
        let (h, w, order, seen) = strokes(columns, height)?;
        for span in [Some(w), w.checked_sub(1)].into_iter().flatten() {
            if let Some(refs) = self.runs.get(&(advance, h, span, order.clone())) {
                let possible = refs
                    .iter()
                    .filter(|(_, r)| covers(r, &seen) && covers(&seen, r))
                    .map(|(c, _)| *c)
                    .collect::<BTreeSet<_>>();
                if !possible.is_empty() {
                    return if possible.len() == 1 {
                        possible.iter().next().copied()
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

    fn cell(ch: char, bits: &[u16]) -> GlyphCell {
        GlyphCell {
            face: 0,
            ch,
            height: 8,
            columns: bits.to_vec(),
        }
    }

    #[test]
    fn retain_full_advance_and_ambiguous_natural_masks() {
        let cat = GlyphCatalog::from_cells(
            vec![
                cell('あ', &[0, 2, 15, 10, 7, 0, 0, 0]),
                cell('お', &[2, 15, 10, 7, 0, 0, 0, 0]),
            ],
            vec![],
        );
        let shape = cat.shapes[&8]
            .iter()
            .find(|s| s.columns == [2, 15, 10, 7])
            .unwrap();
        assert!(shape.anchor);
        assert_eq!(shape.variants.len(), 2);
        assert_eq!(shape.variants[0].bearing, 1);
        assert_eq!(shape.variants[0].advance, 8);
        assert_eq!(shape.variants[1].bearing, 0);
        assert_eq!(shape.variants[1].advance, 8);
    }

    #[test]
    fn repeated_columns_contract_but_blank_and_unique_strokes_do_not() {
        assert_eq!(
            narrowed(&[1, 1, 2, 0, 0, 3, 3], 8, false),
            vec![
                vec![1, 2, 0, 0, 3],
                vec![1, 2, 0, 0, 3, 3],
                vec![1, 1, 2, 0, 0, 3]
            ]
        );
        assert_eq!(
            narrowed(&[1, 2, 0, 3, 4, 5, 6, 7], 12, false),
            Vec::<Vec<u16>>::new()
        );
    }

    #[test]
    fn exact_rounding_matches_old_python_length_round() {
        assert_eq!(python_round_26_6(64 * 4 + 32), 4);
        assert_eq!(python_round_26_6(64 * 5 + 32), 6);
        assert_eq!(python_round_26_6(64 * 4 + 33), 5);
        assert_eq!(ft_pixel(-33), -1);
        assert_eq!(ft_pixel(-32), 0);
    }

    #[test]
    fn marks_and_unrelated_edges_cannot_seed_a_line() {
        let cat = GlyphCatalog::from_cells(
            vec![
                cell('。', &[0, 2, 5, 2, 0, 0, 0, 0]),
                cell('一', &[0, 8, 8, 8, 8, 8, 0, 0]),
            ],
            vec![],
        );
        assert!(cat.seeds.is_empty());
    }
    #[test]
    fn installed_misaki_editions_retain_advance_cells() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let mut cells = Vec::new();
        let mut sources = Vec::new();
        read_misaki(&root, &mut cells, &mut sources).unwrap();
        assert_eq!(sources.len(), 2);
        assert!(sources
            .iter()
            .all(|s| s.loaded && s.height == 8 && s.sha256.len() == 64));
        assert_ne!(sources[0].sha256, sources[1].sha256);
        assert!(cells.iter().any(|g| g.ch == 'あ' && g.columns.len() == 8));
        assert!(cells
            .iter()
            .all(|g| g.columns.len() <= 8 && g.columns.iter().all(|c| *c <= 255)));
    }

    /// Oracle only, never a production dependency. Python and the Rust test
    /// process inspect the same locally installed font. Only counts and
    /// mismatched Unicode scalars are logged; font files or template rasters
    /// are not packaged, written to disk, or transferred.
    #[test]
    #[ignore = "requires Pillow in test environment and the local specified font(s)"]
    fn real_pillow_cell_oracle() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let python = std::env::var_os("WINDY_PICTURE_TEST_PYTHON").unwrap_or_else(|| {
            if cfg!(windows) {
                "python".into()
            } else {
                "python3".into()
            }
        });
        let override_font =
            std::env::var_os("WINDY_PICTURE_TEST_FONT").map(std::path::PathBuf::from);
        let specs: Vec<(std::path::PathBuf, isize, usize)> = if let Some(path) = override_font {
            let index = std::env::var("WINDY_PICTURE_TEST_FONT_INDEX")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
            vec![(path.clone(), index, 10), (path, index, 12)]
        } else if cfg!(windows) {
            let folder = std::env::var_os("WINDIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| "C:/Windows".into())
                .join("Fonts");
            vec![
                (folder.join("msgothic.ttc"), 0, 10),
                (folder.join("msgothic.ttc"), 0, 12),
                (folder.join("msgothic.ttc"), 2, 12),
                (folder.join("msmincho.ttc"), 0, 12),
            ]
        } else {
            panic!("set WINDY_PICTURE_TEST_FONT to a locally authorized font for Linux formula verification; system Windows parity requires the actual Windows faces");
        };
        let library = Library::init().unwrap();
        let chars = chars_cp932();
        let mut errors = Vec::new();
        let script = r#"
import json, sys, unicodedata, PIL
from PIL import ImageFont, features
path, idx, size = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
chars = json.load(sys.stdin)
font = ImageFont.truetype(path, size, index=idx)
allowed = '+＋－×÷≠=＝<>＜＞≦≧~～%％○☆★→↓↑←●◎△□■◆∞♪'
repertoire = {}
for code in list(range(32, 256)) + list(range(0x8100, 0xfd00)):
    try:
        c = code.to_bytes(1 if code < 256 else 2, 'big').decode('cp932')
    except UnicodeDecodeError:
        continue
    if len(c) == 1 and c.isprintable() and c.strip() and (c.isalnum() or unicodedata.category(c).startswith('P') or unicodedata.category(c) == 'Sc' or c in allowed):
        repertoire[ord(c)] = None
out = {}
for code in chars:
    ch = chr(code)
    mask, (x, y) = font.getmask2(ch, mode='1')
    advance = round(font.getlength(ch))
    if advance <= 0 or not all(mask.size):
        out[str(code)] = None
        continue
    w, h = mask.size
    cols = [0] * advance
    for at, pixel in enumerate(mask):
        if pixel:
            yy, xx = divmod(at, w)
            yy, xx = yy + y - 1, xx + x
            if 0 <= yy < size and 0 <= xx < advance:
                cols[xx] |= 1 << yy
    out[str(code)] = cols
print(json.dumps({'pillow':PIL.__version__, 'ft':features.version('freetype2'), 'layout':str(font.layout_engine), 'repertoire':list(repertoire), 'cells':out}))
"#;
        for (path, idx, h) in specs {
            assert!(
                path.is_file(),
                "font prerequisite missing: {:?}",
                path.file_name()
            );
            let face = library.new_face(&path, idx).unwrap();
            face.set_pixel_sizes(0, h as u32).unwrap();
            let wanted: Vec<char> = chars
                .iter()
                .copied()
                .filter(|ch| face.get_char_index(*ch as usize).is_some())
                .collect();
            let mut child = Command::new(&python)
                .arg("-c")
                .arg(script)
                .arg(&path)
                .arg(idx.to_string())
                .arg(h.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start local Pillow oracle");
            {
                let mut stdin = child.stdin.take().unwrap();
                serde_json::to_writer(
                    &mut stdin,
                    &wanted.iter().map(|c| *c as u32).collect::<Vec<_>>(),
                )
                .unwrap();
                stdin.flush().unwrap();
            }
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "Pillow oracle error: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let decoded: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let actual_chars: Vec<u32> =
                serde_json::from_value(decoded["repertoire"].clone()).unwrap();
            let rust_chars: Vec<u32> = chars.iter().map(|&c| c as u32).collect();
            if actual_chars != rust_chars {
                let old: BTreeSet<_> = actual_chars.iter().copied().collect();
                let new: BTreeSet<_> = rust_chars.iter().copied().collect();
                errors.push(format!(
                    "CP932 repertoire/order mismatch old={} new={} old-only={:?} new-only={:?}",
                    old.len(),
                    new.len(),
                    old.difference(&new).take(20).collect::<Vec<_>>(),
                    new.difference(&old).take(20).collect::<Vec<_>>()
                ));
            }
            let mut exact = 0;
            let mut differences = Vec::new();
            for ch in &wanted {
                let key = (*ch as u32).to_string();
                let old: Option<Vec<u16>> =
                    serde_json::from_value(decoded["cells"][&key].clone()).unwrap();
                let ours = freetype_cell(&face, h, *ch).unwrap();
                if old == ours {
                    exact += 1;
                } else {
                    differences.push(*ch as u32);
                }
            }
            println!("Pillow oracle {:?} TTC {} @{}px font SHA256={:x} Pillow={} FreeType={} RustFreeType={} layout={} equal={}/{} repertoire={} missing-original-glyphs={} differences(first 32 Unicode scalars)={:x?}",
                face.family_name(),idx,h,Sha256::digest(fs::read(&path).unwrap()),decoded["pillow"],decoded["ft"],freetype_version(&library),decoded["layout"],exact,wanted.len(),chars.len(),chars.len()-wanted.len(),differences.iter().take(32).collect::<Vec<_>>());
            if !differences.is_empty() {
                errors.push(format!(
                    "font {}px TTC {} differences {}/{}",
                    h,
                    idx,
                    differences.len(),
                    wanted.len()
                ));
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("; "));
    }
    #[test]
    fn f788_misaki_shape_inventory_golden() {
        // Generated independently from the frozen f788 rm_small_text.font_index
        // and its original Python automaton, using only the installed Misaki
        // archive. Includes every exact, transformed, clipped, weak and strong
        // mask plus all measured advances/bearings and the central-row seeds.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let mut cells = Vec::new();
        let mut sources = Vec::new();
        read_misaki(&root, &mut cells, &mut sources).unwrap();
        let catalog = GlyphCatalog::from_cells(cells, sources);
        let mut shapes: Vec<_> = catalog.shapes.values().flatten().collect();
        shapes.sort_by_key(|s| (s.height, &s.columns));
        let old_semantics: Vec<_> = shapes
            .iter()
            .map(|s| {
                let variants = s
                    .variants
                    .iter()
                    .map(|v| {
                        (
                            v.face,
                            v.ch as u32,
                            v.bearing,
                            v.advance,
                            v.bold,
                            v.cropped_bottom.clone(),
                            v.missing_column,
                        )
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                serde_json::json!([s.height, s.columns, variants, s.area, s.anchor, s.clipped])
            })
            .collect();
        let seeds: Vec<_> = catalog
            .seeds
            .iter()
            .map(|(mask, heights)| serde_json::json!([mask, heights]))
            .collect();
        let data = serde_json::to_vec(&serde_json::json!([old_semantics, seeds])).unwrap();
        let digest = format!("{:x}", Sha256::digest(&data));
        println!(
            "Misaki inventory shapes={} seeds={} clipped={} strong={} sha256={}",
            shapes.len(),
            catalog.seeds.len(),
            shapes.iter().filter(|s| s.clipped).count(),
            shapes.iter().filter(|s| s.anchor).count(),
            digest
        );
        if let Some(file) = std::env::var_os("WINDY_MISAKI_INVENTORY_ORACLE") {
            let old: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            let new: serde_json::Value = serde_json::from_slice(&data).unwrap();
            let rowmap = |v: &serde_json::Value| {
                v[0].as_array()
                    .unwrap()
                    .iter()
                    .map(|s| {
                        (
                            (
                                s[0].as_u64().unwrap(),
                                s[1].as_array()
                                    .unwrap()
                                    .iter()
                                    .map(|c| c.as_u64().unwrap())
                                    .collect::<Vec<_>>(),
                            ),
                            s.clone(),
                        )
                    })
                    .collect::<BTreeMap<_, _>>()
            };
            let a = rowmap(&old);
            let b = rowmap(&new);
            let old_only = a.keys().filter(|k| !b.contains_key(*k)).count();
            let new_only = b.keys().filter(|k| !a.contains_key(*k)).count();
            let changed = a
                .iter()
                .filter(|(k, v)| b.get(*k).is_some_and(|n| n != *v))
                .count();
            println!("oracle old_only={old_only} new_only={new_only} changed={changed}");
            for (k, v) in a
                .iter()
                .filter(|(k, v)| b.get(*k).is_some_and(|n| n != *v))
                .take(3)
            {
                println!("Misaki-only detail old={} new={}", v, b[k]);
            }
        }
        assert_eq!(
            digest,
            "271671644bed6eb6d3164f64880053c342413b47af06cf1ab154a5dc96e7e517"
        );
    }
    #[test]
    fn runtime_bank_silhouettes_are_raw_tight_cells_only() {
        let cat = GlyphCatalog::from_cells(vec![cell('あ', &[0, 4, 12, 12, 8, 16, 0, 0])], vec![]);
        let got = cat.cell_silhouettes();
        assert_eq!(got.len(), 1);
        assert!(got.contains(&(
            5,
            3,
            vec![
                true, true, true, false, false, false, true, true, true, false, false, false,
                false, false, true
            ]
        )));
    }
    #[test]
    #[ignore = "requires independent legacy profile oracle from legally available fonts"]
    fn frozen_legacy_all_variant_profiles() {
        #[derive(serde::Deserialize)]
        struct Expected {
            count: usize,
            sha: String,
        }
        #[derive(serde::Deserialize)]
        struct Oracle {
            cells: Vec<(u8, u32, usize, Vec<u16>)>,
            expected: BTreeMap<String, Expected>,
        }
        let file = std::env::var_os("WINDY_PICTURE_VARIANT_ORACLE")
            .expect("legally available profile oracle");
        let oracle: Oracle = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let mut cells = Vec::new();
        let mut sources = Vec::new();
        read_misaki(&root, &mut cells, &mut sources).unwrap();
        cells.extend(
            oracle
                .cells
                .into_iter()
                .map(|(face, ch, height, columns)| GlyphCell {
                    face,
                    ch: char::from_u32(ch).unwrap(),
                    height,
                    columns,
                }),
        );
        let cat = GlyphCatalog::from_cells(cells, sources);
        let mut shapes: Vec<_> = cat.shapes.values().flatten().collect();
        shapes.sort_by_key(|s| (s.height, &s.columns));
        let shapes: Vec<_> = shapes
            .iter()
            .map(|s| {
                let variants = s
                    .variants
                    .iter()
                    .map(|v| {
                        (
                            v.face,
                            v.ch as u32,
                            v.bearing,
                            v.advance,
                            v.bold,
                            v.cropped_bottom.clone(),
                            v.missing_column,
                        )
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                serde_json::json!([s.height, s.columns, variants, s.area, s.anchor, s.clipped])
            })
            .collect();
        let seeds: Vec<_> = cat
            .seeds
            .iter()
            .map(|(mask, heights)| serde_json::json!([mask, heights]))
            .collect();
        let mut initials: Vec<_> = cat.initials.iter().collect();
        initials.sort_by_key(|(k, _)| *k);
        let initials: Vec<_> = initials
            .into_iter()
            .map(|((face, data), ch)| serde_json::json!([face, data, ch.map(|c| c as u32)]))
            .collect();
        let mut runs: Vec<_> = cat.runs.iter().collect();
        runs.sort_by_key(|(k, _)| *k);
        let runs: Vec<_> = runs
            .into_iter()
            .map(|((advance, height, width, order), candidates)| {
                serde_json::json!([
                    [advance, height, width, order],
                    candidates
                        .iter()
                        .map(|(ch, strokes)| (*ch as u32, strokes))
                        .collect::<Vec<_>>()
                ])
            })
            .collect();
        let mut digits: Vec<_> = cat.digits.iter().collect();
        digits.sort_by_key(|(k, _)| *k);
        let digits: Vec<_> = digits
            .into_iter()
            .map(|(mask, ch)| serde_json::json!([mask, *ch as u32]))
            .collect();
        let sections = [
            ("shapes", shapes),
            ("seeds", seeds),
            ("initials", initials),
            ("runs", runs),
            ("digits", digits),
        ];
        let old_sections: Option<serde_json::Value> =
            std::env::var_os("WINDY_PICTURE_VARIANT_SECTIONS")
                .map(|path| serde_json::from_slice(&fs::read(path).unwrap()).unwrap());
        let mut errors = Vec::new();
        for (name, rows) in sections {
            let expected = &oracle.expected[name];
            let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&rows).unwrap()));
            println!(
                "legacy profile section {name} old={} new={} sha={digest}",
                expected.count,
                rows.len()
            );
            if expected.sha != digest || expected.count != rows.len() {
                errors.push(name.to_owned());
                if let Some(old) = &old_sections {
                    let key = |v: &serde_json::Value| {
                        if name == "shapes" || name == "initials" {
                            serde_json::to_string(&serde_json::json!([v[0], v[1]])).unwrap()
                        } else {
                            serde_json::to_string(&v[0]).unwrap()
                        }
                    };
                    let a = old[name]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| (key(v), v))
                        .collect::<BTreeMap<_, _>>();
                    let b = rows.iter().map(|v| (key(v), v)).collect::<BTreeMap<_, _>>();
                    println!(
                        "profile {name} old-only={} new-only={} changed={}",
                        a.keys().filter(|k| !b.contains_key(*k)).count(),
                        b.keys().filter(|k| !a.contains_key(*k)).count(),
                        a.iter()
                            .filter(|(k, v)| b.get(*k).is_some_and(|n| n != *v))
                            .count()
                    );
                    for (k, v) in a
                        .iter()
                        .filter(|(k, v)| b.get(*k).is_some_and(|n| n != *v))
                        .take(2)
                    {
                        println!("profile changed old {v} new {}", b[k]);
                    }
                    if let Some((_, v)) = a.iter().find(|(k, _)| !b.contains_key(*k)) {
                        println!("profile old-only example {v}");
                    }
                    if let Some((_, v)) = b.iter().find(|(k, _)| !a.contains_key(*k)) {
                        println!("profile new-only example {v}");
                    }
                }
            }
        }
        assert!(errors.is_empty(), "inventory sections differ: {:?}", errors);
    }
    #[test]
    fn voiced_composition_respects_aligned_measured_body_precondition() {
        let make = |ch, columns: &[u16]| GlyphCell {
            face: 1,
            ch,
            height: 10,
            columns: columns.to_vec(),
        };
        let base = [0, 28, 20, 63, 16, 4, 0, 0, 0, 0];
        let voiced = [0, 28, 20, 63, 16, 4, 2, 1, 0, 0];
        let cat = GlyphCatalog::from_cells(vec![make('か', &base), make('が', &voiced)], vec![]);
        assert!(cat.shapes.get(&12).unwrap().iter().any(|s| s
            .variants
            .iter()
            .any(|v| v.face == 1 && v.ch == 'が' && v.kind == VariantKind::Composed)));
        let narrow = [0, 4, 12, 0, 0, 0, 0, 0, 0, 0];
        let mismatch = [0, 4, 12, 1, 0, 0, 0, 0, 0];
        let bad =
            GlyphCatalog::from_cells(vec![make('か', &narrow), make('が', &mismatch)], vec![]);
        assert!(bad.shapes.get(&12).is_none());
        assert!(bad.shapes[&10]
            .iter()
            .any(|s| s.variants.iter().any(|v| v.ch == 'が')));
    }
}
