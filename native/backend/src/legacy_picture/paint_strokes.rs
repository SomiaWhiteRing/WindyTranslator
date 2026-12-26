//! Original render.py::_begin_paint through _finish_paint. This consumes the
//! original computed layout, target glyph tuple and palette selection. It
//! does not determine recognition, regroup source fields or authorize writes.
use super::paint_error::{PaintError, PaletteCapacityError};
use super::{
    background::rims,
    bitmap::cast_shadow,
    indexed_canvas::{ArtPoint, IndexedCanvas},
    layout::{self, StyledLines},
    render_helpers::{glyph_bounds, glyph_key, AlignedRow},
    style::glyph_pixels,
    target_glyph::GlyphTable,
    types::*,
};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::BTreeMap;
pub(crate) struct StrokeLayout<'a> {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub clip_top: i32,
    pub pitch: i32,
    pub line_count: usize,
    pub source_line_count: usize,
    pub source_width: usize,
    pub source_baselines: Option<&'a [i32]>,
    pub widths: &'a [Vec<i32>],
    pub rows: &'a [AlignedRow],
    pub same_letters: bool,
    pub right_aligned: bool,
    pub visible_width: bool,
    pub baseline_shift: i32,
    pub rim: usize,
    pub outline_count: usize,
    pub shadow_space: Option<Bounds>,
    pub shadow_mask: Option<&'a Matrix<bool>>,
    pub allowed_pixels: Option<&'a Matrix<bool>>,
    pub override_placement: bool,
}
#[derive(Default)]
pub(crate) struct ColorPlan {
    pub automatic_style: bool,
    pub retained_ramps: IndexMap<String, Vec<u8>>,
    pub observed_ids: Vec<u8>,
    pub reuse_palette: bool,
    // Separate exact old keys: source ramp is keyed by (tag,color); observed
    // fallback and nearest source are keyed by the literal RGB.
    pub(crate) near_tag: BTreeMap<(String, Rgb), u8>,
    pub(crate) near: BTreeMap<Rgb, Option<u8>>,
}
struct SourceInk {
    ink: Matrix<bool>,
    shadow: Option<Matrix<bool>>,
    shadow_colors: Option<Matrix<u8>>,
    colors: Matrix<u8>,
}
impl SourceInk {
    fn read(r: &Value, h: usize, w: usize) -> Result<Self> {
        let n = h
            .checked_mul(w)
            .context("Original packed ink extent overflow")?;
        let ink = Matrix::new(w, h, layout::unpack_mask(&r["ink"], Some(n))?)?;
        let shadow = if !r["shadow"].is_null() && r.get("source_shadow").is_some() {
            Some(Matrix::new(
                w,
                h,
                layout::unpack_mask(&r["source_shadow"], Some(n))?,
            )?)
        } else {
            None
        };
        let fill = |m: &Matrix<bool>, v: &Value| -> Result<Matrix<u8>> {
            let src = layout::unpack_pixels(v)?;
            let total = m.data.iter().filter(|&&b| b).count();
            ensure!(
                src.len() == total,
                "Original packed primary/effect color count differs"
            );
            let mut src = src.into_iter();
            Ok(Matrix {
                width: m.width,
                height: m.height,
                data: m
                    .data
                    .iter()
                    .map(|&b| if b { src.next().unwrap() } else { 0 })
                    .collect(),
            })
        };
        let shadow_colors = if r.get("source_shadow_colors").is_some() {
            Some(fill(
                shadow
                    .as_ref()
                    .context("Original effect color has no effect mask")?,
                &r["source_shadow_colors"],
            )?)
        } else {
            None
        };
        let colors = fill(&ink, &r["ink_palette"])?;
        Ok(Self {
            ink,
            shadow,
            shadow_colors,
            colors,
        })
    }
}
struct Painter<'a> {
    region: &'a Value,
    original: &'a StyledLines,
    target: &'a StyledLines,
    glyphs: &'a GlyphTable,
    sprites: &'a IndexMap<char, Matrix<u8>>,
    atlases: &'a [Vec<Matrix<Rgb>>],
    siblings: &'a [&'a Value],
    surface: &'a mut IndexedCanvas,
    l: &'a StrokeLayout<'a>,
    colors: &'a mut ColorPlan,
    touched: Option<Matrix<u8>>,
    prior: Option<Matrix<u8>>,
    check_overlap: bool,
    first_contact: Option<(usize, usize, char, i32, i32)>,
    source: Option<SourceInk>,
}
// NumPy permits a negative row/column index in the original sprite path.
// Preserve that old numeric result without a Rust usize wrap/panic. A
// separate source proof must still reject any unpreserved art pattern.
fn numpy_index(i: i32, len: usize) -> Result<usize> {
    let v = if i < 0 {
        len as i64 + i64::from(i)
    } else {
        i64::from(i)
    };
    ensure!(
        v >= 0 && v < len as i64,
        "Original sprite index out of bounds"
    );
    Ok(v as usize)
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}
fn truths(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(a) => !a.is_empty(),
    }
}
fn shade(r: &Value, k: &str) -> Option<u8> {
    r[k].as_u64().and_then(|n| u8::try_from(n).ok())
}
impl<'a> Painter<'a> {
    fn inside(&self, p: (i32, i32)) -> bool {
        p.0 >= 0 && p.1 >= 0 && p.0 < self.l.h && p.1 < self.l.w
    }
    fn writable(&self, p: (i32, i32)) -> bool {
        self.l
            .allowed_pixels
            .is_none_or(|m| m[(p.0 as usize, p.1 as usize)])
    }
    fn put(&mut self, p: (i32, i32), v: u8) -> Result<()> {
        let y = usize::try_from(self.l.y + p.0)?;
        let x = usize::try_from(self.l.x + p.1)?;
        ensure!(
            x < self.surface.canvas.width && y < self.surface.canvas.height,
            "Original painter pixel outside indexed canvas"
        );
        self.surface.canvas[(y, x)] = v;
        Ok(())
    }
    fn mark_strokes(&mut self, pts: &[(i32, i32)], line: usize, column: usize, ch: char) {
        if let Some(t) = &mut self.touched {
            for &(y, x) in pts {
                t[(y as usize, x as usize)] = 2;
            }
        }
        if self.check_overlap && self.first_contact.is_none() {
            if let Some(&(y, x)) = pts
                .iter()
                .find(|&&(y, x)| self.prior.as_ref().unwrap()[(y as usize, x as usize)] == 2)
            {
                self.first_contact = Some((line, column, ch, self.l.x + x, self.l.y + y));
            }
        }
    }
    fn draw_shadow(&mut self, pts: &[(i32, i32, u8)]) -> Result<()> {
        for &(y, x, c) in pts {
            let p = (y, x);
            if !self.inside(p)
                || !self.writable(p)
                || (self.check_overlap
                    && self.prior.as_ref().unwrap()[(y as usize, x as usize)] == 2)
                || (self.l.outline_count != 0
                    && self.touched.as_ref().unwrap()[(y as usize, x as usize)] == 2)
            {
                continue;
            }
            self.put(p, c)?;
            if let Some(t) = &mut self.touched {
                let p = (y as usize, x as usize);
                t[p] = t[p].max(1);
            }
        }
        Ok(())
    }
    fn draw_margin_shadow(&mut self, pts: &[(i32, i32)], shade: u8) -> Result<()> {
        let Some([left, top, right, bottom]) = self.l.shadow_space else {
            return Ok(());
        };
        if self.l.override_placement || self.surface.can_fit {
            return Ok(());
        }
        for &(py, px) in pts {
            let y = py + self.l.y;
            let x = px + self.l.x;
            if y < top || y >= bottom || x < left || x >= right {
                continue;
            }
            if let Some(m) = self.l.shadow_mask {
                if !m[((y - top) as usize, (x - left) as usize)] {
                    continue;
                }
            }
            if self.region["margin_obstacles"].as_array().is_some_and(|v| {
                v.iter().any(|p| {
                    p[0].as_i64() == Some(y as i64)
                        && p[1].as_i64().is_some_and(|a| x as i64 >= a)
                        && p[2].as_i64().is_some_and(|b| (x as i64) < b)
                })
            }) {
                continue;
            }
            let p = (usize::try_from(y)?, usize::try_from(x)?);
            ensure!(
                p.0 < self.surface.canvas.height && p.1 < self.surface.canvas.width,
                "Margin effect outside actual source"
            );
            if let Some(t) = &mut self.surface.painted {
                if t[p] != 0 {
                    continue;
                }
                t[p] = 1;
            }
            self.surface.canvas[p] = shade;
        }
        Ok(())
    }
    fn source_letter(
        &mut self,
        li: usize,
        letter: usize,
        pos: i32,
        source_pos: usize,
        baseline: i32,
    ) -> Result<Vec<(i32, i32)>> {
        let source = self
            .source
            .as_ref()
            .context("Missing source letter evidence")?;
        let adv = usize::try_from(
            self.region["advances"][li][letter]
                .as_i64()
                .context("Original source advance")?,
        )?;
        let (yy, xx) = glyph_pixels(&source.ink, li, source_pos, adv);
        let pts: Vec<_> = yy
            .into_iter()
            .zip(xx)
            .map(|(y, x)| (y as i32, x as i32))
            .collect();
        let mut shadow_pts = vec![];
        if let Some(mask) = &source.shadow {
            let end = if letter + 1 == self.target[li].len() {
                self.l.source_width
            } else {
                source_pos + adv
            };
            for y in 0..16 {
                for x in source_pos..end.min(mask.width) {
                    if mask[(li * 16 + y, x)] {
                        let py = y as i32 + baseline - self.l.clip_top;
                        let px = (x - source_pos) as i32 + pos;
                        if self.inside((py, px)) {
                            let c = source.shadow_colors.as_ref().map_or_else(
                                || shade(self.region, "shadow").unwrap(),
                                |m| m[(li * 16 + y, x)],
                            );
                            shadow_pts.push((py, px, c));
                        }
                    }
                }
            }
        }
        self.draw_shadow(&shadow_pts)?;
        Ok(pts)
    }
    fn color_index(&mut self, arg: &str, rgb: Rgb) -> Result<u8> {
        let nearest = |ids: &[u8], palette: &[Rgb], rgb: Rgb| -> Option<u8> {
            ids.iter()
                .enumerate()
                .min_by_key(|&(i, &j)| {
                    let a = palette[j as usize];
                    (
                        a.iter()
                            .zip(rgb)
                            .map(|(&x, y)| {
                                let d = i32::from(x) - i32::from(y);
                                d * d
                            })
                            .sum::<i32>(),
                        i,
                    )
                })
                .map(|(_, &j)| j)
        };
        if let Some(ids) = self.colors.retained_ramps.get(arg) {
            let key = (arg.into(), rgb);
            if let Some(&i) = self.colors.near_tag.get(&key) {
                return Ok(i);
            }
            let i =
                nearest(ids, &self.surface.colors, rgb).context("Empty original retained ramp")?;
            self.colors.near_tag.insert(key, i);
            return Ok(i);
        }
        if !self.colors.observed_ids.is_empty() {
            if let Some(&i) = self.colors.near.get(&rgb) {
                return i.context("Missing original observed palette");
            }
            let i = nearest(&self.colors.observed_ids, &self.surface.colors, rgb)
                .context("Empty original observed IDs")?;
            self.colors.near.insert(rgb, Some(i));
            return Ok(i);
        }
        let mut found = self.surface.palette_index(rgb);
        if found.is_none() && self.colors.automatic_style {
            found = if let Some(&v) = self.colors.near.get(&rgb) {
                v
            } else {
                let v = self.surface.nearest_source_ink(rgb, self.siblings)?;
                self.colors.near.insert(rgb, v);
                v
            };
        }
        if let Some(i) = found {
            Ok(i)
        } else {
            let message = format!(
                "{}: palette has no room for ({}, {}, {})",
                self.region["file"].as_str().unwrap_or(""),
                rgb[0],
                rgb[1],
                rgb[2]
            );
            if !self.l.override_placement && !self.l.same_letters && !self.colors.reuse_palette {
                Err(PaletteCapacityError(message).into())
            } else {
                anyhow::bail!(message)
            }
        }
    }
    fn paint_glyph(
        &mut self,
        li: usize,
        letter: usize,
        tile: &Matrix<Rgb>,
        pos: i32,
        baseline: i32,
        source_pos: usize,
    ) -> Result<()> {
        let (ch, tag) = &self.target[li][letter];
        let ch = *ch;
        let arg = tag.clone();
        let mut bx = 0;
        let mut by = 0;
        let mut gh = 0;
        let pts = if self.l.same_letters {
            self.source_letter(li, letter, pos, source_pos, baseline)?
        } else {
            let g = self
                .glyphs
                .get(&glyph_key(self.region, ch))
                .context("Missing target glyph")?;
            bx = g.dx;
            by = g.dy;
            gh = g.height as i32;
            let dy = by
                + if self.region.get("font_size").is_some() {
                    0
                } else {
                    2
                };
            g.bits
                .iter()
                .enumerate()
                .filter(|&(_, &b)| b == b'1')
                .map(|(i, _)| {
                    (
                        i as i32 / g.width as i32 + dy,
                        i as i32 % g.width as i32 + bx,
                    )
                })
                .collect::<Vec<_>>()
        };
        if pts.is_empty() {
            return Ok(());
        }
        let sprite = self.sprites.get(&ch);
        let is_sprite = sprite.is_some();
        let full_sprite =
            !self.l.same_letters && sprite.is_some_and(|m| m.height as i32 == self.l.h);
        let target: Vec<_> = pts
            .iter()
            .map(|&(yy, xx)| {
                (
                    if full_sprite {
                        yy
                    } else {
                        baseline + yy - self.l.clip_top
                    },
                    pos + xx,
                )
            })
            .collect();
        let casts = shade(self.region, "shadow").is_some()
            && !is_sprite
            && !(self.l.same_letters && self.source.as_ref().is_some_and(|s| s.shadow.is_some())
                || !self.l.same_letters && truths(&self.region["source_shadow_only"]));
        if target.iter().any(|&p| !self.inside(p)) {
            let mut left = target.iter().map(|p| p.1).min().unwrap();
            let mut right = target.iter().map(|p| p.1).max().unwrap() + 1;
            if !self.l.same_letters && (left < 0 || right > self.l.w) {
                let &(_, start, stop, mut pen) = self
                    .l
                    .rows
                    .iter()
                    .find(|&&r| r.0 == li && r.1 <= letter && letter < r.2)
                    .context("Original visual row missing")?;
                for j in start..stop {
                    let key = glyph_key(self.region, self.target[li][j].0);
                    let advance = self.l.widths[li][j];
                    let b = glyph_bounds(&self.glyphs[&key]);
                    left = left.min(pen + b.map_or(0, |v| v[0]));
                    right = right.max(pen + b.map_or(advance, |v| v[2]));
                    pen += advance;
                }
            }
            return Err(PaintError::pixels(
                self.region,
                li + 1,
                letter,
                ch,
                left,
                right,
                &target.iter().map(|p| p.0).collect::<Vec<_>>(),
                self.l.w,
                self.l.h,
                self.l.baseline_shift,
            )
            .into());
        }
        if let Some(&(y, x)) = target.iter().find(|&&p| !self.writable(p)) {
            return Err(PaintError::new(
                self.region,
                li + 1,
                letter,
                Some(ch),
                "layout",
                format!(
                    "字形与保留的图像像素重叠（{},{}）",
                    self.l.x + x,
                    self.l.y + y
                ),
                Value::Null,
            )
            .into());
        }
        if casts && self.l.outline_count == 0 {
            let shade = shade(self.region, "shadow").unwrap();
            let projected: Vec<_> = target.iter().map(|&(y, x)| (y + 1, x + 1)).collect();
            // Fixed UI fields can share a border with the next row. Neighbouring
            // paper is not part of the target glyph's one-pixel drop shadow.
            if !self.l.same_letters && self.region["kind"] != "fixed" {
                self.draw_margin_shadow(
                    &projected
                        .iter()
                        .copied()
                        .filter(|&v| !self.inside(v))
                        .collect::<Vec<_>>(),
                    shade,
                )?;
            }
            self.draw_shadow(
                &projected
                    .into_iter()
                    .filter(|&v| self.inside(v))
                    .map(|(y, x)| (y, x, shade))
                    .collect::<Vec<_>>(),
            )?;
        }
        if self.touched.is_some() {
            self.mark_strokes(&target, li + 1, letter, ch);
        }
        // Independent audit of the actual original inline payload. Do not
        // correct the old numeric painter's signed sprite sample below:
        // its output is compared unchanged, then unsafe lost art is refused.
        if let Some(raw) = sprite {
            let glyph = self
                .glyphs
                .get(&glyph_key(self.region, ch))
                .context("Original inline glyph payload absent")?;
            ensure!(
                glyph.width == raw.width && glyph.height == raw.height,
                "Original inline shape differs"
            );
            for (i, &bit) in glyph.bits.iter().enumerate() {
                if bit != b'1' {
                    continue;
                }
                let raw_y = i / glyph.width;
                let raw_x = i % glyph.width;
                let yy = if self.l.same_letters {
                    raw_y as i32
                } else {
                    raw_y as i32
                        + glyph.dy
                        + if self.region.get("font_size").is_some() {
                            0
                        } else {
                            2
                        }
                };
                let xx = if self.l.same_letters {
                    raw_x as i32
                } else {
                    raw_x as i32 + glyph.dx
                };
                let py = if full_sprite {
                    yy
                } else {
                    baseline + yy - self.l.clip_top
                };
                let px = pos + xx;
                self.surface.art_checks.push(ArtPoint {
                    x: self.l.x + px,
                    y: self.l.y + py,
                    value: raw[(raw_y, raw_x)],
                    owner: self.region["picture_id"].as_str().unwrap_or("").to_string(),
                    number: ch as usize - 0xe000 + 1,
                    source_x: raw_x,
                    source_y: raw_y,
                });
            }
        }
        if is_sprite || (self.l.same_letters && arg == self.original[li][letter].1) {
            let colors: Vec<_> = pts
                .iter()
                .map(|&(yy, xx)| -> Result<u8> {
                    if self.l.same_letters {
                        Ok(self.source.as_ref().unwrap().colors
                            [(li * 16 + yy as usize, source_pos + xx as usize)])
                    } else {
                        let m = sprite.unwrap();
                        Ok(m[(numpy_index(yy, m.height)?, numpy_index(xx, m.width)?)])
                    }
                })
                .collect::<Result<_>>()?;
            for (p, v) in target.into_iter().zip(colors) {
                self.put(p, v)?;
            }
            return Ok(());
        }
        for (p, (yy, xx)) in target.into_iter().zip(pts) {
            let tile_x = if self.l.same_letters {
                xx + 2
            } else {
                xx - bx + 2
            };
            let tile_y = if self.l.same_letters {
                yy + 2
            } else {
                yy + 2 - (gh + by - 12).max(0)
            };
            let rgb = tile[(
                tile_y.rem_euclid(16) as usize,
                tile_x.rem_euclid(16) as usize,
            )];
            let color = self.color_index(&arg, rgb)?;
            self.put(p, color)?;
        }
        Ok(())
    }
    fn paint_row(
        &mut self,
        visual: usize,
        li: usize,
        start: usize,
        stop: usize,
        mut pos: i32,
    ) -> Result<()> {
        let mut active = None;
        let mut tile = None;
        let baseline = if self.l.same_letters {
            self.l
                .source_baselines
                .map_or(visual as i32 * self.l.pitch, |v| v[li])
        } else {
            visual as i32 * self.l.pitch
        };
        let mut source_pos = 0usize;
        for letter in start..stop {
            let (ch, arg) = &self.target[li][letter];
            let ch = *ch;
            let arg = arg.clone();
            if active.as_ref() != Some(&arg) {
                tile = Some(super::palette_style::style_texture(
                    self.region,
                    self.atlases,
                    &arg,
                )?);
                active = Some(arg);
            }
            let adv = self.l.widths[li][letter];
            let leading = self.l.right_aligned && whitespace(ch) && pos < 0;
            if (!self.l.same_letters || self.l.override_placement)
                && (leading || (pos + adv > self.l.w && (!self.l.visible_width || whitespace(ch))))
            {
                let need = if leading {
                    self.l.w - pos
                } else {
                    pos + self.l.widths[li][letter..stop].iter().sum::<i32>()
                };
                return Err(PaintError::width(
                    self.region,
                    li + 1,
                    letter,
                    need,
                    self.l.w,
                    false,
                    Some(ch),
                )
                .into());
            }
            self.paint_glyph(
                li,
                letter,
                tile.as_ref().unwrap(),
                pos,
                baseline,
                source_pos,
            )?;
            pos += adv;
            if self.l.same_letters {
                source_pos = usize::try_from(source_pos as i32 + adv)?;
            }
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        if self.l.outline_count != 0 {
            let t = self.touched.as_ref().context("Missing outline occupancy")?;
            let mut pen = Matrix {
                width: t.width,
                height: t.height,
                data: t.data.iter().map(|&v| v == 2).collect(),
            };
            if let Some(shade) = shade(self.region, "inner_shadow") {
                let cast = cast_shadow(&pen);
                let pts: Vec<_> = cast
                    .coords()
                    .filter(|&p| cast[p])
                    .map(|(y, x)| (y as i32, x as i32, shade))
                    .collect();
                self.draw_shadow(&pts)?;
                for p in cast.coords() {
                    pen[p] |= cast[p];
                }
            }
            for (edge, rim) in rims(&pen, self.l.rim) {
                if edge == self.l.outline_count {
                    let shade =
                        shade(self.region, "shadow").context("Missing original outline shade")?;
                    self.draw_shadow(
                        &rim.coords()
                            .filter(|&p| rim[p])
                            .map(|(y, x)| (y as i32, x as i32, shade))
                            .collect::<Vec<_>>(),
                    )?;
                    break;
                }
            }
        }
        if let Some(prior) = &self.prior {
            if let Some((line, column, ch, px, py)) = self.first_contact {
                let t = self.touched.as_ref().unwrap();
                let count = prior
                    .data
                    .iter()
                    .zip(&t.data)
                    .filter(|&(&a, &b)| a == 2 && b == 2)
                    .count();
                return Err(PaintError::new(
                    self.region,
                    line,
                    column,
                    Some(ch),
                    "layout",
                    format!("文字与相邻区域重叠{}px，首处（{},{}）", count, px, py),
                    Value::Null,
                )
                .into());
            }
            let t = self.touched.as_ref().unwrap();
            let painted = self.surface.painted.as_mut().unwrap();
            for p in prior.coords() {
                let q = (self.l.y as usize + p.0, self.l.x as usize + p.1);
                painted[q] = painted[q].max(t[p]);
            }
        }
        Ok(())
    }
}
pub(crate) fn paint_strokes<'a>(
    surface: &'a mut IndexedCanvas,
    region: &'a Value,
    original: &'a StyledLines,
    target: &'a StyledLines,
    glyphs: &'a GlyphTable,
    sprites: &'a IndexMap<char, Matrix<u8>>,
    atlases: &'a [Vec<Matrix<Rgb>>],
    siblings: &'a [&'a Value],
    l: &'a StrokeLayout<'a>,
    colors: &'a mut ColorPlan,
) -> Result<()> {
    ensure!(
        l.x >= 0
            && l.y >= 0
            && l.w >= 0
            && l.h >= 0
            && (l.x + l.w) as usize <= surface.canvas.width
            && (l.y + l.h) as usize <= surface.canvas.height,
        "Original layout rect outside indexed source"
    );
    let bounds = [l.x, l.y, l.x + l.w, l.y + l.h];
    let prior = surface.painted.as_ref().map(|m| m.crop(bounds));
    let touched = (prior.is_some() || l.outline_count != 0)
        .then(|| Matrix::filled(l.w as usize, l.h as usize, 0));
    let check_overlap = prior.as_ref().is_some_and(|p| p.data.contains(&2));
    let source = if l.same_letters {
        Some(SourceInk::read(
            region,
            l.source_line_count * 16,
            l.source_width,
        )?)
    } else {
        None
    };
    if let Some(m) = l.allowed_pixels {
        ensure!(
            m.width == l.w as usize && m.height == l.h as usize,
            "Original allowed-pixel domain shape mismatch"
        );
    }
    let mut painter = Painter {
        surface,
        region,
        original,
        target,
        glyphs,
        sprites,
        atlases,
        siblings,
        l,
        colors,
        touched,
        prior,
        check_overlap,
        first_contact: None,
        source,
    };
    for (visual, &(li, start, stop, pos)) in l.rows.iter().take(l.line_count).enumerate() {
        painter.paint_row(visual, li, start, stop, pos)?;
    }
    painter.finish()
}

#[cfg(test)]
mod numpy_index_tests {
    use super::*;
    #[test]
    fn original_negative_sprite_subscript_is_not_unsigned_overflow() {
        assert_eq!(numpy_index(-2, 16).unwrap(), 14);
        assert_eq!(numpy_index(-1, 16).unwrap(), 15);
        assert_eq!(numpy_index(0, 16).unwrap(), 0);
        assert!(numpy_index(-17, 16).is_err());
        assert!(numpy_index(16, 16).is_err());
    }
}

#[cfg(test)]
mod original_inline_art_boundary_tests {
    use super::*;
    use crate::legacy_picture::{bitmap, renderer::RenderPlan};
    #[test]
    fn actual_old_non12_sprite_sampling_is_preserved_but_refused_by_independent_art_gate() {
        for font_size in [8usize, 10, 12] {
            let mut native = Matrix::filled(12, 32, 0u8);
            let art = [
                ((0, 0), 11u8),
                ((1, 1), 21),
                ((2, 2), 31),
                ((font_size - 1, 1), 71),
            ];
            for &(p, index) in &art {
                native[p] = index;
            }
            let palette = (0..=255u8).map(|v| [v, v, v]).collect::<Vec<_>>();
            let orig = DecodedBitmap {
                mode: Mode::P,
                rgba: Matrix {
                    width: 12,
                    height: 32,
                    data: native.data.iter().map(|&v| [v, v, v, 255]).collect(),
                },
                indices: Some(native.clone()),
                palette,
                transparency: Transparency::None,
            };
            let indexed = bitmap::indexed(&orig).unwrap().unwrap();
            let mut region = serde_json::json!({"file":"original-art-test.png","x":0,"y":0,"width":12,"height":32,"scale":1,"text":"⟦1⟧\n","inline_art":[[0,3,0]],"advances":[[12],[]],"background":super::super::region::pack_pixels(&[0u8;12*32]),"shadow":null,"source_default_style":"#FFFFFF","atlas":null});
            if font_size != 12 {
                region["font_size"] = font_size.into();
            }
            let siblings = [&region];
            let mut surface = IndexedCanvas::new(&indexed, &orig, &siblings, false, None).unwrap();
            let (glyphs, sprites) = crate::legacy_picture::render_helpers::source_inline_glyphs(
                &region,
                &surface.original_cells,
                &GlyphTable::new(),
            )
            .unwrap();
            // The original _restore_background erased the proven original
            // slot; target sprite now starts on the second visual row.
            surface.canvas = Matrix::filled(12, 32, 0);
            let original = vec![vec![('\u{e000}', "#FFFFFF".into())], vec![]];
            let target = vec![vec![], vec![('\u{e000}', "#FFFFFF".into())]];
            let widths = vec![vec![], vec![3]];
            let rows = [(0, 0, 0, 0), (1, 0, 1, 3)];
            let l = StrokeLayout {
                x: 0,
                y: 0,
                w: 12,
                h: 32,
                clip_top: 0,
                pitch: 16,
                line_count: 2,
                source_line_count: 2,
                source_width: 12,
                source_baselines: None,
                widths: &widths,
                rows: &rows,
                same_letters: false,
                right_aligned: false,
                visible_width: false,
                baseline_shift: 0,
                rim: 0,
                outline_count: 0,
                shadow_space: None,
                shadow_mask: None,
                allowed_pixels: None,
                override_placement: false,
            };
            paint_strokes(
                &mut surface,
                &region,
                &original,
                &target,
                &glyphs,
                &sprites,
                &[],
                &siblings,
                &l,
                &mut ColorPlan::default(),
            )
            .unwrap();
            let plan = surface.finish(&siblings).unwrap();
            let delta = if font_size == 12 { 0 } else { -2 };
            assert_eq!(plan.art_checks.len(), 4);
            for &((y, x), expected) in &art {
                let dest = ((16 + y as i32 + delta) as usize, 3 + x);
                assert_eq!(
                    plan.pixels[dest],
                    if font_size == 12 { expected } else { 0 },
                    "actual f788 _paint_glyph synthetic native palette result"
                );
            }
            let gate = RenderPlan::Indexed(plan).verify_original_art();
            assert_eq!(
                gate.is_ok(),
                font_size == 12,
                "unchanged old numeric behavior is not permission to lose the original icon"
            );
        }
    }
}
