//! Direct original f788 _RegionPainter layout state and calls (878–1125).
//! The painter owns candidate geometry only; native source-write proof is an
//! independent gate, and this module does not write any game file.
use super::{
    indexed_canvas::IndexedCanvas,
    layout::{self, PlacementPixels, StyledLines},
    render_helpers::{self, AlignedRow},
    target_glyph::GlyphTable,
    types::{Bounds, Matrix, Transparency},
};
use anyhow::{anyhow, ensure, Context, Result};
use indexmap::IndexMap;
use serde_json::Value;

fn num(v: &Value) -> Result<i32> {
    Ok(i32::try_from(
        v.as_i64().context("original geometry integer")?,
    )?)
}
fn nat(v: &Value) -> Result<usize> {
    Ok(usize::try_from(
        v.as_u64().context("original geometry size")?,
    )?)
}
fn nd(r: &Value, k: &str, d: i32) -> Result<i32> {
    r.get(k).map(num).transpose().map(|x| x.unwrap_or(d))
}
fn tr(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_i64() != Some(0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn bnd(v: &Value) -> Result<Bounds> {
    ensure!(
        v.as_array().is_some_and(|v| v.len() == 4),
        "original geometry bounds"
    );
    Ok([num(&v[0])?, num(&v[1])?, num(&v[2])?, num(&v[3])?])
}
fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().context("original geometry array")
}
fn listnum(v: &Value) -> Result<Vec<i32>> {
    array(v)?.iter().map(num).collect()
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{001c}'..='\u{001f}')
}
fn paint_error(
    r: &Value,
    line: usize,
    column: usize,
    ch: Option<char>,
    msg: &str,
) -> anyhow::Error {
    super::paint_error::PaintError::new(
        r,
        line,
        column,
        ch,
        "layout",
        msg.to_owned(),
        serde_json::json!({}),
    )
    .into()
}
fn dimensions(v: &Value) -> Result<(i32, i32, i32, i32)> {
    Ok((
        num(&v["x"])?,
        num(&v["y"])?,
        num(&v["width"])?,
        num(&v["height"])?,
    ))
}
fn glyph<'a>(r: &Value, table: &'a GlyphTable, ch: char) -> Result<&'a super::target_glyph::Glyph> {
    table
        .get(&render_helpers::glyph_key(r, ch))
        .context("missing original target glyph")
}
fn insets(r: &Value) -> Result<Vec<i32>> {
    if tr(&r["placement"]["row_indents"]) {
        listnum(&r["placement"]["row_indents"])
    } else {
        Ok(vec![])
    }
}
fn outline_for(edge: usize) -> Result<(i32, Vec<(i32, i32)>)> {
    let (r, d) = match edge {
        4 => (1i32, 1i32),
        8 => (1, 2),
        20 => (2, 5),
        _ => return Err(anyhow!("unknown original outline")),
    };
    Ok((
        r,
        (-r..=r)
            .flat_map(move |y| {
                (-r..=r).filter_map(move |x| {
                    let z = x * x + y * y;
                    (z > 0 && z <= d).then_some((y, x))
                })
            })
            .collect(),
    ))
}

#[derive(Clone, Debug)]
pub(crate) struct Geometry {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub clip_top: i32,
    pub pitch: i32,
    pub source_baselines: Option<Vec<i32>>,
    pub line_count: usize,
    pub source_line_count: usize,
    pub source_width: i32,
    pub widths: Vec<Vec<i32>>,
    pub rows: Vec<AlignedRow>,
    pub placement: Option<Value>,
    pub auto_space: Option<Bounds>,
    pub centered: bool,
    pub visible_width: bool,
    pub right_aligned: bool,
    pub rim: i32,
    pub outline: Vec<(i32, i32)>,
    pub shadow_space: Option<Bounds>,
    pub shadow_mask: Option<Matrix<bool>>,
    pub allowed_pixels: Option<Matrix<bool>>,
    pub baseline_shift: i32,
}
impl Geometry {
    pub(crate) fn new(region: &Value) -> Result<Self> {
        let (x, y, w, h) = dimensions(region)?;
        let shadow_space = region
            .get("text_space")
            .filter(|v| tr(v))
            .map(bnd)
            .transpose()?;
        Ok(Self {
            x,
            y,
            w,
            h,
            clip_top: 0,
            pitch: 16,
            source_baselines: None,
            line_count: 0,
            source_line_count: 0,
            source_width: w,
            widths: vec![],
            rows: vec![],
            placement: None,
            auto_space: None,
            centered: false,
            visible_width: false,
            right_aligned: false,
            rim: 0,
            outline: vec![],
            shadow_space,
            shadow_mask: None,
            allowed_pixels: None,
            baseline_shift: 0,
        })
    }
    pub(crate) fn layout(
        &mut self,
        surface: &mut IndexedCanvas,
        region: &Value,
        same_letters: bool,
        original_lines: &StyledLines,
        target_lines: &mut StyledLines,
        glyphs: &GlyphTable,
        sprites: &IndexMap<char, Matrix<u8>>,
        siblings: &[&Value],
        original_size: (usize, usize),
        override_setting: Option<&Value>,
        transparency: &Transparency,
    ) -> Result<()> {
        let override_setting = override_setting.filter(|v| tr(v));
        self.measure(region, same_letters, target_lines, glyphs)?;
        #[cfg(test)]
        original_oracle::observe("measure", self, surface, target_lines, None);
        let background = if surface.can_fit {
            None
        } else {
            Some(self.restore_background(surface, region)?)
        };
        #[cfg(test)]
        original_oracle::observe("restore", self, surface, target_lines, None);
        self.place(
            surface,
            region,
            same_letters,
            target_lines,
            original_size,
            override_setting,
        )?;
        #[cfg(test)]
        original_oracle::observe("place", self, surface, target_lines, None);
        let (desired, shadow_end) = self.wrap(
            surface,
            region,
            same_letters,
            target_lines,
            glyphs,
            override_setting,
        )?;
        #[cfg(test)]
        original_oracle::observe(
            "wrap",
            self,
            surface,
            target_lines,
            Some((desired, shadow_end)),
        );
        if !same_letters
            && !surface.can_fit
            && (self.rows.len() > self.line_count || (self.line_count == 1 && desired > self.w))
        {
            let size = (self.w, self.h);
            self.fit_lines(
                surface,
                region,
                same_letters,
                original_lines,
                target_lines,
                glyphs,
                sprites,
                siblings,
                override_setting,
                background.as_ref().context("original layout background")?,
                desired,
            )?;
            #[cfg(test)]
            original_oracle::observe("fit_lines", self, surface, target_lines, None);
            if (self.w, self.h) != size {
                self.expanded_bounds(surface, region, siblings, original_size)?;
                #[cfg(test)]
                original_oracle::observe("expanded", self, surface, target_lines, None);
            }
        }
        self.align(
            surface,
            region,
            same_letters,
            target_lines,
            desired,
            shadow_end,
        )?;
        #[cfg(test)]
        original_oracle::observe("align", self, surface, target_lines, None);
        self.fit_strokes(
            surface,
            region,
            same_letters,
            target_lines,
            glyphs,
            sprites,
            siblings,
            override_setting,
            background.as_ref(),
            transparency,
        )?;
        #[cfg(test)]
        original_oracle::observe("fit_strokes", self, surface, target_lines, None);
        Ok(())
    }
    pub(crate) fn measure(
        &mut self,
        r: &Value,
        same: bool,
        lines: &StyledLines,
        glyphs: &GlyphTable,
    ) -> Result<()> {
        self.widths = lines
            .iter()
            .enumerate()
            .map(|(li, line)| {
                line.iter()
                    .enumerate()
                    .map(|(n, (ch, _))| {
                        if same {
                            num(&r["advances"][li][n])
                        } else {
                            Ok(glyph(r, glyphs, *ch)?.advance)
                        }
                    })
                    .collect()
            })
            .collect::<Result<Vec<_>>>()?;
        self.clip_top = 0;
        self.pitch = nd(r, "row_pitch", 16)?;
        ensure!(self.pitch > 0, "original row pitch");
        self.source_baselines = r
            .get("source_baselines")
            .filter(|v| !v.is_null())
            .map(listnum)
            .transpose()?;
        self.line_count = if self.pitch != 16
            || self
                .source_baselines
                .as_ref()
                .is_some_and(|v| !v.is_empty())
        {
            array(&r["advances"])?.len()
        } else {
            usize::try_from((self.clip_top + self.h + 15).div_euclid(16))?
        };
        self.source_line_count = self.line_count;
        self.source_width = self.w;
        Ok(())
    }
    pub(crate) fn restore_background(
        &self,
        surface: &mut IndexedCanvas,
        r: &Value,
    ) -> Result<Matrix<u8>> {
        let bg = layout::source_paper(r)?;
        let (mut left, mut right) = (self.x, self.x + self.w);
        if r.get("limits").is_some() {
            let b = bnd(&r["limits"])?;
            left = left.max(b[0]);
            right = right.min(b[2]);
        }
        ensure!(
            self.x >= 0
                && self.y >= 0
                && self.w > 0
                && self.h > 0
                && bg.height == self.h as usize
                && (bg.width == 1 || bg.width == self.w as usize),
            "source restore geometry"
        );
        ensure!(
            left >= self.x
                && right <= self.x + self.w
                && right <= surface.canvas.width as i32
                && self.y + self.h <= surface.canvas.height as i32,
            "source restore bounds"
        );
        for yy in self.y..self.y + self.h {
            for xx in left..right {
                let (yy, xx) = (yy as usize, xx as usize);
                if surface.painted.as_ref().is_none_or(|p| p[(yy, xx)] == 0) {
                    surface.canvas[(yy, xx)] = bg[(
                        yy - self.y as usize,
                        if bg.width == 1 {
                            0
                        } else {
                            xx - self.x as usize
                        },
                    )];
                }
            }
        }
        Ok(bg)
    }
    pub(crate) fn place(
        &mut self,
        surface: &IndexedCanvas,
        r: &Value,
        same: bool,
        lines: &StyledLines,
        size: (usize, usize),
        over: Option<&Value>,
    ) -> Result<()> {
        self.placement = None;
        let automatic = layout::default_placement(r);
        if !surface.can_fit && (over.is_some() || !same) {
            self.placement = Some(if let Some(v) = over {
                layout::checked_placement(r, v, size)
                    .map_err(|e| paint_error(r, 1, 0, None, &e.to_string()))?
                    .clone()
            } else {
                automatic.clone()
            });
            let [x, y, right, bottom] = bnd(&self.placement.as_ref().unwrap()["bounds"])?;
            self.x = x;
            self.y = y;
            self.w = right - x;
            self.h = bottom - y;
            let capacity =
                usize::try_from((self.h + self.clip_top + self.pitch - 1).div_euclid(self.pitch))?;
            self.line_count = if over.is_some() && !same {
                capacity
            } else {
                self.source_line_count.min(capacity)
            };
        }
        if self
            .placement
            .as_ref()
            .is_some_and(|p| p["align"] == "center")
            && r.get("center_layout").is_some()
        {
            if let Some(prefixes) = r["center_layout"]["source_padding"].as_array() {
                for ((line, metrics), prefix) in
                    lines.iter().zip(self.widths.iter_mut()).zip(prefixes)
                {
                    let prefix = prefix.as_str().unwrap_or("");
                    if !prefix.is_empty()
                        && line
                            .iter()
                            .map(|(c, _)| *c)
                            .collect::<String>()
                            .starts_with(prefix)
                    {
                        let n = prefix.chars().count();
                        metrics[..n].fill(0);
                    }
                }
            }
        }
        self.auto_space = if self.placement.is_some()
            && over.is_none()
            && !same
            && r.get("center_layout").is_none()
        {
            r.get("text_space").filter(|v| tr(v)).map(bnd).transpose()?
        } else {
            None
        };
        if let Some(b) = self.auto_space {
            self.x = b[0];
            self.w = b[2] - b[0];
        }
        self.centered = self.placement.is_some()
            && over.is_none()
            && !same
            && r["placement"]["align"] == "center";
        self.visible_width = !surface.can_fit
            && !same
            && (self
                .placement
                .as_ref()
                .is_none_or(|p| p["align"] == "left" || p["align"] == "right")
                || self.centered);
        Ok(())
    }
    pub(crate) fn extent(
        &self,
        r: &Value,
        glyphs: &GlyphTable,
        ch: char,
        advance: i32,
    ) -> Result<(i32, i32)> {
        Ok(match render_helpers::glyph_bounds(glyph(r, glyphs, ch)?) {
            None => (0, advance),
            Some(b) => (
                if self.right_aligned || self.centered {
                    b[0]
                } else {
                    0.min(b[0])
                },
                if self.visible_width {
                    b[2]
                } else {
                    advance.max(b[2])
                },
            ),
        })
    }
    pub(crate) fn wrap(
        &mut self,
        surface: &IndexedCanvas,
        r: &Value,
        same: bool,
        lines: &StyledLines,
        glyphs: &GlyphTable,
        over: Option<&Value>,
    ) -> Result<(i32, i32)> {
        let wrap = !same && self.line_count > 1 && !surface.can_fit;
        let inset = insets(r)?;
        let (rx, x) = (num(&r["x"])?, self.x);
        let row_indent = |i: usize| {
            if same || inset.get(i).is_none_or(|&v| v == 0) {
                0
            } else {
                0.max(rx + inset[i] - x)
            }
        };
        self.right_aligned = self
            .placement
            .as_ref()
            .is_some_and(|p| p["align"] == "right")
            && !same;
        self.rows.clear();
        let (mut desired, mut shadow_end) = (0, 0);
        if self.right_aligned || self.centered {
            self.rows = render_helpers::aligned_rows(
                r,
                lines,
                glyphs,
                self.w,
                wrap,
                row_indent,
                self.right_aligned && over.is_none(),
                self.centered,
            )?;
        } else {
            for (li, line) in lines.iter().enumerate() {
                let mut start = 0usize;
                let mut indent = row_indent(self.rows.len());
                let mut pos = indent;
                for (letter, (ch, _)) in line.iter().enumerate() {
                    let adv = self.widths[li][letter];
                    let (mut left, mut right) = (0, adv);
                    if surface.can_fit && !same && !r["shadow"].is_null() {
                        if let Some(b) = render_helpers::glyph_bounds(glyph(r, glyphs, *ch)?) {
                            shadow_end = shadow_end.max(pos + b[2] + 1);
                        }
                    }
                    if !same && (wrap || surface.can_fit || self.visible_width) {
                        (left, right) = self.extent(r, glyphs, *ch, adv)?;
                    }
                    if wrap && letter > start && pos + right > self.w {
                        self.rows.push((li, start, letter, indent));
                        start = letter;
                        pos = 0;
                    }
                    if wrap && letter == start {
                        indent = row_indent(self.rows.len()) - left;
                        pos = indent;
                    }
                    desired = desired.max(pos + right);
                    pos += adv;
                }
                self.rows.push((li, start, line.len(), indent));
            }
        }
        Ok((desired, shadow_end))
    }
    pub(crate) fn fit_lines(
        &mut self,
        surface: &IndexedCanvas,
        r: &Value,
        same: bool,
        original: &StyledLines,
        lines: &mut StyledLines,
        glyphs: &GlyphTable,
        sprites: &IndexMap<char, Matrix<u8>>,
        siblings: &[&Value],
        over: Option<&Value>,
        background: &Matrix<u8>,
        desired: i32,
    ) -> Result<()> {
        if tr(&r["vertical"]) || !sprites.is_empty() || lines.len() != original.len() {
            return Ok(());
        }
        for ls in [original, &*lines] {
            let values = layout::plain_lines(ls);
            if values.iter().any(|s| s.chars().all(whitespace))
                || values.iter().skip(1).any(|s| {
                    s.trim_start_matches(whitespace)
                        .starts_with(['・', '●', '◆', '★', '※', '【', '■'])
                })
            {
                return Ok(());
            }
        }
        let mut count = lines.len();
        if count > self.line_count {
            return Ok(());
        }
        let mut available = vec![self.w; count];
        let rx = num(&r["x"])?;
        for (i, d) in insets(r)?.into_iter().take(count).enumerate() {
            if d != 0 {
                available[i] -= 0.max(rx + d - self.x);
            }
        }
        let prior = (lines.clone(), self.widths.clone(), self.rows.clone());
        let mut limit = self.line_count;
        let letters = lines.iter().map(Vec::len).sum::<usize>();
        while count <= limit.min(letters) {
            if count > 1 {
                // Original extent is immutable in this phase and each target glyph was
                // already measured. Capture the exact per-glyph result before DP.
                let mut ext = IndexMap::new();
                for (row, ws) in lines.iter().zip(&self.widths) {
                    for ((c, _), &w) in row.iter().zip(ws) {
                        ext.insert((*c, w), self.extent(r, glyphs, *c, w)?);
                    }
                }
                if let Some(fitted) =
                    render_helpers::paragraph_lines(lines, &self.widths, &available, |c, w| {
                        ext[&(c, w)]
                    })
                {
                    if !fitted.is_empty() {
                        *lines = fitted;
                        self.widths = lines
                            .iter()
                            .map(|row| {
                                row.iter()
                                    .map(|(c, _)| Ok(glyph(r, glyphs, *c)?.advance))
                                    .collect()
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let _extent = self.wrap(surface, r, same, lines, glyphs, over)?;
                        #[cfg(test)]
                        original_oracle::observe(
                            "nested_wrap",
                            self,
                            surface,
                            lines,
                            Some(_extent),
                        );
                        if self.rows.len() <= count {
                            if count > self.line_count {
                                self.h += (count - self.line_count) as i32 * self.pitch;
                                self.line_count = count;
                                self.auto_space = None;
                            }
                            return Ok(());
                        }
                        (*lines, self.widths, self.rows) = prior.clone();
                    }
                }
            }
            if count == self.line_count && over.is_none() {
                let area = [self.x, self.y, self.x + self.w, self.y + self.h];
                let (width, rows) = layout::overflow_room(
                    r,
                    area,
                    PlacementPixels::Indexed(&surface.pixels),
                    background,
                    siblings,
                )?;
                if self.w < desired && desired <= width {
                    self.w = width;
                    self.auto_space = None;
                    return Ok(());
                }
                limit = usize::try_from(limit as i32 + rows)?;
            }
            count += 1;
            available.push(self.w);
        }
        Ok(())
    }
    pub(crate) fn expanded_bounds(
        &mut self,
        surface: &mut IndexedCanvas,
        r: &Value,
        siblings: &[&Value],
        size: (usize, usize),
    ) -> Result<()> {
        let [_, _, edge, floor] = layout::manual_placement_limits(r, size)?;
        let extra = i32::from(!r["shadow"].is_null());
        let right = self.x + self.w;
        let bottom = self.y + self.h;
        let mut area = [
            self.x,
            self.y,
            edge.min(right + extra),
            floor.min(bottom + extra),
        ];
        let mask =
            layout::manual_pixels(r, area, PlacementPixels::Indexed(&surface.pixels), siblings)?;
        if let Some(m) = mask.as_ref() {
            if area[2] > right && !(0..(self.h as usize).min(m.height)).any(|y| m[(y, m.width - 1)])
            {
                area[2] = right;
            }
            if area[3] > bottom
                && !m.row(m.height - 1)[..(self.w as usize).min(m.width)]
                    .iter()
                    .any(|&v| v)
            {
                area[3] = bottom;
            }
        }
        self.shadow_space = Some(area);
        self.shadow_mask = mask;
        if let Some(key) = r["picture_id"].as_str().filter(|v| !v.is_empty()) {
            surface.expanded.insert(key.into(), area);
        }
        Ok(())
    }
    pub(crate) fn align(
        &mut self,
        surface: &mut IndexedCanvas,
        r: &Value,
        same: bool,
        lines: &StyledLines,
        desired: i32,
        shadow_end: i32,
    ) -> Result<()> {
        if self.rows.len() > self.line_count {
            let msg = format!(
                "译文排版后需要{}行，文字区域最多容纳{}行",
                self.rows.len(),
                self.line_count
            );
            let (li, start, _, _) = self.rows[self.line_count];
            let ch = lines[li].get(start).map(|(c, _)| *c);
            return Err(paint_error(r, li + 1, start, ch, &msg));
        }
        if surface.can_fit {
            let limit = (320 / surface.scale) as i32 - 16;
            if desired > limit {
                let mut li = 0usize;
                let mut best = i32::MIN;
                for (i, row) in self.widths.iter().enumerate() {
                    let n = row.iter().sum();
                    if n > best {
                        best = n;
                        li = i;
                    }
                }
                let mut total = 0;
                let col = self.widths[li]
                    .iter()
                    .position(|&w| {
                        total += w;
                        total > limit
                    })
                    .unwrap_or(self.widths[li].len().saturating_sub(1));
                return Err(super::paint_error::PaintError::width(
                    r,
                    li + 1,
                    col,
                    (desired + 16) * surface.scale as i32,
                    320,
                    true,
                    None,
                )
                .into());
            }
            self.w = desired.max(shadow_end).min(limit);
            surface.canvas =
                render_helpers::resize_strip(&surface.canvas, r, usize::try_from(self.w)?)?;
        }
        if let Some(p) = self.placement.as_ref() {
            if !self.right_aligned && !self.centered && p["align"] != "left" {
                for (li, start, stop, indent) in &mut self.rows {
                    let spare = 0.max(
                        self.w - self.widths[*li][*start..*stop].iter().sum::<i32>() - *indent,
                    );
                    *indent += if p["align"] == "center" {
                        spare / 2
                    } else {
                        spare
                    };
                }
            }
        }
        (self.rim, self.outline) = if tr(&r["outline"]) && !same {
            outline_for(nat(&r["outline"])?)?
        } else {
            (0, vec![])
        };
        if !self.outline.is_empty()
            && self
                .placement
                .as_ref()
                .is_some_and(|p| p["align"] == "left")
        {
            for (_, _, _, pos) in &mut self.rows {
                *pos += self.rim;
            }
        }
        Ok(())
    }
    pub(crate) fn fit_strokes(
        &mut self,
        surface: &IndexedCanvas,
        r: &Value,
        same: bool,
        lines: &StyledLines,
        glyphs: &GlyphTable,
        sprites: &IndexMap<char, Matrix<u8>>,
        siblings: &[&Value],
        over: Option<&Value>,
        bg: Option<&Matrix<u8>>,
        transparency: &Transparency,
    ) -> Result<()> {
        self.allowed_pixels = None;
        self.baseline_shift = 0;
        if self.placement.is_some() && !same {
            let mut upper: Option<i32> = None;
            let mut lower: Option<i32> = None;
            for (visual_row, &(li, start, stop, _)) in
                self.rows.iter().take(self.line_count).enumerate()
            {
                for (ch, _) in &lines[li][start..stop] {
                    if sprites.get(ch).is_some_and(|v| v.height as i32 == self.h) {
                        continue;
                    }
                    if let Some(b) = render_helpers::glyph_bounds(glyph(r, glyphs, *ch)?) {
                        let base = visual_row as i32 * self.pitch
                            + if r.get("font_size").is_some() { 0 } else { 2 };
                        let first = base + b[1] - self.rim;
                        let last = base + b[3] + self.rim;
                        upper = Some(upper.map(|v| v.min(first)).unwrap_or(first));
                        lower = Some(lower.map(|v| v.max(last)).unwrap_or(last));
                    }
                }
            }
            if let Some(upper) = upper {
                let lower = lower.unwrap();
                let old_clip = self.clip_top;
                if lower - self.h > upper {
                    if let Some(a) = self.auto_space {
                        let top = a[1];
                        let bottom = a[3];
                        self.clip_top -= self.y - top;
                        self.y = top;
                        self.h = bottom - top;
                    }
                }
                let fits = lower - self.h <= upper;
                if fits {
                    self.clip_top = upper.min(self.clip_top.max(lower - self.h));
                }
                if over.is_none() && r["kind"] == "fixed" && (!fits || tr(&r["preserved_pixels"])) {
                    if let Some((top, clip, allowed)) = render_helpers::fit_baseline_on_background(
                        r,
                        &self.rows[..self.line_count.min(self.rows.len())],
                        lines,
                        &self.widths,
                        glyphs,
                        &surface.pixels,
                        surface.painted.as_ref(),
                        bg.context("original baseline background")?,
                        self.x,
                        self.y,
                        usize::try_from(self.w)?,
                        usize::try_from(self.h)?,
                        self.pitch,
                        self.clip_top,
                        transparency,
                        if fits { 0 } else { 2 },
                    )? {
                        self.y = top;
                        self.clip_top = clip;
                        self.h = allowed.height as i32;
                        self.allowed_pixels = Some(allowed);
                    }
                }
                self.baseline_shift = self.y - num(&self.placement.as_ref().unwrap()["bounds"][1])?
                    + old_clip
                    - self.clip_top;
            }
        }
        if let Some(o) = over {
            self.allowed_pixels = if let Some(m) = r.get("_manual_pixels") {
                if m.is_null() {
                    None
                } else {
                    let measured: Matrix<bool> = serde_json::from_value(m.clone())?;
                    Some(Matrix::new(measured.width, measured.height, measured.data)?)
                }
            } else {
                layout::manual_pixels(
                    r,
                    bnd(&o["bounds"])?,
                    PlacementPixels::Indexed(&surface.pixels),
                    siblings,
                )?
            };
        }
        if self.placement.is_some() {
            self.allowed_pixels = render_helpers::protect_margin(
                r,
                self.x,
                self.y,
                usize::try_from(self.w)?,
                usize::try_from(self.h)?,
                self.allowed_pixels.take(),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod original_oracle {
    use super::*;
    use crate::legacy_picture::{
        target_glyph::{Glyph, GlyphKey},
        types::{DecodedBitmap, Mode, Raster},
    };
    use serde_json::json;
    fn ch(v: &Value) -> char {
        v.as_str().unwrap().chars().next().unwrap()
    }
    fn key(v: &Value) -> GlyphKey {
        if v.is_array() {
            GlyphKey::Sized(nat(&v[0]).unwrap(), ch(&v[1]))
        } else {
            GlyphKey::Default(ch(v))
        }
    }
    fn glyph(v: &Value) -> Glyph {
        Glyph {
            advance: num(&v[0]).unwrap(),
            dx: num(&v[1]).unwrap(),
            dy: num(&v[2]).unwrap(),
            width: nat(&v[3]).unwrap(),
            height: nat(&v[4]).unwrap(),
            bits: v[5].as_str().unwrap().as_bytes().to_vec(),
        }
    }
    fn table(v: &Value) -> GlyphTable {
        array(v)
            .unwrap()
            .iter()
            .map(|a| (key(&a[0]), glyph(&a[1])))
            .collect()
    }
    fn mat<T: serde::de::DeserializeOwned>(v: &Value) -> Matrix<T> {
        let rows: Vec<Vec<T>> = serde_json::from_value(v.clone()).unwrap();
        let h = rows.len();
        let w = rows.first().map(Vec::len).unwrap_or(0);
        Matrix::new(w, h, rows.into_iter().flatten().collect()).unwrap()
    }
    fn mv<T: serde::Serialize>(v: &Matrix<T>) -> Value {
        json!((0..v.height).map(|y| v.row(y)).collect::<Vec<_>>())
    }
    fn opt_mat<T: serde::de::DeserializeOwned>(v: &Value) -> Option<Matrix<T>> {
        if v.is_null() {
            None
        } else {
            Some(mat(v))
        }
    }
    fn transparency(v: &Value) -> Transparency {
        match v {
            Value::Null => Transparency::None,
            Value::Number(_) => Transparency::Index(nat(v).unwrap() as u8),
            Value::String(s) => Transparency::Bytes(
                (0..s.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                    .collect(),
            ),
            _ => panic!("synthetic transparency"),
        }
    }
    fn state(g: &Geometry) -> Value {
        json!({
         "x":g.x,"y":g.y,"w":g.w,"h":g.h,"clip_top":g.clip_top,"pitch":g.pitch,"source_baselines":g.source_baselines,
         "line_count":g.line_count,"source_line_count":g.source_line_count,"source_width":g.source_width,"widths":g.widths,"rows":g.rows,
         "placement":g.placement,"auto_space":g.auto_space,"centered":g.centered,"visible_width":g.visible_width,"right_aligned":g.right_aligned,
         "rim":g.rim,"outline":g.outline,"shadow_space":g.shadow_space,"shadow_mask":g.shadow_mask.as_ref().map(mv),
         "allowed_pixels":g.allowed_pixels.as_ref().map(mv),"baseline_shift":g.baseline_shift
        })
    }
    thread_local! { static STEPS:std::cell::RefCell<Option<Vec<Value>>> = const {std::cell::RefCell::new(None)}; }
    pub(super) fn observe(
        stage: &str,
        g: &Geometry,
        surface: &IndexedCanvas,
        target: &StyledLines,
        extent: Option<(i32, i32)>,
    ) {
        STEPS.with(|v| {
            if let Some(steps)=v.borrow_mut().as_mut(){
                let mut step=json!({"stage":stage,"state":state(g),"target_lines":target,"canvas":mv(&surface.canvas),"expanded":surface.expanded});
                if let Some((d,s))=extent{step["desired"]=d.into();step["shadow_end"]=s.into();}
                steps.push(step);
            }
        });
    }
    #[test]
    #[ignore = "requires explicit original Python _RegionPainter geometry stage oracle"]
    fn original_painter_geometry_matches_original_python() {
        let p = std::env::var_os("WINDY_LEGACY_PAINT_GEOMETRY_ORACLE")
            .expect("original geometry oracle");
        let cases: Value = serde_json::from_reader(std::fs::File::open(p).unwrap()).unwrap();
        let mut failures = vec![];
        for c in array(&cases["cases"]).unwrap() {
            let name = c["name"].as_str().unwrap();
            let i = &c["inputs"];
            let expected = &c["expected"];
            let mut region = i["region"].clone();
            if let Some(v) = region.get("_manual_pixels").filter(|v| !v.is_null()) {
                let exact: Matrix<bool> = mat(v);
                region["_manual_pixels"] = serde_json::to_value(exact).unwrap();
            }
            let r = &region;
            let physical: Matrix<u8> = mat(&i["physical"]);
            let trans = transparency(&i["transparency"]);
            let palette = (0..=255_u8).map(|v| [v, v, v]).collect::<Vec<_>>();
            let bitmap = DecodedBitmap {
                mode: Mode::P,
                rgba: Matrix::new(
                    physical.width,
                    physical.height,
                    physical.data.iter().map(|&v| [v, v, v, 255]).collect(),
                )
                .unwrap(),
                indices: Some(physical.clone()),
                palette: palette.clone(),
                transparency: trans.clone(),
            };
            let indexed = Raster {
                pixels: physical,
                palette,
                scale: 1,
                transparency: trans.clone(),
                source_mode: Mode::P,
            };
            let mut siblings: Vec<_> = array(&i["siblings"]).unwrap().iter().collect();
            let ordinal = i["region_ordinal"].as_u64().unwrap_or(0) as usize;
            siblings.insert(ordinal, r);
            let coverage: Option<Matrix<u8>> = opt_mat(&i["coverage"]);
            let mut surface =
                IndexedCanvas::new(&indexed, &bitmap, &siblings, false, coverage.clone()).unwrap();
            // The pure geometry test's supplied surface state, not a classification
            // assertion: independent canvas tests exercise production can_fit.
            surface.can_fit = i["can_fit"].as_bool().unwrap();
            surface.painted = coverage;
            if let Some(canvas) = i.get("initial_canvas") {
                surface.canvas = mat(canvas);
            }
            let original: StyledLines =
                serde_json::from_value(i["original_lines"].clone()).unwrap();
            let mut target: StyledLines =
                serde_json::from_value(i["target_lines"].clone()).unwrap();
            let glyphs = table(&i["glyphs"]);
            let sprites = array(&i["sprites"])
                .unwrap()
                .iter()
                .map(|v| (ch(&v[0]), mat(&v[1])))
                .collect::<IndexMap<_, _>>();
            let override_setting = if i["override"].is_null() {
                None
            } else {
                Some(&i["override"])
            };
            let size: (usize, usize) = serde_json::from_value(i["original_size"].clone()).unwrap();
            let mut g = Geometry::new(r).unwrap();
            STEPS.with(|v| *v.borrow_mut() = Some(vec![]));
            let result = g.layout(
                &mut surface,
                r,
                i["same_letters"].as_bool().unwrap(),
                &original,
                &mut target,
                &glyphs,
                &sprites,
                &siblings,
                size,
                override_setting,
                &trans,
            );
            let observed = STEPS.with(|v| v.borrow_mut().take().unwrap());
            let final_ = &expected["final"];
            let mut actual = state(&g);
            let mut old = final_["state"].clone();
            // Python 'and' expressions hold None rather than False until placement;
            // these fields are only tested for truth and the Rust state stores bool.
            for k in ["centered", "visible_width", "right_aligned"] {
                if old[k].is_null() {
                    old[k] = false.into();
                }
            }
            let mut diff = vec![];
            let expected_steps = array(&c["steps"]).unwrap();
            if observed.len() != expected_steps.len() {
                diff.push(json!({"step_length":[expected_steps.len(),observed.len()]}));
            }
            for (old_step, new_step) in expected_steps.iter().zip(&observed) {
                for k in [
                    "stage",
                    "target_lines",
                    "canvas",
                    "expanded",
                    "desired",
                    "shadow_end",
                ] {
                    if old_step.get(k).is_some() && old_step[k] != new_step[k] {
                        diff.push(json!({"stage":old_step["stage"],"field":k}));
                    }
                }
                let old_state = old_step["state"].as_object().unwrap();
                for (k, v) in old_state {
                    // Original attributes not yet initialized are represented
                    // as None in the trace. The later final-state check covers
                    // completed attributes and explicitly rejected states.
                    if !v.is_null() && new_step["state"][k] != *v {
                        diff.push(json!({"stage":old_step["stage"],"field":k,"old":v,"new":new_step["state"][k]}));
                    }
                }
            }
            match result {
                Ok(()) => {
                    if expected["ok"] != true {
                        diff.push(json!({"unexpected_success":true}));
                    }
                }
                Err(e) => {
                    let pe = e.downcast_ref::<super::super::paint_error::PaintError>();
                    if expected["ok"] != false
                        || expected["error"].as_str() != Some(&e.to_string())
                        || pe.is_none_or(|p| {
                            p.reason != expected["reason"].as_str().unwrap_or("")
                                || json!(p.line) != expected["line"]
                                || json!(p.column) != expected["column"]
                                || p.geometry != expected["geometry"]
                        })
                    {
                        diff.push(json!({"error":e.to_string(),"expected_error":expected["error"],"reason":pe.map(|p|p.reason),"line":pe.map(|p|p.line),"column":pe.map(|p|p.column),"geometry":pe.map(|p|&p.geometry)}));
                    }
                    // A helper rejected before some old attributes were assigned. Rust
                    // initializes them safely but they are not observed by the old painter.
                    for k in old.as_object().unwrap().keys() {
                        if old[k].is_null() {
                            actual[k] = Value::Null;
                        }
                    }
                }
            }
            for (k, v) in old.as_object().unwrap() {
                if &actual[k] != v {
                    diff.push(json!({"field":k,"old":v,"new":actual[k]}));
                }
            }
            if json!(target) != final_["target_lines"] {
                diff.push(
                    json!({"field":"target_lines","old":final_["target_lines"],"new":target}),
                );
            }
            if final_.get("canvas").is_some() && mv(&surface.canvas) != final_["canvas"] {
                diff.push(json!({"field":"canvas","old_size":[final_["canvas"][0].as_array().unwrap().len(),final_["canvas"].as_array().unwrap().len()],"new_size":[surface.canvas.width,surface.canvas.height]}));
            }
            if final_.get("expanded").is_some() && json!(surface.expanded) != final_["expanded"] {
                diff.push(
                    json!({"field":"expanded","old":final_["expanded"],"new":surface.expanded}),
                );
            }
            if !diff.is_empty() {
                failures.push(json!({"name":name,"differences":diff}));
            }
        }
        eprintln!(
            "original actual old geometry pure inputs {}, first mismatches {}",
            array(&cases["cases"]).unwrap().len(),
            failures.len()
        );
        assert!(
            failures.is_empty(),
            "original geometry differences: {}",
            serde_json::to_string(&failures).unwrap()
        );
    }
}
