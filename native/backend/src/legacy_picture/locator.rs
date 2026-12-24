//! Direct f788 rm_small_text.py `_planes`, `_baselines` and `locate`.
//! Palette thresholds, stripe-local statistics, row discovery and old narrow
//! glyph gates intentionally have no newer segmentation or safety rules.
use super::{
    font::LegacyFontIndex,
    types::{Hit, Matrix, Rgb, Rows},
};
use anyhow::{ensure, Result};
use indexmap::{IndexMap, IndexSet};
use std::collections::{BTreeSet, HashSet};

/// Scalar Windows NumPy 1.26.4 default argsort. NumPy's own source disables
/// its SIMD quicksort dispatch on `_MSC_VER`; equal-valued indices can move,
/// so a stable sort or a Rust unstable sort is not a substitute.
/// Algorithm reference: numpy/core/src/npysort/{quicksort.cpp,npysort_heapsort.h}
/// at v1.26.4 (BSD-3-Clause). Partition and depth limits are retained exactly.
pub(crate) fn numpy_argsort<T: PartialOrd + Copy>(values: &[T]) -> Vec<usize> {
    let len = values.len();
    let mut a = (0..len).collect::<Vec<_>>();
    if len < 2 {
        return a;
    }
    fn heap<T: PartialOrd + Copy>(v: &[T], a: &mut [usize]) {
        let mut n = a.len();
        fn sift<T: PartialOrd + Copy>(
            v: &[T],
            a: &mut [usize],
            mut i: usize,
            n: usize,
            tmp: usize,
        ) {
            let mut j = i * 2;
            while j <= n {
                if j < n && v[a[j - 1]] < v[a[j]] {
                    j += 1;
                }
                if v[tmp] < v[a[j - 1]] {
                    a[i - 1] = a[j - 1];
                    i = j;
                    j += j;
                } else {
                    break;
                }
            }
            a[i - 1] = tmp;
        }
        for l in (1..=n / 2).rev() {
            let tmp = a[l - 1];
            sift(v, a, l, n, tmp)
        }
        while n > 1 {
            let tmp = a[n - 1];
            a[n - 1] = a[0];
            n -= 1;
            sift(v, a, 1, n, tmp);
        }
    }
    let (mut lo, mut hi, mut depth) = (
        0i32,
        len as i32 - 1,
        (usize::BITS - len.leading_zeros() - 1) as i32 * 2,
    );
    let mut stack = vec![];
    loop {
        if depth < 0 {
            if lo <= hi {
                heap(values, &mut a[lo as usize..=hi as usize]);
            }
        } else {
            while hi - lo > 15 {
                let mid = (lo + ((hi - lo) >> 1)) as usize;
                let l = lo as usize;
                let r = hi as usize;
                if values[a[mid]] < values[a[l]] {
                    a.swap(mid, l)
                }
                if values[a[r]] < values[a[mid]] {
                    a.swap(r, mid)
                }
                if values[a[mid]] < values[a[l]] {
                    a.swap(mid, l)
                }
                let pivot = values[a[mid]];
                let mut i = lo;
                let mut j = hi - 1;
                a.swap(mid, (hi - 1) as usize);
                loop {
                    i += 1;
                    while values[a[i as usize]] < pivot {
                        i += 1
                    }
                    j -= 1;
                    while pivot < values[a[j as usize]] {
                        j -= 1
                    }
                    if i >= j {
                        break;
                    }
                    a.swap(i as usize, j as usize);
                }
                a.swap(i as usize, (hi - 1) as usize);
                depth -= 1;
                if i - lo < hi - i {
                    stack.push((i + 1, hi, depth));
                    hi = i - 1;
                } else {
                    stack.push((lo, i - 1, depth));
                    lo = i + 1;
                }
            }
            if lo <= hi {
                for i in (lo + 1)..=hi {
                    let ix = a[i as usize];
                    let v = values[ix];
                    let mut j = i;
                    while j > lo && v < values[a[(j - 1) as usize]] {
                        a[j as usize] = a[(j - 1) as usize];
                        j -= 1;
                    }
                    a[j as usize] = ix;
                }
            }
        }
        let Some((l, r, d)) = stack.pop() else { break };
        lo = l;
        hi = r;
        depth = d;
    }
    a
}

pub(crate) fn planes(pixels: &Matrix<u8>, palette: &[Rgb]) -> Result<Vec<Matrix<bool>>> {
    let n = palette.len();
    let mut counts = vec![0usize; n];
    for &c in &pixels.data {
        ensure!(usize::from(c) < n, "indexed source palette range");
        counts[usize::from(c)] += 1;
    }
    let used = (0..n).filter(|&i| counts[i] > 0).collect::<Vec<_>>();
    if used.len() < 2 {
        return Ok(vec![]);
    }
    let gray = palette
        .iter()
        .map(|&[r, g, b]| (77 * i32::from(r) + 150 * i32::from(g) + 29 * i32::from(b)) >> 8)
        .collect::<Vec<_>>();
    let mut pp = vec![];
    pp.push(gray.iter().map(|&g| g >= 128).collect::<Vec<_>>());
    pp.push(gray.iter().map(|&g| g < 128).collect());
    pp.push(gray.iter().map(|&g| g >= 200).collect());
    pp.push(gray.iter().map(|&g| g < 72).collect());
    for k in 0..5 {
        let channel = palette.iter().map(|c| match k {
            0..=2 => c[k],
            3 => *c.iter().min().unwrap(),
            _ => *c.iter().max().unwrap(),
        });
        pp.push(channel.clone().map(|c| c >= 128).collect());
        pp.push(channel.map(|c| c < 128).collect());
    }
    if used.len() > 2 {
        let order = numpy_argsort(&counts);
        let dominant = *order.last().unwrap();
        for &shade in &order[n - 3..n - 1] {
            let mut fg = counts.iter().map(|&c| c > 0).collect::<Vec<_>>();
            fg[dominant] = false;
            fg[shade] = false;
            pp.push(fg);
        }
        if counts[dominant] * 2 > pixels.data.len() && gray[dominant] >= 72 {
            let mut light = counts
                .iter()
                .zip(&gray)
                .map(|(&c, &g)| c > 0 && g >= 72)
                .collect::<Vec<_>>();
            light[dominant] = false;
            pp.push(light.clone());
            pp.push(
                light
                    .iter()
                    .zip(palette)
                    .map(|(&l, &c)| l && c[0] >= c[2])
                    .collect(),
            );
            pp.push(
                light
                    .iter()
                    .zip(palette)
                    .map(|(&l, &c)| l && c[0] <= c[2])
                    .collect(),
            );
        }
    }
    let mut edges = vec![0f64; n];
    for (y, x) in pixels.coords() {
        let a = usize::from(pixels[(y, x)]);
        if x + 1 < pixels.width {
            let b = usize::from(pixels[(y, x + 1)]);
            if a != b {
                edges[a] += 1.;
                edges[b] += 1.;
            }
        }
        if y + 1 < pixels.height {
            let b = usize::from(pixels[(y + 1, x)]);
            if a != b {
                edges[a] += 1.;
                edges[b] += 1.;
            }
        }
    }
    let mut neutral = palette
        .iter()
        .zip(&counts)
        .map(|(p, &c)| {
            c > 0 && (p.iter().max().unwrap() >> 3) - (p.iter().min().unwrap() >> 3) <= 1
        })
        .collect::<Vec<_>>();
    let nc = neutral.iter().filter(|&&c| c).count();
    if 2 < nc && nc < used.len() {
        let dark = edges
            .iter()
            .zip(&neutral)
            .zip(&gray)
            .map(|((&e, &b), &g)| if b && g < 128 { e } else { 0. })
            .collect::<Vec<_>>();
        let mut high = 0usize;
        for i in 1..n {
            if dark[i] > dark[high] {
                high = i
            }
        }
        if dark[high] > 0. {
            neutral[high] = false;
        }
        pp.push(neutral);
    }
    let ratio = edges
        .iter()
        .zip(&counts)
        .map(|(&e, &c)| e / ((c + 1) as f64).sqrt())
        .collect::<Vec<_>>();
    let order = numpy_argsort(&ratio);
    for &pen in &order[n.saturating_sub(8)..] {
        if edges[pen] >= 8. {
            pp.push((0..n).map(|i| i == pen).collect());
        }
    }
    let mut seen = HashSet::new();
    let mut out = vec![];
    for selection in pp {
        let signature = used.iter().map(|&i| selection[i]).collect::<Vec<_>>();
        if !seen.insert(signature) {
            continue;
        }
        let size = counts
            .iter()
            .zip(&selection)
            .filter_map(|(&c, &v)| v.then_some(c))
            .sum::<usize>();
        if size >= 8 && size + 5 <= pixels.data.len() {
            out.push(Matrix {
                height: pixels.height,
                width: pixels.width,
                data: pixels
                    .data
                    .iter()
                    .map(|&p| selection[usize::from(p)])
                    .collect(),
            });
        }
    }
    Ok(out)
}
/// Original bit-packed vertical 8 rows, scanned as one old latin1
/// concatenation with a post-match row-crossing veto.
pub(crate) fn baselines(
    mask: &Matrix<bool>,
    index: &LegacyFontIndex,
) -> Vec<(i32, usize, Vec<u16>)> {
    let height = mask.height;
    let width = mask.width;
    if width == 0 {
        return vec![];
    }
    let rows = height + 7;
    let mut packed = vec![0u8; rows * width];
    for y in 0..rows {
        for x in 0..width {
            let mut v = 0u8;
            for j in 0..8 {
                let yy = y as i32 + j - 3;
                if yy >= 0 && (yy as usize) < height && mask[(yy as usize, x)] {
                    v |= 1 << j
                }
            }
            packed[y * width + x] = v;
        }
    }
    let mut offsets = BTreeSet::new();
    for (end, (length, sizes)) in index.anchor.matches(packed.iter().map(|&b| u16::from(b))) {
        let y = end / width;
        let x = end % width;
        if x + 1 < *length {
            continue;
        }
        for &size in sizes {
            let top = y as i32 - ((size as i32 - 8) / 2);
            if top >= 0 && top <= height as i32 + 6 - size as i32 {
                offsets.insert((top as usize, size));
            }
        }
    }
    offsets
        .into_iter()
        .map(|(y, size)| {
            let mut cols = packed[y * width..(y + 1) * width]
                .iter()
                .map(|&v| u16::from(v))
                .collect::<Vec<_>>();
            if size > 8 {
                for (x, v) in cols.iter_mut().enumerate() {
                    *v |=
                        (u16::from(packed[(y + 8) * width + x]) & ((1u16 << (size - 8)) - 1)) << 8;
                }
            }
            (y as i32 - 3, size, cols)
        })
        .collect()
}
pub(crate) fn locate(
    pixels: &Matrix<u8>,
    palette: &[Rgb],
    index: &LegacyFontIndex,
) -> Result<Rows> {
    let height = pixels.height;
    let width = pixels.width;
    let mut rows = IndexMap::<(i32, usize), IndexSet<Hit>>::new();
    if height < 6 || width < 4 {
        return Ok(Rows::new());
    }
    let step = 64.max(512 * 1024 / width);
    for start in (0..height).step_by(step) {
        let bottom = (start + step + 12).min(height);
        let stripe = Matrix {
            width,
            height: bottom - start,
            data: pixels.data[start * width..bottom * width].to_vec(),
        };
        for mask in planes(&stripe, palette)? {
            let mut raised = HashSet::new();
            for (y, size, cols) in baselines(&mask, index) {
                if y >= step as i32 || start != 0 && y < 0 {
                    continue;
                }
                let mut hits = vec![];
                let Some(table) = index.full.get(&size) else {
                    continue;
                };
                for (end, shape) in table.matches(cols.iter().copied()) {
                    let right = end + 1;
                    let left = right - shape.columns.len() / 2;
                    if right - left < 3
                        && ((left != 0 && cols[left - 1] != 0)
                            || (right < width && cols[right] != 0))
                    {
                        continue;
                    }
                    let hit = Hit {
                        left: left as i32,
                        right: right as i32,
                        shape: shape.clone(),
                    };
                    if size == 12 && shape.variants[0].face == 1 {
                        raised.insert((y + 2, 10));
                        rows.entry((start as i32 + y + 2, 10))
                            .or_default()
                            .insert(hit);
                    } else {
                        hits.push(hit);
                    }
                }
                if raised.contains(&(y, size)) || hits.iter().any(|h| h.shape.anchor) {
                    rows.entry((start as i32 + y, size))
                        .or_default()
                        .extend(hits);
                }
            }
        }
    }
    Ok(rows
        .into_iter()
        .map(|(k, v)| (k, v.into_iter().collect::<Vec<_>>()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::path::Path;
    fn hex(v: &[u8]) -> String {
        v.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn hash(b: &[u8]) -> String {
        format!("{:x}", Sha256::digest(b))
    }
    fn jhash(v: &Value) -> String {
        hash(&serde_json::to_vec(v).unwrap())
    }
    fn rows_json(rows: &Rows) -> Value {
        json!(rows
            .iter()
            .map(|(&(top, h), hits)| {
                let mut out = hits
                    .iter()
                    .map(|a| {
                        json!([
                            a.left,
                            a.right,
                            a.shape.height,
                            hex(&a.shape.columns),
                            a.shape
                                .variants
                                .iter()
                                .map(|v| json!([
                                    v.face,
                                    v.ch,
                                    v.bearing,
                                    v.advance,
                                    v.bold,
                                    hex(&v.cropped_bottom),
                                    v.missing_column
                                ]))
                                .collect::<Vec<_>>(),
                            a.shape.area,
                            a.shape.anchor,
                            a.shape.clipped
                        ])
                    })
                    .collect::<Vec<_>>();
                out.sort_by_key(|v| serde_json::to_vec(v).unwrap());
                json!([top, h, out])
            })
            .collect::<Vec<_>>())
    }
    #[test]
    fn windows_numpy_126_unstable_ties() {
        assert_eq!(
            numpy_argsort(&[0i64; 32]),
            vec![
                0, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 10,
                9, 8, 7, 6, 5, 4, 3, 2, 1, 30, 31
            ]
        );
        assert_eq!(
            numpy_argsort(&[0f64; 32]),
            vec![
                0, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 10,
                9, 8, 7, 6, 5, 4, 3, 2, 1, 30, 31
            ]
        );
        assert_eq!(numpy_argsort(&[1u32; 16]), (0..16).collect::<Vec<_>>());
    }
    #[test]
    #[ignore = "requires fixed original f788 Python locator oracle JSON"]
    fn f788_actual_planes_baselines_and_rows() -> Result<()> {
        let file = std::env::var_os("WINDY_LEGACY_LOCATOR_ORACLE").context("old locator oracle")?;
        let all: Value = serde_json::from_slice(&std::fs::read(file)?)?;
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let all_faces = all["font_mode"] == "all";
        let cells = super::super::font::glyph_cells(&modules, None)?
            .into_iter()
            .filter(|g| all_faces || g.face == 0)
            .collect::<Vec<_>>();
        if all_faces {
            for face in 0..5 {
                ensure!(
                    cells.iter().any(|g| g.face == face),
                    "actual source font profile {face} missing"
                );
            }
        }
        let idx = LegacyFontIndex::from_cells(&cells);
        for a in all["argsorts"].as_array().unwrap() {
            let x = serde_json::from_value::<Vec<i64>>(a["int"].clone())?;
            let y = serde_json::from_value::<Vec<f64>>(a["float"].clone())?;
            assert_eq!(json!(numpy_argsort(&x)), a["int_order"], "integer sort");
            assert_eq!(json!(numpy_argsort(&y)), a["float_order"], "float sort");
        }
        for a in all["sources"].as_array().unwrap() {
            let name = a["name"].as_str().unwrap();
            let w = a["width"].as_u64().unwrap() as usize;
            let h = a["height"].as_u64().unwrap() as usize;
            let p = serde_json::from_value::<Vec<Rgb>>(a["palette"].clone())?;
            let raw = STANDARD.decode(a["pixels"].as_str().unwrap())?;
            let src = Matrix::new(w, h, raw)?;
            let masks = planes(&src, &p)?;
            let ph = masks
                .iter()
                .map(|m| hash(&m.data.iter().map(|&b| u8::from(b)).collect::<Vec<_>>()))
                .collect::<Vec<_>>();
            assert_eq!(json!(ph), a["planes"], "{name} plane order/pixels");
            let bs = masks
                .iter()
                .map(|m| {
                    let b = baselines(m, &idx)
                        .iter()
                        .map(|(y, s, k)| {
                            json!([
                                y,
                                s,
                                hex(&k.iter().flat_map(|&v| v.to_le_bytes()).collect::<Vec<_>>())
                            ])
                        })
                        .collect::<Vec<_>>();
                    json!({"count":b.len(),"sha256":jhash(&json!(b))})
                })
                .collect::<Vec<_>>();
            assert_eq!(json!(bs), a["baselines"], "{name} ordered raw baselines");
            let rows = locate(&src, &p, &idx)?;
            let rr = rows_json(&rows);
            let n = rows.values().map(Vec::len).sum::<usize>();
            assert_eq!(
                json!(rows.len()),
                a["rows_count"],
                "{name} natural rows count"
            );
            assert_eq!(json!(n), a["hit_count"], "{name} Hit count");
            assert_eq!(
                json!(jhash(&rr)),
                a["rows_sha256"],
                "{name} raw rows and candidate shape/variant identity"
            );
            println!(
                "F788_LOCATOR {name} planes={} rows={} hits={n}",
                masks.len(),
                rows.len()
            );
        }
        Ok(())
    }
}
