use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn jp(s: &str) -> bool {
    s.chars().any(|c|matches!(c,'\u{3040}'..='\u{30ff}'|'\u{31f0}'..='\u{31ff}'|'\u{ff66}'..='\u{ff9f}'|'\u{4e00}'..='\u{9fff}'))
}
fn translatable(s: &str) -> bool {
    let s = s.trim();
    !s.starts_with("http://") && !s.starts_with("https://") && jp(s)
}
pub(super) fn label(s: &str) -> String {
    static SAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_]+").unwrap());
    let v = SAFE.replace_all(s, "_");
    let v = v.trim_matches('_');
    if v.is_empty() {
        "Value".into()
    } else {
        v.into()
    }
}
pub(super) fn tag_span(s: &str, tag: &str, name_pop: bool) -> Option<Range<usize>> {
    let prefix = format!("<{tag}:");
    let start = s.find(&prefix)? + prefix.len();
    let end = start + s[start..].find('>')?;
    let v = &s[start..end];
    let trim = v.trim();
    let start = start + v.len() - v.trim_start().len();
    let v = if name_pop {
        trim.split(' ').next()?
    } else {
        trim
    };
    (!v.is_empty()).then_some(start..start + v.len())
}
pub(super) fn html_encode(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
pub(super) fn html_decode(s: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(?:amp|lt|gt|quot|apos|nbsp|#[0-9]+|#[xX][0-9a-fA-F]+);").unwrap()
    });
    ENTITY
        .replace_all(s, |caps: &regex::Captures| {
            let t = &caps[0][1..caps[0].len() - 1];
            match t {
                "amp" => "&".into(),
                "lt" => "<".into(),
                "gt" => ">".into(),
                "quot" => "\"".into(),
                "apos" => "'".into(),
                "nbsp" => "\u{a0}".into(),
                _ => {
                    let n = t
                        .strip_prefix("#x")
                        .or_else(|| t.strip_prefix("#X"))
                        .and_then(|s| u32::from_str_radix(s, 16).ok())
                        .or_else(|| t.strip_prefix('#')?.parse().ok());
                    n.and_then(char::from_u32)
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| caps[0].into())
                }
            }
        })
        .into_owned()
}
pub(super) fn manifest(s: &str) -> Result<(usize, usize, Value)> {
    static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*(?:(?:var|let|const)\s+)?\$plugins\s*=\s*").unwrap()
    });
    let a = ASSIGN
        .find(s.trim_start_matches('\u{feff}'))
        .context("plugins.js 中缺少 $plugins JSON 数组")?
        .end();
    let mut json = serde_json::Deserializer::from_str(&s[a..]).into_iter::<Value>();
    let value = json.next().context("plugins.js 清单为空")??;
    ensure!(value.is_array(), "plugins.js 不是数组");
    Ok((a, a + json.byte_offset(), value))
}
pub(super) fn command(name: &str, cmd: &str) -> &'static [(&'static str, bool)] {
    match (name, cmd) {
        ("BookReader", "showBook") => &[("textData", true)],
        ("LL_InfoPopupWIndow", "showMessage") => &[("messageText", false)],
        ("Mano_CurrencyUnit", "setWalletItem" | "setWalletVariable") => &[("unit", false)],
        ("QuestSystem", "ChangeDetail") => &[("DetailNote", true), ("Detail", false)],
        _ => &[],
    }
}
pub(super) fn decode(raw: &str, quoted_ok: bool) -> (String, bool) {
    let trim = raw.trim();
    if quoted_ok && trim.starts_with('"') && trim.ends_with('"') {
        if let Ok(v) = serde_json::from_str::<String>(trim) {
            return (normalized(&v), true);
        }
        let mut fixed = String::new();
        for c in trim.chars() {
            if (c as u32) < 32 {
                fixed.push_str(&format!("\\u{:04x}", c as u32))
            } else {
                fixed.push(c)
            }
        }
        if let Ok(v) = serde_json::from_str::<String>(&fixed) {
            return (normalized(&v), true);
        }
    }
    (normalized(raw), false)
}
pub(super) fn encoded(s: &str, quoted: bool) -> Result<String> {
    Ok(if quoted {
        serde_json::to_string(s)?
    } else {
        s.into()
    })
}
#[derive(Clone, serde::Serialize)]
pub(super) enum Step {
    Json,
    Key(String),
    Index(usize),
}
const RESOURCE: &[&str] = &[
    "audio",
    "background",
    "battler",
    "bgm",
    "bgs",
    "character",
    "color",
    "cursor",
    "face",
    "file",
    "filename",
    "font",
    "foreground",
    "icon",
    "image",
    "jacket",
    "motion",
    "movie",
    "picture",
    "se",
    "skin",
    "sound",
];
const NON_TEXT: &[&str] = &[
    "height", "id", "opacity", "origin", "pan", "pitch", "priority", "rate", "scale", "switch",
    "variable", "volume", "width", "x", "y",
];
fn allowed(plugin: &str, keys: &[String], root_scalar: bool) -> bool {
    let Some(leaf) = keys.last() else {
        return false;
    };
    if RESOURCE.iter().any(|n| leaf.contains(n)) || NON_TEXT.iter().any(|n| leaf.ends_with(n)) {
        return false;
    }
    if matches!(leaf.as_str(), "name" | "family")
        && (plugin == "FontLoad" || keys[..keys.len() - 1].iter().any(|k| k.contains("font")))
    {
        return false;
    }
    let explicit = match plugin {
        "QuestSystem" => matches!(
            leaf.as_str(),
            "requester"
                | "difficulty"
                | "place"
                | "timelimit"
                | "hiddendetail"
                | "orderingcounttext"
                | "reachedlimittext"
        ),
        "TA_AdventureNoteMZ" => matches!(
            leaf.as_str(),
            "advnotemenucommandname"
                | "maineventheadertext"
                | "maineventtitle"
                | "maineventnote"
                | "subeventtitle"
                | "subeventstartnote"
                | "subeventclearnote"
                | "subeventprogressnote"
                | "lockedsubeventtext"
                | "subeventcleartext"
        ),
        "SceneSoundTest" => matches!(leaf.as_str(), "commandname" | "name" | "description"),
        _ => false,
    };
    root_scalar
        || explicit
        || matches!(leaf.as_str(), "ja" | "jp" | "japanese")
        || [
            "text",
            "message",
            "description",
            "desc",
            "title",
            "name",
            "note",
            "help",
        ]
        .iter()
        .any(|s| leaf.ends_with(s))
}
pub(super) fn set_leaf(current: &mut Value, steps: &[Step], new: &str) -> Result<()> {
    let Some((s, tail)) = steps.split_first() else {
        ensure!(current.is_string(), "插件参数类型变化");
        *current = new.into();
        return Ok(());
    };
    match s {
        Step::Json => {
            let mut v: Value =
                serde_json::from_str(current.as_str().context("插件结构不是编码字符串")?)?;
            set_leaf(&mut v, tail, new)?;
            *current = serde_json::to_string(&v)?.into()
        }
        Step::Key(k) => set_leaf(current.get_mut(k).context("插件键不存在")?, tail, new)?,
        Step::Index(i) => set_leaf(current.get_mut(*i).context("插件元素不存在")?, tail, new)?,
    };
    Ok(())
}
pub(super) fn parameters(plan: &mut Plan, source: usize, plugins: &Value) -> Result<()> {
    let file = "Database/Plugins/Plugins.txt";
    for (i, p) in list(plugins).iter().enumerate() {
        let name = s(&p["name"]);
        plan.head(file, format!("*****Entry{i}*****"));
        for (param, v) in super::super::map(&p["parameters"]) {
            if !v.is_string() {
                continue;
            }
            struct Visit<'a> {
                plan: &'a mut Plan,
                source: usize,
                file: &'a str,
                name: &'a str,
                param: &'a str,
                ptr: String,
                plugin_id: usize,
                active: bool,
            }
            impl Visit<'_> {
                fn walk(
                    &mut self,
                    v: &Value,
                    steps: &mut Vec<Step>,
                    keys: &mut Vec<String>,
                ) -> Result<()> {
                    ensure!(steps.len() < 128, "插件参数嵌套超限");
                    match v {
                        Value::Object(o) => {
                            for (k, w) in o {
                                steps.push(Step::Key(k.clone()));
                                keys.push(k.to_lowercase());
                                self.walk(w, steps, keys)?;
                                keys.pop();
                                steps.pop();
                            }
                        }
                        Value::Array(a) => {
                            for (i, w) in a.iter().enumerate() {
                                steps.push(Step::Index(i));
                                self.walk(w, steps, keys)?;
                                steps.pop();
                            }
                        }
                        Value::String(raw) => {
                            let t = raw.trim();
                            if t.starts_with(['{', '[']) {
                                if let Ok(nested) = serde_json::from_str::<Value>(t) {
                                    if nested.is_array() || nested.is_object() {
                                        steps.push(Step::Json);
                                        self.walk(&nested, steps, keys)?;
                                        steps.pop();
                                        return Ok(());
                                    }
                                }
                            }
                            if !allowed(self.name, keys, steps.is_empty()) {
                                return Ok(());
                            }
                            let (current, quoted) = decode(raw, true);
                            let structural =
                                serde_json::to_string(&(self.name, self.param, &steps))?;
                            let key = URL_SAFE_NO_PAD.encode(structural.as_bytes());
                            let id = format!("plugins.js:{}:{key}", self.plugin_id);
                            let p: Vec<String> = steps
                                .iter()
                                .skip(if matches!(steps.first(), Some(Step::Json)) {
                                    1
                                } else {
                                    0
                                })
                                .map(|s| match s {
                                    Step::Json => "{}".into(),
                                    Step::Index(i) => i.to_string(),
                                    Step::Key(k) => k.clone(),
                                })
                                .collect();
                            // Dotted keys were ambiguous in the historical format.
                            // Only migrate original entries with an unambiguous path.
                            if !self.param.contains([':', '.'])
                                && p.iter().all(|k| !k.contains([':', '.']))
                            {
                                self.plan.legacy.insert(
                                    id.clone(),
                                    format!(
                                        "plugins.js:{}:parameters.{}:{}",
                                        self.plugin_id,
                                        self.param,
                                        if p.is_empty() {
                                            "$".into()
                                        } else {
                                            p.join(".")
                                        }
                                    ),
                                );
                            }
                            let quest = self.active
                                && self.name == "QuestSystem"
                                && keys.last().is_some_and(|k| {
                                    matches!(
                                        k.as_str(),
                                        "detail"
                                            | "detailnote"
                                            | "hiddendetail"
                                            | "hiddendetailnote"
                                    )
                                });
                            self.plan.add(
                                self.file,
                                Field {
                                    source: self.source,
                                    id,
                                    marker: format!("PluginParam_{key}"),
                                    eligible: translatable(&current),
                                    current,
                                    dest: Dest::Parameter {
                                        ptr: self.ptr.clone(),
                                        steps: steps.clone(),
                                        quoted,
                                        quest,
                                    },
                                },
                            );
                        }
                        _ => {}
                    }
                    Ok(())
                }
            }
            Visit {
                plan,
                source,
                file,
                name,
                param,
                ptr: format!("/{i}/parameters/{}", ptr_key(param)),
                plugin_id: i,
                active: p["status"] != false,
            }
            .walk(v, &mut Vec::new(), &mut vec![param.to_lowercase()])?;
        }
    }
    Ok(())
}
pub(super) fn quote(s: &str, quote: char) -> String {
    let mut r = quote.to_string();
    for c in s.chars() {
        match c {
            '\\' => r.push_str("\\\\"),
            '\n' => r.push_str("\\n"),
            '\t' => r.push_str("\\t"),
            '\r' => r.push_str("\\r"),
            '\u{2028}' | '\u{2029}' => r.push_str(&format!("\\u{:04x}", c as u32)),
            c if c == quote => {
                r.push('\\');
                r.push(c)
            }
            c if c < ' ' => r.push_str(&format!("\\u{:04x}", c as u32)),
            c => r.push(c),
        }
    }
    r.push(quote);
    r
}
// A bounded lexical scan, not a JS executor. Comments, templates, unrelated
// string literals and regular-expression bodies are opaque. Only the literal
// argument slots known by the Python reader are considered.
#[derive(Debug)]
struct Token<'a> {
    token: &'a str,
    start: usize,
    end: usize,
}
fn js_tokens(s: &str) -> Vec<Token<'_>> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut tokens: Vec<Token> = vec![];
    while i < bytes.len() {
        let start = i;
        let c = bytes[i];
        i += 1;
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'/' && bytes.get(i) == Some(&b'/') {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1
            }
            continue;
        }
        if c == b'/' && bytes.get(i) == Some(&b'*') {
            i += 1;
            i = s[i..].find("*/").map(|n| i + n + 2).unwrap_or(bytes.len());
            continue;
        }
        if matches!(c, b'\'' | b'"' | b'\x60') {
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                if b == b'\\' {
                    if i < bytes.len() {
                        i += 1
                    }
                } else if b == c {
                    break;
                }
            }
        } else if c == b'/'
            && tokens.last().is_none_or(|t| {
                matches!(
                    t.token,
                    "=" | "("
                        | ","
                        | ":"
                        | "["
                        | "{"
                        | ";"
                        | "return"
                        | "=>"
                        | "!"
                        | "case"
                        | "throw"
                        | "?"
                        | "|"
                )
            })
        {
            let mut class = false;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                match b {
                    b'\\' => {
                        if i < bytes.len() {
                            i += 1
                        }
                    }
                    b'[' => class = true,
                    b']' => class = false,
                    b'/' if !class => break,
                    b'\n' | b'\r' => break,
                    _ => {}
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1
            }
        } else if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$') || c >= 128 {
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'_' | b'$')
                    || bytes[i] >= 128)
            {
                i += 1
            }
        }
        tokens.push(Token {
            token: &s[start..i],
            start,
            end: i,
        })
    }
    tokens
}
fn literal(s: &str) -> Option<(String, char)> {
    let mut chars = s.chars();
    let q = chars.next()?;
    if !matches!(q, '\'' | '"') || chars.next_back()? != q {
        return None;
    }
    let mut r = String::new();
    while let Some(c) = chars.next() {
        if c != '\\' {
            r.push(c);
            continue;
        }
        let c = chars.next()?;
        match c {
            'n' => r.push('\n'),
            'r' => r.push('\r'),
            't' => r.push('\t'),
            'b' => r.push('\u{8}'),
            'f' => r.push('\u{c}'),
            'v' => r.push('\u{b}'),
            '0' => r.push('\0'),
            '\n' => {}
            '\r' => {
                if chars.as_str().starts_with('\n') {
                    chars.next();
                }
            }
            'x' | 'u' => {
                let digits = if c == 'u' && chars.as_str().starts_with('{') {
                    chars.next();
                    let mut d = String::new();
                    loop {
                        let h = chars.next()?;
                        if h == '}' {
                            break;
                        }
                        d.push(h);
                        if d.len() > 6 {
                            return None;
                        }
                    }
                    d
                } else {
                    chars.by_ref().take(if c == 'x' { 2 } else { 4 }).collect()
                };
                let hi = u32::from_str_radix(&digits, 16).ok()?;
                let code = if (0xd800..=0xdbff).contains(&hi) {
                    if chars.next()? != '\\' || chars.next()? != 'u' {
                        return None;
                    }
                    let low = u32::from_str_radix(&chars.by_ref().take(4).collect::<String>(), 16)
                        .ok()?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return None;
                    }
                    0x10000 + ((hi - 0xd800) << 10) + (low - 0xdc00)
                } else {
                    hi
                };
                r.push(char::from_u32(code)?);
            }
            c if c.is_ascii_digit() => return None,
            _ => r.push(c),
        }
    }
    Some((normalized(&r), q))
}
pub(super) fn scripts(
    plan: &mut Plan,
    game: &Path,
    root: &Path,
    active: &BTreeSet<String>,
) -> Result<()> {
    for name in active {
        let safe = child(&root.join("js/plugins"), &format!("{name}.js"))?;
        ensure!(!name.contains(['\\', ':', '\0']), "无效的插件名");
        if !safe.is_file() {
            continue;
        }
        checked_game_file(game, &safe)?;
        let i = plan.doc(safe, "text")?;
        let Payload::Text(s) = &plan.docs[i].content else {
            unreachable!()
        };
        let tokens = js_tokens(s);
        let mut found = vec![];
        let mut ordinal = 0;
        let mut last_byte = 0;
        let mut offset_chars = 0;
        let mut aliases = Vec::new();
        for (j, t) in tokens.iter().enumerate() {
            let get = |n: usize| tokens.get(n).map(|v| v.token);
            let literal_idx =
                if t.token == "addCommand" && get(j + 1) == Some("(") && get(j + 3) == Some(",") {
                    Some((j + 2, "addCommand"))
                } else if name == "Mano_InputConfig"
                    && t.token == "new"
                    && get(j + 1) == Some("MultiLanguageText")
                    && get(j + 2) == Some("(")
                    && get(j + 4) == Some(",")
                    && get(j + 6) == Some(")")
                    && get(j + 3).and_then(literal).is_some()
                {
                    Some((j + 5, "MultiLanguageText"))
                } else {
                    None
                };
            if let Some((k, kind)) = literal_idx {
                let tok = &tokens[k];
                if let Some((current, q)) = literal(tok.token) {
                    let id = format!("plugin_script:{name}:{kind}:{ordinal}");
                    ordinal += 1;
                    let byte = tok.start + 1;
                    offset_chars += s[last_byte..byte].chars().count();
                    last_byte = byte;
                    aliases.push((
                        id.clone(),
                        format!("plugin_script:{name}:{offset_chars}:addCommand"),
                    ));
                    found.push(Field {
                        source: i,
                        id,
                        marker: format!("ScriptText_{}_{}", label(kind), ordinal),
                        eligible: translatable(&current),
                        current,
                        dest: Dest::Slice {
                            span: tok.start..tok.end,
                            kind: Slice::Js(q),
                        },
                    });
                }
            }
        }
        let filename = if name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            name.clone()
        } else {
            format!("plugin~{}", URL_SAFE_NO_PAD.encode(name))
        };
        plan.legacy.extend(aliases);
        let f = format!("Database/PluginScripts/{filename}.txt");
        for field in found {
            plan.add(&f, field)
        }
        plan.docs[i].content = Payload::Unloaded;
    }
    Ok(())
}
