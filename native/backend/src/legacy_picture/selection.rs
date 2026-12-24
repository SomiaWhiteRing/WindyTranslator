//! Direct f788 picture/selection.py: manual readings and fresh source
//! selection. Returned proposals require independent source/role/write proof.
use super::{
    bitmap::{self, cast_shadow},
    decode,
    font::{glyph_cells, LegacyFontIndex},
    joining, locator, recognition, region,
    types::*,
};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};
static COLOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\]").unwrap());
static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"⟦\d+⟧|[\n⟦⟧]|.").unwrap());
static STYLED_TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\\C\[(1[0-9]|[0-9]|#[0-9A-Fa-f]{6})\])|\\\\|⟦\d+⟧|[\n⟦⟧]|.").unwrap()
});
fn n(v: &Value) -> Result<i32> {
    Ok(i32::try_from(v.as_i64().context("原图文字位置无效")?)?)
}
fn dim(v: &Value) -> Result<usize> {
    Ok(usize::try_from(v.as_u64().context("原图文字位置无效")?)?)
}
fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_i64() != Some(0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn codepoint_whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
fn nonblank(s: &str) -> bool {
    s.chars().any(|c| !codepoint_whitespace(c))
}
fn opt_i(v: &Value, key: &str, d: i32) -> Result<i32> {
    v.get(key).map(n).transpose().map(|v| v.unwrap_or(d))
}
pub(crate) fn bounds(r: &Value) -> Result<Bounds> {
    let s = opt_i(r, "scale", 1)?;
    let (x, y, w, h) = (n(&r["x"])?, n(&r["y"])?, n(&r["width"])?, n(&r["height"])?);
    Ok([x * s, y * s, (x + w) * s, (y + h) * s])
}
pub(crate) fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}
pub(crate) fn reading(region: &Value) -> Result<String> {
    Ok(COLOR
        .replace_all(region["text"].as_str().context("原文不存在")?, "")
        .replace("\\\\", "\\"))
}
pub(crate) fn correct(region: &Value, value: &str) -> Result<Value> {
    ensure!(
        nonblank(value) && !value.contains(['\r', '\0']),
        "请核对原文"
    );
    let source = reading(region)?;
    if value == source {
        return Ok(region.clone());
    }
    let old = TOKENS
        .find_iter(&source)
        .map(|m| m.as_str())
        .collect::<Vec<_>>();
    let new = TOKENS
        .find_iter(value)
        .map(|m| m.as_str())
        .collect::<Vec<_>>();
    ensure!(
        old.len() == new.len()
            && old.iter().zip(&new).all(|(&a, &b)| a == b
                || (a.chars().count() == 1
                    && b.chars().count() == 1
                    && !a.contains(['\n', '⟦', '⟧'])
                    && !b.contains(['\n', '⟦', '⟧']))),
        "请保持字数、行数和图案占位符不变。分组有误可拆分或合并"
    );
    let mut letters = new.into_iter();
    let mut out = String::new();
    for m in STYLED_TOKENS.find_iter(region["text"].as_str().context("原文不存在")?) {
        let part = m.as_str();
        if COLOR
            .find(part)
            .is_some_and(|m| m.start() == 0 && m.end() == part.len())
        {
            out.push_str(part);
        } else {
            out.push_str(&letters.next().context("请核对原文")?.replace("\\", "\\\\"));
        }
    }
    let mut r = region.clone();
    r["text"] = out.into();
    Ok(r)
}
fn frame(
    image: &DecodedBitmap,
    info: &Value,
    box_: Bounds,
) -> Result<(DecodedBitmap, i32, i32, Option<usize>)> {
    let [left, top, right, bottom] = box_;
    ensure!(
        0 <= left
            && left < right
            && right <= image.rgba.width as i32
            && 0 <= top
            && top < bottom
            && bottom <= image.rgba.height as i32,
        "选区超出原图"
    );
    if !truth(&info["grid"]) {
        return Ok((image.clone(), 0, 0, None));
    }
    let (cols, rows) = (dim(&info["grid"][0])?, dim(&info["grid"][1])?);
    ensure!(cols > 0 && rows > 0, "请在同一可用帧内选择文字");
    let (w, h) = (image.rgba.width / cols, image.rgba.height / rows);
    ensure!(w > 0 && h > 0, "请在同一可用帧内选择文字");
    let (x, y) = (left as usize / w * w, top as usize / h * h);
    let frame = y / h * cols + x / w + 1;
    let used = info
        .get("frames")
        .map(|v| {
            v.as_array()
                .is_some_and(|a| a.iter().any(|f| f.as_u64() == Some(frame as u64)))
        })
        .unwrap_or(true);
    ensure!(
        right as usize <= x + w
            && bottom as usize <= y + h
            && frame > info["numbers"].as_u64().unwrap_or(0) as usize
            && used,
        "请在同一可用帧内选择文字"
    );
    Ok((
        decode::crop_image(image, [x, y, x + w, y + h])?,
        x as i32,
        y as i32,
        Some(frame),
    ))
}
fn uniform<T: Eq>(v: &[T]) -> bool {
    v.windows(2).all(|p| p[0] == p[1])
}
fn supplied_line(runs: &[Line], pixels: &Matrix<u8>, value: &str, modules: &Path) -> Result<Line> {
    let first = runs
        .first()
        .context("请框选同一行、两端字形完整的等宽文字")?;
    let last = runs.last().unwrap();
    let size = first.size;
    let y = first.top;
    let leading = first
        .letters
        .first()
        .context("请框选同一行、两端字形完整的等宽文字")?;
    let trailing = last
        .letters
        .last()
        .context("请框选同一行、两端字形完整的等宽文字")?;
    let (x, end) = (leading.origin(), trailing.end());
    let chars = value.chars().collect::<Vec<_>>();
    ensure!(
        nonblank(value)
            && runs.iter().all(|r| r.top == y
                && r.size == size
                && !r.column_end.is_some_and(|v| v != 0)
                && r.column_start == 0)
            && x >= 0
            && y >= 0
            && end <= pixels.width as i32
            && y + size as i32 <= pixels.height as i32
            && end - x == (chars.len() * size) as i32
            && leading.hit.shape.anchor
            && trailing.hit.shape.anchor,
        "请框选同一行、两端字形完整的等宽文字"
    );
    let tile = pixels.crop([x, y, end, y + size as i32]);
    let sample = &leading.hit;
    let sm = sample.shape.mask();
    let source = tile.crop([sample.left - x, 0, sample.right - x, size as i32]);
    ensure!(
        (source.width, source.height) == (sm.width, sm.height),
        "无法确认完整的笔画和底色"
    );
    let colors = source
        .data
        .iter()
        .zip(&sm.data)
        .filter_map(|(&a, &b)| b.then_some(a))
        .collect::<Vec<_>>();
    ensure!(!colors.is_empty(), "无法确认完整的笔画和底色");
    let ink = Matrix::new(
        tile.width,
        tile.height,
        tile.data.iter().map(|&v| v == colors[0]).collect(),
    )?;
    let cast = cast_shadow(&ink);
    let paper = tile
        .data
        .iter()
        .zip(ink.data.iter().zip(&cast.data))
        .filter_map(|(&v, (&a, &b))| (!a && !b).then_some(v))
        .collect::<Vec<_>>();
    let shade = tile
        .data
        .iter()
        .zip(&cast.data)
        .filter_map(|(&v, &c)| c.then_some(v))
        .collect::<Vec<_>>();
    ensure!(
        uniform(&colors) && !paper.is_empty() && uniform(&paper) && uniform(&shade),
        "无法确认完整的笔画和底色"
    );
    let lhs = leading
        .hit
        .shape
        .variants
        .iter()
        .map(|v| v.face)
        .collect::<BTreeSet<_>>();
    let rhs = trailing
        .hit
        .shape
        .variants
        .iter()
        .map(|v| v.face)
        .collect::<BTreeSet<_>>();
    let faces = lhs.intersection(&rhs).copied().collect::<BTreeSet<_>>();
    let wanted = chars.iter().copied().collect::<HashSet<_>>();
    let mut masks = HashMap::new();
    // Original dict expression preserves the last cell for duplicate face/cp.
    for g in glyph_cells(modules, Some(&wanted))? {
        if faces.contains(&g.face) && g.cell.width == size && g.cell.height == size {
            masks.insert((g.face, g.ch), g.cell);
        }
    }
    let observed = (0..chars.len())
        .map(|i| ink.crop([(i * size) as i32, 0, ((i + 1) * size) as i32, size as i32]))
        .collect::<Vec<_>>();
    for face in faces {
        if chars.iter().any(|&c| !masks.contains_key(&(face, c))) {
            continue;
        }
        let glyphs = chars
            .iter()
            .map(|&c| &masks[&(face, c)])
            .collect::<Vec<_>>();
        let complete = observed
            .iter()
            .zip(&glyphs)
            .map(|(o, g)| o.data.iter().zip(&g.data).all(|(&a, &b)| a == (b != 0)))
            .collect::<Vec<_>>();
        let subset = observed.iter().zip(&glyphs).all(|(o, g)| {
            o.data.iter().zip(&g.data).all(|(&a, &b)| !a || b != 0)
                && 2 * o.data.iter().filter(|&&v| v).count()
                    >= g.data.iter().filter(|&&v| v != 0).count()
        });
        if complete.first() == Some(&true)
            && complete.last() == Some(&true)
            && 2 * complete.iter().filter(|&&v| v).count() > chars.len()
            && subset
        {
            let letters = chars
                .iter()
                .enumerate()
                .map(|(i, &c)| {
                    joining::_observed(
                        x + (i * size) as i32,
                        &observed[i],
                        Variant {
                            face,
                            ch: c,
                            bearing: 0,
                            advance: size as i32,
                            bold: false,
                            cropped_bottom: vec![],
                            missing_column: 0,
                        },
                    )
                })
                .collect();
            return Ok(Line {
                top: y,
                size,
                letters,
                column_end: None,
                column_start: 0,
                strip: false,
            });
        }
    }
    anyhow::bail!("原文与原图笔画不符")
}
fn selected_lines(
    lines: impl IntoIterator<Item = Line>,
    box_: Bounds,
    pixels: &Matrix<u8>,
    value: Option<&str>,
    modules: &Path,
) -> Result<Vec<Line>> {
    let [left, top, right, bottom] = box_;
    let mut rows = lines
        .into_iter()
        .filter(|l| {
            top <= l.top + l.size as i32 / 2
                && l.top + l.size as i32 / 2 < bottom
                && l.letters.iter().any(|c| {
                    c.hit.shape.area != 0
                        && left <= (c.hit.left + c.hit.right).div_euclid(2)
                        && (c.hit.left + c.hit.right).div_euclid(2) < right
                })
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|l| (l.top, l.bounds().map(|b| b[0]).unwrap_or_default()));
    if !rows.is_empty() {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            return Ok(vec![supplied_line(&rows, pixels, value, modules)?]);
        }
    }
    let mut out = vec![];
    let mut i = 0;
    while i < rows.len() {
        let first = &rows[i];
        let mut end = i + 1;
        while end < rows.len() && rows[end].top == first.top {
            end += 1
        }
        let mut merged = first.clone();
        for run in &rows[i + 1..end] {
            let last = merged.letters.last().context("选区包含不同栏位")?;
            let pen_end = last.end();
            let gap = run.letters.first().context("选区包含不同栏位")?.origin() - pen_end;
            ensure!(
                run.size == first.size
                    && gap <= first.size as i32
                    && last.hit.right <= run.bounds().context("选区包含不同栏位")?[0]
                    && run.column_start == 0
                    && !first.column_end.is_some_and(|v| v != 0),
                "选区包含不同栏位"
            );
            if gap > first.size as i32 / 2 {
                merged.letters.push(joining::spacer(
                    pen_end,
                    gap,
                    last.variant.face,
                    first.size,
                    '　',
                ));
            }
            merged.letters.extend(run.letters.iter().cloned());
        }
        if end > i + 1 {
            merged.column_end = rows[end - 1].column_end;
        }
        out.push(merged);
        i = end;
    }
    Ok(out)
}
/// Original selection proposal; caller must use actual fresh inventory,
/// protected source roles, source identity and native proof independently.
pub(crate) fn prove_selection(
    image: &DecodedBitmap,
    info: &Value,
    box_: Bounds,
    tables: &SystemTables,
    split: Option<usize>,
    value: Option<&str>,
    protected: &[Bounds],
    index: &LegacyFontIndex,
    modules: &Path,
) -> Result<Vec<Value>> {
    ensure!(!truth(&info["issue"]), "这张图片暂时无法添加文字");
    let (im, x, y, frame) = frame(image, info, box_)?;
    let raster = bitmap::raster(&im, frame.is_none())?.context("无法核对背景")?;
    let pixels = &raster.pixels;
    let palette = &raster.palette;
    let scale = raster.scale as i32;
    let local = [
        (box_[0] - x).div_euclid(scale),
        (box_[1] - y).div_euclid(scale),
        (box_[2] - x).div_euclid(scale),
        (box_[3] - y).div_euclid(scale),
    ];
    let [l, t, right, bottom] = local;
    let samples = [
        (0, 0, pixels.clone()),
        (l, t, pixels.crop([l, t, right, bottom])),
    ];
    let mut rows = vec![];
    for (dx, dy, sample) in samples {
        if sample.width == 0 || sample.height == 0 {
            continue;
        }
        let mut hits = locator::locate(&sample, palette, index)?;
        if dx != 0 || dy != 0 {
            hits = hits
                .into_iter()
                .map(|((y0, h), mut group)| {
                    for c in &mut group {
                        c.left += dx;
                        c.right += dx;
                    }
                    ((y0 + dy, h), group)
                })
                .collect();
        }
        let lines = joining::candidates(&hits, pixels, index);
        let parts = lines
            .into_iter()
            .flat_map(|l| joining::field_lines(&joining::unresolved(l, pixels), pixels));
        rows = selected_lines(parts, local, pixels, value, modules)?;
        if !rows.is_empty() {
            break;
        }
    }
    ensure!(!rows.is_empty(), "选区内没有可核对的字形");
    let groups = match split {
        None => vec![rows],
        Some(split) if rows.len() > 1 => {
            ensure!(split > 0 && split < rows.len(), "请在两行之间拆分");
            vec![rows[..split].to_vec(), rows[split..].to_vec()]
        }
        Some(split) => {
            let l = &rows[0];
            ensure!(split > 0 && split < l.letters.len(), "请在两个字之间拆分");
            let left = l.letters[..split].to_vec();
            let right = l.letters[split..].to_vec();
            let a = left.last().unwrap();
            let b = &right[0];
            let edge = a.hit.right.max(b.origin());
            ensure!(
                edge <= b.hit.left && a.hit.shape.area != 0 && b.hit.shape.area != 0,
                "分界处有重叠笔画或空格"
            );
            let mut a = l.clone();
            a.letters = left;
            a.column_end = Some(edge);
            let mut b = l.clone();
            b.letters = right;
            b.column_start = edge;
            vec![vec![a], vec![b]]
        }
    };
    let alpha = bitmap::transparency_mask(&raster.transparency, image.mode);
    let mut occupied = vec![];
    let mut regions = vec![];
    for group in groups {
        let mut proofs = vec![];
        for l in &group {
            let mut line = l.clone();
            let [l, t, r, b] = line.bounds().context("无法完整还原文字下的背景")?;
            for &[left, top, right, bottom] in protected {
                if top <= y + t * scale && bottom >= y + b * scale {
                    if right <= x + l * scale {
                        line.column_start = line
                            .column_start
                            .max((right - x + scale - 1).div_euclid(scale));
                    } else if left >= x + r * scale {
                        line.column_end = Some(
                            line.column_end
                                .filter(|&v| v != 0)
                                .unwrap_or(pixels.width as i32)
                                .min((left - x).div_euclid(scale)),
                        );
                    }
                }
            }
            let proof = recognition::prove_line(
                &line,
                pixels,
                palette,
                &occupied,
                &alpha,
                None,
                Some(tables),
            )
            .context("无法完整还原文字下的背景")?;
            occupied.push(proof.bounds);
            proofs.push(proof);
        }
        let pitches = group
            .windows(2)
            .map(|g| g[1].top - g[0].top)
            .collect::<BTreeSet<_>>();
        let size = group[0].size as i32;
        ensure!(
            pitches.len() <= 1 && pitches.iter().all(|&p| p >= size && p <= 2 * size),
            "各行无法共用排版"
        );
        let mut r = region::region(
            &proofs,
            pixels,
            palette,
            tables,
            "left",
            pitches.first().copied().unwrap_or(16),
        )
        .context("行间有其他内容，不能合并")?;
        if truth(&r["sampled_repeat"]) {
            let blocked = info["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| {
                    truth(&c["blocking"])
                        && serde_json::from_value::<Bounds>(c["box"].clone())
                            .is_ok_and(|b| !overlaps(box_, b))
                });
            ensure!(!blocked, "底纹只在局部重复，无法确认同一文字区的背景");
        }
        r["scale"] = json!(scale);
        if let Some(f) = frame {
            r["x"] = json!(n(&r["x"])? + x);
            r["y"] = json!(n(&r["y"])? + y);
            r["grid"] = info["grid"].clone();
            r["frame"] = json!(f);
            fn offset(v: &mut Value, x: i32, y: i32) -> Result<()> {
                let b: Bounds = serde_json::from_value(v.clone())?;
                *v = json!([b[0] + x, b[1] + y, b[2] + x, b[3] + y]);
                Ok(())
            }
            offset(&mut r["limits"], x, y)?;
            offset(&mut r["placement"]["bounds"], x, y)?;
        }
        regions.push(r);
    }
    Ok(regions)
}

#[cfg(test)]
mod original_oracle {
    use super::*;
    fn normal(mut v: Value) -> Result<Value> {
        if let Some(a) = v.as_array_mut() {
            for x in a {
                *x = normal(x.clone())?;
            }
            return Ok(v);
        }
        for key in [
            "ink",
            "ink_palette",
            "background",
            "source_shadow",
            "source_shadow_colors",
            "source_background",
        ] {
            if v.get(key).is_some_and(Value::is_string) {
                v[key] = json!(super::super::layout::unpack_pixels(&v[key])?);
            }
        }
        Ok(v)
    }
    fn mat(v: &Value) -> Matrix<u8> {
        let rows: Vec<Vec<u8>> = serde_json::from_value(v.clone()).unwrap();
        Matrix::new(
            rows[0].len(),
            rows.len(),
            rows.into_iter().flatten().collect(),
        )
        .unwrap()
    }
    #[test]
    #[ignore = "explicit old f788 manual selection original bitmap oracle"]
    fn original_manual_selection_and_correct_match_actual_python() -> Result<()> {
        let file = std::env::var_os("WINDY_LEGACY_SELECTION_ORACLE")
            .context("original selection oracle")?;
        let root: Value = serde_json::from_reader(std::fs::File::open(file)?)?;
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let cells = glyph_cells(&modules, None)?
            .into_iter()
            .filter(|c| c.face == 0)
            .collect::<Vec<_>>();
        let index = LegacyFontIndex::from_cells(&cells);
        let mut cases = 0;
        let mut successes = 0;
        let mut failures = vec![];
        for c in root["cases"].as_array().unwrap() {
            let expected = &c["expected"];
            let name = c["name"].as_str().unwrap();
            let kind = c["kind"].as_str().unwrap();
            let actual = if kind == "correct" {
                correct(&c["region"], c["text"].as_str().unwrap())
            } else {
                let pixels = mat(&c["pixels"]);
                let palette: Vec<Rgb> = serde_json::from_value(c["palette"].clone())?;
                let image = DecodedBitmap {
                    mode: Mode::P,
                    rgba: Matrix::new(
                        pixels.width,
                        pixels.height,
                        pixels
                            .data
                            .iter()
                            .map(|&i| {
                                let [r, g, b] = palette[i as usize];
                                [r, g, b, 255]
                            })
                            .collect(),
                    )?,
                    indices: Some(pixels),
                    palette,
                    transparency: Transparency::None,
                };
                let box_: Bounds = serde_json::from_value(c["box"].clone())?;
                let protected: Vec<Bounds> = serde_json::from_value(c["protected"].clone())?;
                prove_selection(
                    &image,
                    &c["info"],
                    box_,
                    &SystemTables::default(),
                    c["split"].as_u64().map(|v| v as usize),
                    c["text"].as_str(),
                    &protected,
                    &index,
                    &modules,
                )
                .map(|r| json!(r))
            };
            cases += 1;
            match actual {
                Ok(v) => {
                    successes += 1;
                    if expected["ok"] != true
                        || normal(v.clone())? != normal(expected["output"].clone())?
                    {
                        failures.push(json!({"case":name,"expected":normal(expected["output"].clone())?,"actual":normal(v)?}));
                    }
                }
                Err(e) => {
                    if expected["ok"] != false || expected["error"].as_str() != Some(&e.to_string())
                    {
                        failures.push(
                            json!({"case":name,"expected":expected,"actual_error":e.to_string()}),
                        );
                    }
                }
            }
        }
        eprintln!(
            "original selection {cases} actual old cases, {successes} old positive, mismatches {}",
            failures.len()
        );
        assert!(
            failures.is_empty(),
            "original selection differences {}",
            serde_json::to_string(&failures)?
        );
        Ok(())
    }
}
