//! Runtime-referenced UTF-8 sidecars. Keep the original byte layout outside the edited cells.
use super::*;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;
static ASSET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[/\\])[^\r\n]+\.(?:png|jpe?g|bmp|gif|webp|ogg|mp3|wav|mid|midi|txt|csv|md|dat|mps|sav)$").unwrap()
});
pub(super) fn resource(s: &str) -> bool {
    s.lines().map(str::trim).any(|x| {
        ASSET.is_match(x)
            || ["Picture/", "contents/", "sound/"]
                .iter()
                .any(|s| x.starts_with(s))
    })
}
pub(super) fn asian(c: char) -> bool {
    matches!(c,'\u{3040}'..='\u{30ff}'|'\u{3400}'..='\u{9fff}'|'\u{ff66}'..='\u{ff9f}'|'\u{f900}'..='\u{faff}')
}
pub(super) fn references<'a>(v: &'a Value, refs: &mut Vec<&'a str>) {
    match v {
        Value::String(v) => refs.push(v),
        Value::Array(v) => {
            for x in v {
                references(x, refs)
            }
        }
        Value::Object(v) => {
            for x in v.values() {
                references(x, refs)
            }
        }
        _ => {}
    }
}
fn lines(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut at, mut i, mut out) = (0, 0, vec![]);
    while i < b.len() {
        if b[i] != b'\n' && b[i] != b'\r' {
            i += 1;
            continue;
        }
        if b[i] == b'\r' && b.get(i + 1) == Some(&b'\n') {
            i += 1
        }
        i += 1;
        out.push(&s[at..i]);
        at = i;
    }
    if at < b.len() {
        out.push(&s[at..])
    }
    out
}
static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*#{1,2}\s+(.+?)\s*$").unwrap());
static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*●[0-9]+\s*$").unwrap());
static IDENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_-]*$").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_-]*").unwrap());
fn split_prefix(s: &str) -> (&str, &str) {
    let v = s.trim_start_matches([' ', '\t', '　']);
    let i = s.len() - v.len() + usize::from(v.starts_with([':', ';', '~']));
    s.split_at(i)
}
fn emit_txt(
    file: &str,
    ls: &[&str],
    start: usize,
    end: usize,
    scene: bool,
    out: &mut Vec<Entry>,
) -> Result<()> {
    let visible = |l: &str| {
        let t = l.trim_start();
        !t.trim().is_empty()
            && if scene {
                !t.starts_with(['#', '>', '%', '<', '@'])
                    && !t.starts_with("---")
                    && !split_prefix(l).1.trim().is_empty()
            } else {
                !t.starts_with(['<', '@'])
            }
    };
    let mut i = start;
    while i < end {
        if !visible(ls[i]) {
            i += 1;
            continue;
        }
        let first = i;
        while i < end && visible(ls[i]) {
            i += 1
        }
        let mut m = json!({"file":file,"kind":"txt","marker":"WOLFText","start":first,"end":i});
        let value = if scene {
            let p = ls[first..i]
                .iter()
                .map(|l| split_prefix(l))
                .collect::<Vec<_>>();
            m["line_prefixes"] = json!(p.iter().map(|x| x.0).collect::<Vec<_>>());
            p.iter().map(|x| x.1).collect()
        } else {
            ls[first..i].concat()
        };
        add(out, m, &value, false)?;
    }
    Ok(())
}
fn txt(file: &str, text: &str, scene_ids: &BTreeSet<String>) -> Result<Vec<Entry>> {
    let ls = lines(text);
    let mut out = vec![];
    let (mut start, mut labels, mut blocks) = (None, BTreeSet::new(), vec![]);
    for (i, l) in ls.iter().enumerate() {
        let t = l.trim();
        if t == "---" {
            start = None;
            labels.clear()
        } else if let Some(m) = LABEL.captures(t) {
            start.get_or_insert(i + 1);
            if IDENT.is_match(&m[1]) {
                labels.insert(fold(&m[1]));
            }
        } else if t.starts_with("---END_SCENE---") {
            if let Some(s) = start.take() {
                blocks.push((s, i, std::mem::take(&mut labels)));
            }
        }
    }
    let all = blocks
        .iter()
        .flat_map(|b| b.2.iter().cloned())
        .collect::<BTreeSet<_>>();
    let mut reachable = all
        .intersection(scene_ids)
        .cloned()
        .collect::<BTreeSet<_>>();
    loop {
        let mut add = BTreeSet::new();
        for (s, e, n) in &blocks {
            if !n.is_disjoint(&reachable) {
                for l in ls[*s..*e]
                    .iter()
                    .filter(|l| l.trim_start().starts_with('%'))
                {
                    for w in WORD.find_iter(l) {
                        let v = fold(w.as_str());
                        if all.contains(&v) {
                            add.insert(v);
                        }
                    }
                }
            }
        }
        let n = reachable.len();
        reachable.extend(add);
        if n == reachable.len() {
            break;
        }
    }
    for (s, e, n) in blocks {
        if if reachable.is_empty() {
            !n.is_empty()
                || ls[s..e].iter().any(|l| {
                    l.trim_start()
                        .starts_with(['@', '%', ':', ';', '~', '「', '《'])
                })
        } else {
            !n.is_disjoint(&reachable)
        } {
            emit_txt(file, &ls, s, e, true, &mut out)?;
        }
    }
    if !out.is_empty() {
        return Ok(out);
    }
    for (i, l) in ls.iter().enumerate() {
        if BULLET.is_match(l) {
            let e = (i + 1..ls.len())
                .find(|j| ls[*j].trim() == "●" || BULLET.is_match(ls[*j]))
                .unwrap_or(ls.len());
            emit_txt(file, &ls, i + 1, e, true, &mut out)?;
        }
    }
    if !out.is_empty() {
        return Ok(out);
    }
    if ls
        .iter()
        .any(|l| l.trim_start().starts_with(['@', '●', '■', '[']) || l.trim() == "---")
    {
        return Ok(out);
    }
    emit_txt(file, &ls, 0, ls.len(), false, &mut out)?;
    Ok(out)
}
/// Span parser for the four dialects accepted by the old Sniffer. Edits preserve quoting,
/// separators, CRLF, BOM and untouched records byte-for-byte (including multiline cells).
struct Cell<'a> {
    start: usize,
    end: usize,
    value: std::borrow::Cow<'a, str>,
    quoted: bool,
}
fn csv_cells(s: &str, d: u8) -> Result<Vec<Vec<Cell<'_>>>> {
    use std::borrow::Cow;
    let b = s.as_bytes();
    let (mut rows, mut row, mut i) = (vec![], vec![], 0);
    if b.is_empty() {
        return Ok(rows);
    }
    loop {
        let start = i;
        let quoted = b.get(i) == Some(&b'"');
        let value = if quoted {
            i += 1;
            let body = i;
            loop {
                while b.get(i).is_some_and(|c| *c != b'"') {
                    i += 1
                }
                ensure!(i < b.len(), "CSV 引号未闭合");
                if b.get(i + 1) != Some(&b'"') {
                    break;
                }
                i += 2
            }
            let raw = &s[body..i];
            i += 1;
            ensure!(
                i == b.len() || [d, b'\r', b'\n'].contains(&b[i]),
                "CSV 引号边界不明"
            );
            if raw.contains("\"\"") {
                Cow::Owned(raw.replace("\"\"", "\""))
            } else {
                Cow::Borrowed(raw)
            }
        } else {
            while i < b.len() && ![d, b'\r', b'\n'].contains(&b[i]) {
                i += 1
            }
            Cow::Borrowed(&s[start..i])
        };
        row.push(Cell {
            start,
            end: i,
            value,
            quoted,
        });
        if i == b.len() {
            rows.push(row);
            break;
        }
        if b[i] == d {
            i += 1;
            continue;
        }
        if b[i] == b'\r' && b.get(i + 1) == Some(&b'\n') {
            i += 1
        }
        i += 1;
        rows.push(std::mem::take(&mut row));
        if i == b.len() {
            break;
        }
    }
    Ok(rows)
}
fn dialect(s: &str) -> u8 {
    use std::collections::BTreeMap;
    [b',', b'\t', b';', b'|']
        .into_iter()
        .enumerate()
        .max_by_key(|(order, d)| {
            let Ok(rows) = csv_cells(s, *d) else {
                return (false, 0, 0, usize::MAX - *order);
            };
            let mut counts = BTreeMap::new();
            for row in rows.iter().filter(|r| r.len() > 1) {
                *counts.entry(row.len()).or_insert(0usize) += 1;
            }
            let common = counts.values().max().copied().unwrap_or(0);
            (
                common > 0,
                common,
                counts
                    .iter()
                    .filter(|(_, v)| **v == common)
                    .map(|(k, _)| *k)
                    .max()
                    .unwrap_or(0),
                usize::MAX - *order,
            )
        })
        .map(|x| x.1)
        .unwrap_or(b',')
}
pub(super) fn discover(
    data: &Path,
    docs: &Docs,
    scene: &BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<Entry>>> {
    let mut refs = vec![];
    for v in docs.values() {
        references(v, &mut refs)
    }
    let refs = refs
        .into_iter()
        .map(|s| fold(&s.replace('\\', "/")))
        .collect::<Vec<_>>();
    let mut files = vec![];
    walk(data, &mut files)?;
    let mut result = BTreeMap::new();
    for f in files {
        let rel = rel(&f, data)?;
        let ext = f
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !matches!(ext.as_str(), "txt" | "csv" | "md") {
            continue;
        }
        let key = fold(&rel);
        let parent = key.rsplit_once('/').map(|(p, _)| format!("{p}/"));
        if !refs
            .iter()
            .any(|s| s.contains(&key) || parent.as_ref().is_some_and(|p| s.contains(p)))
        {
            continue;
        }
        let bytes = fs::read(&f)?;
        let Ok(text) = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        else {
            continue;
        };
        let mut out = vec![];
        if ext == "csv" {
            let Ok(rows) = csv_cells(text, dialect(text)) else {
                continue;
            };
            for (i, row) in rows.iter().enumerate() {
                for (j, cell) in row.iter().enumerate() {
                    if cell.value.chars().any(asian) {
                        add(
                            &mut out,
                            json!({"file":rel,"kind":"csv","marker":"WOLFText","row":i,"column":j}),
                            &cell.value,
                            false,
                        )?;
                    }
                }
            }
        } else {
            out = txt(&rel, text, scene)?;
        }
        if !out.is_empty() {
            result.insert(rel, out);
        }
    }
    Ok(result)
}
fn prefixes(text: &str, m: &Value) -> Result<String> {
    let Some(p) = m["line_prefixes"].as_array() else {
        return Ok(text.to_owned());
    };
    let ls = lines(text);
    ensure!(ls.len() == p.len(), "WOLF 场景行数变化");
    let mut out = String::new();
    for (l, v) in ls.iter().zip(p) {
        out += v.as_str().context("WOLF 无效的行前缀")?;
        out += l;
    }
    Ok(out)
}
pub(super) fn changed(file: &Path, rows: &[Change]) -> Result<Vec<u8>> {
    let bytes = fs::read(file)?;
    let bom = bytes.starts_with(b"\xef\xbb\xbf");
    let content = std::str::from_utf8(&bytes[if bom { 3 } else { 0 }..])?;
    let ls = lines(content);
    let mut offsets = vec![0];
    for l in &ls {
        offsets.push(offsets.last().unwrap() + l.len());
    }
    let d = dialect(content);
    let csv = if rows.first().is_some_and(|x| x.meta["kind"] == "csv") {
        csv_cells(content, d)?
    } else {
        vec![]
    };
    let mut edits = vec![];
    for c in rows {
        let m = &c.meta;
        let idx = |k: &str| {
            m[k].as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .context("WOLF 资源位置无效")
        };
        if m["kind"] == "txt" {
            let (start, end) = (idx("start")?, idx("end")?);
            ensure!(start < end && end <= ls.len(), "WOLF TXT 位置不存在");
            ensure!(
                ls[start..end].concat() == prefixes(&c.source, m)?,
                "WOLF TXT 原文已变"
            );
            edits.push((offsets[start], offsets[end], prefixes(&c.target, m)?));
        } else {
            let cell = csv
                .get(idx("row")?)
                .and_then(|r| r.get(idx("column").ok()?))
                .context("WOLF CSV 位置不存在")?;
            ensure!(*cell.value == c.source, "WOLF CSV 原文已变");
            let q = cell.quoted || c.target.contains([d as char, '\r', '\n', '"']);
            let text = if q {
                format!("\"{}\"", c.target.replace('"', "\"\""))
            } else {
                c.target.clone()
            };
            edits.push((cell.start, cell.end, text));
        }
    }
    edits.sort_by_key(|x| x.0);
    let mut out = Vec::new();
    if bom {
        out.extend_from_slice(b"\xef\xbb\xbf")
    }
    let mut i = 0;
    for (s, e, t) in edits {
        ensure!(s >= i, "WOLF 资源位置重叠");
        out.extend_from_slice(&content.as_bytes()[i..s]);
        out.extend_from_slice(t.as_bytes());
        i = e;
    }
    out.extend_from_slice(&content.as_bytes()[i..]);
    Ok(out)
}
