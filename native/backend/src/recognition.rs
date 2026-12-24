//! Exact bitmap cell recognition, independent of Tk, Pillow and numpy.
//! Only publish complete runs on independently reversible source pixels.
use super::*;
use crate::raster::{Raster, fingerprint};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::{Compression, write::ZlibEncoder};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Write},
};

mod local;
pub(crate) mod periodic;
type Fonts = HashMap<(usize, usize), HashMap<Vec<u16>, char>>;
fn insert(table: &mut Fonts, height: usize, ch: char, cols: Vec<u16>) {
    let ink = cols.iter().map(|v| v.count_ones()).sum::<u32>();
    // Sparse punctuation is meaningful when surrounded by an otherwise
    // exact semantic run; it never satisfies the Japanese text gate itself.
    let sparse_punctuation = matches!(
        ch,
        '・' | '･'
            | '、'
            | '。'
            | '：'
            | '；'
            | '！'
            | '？'
            | '，'
            | '．'
            | ':'
            | ';'
            | ','
            | '.'
            | '!'
            | '?'
            | '-'
            | '－'
            | '−'
    );
    if cols.len() < 3
        || ink == 0
        || ink < 5 && !sparse_punctuation
        || ch.is_control()
        || ch.is_whitespace()
    {
        return;
    }
    let font = table.entry((height, cols.len())).or_default();
    font.entry(cols)
        .and_modify(|v| {
            if *v != ch && *v != '\0' {
                *v = '\0'
            }
        })
        .or_insert(ch);
}
#[cfg(windows)]
fn windows_font(table: &mut Fonts, face: &str, size: i32) {
    use windows_sys::Win32::{Foundation::SIZE, Graphics::Gdi::*};
    let name: Vec<u16> = face.encode_utf16().chain(Some(0)).collect();
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = 32;
    info.bmiHeader.biHeight = -24;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let mut pixels = std::ptr::null_mut();
    // SAFETY: 32 x 24 top-down DIB, four bytes per pixel, flushed before
    // reading. All handles are unselected and destroyed on this thread.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return;
        }
        let bmp = CreateDIBSection(
            dc,
            &info,
            DIB_RGB_COLORS,
            &mut pixels,
            std::ptr::null_mut(),
            0,
        );
        let font = CreateFontW(-size, 0, 0, 0, 400, 0, 0, 0, 128, 0, 0, 3, 0, name.as_ptr());
        if !bmp.is_null() && !font.is_null() && !pixels.is_null() {
            let old = SelectObject(dc, bmp);
            let old_font = SelectObject(dc, font);
            SetTextColor(dc, 0xffffff);
            SetBkMode(dc, TRANSPARENT as i32);
            let mut actual = [0u16; 64];
            let n = GetTextFaceW(dc, actual.len() as i32, actual.as_mut_ptr());
            let matches = if n > 0 {
                let actual = String::from_utf16_lossy(&actual[..(n as usize).min(actual.len())])
                    .trim_end_matches('\0')
                    .to_lowercase();
                actual == face.to_lowercase()
                    || match face {
                        "MS Gothic" => actual == "ｍｓ ゴシック",
                        "MS PGothic" => actual == "ｍｓ ｐゴシック",
                        "MS Mincho" => actual == "ｍｓ 明朝",
                        _ => false,
                    }
            } else {
                false
            };
            // GDI may substitute a different installed font. Do not add its
            // glyphs under a requested but unavailable supported face.
            if matches {
                for code in (32u16..=255).chain(0x8100..=0xfcff) {
                    let bytes = code.to_be_bytes();
                    let Some(txt) = encoding_rs::SHIFT_JIS
                        .decode_without_bom_handling_and_without_replacement(
                            &bytes[usize::from(code < 256)..],
                        )
                    else {
                        continue;
                    };
                    let mut chars = txt.chars();
                    let Some(ch) = chars.next() else { continue };
                    if chars.next().is_some() || ch.len_utf16() != 1 {
                        continue;
                    }
                    let c = ch as u16;
                    let mut extent = SIZE::default();
                    if GetTextExtentPoint32W(dc, &c, 1, &mut extent) == 0
                        || !(3..=size + 1).contains(&extent.cx)
                    {
                        continue;
                    }
                    std::ptr::write_bytes(pixels, 0, 32 * 24 * 4);
                    TextOutW(dc, 4, 0, &c, 1);
                    GdiFlush();
                    let bits = std::slice::from_raw_parts(pixels.cast::<u32>(), 32 * 24);
                    let cols = (0..extent.cx as usize)
                        .map(|x| {
                            (0..size as usize)
                                .fold(0u16, |a, y| a | ((bits[32 * y + x + 4] != 0) as u16) << y)
                        })
                        .collect();
                    insert(table, size as usize, ch, cols);
                }
            }
            SelectObject(dc, old_font);
            SelectObject(dc, old);
        }
        if !font.is_null() {
            DeleteObject(font);
        }
        if !bmp.is_null() {
            DeleteObject(bmp);
        }
        DeleteDC(dc);
    }
}
fn fonts(modules: &Path) -> Result<Fonts> {
    let mut table = HashMap::new();
    let archive = modules.join("PictureFonts/misaki-gothic.zip");
    if archive.exists() {
        let mut zip = zip::ZipArchive::new(fs::File::open(archive)?)?;
        for name in ["2021.columns", "2012.columns"] {
            let mut bytes = vec![];
            zip.by_name(name)?.read_to_end(&mut bytes)?;
            for row in bytes.chunks_exact(13) {
                let Some(c) = char::from_u32(u32::from_le_bytes(row[..4].try_into()?)) else {
                    continue;
                };
                insert(
                    &mut table,
                    8,
                    c,
                    row[5..]
                        .iter()
                        .take(row[4] as usize)
                        .map(|c| c.reverse_bits() as u16)
                        .collect(),
                );
            }
        }
    }
    #[cfg(windows)]
    for (face, h) in [
        ("MS Gothic", 12),
        ("MS PGothic", 12),
        ("MS Gothic", 10),
        ("MS Mincho", 12),
    ] {
        windows_font(&mut table, face, h);
    }
    Ok(table)
}
pub fn packed(raw: &[u8]) -> Result<String> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw)?;
    Ok(enc.finish()?.iter().map(|b| format!("{b:02x}")).collect())
}
fn window_top(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    y: usize,
    x: usize,
    color: u32,
) -> Option<[usize; 2]> {
    if x >= width || pixel(x, y) != Some(color) {
        return None;
    }
    let mut l = x;
    let mut r = x + 1;
    while l > 0 && pixel(l - 1, y) == Some(color) {
        l -= 1;
    }
    while r < width && pixel(r, y) == Some(color) {
        r += 1;
    }
    (r - l <= 514).then_some([l, r])
}
// For a field abutting a visible coloured window wall, independent internal
// columns can establish the same paper without a fictional blank outside.
pub(crate) fn window_paper(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    area: [usize; 4],
    paper: &[u32],
    font_size: usize,
) -> Option<[usize; 2]> {
    let [l, t, r, b] = area;
    if r <= l || b <= t || paper.len() != b - t || r > width {
        return None;
    }
    let domain = window_top(&pixel, width, t, l, paper[0])?;
    let [dl, dr] = domain;
    if r > dr || l - dl >= 2 && dr - r >= 2 {
        return None;
    }
    // If a side is not independently inside the same top stripe, it has to
    // meet an actual image edge or two full-height non-paper wall columns.
    for (edge, side) in [(dl, false), (dr, true)] {
        let abuts = if side { dr - r < 2 } else { l - dl < 2 };
        if !abuts {
            continue;
        }
        let outer: Vec<_> = if side {
            (edge..(edge + 2).min(width)).collect()
        } else {
            (edge.saturating_sub(2)..edge).collect()
        };
        if !outer.is_empty()
            && outer
                .iter()
                .any(|x| (t..b).any(|y| pixel(*x, y) == Some(paper[y - t])))
        {
            return None;
        }
    }
    let pairs: Vec<_> = (dl..dr.saturating_sub(1))
        .filter(|x| {
            (t..b).all(|y| {
                pixel(*x, y) == Some(paper[y - t]) && pixel(x + 1, y) == Some(paper[y - t])
            })
        })
        .collect();
    let (&a, &z) = (pairs.first()?, pairs.last()?);
    // Hold-out paper positions are raw full columns, chosen before any glyph
    // fitting. At least one lies within the proposed field, and widely
    // separated evidence is required instead of a tiny coincidental gap.
    if z - a < font_size
        || !pairs.iter().any(|x| *x >= l && *x + 1 < r)
        || a >= dl + (dr - dl) / 2
        || z < dl + (dr - dl) / 2
    {
        return None;
    }
    Some(domain)
}
pub(crate) fn window_boundary_not_ink(
    pixel: impl Fn(usize, usize) -> Option<u32>,
    width: usize,
    area: [usize; 4],
    domain: [usize; 2],
    ink: &[u32],
    shadow: Option<u32>,
) -> bool {
    let [l, t, r, b] = area;
    let [dl, dr] = domain;
    if dl > l || dr < r || dr > width {
        return false;
    }
    for (edge, side) in [(dl, false), (dr, true)] {
        let abuts = if side { dr - r < 2 } else { l - dl < 2 };
        if abuts {
            // Only the immediately adjacent wall column must be free of
            // this field's ink; farther pixels may belong to a protected
            // neighbouring icon. window_paper independently checks both
            // exterior columns against the proposed paper.
            let outer: Vec<_> = if side {
                (edge..(edge + 1).min(width)).collect()
            } else {
                (edge.saturating_sub(1)..edge).collect()
            };
            if outer.iter().any(|x| {
                (t..b).any(|y| pixel(*x, y).is_some_and(|c| shadow == Some(c) || ink.contains(&c)))
            }) {
                return false;
            }
        }
    }
    true
}
fn dominant(data: &[u8]) -> u8 {
    let mut bins = [0usize; 256];
    for c in data {
        bins[*c as usize] += 1;
    }
    bins.iter().enumerate().max_by_key(|(_, n)| **n).unwrap().0 as u8
}
pub fn region(img: &Raster, name: &str, area: [i32; 4], text: &str) -> Result<Value> {
    let [l, t, r, b] = area;
    if img.direct_color() || !img.original_indexed() {
        let (iw, ih) = (img.image.width() as usize, img.image.height() as usize);
        ensure!(
            l >= 0
                && t >= 0
                && r > l
                && b > t
                && r as usize <= iw
                && b as usize <= ih
                && b - t <= 16,
            "请选择受支持的单行文字"
        );
        let width = (r - l) as usize;
        let height = (b - t) as usize;
        let (pixels, palette) = if img.direct_color() {
            let (p, c) = img.local_colors(area)?;
            ensure!(
                c.iter().all(|v| v.to_le_bytes()[3] == 255),
                "真彩框目标透明"
            );
            (p, Some(c))
        } else {
            ensure!(img.indices.len() == iw * ih, "原图格式不支持无损写入");
            let p: Vec<_> = (t as usize..b as usize)
                .flat_map(|j| {
                    img.indices[j * iw + l as usize..j * iw + r as usize]
                        .iter()
                        .copied()
                })
                .collect();
            ensure!(p.iter().all(|v| img.opaque_index(*v)), "目标透明");
            (p, None)
        };
        let colors: std::collections::BTreeSet<_> = pixels.iter().copied().collect();
        ensure!(colors.len() == 2, "手工框须有不透明的单色底和单色字");
        let bg = dominant(&pixels);
        ensure!(
            (0..width).all(|i| pixels[i] == bg)
                || (0..width).all(|i| pixels[(height - 1) * width + i] == bg),
            "手工框须保留可验证的纯色空白边"
        );
        let fg = *colors.iter().find(|v| **v != bg).unwrap();
        let mut ink = vec![0; 2 * width];
        for (i, &v) in pixels.iter().enumerate() {
            if v != bg {
                ink[i / 8] |= 128 >> (i % 8);
            }
        }
        let count = text.chars().count();
        ensure!(
            count > 0 && count <= width && !text.contains(['\n', '\r', '\0']),
            "请核对选区文字"
        );
        let advances: Vec<_> = (0..count)
            .map(|i| (i + 1) * width / count - i * width / count)
            .collect();
        let mut result = json!({"file":name,"x":l,"y":t,"width":width,"height":height,"scale":1,
            "font_size":height,"kind":"fixed","text":text,"advances":[advances],"ink":packed(&ink)?,
            "ink_palette":packed(&pixels.iter().filter(|v|**v!=bg).copied().collect::<Vec<_>>())?,
            "background":packed(&vec![bg;16*width])?,"source_background":packed(&vec![bg;width*height])?,
            "source_ink_rows":vec![fg;height],"shadow":null,"atlas":null,"styles":{},
            "limits":area,"placement":{"align":"left","bounds":area},"exact_local":true,"manual_solid":true
        });
        if let Some(p) = palette {
            result["local_colors"] = json!(p);
        }
        return Ok(result);
    }
    let w = img.image.width() as usize;
    let h = img.image.height() as usize;
    ensure!(
        l >= 0
            && t >= 0
            && r > l
            && b > t
            && r <= w as i32
            && b <= h as i32
            && b - t <= 16
            && img.indices.len() == w * h,
        "请选择索引图中的单行文字"
    );
    let width = (r - l) as usize;
    let height = (b - t) as usize;
    let mut pixels = vec![];
    for y in t..b {
        pixels.extend_from_slice(
            &img.indices[y as usize * w + l as usize..y as usize * w + r as usize],
        );
    }
    let bg = dominant(&pixels);
    let mut ink = vec![0u8; 2 * width];
    let mut colors = vec![];
    for (i, c) in pixels.iter().enumerate() {
        if *c != bg {
            ink[i / 8] |= 128 >> (i % 8);
            colors.push(*c);
        }
    }
    let count = text.chars().count();
    ensure!(
        count > 0 && count <= width && !colors.is_empty() && !text.contains(['\n', '\r', '\0']),
        "请核对选区文字"
    );
    let advances: Vec<_> = (0..count)
        .map(|i| (i + 1) * width / count - i * width / count)
        .collect();
    Ok(
        json!({"file":name,"x":l,"y":t,"width":width,"height":height,"scale":1,"font_size":height,"kind":"fixed","text":text,"advances":[advances],"ink":packed(&ink)?,"ink_palette":packed(&colors)?,"background":packed(&vec![bg;16*width])?,"shadow":null,"atlas":null,"styles":{},"limits":area,"placement":{"align":"left","bounds":area}}),
    )
}
pub fn recognize(img: &Raster, name: &str, modules: &Path) -> Result<Vec<Value>> {
    scan(img, name, &fonts(modules)?)
}
pub(crate) fn recognize_scoped(
    img: &Raster,
    name: &str,
    modules: &Path,
    allow_local: bool,
) -> Result<Vec<Value>> {
    scan_with_local(img, name, &fonts(modules)?, allow_local)
}
fn scan(img: &Raster, name: &str, fonts: &Fonts) -> Result<Vec<Value>> {
    scan_with_local(img, name, fonts, true)
}
// Compatibility search is still useful for the original whole-band exact
// glyphs, but a full-height wall is geometry, not a character slot. Only
// classify a slot when every nonempty column extends beyond the font band.
pub(super) fn vertical_slot(mask: &[u16], size: usize) -> bool {
    mask.iter().any(|&m| m != 0) && mask.iter().all(|&m| m == 0 || m == (1u16 << size) - 1)
}
pub(super) fn physical_wall_slot(
    mask: &[u16],
    x: usize,
    y: usize,
    size: usize,
    height: usize,
    pixel: impl Fn(usize, usize) -> Option<u32>,
) -> bool {
    let mut ink = false;
    for (i, &m) in mask.iter().enumerate() {
        if m == 0 {
            continue;
        }
        if m != (1u16 << size) - 1 {
            return false;
        }
        let xx = x + i;
        let Some(color) = pixel(xx, y) else {
            return false;
        };
        if (y..y + size).any(|j| pixel(xx, j) != Some(color)) {
            return false;
        }
        let mut t = y;
        let mut b = y + size;
        while t > 0 && pixel(xx, t - 1) == Some(color) {
            t -= 1;
        }
        while b < height && pixel(xx, b) == Some(color) {
            b += 1;
        }
        if b - t < 2 * size {
            return false;
        }
        ink = true;
    }
    ink
}

// A legacy exact mask may consist of multiple original colours, but if
// colours differ *within* a glyph row, it can be arbitrary nearby art folded
// into the mask. Independently prove opaque flat paper and one foreground
// colour per row, retaining a genuine row gradient and actual glyph advances.
fn proven_legacy_layout(
    img: &Raster,
    name: &str,
    area: [i32; 4],
    text: &str,
    advances: Vec<usize>,
    bg: u8,
) -> Result<Option<Value>> {
    let [l, t, r, b] = area.map(|n| n as usize);
    let iw = img.image.width() as usize;
    let width = r - l;
    let height = b - t;
    if l < 2 || r + 2 > iw || !img.opaque_index(bg) {
        return Ok(None);
    }
    let Some(paper_rgba) = img.original_rgba_code(bg as u32) else {
        return Ok(None);
    };
    let mut observed = Vec::new();
    for j in t..b {
        if [l - 2, l - 1, r, r + 1]
            .iter()
            .any(|&x| img.indices[j * iw + x] != bg)
        {
            return Ok(None);
        }
        let mut row = None;
        for &v in &img.indices[j * iw + l..j * iw + r] {
            if v == bg {
                continue;
            }
            if !img.opaque_index(v)
                || img.original_rgba_code(v as u32) == Some(paper_rgba)
                || row.is_some_and(|old| old != v)
            {
                return Ok(None);
            }
            row = Some(v);
        }
        observed.push(row);
    }
    if observed.iter().all(Option::is_none) {
        return Ok(None);
    }
    let rows: Vec<u8> = observed
        .iter()
        .enumerate()
        .map(|(j, c)| {
            c.unwrap_or_else(|| {
                observed
                    .iter()
                    .enumerate()
                    .filter_map(|(k, c)| c.map(|v| (j.abs_diff(k), v)))
                    .min_by_key(|v| v.0)
                    .unwrap()
                    .1
            })
        })
        .collect();
    let mut layout = region(img, name, area, text)?;
    layout["source_background"] = packed(&vec![bg; width * height])?.into();
    layout["source_ink_rows"] = json!(rows);
    layout["source_tracking"] = json!(0);
    layout["advances"] = json!([advances]);
    layout["exact_local"] = json!(true);
    Ok(Some(layout))
}

fn scan_with_local(
    img: &Raster,
    name: &str,
    fonts: &Fonts,
    allow_local: bool,
) -> Result<Vec<Value>> {
    let w = img.image.width() as usize;
    let h = img.image.height() as usize;
    if w < 8 || h < 8 {
        return Ok(vec![]);
    }
    let mut hits = vec![];
    let mut legacy_layouts = BTreeMap::new();
    if img.original_indexed() && img.indices.len() == w * h {
        for size in [12usize, 10, 8] {
            if size > h {
                continue;
            }
            let mut widths: Vec<_> = fonts
                .iter()
                .filter(|((height, _), _)| *height == size)
                .map(|((_, w), f)| (*w, f))
                .collect();
            widths.sort_by_key(|(w, _)| std::cmp::Reverse(*w));
            let mut cols = vec![0u16; w];
            let mut bgs = vec![0u8; w];
            for y in 0..=h - size {
                for x in 0..w {
                    let mut col = [0u8; 16];
                    for j in 0..size {
                        col[j] = img.indices[(y + j) * w + x];
                    }
                    let mut majority = 0i32;
                    let mut common = 0;
                    for c in &col[..size] {
                        if majority == 0 {
                            common = *c
                        }
                        majority += if common == *c { 1 } else { -1 };
                    }
                    bgs[x] = common;
                }
                let bg = dominant(&bgs);
                for (x, mask) in cols.iter_mut().enumerate() {
                    *mask = 0;
                    for j in 0..size {
                        if img.indices[(y + j) * w + x] != bg {
                            *mask |= 1 << j;
                        }
                    }
                }
                let mut x = 0;
                while x < w {
                    let start = x;
                    let mut line = String::new();
                    let mut advances = Vec::new();
                    let mut ambiguous_vertical = false;
                    while let Some((width, c)) = widths.iter().find_map(|(width, font)| {
                        let c = *font.get(cols.get(x..x + width)?)?;
                        (c != '\0').then_some((*width, c))
                    }) {
                        if physical_wall_slot(&cols[x..x + width], x, y, size, h, |xx, yy| {
                            img.image
                                .get_pixel_checked(xx as u32, yy as u32)
                                .filter(|v| v[3] == 255)
                                .map(|v| u32::from_le_bytes(v.0))
                        }) {
                            break;
                        }
                        ambiguous_vertical |= vertical_slot(&cols[x..x + width], size);
                        x += width;
                        line.push(c);
                        advances.push(width);
                    }
                    if ambiguous_vertical {
                        // A short solid stroke has no proof of decorative vs
                        // textual role. Do not export it, or a suffix of this
                        // same exact run; the independent local path can
                        // recognize fields on the other side of real walls.
                        continue;
                    }
                    if local::valid_japanese(&line)
                        && !cols[start.saturating_sub(3)..start].iter().any(|m| *m != 0)
                        && !cols[x..(x + 3).min(w)].iter().any(|m| *m != 0)
                    {
                        let area = [start as i32, y as i32, x as i32, (y + size) as i32];
                        let source: Vec<_> = (y..y + size)
                            .flat_map(|j| img.indices[j * w + start..j * w + x].iter().copied())
                            .collect();
                        if dominant(&source) != bg || source.iter().any(|v| !img.opaque_index(*v)) {
                            continue;
                        }
                        if !hits.iter().any(|(b, _): &([i32; 4], String)| {
                            b[0] < area[2] && area[0] < b[2] && b[1] < area[3] && area[1] < b[3]
                        }) {
                            if let Some(layout) =
                                proven_legacy_layout(img, name, area, &line, advances, bg)?
                            {
                                legacy_layouts.insert(area, layout);
                                hits.push((area, line));
                            }
                        }
                    } else {
                        x = start + 1;
                    }
                }
            }
        }
    }
    hits.sort_by_key(|r| (r.0[1], r.0[0]));
    let mut rows = if allow_local {
        local::scan(img, name, fonts, &hits)?
    } else {
        vec![]
    };
    for (b, t) in hits {
        if !rows
            .iter()
            .any(|r| r["limits"] == json!(b) && r["text"] == t)
        {
            if let Some(layout) = legacy_layouts.remove(&b) {
                rows.push(layout);
            }
        }
    }
    rows.sort_by_key(|r| (raster::num(&r["y"]), raster::num(&r["x"])));
    Ok(rows)
}
fn collect(root: &Path, dir: &Path, entries: &mut BTreeMap<String, PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for f in fs::read_dir(dir)? {
        let f = f?;
        let path = f.path();
        if f.file_type()?.is_dir() {
            collect(root, &path, entries)?;
        } else if f.file_type()?.is_file()
            && matches!(
                path.extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .as_str(),
                "bmp" | "png" | "xyz"
            )
        {
            let rel = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            let key = rel
                .strip_prefix("Picture/")
                .filter(|v| !v.contains('/'))
                .unwrap_or(&rel);
            entries.insert(key.to_owned(), path);
        }
    }
    Ok(())
}
pub fn blocks(layout: &Value) -> Value {
    let mut files = BTreeMap::<String, Vec<_>>::new();
    for (id, r) in map(&layout["assets"]) {
        let name = s(&r["file"]);
        let suffix = if r["frame"].is_number() {
            format!("|{}x{}|{}", r["grid"][0], r["grid"][1], r["frame"])
        } else {
            String::new()
        };
        let text = s(&r["text"]);
        let block = format!(
            "#PictureText# {} {id}\n{text}\n##\n",
            text.matches('\n').count() + 1
        );
        for key in [name, name.rsplit_once('.').map(|q| q.0).unwrap_or(name)] {
            files.entry(format!("{key}{suffix}")).or_default().push((
                raster::num(&r["y"]),
                raster::num(&r["x"]),
                block.clone(),
            ));
        }
    }
    let mut result = json!({});
    for (name, mut rows) in files {
        rows.sort_by_key(|v| (v.0, v.1));
        result[name] = rows
            .into_iter()
            .map(|v| v.2)
            .collect::<Vec<_>>()
            .join("\n")
            .into();
    }
    result
}
pub fn prepare(p: &Paths, modules: &Path, folder: &Path, out: &Events) -> Result<Value> {
    let mut entries = BTreeMap::new();
    for d in ["Picture", "Title", "Panorama"] {
        collect(&p.game, &p.game.join(d), &mut entries)?;
    }
    let previous = p.game.join("StringScripts_Origin/PictureText");
    let mut layout = object(&previous.join("layout.json"))?;
    let mut records = object(&p.pictures.join("inventory.json"))?;
    if layout.is_object() && layout.get("assets").is_none() {
        layout = json!({"assets":{},"picture_types":{},"atlases":[]});
    }
    if entries.is_empty() && map(&layout["assets"]).next().is_none() {
        return Ok(records);
    }
    let mut templates = None;
    let names = entries.into_iter().collect::<Vec<_>>();
    let mut stems = HashMap::<String, usize>::new();
    let stem = |name: &str| {
        name.rsplit_once('.')
            .map(|r| r.0)
            .unwrap_or(name)
            .to_lowercase()
    };
    for (name, _) in &names {
        *stems.entry(stem(name)).or_default() += 1;
    }
    let frames_file = folder
        .parent()
        .context("图片导出路径无效")?
        .join("frames.json");
    let frames = object(&frames_file).ok().filter(|_| frames_file.is_file());
    let framed = |name: &str| -> bool {
        let Some(f) = &frames else {
            return true;
        };
        let full = name.to_lowercase();
        let base = stem(name);
        map(f).any(|(key, uses)| {
            let key = key.to_lowercase();
            (key == full || key == base)
                && uses.as_array().is_none_or(|us| {
                    us.iter().any(|u| {
                        u["Item1"].as_i64() != Some(0)
                            || u["Item2"].as_i64() != Some(0)
                            || u["Item3"].as_i64().is_none()
                    })
                })
        })
    };
    for (i, batch) in names.chunks(64).enumerate() {
        out.running()?;
        out.status(&format!("正在识别图片文字… {}/{}", i * 64, names.len()));
        if templates.is_none() && batch.iter().any(|(name, _)| records.get(name).is_none()) {
            templates = Some(fonts(modules)?);
        }
        let found: Vec<_> = batch
            .par_iter()
            .map(|(name, path)| -> Result<_> {
                if records.get(name).is_some() {
                    return Ok(None);
                }
                let data = fs::read(path)?;
                let id = fingerprint(&data);
                let Ok(img) = Raster::read(path) else {
                    return Ok(Some((json!({"source":id,"issue":"decode"}), vec![])));
                };
                let allow_local =
                    stems.get(&stem(name)).copied().unwrap_or(0) <= 1 && !framed(name);
                let rows = scan_with_local(&img, name, templates.as_ref().unwrap(), allow_local)?;
                let target = child(&p.pictures.join("original"), name)?;
                if !target.exists() {
                    atomic(&target, |w| {
                        w.write_all(&data)?;
                        Ok(())
                    })?;
                }
                Ok(Some((
                    json!({"source":id,"size":[img.image.width(),img.image.height()],"local_scan":allow_local}),
                    rows,
                )))
            })
            .collect::<Result<_>>()?;
        for ((name, _), found) in batch.iter().zip(found) {
            let Some((rec, rows)) = found else { continue };
            records[name] = rec;
            if !rows.is_empty() {
                layout["picture_types"][name] = "complex".into();
            }
            for (j, row) in rows.into_iter().enumerate() {
                layout["assets"][format!("{}_{j}", URL_SAFE_NO_PAD.encode(name))] = row;
            }
        }
    }
    save(&folder.join("layout.json"), &layout)?;
    save(&folder.join("blocks.json"), &blocks(&layout))?;
    if previous.join("placements.json").is_file() {
        fs::copy(
            previous.join("placements.json"),
            folder.join("placements.json"),
        )?;
    }
    Ok(records)
}
