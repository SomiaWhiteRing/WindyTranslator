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
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<([usize; 2], PixelColor)>,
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
    pub layers: Vec<LayerProof>,
    pub advances: Vec<i16>,
    pub styles: Vec<StyleRun>,
    pub bold: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FieldRecord {
    pub source: SourceIdentity,
    pub frame: FrameSpec,
    pub transform: FrameTransform,
    pub rect: Rect,
    pub kind: FieldKind,
    pub text: String,
    pub lines: Vec<LineRecord>,
    pub styles: Vec<InkStyle>,
    pub inline_art: Vec<InlineArt>,
    pub protected: Vec<RoleEvidence>,
    pub alignment: Alignment,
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
fn same_style(a: &InkStyle, b: &InkStyle) -> bool {
    a == b
}
fn style_for_glyph(
    p: &ProvedLine,
    glyph: &Letter,
    colors: &HashMap<(usize, usize), PixelColor>,
    tables: &SystemTables,
) -> Result<InkStyle> {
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
    measured_style(&samples, p.line.size, tables)
}

fn semantic_style_text(lines: &[LineRecord], styles: &[InkStyle]) -> String {
    if styles.len() <= 1 {
        return lines
            .iter()
            .map(|l| l.text.replace('\\', "\\\\"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut active = 0;
    let mut out = vec![];
    for l in lines {
        let mut row = String::new();
        for (i, c) in l.text.chars().enumerate() {
            let next = l
                .styles
                .iter()
                .find(|r| r.start <= i && i < r.end)
                .map_or(active, |r| r.style);
            if next != active {
                row.push_str(&format!("\\C[{next}]"));
                active = next;
            }
            if c == '\\' {
                row.push('\\')
            }
            row.push(c)
        }
        out.push(row);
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
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<ScanImage>>,
) -> Result<VerifiedField> {
    ensure!(
        p.status == FieldStatus::Confirmed
            && !p.lines.is_empty()
            && p.issues.is_empty()
            && p.rect.within(image.width, image.height),
        "未完整确认的文字字段"
    );
    let mut lines = vec![];
    let mut styles: Vec<InkStyle> = vec![];
    let mut occupied = HashSet::new();
    for line in &p.lines {
        paper::validate_line(image, line)?;
        let text = line.line.confirmed_text().context("未确认字符")?;
        ensure!(!text.contains('\u{fffd}'), "未确定读法");
        let primary = line
            .layers
            .iter()
            .find(|x| x.kind == LayerKind::Primary)
            .context("缺少主墨")?;
        let colors = layer_colors(primary);
        let mut runs: Vec<StyleRun> = vec![];
        let mut advances = vec![];
        for (i, letter) in line.line.letters.iter().enumerate() {
            let v = letter.variant.as_ref().context("未识别字形")?;
            advances.push(v.advance);
            if letter.hit.shape.area == 0 || v.ch.is_whitespace() {
                continue;
            }
            let style = style_for_glyph(line, letter, &colors, tables)?;
            let k = styles
                .iter()
                .position(|x| same_style(x, &style))
                .unwrap_or_else(|| {
                    styles.push(style);
                    styles.len() - 1
                });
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
        lines.push(LineRecord {
            rect: line.rect,
            baseline: line.line.top,
            size: line.line.size,
            origin: line.line.letters.first().context("空行")?.origin(),
            text,
            ink: line.ink.clone(),
            paper: line.paper.clone().context("纸面缺失")?,
            layers: line.layers.clone(),
            advances,
            styles: runs,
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
    let record = FieldRecord {
        source: source.clone(),
        frame,
        transform: image.transform,
        rect: p.rect,
        kind: p.kind,
        text,
        lines,
        styles,
        inline_art: vec![],
        protected: p.protected,
        alignment,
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
fn validate_line_record(
    image: &ScanImage,
    l: &LineRecord,
    tables: &SystemTables,
    source: &SourceIdentity,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<ScanImage>>,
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
            if layer.kind == LayerKind::Primary {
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
            exact_color(image, p)
                && l.paper.exposed.bits[k] == 1 - paint.bits[k]
                && image.pixel(x, y) == Some(expected[k].unwrap_or(p)),
            "源图层不能逐点重构"
        );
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
    Ok(())
}
fn verify_record_with_peers(
    image: &ScanImage,
    r: &FieldRecord,
    tables: &SystemTables,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<ScanImage>>,
) -> Result<()> {
    ensure!(
        r.transform == image.transform
            && r.rect.within(image.width, image.height)
            && !r.lines.is_empty()
            && !r.styles.is_empty(),
        "字段源范围不符"
    );
    ensure!(
        r.text == semantic_style_text(&r.lines, &r.styles),
        "字段文字或样式标记不一致"
    );
    let mut all = HashSet::new();
    for line in &r.lines {
        ensure!(r.rect.contains_rect(line.rect), "行超出字段");
        validate_line_record(image, line, tables, &r.source, resolver)?;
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
    for style in &r.styles {
        match style {
            InkStyle::Rows(v) => ensure!(
                !v.is_empty() && v.iter().all(|&c| exact_color(image, c)),
                "无效原行墨色"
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
    let mut expected = HashSet::new();
    let actual: HashSet<_> = coords(layer.mask.rect)
        .filter(|&(x, y)| layer.mask.get(x, y))
        .collect();
    let options: Vec<Vec<(i32, i32)>> = match layer.kind {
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
    };
    for opt in options {
        expected.clear();
        for (x, y) in coords(ink.rect).filter(|&(x, y)| ink.get(x, y)) {
            for &(dx, dy) in &opt {
                let a = x as i64 + dx as i64;
                let b = y as i64 + dy as i64;
                if a < 0 || b < 0 {
                    continue;
                }
                let (a, b) = (a as usize, b as usize);
                if ink.rect.contains(a, b) && !ink.get(a, b) {
                    expected.insert((a, b));
                }
            }
        }
        if expected == actual {
            return Ok(opt);
        }
    }
    bail!("源影或外描不是可确定图层形状")
}

/// Produce edits already bounded to original source coordinates; callers may
/// merge only disjoint plans. There is no mutable canvas to roll back on failure.
pub(crate) fn paint_with_peers(
    image: &ScanImage,
    r: &FieldRecord,
    text: &str,
    glyphs: &mut impl TargetGlyphs,
    tables: &SystemTables,
    external: &[RoleEvidence],
    clear: bool,
    resolver: Option<&dyn Fn(&PeerWitness) -> Result<ScanImage>>,
) -> Result<Vec<PixelEdit>> {
    verify_record_with_peers(image, r, tables, resolver)?;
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
        let parsed = styled(text, r.styles.len())?;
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
                let g = glyphs.measure(size, u.ch)?;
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
        let limits = r.lines.iter().map(|l| l.rect.width()).collect::<Vec<_>>();
        let preferred = explicit
            .iter()
            .scan(0, |s, l| {
                *s += l.len();
                Some(*s)
            })
            .collect::<Vec<_>>();
        let rows = if explicit.len() <= r.lines.len()
            && explicit.iter().zip(&limits).all(|(row, &w)| {
                let (l, r) = row_span(row);
                r - l <= w as i32
            }) {
            explicit
        } else if matches!(r.kind, FieldKind::Paragraph | FieldKind::Horizontal) {
            wrap(&all, &limits, &preferred).context("译文按原测量范围不能排入段落")?
        } else {
            bail!("译文超出已证明的原图排版范围")
        };
        // If a source field contains multiple independently measured styles,
        // each must remain explicitly represented. Do not paint a second colour
        // segment as the first colour or silently lose protected inline art.
        let used: BTreeSet<_> = rows
            .iter()
            .flatten()
            .filter(|u| !u.ch.is_whitespace())
            .map(|u| u.style)
            .collect();
        ensure!(
            r.styles.len() <= 1 || used.len() == r.styles.len(),
            "译文须保留全部源颜色段"
        );
        ensure!(r.inline_art.is_empty(), "内嵌图案必须通过专用占位符布局");
        let mut primary = HashMap::new();
        let mut secondary: HashMap<(usize, usize), PixelColor> = HashMap::new();
        for (line, units) in r.lines.iter().zip(rows) {
            let (l, h) = row_span(&units);
            let width = h - l;
            let left = line.rect.left as i32;
            let mut pen = match r.alignment {
                Alignment::Left => line.origin.max(left - l),
                Alignment::Center => left + (line.rect.width() as i32 - width) / 2 - l,
                Alignment::Right => line.rect.right as i32 - h,
            };
            let mut row_ink = HashMap::new();
            for u in units {
                for &(dx, dy) in &u.glyph.dots {
                    let color = style_color(&r.styles[u.style], dx, dy)?;
                    for bold in 0..=i32::from(line.bold) {
                        let (x, y) = (pen + dx + bold, line.baseline + dy);
                        ensure!(x >= 0 && y >= 0, "目标字形偏移越界");
                        let pt = (x as usize, y as usize);
                        ensure!(paper_map.contains_key(&pt), "目标笔画超出独立证明纸面");
                        if let Some(old) = row_ink.insert(pt, color) {
                            ensure!(old == color, "重叠目标笔画颜色冲突")
                        }
                    }
                }
                pen += u.glyph.advance;
            }
            let mut base_mask = line.ink.clone();
            for layer in line
                .layers
                .iter()
                .filter(|x| matches!(x.kind, LayerKind::Shadow | LayerKind::Outline))
            {
                let offsets = shape_cast(layer, &base_mask)?;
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
                            .filter(|pt| line.rect.contains(pt.0, pt.1)),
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
                        ensure!(paper_map.contains_key(&p), "译文投影超出独立证明纸面");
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
        for (p, c) in secondary.into_iter().chain(primary.into_iter()) {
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
