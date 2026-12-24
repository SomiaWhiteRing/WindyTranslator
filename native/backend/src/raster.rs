//! Actual source raster preview and original complete Kai glyph measurements.
use crate::{project::*, storage::*};
use anyhow::{ensure, Context, Result};
use blake2::{
    digest::{consts::U32, Digest},
    Blake2b,
};
use image::RgbaImage;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
pub fn fingerprint(data: &[u8]) -> String {
    format!("{:x}", Blake2b::<U32>::digest(data))
}
pub fn graphic(p: &Paths, name: &str) -> Result<PathBuf> {
    if name.contains('/') || name.contains('\\') {
        child(&p.game, name)
    } else {
        child(&p.game.join("Picture"), name)
    }
}
pub fn path(p: &Project, name: &str, game: bool) -> Result<PathBuf> {
    let source = child(&p.paths.pictures.join("original"), name)?;
    if !game && source.is_file() {
        crate::legacy_picture::runtime::owned(&p.paths.pictures.join("original"), &source)?;
        return Ok(source);
    }
    let actual = graphic(&p.paths, p.album.names[name].as_str().unwrap_or(name))?;
    if actual.is_file() {
        crate::legacy_picture::runtime::owned(&p.paths.game, &actual)?;
    }
    Ok(actual)
}
/// Actual raw picture preview through the same original decoder (no
/// source edits, palette guesses, or target paint path).
pub struct Raster {
    pub image: RgbaImage,
}
impl Raster {
    pub fn read(file: &Path) -> Result<Self> {
        let im = crate::legacy_picture::decode::load_image(&fs::read(file)?)?;
        let rgba = im.rgba.data.iter().flatten().copied().collect();
        let image = RgbaImage::from_raw(im.rgba.width as u32, im.rgba.height as u32, rgba)
            .context("无效原始图片尺寸")?;
        Ok(Self { image })
    }
}
pub fn strip_colors(v: &str) -> String {
    static COLORS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\\C\[(?:1?[0-9]|#[a-f0-9]{6})\]").unwrap()
    });
    COLORS.replace_all(v, "").replace("\\\\", "\\")
}
pub fn num(v: &Value) -> i32 {
    v.as_i64().unwrap_or_default() as i32
}
pub fn rect(r: &Value, setting: &Value) -> [i32; 4] {
    let b = setting
        .get("bounds")
        .unwrap_or(&crate::legacy_picture::layout::default_placement(r)["bounds"]);
    [0, 1, 2, 3].map(|i| num(&b[i]))
}
pub struct Glyphs {
    player: PathBuf,
    game: PathBuf,
    encoding: String,
    lang: String,
    legacy_items: crate::legacy_picture::target_glyph::GlyphTable,
    legacy_asked: BTreeSet<crate::legacy_picture::target_glyph::GlyphKey>,
    legacy_context: BTreeMap<PathBuf, Option<String>>,
}
impl Glyphs {
    pub fn new(p: &Paths, modules: &Path, encoding: &str, lang: &str) -> Self {
        Self {
            player: modules.join("EasyRPG/Player.exe"),
            game: p.game.clone(),
            encoding: encoding.into(),
            lang: lang.into(),
            legacy_items: Default::default(),
            legacy_asked: BTreeSet::new(),
            legacy_context: BTreeMap::new(),
        }
    }
    pub(crate) fn modules(&self) -> Result<&Path> {
        self.player
            .parent()
            .and_then(Path::parent)
            .context("Missing target Kai modules")
    }
    pub(crate) fn legacy_provider_context(&self) -> Result<BTreeMap<PathBuf, Option<String>>> {
        let mut result = BTreeMap::new();
        ensure!(
            self.player
                .canonicalize()?
                .starts_with(self.modules()?.canonicalize()?),
            "Target Kai provider outside actual modules"
        );
        for path in [
            self.player.clone(),
            self.game.join("RPG_RT.ldb"),
            self.game.join("RPG_RT.ini"),
            self.game.join("language/default/meta.ini"),
        ] {
            let hash = if path.try_exists()? {
                if path != self.player {
                    ensure!(
                        path.canonicalize()?.starts_with(self.game.canonicalize()?),
                        "Actual target font configuration outside project"
                    );
                }
                Some(fingerprint(&fs::read(&path)?))
            } else {
                None
            };
            result.insert(path, hash);
        }
        Ok(result)
    }
    pub(crate) fn invalidate_legacy(&mut self) {
        self.legacy_items.clear();
        self.legacy_asked.clear();
        self.legacy_context.clear();
    }
    pub(crate) fn legacy_table<'a>(
        &mut self,
        regions: impl IntoIterator<Item = (&'a Value, &'a str)>,
    ) -> Result<&crate::legacy_picture::target_glyph::GlyphTable> {
        let keys = crate::legacy_picture::render_helpers::render_characters(regions)?;
        if keys.is_empty() {
            return Ok(&self.legacy_items);
        }
        let before = self.legacy_provider_context()?;
        if before != self.legacy_context {
            self.invalidate_legacy();
            self.legacy_context = before.clone();
        }
        let missing = keys
            .difference(&self.legacy_asked)
            .copied()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            let got = crate::legacy_picture::target_glyph::query_picture_glyphs(
                &self.player,
                &self.game,
                &self.encoding,
                Some(&self.lang),
                missing.iter().copied(),
            )?;
            ensure!(
                self.legacy_provider_context()? == before,
                "Actual target Kai provider changed during glyph measurement"
            );
            self.legacy_items.extend(got);
            self.legacy_asked.extend(missing);
        }
        Ok(&self.legacy_items)
    }
}
