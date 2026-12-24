//! Shared, new-version data contracts for the picture migration.
//! Coordinates in detection are scan-local; FrameTransform is the only route to original pixels.
//! Candidate observations are not translation fields or permission to write.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub type Rgba = [u8; 4];
pub(crate) const MAX_SOURCE_PIXELS: usize = 64 * 1024 * 1024;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord, Default,
)]
pub struct Rect {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}
impl Rect {
    pub const fn new(left: usize, top: usize, right: usize, bottom: usize) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
    pub fn width(self) -> usize {
        self.right.saturating_sub(self.left)
    }
    pub fn height(self) -> usize {
        self.bottom.saturating_sub(self.top)
    }
    pub fn area(self) -> Option<usize> {
        self.width().checked_mul(self.height())
    }
    pub fn valid(self) -> bool {
        self.left < self.right && self.top < self.bottom
    }
    pub fn within(self, width: usize, height: usize) -> bool {
        self.valid() && self.right <= width && self.bottom <= height
    }
    pub fn contains(self, x: usize, y: usize) -> bool {
        self.left <= x && x < self.right && self.top <= y && y < self.bottom
    }
    pub fn contains_rect(self, b: Rect) -> bool {
        b.valid()
            && self.left <= b.left
            && self.top <= b.top
            && b.right <= self.right
            && b.bottom <= self.bottom
    }
    pub fn intersect(self, b: Rect) -> Option<Rect> {
        let r = Rect::new(
            self.left.max(b.left),
            self.top.max(b.top),
            self.right.min(b.right),
            self.bottom.min(b.bottom),
        );
        r.valid().then_some(r)
    }
    pub fn union(self, b: Rect) -> Rect {
        Rect::new(
            self.left.min(b.left),
            self.top.min(b.top),
            self.right.max(b.right),
            self.bottom.max(b.bottom),
        )
    }
    pub fn xyxy(self) -> [usize; 4] {
        [self.left, self.top, self.right, self.bottom]
    }
}
impl From<[usize; 4]> for Rect {
    fn from([l, t, r, b]: [usize; 4]) -> Self {
        Self::new(l, t, r, b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PixelColor {
    pub rgba: Rgba,
    pub index: Option<u8>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceFormat {
    Xyz,
    Bmp {
        bits: u16,
        top_down: bool,
        compression: u32,
    },
    Png {
        color_type: u8,
        depth: u8,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIdentity {
    /// Stable, exact path from the resource catalog, with '/' separators and extension.
    pub relative_path: String,
    /// Fingerprint of the immutable original bytes, not a screenshot/translated copy.
    pub fingerprint: String,
    pub format: SourceFormat,
    pub width: usize,
    pub height: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelEdit {
    pub x: usize,
    pub y: usize,
    pub color: PixelColor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameTransform {
    pub origin_x: usize,
    pub origin_y: usize,
    pub scale: usize,
}
impl FrameTransform {
    pub fn original_rect(self, rect: Rect) -> Option<Rect> {
        if !rect.valid() || self.scale == 0 {
            return None;
        }
        Some(Rect::new(
            self.origin_x
                .checked_add(rect.left.checked_mul(self.scale)?)?,
            self.origin_y
                .checked_add(rect.top.checked_mul(self.scale)?)?,
            self.origin_x
                .checked_add(rect.right.checked_mul(self.scale)?)?,
            self.origin_y
                .checked_add(rect.bottom.checked_mul(self.scale)?)?,
        ))
    }
}
#[derive(Debug, Clone)]
pub struct ScanImage {
    pub width: usize,
    pub height: usize,
    /// Real decoded RGBA of this frame (or exact, reversible 2x2 scale).
    pub rgba: Vec<Rgba>,
    /// Exact palette indices (native if native_indexed; otherwise an exact local palette).
    pub indices: Option<Vec<u8>>,
    pub palette: Vec<Rgba>,
    pub native_indexed: bool,
    pub transform: FrameTransform,
}
impl ScanImage {
    pub fn new(
        width: usize,
        height: usize,
        rgba: Vec<Rgba>,
        indices: Option<Vec<u8>>,
        palette: Vec<Rgba>,
        native_indexed: bool,
        transform: FrameTransform,
    ) -> Result<Self> {
        let n = width.checked_mul(height).context("图像尺寸溢出")?;
        ensure!(
            width > 0 && height > 0 && rgba.len() == n,
            "图像像素数不匹配"
        );
        ensure!(
            transform.scale > 0 && palette.len() <= 256,
            "图像坐标或调色板无效"
        );
        if let Some(ix) = &indices {
            ensure!(ix.len() == n, "索引像素数不匹配");
            for (i, v) in ix.iter().enumerate() {
                ensure!(
                    palette.get(*v as usize) == Some(&rgba[i]),
                    "索引与真实RGBA不一致"
                );
            }
        } else {
            ensure!(!native_indexed, "原生索引图缺索引");
        }
        Ok(Self {
            width,
            height,
            rgba,
            indices,
            palette,
            native_indexed,
            transform,
        })
    }
    pub fn pixel(&self, x: usize, y: usize) -> Option<PixelColor> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = y * self.width + x;
        Some(PixelColor {
            rgba: self.rgba[i],
            index: if self.native_indexed {
                self.indices.as_ref().map(|p| p[i])
            } else {
                None
            },
        })
    }
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Grid {
    pub columns: usize,
    pub rows: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameSpec {
    pub rect: Rect,
    pub grid: Option<Grid>,
    pub number: Option<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameUse {
    pub resource: String,
    pub columns: i64,
    pub rows: i64,
    pub number: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoleKind {
    TranslationCandidate,
    RuntimeGlyphBank,
    RuntimeNumberBank,
    ProgramCell,
    Decoration,
    Unreferenced,
    Unknown,
    UnsupportedFrame,
    AmbiguousResource,
    UserProtected,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleEvidence {
    pub kind: RoleKind,
    pub rect: Option<Rect>,
    pub mask: Option<PixelMask>,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPlan {
    pub identity: SourceIdentity,
    pub frames: Vec<FrameSpec>,
    pub roles: Vec<RoleEvidence>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelPattern {
    pub source: String,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<Rgba>,
    pub scale: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleSlot {
    pub source: String,
    pub slot: u8,
    pub samples: Vec<Rgba>,
    pub rgb565: Vec<Rgba>,
    pub shadow: Option<Rgba>,
}
#[derive(Debug, Clone, Default)]
pub struct SystemTables {
    pub windows: Vec<PixelPattern>,
    pub styles: Vec<StyleSlot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum VariantKind {
    Exact,
    Compressed,
    Bold,
    Cropped,
    Composed,
    DigitCompact,
    /// User-selected glyph with independently observed subset of its real template.
    ManualObserved,
    /// Exact surviving two-layer imprint of a clipped first glyph.
    InitialImprint,
    /// A same-grid single glyph independently witnessed by its fully visible donor.
    GridObserved,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GlyphVariant {
    pub face: u8,
    pub ch: char,
    pub bearing: i16,
    pub advance: i16,
    pub bold: bool,
    pub cropped_bottom: Vec<u8>,
    pub missing_column: i16,
    pub kind: VariantKind,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphShape {
    pub height: u8,
    pub columns: Vec<u16>,
    pub variants: Vec<GlyphVariant>,
    pub area: usize,
    pub anchor: bool,
    pub clipped: bool,
}
impl GlyphShape {
    pub fn width(&self) -> usize {
        self.columns.len()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PlaneKind {
    Index(u8),
    Brightness,
    Channel(u8),
    ColdWarm,
    Edge,
    Gradient,
    Composite,
    Other,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphHit {
    /// Physical glyph slot top; an empty part of this slot may be outside the frame.
    pub top: i32,
    pub left: usize,
    pub right: usize,
    pub shape: Arc<GlyphShape>,
    pub planes: Vec<PlaneKind>,
    /// Grouping baseline and nominal line height; raised dakuten can be a taller glyph.
    pub baseline: i32,
    pub line_size: u8,
}
impl GlyphHit {
    pub fn rect(&self) -> Rect {
        Rect::new(
            self.left,
            self.top.max(0) as usize,
            self.right,
            self.top.saturating_add(i32::from(self.shape.height)).max(0) as usize,
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letter {
    pub hit: GlyphHit,
    pub variant: Option<GlyphVariant>,
    pub dy: i32,
    /// True for competing real readings even if one provisional shape was selected.
    pub unresolved: bool,
}
impl Letter {
    pub fn origin(&self) -> i32 {
        self.hit.left as i32 - self.variant.as_ref().map_or(0, |v| i32::from(v.bearing))
    }
    pub fn end(&self) -> i32 {
        self.variant.as_ref().map_or(self.hit.right as i32, |v| {
            self.origin() + i32::from(v.advance)
        })
    }
    pub fn ch(&self) -> Option<char> {
        self.variant.as_ref().map(|v| v.ch)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub top: i32,
    pub size: u8,
    pub letters: Vec<Letter>,
    pub column_end: Option<usize>,
    pub column_start: usize,
    pub strip: bool,
    pub unread: Vec<Rect>,
}
impl Line {
    pub fn text(&self) -> String {
        self.letters
            .iter()
            .map(|v| v.ch().unwrap_or('\u{fffd}'))
            .collect()
    }
    pub fn confirmed_text(&self) -> Option<String> {
        if self.letters.is_empty()
            || !self.unread.is_empty()
            || self
                .letters
                .iter()
                .any(|l| l.unresolved || l.variant.is_none())
        {
            None
        } else {
            Some(self.text())
        }
    }
    pub fn rect(&self) -> Option<Rect> {
        self.letters
            .iter()
            .map(|l| l.hit.rect())
            .reduce(Rect::union)
    }
}

/// Dense 0/1 mask, row-major, local to the half-open scan rectangle.
/// When published, use FrameTransform to map to original pixels, not to redefine the evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PixelMask {
    pub rect: Rect,
    #[serde(serialize_with = "packed_mask::serialize")]
    pub bits: Vec<u8>,
}
impl<'de> Deserialize<'de> for PixelMask {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            rect: Rect,
            #[serde(deserialize_with = "packed_mask::deserialize")]
            bits: Vec<u8>,
        }
        let w = Wire::deserialize(d)?;
        Self::new(w.rect, w.bits).map_err(serde::de::Error::custom)
    }
}
impl PixelMask {
    pub fn new(rect: Rect, bits: Vec<u8>) -> Result<Self> {
        ensure!(
            rect.valid()
                && bits.len() <= MAX_SOURCE_PIXELS
                && rect.area() == Some(bits.len())
                && bits.iter().all(|&v| v <= 1),
            "无效像素掩模"
        );
        Ok(Self { rect, bits })
    }
    pub fn zeros(rect: Rect) -> Result<Self> {
        Self::new(rect, vec![0; rect.area().context("掩模太大")?])
    }
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.rect.contains(x, y)
            && self
                .rect
                .width()
                .checked_mul(y - self.rect.top)
                .and_then(|i| i.checked_add(x - self.rect.left))
                .and_then(|i| self.bits.get(i))
                .is_some_and(|&v| v == 1)
    }
    pub fn count(&self) -> usize {
        self.bits.iter().map(|&x| x as usize).sum()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaperKind {
    Solid,
    /// Uniform, exactly witnessed raw fully-transparent stored pixels.
    TransparentSolid,
    RowGradient,
    Periodic {
        width: usize,
        height: usize,
    },
    SystemTile,
    Layered,
    SharedWitness,
}
impl PaperKind {
    pub fn uniform(self) -> bool {
        matches!(self, Self::Solid | Self::TransparentSolid)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Witness {
    pub asset: String,
    pub rect: Rect,
    pub purpose: String,
}
/// Independent original exposure in a shared paper surface. Geometry is
/// scan-local and the immutable original file and frame are bound explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWitness {
    pub source: SourceIdentity,
    pub frame: FrameSpec,
    pub transform: FrameTransform,
    pub band: Rect,
    pub visible: PixelMask,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperProof {
    pub rect: Rect,
    /// Every reconstructed original pixel in this rectangle, row-major.
    /// Index is carried only when the original color index can be proved.
    #[serde(with = "packed_colors")]
    pub pixels: Vec<PixelColor>,
    pub kind: PaperKind,
    pub witnesses: Vec<Witness>,
    #[serde(default)]
    pub shared: Vec<PeerWitness>,
    /// Original observed paper, not inferred/painted pixels.
    pub exposed: PixelMask,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerKind {
    Primary,
    Shadow,
    Outline,
    InlineArt,
    /// Only the target grid cell's actually visible source stroke.
    GridObserved,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerProof {
    pub kind: LayerKind,
    pub mask: PixelMask,
    /// Colors only at set mask points, in row-major order.
    #[serde(with = "packed_colors")]
    pub colors: Vec<PixelColor>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridWitness {
    pub donor: Rect,
    pub target: Rect,
    pub donor_ink: PixelMask,
    pub donor_shadow: PixelMask,
    pub donor_paper: PixelColor,
    pub target_paper: PixelColor,
    pub shade: PixelColor,
    pub donor_origin: i32,
    pub donor_baseline: i32,
    pub donor_columns: Vec<u16>,
    pub donor_left: usize,
    pub donor_top: i32,
    pub size: u8,
    pub ch: char,
    pub face: u8,
    pub cells: Vec<Rect>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvedLine {
    pub line: Line,
    pub rect: Rect,
    pub ink: PixelMask,
    pub paper: Option<PaperProof>,
    pub layers: Vec<LayerProof>,
    pub protected: Vec<RoleEvidence>,
    pub issue: Option<String>,
    pub grid: Option<GridWitness>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldKind {
    Fixed,
    Paragraph,
    Horizontal,
    Vertical,
    Banner,
    Label,
    Option,
    Price,
    Input,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldStatus {
    Proposal,
    Confirmed,
    Pending,
    Protected,
    Unreadable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub stage: String,
    pub reason: String,
    pub rect: Option<Rect>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldProposal {
    pub rect: Rect,
    pub lines: Vec<ProvedLine>,
    pub kind: FieldKind,
    pub status: FieldStatus,
    /// Diagnostic visible text; only Confirmed with complete proof may enter formal blocks.
    pub text: String,
    pub issues: Vec<Issue>,
    pub protected: Vec<RoleEvidence>,
}

// The persisted interchange is exact but compact. Holding one serde_json::Value
// object per pixel multiplied memory by tens on historical large projects.
// New-schema evidence never reconstructs old layout caches; vectors in memory
// and every source/hidden-proof validator remain unchanged.
mod packed_mask {
    use super::MAX_SOURCE_PIXELS;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{de::Error, ser::Error as _, Deserialize, Deserializer, Serializer};
    pub(super) fn serialize<S: Serializer>(bits: &[u8], s: S) -> Result<S::Ok, S::Error> {
        let n = u32::try_from(bits.len()).map_err(S::Error::custom)?;
        if bits.len() > MAX_SOURCE_PIXELS || bits.iter().any(|&b| b > 1) {
            return Err(S::Error::custom("nonbinary source mask"));
        }
        let mut out = vec![0; 4 + bits.len().div_ceil(8)];
        out[..4].copy_from_slice(&n.to_le_bytes());
        for (i, &b) in bits.iter().enumerate() {
            out[4 + i / 8] |= b << (i % 8);
        }
        s.serialize_str(&format!("B1:{}", STANDARD.encode(out)))
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        if text.len() > 3 + (4 + MAX_SOURCE_PIXELS.div_ceil(8)).div_ceil(3) * 4 {
            return Err(D::Error::custom("packed source mask too large"));
        }
        let raw = STANDARD
            .decode(
                text.strip_prefix("B1:")
                    .ok_or_else(|| D::Error::custom("unknown mask encoding"))?,
            )
            .map_err(D::Error::custom)?;
        let n = u32::from_le_bytes(
            raw.get(..4)
                .ok_or_else(|| D::Error::custom("missing mask size"))?
                .try_into()
                .unwrap(),
        ) as usize;
        if n > MAX_SOURCE_PIXELS
            || raw.len() != 4 + n.div_ceil(8)
            || (n % 8 != 0 && raw.last().is_some_and(|v| *v >> (n % 8) != 0))
        {
            return Err(D::Error::custom("packed mask size or padding differs"));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(n).map_err(D::Error::custom)?;
        out.extend((0..n).map(|i| (raw[4 + i / 8] >> (i % 8)) & 1));
        Ok(out)
    }
}
mod packed_colors {
    use super::PixelColor;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{de::Error, ser::Error as _, Deserialize, Deserializer, Serializer};
    // Individual proof planes are line-local (not full-project or full-game);
    // cap decoded lengths to prevent a small hostile run from consuming RAM.
    const MAX_COLORS: usize = 16_777_216;
    fn pixel(c: PixelColor) -> [u8; 6] {
        let [r, g, b, a] = c.rgba;
        [
            r,
            g,
            b,
            a,
            u8::from(c.index.is_some()),
            c.index.unwrap_or(0),
        ]
    }
    fn decode(raw: &[u8]) -> Option<PixelColor> {
        let &[r, g, b, a, kind, i] = raw else {
            return None;
        };
        let index = match (kind, i) {
            (0, 0) => None,
            (1, i) => Some(i),
            _ => return None,
        };
        Some(PixelColor {
            rgba: [r, g, b, a],
            index,
        })
    }
    pub(super) fn serialize<S: Serializer>(colors: &[PixelColor], s: S) -> Result<S::Ok, S::Error> {
        if colors.len() > MAX_COLORS {
            return Err(S::Error::custom("source proof plane too large"));
        }
        let mut runs = Vec::new();
        let mut i = 0;
        while i < colors.len() {
            let c = colors[i];
            let start = i;
            i += 1;
            while i < colors.len() && colors[i] == c {
                i += 1;
            }
            runs.extend_from_slice(&((i - start) as u32).to_le_bytes());
            runs.extend_from_slice(&pixel(c));
        }
        if runs.len() < colors.len() * 6 {
            s.serialize_str(&format!("C1:{}", STANDARD.encode(runs)))
        } else {
            let mut bytes = Vec::with_capacity(colors.len() * 6);
            for &c in colors {
                bytes.extend_from_slice(&pixel(c));
            }
            s.serialize_str(&format!("C0:{}", STANDARD.encode(bytes)))
        }
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<PixelColor>, D::Error> {
        let text = String::deserialize(d)?;
        let (tag, body) = text
            .split_once(':')
            .ok_or_else(|| D::Error::custom("unknown source color encoding"))?;
        let limit = match tag {
            "C0" => MAX_COLORS * 6,
            "C1" => MAX_COLORS * 10,
            _ => return Err(D::Error::custom("unknown source color encoding")),
        };
        if body.len() > limit.div_ceil(3) * 4 {
            return Err(D::Error::custom("encoded source color plane too large"));
        }
        let raw = STANDARD.decode(body).map_err(D::Error::custom)?;
        let mut out = Vec::new();
        match tag {
            "C0" => {
                if raw.len() % 6 != 0 || raw.len() / 6 > MAX_COLORS {
                    return Err(D::Error::custom("source color plane size"));
                }
                out.try_reserve_exact(raw.len() / 6)
                    .map_err(D::Error::custom)?;
                for bytes in raw.chunks_exact(6) {
                    out.push(
                        decode(bytes)
                            .ok_or_else(|| D::Error::custom("invalid native color index"))?,
                    );
                }
            }
            "C1" => {
                if raw.len() % 10 != 0 {
                    return Err(D::Error::custom("incomplete source color run"));
                }
                let total = raw
                    .chunks_exact(10)
                    .try_fold(0usize, |n, bytes| {
                        let count = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
                        if count == 0 || decode(&bytes[4..]).is_none() {
                            None
                        } else {
                            n.checked_add(count).filter(|&n| n <= MAX_COLORS)
                        }
                    })
                    .ok_or_else(|| D::Error::custom("invalid or oversized source color runs"))?;
                out.try_reserve_exact(total).map_err(D::Error::custom)?;
                for bytes in raw.chunks_exact(10) {
                    let count = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
                    out.resize(out.len() + count, decode(&bytes[4..]).unwrap());
                }
            }
            _ => return Err(D::Error::custom("unknown source color encoding")),
        }
        Ok(out)
    }
}

#[cfg(test)]
mod packing_tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    #[test]
    fn compact_source_vectors_preserve_all_actual_color_indices_and_mask_bits() {
        let r = Rect::new(5, 7, 1005, 12);
        let a = PixelColor {
            rgba: [18, 43, 87, 255],
            index: Some(0),
        };
        let alias = PixelColor {
            rgba: a.rgba,
            index: Some(3),
        };
        let transparent = PixelColor {
            rgba: [18, 43, 87, 0],
            index: None,
        };
        let bits: Vec<u8> = (0..5000).map(|i| u8::from(i % 7 == 0)).collect();
        let p = PaperProof {
            rect: r,
            pixels: (0..5000)
                .map(|i| {
                    if i < 4998 {
                        a
                    } else if i == 4998 {
                        alias
                    } else {
                        transparent
                    }
                })
                .collect(),
            kind: PaperKind::Solid,
            witnesses: vec![],
            shared: vec![],
            exposed: PixelMask::new(r, bits).unwrap(),
        };
        let json = serde_json::to_value(&p).unwrap();
        assert!(json["pixels"].as_str().unwrap().starts_with("C1:"));
        assert!(json["pixels"].as_str().unwrap().len() < 100);
        assert!(serde_json::to_string(&json).unwrap().len() < 1600);
        assert_eq!(
            serde_json::from_value::<PaperProof>(json.clone()).unwrap(),
            p
        );
        let mut bad = json.clone();
        let mut run = u32::MAX.to_le_bytes().to_vec();
        run.extend_from_slice(&[1, 2, 3, 255, 1, 0]);
        bad["pixels"] = format!("C1:{}", STANDARD.encode(run)).into();
        assert!(serde_json::from_value::<PaperProof>(bad).is_err());
        let mut wrong = json.clone();
        wrong["exposed"]["bits"] = format!("B1:{}", STANDARD.encode(0u32.to_le_bytes())).into();
        assert!(serde_json::from_value::<PaperProof>(wrong).is_err());
        let mut wrong = json.clone();
        let mut scant = 4999u32.to_le_bytes().to_vec();
        scant.resize(4 + 4999usize.div_ceil(8), 0);
        wrong["exposed"]["bits"] = format!("B1:{}", STANDARD.encode(scant)).into();
        assert!(serde_json::from_value::<PaperProof>(wrong).is_err());
        let mut raw = 9u32.to_le_bytes().to_vec();
        raw.extend_from_slice(&[0, 0b10000000]);
        let mut bad = json.clone();
        bad["exposed"]["bits"] = format!("B1:{}", STANDARD.encode(raw)).into();
        assert!(serde_json::from_value::<PaperProof>(bad).is_err());
        let layer = LayerProof {
            kind: LayerKind::Primary,
            mask: PixelMask::new(Rect::new(0, 0, 3, 1), vec![1, 1, 1]).unwrap(),
            colors: vec![a, alias, transparent],
        };
        let encoded = serde_json::to_value(&layer).unwrap();
        assert!(encoded["colors"].as_str().unwrap().starts_with("C0:"));
        assert_eq!(
            serde_json::from_value::<LayerProof>(encoded).unwrap(),
            layer
        );
    }
}
