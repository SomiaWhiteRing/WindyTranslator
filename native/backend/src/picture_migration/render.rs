//! Immutable, source-bound picture field exchange and painting.
//! The renderer never mutates a shared canvas while a field may still fail.
use super::{paper, types::*};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

fn pos(r: Rect, x: usize, y: usize) -> usize {
    (y - r.top) * r.width() + x - r.left
}
fn coords(r: Rect) -> impl Iterator<Item = (usize, usize)> {
    (r.top..r.bottom).flat_map(move |y| (r.left..r.right).map(move |x| (x, y)))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum InkStyle {
    Rows(Vec<PixelColor>),
    /// A strictly witnessed fixed-grid column colour, never extended into an
    /// unobserved source column or used for a different kind of field.
    GridColumns(Vec<Option<PixelColor>>),
    System {
        source: String,
        slot: u8,
        rgb565: bool,
        colors: Vec<Rgba>,
    },
    /// Exactly observed repeating pen pattern (not the background).
    Tile {
        width: usize,
        height: usize,
        colors: Vec<PixelColor>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StyleRun {
    pub start: usize,
    pub end: usize,
    pub style: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct InlineArt {
    pub number: usize,
    pub row: usize,
    pub offset: [i32; 2],
    pub source_x: usize,
    pub source_y: i32,
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<([usize; 2], PixelColor)>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GlyphRecord {
    ch: char,
    left: usize,
    top: i32,
    height: u8,
    columns: Vec<u16>,
    origin: i32,
    advance: i16,
    face: u8,
    kind: VariantKind,
    bold: bool,
}
impl GlyphRecord {
    fn new(letter: &Letter) -> Result<Self> {
        let v = letter.variant.as_ref().context("无证字符")?;
        Ok(Self {
            ch: v.ch,
            left: letter.hit.left,
            top: letter.hit.top,
            height: letter.hit.shape.height,
            columns: letter.hit.shape.columns.clone(),
            origin: letter.origin(),
            advance: v.advance,
            face: v.face,
            kind: v.kind,
            bold: v.bold,
        })
    }
    fn dots(&self) -> Result<Vec<(usize, usize, i32, i32)>> {
        ensure!(
            (1..=16).contains(&self.height) && self.columns.len() <= 64,
            "原字格尺寸无效"
        );
        let mut dots = vec![];
        for (dx, &bits) in self.columns.iter().enumerate() {
            ensure!(
                self.height == 16 || (bits >> self.height) == 0,
                "字格含越高墨迹"
            );
            for dy in 0..self.height {
                if bits & (1 << dy) == 0 {
                    continue;
                }
                let x = self.left.checked_add(dx).context("原字格横坐标")?;
                let y = self.top + i32::from(dy);
                ensure!(y >= 0, "原字格墨越界");
                dots.push((x, y as usize, x as i32 - self.origin, y))
            }
        }
        Ok(dots)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct LineRecord {
    pub rect: Rect,
    pub baseline: i32,
    pub size: u8,
    pub origin: i32,
    pub text: String,
    pub ink: PixelMask,
    pub paper: PaperProof,
    #[serde(default)]
    pub capacity: Option<PaperProof>,
    pub layers: Vec<LayerProof>,
    pub advances: Vec<i16>,
    pub glyphs: Vec<GlyphRecord>,
    pub styles: Vec<StyleRun>,
    pub bold: bool,
    #[serde(default)]
    pub initial_imprint: Option<Rect>,
    #[serde(default)]
    pub grid: Option<GridWitness>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ContinuationRow {
    pub baseline: i32,
    pub paper: PaperProof,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FieldRecord {
    pub source: SourceIdentity,
    pub frame: FrameSpec,
    pub transform: FrameTransform,
    pub rect: Rect,
    pub kind: FieldKind,
    pub text: String,
    /// Explicit human reading override; immutable measured source remains in lines.
    #[serde(default)]
    pub user_label: Option<String>,
    pub lines: Vec<LineRecord>,
    pub styles: Vec<InkStyle>,
    pub inline_art: Vec<InlineArt>,
    pub protected: Vec<RoleEvidence>,
    pub alignment: Alignment,
    #[serde(default)]
    pub banner: Option<BannerEvidence>,
    #[serde(default)]
    pub continuation: Vec<ContinuationRow>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Alignment {
    Left,
    Center,
    Right,
}
/// Only constructed after validating the source and field contract. Its internal
/// record cannot be changed by editing the UI's JSON or a status enum.
pub(crate) struct VerifiedField {
    record: FieldRecord,
}
impl VerifiedField {
    pub fn record(&self) -> &FieldRecord {
        &self.record
    }
}

fn layer_colors(layer: &LayerProof) -> HashMap<(usize, usize), PixelColor> {
    coords(layer.mask.rect)
        .filter(|&(x, y)| layer.mask.get(x, y))
        .zip(layer.colors.iter().copied())
        .collect()
}
fn measured_style(
    samples: &[(usize, usize, PixelColor)],
    size: u8,
    tables: &SystemTables,
) -> Result<InkStyle> {
    ensure!(!samples.is_empty(), "字格前景没有颜色证据");
    let h = usize::from(size);
    let mut rows = vec![None; h];
    let mut row_valid = true;
    for &(_, y, p) in samples {
        if y >= h {
            row_valid = false;
            break;
        }
        if rows[y].is_some_and(|c| c != p) {
            row_valid = false;
            break;
        }
        rows[y] = Some(p)
    }
    if row_valid {
        // Unpainted rows have no measured color. A nearest existing row is only
        // used for rendering new glyphs, never for restoring source paper.
        let fill = (0..h)
            .map(|i| {
                rows[i].or_else(|| {
                    (0..h)
                        .filter(|&j| rows[j].is_some())
                        .min_by_key(|&j| i.abs_diff(j))
                        .and_then(|j| rows[j])
                })
            })
            .collect::<Option<Vec<_>>>()
            .context("缺少文字行颜色")?;
        return Ok(InkStyle::Rows(fill));
    }
    let mut systems = vec![];
    for slot in &tables.styles {
        for (precision, tile) in [(false, &slot.samples), (true, &slot.rgb565)] {
            if tile.len() != 256 {
                continue;
            }
            let exact = samples
                .iter()
                .all(|&(x, y, v)| v.rgba == tile[(y + 2) % 16 * 16 + (x + 2) % 16]);
            if exact {
                systems.push(InkStyle::System {
                    source: slot.source.clone(),
                    slot: slot.slot,
                    rgb565: precision,
                    colors: tile.clone(),
                })
            }
        }
    }
    if let Some(first) = systems.first() {
        let InkStyle::System { colors, .. } = first else {
            unreachable!()
        };
        if systems
            .iter()
            .all(|s| matches!(s,InkStyle::System{colors:c,..} if c==colors))
        {
            return Ok(first.clone());
        }
    }
    // A measured two-dimensional pen pattern is admitted only if every phase
    // was actually observed, not a gradient guessed from two RGB colors.
    for width in 2..=16usize {
        let Some(size) = width.checked_mul(h) else {
            continue;
        };
        let mut tile = vec![None; size];
        let mut ok = true;
        for &(x, y, p) in samples {
            if y >= h {
                ok = false;
                break;
            }
            let i = y * width + x % width;
            if tile[i].is_some_and(|q| q != p) {
                ok = false;
                break;
            }
            tile[i] = Some(p)
        }
        if !ok {
            continue;
        }
        if let Some(colors) = tile.into_iter().collect::<Option<Vec<_>>>() {
            return Ok(InkStyle::Tile {
                width,
                height: h,
                colors,
            });
        }
    }
    bail!("字格含无法复现的前景颜色层")
}
#[derive(Clone)]
enum StyleEvidence {
    Rows(Vec<Option<PixelColor>>),
    Complete(InkStyle),
    /// A measured pen requiring field-wide System-family evidence.
    Unresolved,
}
fn style_evidence(
    samples: &[(usize, usize, PixelColor)],
    size: u8,
    tables: &SystemTables,
) -> Result<StyleEvidence> {
    let mut rows = vec![None; size as usize];
    let mut valid = !samples.is_empty();
    for &(_, y, p) in samples {
        if y >= rows.len() || rows[y].is_some_and(|c| c != p) {
            valid = false;
            break;
        }
        rows[y] = Some(p)
    }
    if valid {
        Ok(StyleEvidence::Rows(rows))
    } else {
        Ok(StyleEvidence::Complete(measured_style(
            samples, size, tables,
        )?))
    }
}
fn merge_style(styles: &mut Vec<StyleEvidence>, new: StyleEvidence) -> Result<usize> {
    let candidates = styles
        .iter()
        .enumerate()
        .filter_map(|(i, old)| {
            let compatible = match (old, &new) {
                (StyleEvidence::Rows(a), StyleEvidence::Rows(b)) if a.len() == b.len() => {
                    let overlap = a
                        .iter()
                        .zip(b)
                        .filter(|(x, y)| x.is_some() && y.is_some())
                        .count();
                    overlap > 0
                        && a.iter()
                            .zip(b)
                            .all(|(a, b)| a.is_none() || b.is_none() || a == b)
                }
                (StyleEvidence::Complete(a), StyleEvidence::Complete(b)) => a == b,
                _ => false,
            };
            compatible.then_some(i)
        })
        .collect::<Vec<_>>();
    ensure!(
        candidates.len() <= 1,
        "同一源字色可对应多个不相容渐变，需人工复核"
    );
    if let Some(&i) = candidates.first() {
        if let (StyleEvidence::Rows(old), StyleEvidence::Rows(new)) = (&mut styles[i], &new) {
            for (a, b) in old.iter_mut().zip(new) {
                if a.is_none() {
                    *a = *b
                }
            }
        }
        Ok(i)
    } else {
        let i = styles.len();
        styles.push(new);
        Ok(i)
    }
}
fn finish_style(s: StyleEvidence) -> Result<InkStyle> {
    match s {
        StyleEvidence::Unresolved => bail!("字格含无法复现的前景颜色层"),
        StyleEvidence::Complete(v) => Ok(v),
        StyleEvidence::Rows(v) => {
            let c = (0..v.len())
                .map(|i| {
                    v[i].or_else(|| {
                        (0..v.len())
                            .filter(|&j| v[j].is_some())
                            .min_by_key(|&j| i.abs_diff(j))
                            .and_then(|j| v[j])
                    })
                })
                .collect::<Option<Vec<_>>>()
                .context("整列没有源色观测")?;
            Ok(InkStyle::Rows(c))
        }
    }
}
fn same_style(a: &InkStyle, b: &InkStyle) -> bool {
    a == b
}
type InkSamples = Vec<(usize, usize, PixelColor)>;

fn samples_for_glyph(
    p: &ProvedLine,
    glyph: &Letter,
    colors: &HashMap<(usize, usize), PixelColor>,
) -> Result<InkSamples> {
    let mut samples = vec![];
    let top = p.line.top.checked_add(glyph.dy).context("字形纵向坐标")?;
    ensure!(top == glyph.hit.top, "选择后的字形位置与原证不符");
    let origin = glyph.origin();
    for (dx, bits) in glyph.hit.shape.columns.iter().copied().enumerate() {
        for dy in 0..glyph.hit.shape.height {
            if bits & (1 << dy) == 0 {
                continue;
            }
            let x = glyph.hit.left + dx;
            let y = top + i32::from(dy);
            ensure!(y >= 0, "字形原像素越界");
            let color = colors.get(&(x, y as usize)).context("字形与主墨证明不符")?;
            // Raised dakuten may extend above the nominal row. Keep the physical
            // shape offsets; the target uses measured logical row style.
            let rx = (x as i32 - origin).rem_euclid(16) as usize;
            let ry = (y - p.line.top).clamp(0, i32::from(p.line.size) - 1) as usize;
            samples.push((rx, ry, *color))
        }
    }
    Ok(samples)
}

fn grid_samples(image: &ScanImage, w: &GridWitness) -> Result<Vec<(usize, usize, PixelColor)>> {
    coords(w.donor)
        .filter(|&(x, y)| w.donor_ink.get(x, y))
        .map(|(x, y)| {
            let dx = (x as i32 - w.donor_origin).rem_euclid(16) as usize;
            let dy = (y as i32 - w.donor_baseline).clamp(0, w.size as i32 - 1) as usize;
            Ok((dx, dy, image.pixel(x, y).context("独立供体原笔缺失")?))
        })
        .collect()
}

fn grid_column_style(image: &ScanImage, w: &GridWitness) -> Result<InkStyle> {
    let mut colors = vec![None; w.size as usize];
    let mut counts = vec![0usize; w.size as usize];
    for (x, _, c) in grid_samples(image, w)? {
        let slot = colors.get_mut(x).context("同色格前景越界")?;
        ensure!(
            slot.is_none() || *slot == Some(c),
            "同色格每列前景不是固定原色"
        );
        *slot = Some(c);
        counts[x] += 1;
    }
    ensure!(
        colors.iter().flatten().count() >= 2
            && colors
                .iter()
                .zip(&counts)
                .all(|(c, &n)| c.is_none() || n >= 2),
        "缺独立同列原前景色观察"
    );
    Ok(InkStyle::GridColumns(colors))
}

/// Compare observations at their actual physical font row, retaining the
/// original palette-index identity. Partial profiles can extend one another
/// only when they agree on at least one independently observed row.
fn joined_rows(a: &StyleEvidence, b: &StyleEvidence) -> Option<StyleEvidence> {
    match (a, b) {
        (StyleEvidence::Rows(a), StyleEvidence::Rows(b)) if a.len() == b.len() => {
            if !a.iter().zip(b).any(|(x, y)| x.is_some() && x == y)
                || a.iter()
                    .zip(b)
                    .any(|(x, y)| x.is_some() && y.is_some() && x != y)
            {
                return None;
            }
            Some(StyleEvidence::Rows(
                a.iter().zip(b).map(|(x, y)| x.or(*y)).collect(),
            ))
        }
        (StyleEvidence::Complete(a), StyleEvidence::Complete(b)) if a == b => {
            Some(StyleEvidence::Complete(a.clone()))
        }
        _ => None,
    }
}

type StyleInputs = Vec<Vec<Option<(InkSamples, StyleEvidence)>>>;
type StylePlan = (Vec<InkStyle>, Vec<Vec<Option<usize>>>);

/// Select a System graphic/precision for the complete physical field, as in
/// the original recognizer. Unlike its nearest-colour fallback, every
/// accepted slot here matches all measured pen pixels exactly. A tie is not
/// permission to select a different tile for an unobserved part of a glyph.
fn field_system_styles(inputs: &StyleInputs, tables: &SystemTables) -> Vec<Vec<Option<InkStyle>>> {
    let mut families = BTreeMap::<(String, bool), Vec<(&StyleSlot, &Vec<Rgba>)>>::new();
    for slot in &tables.styles {
        for (precision, tile) in [(false, &slot.samples), (true, &slot.rgb565)] {
            if tile.len() == 256 && tile.iter().all(|p| p[3] == 255) {
                families
                    .entry((slot.source.clone(), precision))
                    .or_default()
                    .push((slot, tile));
            }
        }
    }
    let mut best = 0usize;
    let mut result: Vec<Vec<Option<InkStyle>>> =
        inputs.iter().map(|r| vec![None; r.len()]).collect();
    let mut any = false;
    for ((source, precision), slots) in families {
        let mut covered = 0usize;
        let mut rows = result.clone();
        for (ri, row) in inputs.iter().enumerate() {
            for (gi, cell) in row.iter().enumerate() {
                rows[ri][gi] = None;
                let Some((samples, _)) = cell else { continue };
                let mut matching = slots.iter().filter(|(_, tile)| {
                    samples
                        .iter()
                        .all(|&(x, y, p)| tile[(y + 2) % 16 * 16 + (x + 2) % 16] == p.rgba)
                });
                let Some((slot, tile)) = matching.next() else {
                    continue;
                };
                covered += samples.len();
                if matching.all(|(_, other)| *other == *tile) {
                    rows[ri][gi] = Some(InkStyle::System {
                        source: source.clone(),
                        slot: slot.slot,
                        rgb565: precision,
                        colors: (*tile).clone(),
                    });
                }
            }
        }
        if covered == 0 {
            continue;
        }
        if !any || covered > best {
            any = true;
            best = covered;
            result = rows;
        } else if covered == best {
            for (a, b) in result.iter_mut().flatten().zip(rows.into_iter().flatten()) {
                // Identical actual tiles from independently named System
                // graphics are equivalent, but a tied distinct tile is not.
                if !matches!((&*a,b),(Some(InkStyle::System{colors:a,..}),Some(InkStyle::System{colors:b,..})) if *a == b)
                {
                    *a = None;
                }
            }
        }
    }
    result
}

/// Resolve previously ambiguous custom gradients by the actual neighbouring
/// glyphs instead of the traversal order of unrelated styles in the field.
/// Both directions must agree; a short glyph between two incompatible
/// gradients is still unresolved. A uniquely measured System tile is stronger
/// evidence than this custom-row model.
fn contextual_style_plan(inputs: &StyleInputs, tables: &SystemTables) -> Result<StylePlan> {
    let system = field_system_styles(inputs, tables);
    let mut finished = vec![];
    let mut ids = vec![];
    for (ri, row) in inputs.iter().enumerate() {
        let mut forward = vec![None; row.len()];
        let mut backward = vec![None; row.len()];
        for (positions, result) in [
            ((0..row.len()).collect::<Vec<_>>(), &mut forward),
            ((0..row.len()).rev().collect::<Vec<_>>(), &mut backward),
        ] {
            let mut previous = None;
            for i in positions {
                match &row[i] {
                    Some((_, obs)) => {
                        let combined = previous
                            .as_ref()
                            .and_then(|p| joined_rows(p, obs))
                            .unwrap_or_else(|| obs.clone());
                        result[i] = Some(combined.clone());
                        previous = Some(combined);
                    }
                    None => previous = None,
                }
            }
        }
        let mut indices = vec![];
        for (i, c) in row.iter().enumerate() {
            let Some((_, obs)) = c else {
                indices.push(None);
                continue;
            };
            let style = if let Some(s) = &system[ri][i] {
                s.clone()
            } else {
                let f = forward[i].as_ref().context("缺少前向源色")?;
                let b = backward[i].as_ref().context("缺少后向源色")?;
                // Two independently compatible profiles may expose different
                // source rows. Do not resolve a shared middle glyph by nearest
                // or first-listed gradient.
                let both = joined_rows(f, b)
                    .or_else(|| match (f, b, obs) {
                        (StyleEvidence::Complete(a), StyleEvidence::Complete(b), _) if a == b => {
                            Some(StyleEvidence::Complete(a.clone()))
                        }
                        _ => None,
                    })
                    .context("同一源字色可对应多个不相容渐变，需人工复核")?;
                finish_style(both)?
            };
            let k = if let Some(k) = finished.iter().position(|s| *s == style) {
                k
            } else {
                let k = finished.len();
                finished.push(style);
                k
            };
            indices.push(Some(k));
        }
        ids.push(indices);
    }
    Ok((finished, ids))
}

fn measured_style_plan(
    image: &ScanImage,
    p: &FieldProposal,
    tables: &SystemTables,
) -> Result<StylePlan> {
    let mut inputs: StyleInputs = Vec::new();
    for line in &p.lines {
        paper::validate_line(image, line)?;
        let primary = line
            .layers
            .iter()
            .find(|x| matches!(x.kind, LayerKind::Primary | LayerKind::GridObserved))
            .context("缺少主墨")?;
        let colors = layer_colors(primary);
        let mut row = vec![];
        for letter in &line.line.letters {
            let v = letter.variant.as_ref().context("未识别字形")?;
            if v.ch == '￼' || letter.hit.shape.area == 0 || v.ch.is_whitespace() {
                row.push(None);
                continue;
            }
            if let Some(w) = &line.grid {
                ensure!(
                    line.line.letters.len() == 1
                        && v.ch == w.ch
                        && v.kind == VariantKind::GridObserved,
                    "同色格原字与供体证据不符"
                );
                let samples = grid_samples(image, w)?;
                let style = style_evidence(&samples, w.size, tables)
                    .or_else(|_| grid_column_style(image, w).map(StyleEvidence::Complete))?;
                row.push(Some((samples, style)));
            } else {
                let samples = samples_for_glyph(line, letter, &colors)?;
                let style = style_evidence(&samples, line.line.size, tables)
                    .unwrap_or(StyleEvidence::Unresolved);
                row.push(Some((samples, style)));
            }
        }
        inputs.push(row);
    }
    // Preserve the established unambiguous source-style assignment.
    let mut proofs = vec![];
    let mut ids = vec![];
    for row in &inputs {
        let mut i = vec![];
        for cell in row {
            let Some((_, obs)) = cell else {
                i.push(None);
                continue;
            };
            if matches!(obs, StyleEvidence::Unresolved) {
                return contextual_style_plan(&inputs, tables);
            }
            match merge_style(&mut proofs, obs.clone()) {
                Ok(k) => i.push(Some(k)),
                Err(_) => return contextual_style_plan(&inputs, tables),
            }
        }
        ids.push(i);
    }
    Ok((
        proofs
            .into_iter()
            .map(finish_style)
            .collect::<Result<Vec<_>>>()?,
        ids,
    ))
}

fn source_advances(glyphs: &[GlyphRecord]) -> Result<Vec<i16>> {
    let mut steps = vec![];
    for (i, g) in glyphs.iter().enumerate() {
        let next = glyphs
            .get(i + 1)
            .map_or(g.origin + i32::from(g.advance), |n| n.origin);
        let step = next - g.origin;
        ensure!(step >= 0 && step <= 128, "实际原字距无法确定");
        steps.push(i16::try_from(step)?)
    }
    Ok(steps)
}
fn semantic_style_text(lines: &[LineRecord], styles: &[InkStyle]) -> String {
    let mut active = 0;
    let mut art = 0;
    let mut out = vec![];
    for l in lines {
        let mut row = String::new();
        for (i, c) in l.text.chars().enumerate() {
            let next = l
                .styles
                .iter()
                .find(|r| r.start <= i && i < r.end)
                .map_or(active, |r| r.style);
            if styles.len() > 1 && next != active {
                row.push_str(&format!("\\C[{next}]"));
                active = next;
            }
            if c == '￼' {
                art += 1;
                row.push_str(&format!("⟦{art}⟧"));
                continue;
            }
            if c == '\\' {
                row.push('\\')
            }
            row.push(c)
        }
        out.push(row)
    }
    out.join("\n")
}
/// Turn confirmed proposals into a new exchange record. A readable fragment
/// without independently validated paper is never promoted to a field.
pub(crate) fn certify_with_peers(
    source: &SourceIdentity,
    frame: FrameSpec,
    image: &ScanImage,
    p: FieldProposal,
    tables: &SystemTables,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<paper::VerifiedPeer>>,
) -> Result<VerifiedField> {
    ensure!(
        p.status == FieldStatus::Confirmed
            && !p.lines.is_empty()
            && p.issues.is_empty()
            && p.rect.within(image.width, image.height),
        "未完整确认的文字字段"
    );
    let mut lines = vec![];
    let (styles, style_ids) = measured_style_plan(image, &p, tables)?;
    let mut inline_art: Vec<InlineArt> = vec![];
    let mut occupied = HashSet::new();
    for (line_index, line) in p.lines.iter().enumerate() {
        paper::validate_line(image, line)?;
        let text = line.line.confirmed_text().context("未确认字符")?;
        ensure!(!text.contains('\u{fffd}'), "未确定读法");
        let art_colors = line
            .layers
            .iter()
            .find(|x| x.kind == LayerKind::InlineArt)
            .map(layer_colors)
            .unwrap_or_default();
        let mut runs: Vec<StyleRun> = vec![];
        let mut advances = vec![];
        for (i, letter) in line.line.letters.iter().enumerate() {
            let v = letter.variant.as_ref().context("未识别字形")?;
            advances.push(v.advance);
            if v.ch == '￼' {
                let mut points = vec![];
                for (dx, &bits) in letter.hit.shape.columns.iter().enumerate() {
                    for dy in 0..letter.hit.shape.height {
                        if bits & (1 << dy) == 0 {
                            continue;
                        }
                        let x = letter.hit.left + dx;
                        let y = letter.hit.top + i32::from(dy);
                        ensure!(y >= 0, "原图案越界");
                        let c = *art_colors
                            .get(&(x, y as usize))
                            .context("内嵌图案像素与原层不符")?;
                        points.push(([dx, dy as usize], c));
                    }
                }
                ensure!(
                    !points.is_empty() && v.advance > 0,
                    "原图案格为空或宽度无效"
                );
                inline_art.push(InlineArt {
                    number: inline_art.len() + 1,
                    row: line_index,
                    source_x: letter.hit.left,
                    source_y: letter.hit.top,
                    offset: [
                        letter.hit.left as i32 - letter.origin(),
                        letter.hit.top - line.line.top,
                    ],
                    width: v.advance as usize,
                    height: letter.hit.shape.height as usize,
                    pixels: points,
                });
                continue;
            }
            if letter.hit.shape.area == 0 || v.ch.is_whitespace() {
                continue;
            }
            let k = style_ids[line_index][i].context("可见字格没有实测色段")?;
            if let Some(old) = runs.last_mut().filter(|old| old.style == k && old.end <= i) {
                old.end = i + 1
            } else {
                runs.push(StyleRun {
                    start: i,
                    end: i + 1,
                    style: k,
                })
            }
        }
        ensure!(!runs.is_empty(), "没有可复现的字体颜色");
        for layer in &line.layers {
            for pt in coords(layer.mask.rect).filter(|&(x, y)| layer.mask.get(x, y)) {
                ensure!(occupied.insert(pt), "原文图层相互覆盖");
            }
        }
        let glyph_records = line
            .line
            .letters
            .iter()
            .map(GlyphRecord::new)
            .collect::<Result<Vec<_>>>()?;
        advances = source_advances(&glyph_records)?;
        lines.push(LineRecord {
            rect: line.rect,
            baseline: line.line.top,
            size: line.line.size,
            origin: line.line.letters.first().context("空行")?.origin(),
            text,
            ink: line.ink.clone(),
            paper: line.paper.clone().context("纸面缺失")?,
            capacity: if line.grid.is_none() {
                paper::capacity_proof(image, line, tables, &source.fingerprint, &p.protected)
            } else {
                None
            },
            grid: line.grid.clone(),
            layers: line.layers.clone(),
            advances,
            glyphs: glyph_records,
            styles: runs,
            initial_imprint: line
                .line
                .letters
                .first()
                .filter(|l| {
                    l.variant
                        .as_ref()
                        .is_some_and(|v| v.kind == VariantKind::InitialImprint)
                })
                .map(|g| g.hit.rect()),
            bold: line
                .line
                .letters
                .iter()
                .filter(|c| c.hit.shape.anchor)
                .all(|c| c.variant.as_ref().is_some_and(|v| v.bold))
                && line.line.letters.iter().any(|c| c.hit.shape.anchor),
        });
    }
    let alignment = if lines.len() > 1
        && lines.iter().all(|l| {
            let mid = l.rect.left + l.rect.right;
            let refmid = lines[0].rect.left + lines[0].rect.right;
            mid.abs_diff(refmid) <= 2
        })
        && lines.iter().any(|l| l.rect.left != lines[0].rect.left)
    {
        Alignment::Center
    } else {
        Alignment::Left
    };
    let text = semantic_style_text(&lines, &styles);
    let mut continuation = vec![];
    if p.kind == FieldKind::Paragraph && lines.len() >= 2 {
        let pitch = lines[1].baseline - lines[0].baseline;
        if (8..=32).contains(&pitch)
            && lines
                .windows(2)
                .all(|p| (p[1].baseline - p[0].baseline - pitch).abs() <= 1)
        {
            let last = lines.last().unwrap();
            let span = last.capacity.as_ref().map_or(last.rect, |p| p.rect);
            for delta in 1..=32usize {
                let y = last.rect.top + delta * pitch as usize;
                let bottom = last.rect.bottom + delta * pitch as usize;
                if bottom > image.height {
                    break;
                }
                let rect = Rect::new(span.left, y, span.right, bottom);
                let Some(paper) = paper::continuation_paper(
                    image,
                    &last.paper,
                    rect,
                    &p.protected,
                    &source.fingerprint,
                ) else {
                    break;
                };
                continuation.push(ContinuationRow {
                    baseline: last.baseline + delta as i32 * pitch,
                    paper,
                });
            }
        }
    }
    let record = FieldRecord {
        source: source.clone(),
        frame,
        transform: image.transform,
        rect: p.rect,
        kind: p.kind,
        text,
        user_label: None,
        lines,
        styles,
        inline_art,
        protected: p.protected,
        alignment,
        banner: None,
        continuation,
    };
    verify_record_with_peers(image, &record, tables, resolver)?;
    Ok(VerifiedField { record })
}

pub(crate) fn certify(
    source: &SourceIdentity,
    frame: FrameSpec,
    image: &ScanImage,
    p: FieldProposal,
    tables: &SystemTables,
) -> Result<VerifiedField> {
    certify_with_peers(source, frame, image, p, tables, None)
}
fn exact_color(image: &ScanImage, c: PixelColor) -> bool {
    if c.rgba[3] != 255 {
        return false;
    }
    if image.native_indexed {
        c.index
            .is_some_and(|i| image.palette.get(i as usize) == Some(&c.rgba))
    } else {
        c.index.is_none()
    }
}
/// The producer proves the full measured glyph hit, including its physical
/// nominal height, not just the colored dots. Only the real scan-frame edge
/// can clip that observed slot; a saved exchange crop cannot redefine it.
fn verify_nominal_source_domain(image: &ScanImage, line: &LineRecord) -> Result<()> {
    for g in line
        .glyphs
        .iter()
        .filter(|g| g.columns.iter().any(|&b| b != 0))
    {
        ensure!((1..=16).contains(&g.height), "原字格真实名义高度无效");
        let right = g
            .left
            .checked_add(g.columns.len())
            .context("原字格横坐标越界")?;
        let top = i64::from(g.top).clamp(0, image.height as i64) as usize;
        let bottom =
            (i64::from(g.top) + i64::from(g.height)).clamp(0, image.height as i64) as usize;
        let slot = Rect::new(g.left.min(image.width), top, right.min(image.width), bottom);
        ensure!(
            slot.valid() && line.rect.contains_rect(slot),
            "证据域切去原字格真实名义范围"
        );
    }
    Ok(())
}

fn validate_line_record(
    image: &ScanImage,
    l: &LineRecord,
    tables: &SystemTables,
    source: &SourceIdentity,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<paper::VerifiedPeer>>,
) -> Result<()> {
    ensure!(
        l.rect.within(image.width, image.height)
            && l.ink.rect == l.rect
            && l.paper.rect == l.rect
            && l.paper.exposed.rect == l.rect,
        "行范围不符"
    );
    ensure!(
        matches!(l.size, 8 | 10 | 12)
            && l.text.chars().count() == l.advances.len()
            && !l.text.contains('\u{fffd}'),
        "字形和字距记录不符"
    );
    let n = l.rect.area().context("行尺寸溢出")?;
    ensure!(
        l.ink.bits.len() == n
            && l.paper.exposed.bits.len() == n
            && l.paper.pixels.len() == n
            && l.ink.bits.iter().all(|&v| v <= 1)
            && l.paper.exposed.bits.iter().all(|&v| v <= 1),
        "无效的行掩模"
    );
    verify_nominal_source_domain(image, l)?;
    let mut paint = PixelMask::zeros(l.rect)?;
    let mut expected = vec![None; n];
    let mut primary = 0;
    for layer in &l.layers {
        ensure!(
            layer.mask.rect == l.rect
                && layer.mask.bits.len() == n
                && layer.mask.bits.iter().all(|&b| b <= 1)
                && layer.colors.len() == layer.mask.count(),
            "无效颜色层"
        );
        for ((x, y), c) in coords(l.rect)
            .filter(|&(x, y)| layer.mask.get(x, y))
            .zip(layer.colors.iter().copied())
        {
            let k = pos(l.rect, x, y);
            ensure!(
                expected[k].replace(c).is_none()
                    && exact_color(image, c)
                    && c.rgba != l.paper.pixels[k].rgba,
                "颜色层不完整/重复"
            );
            paint.bits[k] = 1;
            if matches!(
                layer.kind,
                LayerKind::Primary | LayerKind::InlineArt | LayerKind::GridObserved
            ) {
                ensure!(l.ink.bits[k] == 1, "主墨掩模被修改");
                primary += 1
            }
        }
    }
    ensure!(primary > 0 && primary == l.ink.count(), "主墨数量不符");
    for (x, y) in coords(l.rect) {
        let k = pos(l.rect, x, y);
        let p = l.paper.pixels[k];
        ensure!(
            paper::valid_paper_color(image, p, l.paper.kind)
                && l.paper.exposed.bits[k] == 1 - paint.bits[k]
                && image.pixel(x, y) == Some(expected[k].unwrap_or(p)),
            "源图层不能逐点重构"
        );
    }
    if let Some(w) = &l.grid {
        ensure!(
            l.rect == w.target
                && l.layers.len() == 1
                && l.layers[0].kind == LayerKind::GridObserved
                && l.capacity.is_none()
                && l.initial_imprint.is_none()
                && l.paper.kind == PaperKind::Solid
                && l.paper.shared.is_empty()
                && l.paper.pixels.iter().all(|p| *p == w.target_paper)
                && l.glyphs.len() == 1
                && l.glyphs[0].kind == VariantKind::GridObserved,
            "同色格不允许扩域或篡改其原图层"
        );
        super::grid::verify(image, w, &l.ink)?;
        return Ok(());
    }
    ensure!(
        l.layers.iter().all(|l| l.kind != LayerKind::GridObserved)
            && l.glyphs.iter().all(|g| g.kind != VariantKind::GridObserved),
        "无同色格来源证明"
    );
    let initial_glyphs: Vec<_> = l
        .glyphs
        .iter()
        .filter(|g| g.kind == VariantKind::InitialImprint)
        .collect();
    if let Some(first) = l.initial_imprint {
        let g = l.glyphs.first().context("首字投影印记缺字格")?;
        ensure!(
            initial_glyphs.len() == 1
                && g.kind == VariantKind::InitialImprint
                && g.top >= 0
                && g.left.checked_add(g.columns.len()).is_some()
                && first
                    == Rect::new(
                        g.left,
                        g.top as usize,
                        g.left + g.columns.len(),
                        g.top as usize + g.height as usize
                    ),
            "首字源投影印记不属于实际原字格"
        );
        ensure!(
            l.baseline == 0
                && l.rect.contains_rect(first)
                && first.top == 0
                && first.height() == l.size as usize,
            "首字投影印记范围无效"
        );
        let cast = l
            .layers
            .iter()
            .find(|x| x.kind == LayerKind::Shadow)
            .context("首字投影印记缺源影层")?;
        for (x, y) in coords(l.rect).filter(|&(x, y)| !first.contains(x, y)) {
            let regular = x > 0 && y > 0 && l.ink.get(x - 1, y - 1) && !l.ink.get(x, y);
            ensure!(
                cast.mask.get(x, y) == regular,
                "首字范围外的源投影与字形不符"
            );
        }
    }
    ensure!(
        l.initial_imprint.is_some() || initial_glyphs.is_empty(),
        "首字实际投影印记证件缺失"
    );
    // Validate the actual source shadow/outline silhouette even for clear-only
    // operations; valid hidden paper alone does not authorize extra erasure.
    let mut base = l
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Primary)
        .context("缺原主墨")?
        .mask
        .clone();
    let art = l
        .layers
        .iter()
        .find(|v| v.kind == LayerKind::InlineArt)
        .map(|v| &v.mask);
    for effect in l
        .layers
        .iter()
        .filter(|v| matches!(v.kind, LayerKind::Shadow | LayerKind::Outline))
    {
        let uniform = effect
            .colors
            .first()
            .is_some_and(|c| effect.colors.iter().all(|d| c == d));
        ensure!(uniform, "源影层颜色不一致");
        let source_only = effect.kind == LayerKind::Shadow
            && art.is_none()
            && l.paper.kind.uniform()
            && paper::valid_observed_cast(&base, &effect.mask);
        verify_effect_domain(
            image,
            effect,
            &base,
            art,
            source_only,
            effect.kind == LayerKind::Shadow && l.initial_imprint.is_some(),
        )?;
        for (i, &v) in effect.mask.bits.iter().enumerate() {
            base.bits[i] |= v;
        }
    }
    // Recompute independent paper inference, including hidden pixels. Source
    // reconstruction by itself could not detect tampering beneath the old ink.
    if l.paper.kind == PaperKind::SharedWitness {
        paper::revalidate_shared(
            image,
            &paint,
            &l.paper,
            &source.fingerprint,
            resolver.context("缺少共享原图见证")?,
        )?;
    } else {
        ensure!(l.paper.shared.is_empty(), "非共享证明含共享来源");
        paper::revalidate_paper(image, &paint, &l.paper, tables, &source.fingerprint)?;
    }
    verify_absent_effect_domains(image, l, &paint, tables, &source.fingerprint)?;
    if let Some(cap) = &l.capacity {
        ensure!(
            cap.rect.within(image.width, image.height)
                && cap.rect.contains_rect(l.rect)
                && cap.pixels.len() == cap.rect.area().context("扩域过大")?
                && cap.exposed.rect == cap.rect
                && cap.exposed.bits.len() == cap.pixels.len()
                && cap.shared.is_empty(),
            "扩域证明不完整"
        );
        let expanded = PixelMask::new(
            cap.rect,
            coords(cap.rect)
                .map(|(x, y)| u8::from(paint.get(x, y)))
                .collect(),
        )?;
        for (x, y) in coords(cap.rect) {
            let k = pos(cap.rect, x, y);
            ensure!(
                cap.exposed.bits[k] == 1 - expanded.bits[k]
                    && paper::valid_paper_color(image, cap.pixels[k], cap.kind),
                "扩域掩模或颜色无效"
            );
            if l.rect.contains(x, y) {
                ensure!(
                    cap.pixels[k] == l.paper.pixels[pos(l.rect, x, y)],
                    "扩域篡改原纸色"
                )
            } else {
                ensure!(
                    image.pixel(x, y) == Some(cap.pixels[k]),
                    "扩域触及没有证据的源像素"
                )
            }
        }
        paper::revalidate_paper(image, &expanded, cap, tables, &source.fingerprint)?;
    }
    Ok(())
}
fn label_shape(text: &str) -> Result<Vec<Vec<Option<String>>>> {
    let mut lines = vec![vec![]];
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            lines.push(vec![]);
            continue;
        }
        if c == '\\' {
            match chars.next() {
                Some('\\') => lines.last_mut().unwrap().push(None),
                Some('C') | Some('c') => {
                    ensure!(chars.next() == Some('['), "原文颜色标签不完整");
                    let mut code = String::new();
                    loop {
                        match chars.next() {
                            Some(']') => break,
                            Some(k) if k.is_ascii_digit() => code.push(k),
                            _ => bail!("未知原文颜色标签"),
                        }
                    }
                    lines
                        .last_mut()
                        .unwrap()
                        .push(Some(format!("color:{code}")));
                }
                _ => bail!("原文反斜线须转义"),
            }
        } else if c == '⟦' {
            let mut code = String::new();
            loop {
                match chars.next() {
                    Some('⟧') => break,
                    Some(k) if k.is_ascii_digit() => code.push(k),
                    _ => bail!("图案占位符不完整"),
                }
            }
            lines.last_mut().unwrap().push(Some(format!("art:{code}")));
        } else {
            ensure!(!c.is_control() && c != '⟧', "原文含无效字符");
            lines.last_mut().unwrap().push(None);
        }
    }
    Ok(lines)
}
fn validate_user_label(record: &FieldRecord, label: &str) -> Result<()> {
    let measured = semantic_style_text(&record.lines, &record.styles);
    ensure!(
        !label.trim().is_empty() && label_shape(&measured)? == label_shape(label)?,
        "人工原文更正须保持真实行数、字格数量、颜色及图案占位符"
    );
    Ok(())
}
pub(crate) fn override_source_label(record: &mut FieldRecord, text: &str) -> Result<()> {
    validate_user_label(record, text)?;
    record.user_label = Some(text.to_owned());
    record.text = text.to_owned();
    Ok(())
}
fn verify_original_glyphs(
    image: &ScanImage,
    line: &LineRecord,
    styles: &[InkStyle],
    tables: &SystemTables,
) -> Result<()> {
    ensure!(
        line.glyphs.len() == line.advances.len()
            && line.glyphs.iter().map(|g| g.ch).eq(line.text.chars()),
        "源字格与已测原文不同"
    );
    ensure!(
        line.advances == source_advances(&line.glyphs)?,
        "实际源字距记录不符"
    );
    let primary = layer_colors(
        line.layers
            .iter()
            .find(|l| matches!(l.kind, LayerKind::Primary | LayerKind::GridObserved))
            .context("缺原字主墨")?,
    );
    let art = line
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::InlineArt)
        .map(layer_colors)
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut style_runs = vec![None; line.glyphs.len()];
    for run in &line.styles {
        ensure!(
            run.start < run.end && run.end <= style_runs.len() && run.style < styles.len(),
            "无效色段"
        );
        for i in run.start..run.end {
            ensure!(style_runs[i].replace(run.style).is_none(), "色段相互重叠")
        }
    }
    for (i, g) in line.glyphs.iter().enumerate() {
        ensure!(g.advance >= 0, "原字距记录不符");
        if i == 0 {
            ensure!(line.origin == g.origin, "原首字横坐标不同")
        }
        let dots = g.dots()?;
        for (x, y, dx, yy) in dots {
            ensure!(
                line.rect.contains(x, y) && line.ink.get(x, y),
                "原字格与主墨或图案层发生冲突"
            );
            seen.insert((x, y));
            if g.ch == '￼' {
                ensure!(art.contains_key(&(x, y)), "图案源码与实图不符");
                continue;
            }
            let si = style_runs[i].context("可见字格没有实测色段")?;
            if line.grid.is_some() {
                ensure!(primary.contains_key(&(x, y)), "同色格可见原墨未被证实");
                continue;
            }
            ensure!(
                !matches!(styles[si], InkStyle::GridColumns(_)),
                "普通字格不能使用同色格供体样式"
            );
            let color = style_color(
                &styles[si],
                dx.rem_euclid(16),
                (yy - line.baseline).clamp(0, i32::from(line.size) - 1),
            )?;
            let actual = primary.get(&(x, y)).context("字格缺实际原墨")?;
            ensure!(
                color.rgba == actual.rgba && (color.index.is_none() || color.index == actual.index),
                "色段与原始字形的实际笔画像素不一致"
            );
        }
    }
    if let Some(w) = &line.grid {
        let g = &line.glyphs[0];
        ensure!(
            g.ch == w.ch
                && g.face == w.face
                && g.left == w.target.left
                && g.top == w.target.top as i32
                && g.origin == w.target.left as i32
                && g.height == w.size
                && g.advance == w.size as i16
                && !g.bold
                && line.baseline == w.target.top as i32
                && !line.bold,
            "同色格原字码点或位置与供体证据不符"
        );
        let style = &styles[style_runs[0].context("同色格缺供体字色")?];
        let measured = style_evidence(&grid_samples(image, w)?, w.size, tables)
            .and_then(finish_style)
            .or_else(|_| grid_column_style(image, w))?;
        ensure!(*style == measured, "同色格色层并非原供体的确定性独立证明");
        for (x, y, p) in grid_samples(image, w)? {
            let c = style_color(style, x as i32, y as i32)?;
            ensure!(
                c.rgba == p.rgba && (c.index.is_none() || c.index == p.index),
                "同色格样式不是实际供体颜色"
            );
        }
    }
    ensure!(seen.len() == line.ink.count(), "原主墨/图案出现未归属像素");
    Ok(())
}
fn verify_record_with_peers(
    image: &ScanImage,
    r: &FieldRecord,
    tables: &SystemTables,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<paper::VerifiedPeer>>,
) -> Result<()> {
    ensure!(
        r.transform == image.transform
            && r.rect.within(image.width, image.height)
            && !r.lines.is_empty()
            && !r.styles.is_empty(),
        "字段源范围不符"
    );
    if r.lines.iter().any(|l| l.grid.is_some()) {
        ensure!(
            r.lines.len() == 1
                && r.inline_art.is_empty()
                && r.banner.is_none()
                && r.continuation.is_empty(),
            "同色格不能与其他原始物理格拼接"
        );
    }
    if let Some(label) = &r.user_label {
        ensure!(r.text == *label, "人工原文标签不一致");
        validate_user_label(r, label)?;
    } else {
        ensure!(
            r.text == semantic_style_text(&r.lines, &r.styles),
            "字段文字或样式标记不一致"
        );
    }
    let mut all = HashSet::new();
    for line in &r.lines {
        ensure!(r.rect.contains_rect(line.rect), "行超出字段");
        validate_line_record(image, line, tables, &r.source, resolver)?;
        verify_original_glyphs(image, line, &r.styles, tables)?;
        for run in &line.styles {
            ensure!(
                run.start < run.end
                    && run.end <= line.text.chars().count()
                    && run.style < r.styles.len(),
                "无效样式区间"
            )
        }
        for layer in &line.layers {
            for xy in coords(layer.mask.rect).filter(|&(x, y)| layer.mask.get(x, y)) {
                ensure!(all.insert(xy), "源墨层重叠")
            }
        }
    }
    let markers = r
        .lines
        .iter()
        .map(|l| l.text.matches('￼').count())
        .sum::<usize>();
    ensure!(markers == r.inline_art.len(), "图案占位符数量不符");
    let mut art_points = HashSet::new();
    for (i, art) in r.inline_art.iter().enumerate() {
        ensure!(
            art.number == i + 1
                && art.row < r.lines.len()
                && art.width > 0
                && art.height > 0
                && !art.pixels.is_empty(),
            "图案证明无效"
        );
        let line = &r.lines[art.row];
        let art_glyph = r
            .lines
            .iter()
            .flat_map(|l| &l.glyphs)
            .filter(|g| g.ch == '￼')
            .nth(i)
            .context("图案原字格缺失")?;
        ensure!(
            art_glyph.left == art.source_x
                && art_glyph.top == art.source_y
                && art.width == art_glyph.advance as usize
                && art.height == art_glyph.height as usize
                && art.offset
                    == [
                        art_glyph.left as i32 - art_glyph.origin,
                        art_glyph.top - line.baseline
                    ]
                && line.glyphs.iter().any(|g| g == art_glyph),
            "图案格距、源位或偏移不符"
        );
        let source_art = line
            .layers
            .iter()
            .find(|l| l.kind == LayerKind::InlineArt)
            .context("缺少原图案层")?;
        let colors = layer_colors(source_art);
        for (p, c) in &art.pixels {
            ensure!(p[0] < art.width && p[1] < art.height, "图案点超出原格");
            let x = art.source_x.checked_add(p[0]).context("图案横坐标")?;
            let y = art
                .source_y
                .checked_add(i32::try_from(p[1])?)
                .context("图案纵坐标")?;
            ensure!(
                y >= 0
                    && line.rect.contains(x, y as usize)
                    && colors.get(&(x, y as usize)) == Some(c)
                    && art_points.insert((x, y as usize)),
                "源图案颜色、原位或遮罩不符"
            );
        }
    }
    let count = r
        .lines
        .iter()
        .flat_map(|l| &l.layers)
        .filter(|l| l.kind == LayerKind::InlineArt)
        .map(|l| l.mask.count())
        .sum::<usize>();
    ensure!(count == art_points.len(), "图案层有未证像素");
    if !r.continuation.is_empty() {
        ensure!(
            r.kind == FieldKind::Paragraph && r.lines.len() >= 2,
            "额外行不是原段落"
        );
        let last = r.lines.last().unwrap();
        let pitch = r.lines[1].baseline - r.lines[0].baseline;
        ensure!(
            (8..=32).contains(&pitch)
                && r.lines
                    .windows(2)
                    .all(|p| (p[1].baseline - p[0].baseline - pitch).abs() <= 1),
            "段落行距不一致"
        );
        for (i, extra) in r.continuation.iter().enumerate() {
            let delta = (i + 1) * pitch as usize;
            ensure!(
                extra.baseline == last.baseline + delta as i32
                    && extra.paper.rect.top == last.rect.top + delta
                    && extra.paper.rect.bottom == last.rect.bottom + delta,
                "新增行位置错误"
            );
            let actual = paper::continuation_paper(
                image,
                &last.paper,
                extra.paper.rect,
                &r.protected,
                &r.source.fingerprint,
            )
            .context("新增行底纸证据失效")?;
            ensure!(
                actual.pixels == extra.paper.pixels && actual.exposed == extra.paper.exposed,
                "新增行纸面不能重新验证"
            );
        }
    }
    for style in &r.styles {
        match style {
            InkStyle::Rows(v) => ensure!(
                !v.is_empty() && v.iter().all(|&c| exact_color(image, c)),
                "无效原行墨色"
            ),
            InkStyle::GridColumns(v) => ensure!(
                r.lines.len() == 1
                    && r.lines[0].grid.is_some()
                    && !v.is_empty()
                    && v.iter().flatten().all(|&c| exact_color(image, c)),
                "无效的原格前景列色"
            ),
            InkStyle::Tile {
                width,
                height,
                colors,
            } => ensure!(
                *width > 0
                    && *height > 0
                    && width.checked_mul(*height) == Some(colors.len())
                    && colors.iter().all(|&c| exact_color(image, c)),
                "无效原墨纹理"
            ),
            InkStyle::System {
                source,
                slot,
                rgb565,
                colors,
            } => ensure!(
                colors.len() == 256
                    && tables.styles.iter().any(|s| s.source == *source
                        && s.slot == *slot
                        && if *rgb565 {
                            s.rgb565 == *colors
                        } else {
                            s.samples == *colors
                        }),
                "System色表已改变"
            ),
        }
    }
    Ok(())
}
pub(crate) trait TargetGlyphs {
    fn measure(&mut self, size: u8, c: char) -> Result<TargetGlyph>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetGlyph {
    pub advance: i32,
    pub dots: Vec<(i32, i32)>,
}
#[derive(Clone, Copy)]
struct Styled {
    ch: char,
    style: usize,
}
fn styled(text: &str, n: usize) -> Result<Vec<Vec<Styled>>> {
    let mut lines = vec![vec![]];
    let mut active = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            continue;
        }
        if c == '\n' {
            lines.push(vec![]);
            continue;
        }
        if c == '\\' {
            match chars.next() {
                Some('\\') => lines.last_mut().unwrap().push(Styled {
                    ch: '\\',
                    style: active,
                }),
                Some('C') | Some('c') => {
                    ensure!(chars.next() == Some('['), "颜色标记缺少括号");
                    let mut s = String::new();
                    loop {
                        match chars.next() {
                            Some(']') => break,
                            Some(v) if v.is_ascii_digit() && s.len() < 5 => s.push(v),
                            _ => bail!("未知颜色标记"),
                        }
                    }
                    active = s.parse()?;
                    ensure!(active < n, "颜色标记不属于源字段");
                }
                _ => bail!("未转义的反斜线"),
            }
        } else {
            ensure!(
                !c.is_control() && !matches!(c, '\u{fffd}' | '\u{fffc}'),
                "未识别字符或无效图案标记"
            );
            lines.last_mut().unwrap().push(Styled {
                ch: c,
                style: active,
            });
        }
    }
    Ok(lines)
}
fn style_color(s: &InkStyle, x: i32, y: i32) -> Result<PixelColor> {
    Ok(match s {
        InkStyle::Rows(v) => *v
            .get(y.clamp(0, v.len().saturating_sub(1) as i32) as usize)
            .context("墨色为空")?,
        InkStyle::GridColumns(v) => v
            .get(usize::try_from(x)?)
            .copied()
            .flatten()
            .context("译字需要源格从未观察的前景列色")?,
        InkStyle::Tile {
            width,
            height,
            colors,
        } => {
            colors[(y.rem_euclid(*height as i32) as usize) * width
                + x.rem_euclid(*width as i32) as usize]
        }
        InkStyle::System { colors, .. } => PixelColor {
            rgba: colors[((y + 2).rem_euclid(16) * 16 + (x + 2).rem_euclid(16)) as usize],
            index: None,
        },
    })
}
fn glyph_extent(g: &TargetGlyph) -> (i32, i32) {
    if g.dots.is_empty() {
        (0, g.advance)
    } else {
        (
            g.dots.iter().map(|a| a.0).min().unwrap_or(0),
            g.dots.iter().map(|a| a.0).max().unwrap_or(0) + 1,
        )
    }
}
#[derive(Clone)]
struct Unit {
    style: usize,
    ch: char,
    glyph: TargetGlyph,
}
fn row_span(units: &[Unit]) -> (i32, i32) {
    let (mut pen, mut l, mut r) = (0, 0, 0);
    for u in units {
        let (ext_l, ext_r) = glyph_extent(&u.glyph);
        l = l.min(pen + ext_l);
        r = r.max(pen + ext_r);
        pen += u.glyph.advance;
    }
    (l, r.max(pen))
}
fn wrap(units: &[Unit], limits: &[usize], preferred: &[usize]) -> Option<Vec<Vec<Unit>>> {
    // Same measured glyph widths, fewer broken punctuation/Latin words,
    // and preserve old break positions where feasible.
    let mut states = BTreeMap::from([(0, (0usize, 0usize, Vec::<usize>::new()))]);
    for (i, &limit) in limits.iter().enumerate() {
        let mut next = BTreeMap::new();
        let remaining = limits.len() - i - 1;
        for (a, (penalty, distance, cuts)) in states {
            for b in a + 1..=units.len().saturating_sub(remaining) {
                let (l, r) = row_span(&units[a..b]);
                if r - l > limit as i32 {
                    break;
                }
                if remaining == 0 && b != units.len() {
                    continue;
                }
                let before = units[b - 1].ch;
                let after = units.get(b).map_or(' ', |v| v.ch);
                let bad = "（【「『“".contains(before)
                    || "，。！？；：、）》】」』”".contains(after)
                    || (before.is_ascii_alphanumeric() && after.is_ascii_alphanumeric());
                let cost = (
                    penalty + usize::from(bad),
                    distance + b.abs_diff(*preferred.get(i).unwrap_or(&b)),
                    {
                        let mut c = cuts.clone();
                        c.push(b);
                        c
                    },
                );
                if next.get(&b).is_none_or(|old| &cost < old) {
                    next.insert(b, cost);
                }
            }
        }
        states = next;
    }
    let (_, _, cuts) = states.remove(&units.len())?;
    let mut out = vec![];
    let mut start = 0;
    for b in cuts {
        out.push(units[start..b].to_vec());
        start = b
    }
    Some(out)
}
fn role_blocks(roles: &[RoleEvidence], x: usize, y: usize) -> bool {
    roles.iter().any(|r| {
        !matches!(
            r.kind,
            RoleKind::TranslationCandidate | RoleKind::Unreferenced
        ) && r.rect.is_none_or(|a| a.contains(x, y))
            && r.mask.as_ref().is_none_or(|m| m.get(x, y))
    })
}
fn shape_cast(layer: &LayerProof, ink: &PixelMask) -> Result<Vec<(i32, i32)>> {
    shape_cast_excluding(layer, ink, None)
}
fn shape_cast_excluding(
    layer: &LayerProof,
    ink: &PixelMask,
    art: Option<&PixelMask>,
) -> Result<Vec<(i32, i32)>> {
    matching_effect_models(layer, ink, art)?
        .into_iter()
        .next()
        .context("源影或外描不是可确定图层形状")
}

/// Keep all exact in-domain explanations for source verification. Choosing the
/// first matching clipped shape must not hide a possible real exterior cast.
fn physical_effect_models(kind: LayerKind) -> Result<Vec<Vec<(i32, i32)>>> {
    Ok(match kind {
        LayerKind::Shadow => vec![vec![(1, 1)], vec![(1, 0)], vec![(0, 1)]],
        LayerKind::Outline => vec![
            vec![(0, -1), (0, 1), (-1, 0), (1, 0)],
            (-1..=1)
                .flat_map(|x| (-1..=1).map(move |y| (x, y)))
                .filter(|&p| p != (0, 0))
                .collect(),
            (-2i32..=2)
                .flat_map(|x| (-2i32..=2).map(move |y| (x, y)))
                .filter(|&(x, y)| x.abs() + y.abs() <= 2 && (x, y) != (0, 0))
                .collect(),
        ],
        _ => bail!("不支持的源图层"),
    })
}

fn matching_effect_models(
    layer: &LayerProof,
    ink: &PixelMask,
    art: Option<&PixelMask>,
) -> Result<Vec<Vec<(i32, i32)>>> {
    let mut expected = HashSet::new();
    let actual: HashSet<_> = coords(layer.mask.rect)
        .filter(|&(x, y)| layer.mask.get(x, y))
        .collect();
    let mut models = Vec::new();
    for opt in physical_effect_models(layer.kind)? {
        expected.clear();
        for (x, y) in coords(ink.rect).filter(|&(x, y)| ink.get(x, y)) {
            for &(dx, dy) in &opt {
                let a = x as i64 + dx as i64;
                let b = y as i64 + dy as i64;
                if a < 0 || b < 0 {
                    continue;
                }
                let (a, b) = (a as usize, b as usize);
                if ink.rect.contains(a, b) && !ink.get(a, b) && art.is_none_or(|m| !m.get(a, b)) {
                    expected.insert((a, b));
                }
            }
        }
        if expected == actual {
            models.push(opt);
        }
    }
    Ok(models)
}

/// Source-only damaged casts retain the normal (+1,+1) projection and can
/// additionally prove one physical cardinal displacement of a missing run.
/// Derive this from the observed masks again, never from serialized offsets.
fn measured_observed_offsets(layer: &LayerProof, ink: &PixelMask) -> Result<Vec<(i32, i32)>> {
    let expected: HashSet<_> = coords(ink.rect)
        .filter(|&(x, y)| ink.get(x, y))
        .filter_map(|(x, y)| Some((x.checked_add(1)?, y.checked_add(1)?)))
        .filter(|&(x, y)| ink.rect.contains(x, y) && !ink.get(x, y))
        .collect();
    let actual: HashSet<_> = coords(layer.mask.rect)
        .filter(|&(x, y)| layer.mask.get(x, y))
        .collect();
    let missing: HashSet<_> = expected.difference(&actual).copied().collect();
    let extra: HashSet<_> = actual.difference(&expected).copied().collect();
    let mut offsets = vec![(1, 1)];
    if !extra.is_empty() {
        for (dx, dy) in [(1i32, 0), (-1, 0), (0, 1), (0, -1)] {
            let shifted: HashSet<_> = missing
                .iter()
                .filter_map(|&(x, y)| {
                    let a = x as i64 + i64::from(dx);
                    let b = y as i64 + i64::from(dy);
                    (a >= 0 && b >= 0).then_some((a as usize, b as usize))
                })
                .collect();
            if shifted == extra {
                offsets.push((1 + dx, 1 + dy));
            }
        }
        ensure!(offsets.len() == 2, "源偏移投影无唯一物理观测");
    }
    Ok(offsets)
}

/// Reconstruct the possible exterior effect footprint from the immutable
/// frame, not the rectangle in the exchange record. An original same-colour
/// point outside that rectangle could be omitted cast (or unrelated art); in
/// either case this record cannot authorize its erasure or leave a partial
/// glyph behind. Identical RGBA at another native index is still ambiguous.
/// Actual frame edges clip naturally and unrelated exterior pixels are neither
/// consumed nor modified. The leading special imprint is entirely contained
/// in its independently checked first cell; every exterior prediction for it
/// is normal (+1,+1), as proven outside that cell by the source contract.
fn verify_effect_domain(
    image: &ScanImage,
    layer: &LayerProof,
    ink: &PixelMask,
    art: Option<&PixelMask>,
    source_only: bool,
    initial: bool,
) -> Result<()> {
    let mut models = matching_effect_models(layer, ink, art)?;
    if initial {
        models = vec![vec![(1, 1)]];
    } else if source_only {
        models.push(measured_observed_offsets(layer, ink)?);
    }
    ensure!(!models.is_empty(), "实际源投影/外描未获独立形状证明");
    let offsets = models.into_iter().flatten().collect::<BTreeSet<_>>();
    let color = layer.colors.first().context("空源效果层")?.rgba;
    for (x, y) in coords(ink.rect).filter(|&(x, y)| ink.get(x, y)) {
        for &(dx, dy) in &offsets {
            let a = x as i64 + i64::from(dx);
            let b = y as i64 + i64::from(dy);
            if a < 0 || b < 0 {
                continue;
            }
            let (a, b) = (a as usize, b as usize);
            ensure!(
                ink.rect.contains(a, b) || image.pixel(a, b).is_none_or(|c| c.rgba != color),
                "原图效果层可能延伸到证据域外"
            );
        }
    }
    Ok(())
}

/// A complete expected effect may fall outside a saved row's bounds. With
/// no corresponding recorded layer there is no trusted shade to compare, so
/// only reject when the *entire* in-frame geometric effect has one actual
/// opaque colour and a newly inferred independent source paper supports it.
/// In particular a nearby icon, bar or different-colour edge is not enough.
fn verify_absent_effect_domains(
    image: &ScanImage,
    line: &LineRecord,
    paint: &PixelMask,
    tables: &SystemTables,
    identity: &str,
) -> Result<()> {
    let primary = line
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Primary)
        .context("缺原主墨")?;
    let art = line
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::InlineArt)
        .map(|l| &l.mask);
    let shadow = line.layers.iter().find(|l| l.kind == LayerKind::Shadow);
    let outline = line.layers.iter().find(|l| l.kind == LayerKind::Outline);
    for (kind, present) in [(LayerKind::Shadow, shadow), (LayerKind::Outline, outline)] {
        if present.is_some() {
            continue;
        }
        let mut base = primary.mask.clone();
        if kind == LayerKind::Outline {
            if let Some(cast) = shadow {
                for (i, &v) in cast.mask.bits.iter().enumerate() {
                    base.bits[i] |= v;
                }
            }
        }
        for offsets in physical_effect_models(kind)? {
            let mut extra = HashSet::new();
            let mut outside = true;
            'ink: for (x, y) in coords(base.rect).filter(|&(x, y)| base.get(x, y)) {
                for &(dx, dy) in &offsets {
                    let a = x as i64 + i64::from(dx);
                    let b = y as i64 + i64::from(dy);
                    if a < 0 || b < 0 {
                        continue;
                    }
                    let (a, b) = (a as usize, b as usize);
                    if image.pixel(a, b).is_none()
                        || base.get(a, b)
                        || art.is_some_and(|m| m.get(a, b))
                    {
                        continue;
                    }
                    if line.rect.contains(a, b) {
                        outside = false;
                        break 'ink;
                    }
                    extra.insert((a, b));
                }
            }
            if !outside || extra.is_empty() {
                continue;
            }
            let Some(shade) = extra
                .iter()
                .next()
                .and_then(|&(x, y)| image.pixel(x, y))
                .map(|c| c.rgba)
            else {
                continue;
            };
            if shade[3] != 255
                || primary.colors.iter().any(|c| c.rgba == shade)
                || extra
                    .iter()
                    .any(|&(x, y)| image.pixel(x, y).is_none_or(|c| c.rgba != shade))
            {
                continue;
            }
            ensure!(
                !paper::supports_exterior_effect(
                    image,
                    &line.paper,
                    paint,
                    &extra,
                    shade,
                    tables,
                    identity
                ),
                "证据域可能遗漏整个原图效果层"
            );
        }
    }
    Ok(())
}

/// Produce edits already bounded to original source coordinates; callers may
/// merge only disjoint plans. There is no mutable canvas to roll back on failure.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PaintOptions {
    pub fit: bool,
    pub bounds: Option<Rect>,
    pub alignment: Option<Alignment>,
}
pub(crate) fn paint_with_options(
    image: &ScanImage,
    r: &FieldRecord,
    text: &str,
    glyphs: &mut impl TargetGlyphs,
    tables: &SystemTables,
    external: &[RoleEvidence],
    clear: bool,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<paper::VerifiedPeer>>,
    options: PaintOptions,
) -> Result<Vec<PixelEdit>> {
    verify_record_with_peers(image, r, tables, resolver)?;
    if r.lines.iter().any(|l| l.grid.is_some()) {
        ensure!(
            r.lines.len() == 1
                && r.inline_art.is_empty()
                && r.banner.is_none()
                && r.continuation.is_empty()
                && options.bounds.is_none_or(|q| q == r.rect),
            "同色格只允许原格内独立改写"
        );
    }
    let mut paper_map = HashMap::new();
    let mut edits = BTreeMap::new();
    for line in &r.lines {
        for (x, y) in coords(line.rect) {
            let p = line.paper.pixels[pos(line.rect, x, y)];
            if let Some(old) = paper_map.insert((x, y), p) {
                ensure!(old == p, "两行底图证明不相容")
            }
            if !line.paper.exposed.get(x, y) {
                ensure!(
                    !role_blocks(&r.protected, x, y) && !role_blocks(external, x, y),
                    "源字触及保护像素"
                );
                edits.insert((x, y), p);
            }
        }
    }
    if !clear {
        let mut source_bounds: Vec<_> = r.lines.iter().map(|l| l.rect).collect();
        let use_capacity = options.fit || options.bounds.is_some();
        if use_capacity {
            for (i, l) in r.lines.iter().enumerate() {
                if let Some(cap) = &l.capacity {
                    for (x, y) in coords(cap.rect) {
                        let c = cap.pixels[pos(cap.rect, x, y)];
                        if let Some(old) = paper_map.get(&(x, y)) {
                            ensure!(*old == c, "扩域与另一行原纸冲突");
                        } else if !role_blocks(&r.protected, x, y) && !role_blocks(external, x, y) {
                            paper_map.insert((x, y), c);
                        }
                    }
                    source_bounds[i] = cap.rect;
                }
            }
        }
        let mut target_lines = r
            .lines
            .iter()
            .map(|l| (l, l.baseline, l.origin, l.rect))
            .collect::<Vec<_>>();
        if options.fit && options.bounds.is_none() && r.kind == FieldKind::Paragraph {
            let last = r.lines.last().unwrap();
            for extra in &r.continuation {
                let rect = extra.paper.rect;
                for (x, y) in coords(rect) {
                    if !role_blocks(&r.protected, x, y) && !role_blocks(external, x, y) {
                        let c = extra.paper.pixels[pos(rect, x, y)];
                        if let Some(old) = paper_map.get(&(x, y)) {
                            ensure!(*old == c, "新增行纸面冲突")
                        } else {
                            paper_map.insert((x, y), c);
                        }
                    }
                }
                source_bounds.push(rect);
                target_lines.push((last, extra.baseline, last.origin, rect));
            }
        }
        let mut y_offset = 0i32;
        if let Some(request) = options.bounds {
            ensure!(
                request.within(image.width, image.height),
                "手动放置超出原图"
            );
            y_offset = i32::try_from(request.top)? - i32::try_from(r.rect.top)?;
            for (i, b) in source_bounds.iter_mut().enumerate() {
                let y0 = r.lines[i].rect.top as i32 + y_offset;
                let y1 = r.lines[i].rect.bottom as i32 + y_offset;
                ensure!(y0 >= 0 && y1 > y0, "手动纵向定位无效");
                let clipped = b
                    .intersect(Rect::new(
                        request.left,
                        y0 as usize,
                        request.right,
                        y1 as usize,
                    ))
                    .context("手动布局不在已验证纸面")?;
                ensure!(
                    clipped.top == y0 as usize
                        && clipped.bottom == y1 as usize
                        && clipped.left == request.left
                        && clipped.right == request.right,
                    "手动框跨出独立证据"
                );
                *b = clipped;
            }
        }
        ensure!(
            !text.chars().any(|c| matches!(c as u32, 0xe000..=0xe0ff)),
            "图案内部标记无效"
        );
        let mut input = text.to_owned();
        for a in &r.inline_art {
            ensure!(a.number <= 256, "图案数量超出安全上限");
            let token = format!("⟦{}⟧", a.number);
            ensure!(
                input.matches(&token).count() == 1,
                "每个源图案应保留恰好一个占位符"
            );
            input = input.replace(
                &token,
                &char::from_u32(0xe000 + a.number as u32 - 1)
                    .context("图案编号")?
                    .to_string(),
            );
        }
        ensure!(!input.contains(['⟦', '⟧']), "未知或重复图案占位符");
        let parsed = styled(&input, r.styles.len())?;

        let size = r.lines[0].size;
        ensure!(
            r.lines.iter().all(|l| l.size == size),
            "跨字号字段须独立排版"
        );
        let mut all = Vec::new();
        let mut explicit = Vec::new();
        for row in parsed {
            let mut units = vec![];
            for u in row {
                let g = if (0xe000..=0xe0ff).contains(&(u.ch as u32)) {
                    let art = r
                        .inline_art
                        .get((u.ch as u32 - 0xe000) as usize)
                        .context("图案编号不存在")?;
                    TargetGlyph {
                        advance: art.width as i32,
                        dots: art
                            .pixels
                            .iter()
                            .map(|(p, _)| {
                                (p[0] as i32 + art.offset[0], p[1] as i32 + art.offset[1])
                            })
                            .collect(),
                    }
                } else {
                    glyphs.measure(size, u.ch)?
                };
                ensure!(g.advance > 0 && g.advance <= 64, "目标字体字宽无效");
                units.push(Unit {
                    style: u.style,
                    ch: u.ch,
                    glyph: g,
                });
            }
            all.extend(units.iter().cloned());
            explicit.push(units);
        }
        let limits = source_bounds.iter().map(|b| b.width()).collect::<Vec<_>>();
        let preferred = explicit
            .iter()
            .scan(0, |s, l| {
                *s += l.len();
                Some(*s)
            })
            .collect::<Vec<_>>();
        let rows = if r.kind == FieldKind::Vertical {
            ensure!(all.len() <= r.lines.len(), "竖排译文超出已验证格数");
            all.into_iter().map(|u| vec![u]).collect()
        } else if explicit.len() <= source_bounds.len()
            && explicit.iter().zip(&limits).all(|(row, &w)| {
                let (l, r) = row_span(row);
                r - l <= w as i32
            })
        {
            explicit
        } else if matches!(r.kind, FieldKind::Paragraph | FieldKind::Horizontal) {
            ensure!(
                explicit.len() <= limits.len(),
                "译文显式行数超出独立验证的空白段落"
            );
            let minimum = explicit.len().max(1);
            (minimum..=limits.len())
                .find_map(|n| wrap(&all, &limits[..n], &preferred))
                .context("译文按原测量范围不能排入段落")?
        } else {
            bail!("译文超出已证明的原图排版范围")
        };
        // If a source field contains multiple independently measured styles,
        // each must remain explicitly represented. Do not paint a second colour
        // segment as the first colour or silently lose protected inline art.
        let used: BTreeSet<_> = rows
            .iter()
            .flatten()
            .filter(|u| !u.ch.is_whitespace() && !(0xe000..=0xe0ff).contains(&(u.ch as u32)))
            .map(|u| u.style)
            .collect();
        ensure!(
            r.styles.len() <= 1 || used.len() == r.styles.len(),
            "译文须保留全部源颜色段"
        );
        let mut art_target = HashMap::<(usize, usize), PixelColor>::new();
        let mut primary = HashMap::new();
        let mut secondary: HashMap<(usize, usize), PixelColor> = HashMap::new();
        for (((line, nominal_baseline, nominal_origin, nominal_rect), units), cap) in
            target_lines.into_iter().zip(rows).zip(source_bounds)
        {
            let (l, h) = row_span(&units);
            let width = h - l;
            let chosen = if options.bounds.is_some() || width > nominal_rect.width() as i32 {
                cap
            } else {
                nominal_rect
            };
            let left = chosen.left as i32;
            let base_origin = if options.bounds.is_some() {
                left
            } else {
                nominal_origin
            };
            let baseline = nominal_baseline + y_offset;
            let mut pen = match options.alignment.unwrap_or(r.alignment) {
                Alignment::Left => base_origin.max(left - l).min(chosen.right as i32 - h),
                Alignment::Center => left + (chosen.width() as i32 - width) / 2 - l,
                Alignment::Right => chosen.right as i32 - h,
            };
            let mut row_ink = HashMap::new();
            let source_sequence = units.len() == line.glyphs.len()
                && units.iter().zip(&line.glyphs).all(|(u, g)| {
                    u.ch == g.ch || ((0xe000..=0xe0ff).contains(&(u.ch as u32)) && g.ch == '￼')
                });
            let tracking = line
                .glyphs
                .windows(2)
                .enumerate()
                .map(|(i, g)| line.advances[i] - g[0].advance)
                .collect::<Vec<_>>();
            let tracking = if tracking.len() >= 2
                && (1..=2).contains(&tracking[0])
                && tracking.iter().all(|&v| v == tracking[0])
            {
                i32::from(tracking[0])
            } else {
                0
            };
            for (unit_index, u) in units.into_iter().enumerate() {
                let step = if source_sequence {
                    i32::from(line.advances[unit_index])
                } else {
                    u.glyph.advance + tracking
                };
                if (0xe000..=0xe0ff).contains(&(u.ch as u32)) {
                    let art = &r.inline_art[(u.ch as u32 - 0xe000) as usize];
                    for (p, c) in &art.pixels {
                        let x = pen + art.offset[0] + p[0] as i32;
                        let y = baseline + art.offset[1] + p[1] as i32;
                        ensure!(x >= 0 && y >= 0, "译文图案越界");
                        let p = (x as usize, y as usize);
                        ensure!(
                            cap.contains(p.0, p.1)
                                && paper_map.contains_key(&p)
                                && art_target.insert(p, *c).is_none(),
                            "译文图案超出独立底图或重叠"
                        );
                    }
                    pen += step;
                    continue;
                }
                for &(dx, dy) in &u.glyph.dots {
                    let color = style_color(&r.styles[u.style], dx, dy)?;
                    for bold in 0..=i32::from(line.bold) {
                        let (x, y) = (pen + dx + bold, baseline + dy);
                        ensure!(x >= 0 && y >= 0, "目标字形偏移越界");
                        let pt = (x as usize, y as usize);
                        ensure!(
                            cap.contains(pt.0, pt.1) && paper_map.contains_key(&pt),
                            "目标笔画超出独立证明纸面"
                        );
                        if let Some(old) = row_ink.insert(pt, color) {
                            ensure!(old == color, "重叠目标笔画颜色冲突")
                        }
                    }
                }
                pen += step;
            }
            if let Some(w) = &line.grid {
                ensure!(!row_ink.is_empty(), "同色格译字无可见模板");
                for &(x, y) in row_ink.keys() {
                    let p = (x + 1, y + 1);
                    ensure!(
                        cap.contains(p.0, p.1) && paper_map.contains_key(&p),
                        "同色格译文投影超出原格"
                    );
                    if !row_ink.contains_key(&p) {
                        ensure!(secondary.insert(p, w.shade).is_none(), "同色格影层重叠");
                    }
                }
                ensure!(!secondary.is_empty(), "同色格译文没有确证可见投影");
                for (p, c) in row_ink {
                    if c.rgba == w.target_paper.rgba {
                        ensure!(
                            c.index == w.target_paper.index && c.rgba[3] == 255,
                            "同色格不可混淆调色索引"
                        );
                        continue;
                    }
                    ensure!(primary.insert(p, c).is_none(), "同色格目标层重叠");
                }
                continue;
            }
            let mut base_mask = line
                .layers
                .iter()
                .find(|l| l.kind == LayerKind::Primary)
                .context("缺少主墨层")?
                .mask
                .clone();
            for layer in line
                .layers
                .iter()
                .filter(|x| matches!(x.kind, LayerKind::Shadow | LayerKind::Outline))
            {
                let offsets = if layer.kind == LayerKind::Shadow
                    && (line.initial_imprint.is_some()
                        || line.paper.kind.uniform()
                            && paper::valid_observed_cast(&base_mask, &layer.mask))
                {
                    vec![(1, 1)]
                } else {
                    shape_cast(layer, &base_mask).or_else(|_| {
                        let art = line
                            .layers
                            .iter()
                            .find(|l| l.kind == LayerKind::InlineArt)
                            .map(|l| &l.mask);
                        shape_cast_excluding(layer, &base_mask, art)
                    })?
                };
                let color = *layer.colors.first().context("空影层")?;
                ensure!(
                    layer.colors.iter().all(|&p| p == color),
                    "非一致影层需独立纹理样式"
                );
                let mut dots: HashSet<_> = row_ink.keys().copied().collect();
                if layer.kind == LayerKind::Outline {
                    dots.extend(
                        secondary
                            .keys()
                            .copied()
                            .filter(|pt| cap.contains(pt.0, pt.1)),
                    )
                }
                for (x, y) in dots {
                    for &(dx, dy) in &offsets {
                        let (a, b) = (x as i64 + dx as i64, y as i64 + dy as i64);
                        ensure!(a >= 0 && b >= 0, "译文影层越界");
                        let p = (a as usize, b as usize);
                        if row_ink.contains_key(&p) {
                            continue;
                        }
                        ensure!(
                            cap.contains(p.0, p.1) && paper_map.contains_key(&p),
                            "译文投影超出独立证明纸面"
                        );
                        if let Some(old) = secondary.insert(p, color) {
                            ensure!(old == color, "目标图层冲突")
                        }
                    }
                }
                for (i, &v) in layer.mask.bits.iter().enumerate() {
                    base_mask.bits[i] |= v
                }
            }
            for (p, c) in row_ink {
                if let Some(old) = primary.insert(p, c) {
                    ensure!(old == c, "两个目标行墨发生冲突")
                }
            }
        }
        ensure!(
            art_target
                .keys()
                .all(|p| !secondary.contains_key(p) && !primary.contains_key(p)),
            "图案与目标墨影发生重叠"
        );
        for (p, c) in secondary
            .into_iter()
            .chain(primary.into_iter())
            .chain(art_target.into_iter())
        {
            let bg = paper_map.get(&p).context("写回超出证明范围")?;
            ensure!(
                c.rgba != bg.rgba
                    && c.rgba[3] == 255
                    && !role_blocks(&r.protected, p.0, p.1)
                    && !role_blocks(external, p.0, p.1),
                "目标墨影不可见或触及保护区"
            );
            edits.insert(p, c);
        }
    }
    // Expanded pixels are allowed only through the exact 1x/2x source transform.
    let mut result = vec![];
    for ((x, y), color) in edits {
        let b = image
            .transform
            .original_rect(Rect::new(x, y, x + 1, y + 1))
            .context("原坐标无效")?;
        for (x, y) in coords(b) {
            ensure!(x < r.source.width && y < r.source.height, "写回超出原图");
            result.push(PixelEdit { x, y, color });
        }
    }
    Ok(result)
}

pub(crate) fn paint_with_peers(
    image: &ScanImage,
    r: &FieldRecord,
    text: &str,
    glyphs: &mut impl TargetGlyphs,
    tables: &SystemTables,
    external: &[RoleEvidence],
    clear: bool,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<paper::VerifiedPeer>>,
) -> Result<Vec<PixelEdit>> {
    paint_with_options(
        image,
        r,
        text,
        glyphs,
        tables,
        external,
        clear,
        resolver,
        PaintOptions::default(),
    )
}
pub(crate) fn paint(
    image: &ScanImage,
    r: &FieldRecord,
    text: &str,
    glyphs: &mut impl TargetGlyphs,
    tables: &SystemTables,
    external: &[RoleEvidence],
    clear: bool,
) -> Result<Vec<PixelEdit>> {
    paint_with_peers(image, r, text, glyphs, tables, external, clear, None)
}
pub(crate) fn from_record(
    image: &ScanImage,
    record: FieldRecord,
    tables: &SystemTables,
) -> Result<VerifiedField> {
    verify_record_with_peers(image, &record, tables, None)?;
    Ok(VerifiedField { record })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect_mask(rect: Rect, dots: &[(usize, usize)]) -> PixelMask {
        PixelMask::new(
            rect,
            coords(rect).map(|p| u8::from(dots.contains(&p))).collect(),
        )
        .unwrap()
    }
    fn effect_scene(
        w: usize,
        h: usize,
        base: &PixelMask,
        cast: &LayerProof,
        exterior: Option<((usize, usize), u8)>,
    ) -> ScanImage {
        let palette = vec![
            [33, 41, 52, 255],
            [245, 247, 250, 255],
            [17, 18, 19, 255],
            [17, 18, 19, 255],
            [171, 43, 95, 255],
        ];
        let mut indices = vec![0; w * h];
        for (x, y) in coords(base.rect).filter(|&(x, y)| base.get(x, y)) {
            indices[y * w + x] = 1;
        }
        for (x, y) in coords(cast.mask.rect).filter(|&(x, y)| cast.mask.get(x, y)) {
            indices[y * w + x] = 2;
        }
        if let Some(((x, y), i)) = exterior {
            indices[y * w + x] = i;
        }
        let rgba = indices.iter().map(|&i| palette[i as usize]).collect();
        ScanImage::new(
            w,
            h,
            rgba,
            Some(indices),
            palette,
            true,
            FrameTransform {
                origin_x: 18,
                origin_y: 24,
                scale: 1,
            },
        )
        .unwrap()
    }
    fn effect_layer(kind: LayerKind, mask: PixelMask) -> LayerProof {
        LayerProof {
            kind,
            colors: vec![
                PixelColor {
                    rgba: [17, 18, 19, 255],
                    index: Some(2)
                };
                mask.count()
            ],
            mask,
        }
    }
    #[test]
    fn exterior_cast_and_rim_require_actual_rgba_even_with_aliased_native_index() {
        let rect = Rect::new(1, 1, 4, 4);
        let base = effect_mask(rect, &[(1, 2), (3, 1)]);
        let cast = effect_layer(LayerKind::Shadow, effect_mask(rect, &[(2, 3)]));
        assert_eq!(
            matching_effect_models(&cast, &base, None).unwrap(),
            vec![vec![(1, 1)]]
        );
        for i in [2, 3] {
            let scene = effect_scene(6, 6, &base, &cast, Some(((4, 2), i)));
            assert!(verify_effect_domain(&scene, &cast, &base, None, false, false).is_err());
        }
        // Same hidden physical prediction is absent at a true frame edge,
        // and an independent different-colour object is not consumed.
        for scene in [
            effect_scene(4, 6, &base, &cast, None),
            effect_scene(6, 6, &base, &cast, Some(((4, 2), 4))),
        ] {
            assert!(verify_effect_domain(&scene, &cast, &base, None, false, false).is_ok());
        }
        let base = effect_mask(rect, &[(1, 2)]);
        for offsets in [
            vec![(0, -1), (0, 1), (-1, 0), (1, 0)],
            (-1..=1)
                .flat_map(|x| (-1..=1).map(move |y| (x, y)))
                .filter(|&p| p != (0, 0))
                .collect(),
            (-2i32..=2)
                .flat_map(|x| (-2i32..=2).map(move |y| (x, y)))
                .filter(|&(x, y)| x.abs() + y.abs() <= 2 && (x, y) != (0, 0))
                .collect(),
        ] {
            let inside: Vec<_> = offsets
                .iter()
                .filter_map(|&(dx, dy)| {
                    let (x, y) = (1 + dx, 2 + dy);
                    (x >= 0 && y >= 0 && rect.contains(x as usize, y as usize))
                        .then_some((x as usize, y as usize))
                })
                .collect();
            let rim = effect_layer(LayerKind::Outline, effect_mask(rect, &inside));
            let ok = effect_scene(6, 6, &base, &rim, Some(((0, 2), 4)));
            let alias = effect_scene(6, 6, &base, &rim, Some(((0, 2), 3)));
            assert!(verify_effect_domain(&ok, &rim, &base, None, false, false).is_ok());
            assert!(verify_effect_domain(&alias, &rim, &base, None, false, false).is_err());
        }
    }
    #[test]
    fn exterior_shifted_and_initial_cast_are_checked_by_their_measured_models() {
        let rect = Rect::new(1, 1, 12, 4);
        let mut dots: Vec<_> = (1..=8).map(|x| (x, 1)).collect();
        dots.push((10, 2));
        let base = effect_mask(rect, &dots);
        let mut shade: Vec<_> = (2..=9)
            .map(|x| if x == 3 || x == 4 { (x, 3) } else { (x, 2) })
            .collect();
        shade.push((11, 3));
        let cast = effect_layer(LayerKind::Shadow, effect_mask(rect, &shade));
        assert!(paper::valid_observed_cast(&base, &cast.mask));
        assert_eq!(
            measured_observed_offsets(&cast, &base).unwrap(),
            vec![(1, 1), (1, 2)]
        );
        let ok = effect_scene(14, 6, &base, &cast, Some(((11, 4), 4)));
        let alias = effect_scene(14, 6, &base, &cast, Some(((11, 4), 3)));
        assert!(verify_effect_domain(&ok, &cast, &base, None, true, false).is_ok());
        assert!(verify_effect_domain(&alias, &cast, &base, None, true, false).is_err());
        // The first-cell special imprint has already passed its exact source
        // cell verification; predictions outside that cell must use +1,+1.
        let rect = Rect::new(1, 1, 4, 4);
        let base = effect_mask(rect, &[(1, 2), (3, 1)]);
        let special = effect_layer(LayerKind::Shadow, effect_mask(rect, &[(1, 3)]));
        assert!(matching_effect_models(&special, &base, None)
            .unwrap()
            .is_empty());
        let ok = effect_scene(4, 6, &base, &special, None);
        let alias = effect_scene(6, 6, &base, &special, Some(((4, 2), 3)));
        assert!(verify_effect_domain(&ok, &special, &base, None, false, true).is_ok());
        assert!(verify_effect_domain(&alias, &special, &base, None, false, true).is_err());
    }
    #[test]
    fn styles_and_literal_backslashes_are_not_silently_erased() {
        let rows = styled("甲\\C[1]乙\\\\丙", 2).unwrap();
        assert_eq!(
            rows[0].iter().map(|u| (u.ch, u.style)).collect::<Vec<_>>(),
            vec![('甲', 0), ('乙', 1), ('\\', 1), ('丙', 1)]
        );
        assert!(styled("甲\\C[2]乙", 2).is_err());
        assert!(styled("甲\\q", 2).is_err());
    }
    fn row_input(values: &[Option<u8>]) -> Option<(InkSamples, StyleEvidence)> {
        let rows = values
            .iter()
            .map(|c| {
                c.map(|v| PixelColor {
                    rgba: [v, v, v, 255],
                    index: None,
                })
            })
            .collect::<Vec<_>>();
        Some((
            rows.iter()
                .enumerate()
                .filter_map(|(y, v)| v.map(|c| (0, y, c)))
                .collect(),
            StyleEvidence::Rows(rows),
        ))
    }
    #[test]
    fn ambiguous_sparse_glyph_needs_both_physical_contexts_or_exact_system_tile() {
        // The same sparse middle stroke fits two measured row gradients in
        // one field. Only the adjacent agreeing run can disambiguate.
        let a = row_input(&[Some(70), Some(80), Some(90)]);
        let b = row_input(&[Some(70), Some(110), Some(130)]);
        let sparse = row_input(&[Some(70), None, None]);
        let ok = vec![vec![
            a.clone(),
            b.clone(),
            b.clone(),
            sparse.clone(),
            b.clone(),
        ]];
        let (styles, ids) = contextual_style_plan(&ok, &SystemTables::default()).unwrap();
        assert_eq!(styles.len(), 2);
        assert_eq!(ids[0], vec![Some(0), Some(1), Some(1), Some(1), Some(1)]);
        let ambiguous = vec![vec![
            a,
            b,
            sparse,
            row_input(&[Some(70), Some(80), Some(90)]),
        ]];
        assert!(contextual_style_plan(&ambiguous, &SystemTables::default()).is_err());
    }
    #[test]
    fn system_choice_is_field_wide_exact_and_rejects_distinct_tied_hidden_tiles() {
        let c = |v| [v, v, v, 255];
        let indexless = |v| PixelColor {
            rgba: c(v),
            index: None,
        };
        let mut tile_a = vec![c(40); 256];
        tile_a[34] = c(70);
        tile_a[35] = c(80);
        let mut tile_b = tile_a.clone();
        tile_b[90] = c(100);
        // One family explains both observations; the second only explains one.
        let mut disqualified = tile_b.clone();
        disqualified[35] = c(99);
        let slot = |name: &str, s: u8, t: Vec<Rgba>| StyleSlot {
            source: name.into(),
            slot: s,
            samples: t.clone(),
            rgb565: t,
            shadow: None,
        };
        let inputs = vec![vec![Some((
            vec![(0, 0, indexless(70)), (1, 0, indexless(80))],
            StyleEvidence::Unresolved,
        ))]];
        let tables = SystemTables {
            windows: vec![],
            styles: vec![
                slot("one", 0, tile_a.clone()),
                slot("other", 0, disqualified),
            ],
        };
        let (styles, _) = contextual_style_plan(&inputs, &tables).unwrap();
        assert!(matches!(&styles[0],InkStyle::System{colors,..} if *colors==tile_a));
        let tables = SystemTables {
            windows: vec![],
            styles: vec![slot("one", 0, tile_a), slot("other", 0, tile_b)],
        };
        assert!(contextual_style_plan(&inputs, &tables).is_err());
    }

    #[test]
    fn wrap_uses_visible_measured_extent() {
        let glyph = TargetGlyph {
            advance: 4,
            dots: vec![(-1, 0), (3, 0)],
        };
        let u = "甲乙丙丁"
            .chars()
            .map(|ch| Unit {
                ch,
                style: 0,
                glyph: glyph.clone(),
            })
            .collect::<Vec<_>>();
        assert!(wrap(&u, &[9, 9], &[2, 4]).is_some());
        assert!(wrap(&u, &[8, 8], &[2, 4]).is_none());
    }
}

/// Tight strip capability is not a naming convention. It is a measured
/// single-line frame, exact horizontal repeat over the erased whole middle,
/// and unchanged physical end caps.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct BannerEvidence {
    pub cap: usize,
    pub period: usize,
    pub middle_width: usize,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BannerFamily {
    pub width: usize,
    pub caps: Vec<Rgba>,
}
fn cleaned_strip(image: &ScanImage, r: &FieldRecord) -> Option<Vec<PixelColor>> {
    if r.lines.len() != 1 {
        return None;
    }
    let l = &r.lines[0];
    let mut p = coords(image.bounds())
        .map(|(x, y)| image.pixel(x, y))
        .collect::<Option<Vec<_>>>()?;
    for (x, y) in coords(l.rect) {
        if !l.paper.exposed.get(x, y) {
            p[y * image.width + x] = l.paper.pixels[pos(l.rect, x, y)];
        }
    }
    Some(p)
}
pub(crate) fn banner_probe(
    image: &ScanImage,
    r: &FieldRecord,
) -> Option<(BannerFamily, bool, BannerEvidence)> {
    if r.frame.grid.is_some()
        || r.lines.len() != 1
        || !r.inline_art.is_empty()
        || !r.protected.is_empty()
        || image.height != 32
        || image.width <= 22
    {
        return None;
    }
    let line = &r.lines[0];
    let cap = 8;
    let middle = image.width - 2 * cap;
    if line.size != 12
        || line.baseline != 10
        || line.origin != cap as i32
        || line.rect.left < cap
        || line.rect.right > image.width - cap
        || line.rect.top < 8
        || line.rect.bottom > 24
        || line.layers.iter().any(|l| l.kind == LayerKind::Outline)
        || matches!(
            line.paper.kind,
            PaperKind::SharedWitness | PaperKind::TransparentSolid
        )
    {
        return None;
    }
    let cleaned = cleaned_strip(image, r)?;
    // All source rows, borders included, must repeat *exact physical colors*.
    let period = (1..=32usize.min(middle / 2)).find(|&p| {
        (0..image.height).all(|y| {
            (p..middle).all(|x| {
                cleaned[y * image.width + cap + x] == cleaned[y * image.width + cap + x - p]
            })
        })
    })?;
    let caps = (0..image.height)
        .flat_map(|y| {
            (0..cap)
                .chain(image.width - cap..image.width)
                .map(move |x| (x, y))
        })
        .map(|(x, y)| image.pixel(x, y).map(|p| p.rgba))
        .collect::<Option<Vec<_>>>()?;
    let advances: usize = line
        .advances
        .iter()
        .map(|&x| usize::try_from(x).ok())
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .sum();
    let last_ink = coords(line.ink.rect)
        .filter(|&(x, y)| line.ink.get(x, y))
        .map(|(x, _)| x)
        .max()?;
    let cast = usize::from(line.layers.iter().any(|v| v.kind == LayerKind::Shadow));
    let tight =
        advances == middle || (advances > middle && last_ink + 1 + cast == image.width - cap);
    Some((
        BannerFamily {
            width: image.width,
            caps,
        },
        tight,
        BannerEvidence {
            cap,
            period,
            middle_width: middle,
        },
    ))
}
pub(crate) fn paint_banner(
    source: &super::source::SourceRaster,
    image: &ScanImage,
    r: &FieldRecord,
    text: &str,
    glyphs: &mut impl TargetGlyphs,
    tables: &SystemTables,
    external: &[RoleEvidence],
) -> Result<Vec<u8>> {
    verify_record_with_peers(image, r, tables, None)?;
    let recorded = r.banner.as_ref().context("无已证可伸缩横幅")?;
    let (_, tight, proof) = banner_probe(image, r).context("源端帽或精确底纹已改变")?;
    ensure!(
        tight && *recorded == proof && r.kind == FieldKind::Banner,
        "横幅证据不完整"
    );
    ensure!(
        external.iter().all(|x| matches!(
            x.kind,
            RoleKind::TranslationCandidate | RoleKind::Unreferenced
        )),
        "受保护图案不可改变整图宽度"
    );
    let line = &r.lines[0];
    let rows = styled(text, r.styles.len())?;
    ensure!(
        rows.len() == 1 && !rows[0].is_empty(),
        "单行横幅需要一行译文"
    );
    let mut units = vec![];
    for u in &rows[0] {
        let glyph = glyphs.measure(line.size, u.ch)?;
        ensure!(glyph.advance > 0 && glyph.advance <= 64, "目标字宽无效");
        units.push(Unit {
            ch: u.ch,
            style: u.style,
            glyph,
        });
    }
    let used: BTreeSet<_> = units
        .iter()
        .filter(|u| !u.ch.is_whitespace())
        .map(|u| u.style)
        .collect();
    ensure!(
        r.styles.len() == 1 || used.len() == r.styles.len(),
        "译文失去源颜色段"
    );
    let (left, right) = row_span(&units);
    let cast = line.layers.iter().find(|x| x.kind == LayerKind::Shadow);
    let margin = usize::from(cast.is_some()) + usize::from(line.bold);
    let needed = usize::try_from(right - left)?
        .checked_add(margin)
        .context("横幅宽度溢出")?
        .max(proof.period * 2);
    // Preserve the source repeat's phase at the right end-cap seam.
    let new_middle = needed
        + (proof.middle_width % proof.period + proof.period - needed % proof.period) % proof.period;
    let new_width = new_middle + 2 * proof.cap;
    ensure!(new_width <= 320, "横幅译文超出引擎 320 像素限制");
    let old = cleaned_strip(image, r).context("源中央纸面丢失")?;
    let mut canvas = Vec::with_capacity(new_width * image.height);
    for y in 0..image.height {
        canvas.extend_from_slice(&old[y * image.width..y * image.width + proof.cap]);
        for x in 0..new_middle {
            canvas.push(old[y * image.width + proof.cap + x % proof.period]);
        }
        canvas.extend_from_slice(
            &old[y * image.width + image.width - proof.cap..(y + 1) * image.width],
        );
    }
    let mut ink = HashMap::new();
    let mut pen = proof.cap as i32 - left;
    for u in units {
        for (dx, dy) in u.glyph.dots {
            let color = style_color(&r.styles[u.style], dx, dy)?;
            for bold in 0..=i32::from(line.bold) {
                let (x, y) = (pen + dx + bold, line.baseline + dy);
                ensure!(
                    x >= proof.cap as i32 && x < (new_width - proof.cap) as i32 && y >= 8 && y < 24,
                    "目标横幅正文越界"
                );
                if let Some(old) = ink.insert((x as usize, y as usize), color) {
                    ensure!(old == color, "横幅目标墨冲突")
                }
            }
        }
        pen += u.glyph.advance;
    }
    let mut shadows = HashMap::new();
    if let Some(cast) = cast {
        let offsets = if line.initial_imprint.is_some()
            || line.paper.kind == PaperKind::Solid
                && paper::valid_observed_cast(&line.ink, &cast.mask)
        {
            vec![(1, 1)]
        } else {
            shape_cast(cast, &line.ink)?
        };
        let color = *cast.colors.first().context("空横幅投影")?;
        ensure!(
            cast.colors.iter().all(|&v| v == color),
            "横幅投影颜色不能复现"
        );
        for &(x, y) in ink.keys() {
            for (dx, dy) in &offsets {
                let (a, b) = (x as i64 + i64::from(*dx), y as i64 + i64::from(*dy));
                ensure!(
                    a >= proof.cap as i64 && a < (new_width - proof.cap) as i64 && b >= 8 && b < 24,
                    "横幅投影触及端帽"
                );
                let xy = (a as usize, b as usize);
                if !ink.contains_key(&xy) {
                    shadows.insert(xy, color);
                }
            }
        }
    }
    for ((x, y), c) in shadows.into_iter().chain(ink.into_iter()) {
        let i = y * new_width + x;
        ensure!(
            canvas[i].rgba != c.rgba && c.rgba[3] == 255,
            "横幅文字与底色相同"
        );
        canvas[i] = c;
    }
    let scale = image.transform.scale;
    ensure!(
        image.transform.origin_x == 0
            && image.transform.origin_y == 0
            && image.width * scale == source.width
            && image.height * scale == source.height,
        "横幅不是完整、精确缩放的原图"
    );
    let mut plane = Vec::with_capacity(new_width * scale * source.height);
    for y in 0..source.height {
        for x in 0..new_width * scale {
            plane.push(canvas[(y / scale) * new_width + x / scale]);
        }
    }
    let original = coords(source.bounds())
        .map(|(x, y)| source.pixel(x, y))
        .collect::<Option<Vec<_>>>()
        .context("完整原图证据丢失")?;
    source.encode_resized_strip(new_width * scale, &original, &plane, [proof.cap * scale; 2])
}
