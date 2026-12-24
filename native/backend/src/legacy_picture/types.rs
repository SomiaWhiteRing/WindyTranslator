//! Internal counterparts of f788 rm_small_text.py, picture/joining.py and
//! picture/background.py NamedTuples. The indexed recognition plate is not
//! an authorization to change a physical original source.
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::ops::{Index, IndexMut};
use std::sync::Arc;

pub(crate) type Rgb = [u8; 3];
pub(crate) type Rgba = [u8; 4];
pub(crate) type Bounds = [i32; 4]; // Python (x, y, right, bottom), half-open.

/// Row-major matrix, matching the dimensional/row-major operations of the
/// original NumPy arrays. `crop` follows the Python slice clipping rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Matrix<T> {
    pub width: usize,
    pub height: usize,
    pub data: Vec<T>,
}
impl<T> Matrix<T> {
    pub fn new(width: usize, height: usize, data: Vec<T>) -> Result<Self> {
        ensure!(
            width
                .checked_mul(height)
                .context("matrix dimensions overflow")?
                == data.len(),
            "legacy matrix shape differs"
        );
        Ok(Self {
            width,
            height,
            data,
        })
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn coords(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        (0..self.height).flat_map(move |y| (0..self.width).map(move |x| (y, x)))
    }
    pub fn row(&self, y: usize) -> &[T] {
        &self.data[y * self.width..(y + 1) * self.width]
    }
    pub fn row_mut(&mut self, y: usize) -> &mut [T] {
        &mut self.data[y * self.width..(y + 1) * self.width]
    }
}
impl<T: Clone> Matrix<T> {
    pub fn filled(width: usize, height: usize, value: T) -> Self {
        Self {
            width,
            height,
            data: vec![value; width * height],
        }
    }
    pub fn crop(&self, b: Bounds) -> Self {
        let [x, y, r, bot] = b;
        let (x, r) = py_slice(x, r, self.width);
        let (y, bot) = py_slice(y, bot, self.height);
        let width = r.saturating_sub(x);
        let height = bot.saturating_sub(y);
        let mut data = Vec::with_capacity(width * height);
        for y in y..bot {
            data.extend_from_slice(&self.row(y)[x..x + width]);
        }
        Self {
            width,
            height,
            data,
        }
    }
    pub fn transpose(&self) -> Self {
        Self {
            width: self.height,
            height: self.width,
            data: (0..self.width)
                .flat_map(|x| (0..self.height).map(move |y| self[(y, x)].clone()))
                .collect(),
        }
    }
}
impl<T> Index<(usize, usize)> for Matrix<T> {
    type Output = T;
    fn index(&self, (y, x): (usize, usize)) -> &T {
        &self.data[y * self.width + x]
    }
}
impl<T> IndexMut<(usize, usize)> for Matrix<T> {
    fn index_mut(&mut self, (y, x): (usize, usize)) -> &mut T {
        &mut self.data[y * self.width + x]
    }
}
pub(crate) fn py_slice(start: i32, end: i32, len: usize) -> (usize, usize) {
    let f = |i: i32| {
        (if i < 0 {
            len as i64 + i64::from(i)
        } else {
            i64::from(i)
        })
        .clamp(0, len as i64) as usize
    };
    let a = f(start);
    let b = f(end);
    (a, b.max(a))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Mode {
    P,
    Rgb,
    L,
    Rgba,
    Other,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Transparency {
    None,
    Index(u8),
    Bytes(Vec<u8>),
    RgbKey([u16; 3]),
    GrayKey(u16),
}
/// Pixel decoder output before the original `_indexed` operation. The
/// `rgba` member is the result of original image conversion to RGBA; for P
/// the original index matrix and RGB palette are used instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DecodedBitmap {
    pub mode: Mode,
    pub rgba: Matrix<Rgba>,
    pub indices: Option<Matrix<u8>>,
    pub palette: Vec<Rgb>,
    pub transparency: Transparency,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Raster {
    pub pixels: Matrix<u8>,
    pub palette: Vec<Rgb>,
    pub scale: u8,
    pub transparency: Transparency,
    pub source_mode: Mode,
}

/// rm_small_text.Variant. Preserve the original ordered alternatives and the
/// original measured metrics, including when joining changes only spelling.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Variant {
    pub face: u8,
    #[serde(rename = "char")]
    pub ch: char,
    pub bearing: i32,
    pub advance: i32,
    pub bold: bool,
    pub cropped_bottom: Vec<u8>,
    pub missing_column: i32,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Shape {
    pub height: usize,
    /// Original little-endian `<u2` column byte string, not numeric ordering.
    pub columns: Vec<u8>,
    pub variants: Vec<Variant>,
    pub area: usize,
    pub anchor: bool,
    pub clipped: bool,
}
impl Shape {
    pub fn column_values(&self) -> impl Iterator<Item = u16> + '_ {
        self.columns
            .chunks_exact(2)
            .map(|v| u16::from_le_bytes([v[0], v[1]]))
    }
    pub fn mask(&self) -> Matrix<bool> {
        let cols = self.column_values().collect::<Vec<_>>();
        let width = cols.len();
        Matrix {
            width,
            height: self.height,
            data: (0..self.height)
                .flat_map(|y| cols.iter().map(move |&v| v & (1u16 << y) != 0))
                .collect(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Hit {
    pub left: i32,
    pub right: i32,
    pub shape: Arc<Shape>,
}
/// Python dictionary iteration in `locate`/`joining.lines` is insertion
/// ordered; each baseline contains the equivalent set of actual Hit tuples.
pub(crate) type Rows = IndexMap<(i32, usize), Vec<Hit>>;
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Letter {
    pub hit: Hit,
    pub variant: Variant,
    pub dy: i32,
}
impl Letter {
    pub fn origin(&self) -> i32 {
        self.hit.left - self.variant.bearing
    }
    pub fn end(&self) -> i32 {
        self.origin() + self.variant.advance
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Line {
    pub top: i32,
    pub size: usize,
    pub letters: Vec<Letter>,
    pub column_end: Option<i32>,
    pub column_start: i32,
    pub strip: bool,
}
impl Line {
    pub fn text(&self) -> String {
        self.letters.iter().map(|c| c.variant.ch).collect()
    }
    pub fn bounds(&self) -> Option<Bounds> {
        let bottom = self.top
            + self
                .letters
                .iter()
                .map(|c| c.hit.shape.height as i32 + c.dy)
                .max()?;
        Some([
            self.letters.first()?.hit.left,
            self.top,
            self.letters.last()?.hit.right,
            bottom,
        ])
    }
}
/// f788 background.Plate. Original indexed physical values, old complete
/// proposal semantics. Later source and writer verification are separate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Plate {
    pub pixels: Matrix<u8>,
    pub shade: Option<u8>,
    pub shadow: Matrix<bool>,
    pub outline: usize,
    pub protected: Vec<(usize, usize)>,
    pub source_only: bool,
    pub sampled_repeat: bool,
    pub inner_shadow: Option<u8>,
}
impl Plate {
    pub fn new(
        pixels: Matrix<u8>,
        shade: Option<u8>,
        shadow: Matrix<bool>,
        outline: usize,
    ) -> Self {
        Self {
            pixels,
            shade,
            shadow,
            outline,
            protected: vec![],
            source_only: false,
            sampled_repeat: false,
            inner_shadow: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProvedRow {
    pub line: Line,
    pub bounds: Bounds,
    pub ink: Matrix<bool>,
    pub plate: Plate,
}
#[derive(Debug, Clone, Default)]
pub(crate) struct SystemTables {
    pub atlases: Vec<Vec<Matrix<Rgb>>>,
    pub windows: Vec<Matrix<Rgb>>,
}
