use super::*;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Default)]
pub(super) struct Reply {
    pub text: String,
    pub usage: Value,
    pub finish: String,
    pub id: String,
    pub model: String,
    pub kind: &'static str,
    pub message: String,
    pub stream: bool,
}
impl Reply {
    fn absorb(&mut self, v: &Value) {
        for (dest, key) in [(&mut self.id, "id"), (&mut self.model, "model")] {
            if let Some(t) = v[key].as_str() {
                *dest = t.to_owned()
            }
        }
        if v["usage"].is_object() {
            self.usage = v["usage"].clone()
        }
        if !v["error"].is_null() {
            self.kind = "api";
            self.message = "接口响应包含错误".into();
        }
        let c = &v["choices"][0];
        let m = if c["delta"].is_object() {
            &c["delta"]
        } else {
            &c["message"]
        };
        self.text.push_str(s(&m["content"]));
        if let Some(f) = c["finish_reason"].as_str() {
            self.finish = f.into()
        }
        if self.finish == "content_filter" || !s(&m["refusal"]).is_empty() {
            self.kind = "refusal";
            self.message = "接口拒绝回答".into();
        }
    }
    fn fetch(
        &mut self,
        client: &ureq::Agent,
        cfg: &Value,
        system: &str,
        prompt: &str,
        format_json: bool,
        stopped: &AtomicBool,
    ) -> Result<()> {
        let (url, key, model) = credentials(cfg)?;
        ensure!(!model.is_empty(), "请输入模型名称");
        let mut body = json!({"model":model,"messages":[{"role":"system","content":system},{"role":"user","content":prompt}],"stream":self.stream});
        if format_json {
            body["response_format"] = json!({"type":"json_object"})
        }
        if self.stream {
            body["stream_options"] = json!({"include_usage":true})
        }
        if cfg["temperature"].is_number() {
            body["temperature"] = cfg["temperature"].clone()
        }
        if cfg["reasoning_effort"].is_string() {
            body["reasoning_effort"] = cfg["reasoning_effort"].clone()
        }
        let mode = s(&cfg["thinking_mode"]);
        static SWITCH: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^deepseek-(?:chat|flash|v4(?:\.\d+)?-(?:flash|pro))(?:$|[-:])")
                .unwrap()
        });
        if matches!(mode, "enabled" | "disabled") {
            body["thinking"] = json!({"type":mode});
        } else if url.split('/').nth(2) == Some("api.deepseek.com")
            && cfg["reasoning_effort"].is_null()
            && SWITCH.is_match(model.rsplit('/').next().unwrap())
        {
            body["thinking"] = json!({"type":"disabled"});
        }
        let mut res = client
            .post(format!("{url}/chat/completions"))
            .config()
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {key}"))
            .send_json(&body)?;
        let status = res.status().as_u16();
        if status >= 300 {
            let msg = res
                .body_mut()
                .with_config()
                .limit(65536)
                .read_to_string()
                .unwrap_or_default()
                .to_lowercase();
            self.kind = match status {
                401 | 403 => "auth",
                402 => "quota",
                429 if msg.contains("quota") || msg.contains("balance") => "quota",
                429 => "rate",
                408 | 500..=599 => "transient",
                400 | 422
                    if format_json
                        && msg.contains("response_format")
                        && [
                            "unsupported",
                            "not support",
                            "not allowed",
                            "unknown",
                            "invalid",
                        ]
                        .iter()
                        .any(|w| msg.contains(w)) =>
                {
                    "unsupported_format"
                }
                400 | 422
                    if !self.stream
                        && msg.contains("stream")
                        && ["required", "must", "only", "true"]
                            .iter()
                            .any(|w| msg.contains(w)) =>
                {
                    "stream_required"
                }
                _ => "configuration",
            };
            self.message = format!("接口错误 HTTP {status} ({})", self.kind);
            return Ok(());
        }
        // Some compatible endpoints send SSE even for stream=false.
        let mut reader = BufReader::new(res.body_mut().as_reader());
        let mut line = String::new();
        while reader.read_line(&mut line)? != 0 {
            if stopped.load(Relaxed) {
                self.kind = "cancelled";
                self.message = "已停止翻译".into();
                return Ok(());
            }
            let t = line.trim().trim_start_matches('\u{feff}');
            if t.starts_with('{') {
                use std::io::Read;
                reader.read_to_string(&mut line)?;
                self.absorb(&serde_json::from_str(
                    line.trim().trim_start_matches('\u{feff}'),
                )?);
                break;
            }
            if let Some(payload) = t.strip_prefix("data:") {
                let piece = payload.trim();
                if piece == "[DONE]" {
                    break;
                }
                if !piece.is_empty() {
                    self.absorb(&serde_json::from_str(piece)?)
                }
            }
            line.clear();
        }
        if self.text.trim().is_empty() && self.finish != "length" && self.kind.is_empty() {
            self.kind = "empty";
            self.message = "接口未返回有效译文".into();
        }
        Ok(())
    }
    pub fn request(
        client: &ureq::Agent,
        cfg: &Value,
        system: &str,
        prompt: &str,
        stream: bool,
        format_json: bool,
        stopped: &AtomicBool,
    ) -> Self {
        let mut r = Self {
            stream,
            ..Self::default()
        };
        if let Err(err) = r.fetch(client, cfg, system, prompt, format_json, stopped) {
            r.kind = if err.downcast_ref::<ureq::Error>().is_some() {
                "transient"
            } else {
                "protocol"
            };
            r.message = format!("接口响应读取失败 ({})", r.kind);
        }
        r
    }
}
