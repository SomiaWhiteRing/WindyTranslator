//! Only literal assignments in the Vocab module are translation owners. Never
//! execute game scripts or substitute code, comments, or interpolated expressions.
use anyhow::{ensure, Context, Result};
use encoding_rs::SHIFT_JIS;
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    ops::Range,
};

pub(super) struct Literal {
    pub name: String,
    pub span: Range<usize>,
    pub text: String,
    quote: u8,
}
pub(super) struct Source {
    pub text: String,
    bom: bool,
    sjis: bool,
}
impl Source {
    pub fn open(packed: &[u8]) -> Result<Self> {
        let mut z = ZlibDecoder::new(packed);
        let mut b = Vec::new();
        (&mut z).take(8 * 1024 * 1024 + 1).read_to_end(&mut b)?;
        ensure!(
            b.len() <= 8 * 1024 * 1024 && z.total_in() == packed.len() as u64,
            "Vocab 压缩脚本不完整或过大"
        );
        let bom = b.starts_with(b"\xef\xbb\xbf");
        let src = if bom { &b[3..] } else { &b[..] };
        let (text, sjis) = if let Ok(s) = std::str::from_utf8(src) {
            (s.to_owned(), false)
        } else {
            let s = SHIFT_JIS
                .decode_without_bom_handling_and_without_replacement(src)
                .context("Vocab 源码编码不受支持")?;
            let (back, _, err) = SHIFT_JIS.encode(&s);
            ensure!(!err && back.as_ref() == src, "Vocab 源码编码不能无损回写");
            (s.into_owned(), true)
        };
        Ok(Self { text, bom, sjis })
    }
    pub fn rewrite(&self, changes: &BTreeMap<String, String>) -> Result<Vec<u8>> {
        let literals = self.fields();
        let mut text = self.text.clone();
        let mut count = 0;
        for l in literals.iter().rev() {
            if let Some(value) = changes.get(&l.name) {
                let quote = if l.quote == b'\'' && value.contains(['\r', '\n']) {
                    b'"'
                } else {
                    l.quote
                };
                let escaped = quoted(value, quote);
                text.replace_range(l.span.clone(), &escaped);
                count += 1;
            }
        }
        ensure!(count == changes.len(), "Vocab 常量位置不一致");
        let generated = Self {
            text,
            bom: self.bom,
            sjis: self.sjis,
        };
        let reread = generated
            .fields()
            .into_iter()
            .map(|l| (l.name, l.text))
            .collect::<BTreeMap<_, _>>();
        ensure!(
            changes.iter().all(|(k, v)| reread.get(k) == Some(v)),
            "Vocab 字面量写回校验失败"
        );
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        if self.bom {
            z.write_all(b"\xef\xbb\xbf")?
        }
        if self.sjis {
            let (b, _, err) = SHIFT_JIS.encode(&generated.text);
            ensure!(!err, "Vocab 译文无法用原脚本编码表示");
            z.write_all(&b)?
        } else {
            z.write_all(generated.text.as_bytes())?
        }
        Ok(z.finish()?)
    }
    pub fn fields(&self) -> Vec<Literal> {
        let mut found = Vec::new();
        let mut offset = 0;
        let mut inside = false;
        let mut blocked = false;
        let mut nested = 0i32;
        let mut counts = BTreeMap::<String, usize>::new();
        for raw in self.text.split_inclusive('\n') {
            let start = offset;
            offset += raw.len();
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if raw.starts_with("=begin") {
                blocked = true;
                continue;
            }
            if blocked {
                if raw.starts_with("=end") {
                    blocked = false
                }
                continue;
            }
            if !inside {
                if line.split('#').next().unwrap_or("").trim() == "module Vocab" {
                    inside = true;
                    continue;
                } else {
                    break;
                }
            }
            // Resume after a statically delimited helper or nested scope. If a
            // here-doc, multiline literal or ambiguous Ruby construct occurs,
            // do not guess where executable code resumes.
            if nested > 0
                || line.starts_with("def ")
                || line.starts_with("class ")
                || line.starts_with("module ")
            {
                let Some(change) = simple_scope_depth(line, nested) else {
                    break;
                };
                nested = change;
                continue;
            }
            let Some((lhs, rhs)) = line.split_once('=') else {
                break;
            };
            let name = lhs.trim_end();
            if !name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                break;
            }
            *counts.entry(name.to_string()).or_default() += 1;
            let rhs = rhs.trim_start();
            let Some(&q) = rhs.as_bytes().first() else {
                break;
            };
            if q != b'"' && q != b'\'' {
                if simple_scope_depth(rhs, 0) == Some(0) {
                    continue;
                }
                break;
            }
            let mut esc = false;
            let mut end = None;
            for (i, &b) in rhs.as_bytes()[1..].iter().enumerate() {
                if esc {
                    esc = false;
                    continue;
                }
                if b == b'\\' {
                    esc = true;
                    continue;
                }
                if b == q {
                    end = Some(i + 1);
                    break;
                }
            }
            let Some(end) = end else { break };
            let suffix = rhs[end + 1..].trim_start();
            let tail = suffix
                .strip_prefix(".freeze")
                .unwrap_or(suffix)
                .trim_start();
            if !tail.is_empty() && !tail.starts_with('#') {
                if simple_scope_depth(rhs, 0) == Some(0) {
                    continue;
                }
                break;
            }
            let Some(decoded) = unquote(&rhs[1..end], q) else {
                continue;
            };
            let j = start + raw.len() - raw.trim_start().len() + line.len() - rhs.len();
            found.push(Literal {
                name: name.into(),
                span: j..j + end + 1,
                text: decoded,
                quote: q,
            });
        }
        found.retain(|l| counts.get(&l.name) == Some(&1));
        found
    }
}
// This is not a Ruby parser. Count only unambiguous whole-statement block
// delimiters and reject syntax that could hide a delimiter on another line.
fn simple_scope_depth(line: &str, initial: i32) -> Option<i32> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut parens = Vec::new();
    let mut prev = ' ';
    let flush = |w: &mut String, t: &mut Vec<String>| {
        if !w.is_empty() {
            t.push(std::mem::take(w))
        }
    };
    for c in line.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false
            } else if c == '\\' {
                escaped = true
            } else if c == q {
                quote = None
            } else if q == '"' && c == '{' && prev == '#' {
                return None;
            }
            prev = c;
            continue;
        }
        match c {
            '#' => break,
            '"' | '\'' => {
                flush(&mut word, &mut tokens);
                tokens.push("literal".into());
                quote = Some(c)
            }
            '%' | '/' | '\\' | '`' => return None,
            '<' if prev == '<' => return None,
            '(' | '[' | '{' => {
                flush(&mut word, &mut tokens);
                parens.push(c);
            }
            ')' | ']' | '}' => {
                flush(&mut word, &mut tokens);
                if !matches!(
                    (parens.pop(), c),
                    (Some('('), ')') | (Some('['), ']') | (Some('{'), '}')
                ) {
                    return None;
                }
            }
            ';' => {
                flush(&mut word, &mut tokens);
                tokens.push(";".into())
            }
            c if c.is_ascii_alphanumeric() || c == '_' => word.push(c),
            c => {
                flush(&mut word, &mut tokens);
                if !c.is_whitespace() {
                    tokens.push(c.to_string())
                }
            }
        }
        prev = c;
    }
    if quote.is_some() || !parens.is_empty() {
        return None;
    }
    flush(&mut word, &mut tokens);
    let mut delta = initial;
    for stmt in tokens.split(|t| t == ";").filter(|s| !s.is_empty()) {
        let first = stmt[0].as_str();
        if matches!(
            stmt.last()?.as_str(),
            "+" | "-" | "." | "=" | "," | "|" | "&"
        ) {
            return None;
        }
        for (i, t) in stmt.iter().enumerate() {
            match t.as_str() {
                "end" if stmt.len() == 1 => delta -= 1,
                "def" | "class" | "module" | "if" | "unless" | "for" | "while" | "until"
                | "case" | "begin"
                    if i == 0 =>
                {
                    delta += 1
                }
                "do" if !matches!(first, "while" | "until" | "for") => delta += 1,
                "do" if matches!(first, "while" | "until" | "for") => {}
                "def" | "class" | "module" | "end" | "if" | "unless" | "for" | "while"
                | "until" | "case" | "begin" => return None,
                _ => {}
            }
        }
        if delta < 0 {
            return None;
        }
    }
    Some(delta)
}
fn unquote(value: &str, q: u8) -> Option<String> {
    let mut result = String::new();
    let mut it = value.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            if q == b'"' && c == '#' && it.peek().is_some_and(|c| matches!(c, '{' | '@' | '$')) {
                return None;
            }
            result.push(c);
            continue;
        }
        let b = it.next()?;
        if q == b'\'' {
            if b != '\\' && b != '\'' {
                result.push('\\')
            }
            result.push(b);
            continue;
        }
        let c = match b {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'f' => '\u{c}',
            'v' => '\u{b}',
            'a' => '\u{7}',
            'b' => '\u{8}',
            'e' => '\u{1b}',
            '\\' | '"' | '#' => b,
            'u' | 'x' => {
                let n = if b == 'u' { 4 } else { 2 };
                let h = it.by_ref().take(n).collect::<String>();
                if h.len() != n {
                    return None;
                }
                let v = u32::from_str_radix(&h, 16).ok()?;
                if b == 'x' && v >= 128 {
                    return None;
                }
                char::from_u32(v)?
            }
            _ => return None,
        };
        result.push(c);
    }
    Some(result)
}
fn quoted(value: &str, q: u8) -> String {
    let q = char::from(q);
    let mut s = String::from(q);
    let mut it = value.chars().peekable();
    while let Some(c) = it.next() {
        if c == q
            || c == '\\'
            || (q == '"' && c == '#' && it.peek().is_some_and(|c| matches!(c, '{' | '@' | '$')))
        {
            s.push('\\');
            s.push(c)
        } else if q == '"' && c.is_control() {
            s.push_str(&format!("\\u{:04x}", c as u32))
        } else {
            s.push(c)
        }
    }
    s.push(q);
    s
}
