//! Immutable native source coordinates and pixel identity for the independent writer gate.
//! Recognition uses the original f788 types in types.rs, not these physical IO types.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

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
