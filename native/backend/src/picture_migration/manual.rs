//! Manual source editing uses the same raster, inventory, paper and role
//! proofs as automatic recognition. A selection narrows *which* source
//! cells are meant; it does not make the mouse rectangle writable.
use super::{fields, glyph::GlyphCatalog, joining, locator, paper, types::*};
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;

const ART: char = '\u{fffc}';
const UNKNOWN: char = '\u{fffd}';

/// These are source codepoints, not normalized text. The exchange form of
/// an inline picture is a numbered token, never a substitute font glyph.
fn supplied(text: &str) -> Result<Vec<Vec<char>>> {
    ensure!(!text.trim().is_empty(), "请核对原文");
    let mut result = vec![Vec::new()];
    let mut chars = text.chars();
    let mut number = 0usize;
    while let Some(ch) = chars.next() {
        match ch {
            '\n' => {
                ensure!(!result.last().unwrap().is_empty(), "空白行无源字格");
                result.push(vec![]);
            }
            '⟦' => {
                let mut digits = String::new();
                let mut closed = false;
                for d in chars.by_ref() {
                    if d == '⟧' {
                        closed = true;
                        break;
                    }
                    ensure!(
                        d.is_ascii_digit() && digits.len() < 10,
                        "图案占位符格式不符"
                    );
                    digits.push(d);
                }
                number += 1;
                ensure!(
                    closed && digits == number.to_string(),
                    "请按原顺序保留图案占位符"
                );
                result.last_mut().unwrap().push(ART);
            }
            '⟧' | '\u{fffd}' => bail!("未确定的字格或无效图案占位符"),
            ART => {
                number += 1;
                result.last_mut().unwrap().push(ART);
            }
            c => {
                ensure!(!c.is_control(), "原文含无效控制码");
                result.last_mut().unwrap().push(c);
            }
        }
    }
    ensure!(!result.last().unwrap().is_empty(), "空白行无源字格");
    Ok(result)
}

/// A nominal cell may include blank side bearings and an observed glyph may
/// overhang its advance. The operator must select the complete union.
fn cell_box(im: &ScanImage, line: &Line, g: &Letter) -> Option<Rect> {
    let a = usize::try_from(g.origin().max(0)).ok()?.min(im.width);
    let b = usize::try_from(g.end().max(0)).ok()?.min(im.width);
    let t = usize::try_from(line.top.max(0)).ok()?.min(im.height);
    let h = usize::try_from((line.top + i32::from(line.size)).max(0))
        .ok()?
        .min(im.height);
    let slot = Rect::new(a, t, b, h);
    let m = g.hit.rect().intersect(im.bounds());
    match (slot.valid(), m) {
        (true, Some(m)) => Some(slot.union(m)),
        (true, None) => Some(slot),
        (_, m) => m,
    }
}
#[derive(Clone)]
struct Pick {
    source: usize,
    first: usize,
    stop: usize,
    line: Line,
}

fn picks(im: &ScanImage, lines: &[Line], requested: Rect) -> Result<Vec<Pick>> {
    let mut picked = vec![];
    for (j, source) in lines.iter().enumerate() {
        let mut indexes = vec![];
        for (i, l) in source.letters.iter().enumerate() {
            let Some(cell) = cell_box(im, source, l) else {
                continue;
            };
            if cell.intersect(requested).is_none() {
                continue;
            }
            if !requested.contains_rect(cell) {
                // Outer blank-bearing whitespace has no ink. An unknown
                // slot or picture, even one with zero measured area, is
                // not an editable whitespace.
                if l.ch().is_some_and(char::is_whitespace) && l.hit.shape.area == 0 {
                    continue;
                }
                bail!("选区切过源字格：{:?}", cell.xyxy());
            }
            indexes.push(i);
        }
        if indexes.is_empty() {
            continue;
        }
        let a = indexes[0];
        let b = indexes[indexes.len() - 1] + 1;
        ensure!(indexes.len() == b - a, "选区不能跳过中间字格");
        let mut l = source.clone();
        l.letters = source.letters[a..b].to_vec();
        l.unread.retain(|r| r.intersect(requested).is_some());
        picked.push(Pick {
            source: j,
            first: a,
            stop: b,
            line: l,
        });
    }
    picked.sort_by_key(|p| (p.line.top, p.line.letters[0].hit.left));
    Ok(picked)
}
fn chosen(letter: &mut Letter, desired: char) -> Result<()> {
    let old = letter.variant.as_ref().context("原字格无可匹配字形")?;
    if old.ch == ART || desired == ART {
        ensure!(
            old.ch == ART && desired == ART && letter.hit.shape.area > 0 && !letter.unresolved,
            "不能增删或替换图案占位符"
        );
        return Ok(());
    }
    if letter.hit.shape.area == 0 {
        ensure!(
            old.ch == desired && desired.is_whitespace() && !letter.unresolved,
            "空白或漏字不能充作指定字符"
        );
        return Ok(());
    }
    // The complete observed shape can have several raw codepoints. Do not
    // select a different-width choice simply because it spells a word.
    let mut eligible = letter
        .hit
        .shape
        .variants
        .iter()
        .filter(|v| v.ch == desired && v.advance == old.advance && v.bearing == old.bearing)
        .collect::<Vec<_>>();
    ensure!(
        !eligible.is_empty(),
        "原文“{}”与所选源字格的字模、字距不符",
        desired
    );
    eligible.sort_by_key(|v| {
        (
            v.face != old.face,
            v.bold != old.bold,
            v.kind != old.kind,
            v.missing_column != old.missing_column,
            v.face,
            v.bold,
        )
    });
    let v = (*eligible[0]).clone();
    // Changes to ink are not performed. The original physical shape, ink
    // bearing, advance, baseline and slot survive the explicit spelling.
    letter.variant = Some(v);
    letter.unresolved = false;
    Ok(())
}

/// Return source pixels belonging to the untouched adjacent portion. This
/// evidence is not inferred from the crop: the complete original line must
/// already have passed the common proof. A fitting translation cannot draw
/// over these pixels, even if the user selected a larger drag rectangle.
fn split_protection(
    im: &ScanImage,
    full: &Line,
    p: &mut Pick,
    tables: &SystemTables,
    id: &str,
) -> Result<Option<RoleEvidence>> {
    if p.first == 0 && p.stop == full.letters.len() {
        return Ok(None);
    }
    let old = paper::prove_line(im, full, tables, id);
    ensure!(
        old.issue.is_none() && full.confirmed_text().is_some(),
        "不能从未确证的整行截取一部分"
    );
    paper::validate_line(im, &old)?;
    let lo = p.line.letters[0].origin();
    let hi = p.line.letters.last().unwrap().end();
    if p.first > 0 {
        let prev = &full.letters[p.first - 1];
        let cut = cell_box(im, &p.line, &p.line.letters[0]).context("左字界无效")?;
        ensure!(
            prev.end() <= lo && prev.hit.right <= cut.left && lo >= 0,
            "左边相邻源字格有重叠，不能拆分"
        );
        p.line.column_start = full.column_start.max(lo as usize);
    }
    if p.stop < full.letters.len() {
        let next = &full.letters[p.stop];
        let selected = p.line.letters.last().unwrap();
        let cut = cell_box(im, &p.line, selected).context("右字界无效")?;
        ensure!(
            hi <= next.origin() && cut.right <= next.hit.left && hi >= 0,
            "右边相邻源字格有重叠，不能拆分"
        );
        p.line.column_end = Some(full.column_end.map_or(hi as usize, |x| x.min(hi as usize)));
    }
    let mut mask = PixelMask::zeros(old.rect)?;
    let lo = lo.max(0) as usize;
    let hi = hi.max(0) as usize;
    for y in old.rect.top..old.rect.bottom {
        for x in old.rect.left..old.rect.right {
            if (x < lo || x >= hi) && old.layers.iter().any(|q| q.mask.get(x, y)) {
                mask.bits[(y - old.rect.top) * old.rect.width() + x - old.rect.left] = 1;
            }
        }
    }
    Ok(Some(RoleEvidence {
        kind: RoleKind::UserProtected,
        rect: Some(old.rect),
        mask: Some(mask),
        detail: "unselected cells of an independently re-proved source line".into(),
    }))
}

/// A narrowly bounded **manual** source reading. Every stroke in the
/// output is visible in this immutable frame. The operator's proposed
/// character is a template against which those strokes are tested, not a
/// replacement raster; this never runs during an automatic scan.
fn supplied_fixed_row(
    im: &ScanImage,
    runs: &[Line],
    reading: &[char],
    catalog: &GlyphCatalog,
) -> Result<Line> {
    ensure!(
        reading.len() >= 3
            && !reading
                .iter()
                .any(|c| c.is_whitespace() || matches!(*c, ART | UNKNOWN)),
        "缺笔手校需要至少三个同字体等宽源字格"
    );
    let first = runs.first().context("缺少左侧观测")?;
    let last = runs.last().context("缺少右侧观测")?;
    let size = usize::from(first.size);
    let top = usize::try_from(first.top)?;
    ensure!(
        (8..=16).contains(&size)
            && top + size <= im.height
            && runs.iter().all(|l| l.top == first.top
                && l.size == first.size
                && !l.strip
                && l.column_start == 0
                && l.column_end.is_none()),
        "选区不是同一等宽原文行"
    );
    let a = first.letters.first().context("缺少首字格")?;
    let b = last.letters.last().context("缺少末字格")?;
    let x = usize::try_from(a.origin())?;
    let right = usize::try_from(b.end())?;
    ensure!(
        right <= im.width
            && x.checked_add(size.checked_mul(reading.len()).context("源行过长")?) == Some(right),
        "选区两端必须实测且完整，字数和字距须相符"
    );
    let face_set = |v: &Letter, ch: char| {
        v.hit
            .shape
            .variants
            .iter()
            .filter(|g| {
                g.ch == ch
                    && g.advance == size as i16
                    && (v.hit.shape.anchor || g.kind == VariantKind::Exact)
                    && v.hit.left as i32 - i32::from(g.bearing) == v.origin()
            })
            .map(|g| g.face)
            .collect::<BTreeSet<_>>()
    };
    let af = face_set(a, reading[0]);
    let bf = face_set(b, *reading.last().unwrap());
    let faces = af.intersection(&bf).copied().collect::<Vec<_>>();
    ensure!(!faces.is_empty(), "首末字形须在同一真实字体中完全相符");
    let samples = |l: &Letter| {
        let mut pen = None;
        for (dx, &col) in l.hit.shape.columns.iter().enumerate() {
            for dy in 0..usize::from(l.hit.shape.height) {
                if col & (1 << dy) != 0 {
                    let c = im.pixel(l.hit.left + dx, usize::try_from(l.hit.top).ok()? + dy)?;
                    if c.rgba[3] != 255 || pen.is_some_and(|p| p != c) {
                        return None;
                    }
                    pen = Some(c);
                }
            }
        }
        pen
    };
    let pen = samples(a).context("首字格没有唯一不透明原墨")?;
    ensure!(samples(b) == Some(pen), "首末字格的原墨不一致");
    let cols: Vec<u16> = (x..right)
        .map(|xx| {
            (0..size).fold(0, |m, y| {
                m | (u16::from(im.pixel(xx, top + y) == Some(pen)) << y)
            })
        })
        .collect();
    let mut paper = None;
    let mut shade = None;
    for (dx, &column) in cols.iter().enumerate() {
        for dy in 0..size {
            if column & (1 << dy) != 0 {
                continue;
            }
            let is_cast = dx > 0 && dy > 0 && cols[dx - 1] & (1 << (dy - 1)) != 0;
            let c = im.pixel(x + dx, top + dy).context("原文区域越界")?;
            let dst = if is_cast { &mut shade } else { &mut paper };
            ensure!(
                c.rgba[3] == 255 && dst.is_none_or(|prev| prev == c),
                "手校不能借用不完整的底面、阴影或其他图案"
            );
            *dst = Some(c);
        }
    }
    ensure!(paper.is_some() && paper != Some(pen), "缺少独立可见纸面");
    let mut success = vec![];
    'face: for face in faces {
        let mut exact_count = 0;
        let mut independent = 0;
        let mut letters = Vec::new();
        for (i, &ch) in reading.iter().enumerate() {
            let seen = &cols[i * size..(i + 1) * size];
            let ink = seen.iter().map(|v| v.count_ones() as usize).sum::<usize>();
            if ink == 0 {
                continue 'face;
            }
            let mut complete = false;
            let mut accepted = false;
            for c in catalog.cells.iter().filter(|c| {
                c.face == face && c.ch == ch && c.height == size && c.columns.len() == size
            }) {
                let expected = c
                    .columns
                    .iter()
                    .map(|v| v.count_ones() as usize)
                    .sum::<usize>();
                if expected > 0
                    && 2 * ink >= expected
                    && seen.iter().zip(&c.columns).all(|(&s, &e)| s & !e == 0)
                {
                    accepted = true;
                    complete |= seen == c.columns;
                }
            }
            if !accepted || (i == 0 || i + 1 == reading.len()) && !complete {
                continue 'face;
            }
            let measured_anchor = complete
                && runs.iter().flat_map(|l| &l.letters).any(|s| {
                    s.hit.shape.anchor
                        && s.origin() == (x + i * size) as i32
                        && s.hit
                            .shape
                            .variants
                            .iter()
                            .any(|v| v.face == face && v.ch == ch && v.advance == size as i16)
                });
            independent += usize::from(measured_anchor);
            exact_count += usize::from(complete);
            let v = GlyphVariant {
                face,
                ch,
                bearing: 0,
                advance: first.size.into(),
                bold: false,
                cropped_bottom: vec![],
                missing_column: 0,
                kind: if complete {
                    VariantKind::Exact
                } else {
                    VariantKind::ManualObserved
                },
            };
            let l = x + i * size;
            letters.push(Letter {
                hit: GlyphHit {
                    top: first.top,
                    baseline: first.top,
                    line_size: first.size,
                    left: l,
                    right: l + size,
                    shape: std::sync::Arc::new(GlyphShape {
                        height: first.size,
                        columns: seen.to_vec(),
                        variants: vec![v.clone()],
                        area: ink,
                        anchor: measured_anchor,
                        clipped: false,
                    }),
                    planes: vec![],
                },
                variant: Some(v),
                dy: 0,
                unresolved: false,
            });
        }
        // Some entire original glyphs are not usable as *search seeds*
        // (e.g. simple box strokes). They can still close a known fixed
        // cell if the complete template itself is exact and two distinct
        // exact strong cells independently establish this line and face.
        if exact_count * 2 > reading.len() && independent >= 2 {
            success.push(letters);
        }
    }
    ensure!(
        !success.is_empty(),
        "原文与原图笔画不符：首尾须精确、过半完整、其余已见笔画不少于一半且均属于模板"
    );
    // A source edit must not silently switch the font used for place/width.
    // Multiple faces with the same supplied text but different provenance
    // are still a real ambiguity; identical source observations do not
    // grant permission to silently claim whichever face was returned first.
    ensure!(
        success.len() == 1,
        "多种同字体行解释仍然等价，不能确认所属字形"
    );
    Ok(Line {
        top: first.top,
        size: first.size,
        letters: success.pop().unwrap(),
        column_end: None,
        column_start: 0,
        strip: false,
        unread: vec![],
    })
}
/// Multiple natural phrases on one baseline may be combined only if no
/// rail separates them and the complete intervening source paper is visible.
/// This does not insert an inferred character for unexplained ink.
fn horizontal(
    im: &ScanImage,
    mut runs: Vec<Line>,
    tables: &SystemTables,
    id: &str,
) -> Result<Line> {
    let mut out = runs.remove(0);
    for mut next in runs {
        let a = out.letters.last().unwrap();
        let b = next.letters.first().unwrap();
        let da = b.origin() - a.end();
        ensure!(
            out.top == next.top
                && out.size == next.size
                && out.column_end.is_none()
                && next.column_start == 0
                && a.hit.right <= b.hit.left
                && da >= 0
                && da <= i32::from(out.size)
                && a.variant
                    .as_ref()
                    .zip(b.variant.as_ref())
                    .is_some_and(|(a, b)| a.face == b.face),
            "选区包含不同栏、字号或不相邻的字格"
        );
        if da > 0 {
            let left = usize::try_from(a.end())?;
            let right = usize::try_from(b.origin())?;
            let top = usize::try_from(out.top)?;
            let bottom = top + usize::from(out.size);
            ensure!(right <= im.width && bottom <= im.height, "合并字格越界");
            // Confirm the intervening pixels against the two witnessed
            // original papers. A flat foreign slab is not a blank gutter.
            let pa = paper::prove_line(im, &out, tables, id);
            let pb = paper::prove_line(im, &next, tables, id);
            let base = |p: &ProvedLine| {
                p.paper.as_ref().and_then(|p| {
                    if p.kind == PaperKind::Solid {
                        p.pixels.first().copied()
                    } else {
                        None
                    }
                })
            };
            let bg = base(&pa).context("未证实两个片段之间的纸面")?;
            ensure!(
                pa.issue.is_none()
                    && pb.issue.is_none()
                    && base(&pb) == Some(bg)
                    && (top..bottom).all(|y| (left..right).all(|x| im.pixel(x, y) == Some(bg))),
                "两个片段之间不是同一已证实的空白底面"
            );
            if da >= i32::from(out.size) / 3 {
                let c = if da <= i32::from(out.size) / 2 {
                    ' '
                } else {
                    '　'
                };
                let v = GlyphVariant {
                    face: a.variant.as_ref().unwrap().face,
                    ch: c,
                    bearing: 0,
                    advance: i16::try_from(da)?,
                    bold: false,
                    cropped_bottom: vec![],
                    missing_column: 0,
                    kind: VariantKind::Exact,
                };
                out.letters.push(Letter {
                    hit: GlyphHit {
                        top: out.top,
                        baseline: out.top,
                        line_size: out.size,
                        left,
                        right: left,
                        shape: std::sync::Arc::new(GlyphShape {
                            height: out.size,
                            columns: vec![],
                            variants: vec![v.clone()],
                            area: 0,
                            anchor: false,
                            clipped: false,
                        }),
                        planes: vec![],
                    },
                    variant: Some(v),
                    dy: 0,
                    unresolved: false,
                });
            }
        }
        out.letters.append(&mut next.letters);
        out.unread.append(&mut next.unread);
        out.column_end = next.column_end;
    }
    Ok(out)
}
/// The text of two explicit selections can be grouped on one physically
/// uninterrupted solid panel. All ink between and beside the individual
/// lines must already be owned: a genuine wall or extra row prevents it.
fn merge_rows(im: &ScanImage, proposals: Vec<FieldProposal>) -> Result<FieldProposal> {
    ensure!(!proposals.is_empty(), "没有可提交的字段");
    if proposals.len() == 1 {
        return Ok(proposals.into_iter().next().unwrap());
    }
    let mut lines = Vec::new();
    let mut protection = Vec::new();
    for q in proposals {
        ensure!(q.status == FieldStatus::Confirmed, "选区含不可写字段");
        ensure!(
            !matches!(
                q.kind,
                FieldKind::Price | FieldKind::Input | FieldKind::Banner
            ),
            "不同控件不可合并"
        );
        for p in q.protected {
            if !protection.contains(&p) {
                protection.push(p);
            }
        }
        lines.extend(q.lines);
    }
    lines.sort_by_key(|p| (p.line.top, p.rect.left));
    let mut pitch = None;
    let common = lines[0]
        .paper
        .as_ref()
        .and_then(|q| {
            (q.kind == PaperKind::Solid)
                .then(|| q.pixels.first().copied())
                .flatten()
        })
        .context("各行没有一致的可证明纸面")?;
    let bounds = lines.iter().map(|p| p.rect).reduce(Rect::union).unwrap();
    for (i, p) in lines.iter().enumerate() {
        ensure!(
            p.paper
                .as_ref()
                .is_some_and(|q| q.kind == PaperKind::Solid && q.pixels.first() == Some(&common)),
            "各行底面不同"
        );
        if i > 0 {
            let prev = &lines[i - 1];
            let dy = p.line.top - prev.line.top;
            let s = i32::from(p.line.size);
            ensure!(
                p.line.size == prev.line.size
                    && dy >= s
                    && dy <= 2 * s
                    && pitch.is_none_or(|x| x == dy)
                    && prev.rect.bottom <= p.rect.top
                    && (prev.rect.left.abs_diff(p.rect.left) <= s as usize
                        || (prev.rect.left + prev.rect.right).abs_diff(p.rect.left + p.rect.right)
                            <= 2),
                "各行无法共用排版"
            );
            pitch = Some(dy);
        }
    }
    for y in bounds.top..bounds.bottom {
        for x in bounds.left..bounds.right {
            if !lines.iter().any(|p| p.rect.contains(x, y)) {
                ensure!(
                    im.pixel(x, y) == Some(common),
                    "行间有其他原图内容，不能合并"
                );
            }
        }
    }
    let text = lines
        .iter()
        .map(|p| p.line.text())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(FieldProposal {
        rect: bounds,
        lines,
        kind: FieldKind::Paragraph,
        status: FieldStatus::Confirmed,
        text,
        issues: vec![],
        protected: protection,
    })
}

/// A user-selected ROI can expose a rare ink plane that was not a useful
/// plane globally. Only *discovery* uses the crop: return every hit to its
/// full-frame logical and physical coordinates and rerun normal grouping,
/// paper, missed-neighbour and role checks there.
fn local_hits(image: &ScanImage, catalog: &GlyphCatalog, r: Rect) -> Result<Vec<GlyphHit>> {
    ensure!(r.within(image.width, image.height), "局部扫描超出原帧");
    let mut rgba = Vec::with_capacity(r.area().context("选区太大")?);
    let mut indices = image
        .indices
        .as_ref()
        .map(|_| Vec::with_capacity(rgba.capacity()));
    for y in r.top..r.bottom {
        let span = y * image.width + r.left..y * image.width + r.right;
        rgba.extend_from_slice(&image.rgba[span.clone()]);
        if let (Some(input), Some(out)) = (&image.indices, &mut indices) {
            out.extend_from_slice(&input[span]);
        }
    }
    let physical = image
        .transform
        .original_rect(r)
        .context("选区物理坐标失效")?;
    let crop = ScanImage::new(
        r.width(),
        r.height(),
        rgba,
        indices,
        image.palette.clone(),
        image.native_indexed,
        FrameTransform {
            origin_x: physical.left,
            origin_y: physical.top,
            scale: image.transform.scale,
        },
    )?;
    let mut hits = locator::locate(&crop, catalog)?;
    let dy = i32::try_from(r.top)?;
    for h in &mut hits {
        h.left = h.left.checked_add(r.left).context("局部墨迹横坐标溢出")?;
        h.right = h.right.checked_add(r.left).context("局部墨迹横坐标溢出")?;
        h.top = h.top.checked_add(dy).context("局部墨迹纵坐标溢出")?;
        h.baseline = h.baseline.checked_add(dy).context("局部基线溢出")?;
    }
    Ok(hits)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn select(
    image: &ScanImage,
    catalog: &GlyphCatalog,
    requested: Rect,
    text: &str,
    roles: &[RoleEvidence],
    tables: &SystemTables,
    source: &SourceIdentity,
    frame: FrameSpec,
) -> Result<Vec<FieldProposal>> {
    ensure!(
        requested.within(image.width, image.height)
            && !source.fingerprint.is_empty()
            && frame.rect.within(source.width, source.height)
            && image.transform.original_rect(image.bounds()) == Some(frame.rect),
        "选区不属于此原图和帧"
    );
    ensure!(frame.grid.is_some()==frame.number.is_some() &&
        frame.grid.zip(frame.number).is_none_or(|(g,n)|n>0 && g.columns.checked_mul(g.rows).is_some_and(|m|n<=m)),
        "帧身份无效");
    let mut hits = locator::locate(image, catalog)?;
    let mut lines = joining::join(image, &hits, catalog)?;
    let mut picked = picks(image, &lines, requested)?;
    if !text.is_empty() && requested != image.bounds() && picked.is_empty() {
        hits.extend(local_hits(image, catalog, requested)?);
        lines = joining::join(image, &hits, catalog)?;
        picked = picks(image, &lines, requested)?;
    }
    let mut proof: Vec<_> = lines
        .iter()
        .map(|l| {
            let mut p = paper::prove_line(image, l, tables, &source.fingerprint);
            p.protected.extend(joining::edge_guards(image, &p, catalog));
            p
        })
        .collect();
    let measured = super::grid::recover(image, &proof, catalog, roles, &source.fingerprint)?;
    super::grid::integrate(&mut proof, measured);
    let natural = fields::fields(image, proof, roles)?;
    if text.is_empty() {
        return Ok(natural
            .into_iter()
            .filter(|p| requested.contains_rect(p.rect))
            .collect());
    }
    let selected_grid = natural
        .iter()
        .filter(|f| {
            f.rect.intersect(requested).is_some() && f.lines.iter().any(|p| p.grid.is_some())
        })
        .collect::<Vec<_>>();
    if !selected_grid.is_empty() {
        ensure!(
            selected_grid.len() == 1
                && selected_grid[0].status == FieldStatus::Confirmed
                && requested.contains_rect(selected_grid[0].rect)
                && selected_grid[0].text == text
                && natural
                    .iter()
                    .filter(|f| f.rect.intersect(requested).is_some())
                    .count()
                    == 1,
            "有字格参照的原画需要完整、独立选择，并保持原物证唯一的读法"
        );
        for p in &selected_grid[0].lines {
            if let Some(w) = &p.grid {
                super::grid::verify_with_catalog_roles(image, w, &p.ink, catalog, roles)?;
            }
        }
        return Ok(vec![selected_grid[0].clone()]);
    }
    let spelling = supplied(text)?;
    ensure!(!picked.is_empty(), "选区内没有可核对的字格");
    // Never use the drag to turn the surviving half of an incomplete
    // paragraph into a formally complete field.
    for q in &natural {
        if q.rect.intersect(requested).is_none() {
            continue;
        }
        if q.status != FieldStatus::Confirmed
            && q.lines
                .iter()
                .any(|p| picked.iter().any(|s| p.line == lines[s.source]))
        {
            ensure!(
                q.status != FieldStatus::Protected && requested.contains_rect(q.rect),
                "不能从受保护或未完整选择的待定字段拆出原文"
            );
        }
    }
    let mut guards = roles.to_vec();
    let mut groups: Vec<Vec<Line>> = vec![];
    for mut p in picked {
        if let Some(g) =
            split_protection(image, &lines[p.source], &mut p, tables, &source.fingerprint)?
        {
            guards.push(g);
        }
        if groups.last().is_none_or(|g| g[0].top != p.line.top) {
            groups.push(vec![]);
        }
        groups.last_mut().unwrap().push(p.line);
    }
    ensure!(groups.len() == spelling.len(), "请保留独立原行的读序、行数");
    let mut proofs = Vec::new();
    let mut coords = BTreeSet::new();
    for (g, desired) in groups.into_iter().zip(&spelling) {
        let exact = (|| -> Result<Line> {
            let mut line = horizontal(image, g.clone(), tables, &source.fingerprint)?;
            ensure!(
                line.unread.is_empty() && line.letters.len() == desired.len(),
                "原文缺字或字格数量不一致"
            );
            for (letter, ch) in line.letters.iter_mut().zip(desired) {
                chosen(letter, *ch)?;
            }
            Ok(line)
        })();
        let line = match exact {
            Ok(l) => l,
            Err(_) => supplied_fixed_row(image, &g, desired, catalog)?,
        };
        let mut p = paper::prove_line(image, &line, tables, &source.fingerprint);
        p.protected.extend(joining::edge_guards(image, &p, catalog));
        ensure!(
            p.issue.is_none(),
            "原图无法完整重建字形、颜色或底面：{}",
            p.issue.as_deref().unwrap_or("")
        );
        paper::validate_line(image, &p)?;
        ensure!(
            requested.contains_rect(p.rect),
            "选区未包括字形的实际墨迹、阴影或描边"
        );
        ensure!(coords.insert(p.rect), "源行重复");
        proofs.push(p);
    }
    let proposals = fields::fields(image, proofs, &guards)?;
    ensure!(
        proposals.iter().all(|q| q.status == FieldStatus::Confirmed),
        "所选原文的归属、边界或底面未确证"
    );
    let result = merge_rows(image, proposals)?;
    ensure!(
        result.text
            == spelling
                .iter()
                .map(|v| v.iter().collect::<String>())
                .collect::<Vec<_>>()
                .join("\n"),
        "提交的源读序不符"
    );
    Ok(vec![result])
}

#[cfg(test)]
mod tests {
    use super::super::glyph::GlyphCell;
    use super::*;
    use std::{fs::File, io::Read, path::PathBuf};
    fn catalog(duplicate: bool) -> GlyphCatalog {
        let m = std::env::var_os("WINDY_TEST_MODULES")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules"));
        let mut z =
            zip::ZipArchive::new(File::open(m.join("PictureFonts/misaki-gothic.zip")).unwrap())
                .unwrap();
        let mut b = Vec::new();
        z.by_name("2021.columns")
            .unwrap()
            .read_to_end(&mut b)
            .unwrap();
        let mut cells = Vec::new();
        for row in b.chunks_exact(13) {
            let Some(ch) = char::from_u32(u32::from_le_bytes(row[0..4].try_into().unwrap())) else {
                continue;
            };
            if !"春の月山青川辺道旅森確認項目".contains(ch) {
                continue;
            }
            let c = GlyphCell {
                face: 0,
                ch,
                height: 8,
                columns: row[5..5 + usize::from(row[4])]
                    .iter()
                    .map(|v| u16::from(v.reverse_bits()))
                    .collect(),
            };
            // A controlled additional raw-codepoint alias with identical
            // face, advance and actual pixels. The natural result must have
            // no reading until the operator chooses one of the two.
            if duplicate && ch == '月' {
                cells.push(GlyphCell {
                    ch: '星',
                    ..c.clone()
                });
            }
            cells.push(c);
        }
        GlyphCatalog::from_cells(cells, vec![])
    }
    fn image(cat: &GlyphCatalog, rows: &[(usize, usize, &str)]) -> ScanImage {
        let (w, h) = (104, 45);
        let palette = vec![[17, 20, 26, 255], [228, 235, 218, 255], [75, 134, 162, 255]];
        let mut idx = vec![0; w * h];
        for &(mut x, y, t) in rows {
            for ch in t.chars() {
                let q = cat.cells.iter().find(|q| q.ch == ch).unwrap();
                for (dx, &col) in q.columns.iter().enumerate() {
                    for dy in 0..8 {
                        if col & (1 << dy) != 0 {
                            idx[(y + dy) * w + x + dx] = 1;
                        }
                    }
                }
                x += q.columns.len();
            }
        }
        ScanImage::new(
            w,
            h,
            idx.iter().map(|i| palette[usize::from(*i)]).collect(),
            Some(idx),
            palette,
            true,
            FrameTransform {
                origin_x: 0,
                origin_y: 0,
                scale: 1,
            },
        )
        .unwrap()
    }
    fn call(
        im: &ScanImage,
        c: &GlyphCatalog,
        r: Rect,
        s: &str,
        roles: &[RoleEvidence],
    ) -> Result<Vec<FieldProposal>> {
        let rect = im.transform.original_rect(im.bounds()).unwrap();
        let id = SourceIdentity {
            relative_path: "manual-fixture.png".into(),
            fingerprint: "manual-fixture-immutable".into(),
            format: SourceFormat::Png {
                color_type: 3,
                depth: 8,
            },
            width: rect.right,
            height: rect.bottom,
        };
        select(
            im,
            c,
            r,
            s,
            roles,
            &SystemTables::default(),
            &id,
            FrameSpec {
                rect,
                grid: None,
                number: None,
            },
        )
    }
    #[test]
    fn actual_source_alias_can_be_chosen_but_a_different_glyph_cannot() {
        let c = catalog(true);
        let im = image(&c, &[(12, 5, "春の月山")]);
        let before = im.rgba.clone();
        let raw = call(&im, &c, im.bounds(), "", &[]).unwrap();
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].status, FieldStatus::Pending);
        for text in ["春の月山", "春の星山"] {
            let f = call(&im, &c, im.bounds(), text, &[]).unwrap();
            assert_eq!(
                (f.len(), f[0].text.as_str(), f[0].status),
                (1, text, FieldStatus::Confirmed)
            );
        }
        assert!(call(&im, &c, im.bounds(), "春の青山", &[]).is_err());
        assert!(call(&im, &c, Rect::new(13, 5, 44, 13), "春の星山", &[]).is_err());
        let deny = RoleEvidence {
            kind: RoleKind::ProgramCell,
            rect: Some(Rect::new(28, 5, 36, 13)),
            mask: None,
            detail: "fixture".into(),
        };
        assert!(call(&im, &c, im.bounds(), "春の星山", &[deny]).is_err());
        assert_eq!(im.rgba, before);
    }
    #[test]
    fn manual_split_bounds_are_whole_cells_and_untouched_neighbours_stay_protected() {
        let c = catalog(false);
        let im = image(&c, &[(12, 5, "春の月山")]);
        let r = Rect::new(12, 5, 28, 13);
        let f = call(&im, &c, r, "春の", &[]).unwrap();
        assert_eq!(f[0].text, "春の");
        assert!(r.contains_rect(f[0].rect));
        let guard = f[0]
            .protected
            .iter()
            .find(|r| r.kind == RoleKind::UserProtected)
            .unwrap()
            .mask
            .as_ref()
            .unwrap();
        assert!(guard.count() > 0 && (28..44).any(|x| (5..13).any(|y| guard.get(x, y))));
        assert!(call(&im, &c, Rect::new(12, 5, 27, 13), "春の", &[]).is_err());
        assert!(call(&im, &c, r, "月山", &[]).is_err());
    }
    #[test]
    fn manual_multiline_merge_keeps_real_read_order_and_refuses_a_wall() {
        let c = catalog(false);
        let mut im = image(&c, &[(12, 5, "青山"), (12, 21, "川辺")]);
        let r = Rect::new(10, 4, 32, 31);
        let f = call(&im, &c, r, "青山\n川辺", &[]).unwrap();
        assert_eq!(f[0].kind, FieldKind::Paragraph);
        assert_eq!(f[0].lines.len(), 2);
        assert!(call(&im, &c, r, "川辺\n青山", &[]).is_err());
        for x in 0..im.width {
            let p = 17 * im.width + x;
            im.rgba[p] = im.palette[2];
            im.indices.as_mut().unwrap()[p] = 2;
        }
        assert!(call(&im, &c, r, "青山\n川辺", &[]).is_err());
        assert_eq!(
            call(&im, &c, r, "", &[])
                .unwrap()
                .iter()
                .filter(|p| p.status == FieldStatus::Confirmed)
                .count(),
            2
        );
    }
    fn patch(im: &mut ScanImage, x: usize, y: usize, index: u8) {
        let i = y * im.width + x;
        im.indices.as_mut().unwrap()[i] = index;
        im.rgba[i] = im.palette[usize::from(index)];
    }
    fn damage(
        im: &mut ScanImage,
        cell: usize,
        keep_fraction: (usize, usize),
    ) -> Vec<(usize, usize)> {
        let x = 12 + 8 * cell;
        let mut ink = Vec::new();
        for y in 5..13 {
            for x in x..x + 8 {
                if im.indices.as_ref().unwrap()[y * im.width + x] == 1 {
                    ink.push((x, y));
                }
            }
        }
        let n = (ink.len() * keep_fraction.0).div_ceil(keep_fraction.1);
        // Stable permutation: erasure touches multiple independent strokes,
        // not an apparent single-column crop/stretch.
        ink.sort_by_key(|(x, y)| (x * 19 + y * 31) % 53);
        for &(x, y) in &ink[n..] {
            patch(im, x, y, 0);
        }
        ink[n..].to_vec()
    }
    #[test]
    fn explicit_partial_requires_exact_ends_majority_and_literal_observed_subset() {
        let c = catalog(false);
        let text = "春の月山青";
        let original = image(&c, &[(12, 5, text)]);
        let mut im = original.clone();
        let removed = damage(&mut im, 2, (3, 4));
        assert!(!removed.is_empty());
        let n = call(&im, &c, im.bounds(), "", &[]).unwrap();
        assert!(!n
            .iter()
            .any(|p| p.text == text && p.status == FieldStatus::Confirmed));
        let f = call(&im, &c, im.bounds(), text, &[]).unwrap();
        let row = &f[0].lines[0];
        assert_eq!(
            row.line.letters[2].variant.as_ref().unwrap().kind,
            VariantKind::ManualObserved
        );
        assert_eq!(row.line.text(), text);
        for (x, y) in removed {
            assert!(!row.ink.get(x, y));
        }
        // A foreign observed pixel still disqualifies that supplied glyph
        // even though the two ends and more than half the row are exact.
        let mut foreign = im.clone();
        let blank = (28..36)
            .flat_map(|x| (5..13).map(move |y| (x, y)))
            .find(|(x, y)| original.indices.as_ref().unwrap()[y * original.width + x] == 0)
            .unwrap();
        patch(&mut foreign, blank.0, blank.1, 1);
        assert!(call(&foreign, &c, foreign.bounds(), text, &[]).is_err());
        let mut weak = original.clone();
        damage(&mut weak, 2, (1, 3));
        assert!(call(&weak, &c, weak.bounds(), text, &[]).is_err());
        let mut minority = original.clone();
        for i in 1..=3 {
            damage(&mut minority, i, (3, 4));
        }
        assert!(call(&minority, &c, minority.bounds(), text, &[]).is_err());
        let mut end = original;
        damage(&mut end, 0, (3, 4));
        assert!(call(&end, &c, end.bounds(), text, &[]).is_err());
    }
    #[test]
    fn a_complete_nonseed_endpoint_does_not_discard_two_independent_exact_anchors() {
        let c = catalog(false);
        let text = "確認項目";
        let mut im = image(&c, &[(12, 5, text)]);
        damage(&mut im, 1, (3, 4));
        let f = call(&im, &c, im.bounds(), text, &[]).unwrap();
        let row = &f[0].lines[0].line;
        assert_eq!(row.text(), text);
        assert!(!row.letters[3].hit.shape.anchor);
        assert!(row.letters[0].hit.shape.anchor && row.letters[2].hit.shape.anchor);
    }
    #[test]
    fn roi_discovery_rebases_actual_hits_before_full_frame_proof() {
        let c = catalog(false);
        let mut im = image(&c, &[(52, 20, "春の月山")]);
        im.transform = FrameTransform {
            origin_x: 13,
            origin_y: 7,
            scale: 2,
        };
        let r = Rect::new(49, 18, 88, 31);
        let h = local_hits(&im, &c, r).unwrap();
        assert!(h
            .iter()
            .any(|v| v.top == 20 && v.baseline == 20 && v.shape.anchor && v.left >= 52));
        assert!(h.iter().all(|v| v.left >= r.left && v.right <= r.right));
        let f = call(&im, &c, r, "春の月山", &[]).unwrap();
        assert_eq!(
            im.transform.original_rect(f[0].rect).unwrap().left,
            13 + 2 * 52
        );
    }
    #[test]
    fn selection_does_not_fabricate_tokens_or_unknown_source_cells() {
        assert_eq!(
            supplied("春⟦1⟧\n⟦2⟧山").unwrap(),
            vec![vec!['春', ART], vec![ART, '山']]
        );
        for invalid in [
            "⟦2⟧",
            "春⟦1⟧⟦1⟧",
            "⟦01⟧",
            "⟦1",
            "春\n",
            "春\n\n山",
            "山�",
            "春\r山",
        ] {
            assert!(supplied(invalid).is_err());
        }
    }
}
