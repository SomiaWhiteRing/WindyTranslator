//! Direct transcription of f788 core/engines/picture/joining.py.
//! These functions propose the original reading; they do not decide whether
//! a native source can safely be overwritten.
use super::types::{Hit, Letter, Line, Matrix, Rows, Shape, Variant};
use indexmap::IndexMap;
use regex::Regex;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use unicode_general_category::{get_general_category, GeneralCategory};
use unicode_normalization::UnicodeNormalization;

pub(crate) const UNKNOWN: char = '\u{fffd}';
static BUTTON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\[［][^\[\]［］]+[\]］]").unwrap());
static ENUMERATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-ZＡ-Ｚ0-9０-９][.．、)）]").unwrap());

type Marks = IndexMap<(usize, bool), Vec<(i32, i32)>>;
type Values = IndexMap<(usize, i32, Vec<u8>), Vec<(i32, i32)>>;

fn decimal(c: char) -> bool {
    get_general_category(c) == GeneralCategory::DecimalNumber
}
fn alpha(c: char) -> bool {
    matches!(
        get_general_category(c),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
    )
}
fn alnum(c: char) -> bool {
    alpha(c) || c.is_numeric()
}
fn space_char(c: char) -> bool {
    c.is_whitespace() || ('\u{001c}'..='\u{001f}').contains(&c)
}
fn has_end(line: &Line) -> bool {
    line.column_end.is_some_and(|v| v != 0)
}
fn variant(face: u8, ch: char, bearing: i32, advance: i32) -> Variant {
    Variant {
        face,
        ch,
        bearing,
        advance,
        bold: false,
        cropped_bottom: vec![],
        missing_column: 0,
    }
}
fn letter(hit: Hit, variant: Variant) -> Letter {
    Letter {
        hit,
        variant,
        dy: 0,
    }
}
fn line(top: i32, size: usize, letters: Vec<Letter>) -> Line {
    Line {
        top,
        size,
        letters,
        column_end: None,
        column_start: 0,
        strip: false,
    }
}
fn text(letters: &[Letter]) -> String {
    letters.iter().map(|c| c.variant.ch).collect()
}
fn rows_uniform(a: &Matrix<u8>) -> bool {
    (0..a.height).all(|y| a.row(y).windows(2).all(|w| w[0] == w[1]))
}
fn varied(a: &Matrix<u8>) -> bool {
    a.data
        .first()
        .is_some_and(|p| a.data.iter().any(|c| c != p))
}
fn band(pixels: &Matrix<u8>, top: i32, bottom: i32) -> Matrix<u8> {
    pixels.crop([0, top, pixels.width as i32, bottom])
}
fn unique<T: Eq + std::hash::Hash + Copy>(data: &[T]) -> HashSet<T> {
    data.iter().copied().collect()
}
fn columns(mask: &Matrix<bool>) -> Vec<u8> {
    (0..mask.width)
        .flat_map(|x| {
            (0..mask.height)
                .fold(0u16, |m, y| m | (u16::from(mask[(y, x)]) << y))
                .to_le_bytes()
        })
        .collect()
}
fn _disjoint(hits: &[Hit]) -> Vec<Hit> {
    let mut candidates: Vec<_> = hits.iter().collect();
    candidates.sort_by(|a, b| {
        (a.right, a.left, &a.shape.columns).cmp(&(b.right, b.left, &b.shape.columns))
    });
    let mut costs = vec![0u64];
    let mut back = vec![];
    for (i, h) in candidates.iter().enumerate() {
        let j = candidates[..i].partition_point(|p| p.right <= h.left);
        let value = costs[j] + (h.shape.area as u64).pow(2) + 15 * u64::from(h.shape.anchor);
        back.push((value > *costs.last().unwrap()).then_some(j));
        costs.push(value.max(*costs.last().unwrap()));
    }
    let mut row = vec![];
    let mut i = back.len();
    while i > 0 {
        i -= 1;
        if let Some(j) = back[i] {
            row.push(candidates[i].clone());
            i = j;
        }
    }
    row.reverse();
    row
}

fn _variants(part: &[Hit]) -> Vec<Letter> {
    if part.is_empty() {
        return vec![];
    }
    // dict comprehensions preserve the first insertion order of equal keys;
    // min(key=cost) keeps the first tied candidate in that exact order.
    let mut costs: IndexMap<Variant, i64> = part[0]
        .shape
        .variants
        .iter()
        .cloned()
        .map(|v| (v, 0))
        .collect();
    let mut trace: Vec<IndexMap<Variant, (i64, Variant)>> = vec![];
    for pair in part.windows(2) {
        let (prev, hit) = (&pair[0], &pair[1]);
        let mut step = IndexMap::new();
        for v in &hit.shape.variants {
            let d = i64::from(hit.left - v.bearing - prev.left);
            let (p, c) = costs
                .iter()
                .min_by_key(|(p, c)| {
                    **c + (d + i64::from(p.bearing - p.advance)).abs().min(6)
                        + 2 * i64::from(p.face != v.face)
                        + 4 * i64::from(p.bold != v.bold)
                })
                .unwrap();
            let cost = *c
                + (d + i64::from(p.bearing - p.advance)).abs().min(6)
                + 2 * i64::from(p.face != v.face)
                + 4 * i64::from(p.bold != v.bold);
            step.insert(v.clone(), (cost, p.clone()));
        }
        costs = step
            .iter()
            .map(|(v, (cost, _))| (v.clone(), *cost))
            .collect();
        trace.push(step);
    }
    let mut path = vec![costs.iter().min_by_key(|(_, c)| **c).unwrap().0.clone()];
    for step in trace.iter().rev() {
        path.push(step.get(path.last().unwrap()).unwrap().1.clone());
    }
    let mut letters: Vec<_> = part
        .iter()
        .cloned()
        .zip(path.into_iter().rev())
        .map(|(h, v)| letter(h, v))
        .collect();
    // f788's post-DP literal readings only choose from the same source shape
    // and do not switch the measured face or advance with the spelling.
    let source: Vec<_> = letters.iter().map(|c| c.variant.ch).collect();
    for (i, l) in letters.iter_mut().enumerate() {
        let c = l.variant.ch;
        if !"０OＯ‖｡､х".contains(c) && !('Α'..='Я').contains(&c) && !('Ａ'..='ｚ').contains(&c)
        {
            continue;
        }
        let choices: HashSet<_> = l.hit.shape.variants.iter().map(|v| v.ch).collect();
        let before = i.checked_sub(1).map(|j| source[j]);
        let after = source.get(i + 1).copied();
        let neighbors = before.into_iter().chain(after).collect::<Vec<_>>();
        let prefer: Vec<char> = if "０OＯΟО".contains(c) {
            if before.is_some_and(decimal)
                || after.is_some_and(decimal)
                || before.is_some_and(|v| "+＋-－".contains(v))
            {
                "０0".chars().collect()
            } else if before.is_some_and(|v| v.is_ascii() && alpha(v))
                && after.is_some_and(|v| v.is_ascii() && alpha(v))
            {
                "OＯ".chars().collect()
            } else {
                vec![if "ΟО".contains(c) { 'Ｏ' } else { c }]
            }
        } else if ('Ａ'..='ｚ').contains(&c) && neighbors.iter().any(|v| v.is_ascii() && alpha(*v))
        {
            c.to_string().nfkc().collect()
        } else if c == 'х' && after.is_some_and(decimal) {
            vec!['×']
        } else if ('А'..='Я').contains(&c)
            && choices.iter().any(|v| decimal(*v))
            && !neighbors.iter().any(|v| ('А'..='Я').contains(v))
        {
            let mut a: Vec<_> = choices.iter().copied().filter(|v| decimal(*v)).collect();
            a.sort();
            a
        } else if c == '‖' {
            vec!['Ⅱ']
        } else if "｡､".contains(c) {
            c.to_string().nfkc().collect()
        } else {
            let mut a: Vec<_> = choices
                .iter()
                .copied()
                .filter(|v| ('Ａ'..='Ｚ').contains(v) || ('A'..='Z').contains(v))
                .collect();
            a.sort_by(|a, b| b.cmp(a));
            a
        };
        if let Some(alias) = prefer.into_iter().find(|c| choices.contains(c)) {
            l.variant.ch = alias;
        }
    }
    letters
}

pub(crate) fn spacer(x: i32, width: i32, face: u8, size: usize, ch: char) -> Letter {
    let v = variant(face, ch, 0, width);
    letter(
        Hit {
            left: x,
            right: x,
            shape: Arc::new(Shape {
                height: size,
                columns: vec![],
                variants: vec![v.clone()],
                area: 0,
                anchor: false,
                clipped: false,
            }),
        },
        v,
    )
}
fn _observed(x: i32, mask: &Matrix<bool>, v: Variant) -> Letter {
    let s = Shape {
        height: mask.height,
        columns: columns(mask),
        variants: vec![v.clone()],
        area: mask.data.iter().filter(|&&b| b).count(),
        anchor: false,
        clipped: false,
    };
    letter(
        Hit {
            left: x,
            right: x + mask.width as i32,
            shape: Arc::new(s),
        },
        v,
    )
}
fn _slot(top: i32, size: usize, letters: Vec<Letter>) -> Line {
    let start = letters[0].origin();
    let end = letters.last().unwrap().end();
    Line {
        column_start: start,
        column_end: Some(end),
        ..line(top, size, letters)
    }
}

fn _counter_labels(
    parts: &[Vec<Hit>],
    top: i32,
    size: usize,
    pixels: &Matrix<u8>,
) -> Option<Vec<Line>> {
    static PERCENT_RUN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[\d%％]*[一-鿿]?[\d%％]*\z").unwrap());
    static BRACKET_VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[A-Za-z/＋+％%]*[＋+％%]】\z").unwrap());
    if parts.len() < 2
        || !(parts.last()?.len() == 1
            || parts
                .last()?
                .last()?
                .shape
                .variants
                .iter()
                .any(|v| "%％】".contains(v.ch)))
    {
        return None;
    }
    let runs: Vec<_> = parts.iter().map(|p| _variants(p)).collect();
    let words: Vec<_> = runs.iter().map(|p| text(p)).collect();
    let last = words.last()?;
    let groups = if last.ends_with(['%', '％']) && words.iter().all(|w| PERCENT_RUN.is_match(w)) {
        runs.iter()
            .flatten()
            .filter(|c| c.hit.shape.anchor)
            .map(|c| vec![c.clone()])
            .collect()
    } else if words.len() == 2 && matches!(words[1].as_str(), "%" | "％") {
        vec![runs[0].clone()]
    } else if words.len() % 2 == 0
        && last.chars().count() == 1
        && last.chars().all(|c| ('一'..='鿿').contains(&c))
        && words.iter().skip(1).step_by(2).all(|u| u == last)
    {
        for (w, p) in words.iter().step_by(2).zip(runs.chunks_exact(2)) {
            if w == "×" {
                continue;
            }
            let (start, end) = (p[0].last()?.end(), p[1][0].origin());
            if end - start < size as i32
                || !rows_uniform(&pixels.crop([start, top, end, top + size as i32]))
            {
                return None;
            }
            if !(w.starts_with('【') && w.ends_with('】'))
                && (i64::from(end - start) * 2 > 3 * size as i64
                    || words.len() == 2 && w.chars().count() == 1)
            {
                return None;
            }
        }
        runs.clone()
    } else if words[0].chars().filter(|&c| c == '【').count() == 1
        && !words[0].starts_with('【')
        && BRACKET_VALUE.is_match(&words[1..].concat())
    {
        let cut = words[0].chars().position(|c| c == '【')?;
        vec![runs[0][..cut].to_vec(), runs[0][cut + 1..].to_vec()]
    } else {
        return None;
    };
    Some(
        groups
            .into_iter()
            .filter(|p| p.iter().any(|c| c.hit.shape.anchor))
            .map(|p| _slot(top, size, p))
            .collect(),
    )
}

fn _parts(top: i32, height: usize, hits: &[Hit], rows: &Rows, marks: &mut Marks) -> Vec<Vec<Hit>> {
    let other: Vec<_> = [top - 1, top + 1]
        .iter()
        .flat_map(|&y| rows.get(&(y, height)).into_iter().flatten())
        .filter(|h| h.shape.anchor)
        .collect();
    let mut parts = vec![vec![]];
    for hit in _disjoint(hits) {
        if !hit.shape.anchor
            && other
                .iter()
                .any(|a| a.left <= hit.left && a.right >= hit.right)
        {
            continue;
        }
        let ch = hit.shape.variants[0].ch;
        if "○×х".contains(ch) {
            marks
                .entry((height, ch == '○'))
                .or_default()
                .push((hit.left, top));
        }
        if let Some(prev) = parts.last().unwrap().last() {
            let prev: &Hit = prev;
            if hit.left - prev.right > 1 {
                let gap = hit
                    .shape
                    .variants
                    .iter()
                    .flat_map(|v| {
                        prev.shape.variants.iter().map(move |p| {
                            (hit.left - v.bearing - (prev.left - p.bearing + p.advance)).abs()
                        })
                    })
                    .min()
                    .unwrap();
                if gap > height as i32 / 2 {
                    parts.push(vec![]);
                }
            }
        }
        parts.last_mut().unwrap().push(hit);
    }
    if parts[0].is_empty() {
        return vec![];
    }
    if parts.len() > 1 && !parts[0].iter().any(|h| h.shape.anchor) {
        let head = _variants(&parts[0]);
        if text(&head).starts_with("\\>") {
            let body = _variants(&parts[1]);
            let last = head.last().unwrap();
            let gap = body[0].origin() - last.end();
            if 0 < gap && gap <= height as i32 && body.iter().any(|c| c.hit.shape.anchor) {
                let mark = if gap == height as i32 && "「『".contains(last.variant.ch) {
                    '\u{fffc}'
                } else {
                    '　'
                };
                let cell = spacer(last.end(), gap, last.variant.face, height, mark);
                let mut p = parts.remove(0);
                p.push(cell.hit);
                p.extend(parts.remove(0));
                parts.insert(0, p);
            }
        }
    }
    parts
}

fn _column_label(mut l: Line, values: &Values, marks: &Marks) -> Line {
    static PRICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d+[^\d\s]?\z").unwrap());
    let last = l.letters.last().unwrap();
    if let Some(column) = values
        .get(&(
            l.size,
            l.bounds().unwrap()[2],
            last.hit.shape.columns.clone(),
        ))
        .filter(|v| v.len() >= 2)
    {
        let starts: HashSet<_> = column.iter().map(|&(_, start)| start).collect();
        let min = *starts.iter().min().unwrap();
        let txt: Vec<_> = l.text().chars().collect();
        for (j, c) in l.letters.iter().enumerate().skip(1) {
            let prev = &l.letters[j - 1];
            let suffix: String = txt[j..].iter().collect();
            if c.hit.left <= prev.hit.right || !PRICE.is_match(&suffix) {
                continue;
            }
            let spaced =
                c.origin() > prev.end() || c.origin() == min && c.hit.left > prev.hit.right + 1;
            if spaced
                && l.letters[j..]
                    .iter()
                    .any(|d| decimal(d.variant.ch) && starts.contains(&d.origin()))
            {
                l.column_end = Some(c.origin().max(prev.hit.right + 1));
                l.letters.truncate(j);
                return l;
            }
        }
    }
    for (first, symbols) in [(true, "○"), (false, "×х")] {
        let c = if first {
            &l.letters[0]
        } else {
            l.letters.last().unwrap()
        };
        if symbols.contains(c.variant.ch)
            && l.letters.len() > 1
            && marks.get(&(l.size, first)).is_some_and(|m| {
                m.iter().any(|&(x, y)| {
                    c.hit.left.abs_diff(x) <= 1 && l.top.abs_diff(y) >= l.size as u32
                })
            })
        {
            if first {
                l.column_start = c.end().min(l.letters[1].hit.left);
                l.letters.remove(0);
            } else {
                l.column_end = Some(c.hit.left);
                l.letters.pop();
            }
        }
    }
    l
}

fn _stepped(mut ordered: Vec<Line>) -> Vec<Line> {
    ordered.sort_by_key(|v| v.bounds().unwrap()[0]);
    let mut shifted: Vec<Line> = vec![];
    let mut yielded = vec![];
    'next: for l in ordered {
        if has_end(&l) {
            yielded.push(l);
            continue;
        }
        for prev in &mut shifted {
            let top = prev.top.min(l.top);
            let a = prev.bounds().unwrap();
            let b = l.bounds().unwrap();
            if prev.size != l.size
                || l.column_start != 0
                || has_end(prev)
                || (prev.top + prev.letters.last().unwrap().dy - l.top).abs() != 1
                || a[3].max(b[3]) - top > l.size as i32 + 2
            {
                continue;
            }
            let common = l.letters.iter().filter(|c| c.hit.right <= a[2]).count();
            let inc = &l.letters[common..];
            if inc.is_empty() {
                continue;
            }
            if common > 0
                && prev.letters[prev.letters.len().saturating_sub(common)..]
                    .iter()
                    .zip(&l.letters)
                    .any(|(a, b)| {
                        (a.hit.left, a.hit.right) != (b.hit.left, b.hit.right) || a.hit.shape.anchor
                    })
            {
                continue;
            }
            let gap = inc[0].hit.left - a[2];
            let last = prev.letters.last().unwrap();
            if 0 <= gap
                && gap <= l.size as i32 / 2
                && (common != 0
                    || (inc[0].origin() - last.end()).abs() <= 1
                    || prev
                        .letters
                        .iter()
                        .chain(inc.iter())
                        .all(|c| c.variant.bold))
            {
                let mut v = prev.letters.clone();
                for c in &mut v {
                    c.dy += prev.top - top;
                }
                v.extend(inc.iter().cloned().map(|mut c| {
                    c.dy += l.top - top;
                    c
                }));
                prev.top = top;
                prev.letters = v;
                continue 'next;
            }
        }
        shifted.push(l);
    }
    yielded.extend(shifted);
    yielded
}

#[cfg(test)]
mod oracle_tests {
    use super::*;
    use serde_json::{json, Value};
    fn decode_hit(v: &Value) -> Hit {
        Hit {
            left: v["left"].as_i64().unwrap() as i32,
            right: v["right"].as_i64().unwrap() as i32,
            shape: Arc::new(serde_json::from_value(v["shape"].clone()).unwrap()),
        }
    }
    fn hit(h: &Hit) -> Value {
        json!({"left":h.left,"right":h.right,"shape":&*h.shape})
    }
    fn glyph(c: &Letter) -> Value {
        json!({"hit":hit(&c.hit),"variant":&c.variant,"dy":c.dy})
    }
    fn value(l: &Line) -> Value {
        json!({"top":l.top,"size":l.size,"letters":l.letters.iter().map(glyph).collect::<Vec<_>>(),"column_end":l.column_end,"column_start":l.column_start,"strip":l.strip,"box":l.bounds(),"text":l.text()})
    }
    fn decode_line(v: &Value) -> Line {
        Line {
            top: v["top"].as_i64().unwrap() as i32,
            size: v["size"].as_u64().unwrap() as usize,
            letters: v["letters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| Letter {
                    hit: decode_hit(&c["hit"]),
                    variant: serde_json::from_value(c["variant"].clone()).unwrap(),
                    dy: c["dy"].as_i64().unwrap() as i32,
                })
                .collect(),
            column_end: v["column_end"].as_i64().map(|n| n as i32),
            column_start: v["column_start"].as_i64().unwrap() as i32,
            strip: v["strip"].as_bool().unwrap(),
        }
    }
    fn pairs(v: &Value) -> Vec<(i32, i32)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_i64().unwrap() as i32, p[1].as_i64().unwrap() as i32))
            .collect()
    }
    fn decode_marks(v: &Value) -> Marks {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    (a[0].as_u64().unwrap() as usize, a[1].as_bool().unwrap()),
                    pairs(&a[2]),
                )
            })
            .collect()
    }
    fn decode_values(v: &Value) -> Values {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    (
                        a[0].as_u64().unwrap() as usize,
                        a[1].as_i64().unwrap() as i32,
                        serde_json::from_value(a[2].clone()).unwrap(),
                    ),
                    pairs(&a[3]),
                )
            })
            .collect()
    }
    fn inputs(row: &Value) -> Vec<Hit> {
        row["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(decode_hit)
            .collect()
    }
    fn indexed(v: &Value) -> Matrix<u8> {
        let rows = v.as_array().unwrap();
        let width = rows.first().unwrap().as_array().unwrap().len();
        Matrix::new(
            width,
            rows.len(),
            rows.iter()
                .flat_map(|row| {
                    row.as_array()
                        .unwrap()
                        .iter()
                        .map(|i| i.as_u64().unwrap() as u8)
                })
                .collect(),
        )
        .unwrap()
    }
    fn source_records() -> Vec<Value> {
        let name = std::env::var_os("WINDY_LEGACY_J1_ORACLE")
            .expect("private actual frozen Python joining oracle path");
        serde_json::from_reader::<_, Value>(std::fs::File::open(name).unwrap()).unwrap()["records"]
            .as_array()
            .unwrap()
            .clone()
    }
    #[test]
    #[ignore = "requires the private actual frozen Python natural/physical-hit oracle"]
    fn f788_actual_source_disjoint_variants_parts_and_counters_equal_the_python_oracle() {
        let records = source_records();
        let mut count = 0;
        let mut hits = 0;
        let mut indexed_sources = 0;
        let mut old_natural = 0;
        for rec in records {
            let mut map = Rows::new();
            for source in rec["rows"].as_array().unwrap() {
                let top = source["top"].as_i64().unwrap() as i32;
                let size = source["size"].as_u64().unwrap() as usize;
                map.insert((top, size), inputs(source));
            }
            let p = rec.get("pixels").map(indexed);
            if p.is_some() {
                indexed_sources += 1;
            }
            if rec["kind"] == "legacy_natural_original_crop_misaki" {
                old_natural += 1;
            }
            let mut marks = Marks::new();
            for source in rec["rows"].as_array().unwrap() {
                let k = (
                    source["top"].as_i64().unwrap() as i32,
                    source["size"].as_u64().unwrap() as usize,
                );
                let h = &map[&k];
                count += 1;
                hits += h.len();
                let info = || format!("{} {} row {k:?}", rec["kind"], rec["source_id"]);
                assert_eq!(
                    json!(_disjoint(h).iter().map(hit).collect::<Vec<_>>()),
                    source["disjoint"],
                    "disjoint {}",
                    info()
                );
                let parts = _parts(k.0, k.1, h, &map, &mut marks);
                assert_eq!(
                    json!(parts
                        .iter()
                        .map(|p| p.iter().map(hit).collect::<Vec<_>>())
                        .collect::<Vec<_>>()),
                    source["parts"],
                    "parts {}",
                    info()
                );
                let reads = parts
                    .iter()
                    .map(|a| _variants(a).iter().map(glyph).collect::<Vec<_>>())
                    .collect::<Vec<_>>();
                assert_eq!(json!(reads), source["variants"], "variants {}", info());
                if let Some(p) = p.as_ref() {
                    let counters = _counter_labels(&parts, k.0, k.1, p)
                        .map(|l| l.iter().map(value).collect::<Vec<_>>());
                    assert_eq!(
                        json!(counters),
                        source["counter"],
                        "counter labels {}",
                        info()
                    );
                }
            }
            assert_eq!(
                json!(marks
                    .iter()
                    .map(|(&(h, b), v)| json!([h, b, v]))
                    .collect::<Vec<_>>()),
                rec["marks"],
                "marks {}",
                rec["source_id"]
            );
        }
        assert!(old_natural >= 3 && indexed_sources >= 3 && count >= 500 && hits >= 10000);
        eprintln!(
            "actual source rows {count}, hits {hits}, native indexed inputs {indexed_sources}, independent legacy native crop reads {old_natural}"
        );
    }
    #[test]
    #[ignore = "requires the private actual original source Python trace"]
    fn f788_actual_column_label_and_stepped_match_the_original_called_functions() {
        let mut columns = 0;
        let mut steps = 0;
        for rec in source_records() {
            if let Some(calls) = rec.get("column_calls").and_then(Value::as_array) {
                for c in calls {
                    let input = decode_line(&c["input"]);
                    let values = decode_values(&c["values"]);
                    let marks = decode_marks(&c["marks"]);
                    assert_eq!(
                        value(&_column_label(input, &values, &marks)),
                        c["output"],
                        "column_label {}",
                        rec["source_id"]
                    );
                    columns += 1;
                }
            }
            if let Some(calls) = rec.get("step_calls").and_then(Value::as_array) {
                for c in calls {
                    let input = c["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(decode_line)
                        .collect();
                    assert_eq!(
                        json!(_stepped(input).iter().map(value).collect::<Vec<_>>()),
                        c["output"],
                        "stepped {}",
                        rec["source_id"]
                    );
                    steps += 1;
                }
            }
        }
        assert!(columns >= 3 && steps >= 3);
        eprintln!("actual old calls: column_label {columns}, stepped {steps}");
    }
}
