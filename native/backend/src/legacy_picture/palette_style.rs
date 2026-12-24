//! f788 render.py original measured palette reuse and source glyph textures.
//! These are painter decisions, independent of reader evidence and the final
//! physical source/role/format/patch safety transaction.
use super::{
    layout::{source_paper, unpack_mask, unpack_pixels, StyledLines},
    style::glyph_pixels,
    types::{Matrix, Rgb},
};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::BTreeSet;
use unicode_general_category::{get_general_category, GeneralCategory as Category};

fn py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{001c}'..='\u{001f}')
}
fn py_alnum(c: char) -> bool {
    matches!(
        get_general_category(c),
        Category::UppercaseLetter
            | Category::LowercaseLetter
            | Category::TitlecaseLetter
            | Category::ModifierLetter
            | Category::OtherLetter
            | Category::DecimalNumber
            | Category::LetterNumber
            | Category::OtherNumber
    )
}
fn py_decimal(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| get_general_category(c) == Category::DecimalNumber)
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|v| v != 0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn count<'a>(lines: &'a StyledLines, accept: impl Fn(char) -> bool) -> IndexMap<&'a str, usize> {
    let mut out = IndexMap::new();
    for (ch, tag) in lines.iter().flatten() {
        if accept(*ch) {
            *out.entry(tag.as_str()).or_default() += 1;
        }
    }
    out
}
fn most_common<'a>(counts: &IndexMap<&'a str, usize>) -> Option<(&'a str, usize)> {
    let mut best = None;
    for (&tag, &n) in counts {
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((tag, n));
        }
    }
    best
}
fn total(c: &IndexMap<&str, usize>) -> usize {
    c.values().sum()
}
fn exact_indices(region: &Value, lines: usize) -> Result<(Matrix<bool>, Matrix<u8>)> {
    let width = region["width"]
        .as_u64()
        .context("missing source glyph width")? as usize;
    let mask = unpack_mask(&region["ink"], Some(lines * 16 * width))?;
    let ink_palette = unpack_pixels(&region["ink_palette"])?;
    ensure!(
        mask.iter().filter(|&&v| v).count() == ink_palette.len(),
        "original ink palette shape mismatch"
    );
    let mut actual = ink_palette.into_iter();
    let indices = mask
        .iter()
        .map(|&v| if v { actual.next().unwrap() } else { 0 })
        .collect();
    Ok((
        Matrix::new(width, lines * 16, mask)?,
        Matrix::new(width, lines * 16, indices)?,
    ))
}
fn glyph_style_observations(
    region: &Value,
    lines: &StyledLines,
    mut pick: impl FnMut(char, &str) -> bool,
    preseed: impl IntoIterator<Item = String>,
) -> Result<IndexMap<String, BTreeSet<u8>>> {
    let (ink, indices) = exact_indices(region, lines.len())?;
    let mut observed = preseed
        .into_iter()
        .map(|s| (s, BTreeSet::new()))
        .collect::<IndexMap<_, _>>();
    let advances = region["advances"]
        .as_array()
        .context("missing source advances")?;
    for (row, (line, advances)) in lines.iter().zip(advances).enumerate() {
        let mut pos = 0usize;
        for ((ch, tag), width) in line
            .iter()
            .zip(advances.as_array().context("invalid source advance row")?)
        {
            let w = width.as_u64().context("invalid source advance")? as usize;
            if pick(*ch, tag) {
                let (yy, xx) = glyph_pixels(&ink, row, pos, w);
                let ids = observed.entry(tag.clone()).or_default();
                for (y, x) in yy.into_iter().zip(xx) {
                    ids.insert(indices[(row * 16 + y, pos + x)]);
                }
            }
            pos += w;
        }
    }
    Ok(observed)
}
/// Original _observed_palette_style. A style is chosen only by original
/// first-most-common counts, source primary index evidence, and the exact
/// historical two bounded capacity-retry alias cases. No image guessing.
pub(crate) fn observed_palette_style(
    region: &Value,
    lines: &StyledLines,
    reserved: &BTreeSet<u8>,
    allow_atlas: bool,
) -> Result<Option<(String, Vec<u8>)>> {
    if truthy(&region["source_default_style"]) {
        return Ok(None);
    }
    let styles = count(lines, |c| !py_space(c));
    let Some((mut style, mut n)) = most_common(&styles) else {
        return Ok(None);
    };
    let custom = |tag: &str| region["styles"].get(tag).is_some();
    let has_atlas = !region["atlas"].is_null();
    let mut split_default = false;
    let mut aliases = vec![];
    let mut letters = IndexMap::new();
    if n * 2 <= total(&styles) {
        if !allow_atlas {
            return Ok(None);
        }
        letters = count(lines, py_alnum);
        let Some((tag, amount)) = most_common(&letters) else {
            return Ok(None);
        };
        style = tag;
        n = amount;
        if n * 2 <= total(&letters) {
            split_default = has_atlas && letters.get("0").copied().unwrap_or(0) >= 2;
            if !split_default {
                let tags = styles.keys().copied().collect::<Vec<_>>();
                if tags.len() != 2 || tags.iter().any(|t| !custom(t)) {
                    return Ok(None);
                }
                aliases = tags;
                style = aliases[0];
            }
        }
    }
    if !split_default && !custom(style) && (!allow_atlas || !has_atlas || !py_decimal(style)) {
        return Ok(None);
    }
    let observed = glyph_style_observations(
        region,
        lines,
        |_, tag| {
            tag == style || aliases.contains(&tag) || (split_default && (tag == "0" || custom(tag)))
        },
        std::iter::empty(),
    )?;
    let available = |tag: &str| -> BTreeSet<u8> {
        observed
            .get(tag)
            .map(|s| s.difference(reserved).copied().collect())
            .unwrap_or_default()
    };
    if !aliases.is_empty() {
        let a = available(aliases[0]);
        let b = available(aliases[1]);
        if a.intersection(&b).count() >= 5
            && (a.is_subset(&b) || b.is_subset(&a))
            && a.len().abs_diff(b.len()) <= 1
        {
            return Ok(Some((style.into(), a.union(&b).copied().collect())));
        }
        return Ok(None);
    }
    if split_default {
        let def = available("0");
        if def.len() < 3 {
            return Ok(None);
        }
        let def_count = letters.get("0").copied().unwrap_or(0);
        let candidates = observed
            .keys()
            .filter(|tag| {
                tag.starts_with('#')
                    && custom(tag)
                    && def.is_subset(&available(tag))
                    && (def_count + letters.get(tag.as_str()).copied().unwrap_or(0)) * 2
                        > total(&letters)
            })
            .collect::<Vec<_>>();
        if candidates.len() != 1 {
            return Ok(None);
        }
        style = candidates[0];
    }
    let ids = available(style).into_iter().collect::<Vec<_>>();
    Ok((!ids.is_empty()).then(|| (style.into(), ids)))
}
/// Original _explicit_source_ramps, only actual source tags and their exact
/// primary native palette indices. Sorted per-tag IDs preserve colour ties;
/// Python's input set-to-dict order does not affect the keyed painter lookup.
pub(crate) fn explicit_source_ramps(
    region: &Value,
    original: &StyledLines,
    target: &StyledLines,
    reserved: &BTreeSet<u8>,
) -> Result<IndexMap<String, Vec<u8>>> {
    let tags = target
        .iter()
        .flatten()
        .filter(|(c, _)| !py_space(*c))
        .map(|(_, tag)| tag.as_str())
        .collect::<BTreeSet<_>>();
    let source = original
        .iter()
        .flatten()
        .filter(|(c, _)| !py_space(*c))
        .map(|(_, tag)| tag.as_str())
        .collect::<BTreeSet<_>>();
    if tags.is_empty()
        || !tags.is_subset(&source)
        || truthy(&region["inline_art"])
        || tags.iter().any(|tag| {
            region["styles"].get(*tag).is_none() && !(py_decimal(tag) && !region["atlas"].is_null())
        })
    {
        return Ok(IndexMap::new());
    }
    let observed = glyph_style_observations(
        region,
        original,
        |c, tag| tags.contains(tag) && !py_space(c),
        tags.iter().map(|s| s.to_string()),
    )?;
    let values = observed
        .into_iter()
        .map(|(tag, ids)| (tag, ids.difference(reserved).copied().collect::<Vec<_>>()))
        .collect::<IndexMap<_, _>>();
    Ok(if values.values().all(|v| !v.is_empty()) {
        values
    } else {
        IndexMap::new()
    })
}
fn parse_hex(s: &str) -> Result<Vec<u8>> {
    ensure!(
        s.is_ascii() && s.len() % 2 == 0,
        "invalid original style texture"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?))
        .collect()
}
/// Original _RegionPainter._texture. A custom explicit hex colour without
/// sampled texture is solid; a numeric tag uses the selected System atlas.
pub(crate) fn style_texture(
    region: &Value,
    atlases: &[Vec<Matrix<Rgb>>],
    tag: &str,
) -> Result<Matrix<Rgb>> {
    if let Some(hex) = tag.strip_prefix('#') {
        if let Some(raw) = region["styles"]
            .get(tag)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let bytes = parse_hex(raw)?;
            ensure!(
                bytes.len() == 16 * 16 * 3,
                "invalid original style tile size"
            );
            return Matrix::new(
                16,
                16,
                bytes.chunks_exact(3).map(|v| [v[0], v[1], v[2]]).collect(),
            );
        }
        let color = parse_hex(hex)?;
        ensure!(color.len() == 3, "invalid explicit source style RGB");
        return Ok(Matrix::filled(16, 16, [color[0], color[1], color[2]]));
    }
    if let Some(a) = region["atlas"].as_u64() {
        return atlases
            .get(a as usize)
            .and_then(|t| tag.parse::<usize>().ok().and_then(|s| t.get(s)))
            .cloned()
            .context("missing original System tile");
    }
    anyhow::bail!(
        "{}: missing System graphic for {tag}",
        region["file"].as_str().unwrap_or("")
    )
}
/// The per-ramp measurement inner block in original _select_colors. Caller
/// retains original eligibility: changed non-sprite single line, indexed P,
/// no source transparency and existing styles; automatic recolour is separate.
pub(crate) fn exact_sampled_ramp(
    region: &Value,
    palette: &[Rgb],
    atlases: &[Vec<Matrix<Rgb>>],
) -> Result<Option<(String, Vec<u8>)>> {
    let w = region["width"].as_u64().context("missing source width")? as usize;
    let ids = unpack_pixels(&region["ink_palette"])?;
    let mask = unpack_mask(&region["ink"], Some(16 * w))?;
    let yy = mask
        .iter()
        .enumerate()
        .filter_map(|(i, &v)| v.then_some(i / w))
        .collect::<Vec<_>>();
    let source = source_paper(region)?;
    if yy.is_empty()
        || yy.len() != ids.len()
        || ids.iter().any(|&i| i as usize >= palette.len())
        || ids.iter().any(|i| source.data.contains(i))
    {
        return Ok(None);
    }
    for tag in region["styles"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
    {
        let tile = style_texture(region, atlases, tag)?;
        if yy
            .iter()
            .zip(&ids)
            .all(|(&y, &i)| tile[((y + 2) % 16, 0)] == palette[i as usize])
            && (0..16).all(|y| tile.row(y).iter().all(|&v| v == tile[(y, 0)]))
        {
            return Ok(Some((
                tag.clone(),
                ids.iter()
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            )));
        }
    }
    Ok(None)
}
/// Original _color_index distance fallback on a retained/observed source
/// ramp. Preserve earliest ID on equal squared RGB error, not nearest hue.
pub(crate) fn nearest_ramp_color(ids: &[u8], palette: &[Rgb], rgb: Rgb) -> Option<u8> {
    let mut best = None;
    let mut distance = i32::MAX;
    for &id in ids {
        let c = *palette.get(id as usize)?;
        let d = c
            .iter()
            .zip(rgb)
            .map(|(&a, b)| {
                let v = i32::from(a) - i32::from(b);
                v * v
            })
            .sum();
        if d < distance {
            distance = d;
            best = Some(id);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::super::region::{pack_mask, pack_pixels};
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    const A: &str = "#AABBCC";
    const B: &str = "#112233";
    const C: &str = "#445566";
    type SourceGlyph = (char, &'static str, Vec<u8>);
    fn s(c: char, t: &'static str, ids: impl IntoIterator<Item = u8>) -> SourceGlyph {
        (c, t, ids.into_iter().collect())
    }
    fn make(
        rows: &[Vec<SourceGlyph>],
        atlas: Option<usize>,
        default: Option<&str>,
        art: bool,
    ) -> (Value, StyledLines) {
        let w = rows.iter().map(Vec::len).max().unwrap() * 4;
        let h = 16 * rows.len();
        let mut mask = Matrix::filled(w, h, false);
        let mut indices = Matrix::filled(w, h, 0u8);
        let mut custom = IndexMap::new();
        for (i, row) in rows.iter().enumerate() {
            for (j, (_, tag, ids)) in row.iter().enumerate() {
                for (y, &id) in ids.iter().enumerate() {
                    mask[(i * 16 + y, 4 * j)] = true;
                    indices[(i * 16 + y, 4 * j)] = id;
                }
                if tag.starts_with('#') {
                    custom.insert(*tag, "00".repeat(16 * 16 * 3));
                }
            }
        }
        let ids = mask
            .data
            .iter()
            .zip(indices.data)
            .filter_map(|(&b, i)| b.then_some(i))
            .collect::<Vec<_>>();
        let mut r = json!({"file":"source.png","width":w,"height":h,"atlas":atlas,"styles":custom,"advances":rows.iter().map(|r|vec![4;r.len()]).collect::<Vec<_>>(),"ink":pack_mask(&mask.data).unwrap(),"ink_palette":pack_pixels(&ids).unwrap(),"background":pack_pixels(&vec![0;w*h]).unwrap()});
        if let Some(d) = default {
            r["source_default_style"] = json!(d);
        }
        if art {
            r["inline_art"] = json!([[0, 4]]);
        }
        (
            r,
            rows.iter()
                .map(|r| r.iter().map(|(c, t, _)| (*c, t.to_string())).collect())
                .collect(),
        )
    }
    fn canonical(v: &mut Value) {
        match v {
            Value::Array(a) => a.iter_mut().for_each(canonical),
            Value::Object(o) => {
                for x in o.values_mut() {
                    canonical(x);
                }
                o.sort_keys();
            }
            _ => {}
        }
    }
    #[test]
    fn original_f788_palette_reuse_style_texture_oracle() {
        // Original Python actual render.py results, 19 palette cases, five
        // _select_colors first-ramp cases, four _texture results and eight
        // _color_index retained/observed squared-distance tie controls.
        // Compare physical byte RGB values, including the original solid
        // np.broadcast_to Python integer tuple, not NumPy's storage dtype.
        let mut out = vec![];
        let mut test = |name: &str,
                        rows: Vec<Vec<SourceGlyph>>,
                        atlas: Option<usize>,
                        default: Option<&str>,
                        art: bool,
                        reserved: &[u8],
                        allow: bool,
                        target: Option<StyledLines>| {
            let (r, source) = make(&rows, atlas, default, art);
            let target = target.as_ref().unwrap_or(&source);
            let reserved = reserved.iter().copied().collect::<BTreeSet<_>>();
            let obs = observed_palette_style(&r, &source, &reserved, allow).unwrap();
            let ex = explicit_source_ramps(&r, &source, target, &reserved).unwrap();
            out.push(json!([name, obs, ex]));
        };
        let a = s('文', A, [2, 3, 4]);
        let b = s('字', B, [5, 6]);
        test(
            "majority",
            vec![vec![a.clone(), a.clone(), b.clone()]],
            None,
            None,
            false,
            &[2],
            false,
            None,
        );
        test(
            "default",
            vec![vec![a.clone(), a.clone(), b.clone()]],
            None,
            Some(A),
            false,
            &[],
            false,
            None,
        );
        let x = s('文', A, 1..6);
        let y = s('字', B, 1..7);
        test(
            "alias_union",
            vec![vec![x.clone(), y.clone()]],
            None,
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "alias_reversed",
            vec![vec![y.clone(), x.clone()]],
            None,
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "alias_disallowed",
            vec![vec![x.clone(), y.clone()]],
            None,
            None,
            false,
            &[],
            false,
            None,
        );
        test(
            "alias_too_small",
            vec![vec![x.clone(), s('字', B, [1, 2, 3, 4, 9])]],
            None,
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "alias_too_wide",
            vec![vec![x.clone(), s('字', B, 1..9)]],
            None,
            None,
            false,
            &[],
            true,
            None,
        );
        let z = s('文', "0", [1, 2, 3]);
        let q = s('字', A, [1, 2, 3, 4]);
        let v = s('語', B, [8, 9]);
        test(
            "split_default",
            vec![vec![z.clone(), z.clone(), q.clone(), q.clone(), v.clone()]],
            Some(0),
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "split_default_two",
            vec![vec![
                z.clone(),
                z.clone(),
                q.clone(),
                q.clone(),
                s('語', B, [1, 2, 3, 6]),
                s('語', B, [1, 2, 3, 6]),
            ]],
            Some(0),
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "split_default_small",
            vec![vec![
                s('文', "0", [1, 2]),
                s('文', "0", [1, 2]),
                q.clone(),
                q.clone(),
                v.clone(),
            ]],
            Some(0),
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "atlas_majority",
            vec![vec![z.clone(), z.clone(), q.clone()]],
            Some(0),
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "atlas_disabled",
            vec![vec![z.clone(), z.clone(), q.clone()]],
            Some(0),
            None,
            false,
            &[],
            false,
            None,
        );
        test(
            "space_python_control",
            vec![vec![a.clone(), a.clone(), s('\u{001f}', A, [9]), b.clone()]],
            None,
            None,
            false,
            &[],
            false,
            None,
        );
        test(
            "explicit_unknown",
            vec![vec![a.clone(), b.clone()]],
            None,
            None,
            false,
            &[],
            true,
            Some(vec![vec![('字', C.into())]]),
        );
        test(
            "inline_art",
            vec![vec![x.clone(), y.clone()]],
            None,
            None,
            true,
            &[],
            true,
            None,
        );
        test(
            "explicit_reserved_empty",
            vec![vec![a.clone(), b.clone()]],
            None,
            None,
            false,
            &[2, 3, 4],
            true,
            None,
        );
        test(
            "numeric_no_atlas",
            vec![vec![z.clone(), z.clone(), q.clone()]],
            None,
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "two_lines",
            vec![vec![x], vec![y]],
            None,
            None,
            false,
            &[],
            true,
            None,
        );
        test(
            "target_blank",
            vec![vec![a.clone(), a, b]],
            None,
            None,
            false,
            &[],
            false,
            Some(vec![vec![(' ', A.into())]]),
        );
        let to_hex = |p: &Matrix<Rgb>| {
            p.data
                .iter()
                .flatten()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        };
        let tile = Matrix::filled(16, 16, [2, 3, 4]);
        let mut atlas = vec![tile.clone(); 20];
        atlas[3] = Matrix::filled(16, 16, [8, 9, 10]);
        let atlases = vec![atlas];
        let mut region = json!({"file":"source.png","styles":{A:to_hex(&tile)},"atlas":0});
        let mut textures = vec![];
        for tag in [A, "#102030", "3"] {
            textures.push(json!([
                tag,
                to_hex(&style_texture(&region, &atlases, tag).unwrap())
            ]));
        }
        region["atlas"] = Value::Null;
        assert!(style_texture(&region, &atlases, "3").is_err());
        textures.push(json!(["missing", null]));
        let mut ramps = vec![];
        for k in 0..5 {
            let (mut r, _) = make(
                &[vec![s('文', A, [1, 2, 3, 4]), s('字', A, [1, 2, 3, 4])]],
                None,
                None,
                false,
            );
            let colors = [
                [1, 1, 1],
                [20, 21, 22],
                [30, 31, 32],
                [40, 41, 42],
                [50, 51, 52],
            ];
            let mut tile = Matrix::filled(16, 16, [0, 0, 0]);
            for y in 0..4 {
                tile.row_mut((y + 2) % 16).fill(colors[y + 1]);
            }
            let mut bad = tile.clone();
            bad[(2, 1)] = [9, 9, 9];
            r["styles"] =
                json!({B:to_hex(if k==0{&tile}else{&bad}),A:to_hex(if k==3{&bad}else{&tile})});
            if k == 2 {
                r["background"] =
                    json!(
                        pack_pixels(&vec![1; 16 * r["width"].as_u64().unwrap() as usize]).unwrap()
                    );
            }
            let result = exact_sampled_ramp(&r, &colors, &[])
                .unwrap()
                .into_iter()
                .collect::<IndexMap<_, _>>();
            ramps.push(json!([k, result]));
        }
        let colors = [[0, 0, 0], [10, 20, 30], [12, 20, 30], [30, 0, 0]];
        let mut near = vec![];
        for retained in [true, false] {
            for rgb in [[11, 20, 30], [12, 20, 30], [27, 1, 1], [50, 50, 50]] {
                near.push(json!([
                    retained,
                    rgb,
                    nearest_ramp_color(&[1, 2, 3], &colors, rgb).unwrap()
                ]));
            }
        }
        let mut v = json!({"observed":out,"ramps":ramps,"textures":textures,"nearest":near});
        canonical(&mut v);
        if let Some(path) = std::env::var_os("WINDY_LEGACY_PALETTE_STYLE_DUMP") {
            std::fs::write(path, serde_json::to_vec(&v).unwrap()).unwrap();
        }
        assert_eq!(
            format!("{:x}", Sha256::digest(serde_json::to_vec(&v).unwrap())),
            "482188cfbe68a4207a13cdd3b3a664227b7d7917b8ef3f62723d2d601c272b2c"
        );
    }
}
