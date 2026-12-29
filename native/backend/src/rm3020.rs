//! RPGRewriter's versioned, one-physical-line transport for Maniac 3020.
//! The wire record belongs to the dependency. Windy translates only the
//! isolated prose inside that record, not its serialization or separators.
use anyhow::{bail, ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, ops::Range};

pub(crate) mod applied;

pub(crate) const PREFIX: &str = "@RM3020V2 ";
pub(crate) const MARKER: &str = "ManiacsStringVariable";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    file: String,
    kind: String,
    event: u32,
    page: u32,
    ordinal: u32,
    indent: u32,
    args: Vec<i32>,
    encoding: u32,
    raw: String,
    source: String,
    // A required key: missing is invalid, JSON null is an intentional no-op.
    target: Value,
}

impl Record {
    pub fn decode(line: &str) -> Result<Self> {
        let wire = line
            .strip_prefix(PREFIX)
            .context("未知的 3020 传输版本，请重新导出文本")?;
        let bytes = URL_SAFE_NO_PAD
            .decode(wire)
            .context("3020 记录不是无填充的 Base64URL")?;
        ensure!(
            bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
            "3020 记录必须是 JSON 对象"
        );
        let rec: Self = serde_json::from_slice(&bytes).context("3020 记录字段不完整或重复")?;
        let map_name = rec
            .file
            .get(..3)
            .is_some_and(|s| s.eq_ignore_ascii_case("Map"))
            && rec
                .file
                .get(3..rec.file.len().saturating_sub(4))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|x| x.is_ascii_digit()))
            && rec.file.to_ascii_lowercase().ends_with(".lmu");
        ensure!(
            match rec.kind.as_str() {
                "map" => map_name && rec.page > 0,
                "common" => rec.file.eq_ignore_ascii_case("RPG_RT.ldb") && rec.page == 0,
                "troop" => rec.file.eq_ignore_ascii_case("RPG_RT.ldb") && rec.page > 0,
                _ => false,
            } && rec.event > 0
                && rec.encoding > 0
                && (rec.target.is_null() || rec.target.is_string()),
            "无效的 3020 所有者、编码或译文"
        );
        ensure!(
            [rec.event, rec.page, rec.ordinal, rec.indent, rec.encoding]
                .into_iter()
                .all(|n| n <= i32::MAX as u32),
            "3020 数值不在 LCF 整数范围内"
        );
        let raw = STANDARD.decode(&rec.raw).context("3020 原始字节无效")?;
        // ASCII and valid UTF-8 have a unique decoding. Other code pages can
        // have vendor-specific aliases or invalid sequences: the canonical
        // decoder in the dependency checks those against the actual LCF.
        if raw.is_ascii() || rec.encoding == 65001 {
            if let Ok(decoded) = std::str::from_utf8(&raw) {
                ensure!(decoded == rec.source, "3020 原文与字节凭据不一致");
            }
        }
        Ok(rec)
    }

    pub fn owner(&self) -> (String, String, u32, u32, u32) {
        (
            self.file.to_ascii_lowercase(),
            self.kind.clone(),
            self.event,
            self.page,
            self.ordinal,
        )
    }

    // Hash every immutable field in a fixed shape; two otherwise identical
    // lines with different source bytes, argument or owning position cannot
    // pick up each other's stale translations.
    pub(super) fn receipt(&self) -> String {
        let raw = serde_json::to_vec(&(
            &self.file,
            &self.kind,
            self.event,
            self.page,
            self.ordinal,
            self.indent,
            &self.args,
            self.encoding,
            &self.raw,
            &self.source,
        ))
        .unwrap();
        format!("{:x}", Sha256::digest(raw))
    }

    fn key(receipt: &str, index: usize, prose: &str) -> String {
        format!("{prose}\n@RM3020V2 {receipt}:{index}")
    }

    /// Return only prose spans; leave original CR/LF combinations, tabs,
    /// control codes, and padding at each span's edges in the original wire.
    fn parts(&self) -> Vec<Range<usize>> {
        Self::prose_spans(&self.source)
    }

    fn prose_spans(text: &str) -> Vec<Range<usize>> {
        Self::slots(text)
            .into_iter()
            .filter_map(|slot| {
                let slice = &text[slot.clone()];
                let body = slice.trim();
                if body.is_empty() {
                    return None;
                }
                let start = slot.start + slice.len() - slice.trim_start().len();
                Some(start..start + body.len())
            })
            .collect()
    }

    // All gaps, including empty ones, between literal controls. Keeping the
    // empty slots distinguishes an explicit clear from a missing segment.
    fn slots(text: &str) -> Vec<Range<usize>> {
        let mut protected: Vec<_> = crate::api::tokens(text)
            .into_iter()
            .map(|(i, t)| i..i + t.len())
            .collect();
        protected.extend(
            text.char_indices()
                .filter(|(_, c)| c.is_control())
                .map(|(i, c)| i..i + c.len_utf8()),
        );
        protected.sort_by_key(|r| r.start);
        let mut slots = Vec::new();
        let mut last = 0;
        for r in protected
            .into_iter()
            .chain(std::iter::once(text.len()..text.len()))
        {
            if r.start >= last {
                slots.push(last..r.start);
            }
            last = last.max(r.end);
        }
        slots
    }

    fn previous_prose<'a>(&self, previous: &'a str) -> Result<Vec<&'a str>> {
        let a = Self::slots(&self.source);
        let b = Self::slots(previous);
        ensure!(
            a.len() == b.len(),
            "上次手动导入改变了控制结构，不能安全发布部分 3020 译文"
        );
        let (mut ea, mut eb) = (0, 0);
        let mut values = Vec::new();
        for (x, y) in a.into_iter().zip(b) {
            ensure!(
                self.source[ea..x.start] == previous[eb..y.start],
                "上次 3020 译文的控制位置不符"
            );
            ea = x.end;
            eb = y.end;
            let src = &self.source[x];
            let dst = &previous[y];
            let body = src.trim();
            if body.is_empty() {
                ensure!(src == dst, "上次 3020 空白分隔已更改");
                continue;
            }
            let before = &src[..src.len() - src.trim_start().len()];
            let after = &src[src.trim_end().len()..];
            values.push(
                dst.strip_prefix(before)
                    .and_then(|v| v.strip_suffix(after))
                    .context("上次 3020 译文改变了排版，不能安全发布部分更新")?,
            );
        }
        Ok(values)
    }

    pub fn source_rows(&self) -> Result<Map<String, Value>> {
        ensure!(
            self.target.is_null(),
            "原始 3020 记录含译文，请从完好源重新导出"
        );
        let receipt = self.receipt();
        Ok(self
            .parts()
            .into_iter()
            .enumerate()
            .map(|(i, span)| {
                let body = &self.source[span];
                (
                    Self::key(&receipt, i, body),
                    json!({
                        "text_to_translate":body,"original_marker":MARKER,"speaker_id":"SYSTEM",
                        "rm3020_receipt":receipt
                    }),
                )
            })
            .collect())
    }

    fn line_with(&self, target: &str) -> String {
        let mut rec = self.clone();
        rec.target = target.into();
        format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&rec).unwrap())
        )
    }

    /// Only the bytes belonging to explicitly translated prose may change.
    /// The selected JSON is allowed to omit rows (selective release).
    pub fn render(
        &self,
        values: &Value,
        catalog: &Value,
        found: &mut HashSet<String>,
        previous: Option<&str>,
    ) -> Result<Option<(String, usize)>> {
        ensure!(self.target.is_null(), "3020 翻译来源不再是原始导出");
        let receipt = self.receipt();
        let mut chosen = Vec::new();
        let mut edits = 0;
        for (i, span) in self.parts().into_iter().enumerate() {
            let original = &self.source[span.clone()];
            let key = Self::key(&receipt, i, original);
            let prose = if let Some(row) = values.get(&key) {
                found.insert(key.clone());
                let source = &catalog[&key];
                ensure!(
                    source["text_to_translate"].as_str() == Some(original)
                        && source["rm3020_receipt"] == receipt
                        && row.get("rm3020_receipt").is_none_or(|v| v == &receipt),
                    "3020 译文与当前操作数或所有者不匹配，请重新制作 JSON"
                );
                row["text"]
                    .as_str()
                    .filter(|_| row["status"] != "failed" && row["status"] != "fallback")
            } else {
                None
            };
            if let Some(v) = prose {
                Self::validate_prose(v)?;
                if v != original || previous.is_some() {
                    edits += 1;
                }
            }
            chosen.push((span, prose));
        }
        if edits == 0 {
            return Ok(None);
        }
        let partial = chosen.iter().any(|(_, v)| v.is_none());
        let old = if partial {
            previous.map(|v| self.previous_prose(v)).transpose()?
        } else {
            None
        };
        let mut out = String::new();
        let mut last = 0;
        for (i, (span, prose)) in chosen.into_iter().enumerate() {
            out.push_str(&self.source[last..span.start]);
            last = span.end;
            out.push_str(
                prose
                    .or_else(|| old.as_ref().map(|v| v[i]))
                    .unwrap_or(&self.source[span]),
            );
        }
        out.push_str(&self.source[last..]);
        Ok(Some((self.line_with(&out), edits)))
    }

    /// Use actual display characters for Kai measurements. Keep metadata,
    /// source bytes, unedited source and embedded game controls untouched.
    pub fn stage(
        &self,
        compat: bool,
        chars: &mut std::collections::BTreeSet<char>,
    ) -> Option<String> {
        let value = self.target.as_str().unwrap_or(&self.source);
        let mut out = String::new();
        if let Ok(prose) = self.previous_prose(value) {
            let mut last = 0;
            for (span, target) in self.parts().into_iter().zip(prose) {
                out.push_str(&self.source[last..span.start]);
                last = span.end;
                let changed = target != &self.source[span];
                for c in target.chars() {
                    let c = if compat && changed {
                        crate::engine::compatible(c)
                    } else {
                        c
                    };
                    if !c.is_control() {
                        chars.insert(c);
                    }
                    out.push(c);
                }
            }
            out.push_str(&self.source[last..]);
        } else {
            // A user may intentionally change the full operand's layout via
            // the CLI text editor. Without matching slots, do not normalize
            // any source prose by guesswork; the writer still checks encoding.
            for span in Self::prose_spans(value) {
                chars.extend(value[span].chars());
            }
            out.push_str(value);
        }
        (out != value).then(|| self.line_with(&out))
    }

    pub(crate) fn validate_prose(prose: &str) -> Result<()> {
        ensure!(
            prose.trim() == prose
                && !prose.chars().any(char::is_control)
                && crate::api::tokens(prose).is_empty(),
            "3020 正文字段的首尾空白、控制符、换行及制表符受保护"
        );
        Ok(())
    }

    pub fn validate_orphans(values: &Value, keys: &HashSet<String>) -> Result<()> {
        for (key, row) in crate::project::map(values) {
            if (row["original_marker"] == MARKER
                || row.get("rm3020_receipt").is_some()
                || key
                    .rsplit_once('\n')
                    .and_then(|(_, s)| s.strip_prefix(PREFIX))
                    .and_then(|s| s.split_once(':'))
                    .is_some_and(|(digest, index)| {
                        digest.len() == 64
                            && digest.bytes().all(|b| b.is_ascii_hexdigit())
                            && !index.is_empty()
                            && index.bytes().all(|b| b.is_ascii_digit())
                    }))
                && !keys.contains(key)
            {
                bail!("3020 译文没有对应的原始操作数，请重新导出并制作 JSON");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
