//! Width estimates and wrapping used by the MV/MZ message and QuestSystem windows.
//! RPG Maker automatically starts another page for additional 401 commands under
//! the same 101. Inserting extra 101 headers would interrupt choices / scrolling.
use icu_properties::{props::EastAsianWidth, CodePointMapData};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Debug)]
pub(super) struct Layout {
    font: f64,
    plain: f64,
    face: f64,
    icon: f64,
    pub(super) quest: Option<f64>,
}
fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}
fn pos(v: &Value) -> Option<f64> {
    num(v).filter(|n| *n > 0.)
}
fn box_width(system: &Value) -> f64 {
    pos(&system["advanced"]["uiAreaWidth"])
        .or_else(|| pos(&system["screenWidth"]))
        .filter(|n| *n > 8.)
        .map(|n| n - 8.)
        .or_else(|| pos(&system["advanced"]["screenWidth"]))
        .or_else(|| pos(&system["screenWidth"]))
        .unwrap_or(808.)
}
// Only the four graphics dimensions and arithmetic are accepted. Never run game JS.
fn expression(input: &str, box_w: f64, screen: f64) -> Option<f64> {
    struct Parser<'a> {
        rest: &'a str,
        b: f64,
        s: f64,
    }
    impl Parser<'_> {
        fn eat(&mut self, c: char) -> bool {
            self.rest = self.rest.trim_start();
            if let Some(v) = self.rest.strip_prefix(c) {
                self.rest = v;
                true
            } else {
                false
            }
        }
        fn primary(&mut self, depth: u32) -> Option<f64> {
            if depth > 64 {
                return None;
            }
            self.rest = self.rest.trim_start();
            if self.eat('+') {
                return self.primary(depth + 1);
            }
            if self.eat('-') {
                return Some(-self.primary(depth + 1)?);
            }
            if self.eat('(') {
                let r = self.sum(depth + 1)?;
                return self.eat(')').then_some(r);
            }
            if let Some(r) = self.rest.strip_prefix("Graphics.") {
                for (k, x) in [
                    ("boxWidth", self.b),
                    ("_boxWidth", self.b),
                    ("width", self.s),
                    ("_width", self.s),
                ] {
                    if let Some(t) = r.strip_prefix(k) {
                        self.rest = t;
                        return Some(x);
                    }
                }
                return None;
            }
            static N: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"^(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?").unwrap()
            });
            let n = N.find(self.rest)?;
            let v = n.as_str().parse().ok()?;
            self.rest = &self.rest[n.end()..];
            Some(v)
        }
        fn prod(&mut self, d: u32) -> Option<f64> {
            let mut r = self.primary(d)?;
            loop {
                if self.eat('*') {
                    r *= self.primary(d)?
                } else if self.eat('/') {
                    r /= self.primary(d)?
                } else {
                    return Some(r);
                }
            }
        }
        fn sum(&mut self, d: u32) -> Option<f64> {
            let mut r = self.prod(d)?;
            loop {
                if self.eat('+') {
                    r += self.prod(d)?
                } else if self.eat('-') {
                    r -= self.prod(d)?
                } else {
                    return Some(r);
                }
            }
        }
    }
    let mut p = Parser {
        rest: input,
        b: box_w,
        s: screen,
    };
    let r = p.sum(0)?;
    (p.rest.trim().is_empty() && r.is_finite()).then_some(r)
}
impl Layout {
    pub(super) fn new(system: &Value, plugins: &Value) -> Self {
        let mut font = pos(&system["advanced"]["fontSize"]).unwrap_or(26.);
        let mut plain = pos(&system["editor"]["messageWidth1"]).unwrap_or(60.);
        let mut face = pos(&system["editor"]["messageWidth2"]).unwrap_or(47.);
        let box_w = box_width(system);
        let screen = pos(&system["advanced"]["screenWidth"]).unwrap_or(box_w);
        let items = plugins.as_array().map(Vec::as_slice).unwrap_or(&[]);
        let params = |name: &str| {
            items
                .iter()
                .find(|p| p["name"] == name && p["status"] != false)
                .map(|p| &p["parameters"])
        };
        if let Some(p) = params("NRP_MessageWindow") {
            font = pos(&p["MessageFontSize"]).unwrap_or(font);
            if let Some(width) = p["WindowWidth"]
                .as_str()
                .and_then(|s| expression(s, box_w, screen))
                .filter(|n| *n > 0.)
            {
                let unit = (font / 2.).max(1.);
                let contents = (width - 24.).max(1.);
                plain = ((contents - 4.) / unit).floor().max(1.);
                face = ((contents - pos(&system["faceSize"]).unwrap_or(144.) - 20.) / unit)
                    .floor()
                    .max(1.);
            }
        }
        let quest = params("QuestSystem").map(|p| {
            let settings = p["WindowSize"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_default();
            ((box_w - pos(&settings["CommandWindowWidth"]).unwrap_or(300.) - 48.).max(1.))
                / (font / 2.).max(1.)
        });
        Self {
            font,
            plain,
            face,
            icon: (pos(&system["iconSize"]).unwrap_or(32.) + 4.) / (font / 2.).max(1.),
            quest,
        }
    }
    pub(super) fn message(&self, text: &str, has_face: bool) -> String {
        self.wrap(text, if has_face { self.face } else { self.plain })
    }
    pub(super) fn detail(&self, text: &str) -> String {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?i)(\\C\[(?:0|default)\])\n?((?:直接報酬|直接报酬|報酬|报酬|奖励|獎勵)\s*[:：])",
            )
            .unwrap()
        });
        let mut s = String::new();
        let mut prev = 0;
        for c in RE.captures_iter(text) {
            let m = c.get(0).unwrap();
            s.push_str(&text[prev..m.start()]);
            if m.start() > 0 && !s.ends_with('\n') {
                s.push('\n')
            }
            s.push_str(&c[1]);
            s.push_str(&c[2]);
            prev = m.end()
        }
        s.push_str(&text[prev..]);
        self.quest.map_or_else(|| s.clone(), |w| self.wrap(&s, w))
    }
    fn wrap(&self, text: &str, width: f64) -> String {
        text.split('\n')
            .flat_map(|s| self.line(s, width))
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn line(&self, s: &str, limit: f64) -> Vec<String> {
        let tokens = lex(s);
        if self.measure(&tokens, self.font).0 <= limit {
            return vec![s.into()];
        }
        let mut result = Vec::new();
        let mut current = Vec::new();
        let mut start = self.font;
        for token in tokens {
            current.push(token);
            let (width, _, vis) = self.measure(&current, start);
            if width <= limit || !vis {
                continue;
            }
            let mut best = None;
            for (i, t) in current.iter().enumerate() {
                if !t.code.is_empty()
                    || !matches!(
                        t.raw,
                        "。" | "！"
                            | "？"
                            | "!"
                            | "?"
                            | "，"
                            | ","
                            | "、"
                            | "；"
                            | ";"
                            | "："
                            | ":"
                            | "…"
                            | " "
                            | "\t"
                    )
                {
                    continue;
                }
                let mut j = i + 1;
                while j < current.len() && no_start(current[j].raw) {
                    j += 1
                }
                if j < current.len() {
                    best = Some(j)
                }
            }
            let j = match best {
                Some(j) => j,
                None => {
                    let mut j = current.len() - 1;
                    let (p, _, vis) = self.measure(&current[..j], start);
                    if !vis || p <= 0. {
                        continue;
                    }
                    while j > 1 && no_start(current[j].raw) {
                        j -= 1
                    }
                    j
                }
            };
            let lhs = &current[..j];
            result.push(join(lhs));
            start = self.measure(lhs, start).1;
            let skip = current[j..]
                .iter()
                .take_while(|t| matches!(t.raw, " " | "\t"))
                .count();
            current.drain(..j + skip);
        }
        if !current.is_empty() {
            result.push(join(&current))
        }
        if result.is_empty() {
            result.push(s.into())
        }
        result
    }
    fn measure(&self, values: &[Tok<'_>], mut size: f64) -> (f64, f64, bool) {
        let (mut w, mut visible) = (0., false);
        for t in values {
            match t.code.as_str() {
                "" => {
                    let c = t.raw.chars().next().unwrap();
                    let units = if c == '\t' {
                        4
                    } else if unicode_normalization::char::canonical_combining_class(c) != 0 {
                        0
                    } else {
                        if !c.is_ascii()
                            && matches!(
                                CodePointMapData::<EastAsianWidth>::new().get(c),
                                EastAsianWidth::Wide
                                    | EastAsianWidth::Fullwidth
                                    | EastAsianWidth::Ambiguous
                            )
                        {
                            2
                        } else {
                            1
                        }
                    };
                    w += units as f64 * size / self.font;
                    visible |= !c.is_whitespace()
                }
                "I" => {
                    w += self.icon;
                    visible = true
                }
                "FS" => {
                    if let Some(s) = t
                        .arg
                        .and_then(|n| n.parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v > 0.)
                    {
                        size = s
                    }
                }
                "{" => size += 12.,
                "}" => size = (size - 12.).max(1.),
                _ => {}
            }
        }
        (w, size, visible)
    }
}
fn no_start(s: &str) -> bool {
    !s.is_empty() && "，,。！？!?、；;：:…」』”’）)]】》〉".contains(s)
}
#[derive(Debug)]
struct Tok<'a> {
    raw: &'a str,
    code: String,
    arg: Option<&'a str>,
}
fn join(tokens: &[Tok<'_>]) -> String {
    tokens
        .iter()
        .map(|t| t.raw)
        .collect::<String>()
        .trim_end_matches([' ', '\t'])
        .into()
}
fn lex(s: &str) -> Vec<Tok<'_>> {
    static ESC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\\(?:([A-Za-z][A-Za-z0-9_]*)(?:\[([^\]\r\n]*)\])?|([\\$.!<>|^{}]))").unwrap()
    });
    let mut r = vec![];
    let mut rest = s;
    while !rest.is_empty() {
        if rest.starts_with('\\') {
            if let Some(c) = ESC.captures(rest) {
                let raw = c.get(0).unwrap().as_str();
                r.push(Tok {
                    raw,
                    code: c
                        .get(1)
                        .or_else(|| c.get(3))
                        .unwrap()
                        .as_str()
                        .to_ascii_uppercase(),
                    arg: c.get(2).map(|m| m.as_str()),
                });
                rest = &rest[raw.len()..];
                continue;
            }
        }
        let n = rest.chars().next().unwrap().len_utf8();
        r.push(Tok {
            raw: &rest[..n],
            code: String::new(),
            arg: None,
        });
        rest = &rest[n..]
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn differential_against_6f9af60_python_window_font_icon_and_wrap() {
        let reference: Value =
            serde_json::from_str(include_str!("../../../tests/mvmz_layout_oracle.json")).unwrap();
        let cases = reference["cases"].as_array().unwrap();
        let mut comparisons = 0;
        for (index, p) in reference["profiles"].as_array().unwrap().iter().enumerate() {
            let layout = Layout::new(&p["system"], &p["plugins"]);
            for (actual, expected) in [layout.font, layout.plain, layout.face, layout.icon]
                .iter()
                .zip(p["metrics"].as_array().unwrap())
            {
                assert!(
                    (actual - expected.as_f64().unwrap()).abs() < 1e-10,
                    "profile {index}"
                );
            }
            assert_eq!(layout.quest, p["quest"].as_f64());
            for (input, expect) in cases.iter().zip(p["expected"].as_array().unwrap()) {
                let text = input.as_str().unwrap();
                for (has_face, key) in [(true, "face"), (false, "plain")] {
                    assert_eq!(
                        layout.message(text, has_face),
                        expect[key].as_str().unwrap(),
                        "profile {index} {key} {text:?}"
                    );
                    comparisons += 1;
                }
                if let Some(detail) = expect["detail"].as_str() {
                    assert_eq!(layout.detail(text), detail, "quest {text:?}");
                    comparisons += 1;
                }
            }
        }
        assert_eq!(comparisons, 102);
    }
}
