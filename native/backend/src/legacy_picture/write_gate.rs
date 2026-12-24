//! Independent write authorization *after* the original f788 reader and
//! numeric renderer. Old candidates, grouping and rendering are not changed
//! to pass any check in this module. The caller supplies fresh original
//! measured fields, actual frame use and immutable original source identity.
use super::{
    decode,
    native_source::SourceRaster,
    native_source_types::{PixelColor, PixelEdit, Rect, SourceIdentity},
    paint_error::PaintError,
    renderer::{self, RenderPlan},
    target_glyph::GlyphTable,
    types::*,
    write_proof::{self, FieldFrame, FieldNativeProof},
};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub(crate) struct FreshWriteField {
    pub region: Value,
    pub text: String,
    pub frame: FieldFrame,
}
#[derive(Debug)]
pub(crate) struct GuardedWrite {
    pub bytes: Option<Vec<u8>>,
    pub errors: IndexMap<String, String>,
}
fn id(r: &Value) -> Result<&str> {
    r["picture_id"]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("No fresh picture identity")
}
fn row_box(row: &Value, scale: usize) -> Result<Rect> {
    let u = |k: &str| {
        row[k]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .context("Fresh row physical geometry missing")
    };
    let [x, y, w, h] = [u("x")?, u("y")?, u("width")?, u("height")?];
    let r = Rect::new(
        x.checked_mul(scale).context("x overflow")?,
        y.checked_mul(scale).context("y overflow")?,
        x.checked_add(w)
            .and_then(|v| v.checked_mul(scale))
            .context("right overflow")?,
        y.checked_add(h)
            .and_then(|v| v.checked_mul(scale))
            .context("bottom overflow")?,
    );
    ensure!(r.valid(), "Empty fresh row");
    Ok(r)
}
fn physical_rect(v: &Value, scale: usize) -> Result<Rect> {
    let vals: Vec<usize> = serde_json::from_value(v.clone())?;
    ensure!(vals.len() == 4, "Fresh geometry extent");
    let scaled = vals
        .into_iter()
        .map(|v| v.checked_mul(scale).context("physical coordinate overflow"))
        .collect::<Result<Vec<_>>>()?;
    let r = Rect::new(scaled[0], scaled[1], scaled[2], scaled[3]);
    ensure!(r.valid(), "Invalid fresh physical target extent");
    Ok(r)
}
fn truth(v: &Value) -> bool {
    v.as_bool() == Some(true)
        || v.as_u64().is_some_and(|n| n != 0)
        || v.as_array().is_some_and(|v| !v.is_empty())
        || v.as_object().is_some_and(|v| !v.is_empty())
}
fn contains_pixel(b: Rect, x: i32, y: i32) -> bool {
    x >= 0 && y >= 0 && b.contains(x as usize, y as usize)
}
fn primary_at(p: &FieldNativeProof, x: usize, y: usize) -> bool {
    p.bounds.contains(x, y) && p.primary[(y - p.bounds.top, x - p.bounds.left)]
}

// This is an independent closure audit of possible *actual* source effects.
// It never expands erasure into neighbouring original pixels. A known
// legitimate cast/rim matching an original pixel outside the old proof makes
// automatic writing unavailable, even though the original reader stays intact.
pub(crate) fn verify_source_effect_closure(
    source: &SourceRaster,
    p: &FieldNativeProof,
    r: &Value,
) -> Result<()> {
    let s = p.scale as i32;
    let colors = p
        .shadow
        .coords()
        .filter(|&q| p.shadow[q])
        .map(|q| p.actual[q].rgba)
        .collect::<BTreeSet<_>>();
    let mut offsets = vec![(1, 1)];
    let outline = r["outline"].as_u64().unwrap_or(0);
    if outline != 0 {
        let (rad, dist) = match outline {
            4 => (1, 1),
            8 => (1, 2),
            20 => (2, 5),
            _ => anyhow::bail!("Unknown original outline geometry"),
        };
        offsets.clear();
        for y in -rad..=rad {
            for x in -rad..=rad {
                if 0 < x * x + y * y && x * x + y * y <= dist {
                    offsets.push((y, x));
                    if !r["inner_shadow"].is_null() {
                        offsets.push((y + 1, x + 1));
                    }
                }
            }
        }
        if !r["inner_shadow"].is_null() {
            offsets.push((1, 1));
        }
    }
    if !colors.is_empty() {
        for (y, x) in p.primary.coords().filter(|&q| p.primary[q]) {
            // Physical projection uses the original exact logical scale.
            for &(dy, dx) in &offsets {
                let px = (p.bounds.left + x) as i32 + dx * s;
                let py = (p.bounds.top + y) as i32 + dy * s;
                if contains_pixel(p.frame, px, py) && !contains_pixel(p.bounds, px, py) {
                    let value = source
                        .pixel(px as usize, py as usize)
                        .context("Source effect projection outside source")?;
                    ensure!(!colors.contains(&value.rgba),"Actual source has possible effect outside the complete original field proof");
                }
            }
        }
    } else {
        // An entire omitted regular cast is provably suspect only when every
        // non-primary projected point is outside the claimed field and the
        // complete expanded surrounding paper independently agrees. Isolated
        // neighbouring pixels or incomplete projections never grant a layer.
        let mut projected = BTreeSet::new();
        let mut all_outside = true;
        for (y, x) in p.primary.coords().filter(|&q| p.primary[q]) {
            let xx = p.bounds.left + x + p.scale;
            let yy = p.bounds.top + y + p.scale;
            if !p.frame.contains(xx, yy) || primary_at(p, xx, yy) {
                continue;
            }
            if p.bounds.contains(xx, yy) {
                all_outside = false;
                break;
            }
            projected.insert((yy, xx));
        }
        if all_outside && !projected.is_empty() {
            let first = *projected.iter().next().unwrap();
            let shade = source.pixel(first.1, first.0).unwrap();
            let pen = p
                .primary
                .coords()
                .filter(|&q| p.primary[q])
                .map(|q| p.actual[q].rgba)
                .collect::<BTreeSet<_>>();
            let paper = p
                .paper
                .data
                .first()
                .copied()
                .context("Empty source paper")?;
            if shade.rgba[3] == 255
                && shade.rgba != paper.rgba
                && !pen.contains(&shade.rgba)
                && p.paper.data.iter().all(|&v| v == paper)
                && projected
                    .iter()
                    .all(|&(y, x)| source.pixel(x, y) == Some(shade))
            {
                let right = projected
                    .iter()
                    .map(|&(_, x)| x + 1)
                    .max()
                    .unwrap()
                    .max(p.bounds.right);
                let bottom = projected
                    .iter()
                    .map(|&(y, _)| y + 1)
                    .max()
                    .unwrap()
                    .max(p.bounds.bottom);
                let mut complete = true;
                for y in p.bounds.top..bottom {
                    for x in p.bounds.left..right {
                        if p.bounds.contains(x, y) || projected.contains(&(y, x)) {
                            continue;
                        }
                        if source.pixel(x, y) != Some(paper) {
                            complete = false;
                        }
                    }
                }
                ensure!(
                    !complete,
                    "Original proof may omit an entire actual source effect layer"
                );
            }
        }
    }
    Ok(())
}

fn region_hash(r: &Value) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(r)?)))
}
fn art_payload(
    plan: &RenderPlan,
    source: &SourceRaster,
    fields: &[(FreshWriteField, FieldNativeProof)],
    placements: &IndexMap<String, Value>,
) -> Result<()> {
    plan.verify_original_art()?;
    let mut all_destinations = BTreeSet::new();
    // Each source sprite has an independent actual nonpaper physical map.
    // A complete destination witness must map each original mask position
    // exactly once, not simply match a count of similarly colored pixels.
    for (entry, proof) in fields {
        let owner = id(&entry.region)?;
        for art in &proof.inline_art {
            let mut found = BTreeSet::<(usize, usize)>::new();
            let mut destinations = BTreeSet::<(i32, i32)>::new();
            let mut shift = None;
            let mut position = |a_x: i32, a_y: i32, q: (usize, usize)| -> bool {
                let offset = (a_x - q.1 as i32, a_y - q.0 as i32);
                if shift.is_some_and(|v| v != offset) {
                    return false;
                }
                shift = Some(offset);
                all_destinations.insert((a_y, a_x))
            };
            match plan {
                RenderPlan::Indexed(p) => {
                    for a in p
                        .art_checks
                        .iter()
                        .filter(|a| a.owner == owner && a.number == art.number)
                    {
                        let q = (a.source_y, a.source_x);
                        ensure!(
                            q.0 < art.nonpaper.height
                                && q.1 < art.nonpaper.width
                                && art.nonpaper[q]
                                && art.actual[q].index == Some(a.value)
                                && found.insert(q)
                                && destinations.insert((a.y, a.x))
                                && position(a.x, a.y, q),
                            "Original inline art native payload identity differs"
                        );
                    }
                }
                RenderPlan::Direct { art_checks, .. } => {
                    for a in art_checks
                        .iter()
                        .filter(|a| a.owner == owner && a.number == art.number)
                    {
                        let q = (a.source_y, a.source_x);
                        ensure!(
                            q.0 < art.nonpaper.height
                                && q.1 < art.nonpaper.width
                                && art.nonpaper[q]
                                && art.actual[q].rgba == a.value
                                && found.insert(q)
                                && destinations.insert((a.y, a.x))
                                && position(a.x, a.y, q),
                            "Original inline art RGBA payload identity differs"
                        );
                    }
                }
                RenderPlan::Unchanged => {}
            }
            if found.is_empty() {
                // Only the old unchanged-letter path, without relocation,
                // may keep a sprite in place without a new placement witness.
                ensure!(
                    !placements.contains_key(owner)
                        && super::layout::plain_lines(&super::render_helpers::inline_styled_lines(
                            &entry.region,
                            &entry.text
                        )?) == super::layout::plain_lines(
                            &super::render_helpers::inline_styled_lines(
                                &entry.region,
                                entry.region["text"].as_str().unwrap_or("")
                            )?
                        ),
                    "Changed source sprite has no complete placement witness"
                );
                // The original must remain byte-identical at every actual point.
                for q in art.nonpaper.coords().filter(|&q| art.nonpaper[q]) {
                    let (y, x) = (art.bounds.top + q.0, art.bounds.left + q.1);
                    ensure!(
                        all_destinations.insert((y as i32, x as i32)),
                        "Independent source sprite destinations overlap"
                    );
                    let old = source.pixel(x, y).unwrap();
                    let unchanged = match plan {
                        RenderPlan::Unchanged => true,
                        RenderPlan::Indexed(p) => {
                            p.pixels.width == source.width
                                && p.pixels.height == source.height
                                && Some(p.pixels[(y, x)]) == old.index
                        }
                        RenderPlan::Direct { pixels, .. } => {
                            pixels.width == source.width
                                && pixels.height == source.height
                                && pixels[(y, x)] == old.rgba
                        }
                    };
                    ensure!(unchanged,"Original sprite was changed without a complete independently sourced placement witness");
                }
            } else {
                ensure!(found.len()==art.nonpaper.data.iter().filter(|&&v|v).count(),"Original sprite placement does not preserve every actual nonpaper source point");
            }
        }
    }
    Ok(())
}

fn margin_allowed(source: &SourceRaster, p: &FieldNativeProof, x: usize, y: usize) -> bool {
    if !p.frame.contains(x, y) || p.bounds.contains(x, y) {
        return false;
    }
    let xx = x.clamp(p.bounds.left, p.bounds.right - 1) - p.bounds.left;
    let yy = y.clamp(p.bounds.top, p.bounds.bottom - 1) - p.bounds.top;
    if p.primary[(yy, xx)] || p.shadow[(yy, xx)] || p.protected[(yy, xx)] {
        return false;
    }
    let Some(actual) = source.pixel(x, y) else {
        return false;
    };
    // Actual exposed original neighboring paper must equal the raw index or
    // RGBA of the independently observed paper, never merely similar RGB.
    actual == p.paper[(yy, xx)] && p.actual[(yy, xx)] == p.paper[(yy, xx)]
}
/// A matched cap family alone proves nothing about non-text decorations in
/// the center outside the vertically measured field. Resizing is safe only
/// where every such entire source row is one actual native color and the
/// target repeats that exact color. No arbitrary texture reconstruction.
fn outside_strip_rows(
    source: &SourceRaster,
    proof: &FieldNativeProof,
    new_width: usize,
    target: impl Fn(usize, usize) -> Result<PixelColor>,
) -> Result<()> {
    let l = proof.bounds.left;
    let right_cap = source.width - proof.bounds.right;
    ensure!(
        l < proof.bounds.right && new_width > l + right_cap,
        "Empty center strip"
    );
    for y in 0..source.height {
        if proof.bounds.top <= y && y < proof.bounds.bottom {
            continue;
        }
        let c = source.pixel(l, y).context("Original strip row missing")?;
        for x in l..proof.bounds.right {
            ensure!(source.pixel(x,y)==Some(c),"Legacy strip resize would consume non-text decoration outside certified text height");
        }
        for x in l..new_width - right_cap {
            ensure!(
                target(x, y)? == c,
                "Legacy strip resize changes independently retained outside-height paper"
            );
        }
    }
    Ok(())
}

fn writable_mask(
    source: &SourceRaster,
    plan: &RenderPlan,
    fields: &[(FreshWriteField, FieldNativeProof)],
    placements: &IndexMap<String, Value>,
    protected_roles: &[Rect],
) -> Result<Vec<bool>> {
    let mut allowed = vec![false; source.width * source.height];
    let mut protected = protected_roles.to_vec();
    for (f, p) in fields {
        if !plan.painted(id(&f.region)?) {
            protected.push(p.bounds);
        }
    }
    let expanded = match plan {
        RenderPlan::Indexed(p) => Some(&p.expanded),
        RenderPlan::Direct { expanded, .. } => Some(expanded),
        _ => None,
    };
    for (f, p) in fields {
        let owner = id(&f.region)?;
        if !plan.painted(owner) {
            continue;
        }
        ensure!(
            !fields
                .iter()
                .any(|(other, other_proof)| id(&other.region).ok() != Some(owner)
                    && p.bounds.left < other_proof.bounds.right
                    && other_proof.bounds.left < p.bounds.right
                    && p.bounds.top < other_proof.bounds.bottom
                    && other_proof.bounds.top < p.bounds.bottom),
            "Overlapping independently owned original fields cannot share writable authority"
        );
        for q in p.allowed.coords().filter(|&q| p.allowed[q]) {
            let (y, x) = (p.bounds.top + q.0, p.bounds.left + q.1);
            allowed[y * source.width + x] = true;
        }
        // Actual old measured text-space / placement and explicitly requested
        // layout overflow are necessary but not sufficient for writing.
        let mut areas = vec![];
        for field in ["text_space"] {
            if truth(&f.region[field]) {
                areas.push(physical_rect(&f.region[field], p.scale)?);
            }
        }
        if let Some(setting) = placements.get(owner) {
            areas.push(physical_rect(&setting["bounds"], p.scale)?);
        }
        if let Some(exp) = expanded.and_then(|v| v.get(owner)) {
            areas.push(physical_rect(&json!(exp), p.scale)?);
        }
        for a in areas {
            ensure!(
                p.frame.contains_rect(a),
                "Old target layout crosses independently measured frame"
            );
            for y in a.top..a.bottom {
                for x in a.left..a.right {
                    // f788 limits is the physical source text box, not a
                    // separately measured left/right ownership rail. The
                    // original verified text_space, source paper, peer
                    // boundaries, and role masks authorize safe overflow.
                    if fields.iter().any(|(other, other_proof)| {
                        id(&other.region).ok() != Some(owner) && other_proof.bounds.contains(x, y)
                    }) {
                        continue;
                    }
                    if f.region["margin_obstacles"].as_array().is_some_and(|v| {
                        v.iter().any(|q| {
                            let yy = q[0].as_u64().unwrap_or(u64::MAX) as usize;
                            let a = q[1].as_u64().unwrap_or(u64::MAX) as usize;
                            let b = q[2].as_u64().unwrap_or(0) as usize;
                            y / p.scale == yy && a <= x / p.scale && x / p.scale < b
                        })
                    }) {
                        continue;
                    }
                    if margin_allowed(source, p, x, y) {
                        allowed[y * source.width + x] = true;
                    }
                }
            }
        }
    }
    for (_, p) in fields {
        for q in p.protected.coords().filter(|&q| p.protected[q]) {
            allowed[(p.bounds.top + q.0) * source.width + p.bounds.left + q.1] = false;
        }
    }
    for b in protected {
        if !b.within(source.width, source.height) {
            anyhow::bail!("Protected source rectangle outside actual original");
        }
        for y in b.top..b.bottom {
            for x in b.left..b.right {
                allowed[y * source.width + x] = false;
            }
        }
    }
    Ok(allowed)
}

fn direct_color(physical: &DecodedBitmap, p: Rgba) -> Rgba {
    // RGB/L old numeric previews have no explicit alpha channel. Preserve the
    // original native PNG key's actual meaning instead of re-encoding it away.
    match (&physical.mode, &physical.transparency) {
        (Mode::Rgb, Transparency::RgbKey(key)) => [
            p[0],
            p[1],
            p[2],
            if p[..3].iter().map(|&v| v as u16).eq(key.iter().copied()) {
                0
            } else {
                255
            },
        ],
        (Mode::L, Transparency::GrayKey(key)) => {
            [p[0], p[1], p[2], if p[0] as u16 == *key { 0 } else { 255 }]
        }
        _ => p,
    }
}

fn encode_verified(
    source: &SourceRaster,
    src: &DecodedBitmap,
    plan: RenderPlan,
    fields: &[(FreshWriteField, FieldNativeProof)],
    placements: &IndexMap<String, Value>,
    protected: &[Rect],
    allow_resize: bool,
) -> Result<Vec<u8>> {
    art_payload(&plan, source, fields, placements)?;
    let old_pixels = || {
        (0..source.height)
            .flat_map(|y| (0..source.width).map(move |x| source.pixel(x, y).unwrap()))
            .collect::<Vec<_>>()
    };
    match plan {
        RenderPlan::Unchanged => Ok(source.original_bytes().to_vec()),
        RenderPlan::Indexed(ref p) if p.pixels.width != source.width => {
            ensure!(
                allow_resize
                    && fields.len() == 1
                    && protected.is_empty()
                    && p.pixels.height == source.height
                    && fields[0].0.region["kind"] == "banner"
                    && fields[0].1.frame == source.bounds()
                    && placements.is_empty(),
                "Unproven whole native strip resize"
            );
            let proof = &fields[0].1;
            ensure!(
                proof.inline_art.is_empty() && !proof.protected.data.contains(&true),
                "Protected original inline art or source in legacy fitted strip"
            );
            outside_strip_rows(source, proof, p.pixels.width, |x, y| {
                let i = p.pixels[(y, x)];
                let rgb = p
                    .colors
                    .get(i as usize)
                    .context("Indexed target strip row color missing")?;
                let alpha = source.palette.get(i as usize).map_or(255, |v| v[3]);
                Ok(PixelColor {
                    index: Some(i),
                    rgba: [rgb[0], rgb[1], rgb[2], alpha],
                })
            })?;
            source.encode_indexed_resize_plan(
                p.pixels.width,
                &p.pixels.data,
                &p.colors,
                &old_pixels(),
                [proof.bounds.left, source.width - proof.bounds.right],
            )
        }
        RenderPlan::Direct { ref pixels, .. } if pixels.width != source.width => {
            ensure!(
                allow_resize
                    && fields.len() == 1
                    && protected.is_empty()
                    && pixels.height == source.height
                    && fields[0].0.region["kind"] == "banner"
                    && fields[0].1.frame == source.bounds()
                    && placements.is_empty(),
                "Unproven whole truecolor strip resize"
            );
            let p = &fields[0].1;
            ensure!(
                p.inline_art.is_empty() && !p.protected.data.contains(&true),
                "Protected original inline art or source in legacy fitted strip"
            );
            outside_strip_rows(source, p, pixels.width, |x, y| {
                Ok(PixelColor {
                    index: None,
                    rgba: direct_color(src, pixels[(y, x)]),
                })
            })?;
            let colors = pixels
                .data
                .iter()
                .map(|&v| PixelColor {
                    rgba: direct_color(src, v),
                    index: None,
                })
                .collect::<Vec<_>>();
            source.encode_resized_strip(
                pixels.width,
                &old_pixels(),
                &colors,
                [p.bounds.left, source.width - p.bounds.right],
            )
        }
        RenderPlan::Indexed(ref p) => {
            ensure!(
                p.pixels.height == source.height && p.pixels.width == source.width,
                "Original indexed target size differs"
            );
            let allowed = writable_mask(source, &plan, fields, placements, protected)?;
            source.encode_indexed_plan(&p.pixels.data, &p.colors, &allowed)
        }
        RenderPlan::Direct { ref pixels, .. } => {
            ensure!(
                pixels.width == source.width
                    && pixels.height == source.height
                    && source.indices.is_none(),
                "Original direct target cannot replace native indexed source"
            );
            let allowed = writable_mask(source, &plan, fields, placements, protected)?;
            let mut edits = vec![];
            for q in pixels.coords() {
                let pos = q.0 * source.width + q.1;
                let color = direct_color(src, pixels[q]);
                if color != source.rgba[pos] {
                    ensure!(allowed[pos],"Old truecolor plan modifies a point outside independent source/target ownership");
                    edits.push(PixelEdit {
                        x: q.1,
                        y: q.0,
                        color: PixelColor {
                            rgba: color,
                            index: None,
                        },
                    });
                }
            }
            source.encode_patch(&edits)
        }
    }
}
/// Original rm_picture_text.draw_file retries from the untouched source after
/// a specific PictureLayoutError. Unlike the old writer, actual native source
/// proof/roles and outside/writable-domain checks are independently enforced.
pub(crate) fn guarded_render_asset(
    source: &SourceRaster,
    expected: &SourceIdentity,
    fresh_fields: &[FreshWriteField],
    atlases: &[Vec<Matrix<Rgb>>],
    glyphs: &GlyphTable,
    fit_width: bool,
    placements: &IndexMap<String, Value>,
    protected_roles: &[Rect],
    verified_banner_family: bool,
) -> Result<GuardedWrite> {
    guarded_render_asset_options(
        source,
        expected,
        fresh_fields,
        atlases,
        glyphs,
        fit_width,
        placements,
        protected_roles,
        verified_banner_family,
        false,
    )
}
/// The original-text redraw preview uses the same native authorization,
/// but is never emitted into the import transaction.
pub(crate) fn guarded_render_asset_options(
    source: &SourceRaster,
    expected: &SourceIdentity,
    fresh_fields: &[FreshWriteField],
    atlases: &[Vec<Matrix<Rgb>>],
    glyphs: &GlyphTable,
    fit_width: bool,
    placements: &IndexMap<String, Value>,
    protected_roles: &[Rect],
    verified_banner_family: bool,
    redraw_source: bool,
) -> Result<GuardedWrite> {
    ensure!(
        &source.identity(&expected.relative_path) == expected,
        "Fresh source identity changed"
    );
    let decoded = decode::load_image(source.original_bytes())?;
    let mut errors = IndexMap::new();
    let mut active = vec![];
    let mut blocked = protected_roles.to_vec();
    let mut seen = BTreeSet::new();
    for f in fresh_fields {
        let key = id(&f.region)?.to_owned();
        ensure!(seen.insert(key.clone()), "Duplicate fresh field identity");
        let result = (|| -> Result<FieldNativeProof> {
            let p = write_proof::verify_field_native(
                source,
                expected,
                &f.region,
                f.frame,
                protected_roles,
            )?;
            ensure!(
                p.region_sha256 == region_hash(&f.region)?,
                "Fresh native proof row identity differs"
            );
            verify_source_effect_closure(source, &p, &f.region)?;
            if redraw_source
                || f.text != f.region["text"].as_str().unwrap_or("")
                || placements.contains_key(&key)
            {
                ensure!(
                    p.primary
                        .coords()
                        .all(|q| !(p.primary[q] || p.shadow[q]) || p.allowed[q]),
                    "Original source stroke or shadow reaches an independent protected role"
                );
            }
            Ok(p)
        })();
        match result {
            Ok(p) => active.push((f.clone(), p)),
            Err(e) => {
                let b = row_box(&f.region, f.region["scale"].as_u64().unwrap_or(1) as usize)
                    .ok()
                    .filter(|b| b.within(source.width, source.height))
                    .unwrap_or_else(|| source.bounds());
                blocked.push(b);
                errors.insert(key, e.to_string());
            }
        }
    }
    loop {
        if !active.iter().any(|(f, _)| {
            redraw_source
                || f.text != f.region["text"].as_str().unwrap_or("")
                || placements.contains_key(f.region["picture_id"].as_str().unwrap_or(""))
        }) {
            return Ok(GuardedWrite {
                bytes: None,
                errors,
            });
        }
        let entries = active
            .iter()
            .map(|(f, _)| (f.region.clone(), f.text.clone()))
            .collect::<Vec<_>>();
        let active_places = placements
            .iter()
            .filter(|(k, _)| {
                active
                    .iter()
                    .any(|(f, _)| id(&f.region).ok() == Some(k.as_str()))
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<IndexMap<_, _>>();
        let plan = match renderer::render_asset(
            &decoded,
            &entries,
            atlases,
            glyphs,
            fit_width,
            redraw_source,
            &active_places,
            None,
        ) {
            Ok(p) => p,
            Err(e) => {
                if let Some(err) = e.downcast_ref::<PaintError>() {
                    if let Some(i) = active
                        .iter()
                        .position(|(f, _)| id(&f.region).ok() == Some(err.picture_id.as_str()))
                    {
                        let (_, p) = active.remove(i);
                        blocked.push(p.bounds);
                        errors.insert(err.picture_id.clone(), err.to_string());
                        continue;
                    }
                }
                return Err(e);
            }
        };
        // A format/art/owner proof failure is not an old layout error that
        // can be ignored: never publish a partially unauthorized plan.
        let out = encode_verified(
            source,
            &decoded,
            plan,
            &active,
            &active_places,
            &blocked,
            fit_width && verified_banner_family,
        )?;
        return Ok(GuardedWrite {
            bytes: Some(out),
            errors,
        });
    }
}

#[cfg(test)]
mod oracle_tests {
    use super::*;
    use crate::legacy_picture::target_glyph::{Glyph, GlyphKey};
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    fn bytes(v: &Value) -> Vec<u8> {
        STANDARD.decode(v["data"].as_str().unwrap()).unwrap()
    }
    #[test]
    #[ignore = "requires independently generated original f788 full render/source oracle"]
    fn original_numeric_successes_through_independent_native_write_gate() {
        let oracle: Value = serde_json::from_slice(
            &std::fs::read(std::env::var_os("WINDY_F788_RENDER_ORACLE").unwrap()).unwrap(),
        )
        .unwrap();
        let mut glyphs = GlyphTable::new();
        for r in oracle["target_glyphs"].as_array().unwrap() {
            let k = &r[0];
            let c = |v: &Value| v.as_str().unwrap().chars().next().unwrap();
            let key = if k.is_array() {
                GlyphKey::Sized(k[0].as_u64().unwrap() as usize, c(&k[1]))
            } else {
                GlyphKey::Default(c(k))
            };
            let d = &r[1];
            let n = |v: &Value| v.as_i64().unwrap() as i32;
            glyphs.insert(
                key,
                Glyph {
                    advance: n(&d[0]),
                    dx: n(&d[1]),
                    dy: n(&d[2]),
                    width: d[3].as_u64().unwrap() as usize,
                    height: d[4].as_u64().unwrap() as usize,
                    bits: d[5].as_str().unwrap().as_bytes().to_vec(),
                },
            );
        }
        let mut actual_positive = BTreeSet::new();
        let mut rejected = vec![];
        let mut no_change = 0;
        let mut old_errors = 0;
        for c in oracle["cases"].as_array().unwrap() {
            let name = c["name"].as_str().unwrap();
            let src = write_proof::tests::encode_source(&c["source"]).unwrap();
            let old = &c["expected"];
            let rows = c["regions"].as_array().unwrap();
            let identity = src.identity(rows[0]["file"].as_str().unwrap());
            let fields = rows
                .iter()
                .cloned()
                .zip(c["target_text"].as_array().unwrap().iter())
                .map(|(region, t)| {
                    let frame = if region["grid"].is_array() {
                        FieldFrame::Grid {
                            columns: region["grid"][0].as_u64().unwrap() as usize,
                            rows: region["grid"][1].as_u64().unwrap() as usize,
                            frame: region["frame"].as_u64().unwrap() as usize,
                        }
                    } else {
                        FieldFrame::Whole
                    };
                    FreshWriteField {
                        region,
                        text: t.as_str().unwrap().into(),
                        frame,
                    }
                })
                .collect::<Vec<_>>();
            let atlases: Vec<Vec<Matrix<Rgb>>> = c["atlases"]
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
                serde_json::from_value(c["placements"].clone()).unwrap();
            let fit = c["fit_width"].as_bool().unwrap();
            // Original render_asset oracle includes preview redraw_source=true,
            // whereas old draw_file import intentionally has redraw_source only
            // for explicit placement. Test imports for genuine requested edits.
            if c["redraw_source"].as_bool() == Some(true)
                && fields
                    .iter()
                    .all(|f| f.text == f.region["text"].as_str().unwrap())
                && placements.is_empty()
            {
                continue;
            }
            if name == "banner_shrink" {
                let r = row_box(
                    &fields[0].region,
                    fields[0].region["scale"].as_u64().unwrap_or(1) as usize,
                )
                .unwrap();
                assert!(r.top > 0);
                let x = r.left + r.width() / 2;
                let original = src.pixel(x, 0).unwrap();
                let (i, &color) = src
                    .palette
                    .iter()
                    .enumerate()
                    .find(|(_, p)| **p != original.rgba && p[3] == 255)
                    .unwrap();
                let altered = SourceRaster::from_bytes(
                    src.encode_patch(&[PixelEdit {
                        x,
                        y: 0,
                        color: PixelColor {
                            rgba: color,
                            index: Some(i as u8),
                        },
                    }])
                    .unwrap(),
                )
                .unwrap();
                let id = altered.identity(rows[0]["file"].as_str().unwrap());
                let decorated = guarded_render_asset(
                    &altered,
                    &id,
                    &fields,
                    &atlases,
                    &glyphs,
                    fit,
                    &placements,
                    &[],
                    fit,
                );
                assert!(
                    decorated.is_err(),
                    "A real non-text center decoration was authorized to resize"
                );
                assert!(decorated
                    .unwrap_err()
                    .to_string()
                    .contains("non-text decoration"));
            }
            if name == "controlled_region_4" {
                let decoded = decode::load_image(src.original_bytes()).unwrap();
                let entries = fields
                    .iter()
                    .map(|f| (f.region.clone(), f.text.clone()))
                    .collect::<Vec<_>>();
                let mut numeric = renderer::render_asset(
                    &decoded,
                    &entries,
                    &atlases,
                    &glyphs,
                    fit,
                    false,
                    &placements,
                    None,
                )
                .unwrap();
                let proof = write_proof::verify_field_native(
                    &src,
                    &identity,
                    &fields[0].region,
                    fields[0].frame,
                    &[],
                )
                .unwrap();
                let owned = vec![(fields[0].clone(), proof)];
                if let RenderPlan::Indexed(plan) = &mut numeric {
                    let pair = (0..plan.art_checks.len())
                        .find_map(|i| {
                            (i + 1..plan.art_checks.len())
                                .find(|&j| {
                                    plan.art_checks[i].owner == plan.art_checks[j].owner
                                        && plan.art_checks[i].number == plan.art_checks[j].number
                                        && plan.art_checks[i].value == plan.art_checks[j].value
                                        && (plan.art_checks[i].x, plan.art_checks[i].y)
                                            != (plan.art_checks[j].x, plan.art_checks[j].y)
                                })
                                .map(|j| (i, j))
                        })
                        .unwrap();
                    let (a, b) = pair;
                    let (ax, ay) = (plan.art_checks[a].x, plan.art_checks[a].y);
                    let (bx, by) = (plan.art_checks[b].x, plan.art_checks[b].y);
                    plan.art_checks[a].x = bx;
                    plan.art_checks[a].y = by;
                    plan.art_checks[b].x = ax;
                    plan.art_checks[b].y = ay;
                } else {
                    panic!("Actual original inline art fixture was not indexed");
                }
                assert!(
                    numeric.verify_original_art().is_ok(),
                    "Swapping equal-color sites must not change the old numeric canvas"
                );
                assert!(
                    art_payload(&numeric, &src, &owned, &placements).is_err(),
                    "Equal colors did not preserve a whole rigid source-art pattern"
                );
            }
            let result = guarded_render_asset(
                &src,
                &identity,
                &fields,
                &atlases,
                &glyphs,
                fit,
                &placements,
                &[],
                fit,
            );
            match result {
                Ok(v) if !c["error"].is_null() => {
                    if let Some(ref bytes) = v.bytes {
                        let out = SourceRaster::from_bytes(bytes.clone()).unwrap();
                        assert!(
                            !v.errors.is_empty(),
                            "old failed sibling would otherwise be concealed"
                        );
                        assert!(out.width > 0);
                    } else {
                        assert!(
                            !v.errors.is_empty()
                                || fields
                                    .iter()
                                    .all(|f| f.text == f.region["text"].as_str().unwrap())
                        );
                    }
                    old_errors += 1;
                    eprintln!(
                        "GATE old error {name} retries or refuses {}",
                        v.errors.len()
                    );
                }
                Ok(v) => {
                    if let Some(raw) = v.bytes {
                        let out = SourceRaster::from_bytes(raw).unwrap();
                        let expected = write_proof::tests::encode_source(old).unwrap();
                        assert!(
                            v.errors.is_empty(),
                            "Unexpected partial success {name}: {:?}",
                            v.errors
                        );
                        assert_eq!(
                            (out.width, out.height),
                            (expected.width, expected.height),
                            "{name}"
                        );
                        assert_eq!(out.indices, expected.indices, "{name} raw indices");
                        assert_eq!(out.palette, expected.palette, "{name} palette");
                        assert_eq!(out.rgba, expected.rgba, "{name} actual RGBA");
                        actual_positive.insert(name.to_owned());
                        eprintln!("GATE accepted {name}");
                    } else if !v.errors.is_empty() {
                        rejected.push((name.to_owned(), format!("{:?}", v.errors)));
                        eprintln!("GATE rejected {name} {:?}", v.errors);
                    } else {
                        no_change += 1;
                        eprintln!("GATE unchanged {name}");
                    }
                }
                Err(e) => {
                    if c["error"].is_null() {
                        rejected.push((name.to_owned(), e.to_string()));
                        eprintln!("GATE rejected {name}: {e}");
                    } else {
                        old_errors += 1;
                        eprintln!("GATE old error {name}: {e}");
                    }
                }
            }
        }
        eprintln!("GATE actual old positive native output {:?}; unchanged {no_change}, safety refused {:?}, old errors {old_errors}",actual_positive,rejected);
        for name in [
            "banner_expand",
            "banner_shrink",
            "controlled_paragraph_reflow",
            "controlled_region_0",
            "controlled_region_1",
            "controlled_region_11",
            "controlled_region_17",
            "controlled_region_2",
            "controlled_region_3",
            "controlled_region_4",
            "controlled_region_7",
            "controlled_region_9",
            "controlled_vertical_run",
            "explicit_recolor_same_letters",
            "local_truecolor_frame",
            "natural_vertical",
            "opaque_index_zero_translation",
            "palette_capacity_retry_actual_style",
            "scaled_native",
            "short_translation",
            "siblings_two_changed",
            "truecolor_RGB",
            "truecolor_RGBA",
        ] {
            assert!(
                actual_positive.contains(name),
                "Expected independently proved real old positive {name}"
            );
        }
        // These are not merely visually different. The original plans
        // relabel three/five unchanged RGBA pixels to another native index,
        // or consume actual independent protected source ink.
        for name in ["native_alias_translate", "native_trns_translate"] {
            assert!(
                rejected
                    .iter()
                    .any(|(n, e)| n == name && e.contains("equal-RGBA native index")),
                "{name}"
            );
        }
        assert!(rejected
            .iter()
            .any(|(n, e)| n == "controlled_region_8" && e.contains("protected role")));
    }
}
