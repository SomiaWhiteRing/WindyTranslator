//! Independent immutable physical-source write proof for an original f788
//! freshly recognized field. This does not recognize, change region output,
//! choose a new background, or approve a translated pixel plan. The caller
//! binds the fresh region to the current resource and independent frame use.
use super::{
    bitmap, decode, layout,
    native_source::SourceRaster,
    native_source_types::{PixelColor, Rect, SourceIdentity},
    types::Matrix,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Independent current frame usage, never inferred from a supplied field row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldFrame {
    Whole,
    Grid {
        columns: usize,
        rows: usize,
        frame: usize,
    },
}
/// Complete actual original inline-art slot, physically sourced before any
/// target glyph placement. The independent destination checker may compare
/// every non-paper original native index/RGBA value at its new location.
#[derive(Debug, Clone)]
pub(crate) struct FieldInlineArt {
    pub number: usize,
    pub bounds: Rect,
    pub actual: Matrix<PixelColor>,
    pub paper: Matrix<PixelColor>,
    pub nonpaper: Matrix<bool>,
}
#[derive(Debug, Clone)]
pub(crate) struct FieldNativeProof {
    pub bounds: Rect,
    pub frame: Rect,
    pub scale: usize,
    /// Exact physical original main and source-effect masks, relative to bounds.
    pub primary: Matrix<bool>,
    pub shadow: Matrix<bool>,
    /// Original raster identity and old reconstructed paper, per physical pixel.
    /// P pixels retain exact native index as well as RGBA; truecolor pixels
    /// contain no fabricated native index.
    pub actual: Matrix<PixelColor>,
    pub paper: Matrix<PixelColor>,
    /// Only this field's physical rectangle intersected with original limits,
    /// minus all original preserved and independently protected role pixels.
    /// No automatic margin/overflow or target glyph is authorized here.
    pub allowed: Matrix<bool>,
    pub protected: Matrix<bool>,
    pub source: SourceIdentity,
    pub region_sha256: String,
    pub inline_art: Vec<FieldInlineArt>,
}
fn usize_v(v: &Value) -> Result<usize> {
    Ok(usize::try_from(v.as_u64().context(
        "fresh source geometry missing or non-positive integral",
    )?)?)
}
fn bool_v(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_u64().is_some_and(|n| n != 0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(a) => !a.is_empty(),
        Value::String(s) => !s.is_empty(),
    }
}
fn rect(l: usize, t: usize, w: usize, h: usize) -> Result<Rect> {
    let r = Rect::new(
        l,
        t,
        l.checked_add(w).context("source x overflow")?,
        t.checked_add(h).context("source y overflow")?,
    );
    ensure!(r.valid(), "empty fresh source field");
    Ok(r)
}
fn logical_to_physical(b: Rect, s: usize) -> Result<Rect> {
    Ok(Rect::new(
        b.left.checked_mul(s).context("source scale overflow")?,
        b.top.checked_mul(s).context("source scale overflow")?,
        b.right.checked_mul(s).context("source scale overflow")?,
        b.bottom.checked_mul(s).context("source scale overflow")?,
    ))
}
fn frame_bounds(source: &SourceRaster, frame: FieldFrame, region: &Value) -> Result<Rect> {
    match frame {
        FieldFrame::Whole => {
            ensure!(
                !bool_v(&region["grid"]) && !bool_v(&region["frame"]),
                "fresh row does not refer to independently proven whole image"
            );
            Ok(source.bounds())
        }
        FieldFrame::Grid {
            columns,
            rows,
            frame,
        } => {
            ensure!(
                columns > 0
                    && rows > 0
                    && source.width % columns == 0
                    && source.height % rows == 0
                    && frame > 0
                    && frame
                        <= columns
                            .checked_mul(rows)
                            .context("frame grid extent overflow")?,
                "actual frame grid does not divide original source"
            );
            ensure!(
                region["grid"].as_array().is_some_and(|g| g.len() == 2)
                    && usize_v(&region["grid"][0])? == columns
                    && usize_v(&region["grid"][1])? == rows
                    && usize_v(&region["frame"])? == frame,
                "fresh row frame differs from actual frame usage"
            );
            let (w, h) = (source.width / columns, source.height / rows);
            rect((frame - 1) % columns * w, (frame - 1) / columns * h, w, h)
        }
    }
}
fn unpack_exact_mask(v: &Value, count: usize) -> Result<Vec<bool>> {
    let data = layout::unpack_pixels(v)?;
    ensure!(
        data.len() == count.div_ceil(8),
        "fresh source packed mask byte length differs"
    );
    if count % 8 != 0 {
        ensure!(
            data.last()
                .is_some_and(|&b| b & ((1 << (8 - count % 8)) - 1) == 0),
            "nonzero padding outside every source slot"
        );
    }
    Ok((0..count)
        .map(|i| data[i / 8] & (1 << (7 - i % 8)) != 0)
        .collect())
}
fn packed_layers(
    region: &Value,
    w: usize,
    h: usize,
) -> Result<(
    Matrix<bool>,
    Matrix<Option<u8>>,
    Matrix<bool>,
    Matrix<Option<u8>>,
    Matrix<u8>,
)> {
    let lines = region["advances"]
        .as_array()
        .context("fresh source advances absent")?
        .len();
    ensure!(lines > 0, "empty source layout");
    let slot_rows = lines.checked_mul(16).context("source slot rows overflow")?;
    let slots = slot_rows.checked_mul(w).context("source slots overflow")?;
    ensure!(
        slots <= 64 * 1024 * 1024,
        "source mask extent exceeds immutable physical limit"
    );
    let pitch = region
        .get("row_pitch")
        .map(usize_v)
        .transpose()?
        .unwrap_or(16);
    ensure!(pitch > 0, "zero fresh source row pitch");
    let starts = if let Some(starts) = region.get("source_baselines") {
        let starts = starts
            .as_array()
            .context("invalid explicit source baselines")?
            .iter()
            .map(usize_v)
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            region.get("source_background").is_some() && starts.len() == lines,
            "explicit source baseline/background pairing invalid"
        );
        starts
    } else {
        ensure!(
            region.get("source_background").is_none(),
            "explicit source background without baselines"
        );
        (0..lines)
            .map(|i| i.checked_mul(pitch).context("source baselines overflow"))
            .collect::<Result<Vec<_>>>()?
    };
    ensure!(
        starts[0] == 0 && starts.windows(2).all(|p| p[0] < p[1]) && starts.iter().all(|&y| y < h),
        "fresh source baselines do not map distinct rows"
    );
    let body = unpack_exact_mask(&region["ink"], slots)?;
    let ink_palette = layout::unpack_pixels(&region["ink_palette"])?;
    ensure!(
        body.iter().filter(|&&b| b).count() == ink_palette.len() && !ink_palette.is_empty(),
        "fresh source complete primary palette length differs"
    );
    let shade = region
        .get("shadow")
        .and_then(Value::as_u64)
        .map(u8::try_from)
        .transpose()?;
    ensure!(
        region["shadow"].is_null() || shade.is_some(),
        "invalid fresh source shade palette code"
    );
    let shadows = if shade.is_some() {
        unpack_exact_mask(
            region
                .get("source_shadow")
                .context("fresh source shadow mask missing")?,
            slots,
        )?
    } else {
        ensure!(
            region.get("source_shadow").is_none() && region.get("source_shadow_colors").is_none(),
            "shadow evidence without shade"
        );
        vec![false; slots]
    };
    let shadow_count = shadows.iter().filter(|&&b| b).count();
    let shade_colors = if let Some(v) = region.get("source_shadow_colors") {
        let c = layout::unpack_pixels(v)?;
        ensure!(
            c.len() == shadow_count,
            "fresh source effect palette length differs"
        );
        c
    } else {
        vec![shade.unwrap_or(0); shadow_count]
    };
    let paper = layout::source_paper(region)?;
    ensure!(
        paper.height == h && (paper.width == w || paper.width == 1),
        "fresh source paper geometry differs"
    );
    // Original background stores 16 rows per measured line. Check every
    // repeated/clamped slot against the physical reconstructed backing, not
    // just the rows retained by source_paper.
    let bytes = layout::unpack_pixels(&region["background"])?;
    ensure!(
        bytes.len() % slot_rows == 0,
        "fresh source background tile shape"
    );
    let bg_width = bytes.len() / slot_rows;
    ensure!(
        bg_width == w || bg_width == 1,
        "fresh source background tile width"
    );
    let mut bg = Matrix::filled(w, h, 0u8);
    for y in 0..h {
        for x in 0..w {
            bg[(y, x)] = paper[(y, if paper.width == 1 { 0 } else { x })];
        }
    }
    let mut primary = Matrix::filled(w, h, false);
    let mut shadow = Matrix::filled(w, h, false);
    let mut pidx = Matrix::filled(w, h, None);
    let mut sidx = Matrix::filled(w, h, None);
    let mut pi = 0;
    let mut si = 0;
    for i in 0..slots {
        let y_slot = i / w;
        let x = i % w;
        let y = starts[y_slot / 16]
            .checked_add(y_slot % 16)
            .context("source row mapping overflow")?;
        let sampled = y.min(h - 1);
        let bg_slot = bytes[y_slot * bg_width + if bg_width == 1 { 0 } else { x }];
        ensure!(
            bg_slot == bg[(sampled, x)],
            "duplicate/clamped source paper slot contradicts physical base"
        );
        if body[i] {
            ensure!(
                y < h,
                "source primary escapes actual physical row into padded slot"
            );
            let code = ink_palette[pi];
            pi += 1;
            ensure!(
                pidx[(y, x)].is_none_or(|old| old == code),
                "overlapping source primary slot disagrees"
            );
            pidx[(y, x)] = Some(code);
            primary[(y, x)] = true;
        }
        if shadows[i] {
            ensure!(
                y < h,
                "source effect escapes actual physical row into padded slot"
            );
            let code = shade_colors[si];
            si += 1;
            ensure!(
                sidx[(y, x)].is_none_or(|old| old == code),
                "overlapping source effect slot disagrees"
            );
            sidx[(y, x)] = Some(code);
            shadow[(y, x)] = true;
        }
    }
    ensure!(
        pi == ink_palette.len() && si == shade_colors.len(),
        "source layer palette not consumed exactly"
    );
    for p in primary.coords() {
        if let (Some(a), Some(b)) = (pidx[p], sidx[p]) {
            ensure!(
                a == b,
                "overlapping source primary/effect identities differ"
            );
        }
    }
    Ok((primary, pidx, shadow, sidx, bg))
}
/// Full old source-layer evidence, independently mapped back to the immutable
/// physical image. The returned allow mask is deliberately field-local.
pub(crate) fn verify_field_native(
    source: &SourceRaster,
    expected: &SourceIdentity,
    region: &Value,
    frame: FieldFrame,
    protected_roles: &[Rect],
) -> Result<FieldNativeProof> {
    let lease = source.verified()?;
    ensure!(
        &source.identity(&expected.relative_path) == expected,
        "immutable original source identity changed"
    );
    ensure!(
        region["file"].as_str() == Some(expected.relative_path.as_str()),
        "fresh row resource differs from current original identity"
    );
    let real_frame = frame_bounds(source, frame, region)?;
    let whole = matches!(frame, FieldFrame::Whole);
    let decoded = decode::load_image(source.original_bytes())?;
    ensure!(
        decoded.rgba.width == source.width && decoded.rgba.height == source.height,
        "old decoder/current immutable original geometry differs"
    );
    let scale = usize_v(&region["scale"])?;
    let (x, y, w, h) = (
        usize_v(&region["x"])?,
        usize_v(&region["y"])?,
        usize_v(&region["width"])?,
        usize_v(&region["height"])?,
    );
    let b = logical_to_physical(rect(x, y, w, h)?, scale)?;
    ensure!(
        real_frame.contains_rect(b),
        "original fresh field crosses actual source frame"
    );
    let limits = region["limits"]
        .as_array()
        .context("fresh original limits missing")?;
    ensure!(limits.len() == 4, "invalid original field limits");
    let limits = logical_to_physical(
        Rect::new(
            usize_v(&limits[0])?,
            usize_v(&limits[1])?,
            usize_v(&limits[2])?,
            usize_v(&limits[3])?,
        ),
        scale,
    )?;
    ensure!(
        real_frame.contains_rect(limits),
        "fresh original limits cross actual source frame"
    );
    // For an unframed high-colour band the temporary palette has
    // field-local indices. Keep the real frame and every ownership check
    // in original coordinates, including the independent native comparison.
    let local = region["truecolor_band"] == true;
    let scope = if local {
        ensure!(
            whole
                && scale == 1
                && b == limits
                && region["kind"] == "fixed"
                && region.get("text_space").is_none()
                && super::residual_truecolor::over_palette(&decoded),
            "invalid truecolour band source or geometry"
        );
        b
    } else {
        real_frame
    };
    let scoped = if whole && !local {
        decoded
    } else {
        decode::crop_image(&decoded, scope.xyxy())?
    };
    let old = bitmap::raster(&scoped, whole && !local)?
        .context("fresh reader's original local/native indexed palette unavailable")?;
    let view = lease.view(scope, whole && !local)?;
    ensure!(
        scale > 0
            && scale == old.scale as usize
            && scale == view.transform.scale
            && old.pixels.width == view.width
            && old.pixels.height == view.height,
        "fresh row scale differs from exact old/current original projection"
    );
    ensure!(
        view.indices.as_deref() == Some(old.pixels.data.as_slice()),
        "old local/native source indices differ from exact physical source projection"
    );
    ensure!(
        view.palette.len() == old.palette.len()
            && view
                .palette
                .iter()
                .zip(&old.palette)
                .all(|(a, b)| a[..3] == b[..]),
        "old source local/native RGB palette differs from physical projection"
    );
    let (pbody, pidx, pshadow, sidx, paper_idx) = packed_layers(region, w, h)?;
    let blank = PixelColor {
        rgba: [0; 4],
        index: None,
    };
    let mut actual = Matrix::filled(b.width(), b.height(), blank);
    let mut paper = actual.clone();
    let mut primary = Matrix::filled(b.width(), b.height(), false);
    let mut shadow = primary.clone();
    let mut protected = primary.clone();
    let mut allowed = primary.clone();
    // Protected original points are actual [dx,dy] source-cell offsets. Role
    // rectangles are already independently identified in physical coordinates.
    let mut preserved = BTreeSet::<(usize, usize)>::new();
    if let Some(v) = region.get("preserved_pixels") {
        for q in v
            .as_array()
            .context("invalid original preserved positions")?
        {
            ensure!(
                q.as_array().is_some_and(|a| a.len() == 2),
                "invalid preserved coordinate"
            );
            let (px, py) = (usize_v(&q[0])?, usize_v(&q[1])?);
            ensure!(
                px < w && py < h,
                "preserved source pixel outside original field"
            );
            preserved.insert((py, px));
        }
    }
    for &r in protected_roles {
        ensure!(
            r.within(source.width, source.height),
            "independent protection outside original source"
        );
    }
    let code = |i: u8| -> Result<PixelColor> {
        Ok(PixelColor {
            rgba: *view
                .palette
                .get(i as usize)
                .context("fresh source code absent from actual original palette")?,
            index: view.native_indexed.then_some(i),
        })
    };
    let mut exposed = BTreeMap::<[u8; 4], BTreeSet<Option<u8>>>::new();
    for (ly, lx) in pbody.coords() {
        let background = code(paper_idx[(ly, lx)])?;
        let pexpected = pidx[(ly, lx)].map(code).transpose()?;
        let sexpected = sidx[(ly, lx)].map(code).transpose()?;
        for iy in 0..scale {
            for ix in 0..scale {
                let (px, py) = (b.left + lx * scale + ix, b.top + ly * scale + iy);
                let q = (ly * scale + iy, lx * scale + ix);
                let real = source
                    .pixel(px, py)
                    .context("physical original source pixel absent")?;
                let block_protected = preserved.contains(&(ly, lx))
                    || protected_roles.iter().any(|r| r.contains(px, py));
                // Validate actual source projection in every physical subcell,
                // not merely sampled top-left or same visible RGB.
                let vy = (py - scope.top) / scale;
                let vx = (px - scope.left) / scale;
                ensure!(
                    view.pixel(vx, vy) == Some(real),
                    "original scale cell is not physically identical"
                );
                if let Some(v) = pexpected {
                    ensure!(
                        v == real,
                        "fresh source primary mask/code does not match actual pixels"
                    );
                }
                if let Some(v) = sexpected {
                    ensure!(
                        v == real,
                        "fresh source effect mask/code does not match actual pixels"
                    );
                }
                if pexpected.is_none() && sexpected.is_none() && !block_protected {
                    ensure!(
                        background == real,
                        "fresh source exposed paper does not match actual native/RGBA pixels"
                    );
                    exposed.entry(real.rgba).or_default().insert(real.index);
                }
                if pexpected.is_some() || sexpected.is_some() {
                    ensure!(
                        background.rgba != real.rgba || block_protected,
                        "source layer indistinguishable from reconstructed paper"
                    );
                }
                actual[q] = real;
                paper[q] = background;
                primary[q] = pbody[(ly, lx)];
                shadow[q] = pshadow[(ly, lx)];
                protected[q] = block_protected;
                allowed[q] = limits.contains(px, py) && !block_protected;
            }
        }
    }
    // Hidden backing cannot be justified by a palette RGB label alone. A
    // source paper color must have an independent physically exposed witness
    // of its exact native identity (or exact RGBA on a non-indexed source).
    // If visible witnesses use different native IDs for equal RGBA, the
    // hidden index is ambiguous: refuse this write proof instead of guessing.
    for q in primary.coords() {
        if (primary[q] || shadow[q]) && !protected[q] {
            let c = paper[q];
            let witness = exposed
                .get(&c.rgba)
                .context("hidden source paper has no physically exposed witness")?;
            ensure!(
                witness.len() == 1 && witness.contains(&c.index),
                "hidden source paper native index is ambiguous or unwitnessed"
            );
        }
    }
    let mut inline_art = vec![];
    if let Some(slots) = region.get("inline_art") {
        let rows = region["advances"]
            .as_array()
            .context("missing original art rows")?
            .len();
        let pitch = region
            .get("row_pitch")
            .map(usize_v)
            .transpose()?
            .unwrap_or(16);
        ensure!(pitch > 0, "invalid original art baseline pitch");
        for (n, slot) in slots
            .as_array()
            .context("invalid original inline art list")?
            .iter()
            .enumerate()
        {
            let slot = slot
                .as_array()
                .context("invalid original inline art slot")?;
            ensure!(
                slot.len() == 2 || slot.len() == 3,
                "invalid source inline-art coordinate count"
            );
            let start = usize_v(&slot[0])?;
            let width = usize_v(&slot[1])?;
            let row = if slot.len() == 3 {
                usize_v(&slot[2])?
            } else {
                0
            };
            ensure!(
                row < rows && width > 0 && start.checked_add(width).is_some_and(|r| r <= w),
                "source art slot escapes fresh field"
            );
            // f788 render._source_inline_glyphs uses the original physical
            // source baseline (if irregular) and exactly min(pitch,h-offset).
            let offset = if let Some(base) = region.get("source_baselines") {
                usize_v(&base[row])?
            } else {
                row.checked_mul(pitch)
                    .context("source art baseline overflow")?
            };
            ensure!(offset < h, "source art baseline outside original field");
            let height = pitch.min(h - offset);
            let rel = Rect::new(
                start * scale,
                offset * scale,
                (start + width) * scale,
                (offset + height) * scale,
            );
            let physical = Rect::new(
                b.left + rel.left,
                b.top + rel.top,
                b.left + rel.right,
                b.top + rel.bottom,
            );
            ensure!(
                b.contains_rect(physical),
                "source art physical extent escapes fresh field"
            );
            ensure!(
                inline_art
                    .iter()
                    .all(|old: &FieldInlineArt| old.bounds.intersect(physical).is_none()),
                "source art slots overlap physical original payload"
            );
            let to_rect = rel.xyxy().map(|v| v as i32);
            let a = actual.crop(to_rect);
            let p = paper.crop(to_rect);
            let nonpaper = Matrix::new(
                rel.width(),
                rel.height(),
                a.data.iter().zip(&p.data).map(|(a, p)| a != p).collect(),
            )?;
            ensure!(
                nonpaper.data.iter().any(|&v| v),
                "inline-art slot has no actual original payload"
            );
            for (ly, lx) in nonpaper.coords() {
                if nonpaper[(ly, lx)] {
                    let q = (rel.top + ly, rel.left + lx);
                    ensure!(
                        primary[q] || shadow[q] || protected[q],
                        "source inline-art payload outside original layer/protection evidence"
                    );
                }
            }
            inline_art.push(FieldInlineArt {
                number: n + 1,
                bounds: physical,
                actual: a,
                paper: p,
                nonpaper,
            });
        }
    }
    let region_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(region)?));
    Ok(FieldNativeProof {
        bounds: b,
        frame: real_frame,
        scale,
        primary,
        shadow,
        actual,
        paper,
        allowed,
        protected,
        source: expected.clone(),
        region_sha256,
        inline_art,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::json;
    fn raw(v: &Value) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(v["data"].as_str().unwrap())
            .unwrap()
    }
    pub(crate) fn encode_source(v: &Value) -> Result<SourceRaster> {
        let (w, h) = (usize_v(&v["width"])?, usize_v(&v["height"])?);
        let mut bytes = vec![];
        {
            let mut enc = png::Encoder::new(&mut bytes, w as u32, h as u32);
            enc.set_depth(png::BitDepth::Eight);
            match v["mode"].as_str().unwrap() {
                "P" => {
                    enc.set_color(png::ColorType::Indexed);
                    let palette: Vec<u8> = serde_json::from_value(v["palette"].clone())?;
                    enc.set_palette(palette.clone());
                    let tr = &v["transparency"];
                    if let Some(i) = tr.as_u64() {
                        let mut t = vec![255; palette.len() / 3];
                        t[i as usize] = 0;
                        enc.set_trns(t);
                    } else if let Some(s) = tr["bytes"].as_str() {
                        let t = (0..s.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                            .collect::<Vec<_>>();
                        enc.set_trns(t);
                    }
                }
                "RGB" => enc.set_color(png::ColorType::Rgb),
                "RGBA" => enc.set_color(png::ColorType::Rgba),
                o => anyhow::bail!("unsupported synthetic source {o}"),
            };
            let mut writer = enc.write_header()?;
            writer.write_image_data(&raw(&v["raw"]))?;
        }
        SourceRaster::from_bytes(bytes)
    }
    #[test]
    #[ignore = "requires self-generated original f788 writer oracle JSON"]
    fn original_f788_fresh_source_write_proofs() -> Result<()> {
        let file = std::env::var_os("WINDY_LEGACY_WRITE_PROOF_ORACLE")
            .context("self-generated original source oracle")?;
        let data: Value = serde_json::from_slice(&std::fs::read(file)?)?;
        let mut seen = BTreeSet::new();
        let mut yes = 0;
        let mut no = 0;
        for c in data["cases"].as_array().unwrap() {
            let src = encode_source(&c["source"])?;
            for region in c["regions"].as_array().unwrap() {
                let identity = src.identity(region["file"].as_str().unwrap());
                let key = (
                    identity.fingerprint.clone(),
                    format!("{:x}", Sha256::digest(serde_json::to_vec(region)?)),
                );
                if !seen.insert(key) {
                    continue;
                }
                let frame = if bool_v(&region["grid"]) {
                    FieldFrame::Grid {
                        columns: usize_v(&region["grid"][0])?,
                        rows: usize_v(&region["grid"][1])?,
                        frame: usize_v(&region["frame"])?,
                    }
                } else {
                    FieldFrame::Whole
                };
                match verify_field_native(&src, &identity, region, frame, &[]) {
                    Ok(proof) => {
                        yes += 1;
                        for q in proof.actual.coords() {
                            let p = src
                                .pixel(proof.bounds.left + q.1, proof.bounds.top + q.0)
                                .unwrap();
                            assert_eq!(proof.actual[q], p);
                            if !proof.primary[q] && !proof.shadow[q] && !proof.protected[q] {
                                assert_eq!(proof.paper[q], p);
                            }
                            if proof.protected[q] {
                                assert!(!proof.allowed[q]);
                            }
                        }
                        println!(
                            "WRITE_PROOF {} {} accepted",
                            c["name"], region["picture_id"]
                        );
                    }
                    Err(e) => {
                        no += 1;
                        println!(
                            "WRITE_PROOF {} {} rejected: {e}",
                            c["name"], region["picture_id"]
                        );
                    }
                }
            }
        }
        println!(
            "WRITE_PROOF {} distinct old source fields: {} proven {} refused",
            seen.len(),
            yes,
            no
        );
        ensure!(yes > 0, "no actual old sources proved");
        Ok(())
    }
    fn own_png(
        p: &Matrix<u8>,
        palette: &[super::super::types::Rgb],
        trans: Option<Vec<u8>>,
    ) -> SourceRaster {
        let mut bytes = vec![];
        {
            let mut e = png::Encoder::new(&mut bytes, p.width as u32, p.height as u32);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(palette.iter().flatten().copied().collect::<Vec<_>>());
            if let Some(t) = trans {
                e.set_trns(t);
            }
            let mut w = e.write_header().unwrap();
            w.write_image_data(&p.data).unwrap();
        }
        SourceRaster::from_bytes(bytes).unwrap()
    }
    fn fresh_fixture(alias: bool, scaled: bool) -> (SourceRaster, Value) {
        // Fresh physical source drawn with a complete 8-row primary and +1
        // shadow on original native paper. Independent exact frame geometry.
        let mut p = Matrix::filled(20, 14, 0u8);
        let w = 7;
        let h = 8;
        let (x, y) = (5, 3);
        let mut ink = Matrix::filled(w, h, false);
        for (dy, dx) in [
            (1, 1),
            (1, 2),
            (2, 2),
            (3, 2),
            (4, 2),
            (5, 2),
            (5, 3),
            (5, 4),
            (2, 4),
            (3, 4),
        ] {
            ink[(dy, dx)] = true;
        }
        let shadow_mask = super::super::bitmap::cast_shadow(&ink);
        for q in ink.coords() {
            if shadow_mask[q] {
                p[(y + q.0, x + q.1)] = 2;
            }
            if ink[q] {
                p[(y + q.0, x + q.1)] = 1;
            }
        }
        let mut pal = vec![[20, 30, 40], [230, 240, 250], [8, 8, 8], [65, 70, 80]];
        if alias {
            pal.push(pal[0]);
            p[(y, x)] = 4;
        }
        let mut source_ink = vec![false; 16 * w];
        let mut source_shadow = source_ink.clone();
        for q in ink.coords() {
            source_ink[q.0 * w + q.1] = ink[q];
            source_shadow[q.0 * w + q.1] = shadow_mask[q];
        }
        // Fresh exposed paper index is itself real; the hidden candidate for
        // alias variant remains 0, while another exposed ID shares exact RGB.
        let mut paper = vec![0u8; 16 * w];
        if alias {
            paper[0] = 4;
        }
        let r = json!({"file":"fixture.png","x":x,"y":y,"width":w,"height":h,"scale":if scaled{2}else{1},"text":"文","advances":[[w]],"limits":[x,y,x+w,y+h],"kind":"fixed","placement":{"align":"left","bounds":[x,y,x+w,y+h]},"ink":super::super::region::pack_mask(&source_ink).unwrap(),"ink_palette":super::super::region::pack_pixels(&vec![1;ink.data.iter().filter(|&&v|v).count()]).unwrap(),"shadow":2,"source_shadow":super::super::region::pack_mask(&source_shadow).unwrap(),"background":super::super::region::pack_pixels(&paper).unwrap()});
        if scaled {
            let original = p;
            let mut q = Matrix::filled(original.width * 2, original.height * 2, 0u8);
            for (px, py) in q.coords().collect::<Vec<_>>() {
                q[(px, py)] = original[(px / 2, py / 2)];
            }
            p = q;
        }
        (own_png(&p, &pal, None), r)
    }
    #[test]
    fn original_field_native_proof_rejects_tampered_layers_geometry_and_aliases() {
        let (source, row) = fresh_fixture(false, false);
        let id = source.identity("fixture.png");
        let proof = verify_field_native(&source, &id, &row, FieldFrame::Whole, &[]).unwrap();
        assert_eq!(proof.bounds, Rect::new(5, 3, 12, 11));
        assert_eq!(proof.primary.data.iter().filter(|&&v| v).count(), 10);
        let pick = Rect::new(5, 3, 6, 4);
        let p = verify_field_native(&source, &id, &row, FieldFrame::Whole, &[pick]).unwrap();
        assert!(p.protected[(0, 0)] && !p.allowed[(0, 0)]);
        let mut changed = row.clone();
        changed["preserved_pixels"] = json!([[0, 0]]);
        let p = verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).unwrap();
        assert!(!p.allowed[(0, 0)]);
        let mut sprite = row.clone();
        sprite["inline_art"] = json!([[0, 7]]);
        let arts = verify_field_native(&source, &id, &sprite, FieldFrame::Whole, &[])
            .unwrap()
            .inline_art;
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].bounds, proof.bounds);
        assert!(arts[0].nonpaper.data.iter().any(|&v| v));
        for (y, x) in arts[0].nonpaper.coords() {
            if arts[0].nonpaper[(y, x)] {
                assert_ne!(arts[0].actual[(y, x)], arts[0].paper[(y, x)]);
            }
        }
        sprite["inline_art"] = json!([[6, 3]]);
        assert!(verify_field_native(&source, &id, &sprite, FieldFrame::Whole, &[]).is_err());
        sprite["inline_art"] = json!([[0, 7], [1, 3]]);
        assert!(verify_field_native(&source, &id, &sprite, FieldFrame::Whole, &[]).is_err());
        sprite["inline_art"] = json!([[0, 1]]);
        assert!(verify_field_native(&source, &id, &sprite, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        changed["ink_palette"] = json!(super::super::region::pack_pixels(&[3; 10]).unwrap());
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        changed["shadow"] = json!(3);
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        let mut m = unpack_exact_mask(&changed["source_shadow"], 16 * 7).unwrap();
        let i = m.iter().position(|&v| v).unwrap();
        m[i] = false;
        changed["source_shadow"] = json!(super::super::region::pack_mask(&m).unwrap());
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        let mut m = unpack_exact_mask(&changed["ink"], 16 * 7).unwrap();
        let i = m.iter().position(|&v| v).unwrap();
        m[i] = false;
        m[15 * 7] = true;
        changed["ink"] = json!(super::super::region::pack_mask(&m).unwrap());
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        let mut paper = layout::unpack_pixels(&row["background"]).unwrap();
        paper[0] = 3;
        changed["background"] = json!(super::super::region::pack_pixels(&paper).unwrap());
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        let mut paper = layout::unpack_pixels(&row["background"]).unwrap();
        paper[7 + 1] = 3;
        changed["background"] = json!(super::super::region::pack_pixels(&paper).unwrap());
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        let mut changed = row.clone();
        changed["x"] = json!(6);
        assert!(verify_field_native(&source, &id, &changed, FieldFrame::Whole, &[]).is_err());
        assert!(verify_field_native(
            &source,
            &id,
            &row,
            FieldFrame::Grid {
                columns: 2,
                rows: 1,
                frame: 2
            },
            &[]
        )
        .is_err());
        let mut badid = id.clone();
        badid.fingerprint = "changed".into();
        assert!(verify_field_native(&source, &badid, &row, FieldFrame::Whole, &[]).is_err());
        let (alias, row) = fresh_fixture(true, false);
        let e = verify_field_native(
            &alias,
            &alias.identity("fixture.png"),
            &row,
            FieldFrame::Whole,
            &[],
        )
        .unwrap_err();
        assert!(e.to_string().contains("ambiguous"), "{e}");
        let (scaled, row) = fresh_fixture(false, true);
        let p = verify_field_native(
            &scaled,
            &scaled.identity("fixture.png"),
            &row,
            FieldFrame::Whole,
            &[],
        )
        .unwrap();
        assert_eq!(p.scale, 2);
        assert_eq!(p.primary.data.iter().filter(|&&v| v).count(), 40);
        assert_eq!(p.bounds, Rect::new(10, 6, 24, 22));
    }
}
