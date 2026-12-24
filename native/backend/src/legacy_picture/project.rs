//! f788 rm_picture_text.py's project-input, frame and post-recognition role
//! functions, directly expressed over new decoded bitmaps and freshly
//! generated legacy region dictionaries. No prior layout is read.
use super::{
    bitmap, decode, roles,
    types::{DecodedBitmap, Matrix, Mode, Transparency},
};
use anyhow::{ensure, Context, Result};
use caseless::Caseless;
use encoding_rs::*;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock},
};

const GRAPHICS: [&str; 3] = ["Picture", "Title", "Panorama"];
fn format_rank(path: &Path) -> Option<u8> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "bmp" => Some(0),
        "png" => Some(1),
        "xyz" => Some(2),
        _ => None,
    }
}
pub(super) fn fold(s: &str) -> String {
    s.chars().default_case_fold().collect()
}
fn stem_name(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}
fn relative_name(path: &Path, base: &Path) -> Result<String> {
    let rel = path.strip_prefix(base)?;
    // Join native separators, retaining a literal backslash in a Unix
    // filename exactly as pathlib.Path.as_posix would do.
    rel.components()
        .map(|p| {
            p.as_os_str()
                .to_str()
                .context("non-Unicode picture filename")
                .map(str::to_owned)
        })
        .collect::<Result<Vec<_>>>()
        .map(|v| v.join("/"))
}
pub(crate) fn graphic_files(game: &Path) -> Result<Vec<(String, PathBuf)>> {
    fn walk(game: &Path, root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
        for e in fs::read_dir(dir)? {
            let e = e?;
            let path = e.path();
            let ty = e.file_type()?;
            if ty.is_dir() {
                walk(game, root, &path, out)?;
            } else if path.is_file() && format_rank(&path).is_some() {
                let name = if root == game.join("Picture") && path.parent() == Some(root) {
                    path.file_name()
                        .and_then(|p| p.to_str())
                        .context("non-Unicode picture filename")?
                        .to_owned()
                } else {
                    relative_name(&path, game)?
                };
                out.push((name, path));
            }
        }
        Ok(())
    }
    let mut files = vec![];
    for name in GRAPHICS {
        let root = game.join(name);
        if root.is_dir() {
            walk(game, &root, &root, &mut files)?;
        }
    }
    Ok(files)
}
pub(crate) type FrameUse = (i64, i64, i64);
pub(crate) type Usages = BTreeMap<String, BTreeSet<FrameUse>>;
#[derive(Deserialize)]
struct RawFrame {
    #[serde(rename = "Item1")]
    columns: i64,
    #[serde(rename = "Item2")]
    rows: i64,
    #[serde(rename = "Item3")]
    number: i64,
}
/// Old load_references only folds the actual Rewriter name here. The slash
/// conversion in _program_picture_key is a distinct program-name operation.
pub(crate) fn frame_usages(data: &[u8]) -> Result<Usages> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let raw: BTreeMap<String, Vec<RawFrame>> = serde_json::from_slice(data)?;
    let mut usages = Usages::new();
    for (name, frames) in raw {
        usages
            .entry(fold(&name))
            .or_default()
            .extend(frames.into_iter().map(|v| (v.columns, v.rows, v.number)));
    }
    Ok(usages)
}
#[derive(Debug, Clone)]
pub(crate) struct ProjectInputs {
    pub game: PathBuf,
    pub files: BTreeMap<String, PathBuf>,
    pub file_names: IndexMap<String, String>,
    pub preferred: BTreeMap<String, PathBuf>,
    pub usages: Usages,
}
impl ProjectInputs {
    pub(crate) fn discover(
        game: &Path,
        file_names: IndexMap<String, String>,
        usages: Usages,
    ) -> Result<Self> {
        let stable_names = file_names
            .iter()
            .map(|(old, cur)| (cur.clone(), old.clone()))
            .collect::<BTreeMap<_, _>>();
        let physical = graphic_files(game)?;
        let actual_names = physical
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<BTreeSet<_>>();
        let mut files = BTreeMap::new();
        for (actual, path) in physical {
            // Product rename keeps an unchanged physical original alias in
            // place. The explicit, independently authenticated actual name
            // must win regardless of directory traversal order.
            if file_names
                .get(&actual)
                .is_some_and(|mapped| mapped != &actual && actual_names.contains(mapped))
            {
                continue;
            }
            let stable = stable_names.get(&actual).cloned().unwrap_or(actual);
            ensure!(
                files.insert(stable, path).is_none(),
                "Ambiguous mapped original picture identity"
            );
        }
        let mut preferred = BTreeMap::new();
        let mut ordered = files.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|(name, path)| (format_rank(path).unwrap(), (*name).clone()));
        for (name, path) in ordered {
            let actual = file_names.get(name).unwrap_or(name);
            preferred
                .entry(fold(stem_name(actual)))
                .or_insert_with(|| path.clone());
        }
        Ok(Self {
            game: game.into(),
            files,
            file_names,
            preferred,
            usages,
        })
    }
    pub(crate) fn actual<'a>(&'a self, name: &'a str) -> &'a str {
        self.file_names.get(name).map_or(name, String::as_str)
    }
    pub(crate) fn uses(&self, name: &str) -> Result<BTreeSet<FrameUse>> {
        let path = self.files.get(name).context("unknown picture resource")?;
        let actual = self.actual(name);
        let full = fold(actual);
        let stem = fold(stem_name(actual));
        let mut uses = self.usages.get(&full).cloned().unwrap_or_default();
        if self.preferred.get(&stem) == Some(path) {
            if let Some(v) = self.usages.get(&stem) {
                uses.extend(v)
            }
        }
        Ok(uses)
    }
}
/// The old exact CP932 decode table is encoding_rs Shift_JIS's decoded
/// single scalar mapping plus four Windows user-defined single bytes.
/// Python encodes a scalar to the minimum-length/lexical decoded code, plus
/// six standard Unicode aliases. The complete codec difference was checked
/// against Python CP932 (9,800 decoded units, 9,408 encoded single scalars).
fn cp932_unit(b: &[u8]) -> Option<char> {
    if let [a] = b {
        match *a {
            0xa0 => return Some('\u{f8f0}'),
            0xfd => return Some('\u{f8f1}'),
            0xfe => return Some('\u{f8f2}'),
            0xff => return Some('\u{f8f3}'),
            _ => {}
        }
    }
    let v = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(b)?;
    let mut chars = v.chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
}
fn cp932_lead(a: u8) -> bool {
    matches!(a,0x81..=0x9f|0xe0..=0xfc)
}
fn cp932_decode(raw: &[u8], replace: bool) -> Option<String> {
    let mut out = String::new();
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if let Some(ch) = cp932_unit(&[b]) {
            out.push(ch);
            i += 1;
            continue;
        }
        if cp932_lead(b) && i + 1 < raw.len() {
            if let Some(ch) = cp932_unit(&raw[i..i + 2]) {
                out.push(ch);
                i += 2;
                continue;
            }
        }
        if !replace {
            return None;
        }
        out.push('\u{fffd}');
        i += 1;
    }
    Some(out)
}
static CP932_ENCODE: OnceLock<BTreeMap<char, Vec<u8>>> = OnceLock::new();
fn cp932_encode(s: &str) -> Option<Vec<u8>> {
    let map = CP932_ENCODE.get_or_init(|| {
        let mut out = BTreeMap::new();
        for a in 0..=255u8 {
            if let Some(ch) = cp932_unit(&[a]) {
                out.entry(ch).or_insert_with(|| vec![a]);
            }
        }
        for a in (0..=255u8).filter(|a| cp932_lead(*a)) {
            for b in 0..=255u8 {
                if let Some(ch) = cp932_unit(&[a, b]) {
                    out.entry(ch).or_insert_with(|| vec![a, b]);
                }
            }
        }
        for (ch, bytes) in [
            ('¢', [0x81, 0x91]),
            ('£', [0x81, 0x92]),
            ('¬', [0x81, 0xca]),
            ('‖', [0x81, 0x61]),
            ('−', [0x81, 0x7c]),
            ('〜', [0x81, 0x60]),
        ] {
            out.insert(ch, bytes.to_vec());
        }
        out
    });
    let mut out = vec![];
    for ch in s.chars() {
        out.extend(map.get(&ch)?);
    }
    Some(out)
}
fn other_encoding(code: &str) -> Option<&'static Encoding> {
    match code {
        "936" => Some(GBK),
        "950" => Some(BIG5),
        "949" => Some(EUC_KR),
        "874" => Some(WINDOWS_874),
        "1250" => Some(WINDOWS_1250),
        "1251" => Some(WINDOWS_1251),
        "1252" => Some(WINDOWS_1252),
        "65001" => Some(UTF_8),
        _ => None,
    }
}
pub(super) fn decode_name(code: &str, raw: &[u8], replace: bool) -> Option<String> {
    if code == "932" {
        return cp932_decode(raw, replace);
    }
    let e = other_encoding(code)?;
    if replace {
        let (v, _) = e.decode_without_bom_handling(raw);
        Some(v.into_owned())
    } else {
        e.decode_without_bom_handling_and_without_replacement(raw)
            .map(|v| v.into_owned())
    }
}
fn encode_name(code: &str, name: &str) -> Option<Vec<u8>> {
    if code == "932" {
        return cp932_encode(name);
    }
    let e = other_encoding(code)?;
    let (v, _, bad) = e.encode(name);
    (!bad).then(|| v.into_owned())
}
pub(crate) fn program_picture_key(value: &[u8], code: &str) -> Option<String> {
    decode_name(code, value, false).map(|n| fold(&n.replace('\\', "/")))
}
pub(crate) fn unique_program_picture_files(
    inputs: &ProjectInputs,
    references: &BTreeSet<String>,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut matches = BTreeMap::<String, Vec<(String, PathBuf)>>::new();
    for (name, path) in &inputs.files {
        let rel = relative_name(path, &inputs.game)?;
        let parts = rel.split('/').collect::<Vec<_>>();
        if parts.len() < 2 || fold(parts[0]) != "picture" {
            continue;
        }
        let key = fold(&stem_name(&parts[1..].join("/")));
        if references.contains(&key) {
            matches
                .entry(key)
                .or_default()
                .push((name.clone(), path.clone()));
        }
    }
    Ok(matches
        .into_values()
        .filter_map(|mut v| (v.len() == 1).then(|| v.pop().unwrap()))
        .collect())
}
/// The old vertical property decoded with replacement *after* raw proof.
pub(crate) fn vertical_picture_banks(game: &Path, code: &str) -> BTreeMap<String, [usize; 2]> {
    roles::programmed_vertical_picture_banks(game)
        .into_iter()
        .filter_map(|(raw, v)| decode_name(code, &raw, true).map(|n| (fold(&n), v)))
        .collect()
}
pub(crate) fn valid_grid(uses: &BTreeSet<FrameUse>) -> bool {
    let grids = uses
        .iter()
        .map(|&(c, r, _)| (c, r))
        .collect::<BTreeSet<_>>();
    grids.len() <= 1 && grids.iter().all(|&(c, r)| c >= 0 && r >= 0)
}
/// Match scan_file's special classic vertical bank fallback before sheet
/// handling. If no bank proof applies, retain the actual old (0,0) mode.
pub(crate) fn effective_uses(
    inputs: &ProjectInputs,
    name: &str,
    image: &DecodedBitmap,
    vertical: &BTreeMap<String, [usize; 2]>,
) -> Result<BTreeSet<FrameUse>> {
    let mut uses = inputs.uses(name)?;
    if !valid_grid(&uses) {
        return Ok(uses);
    }
    let (c, r) = uses.iter().next().map_or((0, 0), |&(c, r, _)| (c, r));
    let h = image.rgba.height;
    if c == 0 && r == 0 && (128..=1024).contains(&h) && h % 16 == 0 {
        let actual = inputs.actual(name);
        let stem = fold(stem_name(actual));
        let found = vertical.get(&fold(actual)).or_else(|| {
            (inputs.preferred.get(&stem) == inputs.files.get(name))
                .then(|| vertical.get(&stem))
                .flatten()
        });
        if let Some(&[height, pitch]) = found {
            if height == h && pitch > 0 {
                uses.clear();
                uses.insert((1, (h / pitch) as i64, 0));
            }
        }
    }
    Ok(uses)
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CellShape {
    pub height: usize,
    pub width: usize,
    pub bits: Vec<u8>,
}
fn cell_shape(ink: &Matrix<bool>) -> Option<CellShape> {
    let mut x0 = ink.width;
    let mut x1 = 0;
    let mut y0 = ink.height;
    let mut y1 = 0;
    for (y, x) in ink.coords() {
        if ink[(y, x)] {
            x0 = x0.min(x);
            x1 = x1.max(x + 1);
            y0 = y0.min(y);
            y1 = y1.max(y + 1);
        }
    }
    if x0 == ink.width {
        return None;
    }
    let w = x1 - x0;
    let h = y1 - y0;
    let mut bits = vec![0; (w * h).div_ceil(8)];
    for y in y0..y1 {
        for x in x0..x1 {
            if ink[(y, x)] {
                let i = (y - y0) * w + x - x0;
                bits[i / 8] |= 1 << (7 - i % 8);
            }
        }
    }
    Some(CellShape {
        height: h,
        width: w,
        bits,
    })
}
fn mode_index(p: &Matrix<u8>) -> u8 {
    let mut counts = [0usize; 256];
    for &i in &p.data {
        counts[i as usize] += 1;
    }
    // NumPy bincount().argmax() chooses the first tied count.
    counts
        .iter()
        .enumerate()
        .max_by_key(|&(i, n)| (*n, usize::MAX - i))
        .unwrap()
        .0 as u8
}
fn mask_not(p: &Matrix<u8>, paper: u8) -> Matrix<bool> {
    Matrix {
        width: p.width,
        height: p.height,
        data: p.data.iter().map(|&v| v != paper).collect(),
    }
}
pub(crate) fn program_single_cell(image: &DecodedBitmap) -> bool {
    if image.mode != Mode::P
        || !matches!(
            (image.rgba.width, image.rgba.height),
            (12, 12) | (13, 13) | (16, 16)
        )
    {
        return false;
    }
    if image.rgba.width <= 13 {
        return true;
    }
    let (Transparency::Index(alpha), Some(a)) = (&image.transparency, &image.indices) else {
        return false;
    };
    if !a.coords().all(|(y, x)| {
        !(x == 0 || y == 0 || x + 1 == a.width || y + 1 == a.height) || a[(y, x)] == *alpha
    }) {
        return false;
    }
    let mut minx = a.width;
    let mut miny = a.height;
    let mut maxx = 0;
    let mut maxy = 0;
    for (y, x) in a.coords() {
        if a[(y, x)] != *alpha {
            minx = minx.min(x);
            miny = miny.min(y);
            maxx = maxx.max(x);
            maxy = maxy.max(y);
        }
    }
    minx < a.width && maxx - minx < 12 && maxy - miny < 12
}
/// Bank groups are exact source image dimensions and full old RGB palette;
/// equal silhouettes alone cannot authorize arbitrary files.
pub(crate) fn runtime_character_images(
    inputs: &ProjectInputs,
    raw: &BTreeSet<Vec<u8>>,
    code: &str,
) -> Result<(BTreeSet<String>, BTreeSet<Option<CellShape>>)> {
    let refs = raw
        .iter()
        .filter_map(|n| program_picture_key(n, code))
        .collect::<BTreeSet<_>>();
    let candidates = unique_program_picture_files(inputs, &refs)?;
    let mut groups =
        BTreeMap::<(usize, usize, Vec<[u8; 3]>), BTreeMap<String, Option<CellShape>>>::new();
    for (name, path) in candidates {
        if let Ok(im) = fs::read(&path)
            .ok()
            .context("read source")
            .and_then(|v| decode::load_image(&v))
        {
            if program_single_cell(&im) {
                let p = im.indices.as_ref().unwrap();
                let paper = mode_index(p);
                groups
                    .entry((p.width, p.height, im.palette.clone()))
                    .or_default()
                    .insert(name, cell_shape(&mask_not(p, paper)));
            }
        }
    }
    let mut images = BTreeSet::new();
    let mut shapes = BTreeSet::new();
    for bank in groups.into_values() {
        if bank.len() >= 48 {
            for (name, shape) in bank {
                images.insert(name);
                shapes.insert(shape);
            }
        }
    }
    Ok((images, shapes))
}
pub(crate) fn numbered_sprite_frames(
    image: &DecodedBitmap,
    cols: usize,
    rows: usize,
) -> Result<usize> {
    let n = cols.checked_mul(rows).context("frame count overflow")?;
    if cols == 0 || rows == 0 {
        return Ok(0);
    }
    let (w, h) = (image.rgba.width / cols, image.rgba.height / rows);
    if n < 20 || !(1..=16).contains(&h) || !(1..=48).contains(&w) {
        return Ok(0);
    }
    let Some(r) = bitmap::indexed(image)? else {
        return Ok(0);
    };
    let p = r.pixels;
    if p.width % cols != 0 || p.height % rows != 0 {
        return Ok(0);
    }
    let shade = p[(0, 0)];
    let mut shapes = vec![];
    for i in 0..n {
        let (ox, oy) = (i % cols * w, i / cols * h);
        if [(0, 0), (0, w - 1), (h - 1, 0), (h - 1, w - 1)]
            .iter()
            .any(|&(y, x)| p[(oy + y, ox + x)] != shade)
        {
            shapes.push(vec![]);
            continue;
        }
        let ink = mask_not(
            &p.crop([ox as i32, oy as i32, (ox + w) as i32, (oy + h) as i32]),
            shade,
        );
        let xs = (0..w)
            .filter(|&x| (0..h).any(|y| ink[(y, x)]))
            .collect::<Vec<_>>();
        let mut fields: Vec<Vec<usize>> = vec![];
        for x in xs {
            if let Some(f) = fields
                .last_mut()
                .filter(|v| v.last().copied() == x.checked_sub(1))
            {
                f.push(x)
            } else {
                fields.push(vec![x])
            }
        }
        let sequence = fields
            .into_iter()
            .filter_map(|part| {
                let from = *part.first()?;
                let end = part.last()? + 1;
                cell_shape(&ink.crop([from as i32, 0, end as i32, h as i32]))
            })
            .collect::<Vec<_>>();
        shapes.push(sequence);
    }
    for start in [0, 1] {
        let mut digits = BTreeMap::<u8, CellShape>::new();
        let mut glyphs = BTreeMap::<CellShape, u8>::new();
        let mut counts = [0usize; 10];
        let mut prefix = 0;
        for (i, shape) in shapes.iter().enumerate() {
            let number = (i + start)
                .to_string()
                .bytes()
                .map(|b| b - b'0')
                .collect::<Vec<_>>();
            if shape.len() != number.len() {
                break;
            }
            if number.iter().zip(shape).any(|(&d, g)| {
                digits.get(&d).is_some_and(|v| v != g) || glyphs.get(g).is_some_and(|&v| v != d)
            }) {
                break;
            }
            let pairs = number
                .iter()
                .copied()
                .zip(shape.iter().cloned())
                .collect::<BTreeSet<_>>();
            let digit_set = number.iter().collect::<BTreeSet<_>>();
            let shape_set = shape.iter().collect::<BTreeSet<_>>();
            if pairs.len() != digit_set.len() || digit_set.len() != shape_set.len() {
                break;
            }
            for (d, g) in number.iter().copied().zip(shape.iter().cloned()) {
                digits.insert(d, g.clone());
                glyphs.insert(g, d);
                counts[d as usize] += 1
            }
            prefix = i + 1;
        }
        if counts.iter().all(|&n| n >= 2) && 4 * prefix >= 3 * shapes.len() {
            return Ok(prefix);
        }
    }
    Ok(0)
}
#[derive(Debug, Clone, Default)]
pub(crate) struct FrameRead {
    pub scale: u8,
    pub regions: Vec<Value>,
    pub review: Vec<Value>,
}
#[derive(Debug, Clone)]
pub(crate) struct ReadFrames {
    pub grid: [usize; 2],
    pub frames: Option<Vec<i64>>,
    pub numbers: usize,
    pub issue: Option<&'static str>,
    pub scanned: Vec<(i64, [usize; 4])>,
    pub regions: Vec<Value>,
    pub review: Vec<Value>,
}
/// Direct _ProjectScan.read_frames: crop original Pillow-domain bitmap,
/// recognize(sheet=True), translate actual rectangles and force fixed kind.
/// The injected recognizer produces fresh fields, never reads old saved data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameReadLocation {
    pub number: i64,
    pub grid: [usize; 2],
    pub rect: [usize; 4],
}
pub(crate) fn read_frames(
    image: &DecodedBitmap,
    cols: usize,
    rows: usize,
    uses: &BTreeSet<FrameUse>,
    japanese_source: bool,
    mut recognize: impl FnMut(&DecodedBitmap, bool) -> Result<FrameRead>,
) -> Result<ReadFrames> {
    read_frames_with_context(image, cols, rows, uses, japanese_source, |im, sheet, _| {
        recognize(im, sheet)
    })
}
pub(crate) fn read_frames_with_context(
    image: &DecodedBitmap,
    cols: usize,
    rows: usize,
    uses: &BTreeSet<FrameUse>,
    japanese_source: bool,
    mut recognize: impl FnMut(&DecodedBitmap, bool, FrameReadLocation) -> Result<FrameRead>,
) -> Result<ReadFrames> {
    ensure!(cols > 0 && rows > 0, "read_frames requires positive grid");
    let mut out = ReadFrames {
        grid: [cols, rows],
        frames: None,
        numbers: 0,
        issue: None,
        scanned: vec![],
        regions: vec![],
        review: vec![],
    };
    let (fw, fh) = (image.rgba.width / cols, image.rgba.height / rows);
    if fw == 0 || fh == 0 || image.rgba.width % cols != 0 || image.rgba.height % rows != 0 {
        out.issue = Some("grid-size");
        return Ok(out);
    }
    let n = cols.checked_mul(rows).context("frame count overflow")?;
    let used = uses.iter().map(|&(_, _, n)| n).collect::<BTreeSet<_>>();
    let frames = if used.contains(&0) {
        (1..=n).map(|i| i as i64).collect::<Vec<_>>()
    } else {
        let frames = used.into_iter().collect::<Vec<_>>();
        out.frames = Some(frames.clone());
        frames
    };
    let numeric = if japanese_source {
        numbered_sprite_frames(image, cols, rows)?
    } else {
        0
    };
    out.numbers = numeric;
    for frame in frames {
        if frame < 1 || frame as usize > n || frame as usize <= numeric {
            continue;
        }
        let i = frame as usize - 1;
        let (x, y) = (i % cols * fw, i / cols * fh);
        let rect = [x, y, x + fw, y + fh];
        let crop = decode::crop_image(image, rect)?;
        out.scanned.push((frame, rect));
        let found = recognize(
            &crop,
            true,
            FrameReadLocation {
                number: frame,
                grid: [cols, rows],
                rect,
            },
        )?;
        ensure!(
            found.regions.is_empty() || found.scale == 1,
            "old sheet recognition must not downsample"
        );
        for mut item in found.review {
            offset_box(&mut item["box"], x, y)?;
            item["frame"] = frame.into();
            out.review.push(item);
        }
        for mut reg in found.regions {
            reg["x"] = (coord(&reg["x"])? + x as i64).into();
            reg["y"] = (coord(&reg["y"])? + y as i64).into();
            reg["frame"] = frame.into();
            reg["grid"] = json!([cols, rows]);
            reg["kind"] = "fixed".into();
            offset_box(&mut reg["limits"], x, y)?;
            offset_box(&mut reg["placement"]["bounds"], x, y)?;
            out.regions.push(reg);
        }
    }
    Ok(out)
}
fn coord(v: &Value) -> Result<i64> {
    v.as_i64().context("fresh legacy region coordinate missing")
}
fn offset_box(v: &mut Value, x: usize, y: usize) -> Result<()> {
    if v.is_null() || v.as_array().is_some_and(Vec::is_empty) {
        return Ok(());
    }
    let mut b: [i64; 4] = serde_json::from_value(v.clone())?;
    b[0] += x as i64;
    b[2] += x as i64;
    b[1] += y as i64;
    b[3] += y as i64;
    *v = json!(b);
    Ok(())
}
pub(crate) fn grid_conflict_has_text(
    image: &DecodedBitmap,
    uses: &BTreeSet<FrameUse>,
    mut recognize: impl FnMut(&DecodedBitmap, bool) -> Result<FrameRead>,
) -> Result<bool> {
    grid_conflict_has_text_with_context(image, uses, |im, sheet, _| recognize(im, sheet))
}
pub(crate) fn grid_conflict_has_text_with_context(
    image: &DecodedBitmap,
    uses: &BTreeSet<FrameUse>,
    mut recognize: impl FnMut(&DecodedBitmap, bool, [usize; 4]) -> Result<FrameRead>,
) -> Result<bool> {
    let (w, h) = (image.rgba.width, image.rgba.height);
    let mut crops = BTreeSet::new();
    for &(c, r, f) in uses {
        if c == 0 && r == 0 {
            crops.insert(([0, 0, w, h], false));
            continue;
        }
        if c <= 0 || r <= 0 {
            return Ok(true);
        }
        let (c, r) = (c as usize, r as usize);
        if w % c != 0 || h % r != 0 || c.checked_mul(r).is_none_or(|n| n > 32) {
            return Ok(true);
        }
        let n = c * r;
        let (fw, fh) = (w / c, h / r);
        let valid = if f == 0 {
            (0..n).map(|i| i as i64).collect::<Vec<_>>()
        } else {
            vec![f - 1]
        };
        for i in valid {
            if i < 0 || i as usize >= n {
                return Ok(true);
            }
            let i = i as usize;
            let (x, y) = (i % c * fw, i / c * fh);
            crops.insert(([x, y, x + fw, y + fh], true));
        }
    }
    for (rect, sheet) in crops {
        let crop = decode::crop_image(image, rect)?;
        let found = recognize(&crop, sheet, rect)?;
        if found
            .regions
            .iter()
            .any(|r| r["height"].as_i64().is_some_and(|h| h > 7))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
static COLOR: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\\C\[(1[0-9]|[0-9]|#[0-9a-f]{6})\]").unwrap());
fn strip_colors(s: &str) -> String {
    COLOR.replace_all(s, "").into_owned()
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
fn words(s: &str) -> Vec<&str> {
    s.split(whitespace).filter(|s| !s.is_empty()).collect()
}
fn region_advances_len(r: &Value) -> usize {
    r["advances"].as_array().map_or(0, Vec::len)
}
fn region_crop(r: &Value, p: &Matrix<u8>) -> Result<Matrix<u8>> {
    let (x, y, w, h) = (
        coord(&r["x"])?,
        coord(&r["y"])?,
        coord(&r["width"])?,
        coord(&r["height"])?,
    );
    Ok(p.crop([
        x.try_into()?,
        y.try_into()?,
        x.checked_add(w).context("region x overflow")?.try_into()?,
        y.checked_add(h).context("region y overflow")?.try_into()?,
    ]))
}
/// Exact f788 _keyboard_cells: completed whole-image fields, not raw locator
/// hits. Horizontal cell shape uses the actual selected nonempty columns,
/// just as NumPy ink[:, part], instead of a guessed bounding rectangle.
pub(crate) fn keyboard_cells(
    entries: &IndexMap<String, Value>,
    image: &DecodedBitmap,
    shapes: &BTreeSet<Option<CellShape>>,
) -> Result<Vec<String>> {
    if shapes.len() < 48
        || entries.values().map(region_advances_len).sum::<usize>() < 48
        || image.mode != Mode::P
    {
        return Ok(vec![]);
    }
    let p = image
        .indices
        .as_ref()
        .context("P image missing native indices")?;
    let paper = mode_index(p);
    let mut matched = vec![];
    let mut distinct = BTreeSet::new();
    for (key, row) in entries {
        let label = strip_colors(row["text"].as_str().unwrap_or(""));
        let words = words(&label);
        if row["scale"].as_u64() != Some(1)
            || row["grid"].as_array().is_some_and(|g| !g.is_empty())
            || words.is_empty()
            || words.iter().any(|w| w.chars().count() != 1)
        {
            continue;
        }
        let ink = mask_not(&region_crop(row, p)?, paper);
        let mut cells = vec![];
        if row["vertical"] == true {
            let pitch = row["row_pitch"].as_u64().unwrap_or(16) as usize;
            ensure!(pitch > 0, "invalid vertical pitch");
            for y in (0..ink.height).step_by(pitch) {
                cells.push(ink.crop([
                    0,
                    y as i32,
                    ink.width as i32,
                    (y + pitch).min(ink.height) as i32,
                ]));
            }
        } else {
            let cols = (0..ink.width)
                .filter(|&x| (0..ink.height).any(|y| ink[(y, x)]))
                .collect::<Vec<_>>();
            let mut parts = vec![vec![]];
            for x in cols {
                if parts
                    .last()
                    .and_then(|v| v.last())
                    .is_some_and(|&p| x - p > 6)
                {
                    parts.push(vec![]);
                }
                parts.last_mut().unwrap().push(x);
            }
            for part in parts {
                let mut values = Vec::with_capacity(part.len() * ink.height);
                for y in 0..ink.height {
                    for &x in &part {
                        values.push(ink[(y, x)]);
                    }
                }
                cells.push(Matrix::new(part.len(), ink.height, values)?);
            }
        }
        if cells.len() == words.len() {
            let glyphs = cells.iter().map(cell_shape).collect::<BTreeSet<_>>();
            if glyphs.is_subset(shapes) {
                matched.push(key.clone());
                distinct.extend(glyphs);
            }
        }
    }
    Ok(if distinct.len() >= 48 {
        matched
    } else {
        vec![]
    })
}
pub(crate) fn is_padded_runtime_character(
    path: &Path,
    image: &DecodedBitmap,
    region: &Value,
    code: &str,
    raw: &BTreeSet<Vec<u8>>,
) -> bool {
    let Ok(x) = coord(&region["x"]) else {
        return false;
    };
    let Ok(y) = coord(&region["y"]) else {
        return false;
    };
    let Ok(w) = coord(&region["width"]) else {
        return false;
    };
    if !(4..=16).contains(&w)
        || image.rgba.width != w as usize + 16
        || image.rgba.height != 32
        || x != 8
        || !(8..=12).contains(&y)
    {
        return false;
    }
    let Some(name) = path.file_stem().and_then(|v| v.to_str()) else {
        return false;
    };
    let Some(encoded) = encode_name(code, name) else {
        return false;
    };
    if !raw.contains(&encoded) || image.mode != Mode::P {
        return false;
    }
    let Some(a) = &image.indices else {
        return false;
    };
    let bg = a[(0, 0)];
    a.coords()
        .all(|(y, x)| !(y < 8 || y >= 24 || x < 8 || x >= a.width - 8) || a[(y, x)] == bg)
}
pub(crate) fn is_program_cell(
    inputs: &ProjectInputs,
    path: &Path,
    stem: &str,
    image: &DecodedBitmap,
    region: &Value,
    code: &str,
    padded: &BTreeSet<Vec<u8>>,
) -> bool {
    let label = strip_colors(region["text"].as_str().unwrap_or(""));
    let mut chars = label.chars();
    let Some(letter) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    if !program_single_cell(image) {
        return is_padded_runtime_character(path, image, region, code, padded);
    }
    if "十百千万億兆位".contains(letter) && stem.matches(letter).count() == 1 {
        return (0..10).all(|d| {
            let name = stem.replace(letter, &d.to_string());
            inputs.preferred.contains_key(&name)
                && inputs.usages.get(&name).is_some_and(|v| !v.is_empty())
        });
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    fn p(w: usize, h: usize, data: Vec<u8>) -> DecodedBitmap {
        let palette = vec![[30, 40, 50], [220, 210, 180]];
        DecodedBitmap {
            mode: Mode::P,
            rgba: Matrix::new(
                w,
                h,
                data.iter()
                    .map(|&i| {
                        let c = palette[i as usize];
                        [c[0], c[1], c[2], 255]
                    })
                    .collect(),
            )
            .unwrap(),
            indices: Some(Matrix::new(w, h, data).unwrap()),
            palette,
            transparency: Transparency::None,
        }
    }
    #[test]
    fn exact_cp932_program_key_and_encoding_inverse() {
        let raw = b"\x83\x5c\\A";
        assert_eq!(program_picture_key(raw, "932").as_deref(), Some("ソ/a"));
        assert_eq!(
            cp932_decode(&[0xa0, 0xfd, 0xfe, 0xff], false).unwrap(),
            "\u{f8f0}\u{f8f1}\u{f8f2}\u{f8f3}"
        );
        assert_eq!(cp932_decode(&[0x81, 0x30], true).unwrap(), "\u{fffd}0");
        assert!(cp932_decode(&[0x81, 0x30], false).is_none());
        assert_eq!(cp932_encode("黑").unwrap(), vec![0xee, 0xec]);
        assert_eq!(
            cp932_encode("¢£¬‖−〜").unwrap(),
            vec![0x81, 0x91, 0x81, 0x92, 0x81, 0xca, 0x81, 0x61, 0x81, 0x7c, 0x81, 0x60]
        );
        assert_eq!(CP932_ENCODE.get().unwrap().len(), 9408);
        let singles = (0..=255u8).filter(|&v| cp932_unit(&[v]).is_some()).count();
        let pairs = (0..=255u8)
            .filter(|a| cp932_lead(*a))
            .map(|a| {
                (0..=255u8)
                    .filter(|&b| cp932_unit(&[a, b]).is_some())
                    .count()
            })
            .sum::<usize>();
        assert_eq!(singles + pairs, 9800);
    }
    #[test]
    fn raw_program_alias_needs_unique_physical_file_but_frame_reference_uses_old_preferred() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("Picture/ソ");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("A.bmp"), b"static fixture path").unwrap();
        let references = BTreeSet::from([program_picture_key(b"\x83\x5c\\A", "932").unwrap()]);
        let usages =
            frame_usages(r#"{"Picture/ソ/A":[{"Item1":2,"Item2":1,"Item3":2}]}"#.as_bytes())
                .unwrap();
        let q = ProjectInputs::discover(d.path(), IndexMap::new(), usages.clone()).unwrap();
        assert_eq!(
            q.uses("Picture/ソ/A.bmp").unwrap(),
            BTreeSet::from([(2, 1, 2)])
        );
        assert_eq!(
            unique_program_picture_files(&q, &references).unwrap()["Picture/ソ/A.bmp"],
            folder.join("A.bmp")
        );
        fs::write(folder.join("A.png"), b"separate physical path").unwrap();
        let q = ProjectInputs::discover(d.path(), IndexMap::new(), usages).unwrap();
        assert_eq!(
            q.uses("Picture/ソ/A.bmp").unwrap(),
            BTreeSet::from([(2, 1, 2)])
        );
        assert!(q.uses("Picture/ソ/A.png").unwrap().is_empty());
        assert!(unique_program_picture_files(&q, &references)
            .unwrap()
            .is_empty());
    }
    #[test]
    fn old_read_frames_exact_crops_review_offsets_and_fixed_kind() {
        let im = p(4, 2, vec![0, 1, 1, 0, 0, 1, 1, 0]);
        let uses = BTreeSet::from([(2, 1, 0), (2, 1, 99)]);
        let mut actual = vec![];
        let run=read_frames(&im,2,1,&uses,true,|raw,sheet|{
            assert!(sheet);actual.push(raw.indices.as_ref().unwrap().data.clone());
            // Probe output is mechanically fabricated solely to verify frame
            // geometry offsets. It is not a recognized glyph or field.
            Ok(FrameRead{scale:1,regions:vec![json!({"x":0,"y":1,"width":1,"height":1,"kind":"banner","limits":[0,1,1,2],"placement":{"bounds":[0,1,1,2]}})],review:vec![json!({"box":[0,1,1,2]})]})
        }).unwrap();
        assert_eq!(actual, vec![vec![0, 1, 0, 1], vec![1, 0, 1, 0]]);
        assert_eq!(run.frames, None);
        assert_eq!(run.scanned, vec![(1, [0, 0, 2, 2]), (2, [2, 0, 4, 2])]);
        assert_eq!(run.regions[1]["x"], 2);
        assert_eq!(run.regions[1]["kind"], "fixed");
        assert_eq!(run.regions[1]["frame"], 2);
        assert_eq!(run.regions[1]["limits"], json!([2, 1, 3, 2]));
        assert_eq!(run.review[1]["box"], json!([2, 1, 3, 2]));
        let explicit = read_frames(
            &im,
            2,
            1,
            &BTreeSet::from([(2, 1, -1), (2, 1, 2), (2, 1, 99)]),
            false,
            |_, _| Ok(FrameRead::default()),
        )
        .unwrap();
        assert_eq!(explicit.frames, Some(vec![-1, 2, 99]));
        assert_eq!(explicit.scanned, vec![(2, [2, 0, 4, 2])]);
        assert!(!valid_grid(&BTreeSet::from([(0, 0, 0), (2, 1, 0)])));
        assert!(valid_grid(&BTreeSet::from([(0, 1, 0)]))); // old falls back to whole: not a new grid rule.
        let invalid = read_frames(&im, 3, 1, &BTreeSet::new(), true, |_, _| {
            panic!("nondivisible grid not scanned")
        })
        .unwrap();
        assert_eq!(invalid.issue, Some("grid-size"));
    }
    fn digit_shape(d: usize) -> Vec<bool> {
        let mut a = vec![false; 16];
        for x in 0..4 {
            a[x] = true;
            a[12 + x] = true;
        }
        for i in 0..4 {
            a[4 + i] = (d & (1 << i)) != 0;
        }
        a
    }
    #[test]
    fn old_numbered_sprite_prefix_keeps_decimals_bijective() {
        let (w, h, cols, rows, fw, fh) = (160, 16, 10, 2, 16, 8);
        let mut raw = vec![0; w * h];
        for n in 0..cols * rows {
            let (ox, oy) = (n % cols * fw + 1, n / cols * fh + 1);
            for (i, d) in n.to_string().bytes().enumerate() {
                let shape = digit_shape((d - b'0') as usize);
                for y in 0..4 {
                    for x in 0..4 {
                        if shape[y * 4 + x] {
                            raw[(oy + y) * w + ox + i * 5 + x] = 1;
                        }
                    }
                }
            }
        }
        let image = p(w, h, raw.clone());
        assert_eq!(numbered_sprite_frames(&image, cols, rows).unwrap(), 20);
        // Change a true repeated digit in frame 11; the long prefix no
        // longer has ten distinct recurrent glyphs.
        raw[(fh + 1) * w + 1] = 0;
        assert_eq!(
            numbered_sprite_frames(&p(w, h, raw), cols, rows).unwrap(),
            0
        );
    }
    fn body_shape(i: usize) -> Matrix<bool> {
        let mut ink = Matrix::filled(4, 4, false);
        for x in 0..4 {
            ink[(0, x)] = true;
            ink[(3, x)] = true;
        }
        for b in 0..6 {
            ink[(1 + b / 3, b % 3)] = (i & (1 << b)) != 0;
        }
        ink
    }
    #[test]
    fn old_keyboard_requires_whole_formal_single_tokens_and_48_actual_shapes() {
        let w = 16;
        let h = 48 * 8 + 8;
        let mut raw = vec![0; w * h];
        let mut shapes = BTreeSet::new();
        let mut entries = IndexMap::new();
        for n in 0..48 {
            let ink = body_shape(n);
            shapes.insert(cell_shape(&ink));
            for (y, x) in ink.coords() {
                if ink[(y, x)] {
                    raw[(n * 8 + y + 1) * w + x + 1] = 1
                }
            }
            entries.insert(format!("{n:02}"),json!({"text":"字","scale":1,"advances":[[4]],"x":1,"y":n*8+1,"width":4,"height":4}));
        }
        entries.insert(
            "button".into(),
            json!({"text":"確定","scale":1,"advances":[[4]],"x":1,"y":48*8+1,"width":4,"height":4}),
        );
        let im = p(w, h, raw.clone());
        let hidden = keyboard_cells(&entries, &im, &shapes).unwrap();
        assert_eq!(hidden.len(), 48);
        assert!(!hidden.contains(&"button".to_string()));
        entries.get_mut("00").unwrap()["grid"] = json!([1, 2]);
        assert!(keyboard_cells(&entries, &im, &shapes).unwrap().is_empty());
        entries.get_mut("00").unwrap()["grid"] = Value::Null;
        entries.get_mut("00").unwrap()["scale"] = 2.into();
        assert!(keyboard_cells(&entries, &im, &shapes).unwrap().is_empty());
    }
    #[test]
    fn old_padded_runtime_keeps_true_raw_event_byte_evidence_and_exact_paper() {
        let mut data = vec![0; 24 * 32];
        data[9 * 24 + 8] = 1;
        let image = p(24, 32, data.clone());
        let region = json!({"text":"黑","x":8,"y":9,"width":8,"height":12});
        let name = Path::new("黑.png");
        let raw = BTreeSet::from([vec![0xee, 0xec]]);
        assert!(is_padded_runtime_character(
            name, &image, &region, "932", &raw
        ));
        assert!(!is_padded_runtime_character(
            name,
            &image,
            &region,
            "932",
            &BTreeSet::from([vec![0xfb, 0xfc]])
        ));
        data[31 * 24] = 1;
        assert!(!is_padded_runtime_character(
            name,
            &p(24, 32, data),
            &region,
            "932",
            &raw
        ));
        let mut cell = p(16, 16, {
            let mut v = vec![0; 256];
            v[5 * 16 + 4] = 1;
            v
        });
        cell.transparency = Transparency::Index(0);
        assert!(program_single_cell(&cell));
        cell.transparency = Transparency::Bytes(vec![0, 255]);
        assert!(!program_single_cell(&cell));
    }
    #[test]
    #[ignore = "private exact f788 project/read_frames stage on authorized static sources and actual frame JSON"]
    fn actual_legacy_project_frames_private_oracle() {
        let root = PathBuf::from(std::env::var("WINDY_LEGACY_SOURCE_ROOT").unwrap());
        let frame_root = PathBuf::from(std::env::var("WINDY_LEGACY_FRAMES_ROOT").unwrap());
        let oracle: Value = serde_json::from_slice(
            &fs::read(std::env::var("WINDY_LEGACY_FRAME_ORACLE").unwrap()).unwrap(),
        )
        .unwrap();
        let sha = |b: &[u8]| format!("{:x}", Sha256::digest(b));
        let mut by_root = BTreeMap::<String, BTreeMap<String, Value>>::new();
        for row in oracle["rows"].as_array().unwrap() {
            by_root
                .entry(row["root"].as_str().unwrap().to_owned())
                .or_default()
                .insert(
                    row["resource_name"].as_str().unwrap().to_owned(),
                    row.clone(),
                );
        }
        let mut files = 0;
        let mut frames = 0;
        let mut differences = vec![];
        let mut roots = 0;
        let mut folders = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>();
        folders.sort();
        for game in folders {
            let k = game.file_name().unwrap().to_str().unwrap();
            assert!(k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
            let expected = by_root.remove(k).unwrap_or_default();
            let index =
                frame_usages(&fs::read(frame_root.join(format!("{k}.json"))).unwrap()).unwrap();
            let inputs = ProjectInputs::discover(&game, IndexMap::new(), index).unwrap();
            assert_eq!(
                inputs.files.keys().collect::<Vec<_>>(),
                expected.keys().collect::<Vec<_>>(),
                "{k} source keys"
            );
            let vertical = vertical_picture_banks(&game, "932");
            roots += 1;
            for (name, path) in &inputs.files {
                let row = &expected[name];
                let raw = fs::read(path).unwrap();
                assert_eq!(sha(&raw), row["sha256"], "{k}/{name} source");
                let uses = inputs.uses(name).unwrap();
                let old_uses =
                    serde_json::to_value(uses.iter().copied().collect::<Vec<_>>()).unwrap();
                let preferred =
                    inputs.preferred.get(&fold(stem_name(inputs.actual(name)))) == Some(path);
                assert_eq!(old_uses, row["uses"], "{k}/{name} event uses");
                assert_eq!(json!(preferred), row["preferred"], "{k}/{name} preferred");
                let mut info = json!({"used":!uses.is_empty()});
                let mut crops = vec![];
                let mut review = vec![];
                let kind;
                if !valid_grid(&uses) {
                    kind = "invalid-grid";
                    info["issue"] = "invalid-grid".into();
                } else {
                    let im = decode::load_image(&raw).unwrap();
                    let uses = effective_uses(&inputs, name, &im, &vertical).unwrap();
                    let (c, r) = uses.iter().next().map_or((0, 0), |&(c, r, _)| (c, r));
                    if c != 0 && r != 0 {
                        let found=read_frames(&im,c as usize,r as usize,&uses,true,|crop,sheet|{
                            assert!(sheet&&crop.rgba.width>=1&&crop.rgba.height>=1);
                            // Same purely geometrical probe as frozen Python
                            // read_frames oracle; no old field is imported.
                            Ok(FrameRead{scale:1,regions:vec![json!({"x":0,"y":0,"width":1,"height":1,"limits":[0,0,1,1],"placement":{"bounds":[0,0,1,1]}})],review:vec![json!({"box":[0,0,1,1]})]})
                        }).unwrap();
                        info["grid"] = json!(found.grid);
                        if let Some(v) = &found.frames {
                            info["frames"] = json!(v);
                        }
                        if found.numbers > 0 {
                            info["numbers"] = json!(found.numbers);
                        }
                        if let Some(v) = found.issue {
                            info["issue"] = json!(v);
                        }
                        kind = found.issue.unwrap_or("sheet");
                        assert_eq!(found.scanned.len(), found.regions.len());
                        for ((f, rect), region) in found.scanned.iter().zip(&found.regions) {
                            frames += 1;
                            crops.push(json!({"frame":f,"rect":rect,"grid":region["grid"],"kind":region["kind"],"limits":region["limits"],"placement":region["placement"]["bounds"]}));
                        }
                        review = found.review;
                    } else {
                        kind = "whole";
                    }
                }
                let got = json!({"kind":kind,"info":info,"crops":crops,"offset_probes":review});
                for key in ["kind", "info", "crops", "offset_probes"] {
                    let expected = row.get(key).cloned().unwrap_or_else(|| json!([]));
                    if got[key] != expected {
                        differences
                            .push(format!("{k}/{name} {key}: old={expected} new={}", got[key]));
                    }
                }
                files += 1;
                assert_eq!(sha(&fs::read(path).unwrap()), row["sha256"]);
            }
        }
        println!("legacy actual root {roots}, native files {files}, true sheet crops {frames}, differences {} {:?}",differences.len(),differences.iter().take(5).collect::<Vec<_>>());
        assert!(by_root.is_empty());
        assert_eq!((roots, files, frames), (29, 2320, 4619));
        assert!(differences.is_empty());
    }
}
