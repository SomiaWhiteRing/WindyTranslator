//! Direct transcription of render.py::_IndexedCanvas's measured palette and
//! original-cell state. This returns the old renderer's exact plan only. The
//! independent native encoder/role proof decides if that plan is writable.
use super::{layout, types::*};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtPoint<T> {
    pub x: i32,
    pub y: i32,
    pub value: T,
    pub owner: String,
    pub number: usize,
    pub source_x: usize,
    pub source_y: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IndexedPlan {
    pub pixels: Matrix<u8>,
    pub colors: Vec<Rgb>,
    pub expanded: IndexMap<String, Bounds>,
    /// Audit sidecar: original measured sprite colors at the old plan positions.
    pub art_checks: Vec<ArtPoint<u8>>,
    pub painted_owners: BTreeSet<String>,
}
#[derive(Debug)]
pub(crate) struct IndexedCanvas {
    pub pixels: Matrix<u8>,
    pub scale: usize,
    pub original_cells: Matrix<u8>,
    pub canvas: Matrix<u8>,
    pub colors: Vec<Rgb>,
    pub used: BTreeSet<u8>,
    pub reserved: BTreeSet<u8>,
    lookup: BTreeMap<Rgb, u8>,
    available: Vec<u8>,
    pub can_fit: bool,
    pub painted: Option<Matrix<u8>>,
    pub expanded: IndexMap<String, Bounds>,
    pub art_checks: Vec<ArtPoint<u8>>, // logical old renderer positions
    pub painted_owners: BTreeSet<String>,
    ink_indices: Option<BTreeSet<u8>>,
}
impl IndexedCanvas {
    // render.py:645–676. Only the old exact indexed projection enters.
    pub(crate) fn new(
        indexed: &Raster,
        original: &DecodedBitmap,
        regions: &[&Value],
        fit_width: bool,
        coverage: Option<Matrix<u8>>,
    ) -> Result<Self> {
        ensure!(
            indexed.scale == 1,
            "Original renderer receives the full indexed source, not reader-scale pixels"
        );
        let first = regions
            .first()
            .context("Original renderer requires field measurements")?;
        let scale = first["scale"].as_u64().unwrap_or(1) as usize;
        ensure!(scale > 0, "Invalid original scale");
        let pixels = indexed.pixels.clone();
        let mut original_cells = Matrix::filled(
            pixels.width.div_ceil(scale),
            pixels.height.div_ceil(scale),
            0,
        );
        for y in 0..original_cells.height {
            for x in 0..original_cells.width {
                original_cells[(y, x)] = pixels[(y * scale, x * scale)];
            }
        }
        let colors = indexed.palette.clone();
        let used = pixels.data.iter().copied().collect::<BTreeSet<_>>();
        let mut reserved = BTreeSet::from([0]);
        match &indexed.transparency {
            Transparency::Index(i) => {
                reserved.insert(*i);
            }
            Transparency::Bytes(v) => reserved.extend(
                v.iter()
                    .enumerate()
                    .filter_map(|(i, &a)| (a != 255).then_some(i as u8)),
            ),
            _ => {}
        }
        // Original dict last wins on RGB aliases but excludes reserved IDs.
        let lookup = colors
            .iter()
            .enumerate()
            .filter(|(i, _)| !reserved.contains(&(*i as u8)))
            .map(|(i, &rgb)| (rgb, i as u8))
            .collect();
        let available = (1..=255u8)
            .rev()
            .filter(|i| !used.contains(i) && !reserved.contains(i))
            .collect();
        let can_fit = if fit_width {
            layout::is_fitted_strip(
                (original.rgba.width, original.rgba.height),
                &regions.iter().map(|r| (*r).clone()).collect::<Vec<_>>(),
            )?
        } else {
            false
        };
        let painted = coverage.or_else(|| {
            (regions.len() > 1)
                .then(|| Matrix::filled(original_cells.width, original_cells.height, 0))
        });
        Ok(Self {
            pixels,
            scale,
            canvas: original_cells.clone(),
            original_cells,
            colors,
            used,
            reserved,
            lookup,
            available,
            can_fit,
            painted,
            expanded: IndexMap::new(),
            ink_indices: None,
            art_checks: vec![],
            painted_owners: BTreeSet::new(),
        })
    }
    // render.py:721. Lowest genuinely unused index, preserving Python's
    // duplicate-RGB last-entry lookup and removal of overwritten lookup only.
    pub(crate) fn available_is_empty(&self) -> bool {
        self.available.is_empty()
    }
    pub(crate) fn palette_index(&mut self, color: Rgb) -> Option<u8> {
        if let Some(&i) = self.lookup.get(&color) {
            if let Some(j) = self.available.iter().position(|&v| v == i) {
                self.available.remove(j);
            }
            return Some(i);
        }
        let i = self.available.pop()?;
        let n = i as usize;
        if let Some(&old) = self.colors.get(n) {
            if self.lookup.get(&old) == Some(&i) {
                self.lookup.remove(&old);
            }
        }
        if self.colors.len() <= n {
            self.colors.resize(n + 1, [0; 3]);
        }
        self.colors[n] = color;
        self.lookup.insert(color, i);
        Some(i)
    }
    // render.py:739. The original nearest fallback does not read arbitrary
    // palette entries: only real, measured, used nonreserved source ink.
    pub(crate) fn nearest_source_ink(
        &mut self,
        color: Rgb,
        regions: &[&Value],
    ) -> Result<Option<u8>> {
        if self.ink_indices.is_none() {
            let mut used = BTreeSet::new();
            for r in regions {
                used.extend(
                    layout::unpack_pixels(&r["ink_palette"])?
                        .into_iter()
                        .filter(|i| self.used.contains(i) && !self.reserved.contains(i)),
                );
            }
            self.ink_indices = Some(used);
        }
        let mut matches = BTreeMap::<u8, Vec<u8>>::new();
        for &i in self.ink_indices.as_ref().unwrap() {
            let o = self.colors[i as usize];
            let d = color
                .iter()
                .zip(o)
                .map(|(&a, b)| a.abs_diff(b))
                .max()
                .unwrap();
            if d <= 6 {
                matches.entry(d).or_default().push(i);
            }
        }
        Ok(matches
            .first_key_value()
            .and_then(|(_, v)| (v.len() == 1).then_some(v[0])))
    }
    // render.py:678–715: restore actual preserved pixels, then expand only
    // changed native cells (a non-fitting 2x source can retain edge pixels).
    // The renderer's plan remains purely numeric; original bytes are never
    // encoded by the old PIL whole-image conversion here.
    pub(crate) fn finish(mut self, regions: &[&Value]) -> Result<IndexedPlan> {
        for r in regions {
            if let Some(points) = r.get("preserved_pixels").and_then(Value::as_array) {
                let x = r["x"].as_i64().context("Original preserved x")?;
                let y = r["y"].as_i64().context("Original preserved y")?;
                for p in points {
                    let dx = p[0].as_i64().context("Original preserved dx")?;
                    let dy = p[1].as_i64().context("Original preserved dy")?;
                    let px = usize::try_from(x + dx)?;
                    let py = usize::try_from(y + dy)?;
                    ensure!(
                        px < self.canvas.width
                            && py < self.canvas.height
                            && px < self.original_cells.width
                            && py < self.original_cells.height,
                        "Original preserved pixel outside cells"
                    );
                    self.canvas[(py, px)] = self.original_cells[(py, px)];
                }
            }
        }
        let pixels = if self.scale == 2 && !self.can_fit {
            ensure!(
                self.canvas.width == self.original_cells.width
                    && self.canvas.height == self.original_cells.height,
                "Original nonfitted canvas changed dimensions"
            );
            let mut out = self.pixels.clone();
            for p in out.coords().collect::<Vec<_>>() {
                let q = (p.0 / 2, p.1 / 2);
                if self.canvas[q] != self.pixels[(q.0 * 2, q.1 * 2)] {
                    out[p] = self.canvas[q];
                }
            }
            out
        } else {
            let mut out = Matrix::filled(
                self.canvas.width * self.scale,
                self.canvas.height * self.scale,
                0,
            );
            for y in 0..out.height {
                for x in 0..out.width {
                    out[(y, x)] = self.canvas[(y / self.scale, x / self.scale)];
                }
            }
            out
        };
        let mut art_checks = vec![];
        for a in self.art_checks {
            for dy in 0..self.scale {
                for dx in 0..self.scale {
                    let x = a.x * self.scale as i32 + dx as i32;
                    let y = a.y * self.scale as i32 + dy as i32;
                    art_checks.push(ArtPoint {
                        x,
                        y,
                        value: a.value,
                        owner: a.owner.clone(),
                        number: a.number,
                        source_x: a.source_x * self.scale + dx,
                        source_y: a.source_y * self.scale + dy,
                    });
                }
            }
        }
        Ok(IndexedPlan {
            pixels,
            colors: self.colors,
            expanded: self.expanded,
            art_checks,
            painted_owners: self.painted_owners,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> (DecodedBitmap, Raster) {
        let pix = Matrix::new(5, 3, vec![1, 1, 2, 2, 3, 1, 1, 2, 2, 3, 4, 4, 3, 3, 3]).unwrap();
        let palette = vec![
            [9; 3], [10; 3], [20; 3], [10; 3], [40; 3], [55; 3], [55; 3], [67; 3],
        ];
        let rgba = Matrix {
            width: pix.width,
            height: pix.height,
            data: pix
                .data
                .iter()
                .map(|&i| {
                    let c = palette[i as usize];
                    [c[0], c[1], c[2], 255]
                })
                .collect(),
        };
        (
            DecodedBitmap {
                mode: Mode::P,
                rgba,
                indices: Some(pix.clone()),
                palette: palette.clone(),
                transparency: Transparency::Index(4),
            },
            Raster {
                pixels: pix,
                palette,
                scale: 1,
                transparency: Transparency::Index(4),
                source_mode: Mode::P,
            },
        )
    }
    #[test]
    fn original_palette_order_and_partial_scale_cells() {
        let (im, r) = fixture();
        let row = json!({"x":0,"y":0,"scale":2,"preserved_pixels":[[0,0]],"ink_palette":super::super::region::pack_pixels(&[0,1,3,4])});
        let mut c = IndexedCanvas::new(&r, &im, &[&row], false, None).unwrap();
        assert_eq!(c.reserved, BTreeSet::from([0, 4]));
        assert_eq!(c.palette_index([10; 3]), Some(3));
        assert_eq!(c.nearest_source_ink([11; 3], &[&row]).unwrap(), None);
        assert_eq!(c.palette_index([91; 3]), Some(5));
        assert_eq!(c.palette_index([55; 3]), Some(6));
        assert_eq!(c.palette_index([92; 3]), Some(7));
        assert_eq!(c.palette_index([93; 3]), Some(8));
        c.canvas[(0, 0)] = 8;
        c.canvas[(0, 1)] = 5;
        let plan = c.finish(&[&row]).unwrap();
        assert_eq!(
            plan.pixels.data,
            vec![1, 1, 5, 5, 3, 1, 1, 5, 5, 3, 4, 4, 3, 3, 3]
        );
        assert_eq!(
            plan.colors,
            vec![[9; 3], [10; 3], [20; 3], [10; 3], [40; 3], [91; 3], [55; 3], [92; 3], [93; 3]]
        );
    }
}
