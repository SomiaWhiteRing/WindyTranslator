//! Ruby Marshal 4.8 reader for VX Ace databases. Retain the exact source
//! bytes of unknown classes and change only the selected UTF-8 payloads.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};
pub struct File<'a> {
    input: &'a [u8],
    pos: usize,
    symbols: Vec<String>,
    objects: Vec<Option<String>>,
    links: HashSet<String>,
    strings: HashMap<String, Range<usize>>,
}
impl<'a> File<'a> {
    pub fn read(input: &'a [u8]) -> Result<(Self, Value)> {
        ensure!(input.starts_with(&[4, 8]), "未识别的 VX Ace 数据格式");
        let mut f = Self {
            input,
            pos: 2,
            symbols: vec![],
            objects: vec![],
            links: HashSet::new(),
            strings: HashMap::new(),
        };
        let value = f.node("", 0)?;
        ensure!(f.pos == input.len(), "Marshal 数据尾部异常");
        Ok((f, value))
    }
    fn byte(&mut self) -> Result<u8> {
        let v = *self.input.get(self.pos).context("Marshal 意外结束")?;
        self.pos += 1;
        Ok(v)
    }
    fn long(&mut self) -> Result<i64> {
        let n = self.byte()? as i8;
        match n {
            0 => Ok(0),
            5.. => Ok(n as i64 - 5),
            ..=-5 => Ok(n as i64 + 5),
            _ => {
                let mut bytes = [if n < 0 { 255 } else { 0 }; 8];
                for item in bytes.iter_mut().take(n.unsigned_abs() as usize) {
                    *item = self.byte()?;
                }
                Ok(i64::from_le_bytes(bytes))
            }
        }
    }
    fn count(&mut self) -> Result<usize> {
        let n = usize::try_from(self.long()?)?;
        ensure!(n <= self.input.len() - self.pos, "Marshal 长度无效");
        Ok(n)
    }
    fn raw(&mut self) -> Result<&'a [u8]> {
        let n = self.count()?;
        let start = self.pos;
        self.pos += n;
        Ok(&self.input[start..self.pos])
    }
    fn attrs(&mut self, path: &str, depth: usize) -> Result<Value> {
        let mut obj = json!({});
        for _ in 0..self.count()? {
            let k = self.node("", depth + 1)?;
            let name = match k {
                Value::String(s) => s.trim_start_matches('@').to_string(),
                _ => k.to_string(),
            };
            let child = format!("{path}/{}", name.replace('~', "~0").replace('/', "~1"));
            obj[name] = self.node(&child, depth + 1)?;
        }
        Ok(obj)
    }
    fn node(&mut self, path: &str, d: usize) -> Result<Value> {
        ensure!(d < 512, "Marshal 嵌套过深");
        let tag = self.byte()?;
        if matches!(
            tag,
            b'"' | b'['
                | b'{'
                | b'}'
                | b'o'
                | b'f'
                | b'l'
                | b'c'
                | b'm'
                | b'M'
                | b'/'
                | b'u'
                | b'U'
                | b'S'
                | b'd'
        ) {
            self.objects.push((tag == b'"').then(|| path.into()));
        }
        Ok(match tag {
            b'0' => Value::Null,
            b'T' => true.into(),
            b'F' => false.into(),
            b'i' => self.long()?.into(),
            b':' => {
                let v = String::from_utf8_lossy(self.raw()?).into_owned();
                self.symbols.push(v.clone());
                v.into()
            }
            b';' => {
                let n = self.long()? as usize;
                self.symbols
                    .get(n)
                    .context("无效的 Marshal 符号引用")?
                    .clone()
                    .into()
            }
            b'@' => {
                let n = self.long()? as usize;
                if let Some(Some(p)) = self.objects.get(n) {
                    self.links.insert(p.clone());
                }
                Value::Null
            }
            b'"' => {
                let from = self.pos;
                let bytes = self.raw()?;
                if let Ok(t) = std::str::from_utf8(bytes) {
                    self.strings.insert(path.to_owned(), from..self.pos);
                    t.into()
                } else {
                    Value::Null
                }
            }
            b'[' => {
                let mut v = vec![];
                for i in 0..self.count()? {
                    v.push(self.node(&format!("{path}/{i}"), d + 1)?);
                }
                Value::Array(v)
            }
            b'{' | b'}' => {
                let obj = self.attrs(path, d)?;
                if tag == b'}' {
                    self.node("", d + 1)?;
                }
                obj
            }
            b'o' | b'S' => {
                self.node("", d + 1)?;
                self.attrs(path, d)?
            }
            b'I' => {
                let obj = self.node(path, d + 1)?;
                self.attrs(&format!("{path}/__ivars"), d + 1)?;
                obj
            }
            b'C' | b'e' | b'U' | b'd' => {
                self.node("", d + 1)?;
                self.node(path, d + 1)?
            }
            b'u' => {
                self.node("", d + 1)?;
                self.raw()?;
                Value::Null
            }
            b'f' | b'c' | b'm' | b'M' | b'/' => {
                self.raw()?;
                if tag == b'/' {
                    self.byte()?;
                }
                Value::Null
            }
            b'l' => {
                self.byte()?;
                let len = self.count()?;
                self.pos += 2 * len;
                ensure!(self.pos <= self.input.len(), "无效的 Marshal 整数");
                Value::Null
            }
            _ => bail!("未知的 Marshal 类型 {tag}"),
        })
    }
    pub fn write(&self, changes: &BTreeMap<String, String>) -> Result<Vec<u8>> {
        let mut ordered = vec![];
        for (path, text) in changes {
            ensure!(
                !self.links.contains(path),
                "VX Ace 共享字符串，停止写回：{path}"
            );
            ordered.push((self.strings.get(path).context("VX Ace 字段不存在")?, text));
        }
        ordered.sort_by_key(|(r, _)| r.start);
        let mut data = Vec::new();
        let mut prev = 0;
        for (r, text) in ordered {
            ensure!(r.start >= prev, "重复的 VX Ace 字段");
            data.extend_from_slice(&self.input[prev..r.start]);
            match text.len() {
                0 => data.push(0),
                n if n < 123 => data.push(n as u8 + 5),
                n => {
                    let bytes = u32::try_from(n)?.to_le_bytes();
                    let len = 4 - (n as u32).leading_zeros() / 8;
                    data.push(len as u8);
                    data.extend_from_slice(&bytes[..len as usize]);
                }
            }
            data.extend_from_slice(text.as_bytes());
            prev = r.end;
        }
        data.extend_from_slice(&self.input[prev..]);
        let (_, check) = File::read(&data)?;
        for (k, v) in changes {
            ensure!(
                check.pointer(k).and_then(Value::as_str) == Some(v),
                "VX Ace 写回校验失败"
            );
        }
        Ok(data)
    }
}
