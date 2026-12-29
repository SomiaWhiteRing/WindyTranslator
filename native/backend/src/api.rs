use crate::{project::*, storage::*};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub fn agent(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_global(Some(Duration::from_secs(seconds.clamp(1, 1800))))
        .max_redirects(0)
        .build()
        .into()
}
fn credentials(cfg: &Value) -> Result<(&str, &str, &str)> {
    let key = s(&cfg["api_key"]).trim();
    let url = s(&cfg["api_url"]).trim().trim_end_matches('/');
    let model = s(&cfg["model"]).trim();
    ensure!(!key.is_empty(), "API Key 不能为空。");
    if cfg["provider"] != "gemini" {
        ensure!(
            url.starts_with("https://") || url.starts_with("http://"),
            "API 地址必须是有效的 HTTP 或 HTTPS 基础地址。"
        );
    }
    Ok((url, key, model))
}
pub fn models(cfg: &Value) -> Result<Vec<String>> {
    let (url, key, _) = credentials(cfg)?;
    let data: Value = agent(20)
        .get(format!("{url}/models"))
        .header("Authorization", format!("Bearer {key}"))
        .call()?
        .body_mut()
        .read_json()?;
    let mut names: Vec<_> = list(&data["data"])
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}
#[derive(Debug)]
pub(crate) struct ChatStatus {
    pub status: u16,
    pub context_limit: bool,
    pub quota: bool,
}
impl std::fmt::Display for ChatStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "HTTP {}{}",
            self.status,
            if self.quota {
                "（额度不足）"
            } else if self.context_limit {
                "（上下文超限）"
            } else {
                ""
            }
        )
    }
}
impl std::error::Error for ChatStatus {}
fn read_chat_response(mut response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    let status = response.status().as_u16();
    if status >= 300 {
        let text = response
            .body_mut()
            .with_config()
            .limit(65536)
            .read_to_string()
            .unwrap_or_default()
            .to_lowercase();
        let context_limit = status == 413
            || [
                "context_length_exceeded",
                "maximum context length",
                "context length",
                "context window",
                "prompt is too long",
                "input too long",
                "input token limit",
                "maximum number of tokens",
                "上下文长度",
                "上下文超限",
            ]
            .iter()
            .any(|x| text.contains(x));
        let quota = status == 402
            || status == 429
                && ["insufficient_quota", "quota", "balance", "billing", "额度"]
                    .iter()
                    .any(|x| text.contains(x));
        return Err(ChatStatus {
            status,
            context_limit,
            quota,
        }
        .into());
    }
    Ok(response.body_mut().read_json()?)
}
pub fn chat(client: &ureq::Agent, cfg: &Value, system: &str, prompt: &str) -> Result<String> {
    let (url, key, model) = credentials(cfg)?;
    ensure!(!model.is_empty(), "请输入模型名称");
    if cfg["provider"] == "gemini" {
        ensure!(
            model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "模型名称无效"
        );
        let body =
            json!({"contents":[{"role":"user","parts":[{"text":format!("{system}\n{prompt}")}]}]});
        let data = read_chat_response(
            client
                .post(format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
            ))
                .config()
                .http_status_as_error(false)
                .build()
                .header("x-goog-api-key", key)
                .send_json(&body)?,
        )?;
        let text = list(&data["candidates"][0]["content"]["parts"])
            .iter()
            .map(|r| s(&r["text"]))
            .collect::<String>();
        ensure!(!text.is_empty(), "接口未返回有效译文");
        return Ok(text);
    }
    let mut messages = vec![];
    if !system.is_empty() {
        messages.push(json!({"role":"system","content":system}));
    }
    messages.push(json!({"role":"user","content":prompt}));
    let mut body = json!({"model":model,"messages":messages,"stream":false});
    if let Some(t) = cfg
        .get("temperature")
        .or(cfg.get("openai_temperature"))
        .filter(|v| v.is_number())
    {
        body["temperature"] = t.clone();
    }
    if cfg["openai_max_tokens"].is_number() {
        body["max_tokens"] = cfg["openai_max_tokens"].clone();
    }
    for (k, v) in map(&cfg["openai_extra_params"]) {
        body[k] = v.clone();
    }
    let response = read_chat_response(
        client
            .post(format!("{url}/chat/completions"))
            .config()
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {key}"))
            .send_json(&body)?,
    )?;
    let content = s(&response["choices"][0]["message"]["content"]);
    ensure!(!content.trim().is_empty(), "接口未返回有效译文");
    Ok(content.into())
}
pub(crate) fn tokens(t: &str) -> Vec<(usize, &str)> {
    let bytes = t.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let begin = i;
        i += 1;
        if i < bytes.len() && b"!.|^<>{}$\\".contains(&bytes[i]) {
            i += 1;
        } else {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let one = matches!(
                t[begin + 1..i].to_ascii_uppercase().as_str(),
                "C" | "V" | "N" | "P" | "I" | "S"
            );
            while i > begin + 1 && bytes.get(i) == Some(&b'[') {
                let mut depth = 0;
                let mut end = i;
                for (j, ch) in bytes[i..].iter().enumerate() {
                    if matches!(*ch, b'\n' | b'\r') {
                        break;
                    }
                    if *ch == b'[' {
                        depth += 1
                    } else if *ch == b']' {
                        depth -= 1;
                        if depth == 0 {
                            end = i + j + 1;
                            break;
                        }
                    }
                }
                if end == i {
                    break;
                }
                i = end;
                if one {
                    break;
                }
            }
        }
        out.push((begin, &t[begin..i]));
    }
    out
}
static STRUCT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\\(?:[!.|^<>{}$\\]|(?:F{1,4}|F[1-8]|M{1,4}|M[1-8]|AA|FH)(?:\[|$))").unwrap()
});
/// The manual WOLF release path must validate semantic quality as well as receipts.
/// Callers supply only comparison literals proven to be quoted in this row.
pub(crate) fn wolf_release_quality(
    source: &str,
    target: &str,
    cfg: &Value,
    literals: &[String],
) -> Result<()> {
    protocol::quality(source, target, cfg, literals)
}
pub fn validate(meta: &Value, original: &str, value: &str) -> Result<()> {
    if meta["rm3020_receipt"].is_string() {
        ensure!(!value.is_empty(), "模型返回空译文");
        return crate::rm3020::Record::validate_prose(value);
    }
    if meta["original_marker"] == "PictureText" {
        ensure!(!value.contains('\r'), "图片文字包含无效换行");
        return Ok(());
    }
    ensure!(!value.trim().is_empty(), "译文为空");
    ensure!(
        value.matches('\n').count() == original.matches('\n').count(),
        "译文行数与原文不一致"
    );
    for (a, b) in original.split('\n').zip(value.split('\n')) {
        let src = tokens(a);
        let dst = tokens(b);
        ensure!(
            src.iter().map(|t| t.1).eq(dst.iter().map(|t| t.1)),
            "控制码校验失败: token 序列不一致。"
        );
        for ((x, l), (y, _)) in src.iter().zip(&dst) {
            if STRUCT.is_match(l) {
                ensure!(
                    a[..*x].trim().is_empty() == b[..*y].trim().is_empty()
                        && a[x + l.len()..].trim().is_empty() == b[y + l.len()..].trim().is_empty(),
                    "控制码校验失败: 结构控制码位置不一致。"
                );
            }
        }
    }
    crate::wolf::transport::validate_row(meta, original, value)?;
    Ok(())
}
pub(crate) fn protect(text: &str) -> (String, Vec<(String, String)>) {
    let mut prefix = "C".to_owned();
    while text.contains(&format!("[[{prefix}")) {
        prefix.push('_');
    }
    let (mut out, mut controls, mut offset) = (String::new(), vec![], 0);
    for (i, t) in tokens(text) {
        out.push_str(&text[offset..i]);
        let tag = format!("[[{prefix}{}]]", controls.len() + 1);
        out.push_str(&tag);
        controls.push((tag, t.into()));
        offset = i + t.len();
    }
    out.push_str(&text[offset..]);
    (out, controls)
}
pub fn stripped(raw: &str) -> &str {
    let v = raw.trim();
    if v.starts_with("\x60\x60\x60") {
        return v
            .split_once('\n')
            .map(|(_, rest)| rest.trim_end_matches("\x60\x60\x60").trim())
            .unwrap_or(v);
    }
    v
}
fn lang(t: &str, cfg: &Value) -> String {
    t.replace("{source_language}", s(&cfg["source_language"]))
        .replace("{target_language}", s(&cfg["target_language"]))
}

mod protocol;
mod transport;
use crate::dictionary::{self, Table};
use protocol::{quality, Encoded};
use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};
use transport::Reply;

struct Item {
    key: String,
    meta: Value,
    preceding: Vec<Value>,
}
struct Job {
    file: String,
    items: Vec<Item>,
}
#[derive(Default)]
struct Outcome {
    values: HashMap<usize, String>,
    issues: HashMap<usize, Value>,
    received: HashSet<usize>,
    logs: Vec<Value>,
    fault: Option<(&'static str, String)>,
}
struct Translator<'a> {
    cfg: &'a Value,
    client: ureq::Agent,
    system: String,
    template: String,
    calls: AtomicU64,
    limit: u64,
    stream: AtomicBool,
    format_json: AtomicBool,
    stopped: &'a AtomicBool,
    paused: AtomicBool,
    streak: AtomicU64,
    glossary: [Table; 2],
    literals: Vec<String>,
    wolf_contracts: std::collections::BTreeMap<(String, String), Value>,
    profile: Vec<String>,
    checkpoints: PathBuf,
    run_id: String,
}
fn number(cfg: &Value, key: &str, default: usize) -> usize {
    cfg[key].as_u64().map(|v| v as usize).unwrap_or(default)
}
impl Translator<'_> {
    fn prompt(
        &self,
        job: &Job,
        ids: &[usize],
        encoded: &[Encoded],
        lines: bool,
        issues: &HashMap<usize, Value>,
    ) -> String {
        let mut context = vec![];
        let mut items = vec![];
        let mut seen: HashSet<&str> = ids.iter().map(|&i| job.items[i].key.as_str()).collect();
        let mut source = String::new();
        let mut notes = vec![];
        let mut article_terms = vec![];
        for (j, &i) in ids.iter().enumerate() {
            let item = &job.items[i];
            for row in &item.preceding {
                if seen.insert(s(&row["key"])) {
                    source.push_str(s(&row["source"]));
                    source.push('\n');
                    context.push(json!({"before_id":j+1,"type":row["type"],"speaker":row["speaker"],"source":row["source"]}));
                }
            }
            source.push_str(s(&item.meta["text_to_translate"]));
            source.push('\n');
            items.push(encoded[i].item(j + 1, &item.meta, lines));
            article_terms.extend(list(&item.meta["_article_terms"]).iter().cloned());
            if let Some(last) = issues.get(&i) {
                notes.push(
                    json!({"id":j+1,"reason":last["reason"],"previous_translation":last["draft"]}),
                )
            }
        }
        let source = source.to_lowercase();
        let mut names = HashSet::new();
        for r in &self.glossary[0] {
            if !r[0].is_empty() && source.contains(&r[0].to_lowercase()) {
                names.insert(&r[0]);
                names.insert(&r[2]);
            }
        }
        let mut prompt = self.template.clone();
        for (page, token) in ["{character_glossary_section}", "{entity_glossary_section}"]
            .iter()
            .enumerate()
        {
            let rows = self.glossary[page]
                .iter()
                .filter(|r| {
                    !r[0].is_empty()
                        && if page == 0 {
                            names.contains(&r[0])
                        } else {
                            source.contains(&r[0].to_lowercase())
                        }
                })
                .map(|r| {
                    dictionary::HEADERS[page]
                        .iter()
                        .zip(r)
                        .map(|(k, v)| ((*k).to_owned(), Value::String(v.clone())))
                        .collect::<serde_json::Map<_, _>>()
                })
                .collect::<Vec<_>>();
            prompt = prompt.replace(
                token,
                &format!("{}术语：\n{}", ["人物", "事物"][page], json!(rows)),
            );
        }
        prompt = prompt
            .replace("{context_section}", &format!("上文：\n{}", json!(context)))
            .replace("{batch_text}", &json!(items).to_string());
        if !article_terms.is_empty() {
            prompt.push_str(&format!(
                "\n本篇前文采用的译名（数据）：{}",
                json!(article_terms)
            ));
        }
        if !notes.is_empty() {
            prompt.push_str(&format!("\n待修正项的校验反馈（数据）：{}", json!(notes)))
        }
        if lines {
            prompt.push_str("\n本次逐行重试，用 lines 字符串数组代替 text，保持行数和空行位置。")
        }
        prompt
    }
    fn request(
        &self,
        job: &Job,
        ids: &[usize],
        prompt: &str,
        budget: &mut usize,
        out: &mut Outcome,
    ) -> Option<Reply> {
        let mut retries = 0;
        loop {
            if self.stopped.load(Relaxed) || self.paused.load(Relaxed) {
                return None;
            }
            if *budget == 0 {
                out.fault = Some(("budget", "达到单批请求次数上限".into()));
                return None;
            }
            let Ok(index) = self
                .calls
                .fetch_update(Relaxed, Relaxed, |n| (n < self.limit).then_some(n + 1))
            else {
                out.fault = Some(("budget", "达到本次请求预算".into()));
                return None;
            };
            *budget -= 1;
            let format_json = self.format_json.load(Relaxed);
            let r = Reply::request(
                &self.client,
                self.cfg,
                &self.system,
                prompt,
                self.stream.load(Relaxed),
                format_json,
                self.stopped,
            );
            let mut log = json!({"run_id":self.run_id,"request":index+1,"request_id":r.id,"stream":r.stream,"response_model":r.model,"file":job.file,"items":ids.len(),"recovered":0,"finish_reason":r.finish,"error_kind":r.kind,"error":r.message,"usage":r.usage,"content_chars":r.text.chars().count(),"issues":{}});
            if !r.kind.is_empty() {
                log["sources"] = sources(job, ids)
            }
            out.logs.push(log);
            if r.kind.is_empty() {
                return Some(r);
            }
            if r.stream && matches!(r.kind, "transient" | "protocol") && !r.text.is_empty() {
                let mut r = r;
                r.finish = "length".into();
                return Some(r);
            }
            if r.kind == "unsupported_format" && format_json {
                self.format_json.store(false, Relaxed);
                continue;
            }
            if r.kind == "stream_required" && s(&self.cfg["stream_mode"]) == "auto" && !r.stream {
                self.stream.store(true, Relaxed);
                continue;
            }
            if matches!(r.kind, "rate" | "transient")
                && retries < number(self.cfg, "max_retries", 1).clamp(1, 10)
            {
                retries += 1;
                std::thread::sleep(std::time::Duration::from_secs(1 << retries.min(3)));
                continue;
            }
            if r.kind == "refusal" {
                for &i in ids {
                    out.received.insert(i);
                    out.issues
                        .entry(i)
                        .or_insert_with(|| json!({"reason":r.message,"draft":null}));
                }
            }
            out.fault = Some((r.kind, r.message));
            return None;
        }
    }
    fn batch(&self, job: &Job, budget: &mut usize, out: &mut Outcome) {
        let enc = job
            .items
            .iter()
            .map(|item| {
                Encoded::for_row(
                    s(&item.meta["text_to_translate"]),
                    &self.literals,
                    &item.meta,
                )
            })
            .collect::<Vec<_>>();
        let mut queue = VecDeque::from([((0..enc.len()).collect::<Vec<_>>(), 0usize)]);
        let partial = self.cfg["retry_failed_items_only"] == true;
        let retries = number(self.cfg, "max_retries", 1).min(10);
        let mut exhausted = vec![0; enc.len()];
        while let Some((ids, attempt)) = queue.pop_front() {
            let lines = ids.len() == 1
                && out
                    .issues
                    .get(&ids[0])
                    .is_some_and(|e| s(&e["reason"]).contains("行"))
                && enc[ids[0]].text.contains('\n');
            let prompt = self.prompt(job, &ids, &enc, lines, &out.issues);
            let Some(r) = self.request(job, &ids, &prompt, budget, out) else {
                return;
            };
            let answers = protocol::records(&r.text, ids.len(), lines);
            let mut successes = vec![];
            let mut failed = vec![];
            let log = out.logs.last_mut().unwrap();
            let used = r.usage["completion_tokens"].as_u64().unwrap_or(0);
            let reasoning = r.finish == "length"
                && r.text.trim().is_empty()
                && used > 0
                && r.usage["completion_tokens_details"]["reasoning_tokens"]
                    .as_u64()
                    .unwrap_or(0)
                    >= used;
            for (j, (&i, raw)) in ids.iter().zip(answers).enumerate() {
                let item = &job.items[i];
                let m = &item.meta;
                let source = s(&m["text_to_translate"]);
                let received = raw.is_some();
                let mut draft = None;
                let answer = (|| -> Result<String> {
                    let raw = raw.context("缺少完整译文")?;
                    let mut value = enc[i].restore(&raw)?;
                    draft = Some(value.clone());
                    if m["picture_id"].is_null() {
                        value = protocol::clean(source, &value, m["_fragment_mode"] != true);
                        quality(source, &value, self.cfg, &self.literals)?;
                    }
                    validate(m, source, &value)?;
                    if m["_fragment_mode"] == true {
                        let terms: Vec<(String, String)> =
                            serde_json::from_value(m["_article_terms"].clone())?;
                        protocol::article_term_issue(source, &value, &terms)?;
                    }
                    Ok(value)
                })();
                match answer {
                    Ok(v) => {
                        out.issues.remove(&i);
                        out.received.remove(&i);
                        successes.push((i, v));
                    }
                    Err(e) => {
                        if reasoning {
                            exhausted[i] += 1;
                        }
                        let msg = if reasoning {
                            "模型思考耗尽输出预算".into()
                        } else {
                            e.to_string()
                        };
                        log["issues"][(j + 1).to_string()] = msg.clone().into();
                        if received || !out.received.contains(&i) {
                            if draft.is_none() {
                                draft = out
                                    .issues
                                    .get(&i)
                                    .and_then(|v| v["draft"].as_str().map(str::to_owned))
                            }
                            out.issues.insert(i, json!({"reason":msg,"draft":draft}));
                        }
                        if received {
                            out.received.insert(i);
                        }
                        failed.push(i);
                    }
                }
            }
            if !failed.is_empty() || r.finish == "length" {
                log["sources"] = sources(job, &ids);
                log["response"] = r.text.into()
            }
            let commit =
                partial || r.finish == "length" || failed.is_empty() || self.stopped.load(Relaxed);
            if commit {
                log["recovered"] = successes.len().into();
                out.values.extend(successes)
            }
            if failed.is_empty() {
                self.streak.store(0, Relaxed);
                continue;
            }
            if failed.iter().any(|&i| exhausted[i] >= 2) {
                out.fault = Some(("length", "模型思考连续耗尽输出预算".into()));
                return;
            }
            if log["recovered"] == 0 {
                if self.streak.fetch_add(1, Relaxed) + 1
                    >= number(self.cfg, "max_consecutive_failures", 12) as u64
                {
                    out.fault = Some(("validation", "连续请求未取得有效译文".into()));
                    return;
                }
            } else {
                self.streak.store(0, Relaxed)
            }
            let retry_partial = partial || r.finish == "length";
            let retry = if retry_partial { failed } else { ids };
            if !retry_partial && attempt < retries {
                queue.push_front((retry, attempt + 1))
            } else if retry.len() > 1 && (!retry_partial || attempt <= retries) {
                let mid = retry.len().div_ceil(2);
                let next = if retry_partial { attempt + 1 } else { 0 };
                queue.push_front((retry[mid..].to_vec(), next));
                queue.push_front((retry[..mid].to_vec(), next));
            } else if retry_partial && attempt <= retries {
                queue.push_front((retry, attempt + 1))
            } else {
                out.fault = Some((
                    "validation",
                    format!("{} 条文本多次校验未通过", out.issues.len()),
                ));
                return;
            }
        }
    }
    fn run(&self, job: &Job) -> Outcome {
        let mut out = Outcome::default();
        let mut budget = number(self.cfg, "max_requests_per_batch", 16).max(1);
        let first = &job.items[0];
        let text = s(&first.meta["text_to_translate"]);
        if job.items.len() == 1 && self.long(text) && first.meta["picture_id"].is_null() {
            if let Err(e) = self.article(job, &mut out) {
                out.fault = Some(("article", e.to_string()))
            }
        } else {
            self.batch(job, &mut budget, &mut out)
        }
        if out
            .fault
            .as_ref()
            .is_some_and(|(k, _)| !matches!(*k, "refusal" | "validation" | "length"))
        {
            out.issues.retain(|i, _| out.received.contains(i))
        }
        if out.fault.is_some() {
            self.paused.store(true, Relaxed)
        }
        out
    }
    fn long(&self, text: &str) -> bool {
        text.chars().count()
            > number(
                self.cfg,
                "max_single_item_chars",
                2400.max(number(self.cfg, "max_segment_chars", 1200).saturating_mul(2)),
            )
    }
    fn article(&self, job: &Job, out: &mut Outcome) -> Result<()> {
        use blake2::{Blake2s256, Digest};
        let item = &job.items[0];
        let source = s(&item.meta["text_to_translate"]);
        let parts = protocol::fragments(
            source,
            number(self.cfg, "max_segment_chars", 1200).max(1),
            &self.literals,
        );
        let identity = json!([
            job.file,
            item.key,
            self.cfg["source_language"],
            self.cfg["target_language"],
            self.profile,
            self.literals,
            parts,
            "quotes-after-assembly-v1"
        ]);
        let path = self.checkpoints.join(format!(
            "{:x}.json",
            Blake2s256::digest(serde_json::to_vec(&identity)?)
        ));
        let mut saved = object(&path)?;
        let mut budget = number(self.cfg, "max_requests_per_batch", 16).max(parts.len() * 3);
        let mut joined = String::new();
        let mut preceding = item.preceding.clone();
        let mut terms = vec![];
        let known = self
            .glossary
            .iter()
            .flatten()
            .map(|r| r[0].as_str())
            .collect::<HashSet<_>>();
        for (i, (part, separator)) in parts.iter().enumerate() {
            let id = i.to_string();
            if part.trim().is_empty() {
                joined.push_str(part);
                joined.push_str(separator);
                continue;
            }
            let mut meta = crate::wolf::transport::fragment_contract(&item.meta, part);
            meta["text_to_translate"] = (*part).into();
            meta["_fragment_mode"] = true.into();
            meta["_article_terms"] = json!(terms);
            if let Some(v) = saved[&id].as_str().filter(|v| {
                validate(&meta, part, v).is_ok()
                    && quality(part, v, self.cfg, &self.literals).is_ok()
                    && protocol::article_term_issue(part, v, &terms).is_ok()
            }) {
                joined.push_str(v)
            } else {
                let sub = Job {
                    file: job.file.clone(),
                    items: vec![Item {
                        key: item.key.clone(),
                        meta,
                        preceding: preceding.clone(),
                    }],
                };
                let mut piece = Outcome::default();
                self.batch(&sub, &mut budget, &mut piece);
                out.logs.extend(piece.logs);
                if let Some(v) = piece.values.remove(&0) {
                    joined.push_str(&v);
                    saved[&id] = v.into();
                    save(&path, &saved)?;
                } else {
                    out.fault = piece.fault;
                    for issue in piece.issues.values_mut() {
                        issue["draft"] = Value::Null
                    }
                    out.issues = piece.issues;
                    out.received = piece.received;
                    return Ok(());
                }
            }
            if let Some(v) = saved[&id].as_str() {
                for (a, b) in protocol::quoted_terms(part, v) {
                    if terms.len() < 64
                        && !known.contains(a.as_str())
                        && !terms.iter().any(|(known, _)| known == &a)
                    {
                        terms.push((a, b));
                    }
                }
            }
            joined.push_str(separator);
            preceding.push(json!({"source":part,"key":id,"type":item.meta["original_marker"],"speaker":item.meta["speaker_id"]}));
            preceding.drain(
                ..preceding
                    .len()
                    .saturating_sub(number(self.cfg, "context_lines", 8)),
            );
        }
        let joined = protocol::repair_quotes(source, &joined);
        if let Err(err) = validate(&item.meta, source, &joined)
            .and_then(|_| quality(source, &joined, self.cfg, &self.literals))
        {
            out.received.insert(0);
            out.issues
                .insert(0, json!({"reason":err.to_string(),"draft":joined}));
            out.fault = Some(("validation", err.to_string()));
            return Ok(());
        }
        out.values.insert(0, joined);
        Ok(())
    }
}
fn sources(job: &Job, ids: &[usize]) -> Value {
    ids.iter()
        .enumerate()
        .map(|(j, &i)| json!({"id":j+1,"original":job.items[i].key}))
        .collect()
}

fn plan(
    project: &Project,
    keys: Vec<(String, String)>,
    worker: &Translator,
    results: &mut Value,
    summary: &mut Value,
    modules: &Path,
    full: bool,
) -> Result<(Vec<Job>, usize)> {
    let db = dictionary::defaults_for(project, modules)?;
    let size = number(worker.cfg, "batch_size", 32).clamp(1, 100);
    let lines = number(worker.cfg, "context_lines", 8).min(50);
    let mut selected = indexmap::IndexMap::<String, indexmap::IndexSet<String>>::new();
    for (f, k) in keys {
        selected.entry(f).or_default().insert(k);
    }
    let mut jobs = vec![];
    let mut filled = 0;
    if full {
        let files = project.catalog.names(false);
        let names = files.iter().copied().collect::<HashSet<_>>();
        for doc in [&mut *results, &mut summary["pending_review"]] {
            if let Some(groups) = doc.as_object_mut() {
                groups.retain(|file, _| names.contains(file.as_str()))
            }
        }
        for file in files {
            let doc = document(&project.catalog, false, file)?;
            for data in [&mut *results, &mut summary["pending_review"]] {
                if let Some(rows) = data.get_mut(file).and_then(Value::as_object_mut) {
                    rows.retain(|key, _| doc.get(key).is_some());
                }
            }
        }
    }
    for (file, keys) in selected {
        let doc = document(&project.catalog, false, &file)?;
        let mut order = vec![];
        let mut rest = vec![];
        for (k, m) in map(&doc) {
            if list(&m["source_positions"]).is_empty() {
                rest.push(k)
            }
            for pos in list(&m["source_positions"]) {
                order.push((pos.as_u64().unwrap_or(0), k))
            }
        }
        order.sort_by_key(|&(pos, _)| pos);
        let sequence = order
            .into_iter()
            .map(|(_, k)| k)
            .chain(rest)
            .collect::<Vec<_>>();
        let positions = sequence
            .iter()
            .enumerate()
            .rev()
            .map(|(i, k)| (k.as_str(), i))
            .collect::<HashMap<_, _>>();
        let mut items = vec![];
        for key in keys {
            let mut live = doc[&key].clone();
            if let Some(contract) = worker
                .wolf_contracts
                .get(&(file.replace('\\', "/"), key.clone()))
            {
                for (k, v) in map(contract) {
                    live[k] = v.clone();
                }
            }
            let m = &live;
            ensure!(m.is_object(), "缺少原文");
            let text = m["text_to_translate"].as_str().unwrap_or(&key);
            if let Some(id) = m["picture_id"].as_str() {
                let Some(row) = project.album.layout["assets"].get(id) else {
                    continue;
                };
                if row["text"] != m["text_to_translate"]
                    || m["picture_ref"].is_array()
                    || m["picture_source_receipt"]
                        != project.album.layout["source_proofs"][id]["field_identity_sha256"]
                {
                    continue;
                }
            } else {
                // A 3020 key binds one exact occurrence; built-in terms still
                // match the decoded prose, never its transport identity.
                let prefill = db
                    .get(if m["rm3020_receipt"].is_string() { text } else { &key })
                    .map(|v| if v.is_empty() { text } else { v.as_str() })
                    .or_else(|| protocol::unchanged(&file, &key, m, worker.cfg));
                if let Some(v) = prefill {
                    reuse(&mut results[&file][&key], m, v, false);
                    if let Some(rows) = summary["pending_review"][&file].as_object_mut() {
                        rows.remove(&key);
                    }
                    filled += 1;
                    continue;
                }
            }
            let pos = positions[key.as_str()];
            let preceding=sequence[pos.saturating_sub(lines)..pos].iter().map(|k|{
                let prev=&doc[*k];json!({"key":k,"source":prev["text_to_translate"],"speaker":prev["speaker_id"],"type":prev["original_marker"]})
            }).collect();
            let long = worker.long(text);
            if long && !items.is_empty() {
                jobs.push(Job {
                    file: file.clone(),
                    items: std::mem::take(&mut items),
                })
            }
            let mut meta = m.clone();
            meta["text_to_translate"] = text.into();
            items.push(Item {
                key,
                meta,
                preceding,
            });
            if long || items.len() == size {
                jobs.push(Job {
                    file: file.clone(),
                    items: std::mem::take(&mut items),
                })
            }
        }
        if !items.is_empty() {
            jobs.push(Job { file, items })
        }
    }
    Ok((jobs, filled))
}
fn order_results(project: &Project, results: &mut Value) -> Result<()> {
    let mut ordered = json!({});
    for file in project.catalog.names(false) {
        let doc = document(&project.catalog, false, file)?;
        let mut group = serde_json::Map::new();
        if let Some(rows) = results.get_mut(file).and_then(Value::as_object_mut) {
            for (key, _) in map(&doc) {
                if let Some(v) = rows.shift_remove(key) {
                    group.insert(key.clone(), v);
                }
            }
        }
        if !group.is_empty() {
            ordered[file] = Value::Object(group)
        }
    }
    *results = ordered;
    Ok(())
}
pub fn translate(
    project: &Project,
    config: &Value,
    modules: &Path,
    keys: Vec<(String, String)>,
    full: bool,
    stopped: &AtomicBool,
    notify: impl Fn(usize, usize),
    fault: &mut String,
) -> Result<usize> {
    use rayon::prelude::*;
    let p = &project.paths;
    let _lock = p.lock()?;
    let cfg = &config["translate_config"];
    let concurrency = number(cfg, "concurrency", 4).clamp(1, 256);
    let mut results = object(&p.output)?;
    let summary_path = p.output.with_file_name("translation_run_summary.jsonl");
    let mut pending = object(&summary_path)?;
    let mut summary = json!({"pending_review":pending["pending_review"].take(),"requests":0,"input_tokens":0,"output_tokens":0,"reasoning_tokens":0,"total_tokens":0});
    if !summary["pending_review"].is_object() {
        summary["pending_review"] = json!({})
    }
    let (wolf_contracts, literals) = if p.engine == Engine::Wolf {
        crate::wolf::project_contracts(p)?
    } else {
        Default::default()
    };
    let worker = Translator {
        cfg,
        client: agent(cfg["request_timeout"].as_u64().unwrap_or(120)),
        system: lang(s(&cfg["system_prompt"]), cfg),
        template: lang(s(&cfg["user_prompt_template"]), cfg),
        calls: 0.into(),
        limit: cfg["max_task_requests"].as_u64().unwrap_or(20000),
        stream: AtomicBool::new(cfg["stream_mode"] == "enabled"),
        format_json: AtomicBool::new(true),
        stopped,
        paused: false.into(),
        streak: 0.into(),
        literals,
        wolf_contracts,
        profile: protocol::profile(&p.game),
        glossary: dictionary::load(&dictionary::paths(config, &p.work, false)?)?,
        checkpoints: p.work.join("translation_parts"),
        run_id: format!(
            "{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ),
    };
    summary["run_id"] = worker.run_id.clone().into();
    let (jobs, mut done) = plan(
        project,
        keys,
        &worker,
        &mut results,
        &mut summary,
        modules,
        full,
    )?;
    let total = done + jobs.iter().map(|j| j.items.len()).sum::<usize>();
    if full {
        order_results(project, &mut results)?;
    }
    if done > 0 || full && p.output.is_file() {
        save(&p.output, &results)?
    }
    if !jobs.is_empty() {
        *fault = "configuration".into();
        credentials(cfg)?;
        ensure!(!s(&cfg["model"]).is_empty(), "请输入模型名称");
        ensure!(
            matches!(s(&cfg["stream_mode"]), "auto" | "enabled" | "disabled"),
            "stream_mode 配置无效"
        );
        ensure!(
            matches!(s(&cfg["thinking_mode"]), "auto" | "enabled" | "disabled"),
            "thinking_mode 配置无效"
        );
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(concurrency.min(jobs.len().max(1)))
        .build()?;
    std::fs::create_dir_all(p.output.parent().unwrap())?;
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p.output.with_file_name("translation_requests.jsonl"))
        .ok();
    let mut failure = None;
    for wave in jobs.chunks(concurrency) {
        let responses: Vec<_> =
            pool.install(|| wave.par_iter().map(|job| worker.run(job)).collect());
        for (job, out) in wave.iter().zip(responses) {
            for (i, v) in out.values {
                let item = &job.items[i];
                reuse(&mut results[&job.file][&item.key], &item.meta, &v, false);
                if let Some(rows) = summary["pending_review"][&job.file].as_object_mut() {
                    rows.remove(&item.key);
                }
                done += 1;
            }
            for (i, issue) in out.issues {
                summary["pending_review"][&job.file][&job.items[i].key] = issue;
            }
            for row in out.logs {
                if let Some(writer) = &mut log {
                    let _ = writeln!(writer, "{row}");
                }
                let u = &row["usage"];
                let input = u["prompt_tokens"].as_u64().unwrap_or(0);
                let output = u["completion_tokens"].as_u64().unwrap_or(0);
                for (key, n) in [
                    ("input_tokens", input),
                    ("output_tokens", output),
                    (
                        "reasoning_tokens",
                        u["completion_tokens_details"]["reasoning_tokens"]
                            .as_u64()
                            .unwrap_or(0),
                    ),
                    (
                        "total_tokens",
                        u["total_tokens"].as_u64().unwrap_or(input + output),
                    ),
                ] {
                    summary[key] = (summary[key].as_u64().unwrap_or(0) + n).into()
                }
            }
            if failure.is_none() {
                failure = out.fault
            }
        }
        if stopped.load(Relaxed) {
            failure = Some(("cancelled", "已停止翻译".into()))
        }
        summary["pending_review"]
            .as_object_mut()
            .unwrap()
            .retain(|_, v| map(v).next().is_some());
        summary["requests"] = worker.calls.load(Relaxed).into();
        summary["saved_success"] = done.into();
        summary["paused"] = failure.is_some().into();
        summary["reason"] = failure
            .as_ref()
            .map(|(_, msg)| msg.as_str())
            .unwrap_or("")
            .into();
        if full {
            order_results(project, &mut results)?;
        }
        if done > 0 {
            save(&p.output, &results)?;
        }
        save(&summary_path, &summary)?;
        notify(done, total);
        if let Some((kind, reason)) = failure {
            *fault = kind.into();
            anyhow::bail!(reason)
        }
    }
    if jobs.is_empty() && (done > 0 || full) {
        summary["pending_review"]
            .as_object_mut()
            .unwrap()
            .retain(|_, v| map(v).next().is_some());
        summary["saved_success"] = done.into();
        summary["paused"] = false.into();
        save(&summary_path, &summary)?;
    }
    Ok(done)
}
