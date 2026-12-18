use super::widths::Widths;
use super::*;
use crate::{
    project::{commit, fold, s},
    storage::{lock_work, object, path_key, save},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

const CSV: [&str; 5] = [
    "源文件名",
    "原文",
    "原始标记",
    "最终尝试结果/原因",
    "修正译文",
];
type Key = (String, String);
type Records = Vec<csv::StringRecord>;
fn fallback(path: &Path) -> Result<Records> {
    if !path.is_file() || path.metadata()?.len() == 0 {
        return Ok(vec![]);
    }
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_path(path)?;
    let header = reader.headers()?;
    ensure!(
        header.len() != 3,
        "检测到旧版三列表 fallback_corrections.csv，当前审阅器只支持新五列表格式。"
    );
    ensure!(header.iter().eq(CSV), "fallback_corrections.csv 表头无效。");
    reader
        .records()
        .map(|row| {
            let row = row?;
            ensure!(row.len() >= 5, "fallback_corrections.csv 列数不足");
            Ok(row)
        })
        .collect()
}
pub struct Entry {
    pub file: String,
    pub key: String,
    pub speaker: String,
    pub marker: String,
    pub limit: Option<u32>,
    pub initial: String,
    pub text: String,
    pub reason: Option<String>,
    pub widths: Vec<u32>,
    slot: u8,
    pending: Option<Value>,
    confirmed: bool,
}
impl Entry {
    pub fn dirty(&self) -> bool {
        self.initial != self.text || self.confirmed
    }
    pub fn overflow(&self) -> usize {
        self.widths
            .iter()
            .filter(|w| **w > self.limit.unwrap_or(u32::MAX))
            .count()
    }
    pub fn maximum(&self) -> u32 {
        self.widths.iter().copied().max().unwrap_or(0)
    }
    pub fn matches(&self, mode: i32, file: &str, speaker: &str, query: &str) -> bool {
        let active = match mode {
            0 => self.reason.is_some() || self.overflow() > 0,
            1 => self.reason.is_some(),
            2 => self.overflow() > 0,
            3 => self.dirty(),
            _ => true,
        };
        active
            && (file.is_empty() || fold(&self.file).contains(file))
            && (speaker.is_empty() || fold(&self.speaker).contains(speaker))
            && (query.is_empty()
                || [
                    &self.key,
                    &self.text,
                    &self.marker,
                    self.reason.as_deref().unwrap_or(""),
                ]
                .iter()
                .any(|v| fold(v).contains(query)))
    }
    pub fn issue(&self) -> &'static str {
        match (self.reason.is_some(), self.overflow() > 0) {
            (true, true) => "回退+超限",
            (true, false) => "回退",
            (false, true) => "超限",
            _ => "候选",
        }
    }
    pub fn status(&self) -> String {
        let mut status = vec![];
        if self.dirty() {
            status.push("已修改")
        }
        if self.reason.is_some() {
            status.push("回退")
        }
        if self.overflow() > 0 {
            status.push(if self.dirty() { "仍超限" } else { "超限" })
        }
        if status.is_empty() {
            "正常".into()
        } else {
            status.join("，")
        }
    }
    fn measure(&self, table: &Widths, text: &str) -> Vec<u32> {
        if self.limit.is_none() {
            return vec![];
        }
        text.split('\n')
            .map(|l| table.measure(l, self.slot))
            .collect()
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    pub pattern: String,
    #[serde(default)]
    pub replacement: String,
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}
fn yes() -> bool {
    true
}
enum Token {
    Text(String),
    Group(usize),
}
struct Pattern {
    re: fancy_regex::Regex,
    replace: Vec<Token>,
}
impl Rule {
    pub fn validate(&self) -> Result<()> {
        self.compile().map(drop)
    }
    fn compile(&self) -> Result<Pattern> {
        ensure!(!self.name.trim().is_empty(), "规则名称不能为空。");
        let mut flags = String::new();
        for flag in &self.flags {
            flags.push(match flag.to_ascii_uppercase().as_str() {
                "IGNORECASE" => 'i',
                "MULTILINE" => 'm',
                "DOTALL" => 's',
                "VERBOSE" => 'x',
                _ => anyhow::bail!("不支持的正则 flag: {flag}"),
            });
        }
        let pattern = if flags.is_empty() {
            self.pattern.clone()
        } else {
            format!("(?{flags}){}", self.pattern)
        };
        let re = fancy_regex::Regex::new(&pattern)
            .with_context(|| format!("规则 {} 的正则无效", self.name))?;
        let mut parts = vec![];
        let mut text = String::new();
        let mut chars = self.replacement.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                text.push(c);
                continue;
            }
            let esc = chars.next().context("替换文本末尾的反斜杠不完整")?;
            let reference = match esc {
                'g' => {
                    ensure!(chars.next() == Some('<'), "缺少分组名");
                    let mut name = String::new();
                    loop {
                        let ch = chars.next().context("缺少分组结束符 >")?;
                        if ch == '>' {
                            break;
                        }
                        name.push(ch);
                    }
                    name.parse::<usize>()
                        .ok()
                        .or_else(|| re.capture_names().position(|v| v == Some(name.as_str())))
                        .context("正则分组不存在")?
                }
                '1'..='9' => {
                    let mut num = esc.to_string();
                    if chars.peek().is_some_and(char::is_ascii_digit) {
                        num.push(chars.next().unwrap());
                    }
                    num.parse()?
                }
                _ => {
                    let literal = match esc {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        '\\' => '\\',
                        'a' => '\x07',
                        'b' => '\x08',
                        'v' => '\x0b',
                        'f' => '\x0c',
                        v if v.is_ascii_alphabetic() => anyhow::bail!("未知的转义符：\\{v}"),
                        v => {
                            text.push('\\');
                            v
                        }
                    };
                    text.push(literal);
                    continue;
                }
            };
            ensure!(reference < re.captures_len(), "正则分组不存在：{reference}");
            if !text.is_empty() {
                parts.push(Token::Text(std::mem::take(&mut text)));
            }
            parts.push(Token::Group(reference));
        }
        if !text.is_empty() {
            parts.push(Token::Text(text));
        }
        Ok(Pattern { re, replace: parts })
    }
}
impl Pattern {
    fn substitute(&self, input: &str) -> Result<(String, usize)> {
        let mut out = String::new();
        let mut last = 0;
        let mut count = 0;
        for cap in self.re.captures_iter(input) {
            let cap = cap?;
            let all = cap.get(0).unwrap();
            out += &input[last..all.start()];
            for part in &self.replace {
                match part {
                    Token::Text(v) => out += v,
                    Token::Group(i) => {
                        if let Some(m) = cap.get(*i) {
                            out += m.as_str()
                        }
                    }
                }
            }
            count += 1;
            last = all.end();
        }
        out += &input[last..];
        Ok((out, count))
    }
}
pub struct Preview {
    pub changes: Vec<(usize, String)>,
    pub report: String,
    pub count: usize,
}
pub struct Book {
    pub path: PathBuf,
    game: Option<PathBuf>,
    csv: Option<PathBuf>,
    table: Widths,
    pub entries: Vec<Entry>,
    pub rules: Vec<Rule>,
    rule_file: PathBuf,
}
fn saved(row: &Value, meta: &Value) -> bool {
    row["status"] == "success"
        && (!s(&row["text"]).trim().is_empty()
            || row["manual"] == true && meta["original_marker"] == "PictureText")
}

// Older runs only recorded per-request errors. A single failed attempt is not
// enough to identify a paused item when several requests were in flight.
fn legacy_pending(path: &Path, summary: &Value, source: &Value, data: &Value) -> Result<Value> {
    use std::io::{BufRead, BufReader};
    let reason = s(&summary["reason"]);
    let expected = reason
        .split_once(" 条文本多次校验未通过")
        .and_then(|(v, _)| v.parse::<usize>().ok());
    let budget = reason.starts_with("同一文本两次耗尽输出预算");
    let log = path.with_file_name("translation_requests.jsonl");
    let mut pending = json!({});
    if (!budget && expected.is_none()) || summary["run_id"].is_null() || !log.is_file() {
        return Ok(pending);
    }
    let mut hits = HashMap::<Key, usize>::new();
    let mut failed = BTreeMap::new();
    for line in BufReader::new(fs::File::open(log)?).split(b'\n') {
        let Ok(row) = serde_json::from_slice::<Value>(&line?) else {
            continue;
        };
        if row["run_id"] != summary["run_id"] {
            continue;
        }
        let file = s(&row["file"]);
        let response = s(&row["response"]);
        let usage = &row["usage"];
        let tokens = usage["completion_tokens"].as_u64().unwrap_or_default();
        let exhausted = budget
            && row["finish_reason"] == "length"
            && response.trim().is_empty()
            && tokens > 0
            && usage["completion_tokens_details"]["reasoning_tokens"]
                .as_u64()
                .unwrap_or_default()
                >= tokens;
        for item in crate::project::list(&row["sources"]) {
            let key = s(&item["original"]);
            if saved(&data[file][key], &source[file][key]) {
                continue;
            }
            let pair = (file.to_owned(), key.to_owned());
            let id = &item["id"];
            let failure = &row["issues"][id.to_string()];
            if failure.is_null() || failure == "" {
                failed.remove(&pair);
                continue;
            }
            if exhausted {
                *hits.entry(pair.clone()).or_default() += 1;
            }
            failed.insert(pair, (id.clone(), failure.clone(), response.to_owned()));
        }
    }
    if budget {
        failed.retain(|pair, _| hits.get(pair).copied().unwrap_or_default() >= 2);
    } else if Some(failed.len()) != expected {
        return Ok(pending);
    }
    for ((file, key), (id, reason, response)) in failed {
        let meta = &source[&file][&key];
        if !meta.is_object() {
            continue;
        }
        let records: Value =
            serde_json::from_str(crate::api::stripped(&response)).unwrap_or_default();
        let mut rows = crate::project::list(&records["translations"])
            .iter()
            .filter(|r| r["id"] == id);
        let mut draft = rows
            .next()
            .and_then(|r| r["text"].as_str())
            .unwrap_or_default()
            .to_owned();
        if rows.next().is_some() || !meta["wolf_codes"].is_null() {
            draft.clear();
        } else {
            let (_, codes) =
                crate::api::protect(meta["text_to_translate"].as_str().unwrap_or(&key));
            for (tag, value) in codes {
                if draft.matches(&tag).count() != 1 {
                    draft.clear();
                    break;
                }
                draft = draft.replace(&tag, &value);
            }
        }
        pending[file][key] = json!({"reason":reason,"draft":draft});
    }
    Ok(pending)
}

impl Book {
    pub fn load(
        root: &Path,
        path: PathBuf,
        game: Option<PathBuf>,
        csv: Option<PathBuf>,
        lang: &str,
    ) -> Result<Self> {
        let mut table = Widths::new(root, &path, game.as_deref(), lang)?;
        let data = object(&path)?;
        let mut failures = HashMap::<Key, String>::new();
        if let Some(f) = &csv {
            for r in fallback(f)? {
                failures
                    .entry((r[0].into(), r[1].into()))
                    .or_insert_with(|| r[3].into());
            }
        }
        let mut queued = BTreeMap::new();
        if path
            .file_name()
            .is_some_and(|v| v == "translation_translated.json")
        {
            let summary =
                object(&path.with_file_name("translation_run_summary.jsonl")).unwrap_or_default();
            let legacy = summary["pending_review"].is_null() && summary["paused"] == true;
            if legacy || map(&summary["pending_review"]).next().is_some() {
                let source = object(
                    &path
                        .parent()
                        .and_then(Path::parent)
                        .context("缺少工程目录")?
                        .join("untranslated/translation.json"),
                )?;
                let recovered;
                let pending = if legacy {
                    recovered = legacy_pending(&path, &summary, &source, &data)?;
                    &recovered
                } else {
                    &summary["pending_review"]
                };
                for (file, group) in map(pending) {
                    for (key, issue) in map(group) {
                        let m = &source[file][key];
                        let old = &data[file][key];
                        if !m.is_object() || saved(old, m) {
                            continue;
                        }
                        let mut meta = json!({"original_marker":m["original_marker"].as_str().unwrap_or("UnknownMarker"),"speaker_id":m["speaker_id"]});
                        for k in [
                            "wolf_codes",
                            "wolf_export_schema",
                            "picture_type",
                            "picture_id",
                        ] {
                            if let Some(v) = m.get(k) {
                                meta[k] = v.clone();
                            }
                        }
                        let draft = s(&issue["draft"]);
                        let draft = if draft.trim().is_empty()
                            || draft.contains("[[C")
                            || draft.contains("[[W")
                        {
                            key.as_str()
                        } else {
                            draft
                        };
                        let pair = (file.clone(), key.clone());
                        failures.insert(pair.clone(), s(&issue["reason"]).into());
                        queued.insert(pair, (meta, draft.to_owned()));
                    }
                }
            }
        }
        let mut entries = vec![];
        let mut chars = HashSet::new();
        let mut add = |name: &str, key: &str, value: &Value, text: &str, pending: bool| {
            let reason = failures.remove(&(name.to_owned(), key.to_owned()));
            let marker = s(&value["original_marker"]);
            if marker != "Message" && reason.is_none() {
                return;
            }
            let limit = (marker == "Message").then(|| table.limit(&value["speaker_id"]));
            if limit.is_some() {
                chars.extend(text.chars());
            }
            entries.push(Entry {
                file: name.into(),
                key: key.into(),
                speaker: s(&value["speaker_id"]).into(),
                marker: marker.into(),
                limit,
                initial: text.into(),
                text: text.into(),
                reason,
                widths: vec![],
                slot: table.slot(name, key),
                pending: pending.then(|| value.clone()),
                confirmed: false,
            });
        };
        let mut count = 0;
        for (file, group) in map(&data) {
            ensure!(group.is_object(), "顶层项 {file} 不是对象");
            for (key, row) in map(group) {
                count += 1;
                if queued.contains_key(&(file.clone(), key.clone())) {
                    continue;
                }
                ensure!(
                    row["text"].is_string()
                        && row.get("speaker_id").is_some()
                        && row.get("original_marker").is_some(),
                    "条目 {file} -> {key} 缺少译文或元数据"
                );
                add(file, key, row, s(&row["text"]), false);
            }
        }
        ensure!(
            count > 0 || !queued.is_empty(),
            "JSON 中没有可识别的翻译条目。"
        );
        for ((file, key), (m, draft)) in &queued {
            add(file, key, m, draft, true);
        }
        table.prepare(&chars.into_iter().collect::<String>())?;
        for e in &mut entries {
            e.widths = e.measure(&table, &e.text);
        }
        let rule_file = path.with_extension("linecheck_rules.json");
        let rules = if rule_file.exists() {
            let d = object(&rule_file)?;
            serde_json::from_value(d["rules"].clone())?
        } else {
            Vec::<Rule>::new()
        };
        Ok(Self {
            path,
            game,
            csv,
            table,
            entries,
            rules,
            rule_file,
        })
    }
    pub fn measure(&mut self, i: usize, v: &str) -> Result<Vec<u32>> {
        if self.entries[i].limit.is_some() {
            self.table.prepare(v)?;
        }
        Ok(self.entries[i].measure(&self.table, v))
    }
    pub fn set(&mut self, i: usize, text: String, confirm_pending: bool) -> Result<()> {
        let widths = self.measure(i, &text)?;
        let row = &mut self.entries[i];
        row.text = text;
        row.widths = widths;
        row.confirmed = row.pending.is_some() && confirm_pending;
        Ok(())
    }
    pub fn preview(&mut self, scope: &[usize]) -> Result<Preview> {
        let patterns = self
            .rules
            .iter()
            .filter(|r| r.enabled)
            .map(Rule::compile)
            .collect::<Result<Vec<_>>>()?;
        ensure!(!patterns.is_empty(), "没有启用中的规则可供预览。");
        ensure!(!scope.is_empty(), "当前规则范围内没有可处理的条目。");
        let (mut count, mut before, mut after, mut lines_before, mut lines_after) = (0, 0, 0, 0, 0);
        let mut changes = vec![];
        for &i in scope {
            let entry = &self.entries[i];
            let mut text = entry.text.clone();
            let mut hits = 0;
            for pattern in &patterns {
                let (v, n) = pattern.substitute(&text)?;
                text = v;
                hits += n;
            }
            let prior = entry.overflow();
            let limit = entry.limit.unwrap_or(u32::MAX);
            let next = if hits == 0 {
                prior
            } else {
                let n = self
                    .measure(i, &text)?
                    .iter()
                    .filter(|w| **w > limit)
                    .count();
                changes.push((i, text));
                n
            };
            count += hits;
            before += usize::from(prior > 0);
            after += usize::from(next > 0);
            lines_before += prior;
            lines_after += next;
        }
        let report=format!("范围 {} 条，命中 {} 条，替换 {count} 次\n超限条目 {before} → {after}，超限行 {lines_before} → {lines_after}",scope.len(),changes.len());
        Ok(Preview {
            changes,
            count,
            report,
        })
    }
    pub fn save_rules(&self) -> Result<()> {
        save(&self.rule_file, &json!({"rules":self.rules}))
    }
    pub fn save(&mut self, target: &Path, integrated: bool) -> Result<String> {
        let dirty = self.entries.iter().filter(|e| e.dirty()).count();
        if dirty == 0 && integrated {
            let remaining = self.entries.iter().filter(|e| e.reason.is_some()).count();
            return Ok(format!("没有需要保存的修改。剩余回退 {remaining} 条。"));
        }
        let _lock = self
            .game
            .as_ref()
            .map(|game| {
                let work = self
                    .path
                    .parent()
                    .and_then(Path::parent)
                    .unwrap_or(Path::new("."));
                lock_work(&path_key(game)?, work)
            })
            .transpose()?;
        let mut latest = object(&self.path)?;
        let mut corrected = HashSet::new();
        for e in self.entries.iter().filter(|e| e.dirty()) {
            ensure!(e.pending.is_none() || !e.text.trim().is_empty(), "译文为空");
            let row = &mut latest[&e.file][&e.key];
            if let Some(m) = &e.pending {
                ensure!(
                    row["status"] != "success",
                    "该暂停条目已在其他窗口保存，请重新读取。"
                );
                if row.is_null() {
                    *row = json!({});
                }
                row.as_object_mut()
                    .context("无效的译文条目")?
                    .extend(m.as_object().unwrap().clone());
            } else {
                ensure!(
                    row["text"] == e.initial,
                    "{} 中的译文已在其他窗口修改，请重新读取。",
                    e.file
                );
            }
            row["text"] = e.text.clone().into();
            if e.reason.is_some() {
                row["status"] = "success".into();
                row["failure_context"] = Value::Null;
                corrected.insert((e.file.clone(), e.key.clone()));
            }
        }
        let mut changes = BTreeMap::new();
        changes.insert(target.to_owned(), serde_json::to_vec_pretty(&latest)?);
        let mut pending: HashSet<_> = self
            .entries
            .iter()
            .filter(|e| e.pending.is_some() && !e.dirty())
            .map(|e| (e.file.clone(), e.key.clone()))
            .collect();
        let mut remaining = 0;
        if integrated {
            if let Some(path) = self.csv.as_ref().filter(|p| p.exists()) {
                let mut writer = csv::WriterBuilder::new()
                    .flexible(true)
                    .quote_style(csv::QuoteStyle::Always)
                    .terminator(csv::Terminator::CRLF)
                    .from_writer(vec![0xef, 0xbb, 0xbf]);
                writer.write_record(CSV)?;
                for r in fallback(path)? {
                    let key = (r[0].to_owned(), r[1].to_owned());
                    if !corrected.contains(&key) {
                        writer.write_record(&r)?;
                        pending.remove(&key);
                        remaining += 1;
                    }
                }
                changes.insert(path.clone(), writer.into_inner()?);
            }
        }
        remaining += pending.len();
        commit(changes)?;
        if integrated {
            for e in &mut self.entries {
                if e.dirty() {
                    e.initial.clone_from(&e.text);
                    e.pending = None;
                    e.reason = None;
                    e.confirmed = false;
                }
            }
        }
        Ok(format!(
            "已保存到 {}；修改 {dirty} 条，修正回退 {} 条，剩余回退 {remaining} 条。",
            target.file_name().unwrap_or_default().to_string_lossy(),
            corrected.len()
        ))
    }
}
