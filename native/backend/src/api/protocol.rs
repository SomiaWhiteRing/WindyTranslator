use super::*;
use serde::Deserialize;

#[derive(Deserialize)]

struct Record {
    id: usize,
    text: Option<String>,
    lines: Option<Vec<String>>,
    #[serde(flatten)]
    _fields: HashMap<String, Value>,
}

// A closed record survives a later truncation. Never repair partial strings.
pub(super) fn records(text: &str, n: usize, lines: bool) -> Vec<Option<String>> {
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^\s*\{\s*"translations"\s*:\s*\["#).unwrap());
    let mut result = vec![None; n];
    let mut seen = HashSet::new();
    let raw = stripped(text);
    let Some(start) = HEADER.find(raw) else {
        return result;
    };
    let mut rest = raw[start.end()..].trim_start();
    while rest.starts_with('{') {
        let mut it =
            serde_json::Deserializer::from_str(rest).into_iter::<&serde_json::value::RawValue>();
        let Some(Ok(v)) = it.next() else { break };
        // Establish the identifier even when its payload has the wrong type.
        // A later invalid occurrence is still a duplicate of a valid row.
        if let Ok(raw) = serde_json::from_str::<Value>(v.get()) {
            if let Some(id) = raw["id"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|i| *i > 0 && *i <= n)
            {
                let duplicate = !seen.insert(id);
                let allowed = if lines { "lines" } else { "text" };
                let forbidden = if lines { "text" } else { "lines" };
                result[id - 1] =
                    if duplicate || raw.get(forbidden).is_some() || raw.get(allowed).is_none() {
                        None
                    } else if let Ok(row) = serde_json::from_str::<Record>(v.get()) {
                        if row.id != id
                            || row._fields.keys().any(|k| {
                                !matches!(
                                    k.as_str(),
                                    "type"
                                        | "speaker"
                                        | "line_count"
                                        | "control_edges"
                                        | "max_width_px"
                                        | "font_size_px"
                                )
                            })
                        {
                            None
                        } else if lines {
                            row.lines
                                .filter(|a| a.iter().all(|l| !l.contains(['\n', '\r'])))
                                .map(|v| v.join("\n"))
                        } else {
                            row.text
                        }
                    } else {
                        None
                    };
            }
        }
        let Some(tail) = rest[it.byte_offset()..].trim_start().strip_prefix(',') else {
            break;
        };
        rest = tail.trim_start();
    }
    result
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[C_*\d+\]\]").unwrap());
static WOLF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[W\d+:[0-9a-fA-F]+\]\]").unwrap());
static KANA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\u3041-\u3096\u309D-\u309F\u30A1-\u30FA\u30FD-\u30FF\u31F0-\u31FF\uFF66-\uFF9D]")
        .unwrap()
});
static META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(?:MARKER|FACE):[^\]]+\]").unwrap());
fn has_kana(text: &str) -> bool {
    static HANDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:[(（*＊≧≦<>＜＞▽△☆★.+ﾟ゜゛][ノﾉ]{2,}[゛ﾞﾟ゜]?|[ノﾉ]{2,}[゛ﾞﾟ゜]?[)）*＊≧≦<>＜＞▽△☆★.+ﾟ゜゛])").unwrap()
    });
    KANA.is_match(&HANDS.replace_all(text, ""))
}
pub(super) fn japanese(language: &str) -> bool {
    let l = language.to_lowercase();
    l.contains('日') || l.starts_with("ja") || l.contains("japanese")
}
static NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\d{1,3}[.:：、)\]]\s*[^\s\d]").unwrap());

pub(super) fn unchanged<'a>(
    file: &str,
    key: &'a str,
    m: &'a Value,
    cfg: &Value,
) -> Option<&'a str> {
    let text = m["text_to_translate"].as_str().unwrap_or(key);
    if m["original_marker"] == "WOLFLogic" {
        return Some(text);
    }
    if !japanese(s(&cfg["source_language"])) {
        return None;
    }
    static FACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[ノヽヾ]*[(（](?:ツ|[・ωдД∀▽△≧≦゜゛´｀`'＊*^＾._;；><＞＜ノＴ￣° 　-]+)[)）][ノヽヾ]*$").unwrap()
    });
    if m["original_marker"] == "Name"
        && matches!(
            file.to_lowercase().replace('\\', "/").as_str(),
            "database/monsters.txt"
                | "database/enemies/enemies.txt"
                | "monsters.txt"
                | "enemies.txt"
        )
        && FACE.is_match(text.trim())
    {
        // Preserve the exact source key of decorative names, not a
        // normalization (e.g. the original half-width face).
        return Some(key);
    }
    (![key, text]
        .iter()
        .any(|t| has_kana(t) || t.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c))))
    .then_some(text)
}

pub(super) struct Encoded {
    pub text: String,
    pub controls: Vec<(String, String)>,
    edges: Vec<Value>,
    wolf: Vec<(String, String)>,
    optional: std::collections::BTreeSet<String>,
}
impl Encoded {
    pub fn new(text: &str, literals: &[String]) -> Self {
        Self::build(text, literals, true)
    }
    pub fn for_row(text: &str, literals: &[String], meta: &Value) -> Self {
        if !meta["wolf_codes"].is_array() {
            return Self::new(text, literals);
        }
        let (short, wolf, optional) = crate::wolf::transport::mask(meta, text);
        if wolf.is_empty() {
            // An authoritative WOLF row can have no protected literals: for example a
            // declaration whose exact comparison references will be synchronized on import.
            // A catalog with no such contract still uses the legacy fail-closed mask.
            return Self::new(
                text,
                if meta["wolf_protected_literals"].is_array() {
                    &[]
                } else {
                    literals
                },
            );
        }
        let mut result = Self::build(&short, &[], false);
        result.wolf = wolf;
        result.optional = optional;
        result
    }
    fn build(text: &str, literals: &[String], protect_legacy_short: bool) -> Self {
        let mut spans = tokens(text);
        if protect_legacy_short {
            spans.extend(WOLF.find_iter(text).map(|m| (m.start(), m.as_str())));
        }
        spans.extend(TAG.find_iter(text).map(|m| (m.start(), m.as_str())));
        for l in literals {
            if !l.is_empty() {
                spans.extend(text.match_indices(l.as_str()))
            }
        }
        spans.sort_by_key(|(i, t)| (*i, std::cmp::Reverse(t.len())));
        let mut prefix = "[[C".to_string();
        while text.contains(&prefix) {
            prefix.push('_')
        }
        let mut groups: Vec<(usize, usize, bool)> = vec![];
        for (i, v) in spans {
            if let Some((_, end, structural)) = groups.last_mut() {
                if i <= *end {
                    *end = (*end).max(i + v.len());
                    *structural |= STRUCT.is_match(v);
                    continue;
                }
            }
            groups.push((i, i + v.len(), STRUCT.is_match(v)));
        }
        let mut out = String::new();
        let mut controls = vec![];
        let mut edges = Vec::<Value>::new();
        let mut pos = 0;
        for (i, end, structural) in groups {
            let tag = format!("{prefix}{}]]", controls.len());
            out.push_str(&text[pos..i]);
            out.push_str(&tag);
            if structural {
                let mut edge = json!({"line":1+text[..i].matches('\n').count()});
                if text[..i].rsplit('\n').next().unwrap().trim().is_empty() {
                    edge["start"] = tag.clone().into()
                }
                if text[end..].split('\n').next().unwrap().trim().is_empty() {
                    edge["end"] = tag.clone().into()
                }
                if map(&edge).count() > 1 {
                    if let Some(existing) = edges.last_mut().filter(|e| e["line"] == edge["line"]) {
                        for (k, v) in map(&edge) {
                            existing[k] = v.clone();
                        }
                    } else {
                        edges.push(edge);
                    }
                }
            }
            controls.push((tag, text[i..end].to_owned()));
            pos = end;
        }
        out.push_str(&text[pos..]);
        Self {
            text: out,
            controls,
            edges,
            wolf: vec![],
            optional: Default::default(),
        }
    }
    pub fn item(&self, id: usize, m: &Value, by_line: bool) -> Value {
        let mut r = json!({"id":id,"type":m["original_marker"],"speaker":m["speaker_id"]});
        if !self.wolf.is_empty() {
            r["preserve_runtime_tags"] =
                json!("保留全部 [[W…]] 运行标记，顺序不可变。只允许省略 optional_tags 所列注音。");
            if !self.optional.is_empty() {
                r["optional_tags"] = json!(self.optional);
            }
        }
        if by_line {
            r["lines"] = json!(self.text.split('\n').collect::<Vec<_>>())
        } else {
            r["text"] = self.text.clone().into()
        }
        if !self.edges.is_empty() {
            r["control_edges"] = json!(self.edges)
        }
        if self.text.contains('\n') {
            r["line_count"] = (1 + self.text.matches('\n').count()).into()
        }
        r
    }
    pub fn restore(&self, raw: &str) -> Result<String> {
        let mut value = raw.replace("\r\n", "\n");
        let nl = self.text.matches('\n').count();
        let count = value.matches('\n').count();
        if count < nl && nl - count <= self.text.len() - self.text.trim_end_matches('\n').len() {
            value.push_str(&"\n".repeat(nl - count))
        }
        ensure!(value.matches('\n').count() == nl, "译文行数与原文不一致");
        let mut output = Vec::new();
        for (src, dst) in self.text.split('\n').zip(value.split('\n')) {
            ensure!(
                TAG.find_iter(src)
                    .map(|m| m.as_str())
                    .eq(TAG.find_iter(dst).map(|m| m.as_str())),
                "控制标记缺失、重复或位置改变"
            );
            ensure!(
                src.trim().is_empty() == dst.trim().is_empty(),
                "译文空行位置不一致"
            );
            let mut line = dst.to_string();
            if src.trim().is_empty() {
                line = src.to_string()
            } else if src.trim_end().ends_with("]]")
                && src.trim_end().len() < src.len()
                && dst.trim_end().ends_with("]]")
            {
                line = dst.trim_end().to_owned() + &src[src.trim_end().len()..];
            }
            output.push(line);
        }
        let mut restored = output.join("\n");
        for (tag, literal) in &self.controls {
            restored = restored.replacen(tag, literal, 1)
        }
        crate::wolf::transport::unmask(&restored, &self.wolf, &self.optional)
    }
}

pub(super) fn quality(source: &str, v: &str, cfg: &Value, literals: &[String]) -> Result<()> {
    ensure!(
        !META.is_match(v) || META.is_match(source),
        "译文混入提示词元数据"
    );
    ensure!(
        !v.lines().any(|l| NUM.is_match(l)) || source.lines().any(|l| NUM.is_match(l)),
        "译文混入编号"
    );
    ensure!(
        !v.chars()
            .any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c) && !source.contains(c)),
        "译文包含未恢复的占位符"
    );
    if !japanese(s(&cfg["target_language"])) {
        let mut visible = v.to_owned();
        for (offset, token) in tokens(v).into_iter().rev() {
            visible.replace_range(offset..offset + token.len(), "");
        }
        for l in literals {
            if source.contains(l) {
                visible = visible.replace(l, "")
            }
        }
        ensure!(!has_kana(&visible), "译文残留日语假名");
    }
    Ok(())
}

/// Only the configured MV/MZ plugin list is inspected; never execute plugins.js.
pub(super) fn profile(game: &Path) -> Vec<String> {
    let mut enabled = vec![];
    let path = if game.join("js/plugins.js").is_file() {
        game.join("js/plugins.js")
    } else {
        game.join("www/js/plugins.js")
    };
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Some(marker) = raw.find("$plugins") {
            if let (Some(a), Some(b)) =
                (raw[marker..].find('[').map(|i| i + marker), raw.rfind(']'))
            {
                if a < b {
                    if let Ok(Value::Array(plugins)) = serde_json::from_str(&raw[a..=b]) {
                        for plugin in plugins {
                            if (plugin["status"] == true
                                || s(&plugin["status"]).eq_ignore_ascii_case("true"))
                                && !s(&plugin["name"]).is_empty()
                            {
                                enabled.push(s(&plugin["name"]).to_owned())
                            }
                        }
                    }
                }
            }
        }
    }
    enabled.sort();
    enabled.dedup();
    enabled
}
pub(super) fn fragments<'a>(
    text: &'a str,
    limit: usize,
    literals: &[String],
) -> Vec<(&'a str, &'a str)> {
    let mut spans: Vec<_> = tokens(text)
        .into_iter()
        .map(|(i, t)| i..i + t.len())
        .collect();
    spans.extend(WOLF.find_iter(text).map(|m| m.range()));
    spans.extend(crate::wolf::transport::tag_ranges(text));
    for l in literals {
        if !l.is_empty() {
            spans.extend(text.match_indices(l).map(|(i, s)| i..i + s.len()))
        }
    }
    let safe = |pos: usize| !spans.iter().any(|r| r.start < pos && pos < r.end);
    let mut parts = vec![];
    let mut start = 0;
    while text[start..].chars().count() > limit {
        let end = start + text[start..].char_indices().nth(limit).unwrap().0;
        let minimum = start
            + text[start..]
                .char_indices()
                .nth(limit / 3)
                .map(|x| x.0)
                .unwrap_or(0);
        // Preserve newline runs as exact separators outside paid translation.
        let newlines = Regex::new(r"\n+").unwrap();
        if let Some(m) = newlines
            .find_iter(&text[start..end])
            .filter(|m| {
                start + m.start() >= minimum && safe(start + m.start()) && safe(start + m.end())
            })
            .last()
        {
            let cut = start + m.start();
            let mut next = start + m.end();
            while text.as_bytes().get(next) == Some(&b'\n') {
                next += 1
            }
            if cut > start && safe(next) {
                parts.push((&text[start..cut], &text[cut..next]));
                start = next;
                continue;
            }
        }
        let mut cut = text[minimum..end]
            .char_indices()
            .filter(|(i, c)| "。！？.!?".contains(*c) && safe(minimum + i + c.len_utf8()))
            .map(|(i, c)| minimum + i + c.len_utf8())
            .last()
            .unwrap_or(end);
        while cut > start && !safe(cut) {
            cut -= text[..cut].chars().next_back().unwrap().len_utf8()
        }
        if cut == start {
            cut = spans
                .iter()
                .filter(|r| r.start <= start && start < r.end)
                .map(|r| r.end)
                .max()
                .unwrap_or(end)
        }
        loop {
            if let Some(c) = text[cut..].chars().next().filter(|c| "」』”’".contains(*c)) {
                cut += c.len_utf8();
                continue;
            }
            if let Some(next) = spans
                .iter()
                .filter(|r| r.start <= cut && cut < r.end)
                .map(|r| r.end)
                .max()
            {
                cut = next;
                continue;
            }
            break;
        }
        parts.push((&text[start..cut], ""));
        start = cut;
    }
    if start < text.len() {
        parts.push((&text[start..], ""))
    }
    parts
}
fn before_trailing_controls(text: &str) -> usize {
    let mut end = text.trim_end().len();
    for (i, t) in tokens(text).into_iter().rev() {
        if i + t.len() != end || !STRUCT.is_match(t) {
            break;
        }
        end = i;
    }
    if end == text.trim_end().len() {
        text.len()
    } else {
        end
    }
}
pub(super) fn repair_quotes(source: &str, text: &str) -> String {
    let mut v = text.to_owned();
    for q in ['「', '」', '『', '』'] {
        if !source.contains(q) {
            v = v.replace(q, "")
        }
    }
    for (a, b) in [("“『", "『"), ("“「", "「"), ("』”", "』"), ("」”", "」")] {
        v = v.replace(a, b)
    }
    let mut lines = v.split('\n').map(str::to_owned).collect::<Vec<_>>();
    for (a, b) in [('「', '」'), ('『', '』')] {
        let count = |t: &str, c: char| t.matches(c).count() as i64;
        let unclosed = (count(source, a) - count(source, b)).max(0);
        let mut missing = count(&v, a) - count(&v, b) - unclosed;
        if missing <= 0 {
            continue;
        }
        let mut opened = 0;
        for (sl, tl) in source.split('\n').zip(&mut lines) {
            opened += count(tl, a) - count(tl, b);
            let n = missing.min(opened).min(count(sl, b) - count(tl, b));
            if n > 0 {
                let pos = before_trailing_controls(tl);
                tl.insert_str(pos, &b.to_string().repeat(n as usize));
                opened -= n;
                missing -= n;
                if missing == 0 {
                    break;
                }
            }
        }
    }
    let mut result = lines.join("\n");
    if !source.contains("『“") && !source.contains("”』") {
        static DOUBLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)『“(.*?)”』").unwrap());
        result = DOUBLE.replace_all(&result, "『$1』").into_owned();
    }
    result
}
pub(super) fn clean(source: &str, text: &str, quotes: bool) -> String {
    let mut v = text.to_owned();
    if !META.is_match(source) {
        static PREFIX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(?:\s*\[(?:MARKER|FACE):[^\]]+\]\s*)+").unwrap());
        static NUMBER_PREFIX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\s*\d{1,3}[.:：、)\]]\s*").unwrap());
        let numbered = source.lines().any(|line| {
            NUMBER_PREFIX.find(line).is_some_and(|m| {
                line[m.end()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_numeric())
            })
        });
        v = v
            .split('\n')
            .map(|l| {
                let first = PREFIX.replace_all(l, "");
                let clean = if !numbered {
                    NUMBER_PREFIX
                        .find(&first)
                        .and_then(|m| {
                            let rest = &first[m.end()..];
                            // Do not cut a decimal/version or any genuinely numbered
                            // input. This is the old echo cleanup, not a line deletion.
                            if rest.chars().next().is_some_and(|c| !c.is_numeric()) {
                                Some(rest.to_owned())
                            } else {
                                None
                            }
                        })
                        .unwrap_or_else(|| first.into_owned())
                } else {
                    first.into_owned()
                };
                PREFIX.replace_all(&clean, "").into_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if quotes {
        v = repair_quotes(source, &v)
    }
    let n = v.split('\n').count();
    source
        .split('\n')
        .zip(v.split('\n'))
        .enumerate()
        .map(|(i, (src, dst))| {
            if src.trim().is_empty() {
                return src.to_owned();
            }
            let mut line = dst.to_owned();
            let width = |s: &str| s.chars().take_while(|c| *c == '　').count();
            let missing = width(src).saturating_sub(width(&line));
            if missing > 0 {
                line = "　".repeat(missing) + &line
            }
            if i > 0 && !src.starts_with(' ') {
                line = line.trim_start_matches(' ').to_owned()
            }
            if i + 1 < n && !src.ends_with(' ') {
                line = line.trim_end_matches(' ').to_owned()
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub(super) fn quoted_terms(source: &str, target: &str) -> Vec<(String, String)> {
    static QUOTES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[「『“]([^「」『』“”\n]{1,80})[」』”]"#).unwrap());
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[ァ-ヶー・]{2,24}$").unwrap());
    static TARGET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w ·・-]{1,40}$").unwrap());
    let mut terms = vec![];
    for (a, b) in source.split('\n').zip(target.split('\n')) {
        let aa = QUOTES
            .captures_iter(a)
            .map(|c| c.get(1).unwrap().as_str())
            .collect::<Vec<_>>();
        let bb = QUOTES
            .captures_iter(b)
            .map(|c| c.get(1).unwrap().as_str())
            .collect::<Vec<_>>();
        if aa.len() != bb.len() {
            continue;
        }
        for (source, target) in aa.into_iter().zip(bb) {
            let target = target.trim_end_matches(['。', '！', '？', '!', '?', '…', '.']);
            if NAME.is_match(source) && TARGET.is_match(target) && !has_kana(target) {
                terms.push((source.into(), target.into()))
            }
        }
    }
    terms
}
pub(super) fn article_term_issue(
    source: &str,
    target: &str,
    terms: &[(String, String)],
) -> Result<()> {
    let katakana = |c: char| ('ァ'..='ヶ').contains(&c) || "ー・".contains(c);
    for (a, b) in terms {
        if source.match_indices(a).any(|(i, v)| {
            !source[..i].chars().next_back().is_some_and(katakana)
                && !source[i + v.len()..].chars().next().is_some_and(katakana)
        }) {
            ensure!(
                target.contains(b),
                "本篇前文的 {a} 译为 {b}，请维持称呼一致"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    #[test]
    fn closed_records_reject_bad_duplicate_and_mixed_modes() {
        let raw = r#"{"translations":[{"id":1,"text":"甲"},{"id":1,"text":3},{"id":2,"text":"乙"},{"id":3,"text":"丙","lines":["丁"]},{"id":4,"text":"#;
        assert_eq!(
            records(raw, 4, false),
            vec![None, Some("乙".into()), None, None]
        );
        assert_eq!(
            records(
                r#"{"translations":[{"id":1,"text":"甲","lines":["乙"]}]}"#,
                1,
                true
            ),
            vec![None]
        );
    }
    #[test]
    fn quote_repair_only_on_complete_item_and_named_terms() {
        assert_eq!(repair_quotes("開始", "「开始」"), "开始");
        assert_eq!(repair_quotes("「開始", "「开始"), "「开始");
        assert_eq!(repair_quotes("「開始」\\!", "「开始\\!"), "「开始」\\!");
        let terms = quoted_terms("「ルク」", "「路克」");
        assert_eq!(terms, vec![("ルク".into(), "路克".into())]);
        assert!(article_term_issue("ルクが来た", "卢克来了", &terms).is_err());
        assert!(article_term_issue("ベルクが来た", "贝尔克来了", &terms).is_ok());
        let parts = fragments("1234\n\n5678", 6, &[]);
        assert_eq!(parts, vec![("1234", "\n\n"), ("5678", "")]);
    }
    #[test]
    fn grouped_controls_no_kana_false_positive() {
        let source = r"\F[日本語]\AA[立ち絵]始める\!";
        let encoded = Encoded::new(source, &[]);
        assert_eq!(encoded.controls.len(), 2);
        let result = encoded.restore("[[C0]]开始[[C1]]").unwrap();
        assert_eq!(result, r"\F[日本語]\AA[立ち絵]开始\!");
        quality(source, &result, &json!({"target_language":"简体中文"}), &[]).unwrap();
        assert!(encoded.restore("[[C0]]开始[[C0]][[C1]]").is_err());
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(fixture.path().join("js")).unwrap();
        std::fs::write(fixture.path().join("js/plugins.js"),r#"var $plugins=[{"name":"LL_StandingPictureBattle","status":true},{"name":"LL_StandingPicture","status":false}];"#).unwrap();
        assert_eq!(profile(fixture.path()), vec!["LL_StandingPictureBattle"]);
    }
}

#[cfg(test)]
mod wolf_requests {
    use super::*;
    #[test]
    fn adjacent_plain_control_and_optional_wolf_ruby_take_distinct_paths() {
        let a = "{{WINDY_WOLF_0_11111111}}";
        let b = "{{WINDY_WOLF_1_22222222}}";
        let source = format!(r"\!\C[2]{a}鍵{b}ひらけ");
        let meta = json!({"wolf_codes":["JSON:x:[1]"],"wolf_transports":[{"version":2,"encoded":source,"tokens":[[a,"<C>",0,true,"alignment"],[b,"",0,false,"ruby"]]}],"wolf_protected_literals":["ひらけ"]});
        let enc = Encoded::for_row(&source, &[], &meta);
        assert_eq!(enc.wolf.len(), 3);
        assert_eq!(enc.controls.len(), 1);
        let optional = enc.optional.first().unwrap();
        let changed = enc.text.replace(optional, "").replace('鍵', "钥");
        let restored = enc.restore(&changed).unwrap();
        assert!(restored.starts_with(r"\!\C[2]"));
        assert!(restored.contains("ひらけ"));
        super::super::validate(&meta, &source, &restored).unwrap();
        for bad in [
            changed.replace(&enc.wolf[0].0, ""),
            changed.replace(&enc.controls[0].0, ""),
            format!("{changed}{optional}{optional}"),
        ] {
            assert!(enc.restore(&bad).is_err());
        }
    }
}
