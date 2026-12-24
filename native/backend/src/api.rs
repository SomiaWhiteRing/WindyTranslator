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
        let data: Value = client
            .post(format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
            ))
            .header("x-goog-api-key", key)
            .send_json(&body)?
            .body_mut()
            .read_json()?;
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
    let response: Value = client
        .post(format!("{url}/chat/completions"))
        .header("Authorization", format!("Bearer {key}"))
        .send_json(&body)?
        .body_mut()
        .read_json()?;
    let content = s(&response["choices"][0]["message"]["content"]);
    ensure!(!content.trim().is_empty(), "接口未返回有效译文");
    Ok(content.into())
}
fn tokens(t: &str) -> Vec<(usize, &str)> {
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
pub fn validate(meta: &Value, original: &str, value: &str) -> Result<()> {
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
    if meta.get("wolf_codes").is_some() {
        static TAG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\[\[W\d+:[0-9a-f]+\]\]").unwrap());
        ensure!(
            TAG.find_iter(original)
                .map(|m| m.as_str())
                .eq(TAG.find_iter(value).map(|m| m.as_str())),
            "WOLF 控制标记不一致"
        );
    }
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
struct Job<'a> {
    keys: &'a [(String, String)],
    items: Vec<Value>,
    meta: Vec<Value>,
    controls: Vec<Vec<(String, String)>>,
    context: Vec<Value>,
}
struct Translator<'a> {
    cfg: &'a Value,
    client: ureq::Agent,
    system: String,
    template: String,
    calls: std::sync::atomic::AtomicU64,
    limit: u64,
    stopped: &'a std::sync::atomic::AtomicBool,
}
impl Translator<'_> {
    fn run(&self, job: &Job<'_>) -> (Vec<Option<String>>, Option<String>) {
        use std::sync::atomic::Ordering;
        let mut accepted = vec![None; job.items.len()];
        let mut error = None;
        let partial = self.cfg["retry_failed_items_only"] == true;
        let mut remaining: Vec<_> = (0..job.items.len()).collect();
        let retries = self.cfg["max_retries"].as_u64().unwrap_or(1).min(10);
        for attempt in 0..=retries {
            if self.stopped.load(Ordering::Relaxed) {
                return (accepted, Some("已停止翻译".into()));
            }
            if self.calls.fetch_add(1, Ordering::Relaxed) >= self.limit {
                return (accepted, Some("达到本次请求预算".into()));
            }
            let batch: Vec<_> = remaining.iter().map(|i| &job.items[*i]).collect();
            let mut prompt = self
                .template
                .replace("{context_section}", &json!(job.context).to_string())
                .replace("{batch_text}", &json!(batch).to_string());
            if let Some(note) = &error {
                prompt.push_str(&format!("\n校验失败，请按原编号修正：{note}"));
            }
            let response = chat(&self.client, self.cfg, &self.system, &prompt);
            let raw = match response {
                Ok(v) => v,
                Err(e) => return (accepted, Some(e.to_string())),
            };
            let parse = || -> Result<Value> {
                let data: Value = serde_json::from_str(stripped(&raw))?;
                ensure!(data["translations"].is_array(), "翻译响应格式无效");
                Ok(data)
            };
            let data = match parse() {
                Ok(d) => d,
                Err(e) => {
                    error = Some(e.to_string());
                    continue;
                }
            };
            let mut rows = HashMap::new();
            let mut invalid = false;
            for row in list(&data["translations"]) {
                let Some(index) = row["id"]
                    .as_u64()
                    .and_then(|id| id.checked_sub(1))
                    .map(|i| i as usize)
                else {
                    invalid = true;
                    break;
                };
                if !remaining.contains(&index) || rows.insert(index, s(&row["text"])).is_some() {
                    invalid = true;
                    break;
                }
            }
            if invalid {
                error = Some("译文编号无效".into());
                continue;
            }
            let mut failed = vec![];
            for &i in &remaining {
                let restore = || -> Result<String> {
                    let mut v = rows.get(&i).context("译文条数不完整")?.to_string();
                    ensure!(!v.trim().is_empty(), "译文为空");
                    for (tag, t) in &job.controls[i] {
                        ensure!(v.matches(tag).count() == 1, "译文未保留控制标记");
                        v = v.replace(tag, t);
                    }
                    let meta = &job.meta[i];
                    let original = meta["text_to_translate"].as_str().unwrap_or(&job.keys[i].1);
                    validate(meta, original, &v)?;
                    Ok(v)
                };
                match restore() {
                    Ok(v) => accepted[i] = Some(v),
                    Err(e) => {
                        failed.push(i);
                        error = Some(format!("id {}：{e}", i + 1));
                    }
                }
            }
            if failed.is_empty() {
                return (accepted, None);
            }
            if partial {
                remaining = failed;
            } else {
                accepted.fill(None);
            }
            if attempt == retries {
                break;
            }
        }
        (accepted, error)
    }
}

pub fn translate(
    project: &Project,
    config: &Value,
    mut keys: Vec<(String, String)>,
    stopped: &std::sync::atomic::AtomicBool,
    notify: impl Fn(usize, usize),
) -> Result<usize> {
    use rayon::prelude::*;
    let p = &project.paths;
    let _lock = p.lock()?;
    let cfg = &config["translate_config"];
    let mut seen = HashSet::new();
    keys.retain(|k| seen.insert(k.clone()));
    // Old-layout IDs remain inactive, including explicit selection in the
    // text editor. Do not send obsolete picture text to a paid translator.
    let mut eligible = Vec::with_capacity(keys.len());
    let mut source = (String::new(), Value::Null);
    for (f, k) in keys {
        if f != source.0 {
            source = (f.clone(), document(&project.catalog, false, &f)?);
        }
        let m = &source.1[&k];
        ensure!(m.is_object(), "缺少原文");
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
        }
        eligible.push((f, k));
    }
    let keys = eligible;
    if keys.is_empty() {
        return Ok(0);
    }
    let mut results = object(&p.output)?;
    let size = cfg["batch_size"].as_u64().unwrap_or(32).clamp(1, 100) as usize;
    let concurrency = cfg["concurrency"].as_u64().unwrap_or(4).clamp(1, 256) as usize;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(concurrency.min(keys.len().div_ceil(size)).max(1))
        .build()?;
    let dict = crate::dictionary::paths(config, &p.work, false)?;
    let gloss = dict.map(|path| read(&path).unwrap_or_default());
    let template = lang(s(&cfg["user_prompt_template"]), cfg)
        .replace("{character_glossary_section}", &gloss[0])
        .replace("{entity_glossary_section}", &gloss[1]);
    let worker = Translator {
        cfg,
        client: agent(cfg["request_timeout"].as_u64().unwrap_or(120)),
        system: lang(s(&cfg["system_prompt"]), cfg),
        template,
        calls: 0.into(),
        limit: cfg["max_task_requests"].as_u64().unwrap_or(20000),
        stopped,
    };
    let mut context = Vec::<Value>::new();
    let mut done = 0;
    let mut doc = (String::new(), Value::Null);
    let summary_path = p.output.with_file_name("translation_run_summary.jsonl");
    let mut summary = object(&summary_path).unwrap_or_else(|_| json!({}));
    if !summary["pending_review"].is_object() {
        summary["pending_review"] = json!({});
    }
    for wave in keys.chunks(size * concurrency) {
        let mut jobs = vec![];
        for chunk in wave.chunks(size) {
            let mut job = Job {
                keys: chunk,
                items: vec![],
                controls: vec![],
                meta: vec![],
                context: context.clone(),
            };
            for (i, (f, k)) in chunk.iter().enumerate() {
                if *f != doc.0 {
                    doc = (f.clone(), document(&project.catalog, false, f)?);
                }
                let m = &doc.1[k];
                ensure!(m.is_object(), "缺少原文");
                let (text, markers) = protect(m["text_to_translate"].as_str().unwrap_or(k));
                job.items.push(json!({"id":i+1,"type":m["original_marker"],"speaker":m["speaker_id"],"text":text}));
                job.controls.push(markers);
                job.meta.push(m.clone());
            }
            jobs.push(job);
        }
        let responses: Vec<_> =
            pool.install(|| jobs.par_iter().map(|job| worker.run(job)).collect());
        let mut failure = None;
        for (job, (values, error)) in jobs.iter().zip(responses) {
            for (i, ((f, k), value)) in job.keys.iter().zip(values).enumerate() {
                if let Some(text) = value {
                    reuse(&mut results[f][k], &job.meta[i], &text, false);
                    context.push(
                        json!({"source":job.meta[i]["text_to_translate"],"translation":text}),
                    );
                    if let Some(rows) = summary["pending_review"]
                        .get_mut(f)
                        .and_then(Value::as_object_mut)
                    {
                        rows.remove(k);
                    }
                    done += 1;
                } else if let Some(msg) = &error {
                    summary["pending_review"][f][k] = json!({"reason":msg,"draft":null});
                }
            }
            if failure.is_none() {
                failure = error;
            }
        }
        context.drain(
            ..context
                .len()
                .saturating_sub(cfg["context_lines"].as_u64().unwrap_or(8) as usize),
        );
        summary["pending_review"]
            .as_object_mut()
            .unwrap()
            .retain(|_, rows| map(rows).next().is_some());
        summary["paused"] = failure.is_some().into();
        summary["reason"] = failure.as_deref().unwrap_or("").into();
        summary["requests"] = worker
            .calls
            .load(std::sync::atomic::Ordering::Relaxed)
            .into();
        summary["saved_success"] = done.into();
        if done > 0 {
            save(&p.output, &results)?;
        }
        save(&summary_path, &summary)?;
        notify(done, keys.len());
        if let Some(msg) = failure {
            anyhow::bail!(msg);
        }
    }
    Ok(done)
}
