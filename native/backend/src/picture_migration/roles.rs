//! RPG Maker resource identity, actual event-frame ownership, runtime
//! bitmap-bank evidence, and System palette samples. No game-name rules.
use super::source::SourceRaster;
use super::types::{
    AssetPlan, FrameSpec, FrameUse, Grid, PixelPattern, Rect, Rgba, RoleEvidence, RoleKind,
    StyleSlot, SystemTables,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use caseless::Caseless;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const GRAPHICS: [&str; 3] = ["Picture", "Title", "Panorama"];
fn ext_rank(path: &str) -> Option<usize> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "bmp" => Some(0),
        "png" => Some(1),
        "xyz" => Some(2),
        _ => None,
    }
}
fn fold(s: &str) -> String {
    s.chars().default_case_fold().collect()
}
fn key(s: &str) -> String {
    fold(&s.replace('\\', "/"))
}
fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(n, _)| n)
}
fn valid_name(name: &str) -> bool {
    let parts: Vec<_> = name.split('/').collect();
    (parts.len() == 1 || GRAPHICS.contains(&parts[0]))
        && parts
            .iter()
            .all(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains(['\\', ':', '\0']))
        && ext_rank(name).is_some()
}
fn graphic_path(game: &Path, name: &str) -> Result<PathBuf> {
    ensure!(valid_name(name), "无效PictureText路径");
    Ok(if name.contains('/') {
        game.join(name)
    } else {
        game.join("Picture").join(name)
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resource {
    /// Stable source identity used by the newly generated catalog.
    pub name: String,
    /// Actual path as seen by Rewriter after explicit filename changes.
    pub actual_name: String,
    pub path: PathBuf,
    /// Exact resource-name alias, plus extensionless name only if this
    /// physical file wins the old BMP > PNG > XYZ rule unambiguously.
    pub aliases: Vec<String>,
}
#[derive(Clone, Debug, Default)]
pub struct ResourceCatalog {
    pub files: Vec<Resource>,
}
impl ResourceCatalog {
    pub fn discover(game: &Path, names: &Value) -> Result<Self> {
        let mut stable = BTreeMap::<String, String>::new();
        if let Some(names) = names.as_object() {
            for (old, current) in names {
                let current = current.as_str().context("无效原始文件映射")?;
                ensure!(
                    valid_name(old) && valid_name(current),
                    "无效原始文件路径映射"
                );
                ensure!(
                    stable.insert(key(current), old.clone()).is_none(),
                    "原始文件映射冲突"
                );
            }
        }
        fn walk(
            game: &Path,
            root: &Path,
            dir: &Path,
            out: &mut Vec<(String, PathBuf)>,
        ) -> Result<()> {
            if !dir.is_dir() {
                return Ok(());
            }
            for f in fs::read_dir(dir)? {
                let f = f?;
                let path = f.path();
                let ty = f.file_type()?;
                if ty.is_dir() {
                    walk(game, root, &path, out)?;
                } else if ty.is_file() {
                    let rel = path
                        .strip_prefix(game)?
                        .to_str()
                        .context("图片路径不可无损表示")?
                        .replace('\\', "/");
                    if ext_rank(&rel).is_none() {
                        continue;
                    }
                    let actual = if root == game.join("Picture") && path.parent() == Some(root) {
                        path.file_name()
                            .and_then(|v| v.to_str())
                            .context("图片名称不可无损表示")?
                            .to_owned()
                    } else {
                        rel
                    };
                    ensure!(valid_name(&actual), "无效图片路径");
                    out.push((actual, path));
                }
            }
            Ok(())
        }
        let mut found = vec![];
        for d in GRAPHICS {
            let root = game.join(d);
            walk(game, &root, &root, &mut found)?;
        }
        found.sort_by_key(|(name, _)| (key(name), name.clone()));
        let mut files = vec![];
        let mut seen = BTreeSet::new();
        let mut preferred = BTreeMap::<String, (usize, Vec<usize>)>::new();
        let mut actuals = BTreeMap::<String, usize>::new();
        for (actual, path) in found {
            let name = stable
                .get(&key(&actual))
                .cloned()
                .unwrap_or_else(|| actual.clone());
            ensure!(seen.insert(key(&name)), "原图身份重复：{name}");
            ensure!(
                actuals.insert(key(&actual), files.len()).is_none(),
                "实际文件大小写冲突"
            );
            let alias_key = key(stem(&actual));
            let rank = ext_rank(&actual).unwrap();
            let value = preferred.entry(alias_key).or_insert((rank, vec![]));
            if rank < value.0 {
                *value = (rank, vec![]);
            }
            if rank == value.0 {
                value.1.push(files.len());
            }
            files.push(Resource {
                name,
                actual_name: actual.clone(),
                path,
                aliases: vec![actual],
            });
        }
        for (_, (_, indices)) in preferred {
            if let [i] = &indices[..] {
                let alias = stem(&files[*i].actual_name).to_owned();
                files[*i].aliases.push(alias);
            }
        }
        Ok(Self { files })
    }
    pub fn source_bytes(
        resource: &Resource,
        originals: &Path,
        rendered: &Value,
    ) -> Result<Vec<u8>> {
        ensure!(valid_name(&resource.name), "无效原图备份路径");
        let backup = originals.join(&resource.name);
        if backup.is_file() {
            return Ok(fs::read(backup)?);
        }
        ensure!(
            rendered.get(&resource.name).is_none(),
            "已写回图片缺少原图备份"
        );
        Ok(fs::read(&resource.path)?)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Deserialize)]
struct RawFrame {
    #[serde(rename = "Item1")]
    columns: i64,
    #[serde(rename = "Item2")]
    rows: i64,
    #[serde(rename = "Item3")]
    number: i64,
}
#[derive(Clone, Debug, Default)]
pub struct FrameIndex {
    uses: BTreeMap<String, BTreeSet<RawFrame>>,
}
impl FrameIndex {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
        let rows: BTreeMap<String, Vec<RawFrame>> =
            serde_json::from_slice(data).context("无法读取精确分帧索引")?;
        let mut uses = BTreeMap::<String, BTreeSet<RawFrame>>::new();
        for (name, values) in rows {
            ensure!(!name.is_empty() && !name.contains('\0'), "无效分帧引用");
            uses.entry(key(&name)).or_default().extend(values);
        }
        Ok(Self { uses })
    }
    pub fn for_resource(&self, r: &Resource) -> Vec<FrameUse> {
        let found: BTreeSet<_> = r
            .aliases
            .iter()
            .flat_map(|name| self.uses.get(&key(name)).into_iter().flatten().copied())
            .collect();
        found
            .into_iter()
            .map(|u| FrameUse {
                resource: r.actual_name.clone(),
                columns: u.columns,
                rows: u.rows,
                number: u.number,
            })
            .collect()
    }
    pub fn frames(&self, r: &Resource, source: &SourceRaster) -> Result<Vec<FrameSpec>> {
        frames_for(&self.for_resource(r), source.width, source.height)
    }
}
pub fn frames_for(uses: &[FrameUse], w: usize, h: usize) -> Result<Vec<FrameSpec>> {
    ensure!(w > 0 && h > 0, "图像尺寸无效");
    let grids: BTreeSet<_> = uses.iter().map(|u| (u.columns, u.rows)).collect();
    ensure!(grids.len() <= 1, "invalid-grid：图片分帧方式冲突");
    let whole = || {
        vec![FrameSpec {
            grid: None,
            number: None,
            rect: Rect::new(0, 0, w, h),
        }]
    };
    let Some(&(cols, rows)) = grids.iter().next() else {
        return Ok(whole());
    };
    ensure!(
        cols >= 0 && rows >= 0 && (cols == 0) == (rows == 0),
        "invalid-grid：非法分帧"
    );
    if cols == 0 {
        ensure!(
            uses.iter().all(|u| u.number == 0),
            "invalid-grid：未分帧图片含非零帧"
        );
        return Ok(whole());
    }
    let (cols, rows) = (usize::try_from(cols)?, usize::try_from(rows)?);
    let n = cols
        .checked_mul(rows)
        .context("invalid-grid：分帧数量溢出")?;
    ensure!(
        w % cols == 0 && h % rows == 0 && w >= cols && h >= rows,
        "grid-size：图片不能整除分帧"
    );
    ensure!(
        uses.iter()
            .all(|u| u.number >= 0 && usize::try_from(u.number).is_ok_and(|v| v <= n)),
        "invalid-grid：帧超出范围"
    );
    let wanted: BTreeSet<_> = if uses.iter().any(|u| u.number == 0) {
        (1..=n).collect()
    } else {
        uses.iter().map(|u| u.number as usize).collect()
    };
    let (fw, fh) = (w / cols, h / rows);
    Ok(wanted
        .into_iter()
        .map(|i| {
            let (x, y) = ((i - 1) % cols * fw, (i - 1) / cols * fh);
            FrameSpec {
                grid: Some(Grid {
                    columns: cols,
                    rows,
                }),
                number: Some(i),
                rect: Rect::new(x, y, x + fw, y + fh),
            }
        })
        .collect())
}
fn decode(code: &str, raw: &[u8]) -> Option<String> {
    use encoding_rs::*;
    let enc = match code {
        "932" => SHIFT_JIS,
        "936" => GBK,
        "950" => BIG5,
        "949" => EUC_KR,
        "874" => WINDOWS_874,
        "1250" => WINDOWS_1250,
        "1251" => WINDOWS_1251,
        "1252" => WINDOWS_1252,
        "65001" => UTF_8,
        _ => return None,
    };
    enc.decode_without_bom_handling_and_without_replacement(raw)
        .map(|s| s.into_owned())
}
#[derive(Clone)]
struct Lcf<'a> {
    rest: &'a [u8],
}
impl<'a> Lcf<'a> {
    fn new(rest: &'a [u8]) -> Self {
        Self { rest }
    }
    fn read(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(n <= self.rest.len(), "LCF数据不完整");
        let (a, b) = self.rest.split_at(n);
        self.rest = b;
        Ok(a)
    }
    fn ber(&mut self) -> Result<u32> {
        let mut value = 0u32;
        for _ in 0..5 {
            let b = self.read(1)?[0];
            value = value
                .checked_mul(128)
                .and_then(|v| v.checked_add((b & 127) as u32))
                .context("LCF整数溢出")?;
            if b < 128 {
                return Ok(value);
            }
        }
        bail!("非法LCF整数")
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let size = self.ber()? as usize;
        self.read(size)
    }
    fn chunk(&mut self) -> Result<Option<(u32, &'a [u8])>> {
        let id = self.ber()?;
        if id == 0 {
            return Ok(None);
        }
        Ok(Some((id, self.bytes()?)))
    }
    fn header(&mut self, wanted: &[u8]) -> Result<()> {
        ensure!(self.bytes()? == wanted, "LCF文件头不符");
        Ok(())
    }
}
fn database_system_name(data: &[u8], code: &str) -> Option<String> {
    let mut db = Lcf::new(data);
    db.header(b"LcfDataBase").ok()?;
    while let Some((tag, data)) = db.chunk().ok()? {
        if tag != 0x16 {
            continue;
        }
        let mut system = Lcf::new(data);
        while let Some((tag, data)) = system.chunk().ok()? {
            if tag == 0x13 {
                return decode(code, data).map(|v| fold(&v));
            }
        }
    }
    None
}
type Command<'a> = (u32, &'a [u8], Vec<u32>);
fn commands(data: &[u8]) -> Result<Vec<Command<'_>>> {
    let mut c = Lcf::new(data);
    let mut out = vec![];
    loop {
        let op = c.ber()?;
        if op == 0 {
            return Ok(out);
        }
        c.ber()?;
        let name = c.bytes()?;
        let n = c.ber()? as usize;
        ensure!(n <= 4096, "LCF事件参数超限");
        let params = (0..n).map(|_| c.ber()).collect::<Result<Vec<_>>>()?;
        out.push((op, name, params));
        ensure!(out.len() <= 200_000, "LCF事件命令超限");
    }
}
fn common_scripts(data: &[u8]) -> Result<Vec<(u32, &[u8])>> {
    let mut db = Lcf::new(data);
    db.header(b"LcfDataBase")?;
    while let Some((tag, payload)) = db.chunk()? {
        if tag != 0x19 {
            continue;
        }
        let mut bank = Lcf::new(payload);
        let n = bank.ber()?;
        ensure!(n <= 100_000, "LCF公共事件超限");
        let mut result = vec![];
        for _ in 0..n {
            let event = bank.ber()?;
            while let Some((tag, data)) = bank.chunk()? {
                if tag == 0x16 && !data.is_empty() {
                    result.push((event, data));
                }
            }
        }
        return Ok(result);
    }
    Ok(vec![])
}
fn map_pages(data: &[u8]) -> Result<Vec<&[u8]>> {
    let mut map = Lcf::new(data);
    map.header(b"LcfMapUnit")?;
    let mut result = vec![];
    while let Some((tag, payload)) = map.chunk()? {
        if tag != 0x51 {
            continue;
        }
        let mut events = Lcf::new(payload);
        let count = events.ber()?;
        ensure!(count <= 100_000, "LCF地图事件超限");
        for _ in 0..count {
            events.ber()?;
            while let Some((tag, payload)) = events.chunk()? {
                if tag != 5 {
                    continue;
                }
                let mut pages = Lcf::new(payload);
                let n = pages.ber()?;
                ensure!(n <= 100_000, "LCF事件页超限");
                for _ in 0..n {
                    pages.ber()?;
                    while let Some((tag, p)) = pages.chunk()? {
                        if tag == 0x34 && !p.is_empty() {
                            result.push(p);
                        }
                    }
                }
            }
        }
    }
    Ok(result)
}
/// Runtime alternatives must recur across independent events and slots.
/// A filename or a one-character-looking image alone is not a role.
fn single_cell_banks(data: &[u8], padded: bool) -> Result<BTreeSet<Vec<u8>>> {
    type Names = BTreeSet<Vec<u8>>;
    type Slots = BTreeSet<(u32, u32)>;
    let mut cohorts: BTreeMap<(Vec<u32>, Names), Slots> = BTreeMap::new();
    let mut fixed: BTreeMap<(Vec<u32>, Names), BTreeSet<(u32, u32, [u32; 2])>> = BTreeMap::new();
    for (event, script) in common_scripts(data)? {
        let mut choices = BTreeMap::<Vec<u32>, Names>::new();
        for (op, name, p) in commands(script)? {
            if op == 11110 && p.len() == 14 && p[0] > 0 && !name.is_empty() {
                if p[1] == 1 {
                    choices.entry(p).or_default().insert(name.to_vec());
                } else if p[1] == 0 {
                    choices
                        .entry(p[..p.len() - 1].to_vec())
                        .or_default()
                        .insert(name.to_vec());
                }
            }
        }
        for (p, names) in choices {
            if names.len() < 48 {
                continue;
            }
            if p[1] == 0 {
                fixed.entry((p[4..].to_vec(), names)).or_default().insert((
                    event,
                    p[0],
                    [p[2], p[3]],
                ));
            } else {
                cohorts
                    .entry((p[1..].to_vec(), names))
                    .or_default()
                    .insert((event, p[0]));
            }
        }
    }
    if !padded {
        for ((style, names), positions) in fixed {
            if positions
                .iter()
                .map(|&(_, _, xy)| xy)
                .collect::<BTreeSet<_>>()
                .len()
                >= 4
            {
                cohorts
                    .entry((style, names))
                    .or_default()
                    .extend(positions.into_iter().map(|(e, s, _)| (e, s)));
            }
        }
        return Ok(cohorts
            .into_iter()
            .filter(|(_, where_)| {
                where_.iter().map(|v| v.0).collect::<BTreeSet<_>>().len() >= 4
                    && where_.iter().map(|v| v.1).collect::<BTreeSet<_>>().len() >= 4
            })
            .flat_map(|((_, names), _)| names)
            .collect());
    }
    let mut groups = BTreeMap::<Vec<u32>, Vec<(Names, Slots)>>::new();
    for ((style, names), slots) in cohorts {
        groups.entry(style).or_default().push((names, slots));
    }
    let mut proved = BTreeSet::new();
    for alternatives in groups.values() {
        if alternatives.len() > 256 {
            continue;
        }
        for (reference, _) in alternatives {
            let witnesses: Vec<_> = alternatives
                .iter()
                .filter(|(names, _)| {
                    5 * names.intersection(reference).count() >= 4 * names.union(reference).count()
                })
                .collect();
            if witnesses
                .iter()
                .flat_map(|(_, slots)| slots.iter().map(|v| v.0))
                .collect::<BTreeSet<_>>()
                .len()
                < 8
                || witnesses
                    .iter()
                    .flat_map(|(_, slots)| slots.iter().map(|v| v.1))
                    .collect::<BTreeSet<_>>()
                    .len()
                    < 8
            {
                continue;
            }
            let mut membership = BTreeMap::<Vec<u8>, BTreeSet<u32>>::new();
            for (names, slots) in witnesses {
                for name in names {
                    membership
                        .entry(name.clone())
                        .or_default()
                        .extend(slots.iter().map(|v| v.1));
                }
            }
            proved.extend(
                membership
                    .into_iter()
                    .filter(|(_, slots)| slots.len() >= 8)
                    .map(|(n, _)| n),
            );
        }
    }
    Ok(proved)
}
fn wrapped_rows(data: &[u8]) -> Result<Vec<(Vec<u8>, usize, usize)>> {
    let mut pictures = BTreeMap::<Vec<u8>, BTreeSet<(u32, u32, u32)>>::new();
    let mut moves = BTreeMap::<u32, BTreeSet<(u32, u32)>>::new();
    let mut multipliers = BTreeSet::new();
    let mut offsets = BTreeMap::<u32, BTreeSet<u32>>::new();
    for (op, name, p) in commands(data)? {
        if op == 11110 && p.len() == 14 && p[1] == 0 && p[5] == 100 && !name.is_empty() {
            pictures
                .entry(name.to_vec())
                .or_default()
                .insert((p[0], p[2], p[3]));
        } else if op == 11120 && p.len() == 16 && p[1] == 1 && p[5] == 100 {
            moves.entry(p[0]).or_default().insert((p[2], p[3]));
        } else if op == 10220 && p.len() == 7 && p[4] == 0 {
            if p[0] == 1 && p[1].checked_add(1) == Some(p[2]) && p[3] == 3 && p[5] == 16 {
                multipliers.insert((p[1], p[2]));
            } else if p[0] == 0 && p[1] == p[2] && p[3] == 1 {
                offsets.entry(p[1]).or_default().insert(p[5]);
            }
        }
    }
    let mut result = vec![];
    for (name, poses) in pictures {
        for &(slot, x, y) in &poses {
            for &(other, u, z) in &poses {
                let span = y as i32 as i64 - z as i32 as i64;
                if slot == other || x != u || span < 128 || span % 16 != 0 {
                    continue;
                }
                let (Some(a), Some(b)) = (moves.get(&slot), moves.get(&other)) else {
                    continue;
                };
                let shared: BTreeSet<_> = a.intersection(b).copied().collect();
                for &(a, b) in &multipliers {
                    let (Some(aoff), Some(boff)) = (offsets.get(&a), offsets.get(&b)) else {
                        continue;
                    };
                    if !((aoff.contains(&y) && boff.contains(&z))
                        || (aoff.contains(&z) && boff.contains(&y)))
                    {
                        continue;
                    }
                    if shared
                        .iter()
                        .any(|&(col, var)| var == a && shared.contains(&(col, b)))
                    {
                        result.push((name.clone(), span as usize, 16));
                    }
                }
            }
        }
    }
    Ok(result)
}
#[derive(Clone, Debug, Default)]
pub struct ProgramRoles {
    /// Normalized Rewriter Picture names corroborated across physical LCF
    /// events; resource uniqueness and bitmap evidence are checked later.
    pub single: BTreeSet<String>,
    pub padded: BTreeSet<String>,
    pub vertical: BTreeMap<String, [usize; 2]>,
}
impl ProgramRoles {
    pub fn from_game(game: &Path, code: &str) -> Self {
        let mut result = Self::default();
        let ldb = game.join("RPG_RT.ldb");
        if fs::metadata(&ldb).is_ok_and(|m| m.len() <= 16 * 1024 * 1024) {
            if let Ok(data) = fs::read(&ldb) {
                result.single = single_cell_banks(&data, false)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|n| decode(code, &n))
                    .map(|n| key(&n))
                    .collect();
                result.padded = single_cell_banks(&data, true)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|n| decode(code, &n))
                    .map(|n| key(&n))
                    .collect();
            }
        }
        let mut maps: Vec<_> = fs::read_dir(game)
            .into_iter()
            .flatten()
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lmu")))
            .collect();
        maps.sort();
        let mut spent = 0u64;
        let mut found = BTreeMap::<String, BTreeSet<[usize; 2]>>::new();
        for path in maps {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let size = meta.len();
            if size > 8 * 1024 * 1024 || spent + size > 32 * 1024 * 1024 {
                continue;
            }
            spent += size;
            let Ok(data) = fs::read(&path) else {
                continue;
            };
            let Ok(pages) = map_pages(&data) else {
                continue;
            };
            for page in pages {
                if let Ok(rows) = wrapped_rows(page) {
                    for (name, h, pitch) in rows {
                        if let Some(n) = decode(code, &name) {
                            found.entry(key(&n)).or_default().insert([h, pitch]);
                        }
                    }
                }
            }
        }
        result.vertical = found
            .into_iter()
            .filter_map(|(name, v)| (v.len() == 1).then(|| (name, *v.iter().next().unwrap())))
            .collect();
        result
    }
    pub fn vertical_grid(&self, r: &Resource, source: &SourceRaster) -> Option<[usize; 2]> {
        if !(128..=1024).contains(&source.height) || source.height % 16 != 0 {
            return None;
        }
        let shape = r.aliases.iter().find_map(|n| self.vertical.get(&key(n)))?;
        (shape[0] == source.height && shape[1] > 0 && source.height % shape[1] == 0)
            .then_some([1, source.height / shape[1]])
    }
    pub fn padded_runtime(&self, r: &Resource, source: &SourceRaster, area: Rect) -> bool {
        let [l, t, rr, b] = area.xyxy();
        let w = rr.saturating_sub(l);
        if !(4..=16).contains(&w)
            || source.width != w + 16
            || source.height != 32
            || l != 8
            || !(8..=12).contains(&t)
            || rr > source.width
            || b > source.height
            || source.indices.is_none()
        {
            return false;
        }
        let Some(name) = Path::new(&r.actual_name)
            .file_stem()
            .and_then(|s| s.to_str())
        else {
            return false;
        };
        if !self.padded.contains(&key(name)) {
            return false;
        }
        let bg = source.source_code(0, 0);
        (0..source.height).all(|y| {
            (0..source.width).all(|x| {
                !(y < 8 || y >= 24 || x < 8 || x >= source.width - 8)
                    || source.source_code(x, y) == bg
            })
        })
    }
}
pub type CellSilhouette = (usize, usize, Vec<bool>);
fn shape(points: &[(usize, usize)]) -> Option<CellSilhouette> {
    let l = points.iter().map(|v| v.0).min()?;
    let r = points.iter().map(|v| v.0).max()? + 1;
    let t = points.iter().map(|v| v.1).min()?;
    let b = points.iter().map(|v| v.1).max()? + 1;
    let mut pixels = vec![false; (r - l) * (b - t)];
    for &(x, y) in points {
        pixels[(y - t) * (r - l) + x - l] = true;
    }
    Some((r - l, b - t, pixels))
}
fn small_runtime_cell(s: &SourceRaster) -> Option<CellSilhouette> {
    if !matches!((s.width, s.height), (12, 12) | (13, 13) | (16, 16)) {
        return None;
    }
    let indices = s.indices.as_ref()?;
    let mut counts = [0usize; 256];
    for &v in indices {
        counts[v as usize] += 1;
    }
    let paper = counts.iter().enumerate().max_by_key(|v| v.1)?.0 as u8;
    if s.width == 16 {
        if s.palette.get(paper as usize)?[3] != 0
            || s.palette.iter().filter(|p| p[3] != 255).count() != 1
        {
            return None;
        }
        for y in 0..16 {
            for x in 0..16 {
                if (x == 0 || x == 15 || y == 0 || y == 15) && indices[y * 16 + x] != paper {
                    return None;
                }
            }
        }
    }
    let points: Vec<_> = indices
        .iter()
        .enumerate()
        .filter(|(_, v)| **v != paper)
        .map(|(i, _)| (i % s.width, i / s.width))
        .collect();
    let v = shape(&points)?;
    if s.width == 16 && (v.0 > 12 || v.1 > 12) {
        None
    } else {
        Some(v)
    }
}
#[derive(Clone, Debug, Default)]
pub struct RuntimeBanks {
    pub names: BTreeSet<String>,
    pub shapes: BTreeSet<CellSilhouette>,
}
impl RuntimeBanks {
    pub fn prove(
        catalog: &ResourceCatalog,
        evidence: &ProgramRoles,
        source: impl Fn(&Resource) -> Result<SourceRaster>,
    ) -> Self {
        let mut matches = BTreeMap::<String, Vec<&Resource>>::new();
        for r in &catalog.files {
            // Source references are Picture-relative; non-Picture resources
            // are never converted into runtime glyphs by this check.
            let actual = if let Some(n) = r.actual_name.strip_prefix("Picture/") {
                n
            } else if r.actual_name.contains('/') {
                continue;
            } else {
                &r.actual_name
            };
            let k = key(stem(actual));
            if evidence.single.contains(&k) {
                matches.entry(k).or_default().push(r);
            }
        }
        let mut groups =
            BTreeMap::<(usize, usize, Vec<Rgba>), Vec<(String, CellSilhouette)>>::new();
        for items in matches.values() {
            if let &[r] = &items[..] {
                if let Ok(s) = source(r) {
                    if let Some(g) = small_runtime_cell(&s) {
                        groups
                            .entry((s.width, s.height, s.palette.clone()))
                            .or_default()
                            .push((r.name.clone(), g));
                    }
                }
            }
        }
        let mut result = Self::default();
        for group in groups.into_values() {
            if group.len() >= 48 {
                for (n, g) in group {
                    result.names.insert(n);
                    result.shapes.insert(g);
                }
            }
        }
        result
    }
}
/// Consecutive numbered frames are runtime numeric cells, not prose.
/// The mapping between observed digit silhouettes and numbers must be a
/// bijection supported by every decimal position across a long prefix.
pub fn numbered_sprite_prefix(source: &SourceRaster, grid: [usize; 2]) -> usize {
    let [cols, rows] = grid;
    if cols == 0 || rows == 0 || source.width % cols != 0 || source.height % rows != 0 {
        return 0;
    }
    let (w, h) = (source.width / cols, source.height / rows);
    if cols.saturating_mul(rows) < 20 || !(1..=16).contains(&h) || !(1..=48).contains(&w) {
        return 0;
    }
    let paper = source.source_code(0, 0);
    let mut cells = vec![];
    for i in 0..cols * rows {
        let ox = i % cols * w;
        let oy = i / cols * h;
        if [[0, 0], [0, h - 1], [w - 1, 0], [w - 1, h - 1]]
            .iter()
            .any(|&[x, y]| source.source_code(ox + x, oy + y) != paper)
        {
            cells.push(vec![]);
            continue;
        }
        let occupied: Vec<_> = (0..w)
            .filter(|&x| (0..h).any(|y| source.source_code(ox + x, oy + y) != paper))
            .collect();
        let mut spans: Vec<Vec<usize>> = vec![];
        for x in occupied {
            if let Some(last) = spans
                .last_mut()
                .filter(|v| v.last().copied() == x.checked_sub(1))
            {
                last.push(x);
            } else {
                spans.push(vec![x]);
            }
        }
        let sequence: Vec<_> = spans
            .into_iter()
            .filter_map(|xs| {
                let mut points = vec![];
                for x in xs {
                    for y in 0..h {
                        if source.source_code(ox + x, oy + y) != paper {
                            points.push((x, y));
                        }
                    }
                }
                shape(&points)
            })
            .collect();
        cells.push(sequence);
    }
    for start in [0, 1] {
        let mut digit_to_shape = BTreeMap::<u8, CellSilhouette>::new();
        let mut shape_to_digit = BTreeMap::<CellSilhouette, u8>::new();
        let mut counts = [0usize; 10];
        let mut prefix = 0;
        for (i, cell) in cells.iter().enumerate() {
            let number = (i + start).to_string();
            if number.len() != cell.len() {
                break;
            }
            let mut same = true;
            let mut local_d = BTreeMap::new();
            let mut local_g = BTreeMap::new();
            for (d, g) in number.bytes().zip(cell) {
                let d = d - b'0';
                if digit_to_shape.get(&d).is_some_and(|p| p != g)
                    || shape_to_digit.get(g).is_some_and(|p| *p != d)
                    || local_d.insert(d, g.clone()).is_some_and(|p| p != *g)
                    || local_g.insert(g.clone(), d).is_some_and(|p| p != d)
                {
                    same = false;
                    break;
                }
            }
            if !same {
                break;
            }
            digit_to_shape.extend(local_d);
            shape_to_digit.extend(local_g);
            for d in number.bytes() {
                counts[(d - b'0') as usize] += 1;
            }
            prefix = i + 1;
        }
        if counts.iter().all(|&n| n >= 2) && 4 * prefix >= 3 * cells.len() {
            return prefix;
        }
    }
    0
}

fn rgb565(p: Rgba) -> Rgba {
    let r = p[0] >> 3;
    let g = p[1] >> 2;
    let b = p[2] >> 3;
    [
        (r << 3) | (r >> 2),
        (g << 2) | (g >> 4),
        (b << 3) | (b >> 2),
        p[3],
    ]
}
impl SystemTables {
    fn add(&mut self, r: &SourceRaster, source: String) {
        if r.width < 160 || r.height < 80 {
            return;
        }
        let mut tile = vec![];
        for y in 0..32 {
            for x in 0..32 {
                tile.push(r.rgba_pixel(x, y).unwrap());
            }
        }
        if !self.windows.iter().any(|p| p.rgba == tile) {
            self.windows.push(PixelPattern {
                source: source.clone(),
                width: 32,
                height: 32,
                rgba: tile,
                scale: 1,
            });
        }
        let mut atlas = vec![];
        for slot in 0..20 {
            let mut samples = vec![];
            for y in 0..16 {
                for x in 0..16 {
                    samples.push(
                        r.rgba_pixel((slot % 10) * 16 + x, 48 + (slot / 10) * 16 + y)
                            .unwrap(),
                    );
                }
            }
            let rgb565 = samples.iter().copied().map(rgb565).collect();
            atlas.push(StyleSlot {
                source: source.clone(),
                slot: slot as u8,
                samples,
                rgb565,
                shadow: None,
            });
        }
        let duplicate = self.styles.chunks_exact(20).any(|g| {
            g.iter()
                .zip(&atlas)
                .all(|(a, b)| a.samples == b.samples && a.rgb565 == b.rgb565)
        });
        if !duplicate {
            self.styles.extend(atlas);
        }
    }
    pub fn load(game: &Path, modules: &Path, code: &str) -> Result<Self> {
        let mut result = Self::default();
        let default = fs::metadata(game.join("RPG_RT.ldb"))
            .ok()
            .filter(|m| m.len() <= 64 * 1024 * 1024)
            .and_then(|_| fs::read(game.join("RPG_RT.ldb")).ok())
            .and_then(|b| database_system_name(&b, code));
        let mut project: Vec<_> = fs::read_dir(game.join("System"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.to_str().is_some_and(|v| ext_rank(v).is_some()))
            .collect();
        project.sort();
        let preferred = |p: &Path| {
            p.file_stem()
                .and_then(|v| v.to_str())
                .is_some_and(|v| default.as_deref() == Some(fold(v).as_str()))
        };
        for p in project.iter().filter(|p| preferred(p)) {
            if let Ok(r) = SourceRaster::read(p) {
                result.add(
                    &r,
                    p.strip_prefix(game)
                        .unwrap_or(p)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
        let rtp = modules.join("RTPCollection/rtp-content.zip");
        if rtp.is_file() {
            let mut archive = zip::ZipArchive::new(fs::File::open(&rtp)?)?;
            let manifest: Value = serde_json::from_reader(archive.by_name("manifest.json")?)?;
            ensure!(manifest["schema"] == 1, "不支持的RTP样式资源库");
            let entries = manifest["packs"]["2000"]
                .as_array()
                .context("缺少2000 RTP索引")?;
            for rec in entries {
                if rec["directory"] == true {
                    continue;
                }
                let raw = STANDARD.decode(rec["name"].as_str().context("RTP资源名无效")?)?;
                // Avoid reading any non-System blob at all.
                let normalized = raw
                    .iter()
                    .map(|&b| {
                        if b == b'\\' {
                            b'/'
                        } else {
                            b.to_ascii_lowercase()
                        }
                    })
                    .collect::<Vec<_>>();
                if !normalized.starts_with(b"system/")
                    || ![b".png".as_slice(), b".bmp".as_slice(), b".xyz".as_slice()]
                        .iter()
                        .any(|ext| normalized.ends_with(ext))
                {
                    continue;
                }
                let hash = rec["sha256"].as_str().context("RTP资源索引无效")?;
                ensure!(
                    hash.len() == 64 && hash.as_bytes().iter().all(u8::is_ascii_hexdigit),
                    "RTP资源摘要无效"
                );
                let mut raw = vec![];
                archive
                    .by_name(&format!("blobs/{hash}"))?
                    .take(32 * 1024 * 1024)
                    .read_to_end(&mut raw)?;
                ensure!(
                    rec["size"].as_u64() == Some(raw.len() as u64)
                        && format!("{:x}", Sha256::digest(&raw)) == hash,
                    "RTP样式资源校验失败"
                );
                if let Ok(r) = SourceRaster::from_bytes(raw) {
                    result.add(&r, format!("RTP2000:{hash}"));
                }
            }
        } else {
            let zip = modules.join("RTPCollection/2000.zip");
            if zip.is_file() {
                let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
                for i in 0..archive.len() {
                    let file = archive.by_index(i)?;
                    let name = file.name().replace('\\', "/");
                    if !name.to_ascii_lowercase().starts_with("system/")
                        || ext_rank(&name).is_none()
                    {
                        continue;
                    }
                    let mut raw = vec![];
                    file.take(32 * 1024 * 1024).read_to_end(&mut raw)?;
                    if let Ok(r) = SourceRaster::from_bytes(raw) {
                        result.add(&r, format!("RTP2000:{name}"));
                    }
                }
            }
        }
        for p in project.iter().filter(|p| !preferred(p)) {
            if let Ok(r) = SourceRaster::read(p) {
                result.add(
                    &r,
                    p.strip_prefix(game)
                        .unwrap_or(p)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
        Ok(result)
    }
}

/// Produce explicit frame ownership and project-derived role evidence before
/// detection. Unreferenced ordinary pictures remain eligible, while an
/// invalid or contradictory grid has no write-capable frame.
pub fn plan_asset(
    resource: &Resource,
    source: &SourceRaster,
    index: &FrameIndex,
    program: &ProgramRoles,
    banks: &RuntimeBanks,
) -> AssetPlan {
    let identity = source.identity(&resource.name);
    let uses = index.for_resource(resource);
    let mut roles = vec![];
    if uses.is_empty() {
        roles.push(RoleEvidence {
            kind: RoleKind::Unreferenced,
            rect: None,
            mask: None,
            detail: "未找到直接事件引用，仍扫描普通图片".into(),
        });
    }
    let mut frames = match frames_for(&uses, source.width, source.height) {
        Ok(v) => v,
        Err(e) => {
            roles.push(RoleEvidence {
                kind: RoleKind::UnsupportedFrame,
                rect: None,
                mask: None,
                detail: e.to_string(),
            });
            return AssetPlan {
                identity,
                frames: vec![],
                roles,
            };
        }
    };
    if frames.len() == 1 && frames[0].grid.is_none() {
        if let Some([cols, rows]) = program.vertical_grid(resource, source) {
            let implicit = [FrameUse {
                resource: resource.actual_name.clone(),
                columns: cols as i64,
                rows: rows as i64,
                number: 0,
            }];
            if let Ok(v) = frames_for(&implicit, source.width, source.height) {
                frames = v;
            }
        }
    }
    if banks.names.contains(&resource.name) && frames.len() == 1 && frames[0].grid.is_none() {
        roles.push(RoleEvidence {
            kind: RoleKind::RuntimeGlyphBank,
            rect: Some(source.bounds()),
            mask: None,
            detail: "公共事件多槽候选与同尺寸/原调色板字库一致".into(),
        });
        frames.clear();
        return AssetPlan {
            identity,
            frames,
            roles,
        };
    }
    if let Some(grid) = frames.first().and_then(|f| f.grid) {
        let prefix = numbered_sprite_prefix(source, [grid.columns, grid.rows]);
        frames.retain(|f| {
            if f.number.is_some_and(|i| i <= prefix) {
                roles.push(RoleEvidence {
                    kind: RoleKind::RuntimeNumberBank,
                    rect: Some(f.rect),
                    mask: None,
                    detail: "十种重复字形的连续数字帧".into(),
                });
                false
            } else {
                true
            }
        });
    }
    AssetPlan {
        identity,
        frames,
        roles,
    }
}

impl ResourceCatalog {
    /// Unit glyph images are protected only when a complete independently
    /// referenced decimal counter bank exists. No special game names.
    pub fn counter_unit(
        &self,
        resource: &Resource,
        source: &SourceRaster,
        text: &str,
        index: &FrameIndex,
    ) -> bool {
        if small_runtime_cell(source).is_none() {
            return false;
        }
        let mut chars = text.chars();
        let Some(ch) = chars.next() else {
            return false;
        };
        if chars.next().is_some() || !"十百千万億兆位".contains(ch) {
            return false;
        }
        let actual = stem(&resource.actual_name);
        if actual.matches(ch).count() != 1 {
            return false;
        }
        (0..10).all(|d| {
            let candidate = actual.replace(ch, &d.to_string());
            self.files.iter().any(|r| {
                r.aliases.iter().any(|name| key(name) == key(&candidate))
                    && !index.for_resource(r).is_empty()
            })
        })
    }
}
fn separated_selector_cells(cells: &[Rect]) -> bool {
    if cells.is_empty() {
        return false;
    }
    if cells.len() == 1 {
        return true;
    }
    let mut horizontal = cells.to_vec();
    horizontal.sort_by_key(|v| (v.left, v.top));
    let horizontal = horizontal.windows(2).all(|v| {
        // The old selector proof split visible ink on >6 columns of
        // distance. A contiguous prose field with ordinary glyph bearings
        // is never a selectable-character row, even if all shapes are in
        // a real runtime bank.
        v[1].left.saturating_sub(v[0].right) >= 6
            && v[0].top < v[1].bottom
            && v[1].top < v[0].bottom
    });
    let mut vertical = cells.to_vec();
    vertical.sort_by_key(|v| (v.top, v.left));
    let vertical = vertical.windows(2).all(|v| {
        v[1].top.saturating_sub(v[0].bottom) >= 2
            && v[0].left < v[1].right
            && v[1].left < v[0].right
    });
    horizontal || vertical
}
impl RuntimeBanks {
    /// A keyboard is not inferred from the word "keyboard" or a filename.
    /// Evidence is 48 distinct silhouettes independently witnessed in the
    /// event-owned runtime bank, occurring in selectable single-cell rows.
    /// Input geometry is absolute; callers must already prove these source
    /// cells belong to independent candidate rows/columns.
    pub fn protect_keyboard(
        &self,
        source: &SourceRaster,
        groups: &[(Rect, Vec<Rect>)],
    ) -> Vec<RoleEvidence> {
        if self.shapes.len() < 48 || groups.iter().map(|(_, cells)| cells.len()).sum::<usize>() < 48
        {
            return vec![];
        }
        let Some(indices) = &source.indices else {
            return vec![];
        };
        let mut counts = [0usize; 256];
        for &v in indices {
            counts[v as usize] += 1;
        }
        let paper = counts.iter().enumerate().max_by_key(|v| v.1).unwrap().0 as u8;
        let mut verified = vec![];
        let mut distinct = BTreeSet::new();
        for (region, cells) in groups {
            if !region.within(source.width, source.height)
                || !separated_selector_cells(cells)
                || cells.iter().any(|r| !region.contains_rect(*r))
            {
                continue;
            }
            let mut group = BTreeSet::new();
            for &r in cells {
                let mut points = vec![];
                for y in r.top..r.bottom {
                    for x in r.left..r.right {
                        if indices[y * source.width + x] != paper {
                            points.push((x - r.left, y - r.top));
                        }
                    }
                }
                let Some(g) = shape(&points) else {
                    group.clear();
                    break;
                };
                if !self.shapes.contains(&g) {
                    group.clear();
                    break;
                }
                group.insert(g);
            }
            if !group.is_empty() {
                distinct.extend(group);
                verified.push(*region);
            }
        }
        if distinct.len() < 48 {
            return vec![];
        }
        verified
            .into_iter()
            .map(|rect| RoleEvidence {
                kind: RoleKind::RuntimeGlyphBank,
                rect: Some(rect),
                mask: None,
                detail: "逐格字形与独立程序字库的48种以上形状一致".into(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn png_rgb(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
        let mut out = vec![];
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()
            .unwrap()
            .write_image_data(&color.repeat((w * h) as usize))
            .unwrap();
        out
    }
    #[test]
    fn resource_priority_renames_qualified_frames_and_no_alias_collision() {
        let d = tempfile::tempdir().unwrap();
        for path in ["Picture", "Picture/sub", "Title", "Panorama"] {
            fs::create_dir_all(d.path().join(path)).unwrap();
        }
        for path in [
            "Picture/same.bmp",
            "Picture/same.png",
            "Picture/same.xyz",
            "Picture/sub/あ.png",
            "Title/same.png",
            "Picture/renamed.png",
        ] {
            fs::write(d.path().join(path), b"placeholder").unwrap();
        }
        let catalog =
            ResourceCatalog::discover(d.path(), &json!({"old.png":"renamed.png"})).unwrap();
        let get = |name: &str| catalog.files.iter().find(|r| r.name == name).unwrap();
        assert_eq!(get("same.bmp").aliases, ["same.bmp", "same"]);
        assert_eq!(get("same.png").aliases, ["same.png"]);
        assert_eq!(get("same.xyz").aliases, ["same.xyz"]);
        assert_eq!(get("old.png").actual_name, "renamed.png");
        assert_eq!(
            get("Picture/sub/あ.png").aliases,
            ["Picture/sub/あ.png", "Picture/sub/あ"]
        );
        assert_eq!(
            get("Title/same.png").aliases,
            ["Title/same.png", "Title/same"]
        );
        let f=FrameIndex::parse(br#"{"SAME":[{"Item1":2,"Item2":2,"Item3":3}],"same.png":[{"Item1":1,"Item2":2,"Item3":0}]}"#).unwrap();
        let b = f.for_resource(get("same.bmp"));
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].number, 3);
        assert_eq!(f.for_resource(get("same.png"))[0].columns, 1);
        assert!(f.for_resource(get("same.xyz")).is_empty());
        let frames = frames_for(&b, 30, 20).unwrap();
        assert_eq!(
            frames,
            [FrameSpec {
                grid: Some(Grid {
                    columns: 2,
                    rows: 2
                }),
                number: Some(3),
                rect: Rect::new(0, 10, 15, 20)
            }]
        );
        assert_eq!(
            frames_for(&f.for_resource(get("same.png")), 30, 20)
                .unwrap()
                .len(),
            2
        );
        let mixed = [
            b[0].clone(),
            FrameUse {
                resource: "same.bmp".into(),
                columns: 1,
                rows: 1,
                number: 0,
            },
        ];
        assert!(frames_for(&mixed, 30, 20).is_err());
        assert!(frames_for(&b, 31, 20).is_err());
    }
    fn ber(mut v: u32) -> Vec<u8> {
        let mut a = vec![(v & 127) as u8];
        v >>= 7;
        while v > 0 {
            a.push(((v & 127) as u8) | 128);
            v >>= 7;
        }
        a.reverse();
        a
    }
    fn blob(out: &mut Vec<u8>, value: &[u8]) {
        out.extend(ber(value.len() as u32));
        out.extend(value);
    }
    fn chunk(out: &mut Vec<u8>, tag: u32, value: &[u8]) {
        out.extend(ber(tag));
        blob(out, value);
    }
    fn op(out: &mut Vec<u8>, code: u32, name: &[u8], params: &[u32]) {
        out.extend(ber(code));
        out.push(0);
        blob(out, name);
        out.extend(ber(params.len() as u32));
        for &p in params {
            out.extend(ber(p));
        }
    }
    fn ldb_bank(events: u32) -> Vec<u8> {
        let mut bank = ber(events);
        for ev in 1..=events {
            bank.extend(ber(ev));
            let mut script = vec![];
            for i in 0..48 {
                let mut p = [0u32; 14];
                p[0] = ev;
                p[1] = 1;
                p[5] = 100;
                op(&mut script, 11110, format!("cell{i}").as_bytes(), &p);
            }
            script.push(0);
            chunk(&mut bank, 0x16, &script);
            bank.push(0);
        }
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        db
    }
    #[test]
    fn event_bank_requires_independent_slots_events_and_full_alternatives() {
        assert_eq!(single_cell_banks(&ldb_bank(4), false).unwrap().len(), 48);
        assert!(single_cell_banks(&ldb_bank(3), false).unwrap().is_empty());
        let mut broken = ldb_bank(4);
        broken.truncate(broken.len() - 12);
        assert!(single_cell_banks(&broken, false).is_err());
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("RPG_RT.ldb"), ldb_bank(4)).unwrap();
        let roles = ProgramRoles::from_game(d.path(), "932");
        assert_eq!(roles.single.len(), 48);
        assert!(roles.single.contains("cell47"));
    }
    #[test]
    fn wrapped_vertical_bank_needs_both_real_move_and_variable_evidence() {
        fn script(proof: bool) -> Vec<u8> {
            let mut out = vec![];
            for (slot, y) in [(1, 256), (2, 0)] {
                let mut p = [0u32; 14];
                p[0] = slot;
                p[2] = 80;
                p[3] = y;
                p[5] = 100;
                op(&mut out, 11110, b"wrapped", &p);
                for row in [10, 11] {
                    if !proof && slot == 2 && row == 11 {
                        continue;
                    }
                    let mut m = [0u32; 16];
                    m[0] = slot;
                    m[1] = 1;
                    m[2] = 3;
                    m[3] = row;
                    m[5] = 100;
                    op(&mut out, 11120, b"", &m);
                }
            }
            let mut p = [0u32; 7];
            p[0] = 1;
            p[1] = 10;
            p[2] = 11;
            p[3] = 3;
            p[5] = 16;
            op(&mut out, 10220, b"", &p);
            for (a, y) in [(10, 256), (11, 0)] {
                let mut p = [0u32; 7];
                p[1] = a;
                p[2] = a;
                p[3] = 1;
                p[5] = y;
                op(&mut out, 10220, b"", &p);
            }
            out.push(0);
            out
        }
        assert_eq!(
            wrapped_rows(&script(true)).unwrap(),
            [(b"wrapped".to_vec(), 256, 16)]
        );
        assert!(wrapped_rows(&script(false)).unwrap().is_empty());
    }
    #[test]
    fn numeric_bank_requires_all_ten_distinct_repeated_glyph_shapes() {
        let digits = [
            ["111", "101", "101", "101", "111"],
            ["010", "110", "010", "010", "111"],
            ["111", "001", "111", "100", "111"],
            ["111", "001", "111", "001", "111"],
            ["101", "101", "111", "001", "001"],
            ["111", "100", "111", "001", "111"],
            ["111", "100", "111", "101", "111"],
            ["111", "001", "010", "010", "010"],
            ["111", "101", "111", "101", "111"],
            ["111", "101", "111", "001", "111"],
        ];
        let (w, h) = (160usize, 32usize);
        let (mut rgba, cols, rows) = (vec![[255, 255, 255, 255]; w * h], 10, 4);
        for i in 0..cols * rows {
            let ox = i % cols * 16 + 2;
            let oy = i / cols * 8 + 1;
            for (k, d) in i.to_string().bytes().enumerate() {
                for (y, stripe) in digits[(d - b'0') as usize].iter().enumerate() {
                    for (x, p) in stripe.bytes().enumerate() {
                        if p == b'1' {
                            rgba[(oy + y) * w + ox + k * 4 + x] = [3, 3, 3, 255];
                        }
                    }
                }
            }
        }
        let render = |p: &[[u8; 4]]| {
            let mut out = vec![];
            let mut e = png::Encoder::new(&mut out, w as u32, h as u32);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()
                .unwrap()
                .write_image_data(p.as_flattened())
                .unwrap();
            SourceRaster::from_bytes(out).unwrap()
        };
        assert_eq!(numbered_sprite_prefix(&render(&rgba), [cols, rows]), 40);
        // Change an early observed digit; one corrupted shape cannot be
        // silently reclassified as a valid runtime sequence.
        rgba[1 * w + 19] = [255, 255, 255, 255];
        assert_eq!(numbered_sprite_prefix(&render(&rgba), [cols, rows]), 0);
    }
    #[test]
    fn physical_system_order_window_texture_and_rgb565_slots() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path().join("game");
        let modules = d.path().join("modules");
        fs::create_dir_all(game.join("System")).unwrap();
        fs::create_dir_all(modules.join("RTPCollection")).unwrap();
        fs::write(
            game.join("System/other.png"),
            png_rgb(160, 80, [12, 23, 34]),
        )
        .unwrap();
        fs::write(
            game.join("System/preferred.png"),
            png_rgb(160, 80, [199, 71, 36]),
        )
        .unwrap();
        let mut sys = vec![];
        chunk(&mut sys, 0x13, b"preferred");
        sys.push(0);
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x16, &sys);
        db.push(0);
        fs::write(game.join("RPG_RT.ldb"), db).unwrap();
        let bytes = png_rgb(160, 80, [31, 77, 166]);
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let manifest = json!({"schema":1,"packs":{"2000":[
            {"name":STANDARD.encode(b"System/rtp.png"),"sha256":hash,"size":bytes.len(),"directory":false},
            {"name":STANDARD.encode(b"Picture/skip.png"),"sha256":"not-an-actual-blob","directory":false}
        ]}});
        {
            let mut zip = zip::ZipWriter::new(
                fs::File::create(modules.join("RTPCollection/rtp-content.zip")).unwrap(),
            );
            use std::io::Write;
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", opts).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap())
                .unwrap();
            zip.start_file(format!("blobs/{hash}"), opts).unwrap();
            zip.write_all(&bytes).unwrap();
            zip.finish().unwrap();
        }
        let tables = SystemTables::load(&game, &modules, "932").unwrap();
        assert_eq!(tables.windows.len(), 3);
        assert_eq!(tables.styles.len(), 60);
        assert_eq!(tables.windows[0].rgba[0], [199, 71, 36, 255]);
        assert_eq!(tables.windows[1].rgba[0], [31, 77, 166, 255]);
        assert_eq!(tables.windows[2].rgba[0], [12, 23, 34, 255]);
        assert_eq!(tables.styles[0].samples.len(), 256);
        assert_eq!(tables.styles[0].rgb565[0], rgb565([199, 71, 36, 255]));
        assert_eq!(tables.styles[19].slot, 19);
        assert_eq!(tables.styles[20].slot, 0);
    }

    #[test]
    fn cp932_trail_backslash_role_proof_does_not_choose_extension_priority_as_identity() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        fs::create_dir_all(game.join("Picture/ソ")).unwrap();
        // The first 0x5c is a CP932 trail byte of ソ; the second is a
        // resource path separator. Normalizing bytes before decoding would
        // corrupt the character and connect the wrong physical asset.
        let raw_name = vec![0x83, 0x5c, 0x5c, b'A'];
        assert_eq!(decode("932", &raw_name).as_deref(), Some("ソ\\A"));
        assert_eq!(key(&decode("932", &raw_name).unwrap()), "ソ/a");
        let mut names: Vec<Vec<u8>> = (0..48)
            .map(|i| format!("runtime{i}").into_bytes())
            .collect();
        names.push(raw_name);
        let mut bank = ber(4);
        for ev in 1..=4 {
            bank.extend(ber(ev));
            let mut list = vec![];
            for name in &names {
                let mut p = [0u32; 14];
                p[0] = ev;
                p[1] = 1;
                p[5] = 100;
                op(&mut list, 11110, name, &p);
            }
            list.push(0);
            chunk(&mut bank, 0x16, &list);
            bank.push(0);
        }
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        fs::write(game.join("RPG_RT.ldb"), db).unwrap();
        let mut ix = vec![0u8; 144];
        for y in 3..8 {
            for x in 4..7 {
                if x == 4 || y == 3 || y == 7 {
                    ix[y * 12 + x] = 1;
                }
            }
        }
        let png = {
            let mut out = vec![];
            let mut e = png::Encoder::new(&mut out, 12, 12);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(vec![0, 0, 0, 255, 255, 255]);
            e.write_header().unwrap().write_image_data(&ix).unwrap();
            out
        };
        for i in 0..48 {
            fs::write(game.join(format!("Picture/runtime{i}.png")), &png).unwrap();
        }
        let bmp = {
            let mut out = vec![0u8; 62];
            out[..2].copy_from_slice(b"BM");
            out[2..6].copy_from_slice(&206u32.to_le_bytes());
            out[10..14].copy_from_slice(&62u32.to_le_bytes());
            out[14..18].copy_from_slice(&40u32.to_le_bytes());
            out[18..22].copy_from_slice(&12i32.to_le_bytes());
            out[22..26].copy_from_slice(&(-12i32).to_le_bytes());
            out[26..28].copy_from_slice(&1u16.to_le_bytes());
            out[28..30].copy_from_slice(&8u16.to_le_bytes());
            out[34..38].copy_from_slice(&144u32.to_le_bytes());
            out[46..50].copy_from_slice(&2u32.to_le_bytes());
            out[58..61].copy_from_slice(&[255, 255, 255]);
            out.extend_from_slice(&ix);
            out
        };
        fs::write(game.join("Picture/ソ/A.bmp"), bmp).unwrap();
        let program = ProgramRoles::from_game(game, "932");
        assert!(program.single.contains("ソ/a"));
        let index = FrameIndex::parse(
            &serde_json::to_vec(&json!({"Picture/ソ/A":[{"Item1":0,"Item2":0,"Item3":0}]}))
                .unwrap(),
        )
        .unwrap();
        let first = ResourceCatalog::discover(game, &Value::Null).unwrap();
        let bank = RuntimeBanks::prove(&first, &program, |r| SourceRaster::read(&r.path));
        assert_eq!(bank.names.len(), 49);
        assert!(bank.names.contains("Picture/ソ/A.bmp"));
        let asset = first
            .files
            .iter()
            .find(|r| r.actual_name == "Picture/ソ/A.bmp")
            .unwrap();
        let src = SourceRaster::read(&asset.path).unwrap();
        let plan = plan_asset(asset, &src, &index, &program, &bank);
        assert!(plan.frames.is_empty());
        assert!(plan
            .roles
            .iter()
            .any(|p| p.kind == RoleKind::RuntimeGlyphBank));
        fs::write(game.join("Picture/ソ/A.png"), png).unwrap();
        let second = ResourceCatalog::discover(game, &Value::Null).unwrap();
        let bank = RuntimeBanks::prove(&second, &program, |r| SourceRaster::read(&r.path));
        assert_eq!(bank.names.len(), 48);
        for name in ["Picture/ソ/A.bmp", "Picture/ソ/A.png"] {
            let res = second.files.iter().find(|r| r.actual_name == name).unwrap();
            assert!(
                !bank.names.contains(name),
                "extensionless runtime evidence must not choose {name}"
            );
            let src = SourceRaster::read(&res.path).unwrap();
            let plan = plan_asset(res, &src, &index, &program, &bank);
            assert!(!plan
                .roles
                .iter()
                .any(|p| p.kind == RoleKind::RuntimeGlyphBank));
            assert_eq!(plan.frames.len(), 1);
            assert_eq!(
                index.for_resource(res).is_empty(),
                name.ends_with(".png"),
                "only engine alias selects BMP"
            );
        }
    }

    #[test]
    fn actual_runtime_silhouettes_do_not_protect_dense_prose() {
        let draw = |gap: usize, damage: bool| {
            let (w, h) = (96usize, 84usize);
            let mut raw = vec![0u8; w * h];
            let mut groups = vec![];
            let mut bank = RuntimeBanks::default();
            for row in 0..8 {
                let mut cells = vec![];
                for col in 0..6 {
                    let id = row * 6 + col;
                    let l = 2 + col * (4 + gap);
                    let t = 3 + row * 10;
                    let mut pts = vec![(0usize, 0usize), (3, 0), (0, 5), (3, 5)];
                    for bit in 0..6 {
                        if id & (1 << bit) != 0 {
                            pts.push((1 + bit % 2, 1 + bit / 2));
                        }
                    }
                    let g = shape(&pts).unwrap();
                    bank.shapes.insert(g);
                    for &(x, y) in &pts {
                        raw[(t + y) * w + l + x] = 1;
                    }
                    if damage && id == 47 {
                        raw[(t + 4) * w + l + 2] = 1;
                    }
                    cells.push(Rect::new(l, t, l + 4, t + 6));
                }
                groups.push((
                    Rect::new(cells[0].left, cells[0].top, cells[5].right, cells[5].bottom),
                    cells,
                ));
            }
            let mut png = vec![];
            let mut e = png::Encoder::new(&mut png, w as u32, h as u32);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(vec![240, 240, 240, 16, 16, 16]);
            e.write_header().unwrap().write_image_data(&raw).unwrap();
            (SourceRaster::from_bytes(png).unwrap(), bank, groups)
        };
        let (src, bank, groups) = draw(1, false);
        assert_eq!(bank.shapes.len(), 48);
        assert!(
            bank.protect_keyboard(&src, &groups).is_empty(),
            "ordinary dense text must not be classified as keyboard"
        );
        let (src, bank, groups) = draw(7, false);
        assert_eq!(
            bank.protect_keyboard(&src, &groups).len(),
            8,
            "actual separated selector rows were lost"
        );
        let (src, bank, groups) = draw(7, true);
        assert!(
            bank.protect_keyboard(&src, &groups).is_empty(),
            "one unexplained glyph cannot complete a 48-shape selector proof"
        );
    }
}
