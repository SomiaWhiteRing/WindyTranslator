//! Lossless subset of Ruby Marshal 4.8: interpret only ordinary values; keep
//! user-defined data opaque. Editing an occurrence of a shared object uses
//! copy-on-write, relocating both Marshal tables rather than editing all aliases.
use anyhow::{bail, ensure, Context, Result};
use encoding_rs::Encoding;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

type Id = usize;
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum Identity {
    Object(usize),
    Symbol(usize),
}
#[derive(Clone)]
enum Form {
    Leaf(Value),
    String(Range<usize>),
    Array,
    Map,
    Opaque,
    Wrap,
    Link,
}
#[derive(Clone, PartialEq, Eq)]
enum Edge {
    Internal,
    Inner,
    Field(String),
}
struct Node {
    span: Range<usize>,
    form: Form,
    id: Option<Identity>,
    edges: Vec<(Edge, Id)>,
}
#[derive(Default, Eq, PartialEq, Hash)]
struct Edits {
    bytes: Option<Vec<u8>>,
    fields: BTreeMap<String, Edits>,
}

// Ruby I" stores its own encoding. Do not label UTF-8 translation bytes as
// US-ASCII/Windows-31J, nor treat compressed script data as transcoded text.
enum Codec {
    Utf8,
    Ascii,
    Legacy(&'static Encoding),
}
impl Codec {
    fn decode(&self, b: &[u8]) -> Option<String> {
        match self {
            Self::Ascii if !b.is_ascii() => None,
            Self::Utf8 | Self::Ascii => std::str::from_utf8(b).ok().map(str::to_owned),
            Self::Legacy(enc) => enc
                .decode_without_bom_handling_and_without_replacement(b)
                .map(|s| s.into_owned()),
        }
    }
    fn encode(&self, s: &str) -> Result<Vec<u8>> {
        match self {
            Self::Ascii => {
                ensure!(s.is_ascii(), "VX Ace 译文不能用原 US-ASCII 编码表示");
                Ok(s.as_bytes().to_vec())
            }
            Self::Utf8 => Ok(s.as_bytes().to_vec()),
            Self::Legacy(enc) => {
                let (b, _, bad) = enc.encode(s);
                ensure!(
                    !bad && self.decode(&b).as_deref() == Some(s),
                    "VX Ace 译文不能用原编码表示"
                );
                Ok(b.into_owned())
            }
        }
    }
}
pub struct File<'a> {
    input: &'a [u8],
    pos: usize,
    nodes: Vec<Node>,
    objects: Vec<Id>,
    symbols: Vec<Id>,
}
impl<'a> File<'a> {
    pub fn read(input: &'a [u8]) -> Result<(Self, Value)> {
        ensure!(input.starts_with(&[4, 8]), "未识别的 VX Ace 数据格式");
        let mut f = Self {
            input,
            pos: 2,
            nodes: Vec::new(),
            objects: Vec::new(),
            symbols: Vec::new(),
        };
        f.node(0)?;
        ensure!(f.pos == input.len(), "Marshal 数据尾部异常");
        // Expansion is bounded even in the presence of legitimate graph cycles.
        let mut budget = f.nodes.len().saturating_mul(8).saturating_add(4096);
        let value = f.project(0, &mut HashSet::new(), &mut budget, 0)?;
        Ok((f, value))
    }
    fn byte(&mut self) -> Result<u8> {
        let b = *self.input.get(self.pos).context("Marshal 意外结束")?;
        self.pos += 1;
        Ok(b)
    }
    fn long(&mut self) -> Result<i64> {
        let n = self.byte()? as i8;
        Ok(match n {
            0 => 0,
            5.. => n as i64 - 5,
            ..=-5 => n as i64 + 5,
            _ => {
                let mut b = [if n < 0 { 255 } else { 0 }; 8];
                for x in &mut b[..n.unsigned_abs() as usize] {
                    *x = self.byte()?;
                }
                i64::from_le_bytes(b)
            }
        })
    }
    fn count(&mut self) -> Result<usize> {
        let n = usize::try_from(self.long()?)?;
        ensure!(n <= self.input.len() - self.pos, "Marshal 长度无效");
        Ok(n)
    }
    fn raw(&mut self) -> Result<Range<usize>> {
        let n = self.count()?;
        let r = self.pos..self.pos + n;
        self.pos = r.end;
        Ok(r)
    }
    fn def(&self, id: Identity) -> Id {
        match id {
            Identity::Symbol(i) => self.symbols[i],
            Identity::Object(i) => self.objects[i],
        }
    }
    fn edge(&mut self, i: Id, e: Edge, d: usize) -> Result<Id> {
        let child = self.node(d + 1)?;
        self.nodes[i].edges.push((e, child));
        Ok(child)
    }
    fn attrs(&mut self, i: Id, d: usize, ivar: bool, visible: bool) -> Result<()> {
        for _ in 0..self.count()? {
            let k = self.edge(i, Edge::Internal, d)?;
            let key = self.atom(k, 0).and_then(|x| match x {
                Value::String(s) => Some(if ivar {
                    s.strip_prefix('@').unwrap_or(&s).to_string()
                } else {
                    s
                }),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
            self.edge(
                i,
                if visible {
                    key.map(Edge::Field).unwrap_or(Edge::Internal)
                } else {
                    Edge::Internal
                },
                d,
            )?;
        }
        Ok(())
    }
    fn node(&mut self, d: usize) -> Result<Id> {
        ensure!(d < 512, "Marshal 嵌套过深");
        let start = self.pos;
        let tag = self.byte()?;
        let i = self.nodes.len();
        let id = match tag {
            b'"' | b'[' | b'{' | b'}' | b'o' | b'f' | b'l' | b'c' | b'm' | b'M' | b'/' | b'u'
            | b'U' | b'S' | b'd' => {
                let j = self.objects.len();
                self.objects.push(i);
                Some(Identity::Object(j))
            }
            b':' => {
                let j = self.symbols.len();
                self.symbols.push(i);
                Some(Identity::Symbol(j))
            }
            _ => None,
        };
        self.nodes.push(Node {
            span: start..start,
            form: Form::Opaque,
            id,
            edges: vec![],
        });
        let form = match tag {
            b'0' => Form::Leaf(Value::Null),
            b'T' => Form::Leaf(true.into()),
            b'F' => Form::Leaf(false.into()),
            b'i' => Form::Leaf(self.long()?.into()),
            b':' => {
                let r = self.raw()?;
                Form::Leaf(
                    std::str::from_utf8(&self.input[r])
                        .map(Value::from)
                        .unwrap_or(Value::Null),
                )
            }
            b';' | b'@' => {
                let n = usize::try_from(self.long()?)?;
                let id = if tag == b'@' {
                    ensure!(n < self.objects.len(), "无效的 Marshal 对象引用");
                    Identity::Object(n)
                } else {
                    ensure!(n < self.symbols.len(), "无效的 Marshal 符号引用");
                    Identity::Symbol(n)
                };
                self.nodes[i].id = Some(id);
                Form::Link
            }
            b'"' => Form::String(self.raw()?),
            b'[' => {
                for n in 0..self.count()? {
                    self.edge(i, Edge::Field(n.to_string()), d)?;
                }
                Form::Array
            }
            b'{' | b'}' => {
                self.attrs(i, d, false, true)?;
                if tag == b'}' {
                    self.edge(i, Edge::Internal, d)?;
                }
                Form::Map
            }
            b'o' | b'S' => {
                self.edge(i, Edge::Internal, d)?;
                self.attrs(i, d, tag == b'o', true)?;
                Form::Map
            }
            b'I' | b'C' | b'e' => {
                if tag != b'I' {
                    self.edge(i, Edge::Internal, d)?;
                }
                let inner = self.edge(i, Edge::Inner, d)?;
                if tag == b'I' {
                    self.attrs(i, d, true, false)?;
                }
                // Extenders, user classes and string encodings belong to the
                // defined object and must travel with it when first emitted.
                if let Some(id) = self.nodes[inner].id {
                    ensure!(self.def(id) == inner, "不支持为已有 Marshal 引用追加修饰符");
                    self.nodes[i].id = Some(id);
                    match id {
                        Identity::Object(n) => self.objects[n] = i,
                        Identity::Symbol(n) => self.symbols[n] = i,
                    }
                }
                Form::Wrap
            }
            b'U' | b'd' => {
                self.edge(i, Edge::Internal, d)?;
                self.edge(i, Edge::Internal, d)?;
                Form::Opaque
            }
            b'u' => {
                self.edge(i, Edge::Internal, d)?;
                self.raw()?;
                Form::Opaque
            }
            b'f' | b'c' | b'm' | b'M' | b'/' => {
                self.raw()?;
                if tag == b'/' {
                    self.byte()?;
                }
                Form::Opaque
            }
            b'l' => {
                self.byte()?;
                let n = self.count()?;
                ensure!(
                    n <= (self.input.len() - self.pos) / 2,
                    "无效的 Marshal 整数"
                );
                self.pos += 2 * n;
                Form::Opaque
            }
            _ => bail!("未知的 Marshal 类型 {tag}"),
        };
        let n = &mut self.nodes[i];
        n.span.end = self.pos;
        n.form = form;
        Ok(i)
    }
    fn plain(&self, mut i: Id, d: usize) -> Option<Id> {
        for _ in d..512 {
            match self.nodes[i].form {
                Form::Link => i = self.def(self.nodes[i].id?),
                Form::Wrap => {
                    i = self.nodes[i]
                        .edges
                        .iter()
                        .find(|(k, _)| matches!(k, Edge::Inner))?
                        .1
                }
                _ => return Some(i),
            }
        }
        None
    }
    fn atom(&self, i: Id, d: usize) -> Option<Value> {
        match &self.nodes[self.plain(i, d)?].form {
            Form::Leaf(v) => Some(v.clone()),
            Form::String(r) => std::str::from_utf8(&self.input[r.clone()])
                .ok()
                .map(Value::from),
            _ => None,
        }
    }
    fn codec(&self, plain: Id) -> Option<Codec> {
        let mut node = self.def(self.nodes[plain].id?);
        let mut result = Codec::Utf8;
        while let Form::Wrap = self.nodes[node].form {
            let n = &self.nodes[node];
            if self.input[n.span.start] == b'I' {
                for pair in n.edges[1..].chunks_exact(2) {
                    let k = self.atom(pair[0].1, 0)?;
                    match k.as_str() {
                        Some("E") => {
                            result = if self.atom(pair[1].1, 0)?.as_bool()? {
                                Codec::Utf8
                            } else {
                                Codec::Ascii
                            }
                        }
                        Some("encoding") => {
                            let value = self.atom(pair[1].1, 0)?;
                            let name = value.as_str()?;
                            result = if name.eq_ignore_ascii_case("US-ASCII") {
                                Codec::Ascii
                            } else if name.eq_ignore_ascii_case("ASCII-8BIT")
                                || name.eq_ignore_ascii_case("BINARY")
                                || name.eq_ignore_ascii_case("UTF-8")
                            {
                                Codec::Utf8
                            } else {
                                Codec::Legacy(Encoding::for_label_no_replacement(name.as_bytes())?)
                            };
                        }
                        _ => {}
                    }
                }
            }
            node = n.edges.iter().find(|(e, _)| matches!(e, Edge::Inner))?.1;
        }
        Some(result)
    }
    fn project(
        &self,
        i: Id,
        stack: &mut HashSet<Id>,
        budget: &mut usize,
        d: usize,
    ) -> Result<Value> {
        ensure!(d < 512 && *budget > 0, "VX Ace 引用图过大，未修改");
        *budget -= 1;
        let i = self.plain(i, 0).context("Marshal 无效循环")?;
        if matches!(self.nodes[i].id, Some(Identity::Symbol(_))) {
            return Ok(Value::Null);
        }
        if let Form::String(r) = &self.nodes[i].form {
            return Ok(self
                .codec(i)
                .and_then(|e| e.decode(&self.input[r.clone()]))
                .map(Value::from)
                .unwrap_or(Value::Null));
        }
        if let Form::Leaf(v) = &self.nodes[i].form {
            return Ok(v.clone());
        }
        if !stack.insert(i) {
            return Ok(Value::Null);
        }
        let n = &self.nodes[i];
        let value = match n.form {
            Form::Array => {
                let mut a = vec![];
                for (_, k) in &n.edges {
                    a.push(self.project(*k, stack, budget, d + 1)?)
                }
                Value::Array(a)
            }
            Form::Map => {
                let mut a = Map::new();
                for (e, k) in &n.edges {
                    if let Edge::Field(key) = e {
                        a.insert(key.clone(), self.project(*k, stack, budget, d + 1)?);
                    }
                }
                a.into()
            }
            _ => Value::Null,
        };
        stack.remove(&i);
        Ok(value)
    }
    fn field(&self, i: Id, key: &str) -> Result<Id> {
        let n = &self.nodes[self.plain(i, 0).context("Marshal 无效循环")?];
        if matches!(n.form, Form::Array) {
            let j = key.parse::<usize>()?;
            ensure!(j.to_string() == key, "无效数组索引");
            return Ok(n.edges.get(j).context("VX Ace 数组字段不存在")?.1);
        }
        let mut iter = n
            .edges
            .iter()
            .filter(|(e, _)| matches!(e,Edge::Field(k) if k==key));
        let (_, id) = iter.next().context("VX Ace 字段不存在")?;
        ensure!(iter.next().is_none(), "VX Ace 字段路径不唯一");
        Ok(*id)
    }
    fn parts(path: &str) -> Result<impl Iterator<Item = String> + '_> {
        Ok(path
            .strip_prefix('/')
            .context("无效字段路径")?
            .split('/')
            .map(|k| k.replace("~1", "/").replace("~0", "~")))
    }
    fn string(&self, path: &str) -> Result<(Id, Range<usize>)> {
        let mut i = 0;
        for k in Self::parts(path)? {
            i = self.field(i, &k)?
        }
        let i = self.plain(i, 0).context("Marshal 无效循环")?;
        if let Form::String(r) = &self.nodes[i].form {
            Ok((i, r.clone()))
        } else {
            bail!("VX Ace 字段不是字符串：{path}")
        }
    }
    pub fn bytes(&self, path: &str) -> Result<&'a [u8]> {
        Ok(&self.input[self.string(path)?.1])
    }
    pub fn text(&self, path: &str) -> Result<String> {
        let (i, r) = self.string(path)?;
        self.codec(i)
            .and_then(|c| c.decode(&self.input[r]))
            .context("VX Ace 文本或编码异常")
    }
    pub fn encode_text(&self, path: &str, v: &str) -> Result<Vec<u8>> {
        self.codec(self.string(path)?.0)
            .context("VX Ace 文本编码不受支持")?
            .encode(v)
    }
    pub fn write_bytes(&self, changes: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
        let mut root = Edits::default();
        let empty = Edits::default();
        for (path, v) in changes {
            if self.bytes(path)? == v {
                continue;
            }
            let mut e = &mut root;
            for k in Self::parts(path)? {
                e = e.fields.entry(k).or_default();
            }
            e.bytes = Some(v.clone());
        }
        if root == empty {
            return Ok(self.input.to_owned());
        }
        let mut w = Writer {
            f: self,
            seen: HashMap::new(),
            active: HashMap::new(),
            object_count: 0,
            symbol_count: 0,
            empty: &empty,
            buf: vec![4, 8],
        };
        w.emit(0, &root, 0)?;
        let (check, _) = File::read(&w.buf)?;
        // A readable selected string alone does not prove that an untouched
        // resource key, hidden ivar, cyclic link or packed user object survived.
        verify_graph(self, &check, &root)?;
        for (k, v) in changes {
            ensure!(check.bytes(k)? == v, "VX Ace 写回校验失败：{k}");
        }
        Ok(w.buf)
    }
    pub fn write(&self, changes: &BTreeMap<String, String>) -> Result<Vec<u8>> {
        let edits = changes
            .iter()
            .map(|(k, v)| Ok((k.clone(), self.encode_text(k, v)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        self.write_bytes(&edits)
    }
}
fn put_long(buf: &mut Vec<u8>, n: usize) -> Result<()> {
    match n {
        0 => buf.push(0),
        1..=122 => buf.push(n as u8 + 5),
        _ => {
            let n = u32::try_from(n)?;
            let nbytes = 4 - (n.leading_zeros() / 8) as usize;
            buf.push(nbytes as u8);
            buf.extend_from_slice(&n.to_le_bytes()[..nbytes]);
        }
    }
    Ok(())
}
struct Writer<'a, 'b, 'e> {
    f: &'b File<'a>,
    seen: HashMap<(Identity, &'e Edits), usize>,
    active: HashMap<Identity, &'e Edits>,
    object_count: usize,
    symbol_count: usize,
    empty: &'e Edits,
    buf: Vec<u8>,
}
impl<'e> Writer<'_, '_, 'e> {
    fn emit(&mut self, i: Id, e: &'e Edits, d: usize) -> Result<()> {
        ensure!(d < 512, "VX Ace 写回嵌套过深");
        let n = &self.f.nodes[i];
        if let Some(id) = n.id {
            ensure!(
                self.active.get(&id).is_none_or(|prior| *prior == e),
                "VX Ace 循环引用无法安全分离，未修改"
            );
            if let Some(&j) = self.seen.get(&(id, e)) {
                self.buf.push(match id {
                    Identity::Object(_) => b'@',
                    Identity::Symbol(_) => b';',
                });
                return put_long(&mut self.buf, j);
            }
            let count = match id {
                Identity::Object(_) => &mut self.object_count,
                Identity::Symbol(_) => &mut self.symbol_count,
            };
            self.seen.insert((id, e), *count);
            *count += 1;
            self.active.insert(id, e);
            let result = self.body(self.f.def(id), e, d);
            self.active.remove(&id);
            result
        } else {
            self.body(i, e, d)
        }
    }
    fn body(&mut self, i: Id, e: &'e Edits, d: usize) -> Result<()> {
        let n = &self.f.nodes[i];
        if matches!(n.form, Form::String(_)) {
            if let Some(v) = &e.bytes {
                self.buf.push(b'"');
                put_long(&mut self.buf, v.len())?;
                self.buf.extend_from_slice(v);
                return Ok(());
            }
        }
        let mut pos = n.span.start;
        for (edge, child) in &n.edges {
            let r = &self.f.nodes[*child].span;
            self.buf.extend_from_slice(&self.f.input[pos..r.start]);
            match edge {
                Edge::Inner => self.body(*child, e, d),
                Edge::Field(k) => self.emit(*child, e.fields.get(k).unwrap_or(self.empty), d + 1),
                Edge::Internal => self.emit(*child, self.empty, d + 1),
            }?;
            pos = r.end;
        }
        self.buf.extend_from_slice(&self.f.input[pos..n.span.end]);
        Ok(())
    }
}

// Verify the reparsed output without trusting the writer's assigned table
// indexes: each (original identity, requested edit) maps bijectively to one
// output identity. Compare every unchanged byte between child spans, including
// opaque user payloads, class names, flags and encoding metadata.
fn verify_graph(a: &File<'_>, b: &File<'_>, edits: &Edits) -> Result<()> {
    let empty = Edits::default();
    let mut v = Verifier {
        a,
        b,
        known: HashMap::new(),
        used: HashSet::new(),
        empty: &empty,
    };
    v.at(0, 0, edits, 0)
}
struct Verifier<'a, 'b, 'z, 'e> {
    a: &'z File<'a>,
    b: &'z File<'b>,
    known: HashMap<(Identity, &'e Edits), Identity>,
    used: HashSet<Identity>,
    empty: &'e Edits,
}
impl<'e> Verifier<'_, '_, '_, 'e> {
    fn at(&mut self, i: Id, j: Id, e: &'e Edits, d: usize) -> Result<()> {
        ensure!(d < 512, "VX Ace 引用校验嵌套过深");
        match (self.a.nodes[i].id, self.b.nodes[j].id) {
            (None, None) => self.body(i, j, e, d),
            (Some(x), Some(y)) if std::mem::discriminant(&x) == std::mem::discriminant(&y) => {
                if let Some(prior) = self.known.get(&(x, e)) {
                    ensure!(*prior == y, "VX Ace 未修改的共享引用被拆分");
                    return Ok(());
                }
                ensure!(self.used.insert(y), "VX Ace 不同对象被意外合并");
                self.known.insert((x, e), y);
                self.body(self.a.def(x), self.b.def(y), e, d)
            }
            _ => bail!("VX Ace 对象或符号类型已改变"),
        }
    }
    fn body(&mut self, i: Id, j: Id, e: &'e Edits, d: usize) -> Result<()> {
        let (s, t) = (&self.a.nodes[i], &self.b.nodes[j]);
        if let (Form::String(src), Form::String(dst)) = (&s.form, &t.form) {
            ensure!(
                &self.b.input[dst.clone()]
                    == e.bytes.as_deref().unwrap_or(&self.a.input[src.clone()]),
                "VX Ace 非目标字符串发生变化"
            );
            return Ok(());
        }
        ensure!(s.edges.len() == t.edges.len(), "VX Ace 对象成员数发生变化");
        let (mut p, mut q) = (s.span.start, t.span.start);
        for ((edge, old), (other, new)) in s.edges.iter().zip(&t.edges) {
            let (sr, tr) = (&self.a.nodes[*old].span, &self.b.nodes[*new].span);
            ensure!(
                edge == other && self.a.input[p..sr.start] == self.b.input[q..tr.start],
                "VX Ace 对象成员或类型数据发生变化"
            );
            match edge {
                Edge::Inner => self.body(*old, *new, e, d),
                Edge::Field(k) => self.at(*old, *new, e.fields.get(k).unwrap_or(self.empty), d + 1),
                Edge::Internal => self.at(*old, *new, self.empty, d + 1),
            }?;
            (p, q) = (sr.end, tr.end);
        }
        ensure!(
            self.a.input[p..s.span.end] == self.b.input[q..t.span.end],
            "VX Ace 未授权的数据载荷发生变化"
        );
        Ok(())
    }
}
#[cfg(test)]
mod proof_tests {
    use super::*;
    #[test]
    fn vxace_graph_proof_refuses_identical_text_with_damaged_identity_or_opaque_payload(
    ) -> Result<()> {
        // Three equal strings; first two deliberately share, third is distinct.
        let before = b"\x04\x08[\x09\"\x06x@\x06\"\x06xu:\x06T\x06z";
        let detached = b"\x04\x08[\x09\"\x06x\"\x06x\"\x06xu:\x06T\x06z";
        let merged = b"\x04\x08[\x09\"\x06x@\x06@\x06u:\x06T\x06z";
        let tainted = b"\x04\x08[\x09\"\x06x@\x06\"\x06xu:\x06T\x06q";
        let (a, v) = File::read(before)?;
        for b in [detached.as_slice(), merged, tainted] {
            let (f, w) = File::read(b)?;
            assert_eq!(v, w, "a visible-JSON-only check would miss this");
            assert!(verify_graph(&a, &f, &Edits::default()).is_err());
        }
        Ok(())
    }
}
