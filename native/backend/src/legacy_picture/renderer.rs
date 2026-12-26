//! Original renderer orchestration, using fresh legacy region measurements.
//! Numeric old plans are not source-write certificates. The caller later
//! verifies native source identity, roles, complete source layers and target
//! pixel domain before encoding any plan.
use super::{
    bitmap, decode,
    indexed_canvas::{ArtPoint, IndexedCanvas, IndexedPlan},
    layout::{self, StyledLines},
    paint_error::{PaintError, PaletteCapacityError},
    paint_geometry::Geometry,
    paint_strokes::{self, ColorPlan, StrokeLayout},
    palette_style, render_helpers,
    target_glyph::GlyphTable,
    types::*,
};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::LazyLock};
static COLOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]").unwrap());
fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.),
        Value::String(s) => !s.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn bounds(v: &Value) -> Result<Bounds> {
    Ok(serde_json::from_value(v.clone())?)
}
fn number(v: &Value) -> Result<i32> {
    Ok(i32::try_from(
        v.as_i64().context("Original renderer integer missing")?,
    )?)
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RenderPlan {
    Unchanged,
    Indexed(IndexedPlan),
    Direct {
        pixels: Matrix<Rgba>,
        expanded: IndexMap<String, Bounds>,
        art_checks: Vec<ArtPoint<Rgba>>,
        painted_owners: BTreeSet<String>,
    },
}
impl RenderPlan {
    pub(crate) fn painted(&self, id: &str) -> bool {
        match self {
            Self::Unchanged => false,
            Self::Indexed(p) => p.painted_owners.contains(id),
            Self::Direct { painted_owners, .. } => painted_owners.contains(id),
        }
    }
    /// Separate source-art integrity gate, never a change to the old plan.
    /// Compare all measured nonpaper sprite points at the original painter's
    /// destination coordinates, including raw native palette identities.
    pub(crate) fn verify_original_art(&self) -> Result<()> {
        fn check<T: PartialEq>(pixels: &Matrix<T>, points: &[ArtPoint<T>]) -> Result<()> {
            for p in points {
                ensure!(p.x>=0&&p.y>=0&&(p.x as usize)<pixels.width&&(p.y as usize)<pixels.height&&pixels[(p.y as usize,p.x as usize)]==p.value,"Original inline artwork pattern was not preserved by the legacy numeric painter");
            }
            Ok(())
        }
        match self {
            Self::Unchanged => Ok(()),
            Self::Indexed(p) => check(&p.pixels, &p.art_checks),
            Self::Direct {
                pixels, art_checks, ..
            } => check(pixels, art_checks),
        }
    }
}
struct PreparedText {
    original: StyledLines,
    target: StyledLines,
    glyphs: GlyphTable,
    sprites: IndexMap<char, Matrix<u8>>,
    same: bool,
    automatic: bool,
}
// render.py:800–835. Keep original equal-letter/no-recolor preservation and
// exact missing-glyph order, not the newer writer's spelling decisions.
fn prepare_text(
    region: &Value,
    text: &str,
    surface: &IndexedCanvas,
    normal: &GlyphTable,
    override_setting: Option<&Value>,
    redraw_source: bool,
) -> Result<Option<PreparedText>> {
    let automatic = !COLOR.is_match(text);
    if text == string(&region["text"])
        && !surface.can_fit
        && !redraw_source
        && override_setting.is_none()
    {
        return Ok(None);
    }
    let original = render_helpers::inline_styled_lines(region, string(&region["text"]))?;
    let mut target = render_helpers::inline_styled_lines(region, text).map_err(|e| {
        if e.downcast_ref::<PaintError>().is_some() {
            e
        } else {
            PaintError::new(region, 1, 0, None, "layout", e.to_string(), Value::Null).into()
        }
    })?;
    let (mut glyphs, sprites) =
        render_helpers::source_inline_glyphs(region, &surface.original_cells, normal)?;
    if truth(&region["vertical"]) && text != string(&region["text"]) {
        target = target.into_iter().flatten().map(|c| vec![c]).collect();
        if target.is_empty() {
            target.push(vec![]);
        }
    }
    let same = layout::plain_lines(&original) == layout::plain_lines(&target);
    if !same {
        let missing: Vec<_> = target
            .iter()
            .enumerate()
            .flat_map(|(i, row)| {
                row.iter()
                    .enumerate()
                    .map(move |(j, (ch, _))| (i + 1, j, *ch))
            })
            .filter(|&(_, _, ch)| !glyphs.contains_key(&render_helpers::glyph_key(region, ch)))
            .collect();
        if !missing.is_empty() {
            let (line, column, ch) = missing[0];
            let mut seen = BTreeSet::new();
            let absent: String = missing
                .iter()
                .filter_map(|&(_, _, c)| seen.insert(c).then_some(c))
                .collect();
            return Err(PaintError::new(
                region,
                line,
                column,
                Some(ch),
                "missing-glyph",
                format!("目标字体缺少字符：{}", absent),
                json!({"missing_count":absent.chars().count()}),
            )
            .into());
        }
    }
    if !same && truth(&region["bold"]) {
        let keys: Vec<_> = target
            .iter()
            .flatten()
            .map(|(c, _)| render_helpers::glyph_key(region, *c))
            .collect();
        let mut bold = GlyphTable::new();
        for key in keys {
            bold.insert(key, render_helpers::bold_glyph(&glyphs[&key])?);
        }
        glyphs = bold;
    }
    if same && automatic && !(surface.can_fit || redraw_source || override_setting.is_some()) {
        return Ok(None);
    }
    Ok(Some(PreparedText {
        original,
        target,
        glyphs,
        sprites,
        same,
        automatic,
    }))
}
// Keep the source hue where possible. For a small patterned panel with a
// single low-contrast foreground, choose an existing opaque palette entry
// which remains legible over every measured paper colour. Explicit recolouring,
// multi-colour runs, sprites and source replays remain authoritative.
fn legible_ink(
    region: &Value,
    text: &PreparedText,
    surface: &IndexedCanvas,
) -> Option<(String, u8)> {
    if text.same
        || !text.sprites.is_empty()
        || region["kind"] != "fixed"
        || !region["shadow"].is_null()
        || region["height"].as_u64()? > 16
        || region["styles"].as_object()?.len() != 1
    {
        return None;
    }
    let tag = region["styles"].as_object()?.keys().next()?;
    if !tag.starts_with('#') || !text.target.iter().flatten().all(|(_, t)| t == tag) {
        return None;
    }
    let inks = layout::unpack_pixels(&region["ink_palette"]).ok()?;
    let index = *inks.first()?;
    if !inks.iter().all(|&i| i == index) {
        return None;
    }
    let ink = *surface.colors.get(index as usize)?;
    let paper = layout::unpack_pixels(&region["background"])
        .ok()?
        .into_iter()
        .collect::<BTreeSet<_>>();
    if !(2..=4).contains(&paper.len()) {
        return None;
    }
    fn light(rgb: Rgb) -> f64 {
        let [r, g, b] = rgb.map(|v| {
            let x = v as f64 / 255.;
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    }
    let levels = paper
        .iter()
        .map(|&i| surface.colors.get(i as usize).copied().map(light))
        .collect::<Option<Vec<_>>>()?;
    let contrast = |c| {
        let a = light(c);
        levels
            .iter()
            .map(|&b| a.max(b) / a.min(b))
            .fold(f64::INFINITY, f64::min)
    };
    if contrast(ink) >= 3.0 {
        return None;
    }
    let best = surface
        .used
        .iter()
        .copied()
        .filter(|i| !surface.reserved.contains(i) && contrast(surface.colors[*i as usize]) >= 4.5)
        .min_by_key(|&i| {
            surface.colors[i as usize]
                .iter()
                .zip(ink)
                .map(|(&a, b)| (a as i32 - b as i32).pow(2))
                .sum::<i32>()
        })?;
    Some((tag.clone(), best))
}
// render.py:837–877. The existing original measured-ramp and capacity
// fallback helpers choose source indices; no recoding or nearest face.
fn select_colors(
    region: &Value,
    prepared: &mut PreparedText,
    surface: &IndexedCanvas,
    original: &DecodedBitmap,
    transparency: &Transparency,
    atlases: &[Vec<Matrix<Rgb>>],
    override_setting: Option<&Value>,
    reuse_palette: bool,
) -> Result<ColorPlan> {
    let mut plan = ColorPlan {
        automatic_style: prepared.automatic,
        reuse_palette,
        ..Default::default()
    };
    let opaque = matches!(transparency, Transparency::None);
    if !prepared.same
        && truth(&region["styles"])
        && original.mode == Mode::P
        && opaque
        && prepared.original.len() == 1
        && prepared.sprites.is_empty()
    {
        if let Some((tag, ids)) =
            palette_style::exact_sampled_ramp(region, &surface.colors, atlases)?
        {
            plan.retained_ramps.insert(tag.clone(), ids);
            if prepared.automatic {
                for (_, style) in prepared.target.iter_mut().flatten() {
                    *style = tag.clone();
                }
            }
        }
    }
    if reuse_palette && !prepared.automatic && override_setting.is_none() && !prepared.same {
        let mut reserved = surface.reserved.clone();
        if opaque
            && render_helpers::source_uses_only_zero_ink(
                region,
                &surface.original_cells,
                !region["shadow"].is_null(),
            )?
        {
            reserved.remove(&0);
        }
        plan.retained_ramps = palette_style::explicit_source_ramps(
            region,
            &prepared.original,
            &prepared.target,
            &reserved,
        )?;
    }
    if (surface.available_is_empty() || reuse_palette)
        && prepared.automatic
        && override_setting.is_none()
        && !prepared.same
    {
        let mut observed = palette_style::observed_palette_style(
            region,
            &prepared.original,
            &surface.reserved,
            reuse_palette,
        )?;
        if observed.is_none()
            && reuse_palette
            && opaque
            && render_helpers::source_uses_only_zero_ink(region, &surface.original_cells, false)?
        {
            let mut reserved = surface.reserved.clone();
            reserved.remove(&0);
            observed =
                palette_style::observed_palette_style(region, &prepared.original, &reserved, true)?;
        }
        if let Some((style, ids)) = observed {
            plan.observed_ids = ids;
            for (_, tag) in prepared.target.iter_mut().flatten() {
                *tag = style.clone();
            }
        }
    }
    if opaque && original.mode == Mode::P && override_setting.is_none() {
        if let Some((tag, index)) = legible_ink(region, prepared, surface) {
            plan.retained_ramps.insert(tag, vec![index]);
        }
    }
    Ok(plan)
}
fn paint_region(
    surface: &mut IndexedCanvas,
    region: &Value,
    text: &str,
    original: &DecodedBitmap,
    transparency: &Transparency,
    atlases: &[Vec<Matrix<Rgb>>],
    normal: &GlyphTable,
    siblings: &[&Value],
    override_setting: Option<&Value>,
    redraw_source: bool,
    reuse_palette: bool,
) -> Result<bool> {
    let override_setting = override_setting.filter(|v| truth(v));
    let Some(mut p) = prepare_text(
        region,
        text,
        surface,
        normal,
        override_setting,
        redraw_source,
    )?
    else {
        return Ok(false);
    };
    let mut colors = select_colors(
        region,
        &mut p,
        surface,
        original,
        transparency,
        atlases,
        override_setting,
        reuse_palette,
    )?;
    let mut g = Geometry::new(region)?;
    g.layout(
        surface,
        region,
        p.same,
        &p.original,
        &mut p.target,
        &p.glyphs,
        &p.sprites,
        siblings,
        (original.rgba.width, original.rgba.height),
        override_setting,
        transparency,
    )?;
    if surface.can_fit
        && text == string(&region["text"])
        && g.w == number(&region["width"])?
        && !redraw_source
    {
        return Ok(true);
    }
    let l = StrokeLayout {
        x: g.x,
        y: g.y,
        w: g.w,
        h: g.h,
        clip_top: g.clip_top,
        pitch: g.pitch,
        line_count: g.line_count,
        source_line_count: g.source_line_count,
        source_width: g.source_width as usize,
        source_baselines: g.source_baselines.as_deref(),
        widths: &g.widths,
        rows: &g.rows,
        same_letters: p.same,
        right_aligned: g.right_aligned,
        visible_width: g.visible_width,
        baseline_shift: g.baseline_shift,
        rim: g.rim as usize,
        outline_count: g.outline.len(),
        shadow_space: g.shadow_space,
        shadow_mask: g.shadow_mask.as_ref(),
        allowed_pixels: g.allowed_pixels.as_ref(),
        override_placement: override_setting.is_some(),
    };
    paint_strokes::paint_strokes(
        surface,
        region,
        &p.original,
        &p.target,
        &p.glyphs,
        &p.sprites,
        atlases,
        siblings,
        &l,
        &mut colors,
    )?;
    surface
        .painted_owners
        .insert(string(&region["picture_id"]).to_owned());
    Ok(false)
}
// Original render_asset retries only the explicit _PicturePaletteCapacityError.
pub(crate) fn render_asset(
    original: &DecodedBitmap,
    regions: &[(Value, String)],
    atlases: &[Vec<Matrix<Rgb>>],
    glyphs: &GlyphTable,
    fit_width: bool,
    redraw_source: bool,
    placements: &IndexMap<String, Value>,
    mut coverage: Option<&mut Matrix<u8>>,
) -> Result<RenderPlan> {
    let save = coverage.as_deref().cloned();
    let first = render_asset_inner(
        original,
        regions,
        atlases,
        glyphs,
        fit_width,
        redraw_source,
        placements,
        coverage.as_deref_mut(),
        false,
        0,
    );
    match first {
        Err(e) if e.downcast_ref::<PaletteCapacityError>().is_some() => {
            if let (Some(dst), Some(src)) = (coverage.as_deref_mut(), save) {
                *dst = src;
            }
            render_asset_inner(
                original,
                regions,
                atlases,
                glyphs,
                fit_width,
                redraw_source,
                placements,
                coverage,
                true,
                0,
            )
        }
        v => v,
    }
}
fn render_asset_inner(
    original: &DecodedBitmap,
    regions: &[(Value, String)],
    atlases: &[Vec<Matrix<Rgb>>],
    glyphs: &GlyphTable,
    fit_width: bool,
    redraw_source: bool,
    placements: &IndexMap<String, Value>,
    coverage: Option<&mut Matrix<u8>>,
    reuse_palette: bool,
    depth: usize,
) -> Result<RenderPlan> {
    ensure!(
        !regions.is_empty(),
        "Original renderer requires complete measured fields"
    );
    let redraw = redraw_source
        || regions
            .iter()
            .any(|(r, _)| placements.contains_key(string(&r["picture_id"])));
    let indexed = if original.mode != Mode::P && truth(&regions[0].0["grid"]) {
        None
    } else {
        bitmap::indexed(original)?
    };
    let Some(indexed) = indexed else {
        ensure!(
            depth < 32,
            "Original recursive local palette could not represent a physical crop"
        );
        return render_local_palettes(
            original,
            regions,
            atlases,
            glyphs,
            placements,
            redraw,
            depth + 1,
        );
    };
    let siblings = regions.iter().map(|(r, _)| r).collect::<Vec<_>>();
    let cov = coverage.as_deref().cloned();
    let mut surface = IndexedCanvas::new(&indexed, original, &siblings, fit_width, cov)?;
    for (r, text) in regions {
        if paint_region(
            &mut surface,
            r,
            text,
            original,
            &indexed.transparency,
            atlases,
            glyphs,
            &siblings,
            placements.get(string(&r["picture_id"])),
            redraw,
            reuse_palette,
        )? {
            return Ok(RenderPlan::Unchanged);
        }
    }
    if let Some(dst) = coverage {
        if let Some(src) = &surface.painted {
            *dst = src.clone();
        }
    }
    let plan = surface.finish(&siblings)?;
    if original.mode == Mode::P {
        Ok(RenderPlan::Indexed(plan))
    } else {
        Ok(RenderPlan::Direct {
            pixels: indexed_rgba(&plan, &indexed.transparency, original.mode),
            art_checks: direct_art_checks(&plan, &indexed.transparency, original.mode),
            expanded: plan.expanded,
            painted_owners: plan.painted_owners,
        })
    }
}
// PIL's old indexed->RGB/RGBA/L preview. It is a plan only; independent
// native encoding re-applies real format restrictions from original source.
fn indexed_color(colors: &[Rgb], ix: usize, transparency: &Transparency, mode: Mode) -> Rgba {
    let c = colors[ix];
    let a = match transparency {
        Transparency::Index(v) if *v as usize == ix => 0,
        Transparency::Bytes(v) => v.get(ix).copied().unwrap_or(255),
        _ => 255,
    };
    match mode {
        Mode::Rgb => [c[0], c[1], c[2], 255],
        Mode::L => {
            let l = ((u32::from(c[0]) * 19595
                + u32::from(c[1]) * 38470
                + u32::from(c[2]) * 7471
                + 32768)
                >> 16) as u8;
            [l, l, l, 255]
        }
        _ => [c[0], c[1], c[2], a],
    }
}
fn indexed_rgba(plan: &IndexedPlan, transparency: &Transparency, mode: Mode) -> Matrix<Rgba> {
    Matrix {
        width: plan.pixels.width,
        height: plan.pixels.height,
        data: plan
            .pixels
            .data
            .iter()
            .map(|&v| indexed_color(&plan.colors, v as usize, transparency, mode))
            .collect(),
    }
}
fn direct_art_checks(
    plan: &IndexedPlan,
    transparency: &Transparency,
    mode: Mode,
) -> Vec<ArtPoint<Rgba>> {
    plan.art_checks
        .iter()
        .map(|p| ArtPoint {
            x: p.x,
            y: p.y,
            value: indexed_color(&plan.colors, p.value as usize, transparency, mode),
            owner: p.owner.clone(),
            number: p.number,
            source_x: p.source_x,
            source_y: p.source_y,
        })
        .collect()
}

// Original render.py:_render_local_palettes. The source crop and region
// offsets are the old measured scope; the native format gate later rejects
// any unsafe complete-frame paste or target allocation, rather than changing
// the old grouping or selecting a new layout.
fn render_local_palettes(
    original: &DecodedBitmap,
    regions: &[(Value, String)],
    atlases: &[Vec<Matrix<Rgb>>],
    glyphs: &GlyphTable,
    placements: &IndexMap<String, Value>,
    redraw_source: bool,
    depth: usize,
) -> Result<RenderPlan> {
    let sheet = truth(&regions[0].0["grid"]);
    let mut groups = IndexMap::<i32, Vec<usize>>::new();
    for (i, (r, _)) in regions.iter().enumerate() {
        let key = if sheet {
            number(&r["frame"])?
        } else {
            i as i32
        };
        groups.entry(key).or_default().push(i);
    }
    let original_size = (original.rgba.width, original.rgba.height);
    let mut composed = original.rgba.clone();
    let mut expanded = IndexMap::new();
    let mut art_checks = vec![];
    let mut painted_owners = BTreeSet::new();
    let mut coverage = (!sheet).then(|| Matrix::filled(original_size.0, original_size.1, 0u8));
    let raster = (!placements.is_empty() && !sheet).then(|| Matrix {
        width: original_size.0,
        height: original_size.1,
        data: original
            .rgba
            .data
            .iter()
            .map(|&v| u32::from_be_bytes(v))
            .collect(),
    });
    let siblings = regions.iter().map(|(r, _)| r).collect::<Vec<_>>();
    for ids in groups.into_values() {
        if !redraw_source
            && ids
                .iter()
                .all(|&i| regions[i].1 == string(&regions[i].0["text"]))
        {
            continue;
        }
        let (r, _) = &regions[ids[0]];
        let scale = number(&r["scale"])?;
        ensure!(scale > 0, "Original local palette scale invalid");
        let [mut ox, mut oy, mut right, mut bottom] = if sheet {
            layout::manual_placement_limits(r, original_size)?
        } else {
            let [l, t, rr, b] = bounds(layout::placement_limits(r))?;
            let x = number(&r["x"])?;
            let y = number(&r["y"])?;
            [
                l.min(x),
                t.min(y),
                rr.max(x + number(&r["width"])?),
                b.max(y + number(&r["height"])?),
            ]
        };
        let mut box0 = [ox * scale, oy * scale, right * scale, bottom * scale];
        let phys = |b: Bounds| -> Result<[usize; 4]> {
            ensure!(
                b[0] >= 0
                    && b[1] >= 0
                    && b[2] > b[0]
                    && b[3] > b[1]
                    && b[2] as usize <= original_size.0
                    && b[3] as usize <= original_size.1,
                "Original local crop beyond physical source"
            );
            Ok(b.map(|v| v as usize))
        };
        let mut source = decode::crop_image(original, phys(box0)?)?;
        if !sheet {
            if let Some(setting) = placements.get(string(&r["picture_id"])) {
                let [l, t, rr, b] =
                    bounds(&layout::checked_placement(r, setting, original_size)?["bounds"])?;
                let nx = ox.min(l);
                let ny = oy.min(t);
                right = right.max(rr);
                bottom = bottom.max(b);
                let extended = [nx * scale, ny * scale, right * scale, bottom * scale];
                if extended != box0 {
                    let ext = phys(extended)?;
                    ensure!(source.rgba.len() > 0, "Empty original local palette crop");
                    let first = source.rgba.data[0];
                    let mut pixels = Matrix::filled(ext[2] - ext[0], ext[3] - ext[1], first);
                    let dx = ((ox - nx) * scale) as usize;
                    let dy = ((oy - ny) * scale) as usize;
                    for p in source.rgba.coords() {
                        pixels[(dy + p.0, dx + p.1)] = source.rgba[p];
                    }
                    let indices = if let Some(src) = &source.indices {
                        let mut v = Matrix::filled(pixels.width, pixels.height, src.data[0]);
                        for p in src.coords() {
                            v[(dy + p.0, dx + p.1)] = src[p];
                        }
                        Some(v)
                    } else {
                        None
                    };
                    source = DecodedBitmap {
                        mode: source.mode,
                        rgba: pixels,
                        indices,
                        palette: source.palette.clone(),
                        transparency: Transparency::None,
                    };
                    ox = nx;
                    oy = ny;
                    box0 = extended;
                }
            }
        }
        let relative = |b: &Value| -> Result<Bounds> {
            let [l, t, r, b] = bounds(b)?;
            Ok([l - ox, t - oy, r - ox, b - oy])
        };
        let mut local_entries = vec![];
        let mut overrides = IndexMap::new();
        for i in ids {
            let (entry, text) = &regions[i];
            let key = string(&entry["picture_id"]);
            let mut local = entry.clone();
            local["x"] = (number(&entry["x"])? - ox).into();
            local["y"] = (number(&entry["y"])? - oy).into();
            local.as_object_mut().unwrap().remove("grid");
            for field in ["placement", "center_layout"] {
                if entry.get(field).is_some() {
                    local[field]["bounds"] = json!(relative(&entry[field]["bounds"])?);
                }
            }
            for field in ["limits", "text_space"] {
                if entry.get(field).is_some() {
                    local[field] = json!(relative(&entry[field])?);
                }
            }
            if let Some(v) = entry["margin_obstacles"].as_array() {
                let rows = v
                    .iter()
                    .map(|r| {
                        Ok([
                            number(&r[0])? - oy,
                            number(&r[1])? - ox,
                            number(&r[2])? - ox,
                        ])
                    })
                    .collect::<Result<Vec<_>>>()?;
                local["margin_obstacles"] = json!(rows);
            }
            if let Some(setting) = placements.get(key) {
                let area = bounds(&setting["bounds"])?;
                if !sheet {
                    let mask = layout::manual_pixels(
                        entry,
                        area,
                        layout::PlacementPixels::Rgba32(raster.as_ref().unwrap()),
                        &siblings,
                    )?;
                    local["_manual_pixels"] = serde_json::to_value(mask)?;
                }
                let mut override0 = setting.clone();
                override0["bounds"] = json!(relative(&setting["bounds"])?);
                overrides.insert(key.to_owned(), override0);
            }
            local_entries.push((local, text.clone()));
        }
        let mut marks =
            (!sheet).then(|| Matrix::filled((right - ox) as usize, (bottom - oy) as usize, 0u8));
        let saved = marks.clone();
        let first = render_asset_inner(
            &source,
            &local_entries,
            atlases,
            glyphs,
            false,
            redraw_source,
            &overrides,
            marks.as_mut(),
            false,
            depth,
        );
        let plan = match first {
            Err(e) if e.downcast_ref::<PaletteCapacityError>().is_some() => {
                marks = saved;
                render_asset_inner(
                    &source,
                    &local_entries,
                    atlases,
                    glyphs,
                    false,
                    redraw_source,
                    &overrides,
                    marks.as_mut(),
                    true,
                    depth,
                )?
            }
            r => r?,
        };
        let (patch, local_expanded, local_art, local_painted) = match plan {
            RenderPlan::Unchanged => (
                source.rgba.clone(),
                IndexMap::new(),
                vec![],
                BTreeSet::new(),
            ),
            RenderPlan::Direct {
                pixels,
                expanded,
                art_checks,
                painted_owners,
            } => (pixels, expanded, art_checks, painted_owners),
            RenderPlan::Indexed(p) => (
                indexed_rgba(&p, &source.transparency, source.mode),
                p.expanded.clone(),
                direct_art_checks(&p, &source.transparency, source.mode),
                p.painted_owners,
            ),
        };
        painted_owners.extend(local_painted);
        let b = phys(box0)?;
        for p in local_art {
            art_checks.push(ArtPoint {
                x: p.x + b[0] as i32,
                y: p.y + b[1] as i32,
                value: p.value,
                owner: p.owner,
                number: p.number,
                source_x: p.source_x,
                source_y: p.source_y,
            });
        }
        ensure!(
            patch.width == b[2] - b[0] && patch.height == b[3] - b[1],
            "Original local source/patch shape differs"
        );
        if sheet {
            for p in patch.coords() {
                composed[(b[1] + p.0, b[0] + p.1)] = patch[p];
            }
            for (k, [l, t, r, b]) in local_expanded {
                expanded.insert(k, [l + ox, t + oy, r + ox, b + oy]);
            }
            continue;
        }
        ensure!(
            patch.width == source.rgba.width && patch.height == source.rgba.height,
            "Original local plan shape mismatch"
        );
        let marks = marks.as_ref().context("Original local coverage missing")?;
        let prior = coverage.as_mut().unwrap();
        let scale = scale as usize;
        for p in patch.coords() {
            let at = (b[1] + p.0, b[0] + p.1);
            let mark = marks[(p.0 / scale, p.1 / scale)];
            if prior[at] == 2 && mark == 2 {
                return Err(PaintError::new(
                    r,
                    1,
                    0,
                    None,
                    "layout",
                    "文字与相邻区域重叠".into(),
                    Value::Null,
                )
                .into());
            }
        }
        for p in patch.coords() {
            let at = (b[1] + p.0, b[0] + p.1);
            let mark = marks[(p.0 / scale, p.1 / scale)];
            let changed = if original.mode == Mode::Rgb {
                patch[p][..3] != source.rgba[p][..3]
            } else {
                patch[p] != source.rgba[p]
            };
            let visible = (prior[at] == 0 && changed) || (mark != 0 && mark >= prior[at]);
            if visible {
                composed[at] = patch[p];
            }
            prior[at] = prior[at].max(mark);
        }
    }
    Ok(RenderPlan::Direct {
        pixels: composed,
        expanded,
        art_checks,
        painted_owners,
    })
}

#[cfg(test)]
mod oracle_tests {
    use super::*;
    use crate::legacy_picture::target_glyph::{Glyph, GlyphKey};
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    fn bytes(v: &Value) -> Vec<u8> {
        STANDARD.decode(v["data"].as_str().unwrap()).unwrap()
    }
    fn image(v: &Value) -> DecodedBitmap {
        let w = v["width"].as_u64().unwrap() as usize;
        let h = v["height"].as_u64().unwrap() as usize;
        let mode = match v["mode"].as_str().unwrap() {
            "P" => Mode::P,
            "RGB" => Mode::Rgb,
            "RGBA" => Mode::Rgba,
            "L" => Mode::L,
            _ => Mode::Other,
        };
        let raw = bytes(&v["rgba"]);
        let rgba = Matrix::new(
            w,
            h,
            raw.chunks_exact(4).map(|v| v.try_into().unwrap()).collect(),
        )
        .unwrap();
        let indices = (mode == Mode::P).then(|| Matrix::new(w, h, bytes(&v["raw"])).unwrap());
        let palette: Vec<u8> = if v["palette"].is_array() {
            serde_json::from_value(v["palette"].clone()).unwrap()
        } else {
            vec![]
        };
        let palette = palette
            .chunks_exact(3)
            .map(|p| p.try_into().unwrap())
            .collect();
        let tr = &v["transparency"];
        let transparency = if tr.is_null() {
            Transparency::None
        } else if let Some(i) = tr.as_u64() {
            Transparency::Index(i as u8)
        } else if let Some(h) = tr["bytes"].as_str() {
            Transparency::Bytes(
                (0..h.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
                    .collect(),
            )
        } else if let Some(a) = tr.as_array() {
            Transparency::RgbKey([
                a[0].as_u64().unwrap() as u16,
                a[1].as_u64().unwrap() as u16,
                a[2].as_u64().unwrap() as u16,
            ])
        } else {
            panic!("original transparency {tr}")
        };
        DecodedBitmap {
            mode,
            rgba,
            indices,
            palette,
            transparency,
        }
    }
    #[test]
    #[ignore = "requires explicit generated original f788 render_asset oracle"]
    fn original_full_numeric_renderer_oracle() {
        let v: Value = serde_json::from_slice(
            &std::fs::read(
                std::env::var_os("WINDY_F788_RENDER_ORACLE")
                    .expect("original synthetic renderer oracle"),
            )
            .unwrap(),
        )
        .unwrap();
        let mut glyphs = GlyphTable::new();
        for r in v["target_glyphs"].as_array().unwrap() {
            let k = &r[0];
            let c = |v: &Value| v.as_str().unwrap().chars().next().unwrap();
            let key = if k.is_array() {
                GlyphKey::Sized(k[0].as_u64().unwrap() as usize, c(&k[1]))
            } else {
                GlyphKey::Default(c(k))
            };
            let d = &r[1];
            glyphs.insert(
                key,
                Glyph {
                    advance: number(&d[0]).unwrap(),
                    dx: number(&d[1]).unwrap(),
                    dy: number(&d[2]).unwrap(),
                    width: d[3].as_u64().unwrap() as usize,
                    height: d[4].as_u64().unwrap() as usize,
                    bits: d[5].as_str().unwrap().as_bytes().to_vec(),
                },
            );
        }
        let mut failures = vec![];
        let mut successes = 0;
        let mut rejects = 0;
        for case in v["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let original = image(&case["source"]);
            let regions = case["regions"]
                .as_array()
                .unwrap()
                .iter()
                .cloned()
                .zip(
                    case["target_text"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_string()),
                )
                .collect::<Vec<_>>();
            let atlases: Vec<Vec<Matrix<Rgb>>> = case["atlases"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| {
                    bytes(v)
                        .chunks_exact(16 * 16 * 3)
                        .map(|slot| {
                            Matrix::new(
                                16,
                                16,
                                slot.chunks_exact(3)
                                    .map(|p| p.try_into().unwrap())
                                    .collect(),
                            )
                            .unwrap()
                        })
                        .collect()
                })
                .collect();
            let placements: IndexMap<String, Value> =
                serde_json::from_value(case["placements"].clone()).unwrap();
            let expected = &case["expected"];
            let err = &case["error"];
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                render_asset(
                    &original,
                    &regions,
                    &atlases,
                    &glyphs,
                    case["fit_width"].as_bool().unwrap(),
                    case["redraw_source"].as_bool().unwrap(),
                    &placements,
                    None,
                )
            }));
            let failure = match result {
                Err(_) => Some("panicked".into()),
                Ok(Err(e)) if err.is_null() => Some(format!("unexpected error: {e}")),
                Ok(Err(e)) => {
                    if e.to_string() != err["message"].as_str().unwrap_or("") {
                        Some(format!(
                            "error differs: got {} expected {}",
                            e, err["message"]
                        ))
                    } else if let Some(p) = e.downcast_ref::<PaintError>() {
                        if json!(p.geometry) != err["geometry"]
                            || json!(p.reason) != err["reason"]
                            || json!(p.line) != err["line"]
                            || json!(p.column) != err["column"]
                            || json!(p.filename) != err["filename"]
                            || json!(p.picture_id) != err["picture_id"]
                        {
                            Some(format!("structured error differs: {:?}", p.geometry))
                        } else {
                            rejects += 1;
                            None
                        }
                    } else {
                        rejects += 1;
                        None
                    }
                }
                Ok(Ok(_)) if !err.is_null() => Some("expected original rejection".into()),
                Ok(Ok(plan)) => {
                    let expected_json_expanded = expected["expanded"].clone();
                    let exp = image(expected);
                    let first_diff = |a: &[u8], b: &[u8]| {
                        a.iter()
                            .zip(b)
                            .position(|(a, b)| a != b)
                            .map(|i| format!("{}: {} vs {}", i, a[i], b[i]))
                            .unwrap_or_else(|| format!("length {} vs {}", a.len(), b.len()))
                    };
                    let verdict = match plan {
                        RenderPlan::Unchanged => {
                            if original.rgba != exp.rgba
                                || original.indices != exp.indices
                                || original.palette != exp.palette
                            {
                                Some("unchanged result differs".into())
                            } else {
                                None
                            }
                        }
                        RenderPlan::Indexed(p) => {
                            let expected = exp.indices.as_ref().unwrap();
                            if p.pixels != *expected {
                                Some(format!(
                                    "indexed pixel differs {} (shape {}x{} expected {}x{})",
                                    first_diff(&p.pixels.data, &expected.data),
                                    p.pixels.width,
                                    p.pixels.height,
                                    expected.width,
                                    expected.height
                                ))
                            } else if p.colors != exp.palette {
                                Some(format!(
                                    "palette differs lengths {} {}",
                                    p.colors.len(),
                                    exp.palette.len()
                                ))
                            } else if indexed_rgba(&p, &original.transparency, Mode::Rgba)
                                != exp.rgba
                            {
                                Some("actual original native RGBA/alpha differs".into())
                            } else if json!(p.expanded) != expected_json_expanded {
                                Some("original expanded bounds differ".into())
                            } else {
                                None
                            }
                        }
                        RenderPlan::Direct {
                            pixels, expanded, ..
                        } => {
                            if pixels != exp.rgba {
                                Some(format!(
                                    "RGBA differs {}",
                                    first_diff(
                                        &pixels.data.iter().flatten().copied().collect::<Vec<_>>(),
                                        &exp.rgba
                                            .data
                                            .iter()
                                            .flatten()
                                            .copied()
                                            .collect::<Vec<_>>()
                                    )
                                ))
                            } else if json!(expanded) != expected_json_expanded {
                                Some("original expanded direct bounds differ".into())
                            } else if json!(expanded) != expected_json_expanded {
                                Some("original expanded direct bounds differ".into())
                            } else {
                                None
                            }
                        }
                    };
                    if verdict.is_none() {
                        successes += 1;
                    }
                    verdict
                }
            };
            if let Some(f) = failure {
                eprintln!("F788 render case {name}: {f}");
                failures.push((name.to_string(), f));
            } else {
                eprintln!("F788 render case {name}: exact");
            }
        }
        eprintln!("original full render numeric parity: successes {successes}, rejections {rejects}, failures {}",failures.len());
        assert!(failures.is_empty(), "{:?}", failures);
    }
}
