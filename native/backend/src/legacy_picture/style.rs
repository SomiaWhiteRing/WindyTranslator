//! Direct f788 bitmap._glyph_pixels/_sample_style_slots and
//! recognition._styled_text. No new colour/source inference. Atlas choice,
//! tie equivalence, custom style observations and output order follow f788.
use super::types::{Line, Matrix, Rgb, SystemTables};
use indexmap::IndexMap;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StyleSample {
    pub line: usize,
    pub start: usize,
    pub yy: Vec<usize>,
    pub xx: Vec<usize>,
    pub colors: Vec<Rgb>,
}
pub(crate) type StyleMarkers = IndexMap<(usize, usize), String>;
pub(crate) type CustomStyles = IndexMap<String, String>;

/// Return relative row-major np.where coordinates of a physical 16-row slot.
pub(crate) fn glyph_pixels(
    ink: &Matrix<bool>,
    line: usize,
    start: usize,
    width: usize,
) -> (Vec<usize>, Vec<usize>) {
    let y = line.saturating_mul(16);
    let mut yy = vec![];
    let mut xx = vec![];
    for cy in y..ink.height.min(y.saturating_add(16)) {
        for cx in start..ink.width.min(start.saturating_add(width)) {
            if ink[(cy, cx)] {
                yy.push(cy - y);
                xx.push(cx - start);
            }
        }
    }
    (yy, xx)
}

fn sample_pixels(sample: &StyleSample) -> impl Iterator<Item = ((usize, usize), Rgb)> + '_ {
    assert_eq!(sample.yy.len(), sample.xx.len());
    assert_eq!(sample.yy.len(), sample.colors.len());
    sample
        .yy
        .iter()
        .zip(&sample.xx)
        .zip(&sample.colors)
        .map(|((&y, &x), &color)| (((y + 2) % 16, (x + 2) % 16), color))
}
fn to_hex(data: impl IntoIterator<Item = u8>) -> String {
    data.into_iter().map(|b| format!("{b:02x}")).collect()
}
fn key_rgb(color: Rgb) -> String {
    format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

/// One System graphic/precision for the complete region. Equal-colour tied
/// slots keep the first index; visibly different ties do not name a slot.
/// Equivalent original Python fallback and picture_scan.cpp scan_styles.
pub(crate) fn sample_style_slots(
    samples: &[StyleSample],
    tables: &SystemTables,
) -> (Option<usize>, StyleMarkers, CustomStyles) {
    let mut selected = None;
    let mut slots = vec![None; samples.len()];
    let mut best_rank = None;
    for (atlas_id, table) in tables.atlases.iter().enumerate() {
        let mut chosen = vec![];
        let (mut covered, mut exact, mut total_error) = (0usize, 0usize, 0i64);
        for sample in samples {
            let coords = sample_pixels(sample).collect::<Vec<_>>();
            assert!(!coords.is_empty(), "f788 style samples are nonempty");
            let mut nearest: Vec<(usize, usize)> = vec![];
            let mut least_error = i64::MAX;
            for (slot, tile) in table.iter().enumerate() {
                let mut error = 0i64;
                let mut n_exact = 0usize;
                let mut valid = true;
                for &((y, x), rgb) in &coords {
                    let delta = tile[(y, x)].map(|c| c as i16);
                    let diff = std::array::from_fn::<_, 3, _>(|i| (delta[i] - rgb[i] as i16).abs());
                    if diff.into_iter().max().unwrap() > 8 {
                        valid = false;
                        break;
                    }
                    n_exact += usize::from(diff == [0, 0, 0]);
                    error += diff.into_iter().map(i64::from).sum::<i64>();
                }
                if !valid || error > least_error {
                    continue;
                }
                if error < least_error {
                    nearest.clear();
                    least_error = error;
                }
                nearest.push((slot, n_exact));
            }
            let Some(&(slot, n_exact)) = nearest.first() else {
                chosen.push(None);
                continue;
            };
            if nearest.iter().skip(1).any(|&(other, _)| {
                coords
                    .iter()
                    .any(|&(p, _)| table[other][p] != table[slot][p])
            }) {
                chosen.push(None);
                continue;
            }
            chosen.push(Some(slot));
            covered += coords.len();
            exact += n_exact;
            total_error += least_error;
        }
        let rank = (covered, exact, -total_error);
        if best_rank.is_none_or(|r| rank > r) {
            selected = Some(atlas_id);
            slots = chosen;
            best_rank = Some(rank);
        }
    }
    let mut markers = StyleMarkers::new();
    let mut custom = CustomStyles::new();
    let mut groups: Vec<(IndexMap<(usize, usize), Rgb>, Vec<(usize, usize)>)> = vec![];
    for (i, sample) in samples.iter().enumerate() {
        let pos = (sample.line, sample.start);
        if let Some(slot) = slots[i] {
            markers.insert(pos, slot.to_string());
            continue;
        }
        // Python dict comprehension retains first coordinate insertion order,
        // but repeated coordinate uses its last observed value.
        let obs: IndexMap<_, _> = sample_pixels(sample).collect();
        assert!(!obs.is_empty(), "f788 style samples are nonempty");
        let colors: HashSet<_> = obs.values().copied().collect();
        if let Some((known, positions)) = groups.iter_mut().find(|(known, _)| {
            known.values().any(|c| colors.contains(c))
                && obs.iter().all(|(p, v)| known.get(p).is_none_or(|k| k == v))
        }) {
            known.extend(obs);
            positions.push(pos);
        } else {
            groups.push((obs, vec![pos]));
        }
    }
    for (pending, run) in groups {
        let mut fill = Vec::with_capacity(16 * 16 * 3);
        // np.argmin returns the first observation on an equal weighted y/x
        // Manhattan distance. The insertion order above is therefore data.
        for y in 0usize..16 {
            for x in 0usize..16 {
                let (_, &value) = pending
                    .iter()
                    .min_by_key(|((py, px), _)| y.abs_diff(*py) * 16 + x.abs_diff(*px))
                    .unwrap();
                fill.extend(value);
            }
        }
        let hex = to_hex(fill);
        let mut key = key_rgb(*pending.first().unwrap().1);
        while custom.get(&key).is_some_and(|old| old != &hex) {
            let color = (u32::from_str_radix(&key[1..], 16).unwrap() + 1) % 0x1000000;
            key = format!("#{color:06X}");
        }
        custom.insert(key.clone(), hex);
        for p in run {
            markers.insert(p, key.clone());
        }
    }
    (selected, markers, custom)
}

/// Source palette state persists across actual lines; inline sprites increment
/// across the whole block and escaped backslash is exactly the old spelling.
pub(crate) fn styled_text(
    lines: &[Line],
    samples: &[StyleSample],
    advances: &[Vec<usize>],
    tables: &SystemTables,
) -> (Vec<String>, Option<usize>, CustomStyles) {
    styled_runs(
        lines.iter().map(|l| l.letters.iter().map(|c| c.variant.ch)),
        samples,
        advances,
        tables,
    )
}

pub(super) fn styled_runs(
    lines: impl IntoIterator<Item = impl Iterator<Item = char>>,
    samples: &[StyleSample],
    advances: &[Vec<usize>],
    tables: &SystemTables,
) -> (Vec<String>, Option<usize>, CustomStyles) {
    let (atlas, styles, custom) = sample_style_slots(samples, tables);
    let mut output = vec![];
    let mut active = "0".to_string();
    let mut sprite = 0usize;
    for (i, line) in lines.into_iter().enumerate() {
        let mut text = String::new();
        let mut start = 0usize;
        for (letter, &step) in line.zip(&advances[i]) {
            if let Some(marker) = styles.get(&(i, start)) {
                if marker != &active {
                    text.push_str(&format!("\\C[{marker}]"));
                    active = marker.clone();
                }
            }
            match letter {
                '\u{fffc}' => {
                    sprite += 1;
                    text.push_str(&format!("⟦{sprite}⟧"));
                }
                '\\' => text.push_str("\\\\"),
                ch => text.push(ch),
            }
            start += step;
        }
        output.push(text);
    }
    (output, atlas, custom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy_picture::types::{Hit, Letter, Shape, Variant};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    fn hash(v: &Value) -> String {
        format!("{:x}", Sha256::digest(serde_json::to_vec(v).unwrap()))
    }
    fn sample(line: usize, start: usize, coords: &[(usize, usize)], colors: &[Rgb]) -> StyleSample {
        StyleSample {
            line,
            start,
            yy: coords.iter().map(|p| p.0).collect(),
            xx: coords.iter().map(|p| p.1).collect(),
            colors: colors.to_vec(),
        }
    }
    fn make_line(text: &str) -> Line {
        Line {
            top: 0,
            size: 12,
            column_end: None,
            column_start: 0,
            strip: false,
            letters: text
                .chars()
                .map(|ch| Letter {
                    hit: Hit {
                        left: 0,
                        right: 5,
                        shape: Arc::new(Shape {
                            height: 12,
                            columns: vec![],
                            variants: vec![],
                            area: 0,
                            anchor: false,
                            clipped: false,
                        }),
                    },
                    variant: Variant {
                        face: 0,
                        ch,
                        bearing: 0,
                        advance: 5,
                        bold: false,
                        cropped_bottom: vec![],
                        missing_column: 0,
                    },
                    dy: 0,
                })
                .collect(),
        }
    }
    fn table(t: usize) -> Vec<Matrix<Rgb>> {
        (0..20)
            .map(|s| {
                Matrix::new(
                    16,
                    16,
                    (0..16)
                        .flat_map(|y| {
                            (0..16).map(move |x| {
                                [
                                    ((17 * s + 5 * t + 3 * y + 7 * x) % 251) as u8,
                                    ((11 * s + 19 * t + 2 * y + 4 * x) % 251) as u8,
                                    ((23 * s + 13 * t + y + 3 * x) % 251) as u8,
                                ]
                            })
                        })
                        .collect(),
                )
                .unwrap()
            })
            .collect()
    }
    #[test]
    fn original_f788_style_samples_native_and_python_oracle() {
        // Frozen hash of 50 ordered outputs from the old Python fallback AND
        // its actual f788 C++ scan_styles library, compiled independently.
        // Includes no atlases, equal-colour ties, distinguishable ties, global
        // atlas ranking, gradient fill, custom key conflicts, sprites and \.
        let mut all = vec![];
        let mut case = |atlases: Vec<Vec<Matrix<Rgb>>>, samples: Vec<StyleSample>| {
            let t = SystemTables {
                atlases,
                windows: vec![],
            };
            let (a, m, c) = sample_style_slots(&samples, &t);
            let (lines, atlas, custom) = styled_text(
                &[make_line("文\\\u{fffc}字"), make_line("確認\u{fffc}")],
                &samples,
                &[vec![4, 2, 3, 4], vec![4, 4, 5]],
                &t,
            );
            assert_eq!((atlas, &custom), (a, &c));
            all.push(json!([
                a,
                m.into_iter()
                    .map(|((i, x), v)| json!([i, x, v]))
                    .collect::<Vec<_>>(),
                c.into_iter()
                    .map(|(k, v)| json!([k, v]))
                    .collect::<Vec<_>>(),
                lines
            ]));
        };
        case(vec![], vec![]);
        case(
            vec![],
            vec![
                sample(0, 0, &[(0, 0), (0, 1)], &[[1, 2, 3], [2, 3, 4]]),
                sample(0, 4, &[(0, 1), (1, 1)], &[[2, 3, 4], [6, 7, 8]]),
                sample(0, 6, &[(0, 0), (1, 1)], &[[1, 2, 3], [8, 9, 10]]),
                sample(
                    1,
                    0,
                    &[(0, 0), (0, 0), (0, 2)],
                    &[[80, 22, 0], [1, 2, 3], [11, 12, 13]],
                ),
                sample(1, 4, &[(15, 15), (0, 2)], &[[15, 17, 19], [11, 12, 13]]),
            ],
        );
        for q in 0usize..48 {
            let mut tables = (0..q % 3 + 1).map(|i| table(q * 2 + i)).collect::<Vec<_>>();
            if q % 3 == 0 {
                tables[0][3] = tables[0][1].clone();
            }
            if q % 5 == 0 {
                tables[0][7][(2, 2)] = [80, 80, 80];
                tables[0][8][(2, 2)] = [82, 80, 80];
            }
            let mut samples = vec![];
            for (j, start) in [0, 4, 6, 9, 0, 4, 8].into_iter().enumerate() {
                let li = usize::from(j >= 4);
                let atlas = (q + j) % tables.len();
                let slot = (j * 7 + q * 3) % 20;
                let coords = (0..(j + q) % 5 + 1)
                    .map(|k| ((q + j * 2 + k * 5) % 16, (j + k * 3 + q * 2) % 16))
                    .collect::<Vec<_>>();
                let colors = coords
                    .iter()
                    .enumerate()
                    .map(|(k, &(y, x))| {
                        let mut color = tables[atlas][slot][((y + 2) % 16, (x + 2) % 16)];
                        if (q + j) % 4 == 1 {
                            color = color.map(|v| {
                                (v as i32 + ((k + j) % 15) as i32 - 7).clamp(0, 255) as u8
                            });
                        }
                        if (q + j) % 6 == 3 {
                            color = [
                                (q * 13 % 255) as u8,
                                (j * 17 % 255) as u8,
                                (k * 47 % 255) as u8,
                            ];
                        }
                        color
                    })
                    .collect::<Vec<_>>();
                samples.push(sample(li, start, &coords, &colors));
            }
            if q % 5 == 0 {
                samples.push(sample(1, 12, &[(0, 0)], &[[81, 80, 80]]));
            }
            case(tables, samples);
        }
        assert_eq!(all.len(), 50);
        assert_eq!(
            hash(&json!(all)),
            "8158c6c9fd9a414a63457dc83127b3864cf2e5d9dd4770f33f395ed16d83e517"
        );
    }
    #[test]
    fn original_f788_glyph_pixels_oracle() {
        let mask = Matrix::new(
            19,
            33,
            (0..33)
                .flat_map(|y| (0..19).map(move |x| (3 * y + 5 * x + y * x) % 11 < 3))
                .collect(),
        )
        .unwrap();
        let mut coords = vec![];
        for line in 0..4 {
            for (start, width) in [(0, 5), (3, 8), (17, 7), (22, 4), (9, 0)] {
                let (y, x) = glyph_pixels(&mask, line, start, width);
                coords.push(json!([y, x]));
            }
        }
        assert_eq!(coords.len(), 20);
        assert_eq!(
            hash(&json!(coords)),
            "f82cdb0e52ae446db61cce01d2b566a8ad63a6d1665ce130910eda4c4f4f372d"
        );
    }
}
