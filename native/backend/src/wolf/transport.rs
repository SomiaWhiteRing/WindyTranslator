//! WOLF schema-8 scripts use long stable source tags, not the short tags sent to a translator.
use super::*;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
const PREFIX: &str = "{{WINDY_WOLF_";
static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{WINDY_WOLF_[^}\r\n]*\}\}").unwrap());
static RUBY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\\r\[([^,\]\r\n]*),[^\]\r\n]*\]$").unwrap());
static EXTRA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^[ \t　]*@[0-9]+[ \t　]*$|<[CLR]>|\n").unwrap());
static STRUCTURAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\\(?:[!.|^<>{}$\\]|(?:F{1,4}|F[1-8]|M{1,4}|M[1-8]|AA|FH)(?:\[|$))").unwrap()
});
static INLINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\\(?:C|V|N|P|G|I|PX|PY|FS|FN|FSZ|FST|OC|OW|RC|FB|FI|FR)(?:\[|$)").unwrap()
});
fn hash(v: &str) -> String {
    format!("{:x}", Sha256::digest(v.as_bytes()))[..8].to_string()
}
pub(super) fn encode(m: &mut Value, text: &str) -> Result<String> {
    if m["marker"] == "WOLFLogic" {
        return Ok(text.to_owned());
    }
    ensure!(!text.contains(PREFIX), "WOLF 原文与内部控制码标签冲突");
    let mut occ = Vec::new();
    for (i, t) in crate::api::tokens(text) {
        occ.push((
            i,
            i + t.len(),
            if t == "\\" {
                "literal-backslash"
            } else if STRUCTURAL.is_match(t) {
                "structural-control"
            } else if INLINE.is_match(t) {
                "inline-control"
            } else {
                "control"
            },
        ));
    }
    for x in EXTRA.find_iter(text) {
        occ.push((
            x.start(),
            x.end(),
            if x.as_str() == "\n" {
                "newline"
            } else if x.as_str().starts_with('<') {
                "alignment"
            } else {
                "directive"
            },
        ));
    }
    for (i, c) in text.char_indices().filter(|(_, c)| "ゝゞヽヾ".contains(*c)) {
        if text[..i]
            .chars()
            .rev()
            .take_while(|c| *c != '\n')
            .take(6)
            .chain(
                text[i + c.len_utf8()..]
                    .chars()
                    .take_while(|c| *c != '\n')
                    .take(6),
            )
            .any(|c| "ωдД▽∀ﾟ・".contains(c))
        {
            occ.push((i, i + c.len_utf8(), "emoticon"));
        }
    }
    if occ.is_empty() {
        return Ok(text.to_owned());
    }
    occ.sort_by_key(|v| v.0);
    let (mut pos, mut line, mut encoded, mut tokens, mut ruby) =
        (0, 0, String::new(), vec![], false);
    for (i, (start, end, kind)) in occ.into_iter().enumerate() {
        ensure!(start >= pos, "WOLF 控制码范围重叠");
        line += text[pos..start].matches('\n').count();
        encoded.push_str(&text[pos..start]);
        let raw = &text[start..end];
        let tag = format!("{PREFIX}{i}_{}{}", hash(raw), "}}");
        if let Some(cap) = RUBY.captures(raw) {
            encoded.push_str(&cap[1]);
            tokens.push(json!([tag, "", line, false, "ruby"]));
            ruby = true;
        } else {
            tokens.push(json!([tag, raw, line, true, kind]));
        }
        encoded.push_str(&tag);
        pos = end;
        line += raw.matches('\n').count();
    }
    encoded.push_str(&text[pos..]);
    let mut transport = json!({"version":2,"tokens":tokens,"encoded":encoded});
    if ruby {
        transport["original"] = text.into();
    }
    m["wolf_transport"] = transport;
    Ok(encoded)
}
pub(super) fn validate(source: &str, target: &str, t: &Value) -> Result<()> {
    if t.is_null() {
        return Ok(());
    }
    let items = t["tokens"]
        .as_array()
        .filter(|v| !v.is_empty())
        .context("WOLF 无效的标签清单")?;
    let mut last = 0;
    let tags: BTreeSet<_> = items.iter().filter_map(|v| v[0].as_str()).collect();
    ensure!(
        tags.len() == items.len() && !TAG.replace_all(target, "").contains(PREFIX),
        "WOLF 标签重复或含破损片段"
    );
    let found = TAG.find_iter(target).collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    for found in &found {
        ensure!(
            tags.contains(found.as_str()) && seen.insert(found.as_str()),
            "WOLF 未知或重复标签"
        );
        let pos = items[last..]
            .iter()
            .position(|v| v[0] == found.as_str())
            .context("WOLF 标签顺序不符")?
            + last;
        if t["version"] != 2 {
            ensure!(
                items[pos][2].as_u64()
                    == Some(target[..found.start()].matches('\n').count() as u64),
                "WOLF 标签行号不一致"
            );
        }
        last = pos + 1;
    }
    for i in items {
        ensure!(
            seen.contains(s(&i[0])) || (t["version"] == 2 && i[3] == false),
            "WOLF 必需标签缺失"
        );
    }
    if t["version"] == 2 {
        ensure!(!target.contains(['\n', '\r']), "WOLF 译文含未保护换行");
    } else {
        ensure!(
            source.matches('\n').count() == target.matches('\n').count(),
            "WOLF 换行不符"
        );
    }
    Ok(())
}
pub(super) fn decode(text: &str, m: &Value) -> Result<String> {
    let t = &m["wolf_transport"];
    let mut v = text.to_owned();
    if !t.is_null() {
        validate(s(&t["encoded"]), text, t)?;
        if t["encoded"] == text && t["original"].is_string() {
            v = s(&t["original"]).to_owned();
        } else {
            for item in list(&t["tokens"]) {
                v = v.replacen(s(&item[0]), s(&item[1]), 1);
            }
        }
    }
    Ok(v.replace('\n', m["newline"].as_str().unwrap_or("\n")) + s(&m["suffix"]))
}
pub(crate) fn validate_row(meta: &Value, source: &str, target: &str) -> Result<()> {
    if !meta["wolf_codes"].is_array() {
        return Ok(());
    }
    ensure!(
        meta["original_marker"] != "WOLFLogic" || source == target,
        "WOLF 逻辑字面量不可翻译"
    );
    static OLD_SHORT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[\[W\d+:[0-9a-fA-F]+\]\]").unwrap());
    ensure!(
        OLD_SHORT
            .find_iter(source)
            .map(|m| m.as_str())
            .eq(OLD_SHORT.find_iter(target).map(|m| m.as_str())),
        "WOLF 历史标记不符"
    );
    if let Some(items) = meta["wolf_transports"].as_array().filter(|v| !v.is_empty()) {
        for t in items {
            validate(source, target, t)?;
        }
    } else if source.contains(PREFIX) || target.contains(PREFIX) {
        // Schema-8 catalogs from an older executable did not store optionality.
        // Only live source scripts may supply it. Otherwise fail closed.
        ensure!(
            TAG.find_iter(source)
                .map(|m| m.as_str())
                .eq(TAG.find_iter(target).map(|m| m.as_str()))
                && !TAG.replace_all(target, "").contains(PREFIX),
            "WOLF 标签与原文不一致"
        );
    }
    for lit in list(&meta["wolf_protected_literals"])
        .iter()
        .filter_map(Value::as_str)
    {
        ensure!(
            lit.is_empty() || source.matches(lit).count() == target.matches(lit).count(),
            "WOLF 逻辑提示与比较值不一致：{lit}"
        );
    }
    Ok(())
}
/// Long script tags are not model syntax. Hide them and the actual comparison literals,
/// in left-to-right order; prefer the longest literal at a given position.
pub(crate) fn mask(meta: &Value, text: &str) -> (String, Vec<(String, String)>, BTreeSet<String>) {
    let mut spans = BTreeMap::<usize, (usize, bool)>::new();
    let mut required = BTreeSet::new();
    let mut optional = BTreeSet::new();
    for t in list(&meta["wolf_transports"]) {
        for v in list(&t["tokens"]) {
            if v[3] == false {
                optional.insert(s(&v[0]));
            } else {
                required.insert(s(&v[0]));
            }
        }
    }
    for x in TAG.find_iter(text) {
        spans.insert(
            x.start(),
            (
                x.end(),
                optional.contains(x.as_str()) && !required.contains(x.as_str()),
            ),
        );
    }
    for lit in list(&meta["wolf_protected_literals"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        for (i, _) in text.match_indices(lit) {
            let end = i + lit.len();
            if !spans.range(..i).next_back().is_some_and(|(_, v)| v.0 > i)
                && !spans.range(i + 1..end).any(|_| true)
                && !spans.get(&i).is_some_and(|v| v.0 >= end)
            {
                spans.insert(i, (end, false));
            }
        }
    }
    let mut prefix = "W".to_owned();
    while text.contains(&format!("[[{prefix}")) {
        prefix.push('_');
    }
    let (mut out, mut tags, mut omissions, mut at) = (String::new(), vec![], BTreeSet::new(), 0);
    for (i, (e, opt)) in spans {
        out.push_str(&text[at..i]);
        let raw = &text[i..e];
        let tag = format!("[[{prefix}{}:{}]]", tags.len() + 1, hash(raw));
        out.push_str(&tag);
        if opt {
            omissions.insert(tag.clone());
        }
        tags.push((tag, raw.to_owned()));
        at = e;
    }
    out.push_str(&text[at..]);
    (out, tags, omissions)
}

pub(crate) fn unmask(
    raw: &str,
    mask: &[(String, String)],
    optional: &BTreeSet<String>,
) -> Result<String> {
    if mask.is_empty() {
        return Ok(raw.to_owned());
    }
    let first = &mask[0].0;
    let n = first
        .find(|c: char| c.is_ascii_digit())
        .context("WOLF 请求标记无效")?;
    let prefix = &first[..n];
    let mut out = String::new();
    let mut at = 0;
    let mut index = 0;
    while let Some(offset) = raw[at..].find(prefix) {
        let start = at + offset;
        out.push_str(&raw[at..start]);
        let end = raw[start..].find("]]").context("WOLF 请求标记残缺")? + start + 2;
        let tag = &raw[start..end];
        while index < mask.len() && mask[index].0 != tag {
            ensure!(optional.contains(&mask[index].0), "WOLF 请求标记丢失或乱序");
            index += 1;
        }
        ensure!(index < mask.len(), "WOLF 请求标记重复或未知");
        out.push_str(&mask[index].1);
        index += 1;
        at = end;
    }
    ensure!(
        mask[index..].iter().all(|(tag, _)| optional.contains(tag)),
        "WOLF 请求标记丢失"
    );
    out.push_str(&raw[at..]);
    Ok(out)
}

pub(crate) fn tag_ranges(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    TAG.find_iter(text).map(|m| m.range())
}
pub(crate) fn fragment_contract(meta: &Value, part: &str) -> Value {
    let mut out = meta.clone();
    if let Some(transports) = meta["wolf_transports"].as_array() {
        let mut all = vec![];
        for t in transports {
            let mut next = t.clone();
            let mut tokens = vec![];
            for token in list(&t["tokens"]) {
                if let Some(at) = part.find(s(&token[0])) {
                    let mut v = token.clone();
                    v[2] = part[..at].matches('\n').count().into();
                    tokens.push(v);
                }
            }
            if !tokens.is_empty() {
                next["tokens"] = json!(tokens);
                next["encoded"] = part.into();
                if let Some(o) = next.as_object_mut() {
                    o.remove("original");
                }
                all.push(next);
            }
        }
        out["wolf_transports"] = json!(all);
    }
    out
}
