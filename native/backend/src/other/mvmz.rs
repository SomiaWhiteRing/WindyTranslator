//! RPG Maker MV/MZ: keep original identities separate from mutable runtime data.
//! All imports are planned first and committed together, including the original
//! and last-applied provenance. External changes cannot be overwritten by a stale
//! StringScripts release.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, ops::Range};
mod layout;
mod plugin;
#[cfg(test)]
mod tests;
mod traversal;

#[derive(Clone)]
enum Dest {
    Plain(String),
    Tag {
        ptr: String,
        tag: String,
        name_pop: bool,
    },
    Body {
        list: String,
        first: usize,
        count: usize,
        code: u64,
        face: bool,
    },
    Argument {
        list: String,
        index: usize,
        key: String,
        quoted: bool,
    },
    Parameter {
        ptr: String,
        steps: Vec<plugin::Step>,
        quoted: bool,
        quest: bool,
    },
    Slice {
        span: Range<usize>,
        kind: Slice,
    },
}
#[derive(Clone, Copy)]
enum Slice {
    Html,
    Js(char),
}
struct Field {
    source: usize,
    id: String,
    marker: String,
    current: String,
    eligible: bool,
    dest: Dest,
}
enum Row {
    Heading(String),
    Field(usize),
}
#[derive(Default)]
struct Plan {
    legacy: BTreeMap<String, String>,
    docs: Vec<Doc>,
    fields: Vec<Field>,
    files: BTreeMap<String, Vec<Row>>,
}
enum Payload {
    Unloaded,
    Json {
        value: Value,
        prefix: String,
        suffix: String,
    },
    Text(String),
}
struct Doc {
    path: PathBuf,
    content: Payload,
    bom: bool,
    kind: &'static str,
    digest: [u8; 32],
}
impl Doc {
    fn json(&self) -> &Value {
        match &self.content {
            Payload::Json { value, .. } => value,
            _ => unreachable!(),
        }
    }
    fn encode(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if self.bom {
            bytes.extend(b"\xef\xbb\xbf")
        }
        match &self.content {
            Payload::Unloaded => bail!("源文件未载入"),
            Payload::Text(s) => bytes.extend(s.as_bytes()),
            Payload::Json {
                value,
                prefix,
                suffix,
            } => {
                bytes.extend(prefix.as_bytes());
                serde_json::to_writer(&mut bytes, value)?;
                bytes.extend(suffix.as_bytes())
            }
        }
        Ok(bytes)
    }
    fn load(path: PathBuf, kind: &'static str) -> Result<Self> {
        let raw = fs::read(&path)?;
        let stripped = raw.strip_prefix(b"\xef\xbb\xbf");
        let bom = stripped.is_some();
        let text = std::str::from_utf8(stripped.unwrap_or(&raw))?;
        let content = match kind {
            "text" => Payload::Text(text.to_owned()),
            "plugins" => {
                let (start, end, value) = plugin::manifest(text)?;
                Payload::Json {
                    value,
                    prefix: text[..start].into(),
                    suffix: text[end..].into(),
                }
            }
            _ => Payload::Json {
                value: serde_json::from_str(text)?,
                prefix: String::new(),
                suffix: String::new(),
            },
        };
        Ok(Self {
            path,
            content,
            bom,
            kind,
            digest: Sha256::digest(&raw).into(),
        })
    }
}
impl Plan {
    fn doc(&mut self, path: PathBuf, kind: &'static str) -> Result<usize> {
        let i = self.docs.len();
        let d = Doc::load(path.clone(), kind).with_context(|| path.display().to_string())?;
        self.docs.push(d);
        Ok(i)
    }
    fn head(&mut self, file: &str, text: String) {
        self.files
            .entry(file.into())
            .or_default()
            .push(Row::Heading(text))
    }
    fn add(&mut self, file: &str, field: Field) {
        if field.current.trim().is_empty() {
            return;
        }
        let i = self.fields.len();
        self.fields.push(field);
        self.files
            .entry(file.into())
            .or_default()
            .push(Row::Field(i))
    }
}
const APPLIED: &str = "$windy.mvmz.last-applied.v1";
fn normalized(v: &str) -> String {
    v.replace("\r\n", "\n").replace('\r', "\n")
}
fn multi(m: &str) -> bool {
    matches!(m, "Message" | "ScrollText") || m.starts_with("PluginCommand_")
}
fn shown(m: &str, s: &str) -> String {
    if multi(m) {
        normalized(s)
    } else {
        normalized(s).replace('\n', "\\n")
    }
}
fn edited(m: &str, source: &str, b: &scripts::Block<'_>) -> String {
    if multi(m) {
        let raw = source[b.span.clone()]
            .strip_suffix('\n')
            .unwrap_or(&source[b.span.clone()]);
        normalized(raw.strip_suffix('\r').unwrap_or(raw))
    } else {
        b.key.replace("\\n", "\n")
    }
}
fn project_root(p: &Paths) -> PathBuf {
    if p.game.join("data/MapInfos.json").is_file() {
        p.game.clone()
    } else {
        p.game.join("www")
    }
}
fn ptr_key(k: &str) -> String {
    k.replace('~', "~0").replace('/', "~1")
}
fn checked_game_file(root: &Path, path: &Path) -> Result<()> {
    ensure!(
        path.canonicalize()?.starts_with(root.canonicalize()?),
        "工程文件位于工程目录之外：{}",
        path.display()
    );
    Ok(())
}
fn optional_json(path: &Path) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(Value::Null);
    }
    serde_json::from_str(&read(path)?).with_context(|| path.display().to_string())
}
pub(super) fn database(p: &Paths, export: bool, out: &Events) -> Result<()> {
    let root = project_root(p);
    let data = root.join("data");
    let cache = p.game.join("RTA_MVMZ_ORIGINAL_DB.json");
    if cache.try_exists()? {
        checked_game_file(&p.game, &cache)?
    }
    let read_cache = || -> Result<Option<Vec<u8>>> {
        match fs::read(&cache) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    };
    let cache_before = read_cache()?;
    let mut store: Value = if let Some(ref bytes) = cache_before {
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .with_context(|| cache.display().to_string())?
    } else {
        json!({})
    };
    ensure!(store.is_object(), "MV/MZ 原文快照不是 JSON 对象");
    if !store[APPLIED].is_null() {
        ensure!(
            store[APPLIED].is_object(),
            "MV/MZ 原文快照中的已应用记录损坏"
        )
    }
    let mut last = store
        .as_object_mut()
        .unwrap()
        .remove(APPLIED)
        .and_then(|a| a.as_object().cloned())
        .unwrap_or_default();
    let old_store = (store.clone(), last.clone());
    let mut plan = Plan::default();
    let manifest = root.join("js/plugins.js");
    let mut plugin_manifest = Value::Array(vec![]);
    if manifest.is_file() {
        checked_game_file(&p.game, &manifest)?;
        let i = plan.doc(manifest, "plugins")?;
        plugin_manifest = plan.docs[i].json().clone();
        plugin::parameters(&mut plan, i, &plugin_manifest)?;
        plan.docs[i].content = Payload::Unloaded;
    }
    let active: BTreeSet<String> = list(&plugin_manifest)
        .iter()
        .filter(|v| v["status"] != false)
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect();
    plugin::scripts(&mut plan, &p.game, &root, &active)?;
    traversal::metadata(&mut plan, &p.game, &root)?;
    let system_path = data.join("System.json");
    if system_path.is_file() {
        checked_game_file(&p.game, &system_path)?
    }
    let system = optional_json(&system_path)?;
    let layout = layout::Layout::new(&system, &plugin_manifest);
    let mut paths = fs::read_dir(&data)?
        .map(|f| f.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    for path in paths {
        out.running()?;
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            || !traversal::supported(stem)
        {
            continue;
        }
        checked_game_file(&p.game, &path)?;
        let i = plan.doc(path.clone(), "json")?;
        traversal::data(&mut plan, i, stem, &active)?;
        plan.docs[i].content = Payload::Unloaded;
    }
    let stage = tempfile::tempdir_in(&p.game)?;
    let scripts_dir = stage.path().join("scripts");
    let mut total = 0;
    let mut pending = BTreeMap::<usize, String>::new();
    let mut ids = BTreeSet::new();
    for (file, rows) in &plan.files {
        let mut raw = String::new();
        let mut index = Vec::new();
        for row in rows {
            match row {
                Row::Heading(h) => {
                    raw.push_str(h);
                    raw.push('\n')
                }
                Row::Field(i) => {
                    let f = &plan.fields[*i];
                    ensure!(ids.insert(&f.id), "重复的 MV/MZ 原文地址：{}", f.id);
                    // The historical DB uses dotted plugin-parameter paths and
                    // Unicode script offsets. Only accept an exactly addressable
                    // legacy identity; never search by translated text.
                    let legacy = plan
                        .legacy
                        .get(&f.id)
                        .and_then(|k| store.get(k))
                        .and_then(Value::as_str)
                        .map(|s| {
                            if matches!(f.dest, Dest::Parameter { quoted: true, .. }) {
                                plugin::decode(s, true).0
                            } else {
                                s.to_owned()
                            }
                        });
                    let cached = store
                        .get(&f.id)
                        .and_then(Value::as_str)
                        .or(legacy.as_deref());
                    let previous = last.get(&f.id).and_then(Value::as_str);
                    let changed = cached.is_some_and(|v| v != f.current)
                        && previous.is_some_and(|v| v != f.current);
                    if !f.eligible && (cached.is_none() || changed && export) {
                        continue;
                    }
                    let original = if changed && export {
                        &f.current
                    } else {
                        cached.unwrap_or(&f.current)
                    }
                    .to_owned();
                    let rendered = shown(&f.marker, &original);
                    ensure!(
                        !rendered.lines().any(|l| l.trim() == "##")
                            && !f.marker.contains(['\r', '\n', '#']),
                        "MV/MZ 文本含不可表示的块标记：{}",
                        f.id
                    );
                    if export {
                        store[&f.id] = original.clone().into();
                        last.insert(f.id.clone(), f.current.clone().into());
                    }
                    if f.marker == "Choice" {
                        raw.push_str(&rendered);
                        raw.push('\n')
                    } else {
                        raw.push_str(&format!("#{}#\n{}\n", f.marker, rendered));
                    }
                    if multi(&f.marker) {
                        raw.push_str("##\n")
                    }
                    index.push((*i, original, changed));
                }
            }
        }
        if index.is_empty() {
            continue;
        }
        if export {
            let dest = scripts_dir.join(file);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(dest, format!("\u{feff}{raw}"))?;
            total += index.len();
            continue;
        }
        let target = p.scripts.join(file);
        if !target.is_file() {
            continue;
        }
        let origin = read(&p.game.join("StringScripts_Origin").join(file))?;
        let target = read(&target)?;
        let a = scripts::parse(&origin, false)?;
        let b = scripts::parse(&target, false)?;
        ensure!(
            a.len() == index.len() && b.len() == index.len(),
            "{} 事件条数与原工程不一致",
            file
        );
        for ((a, b), (i, original, changed)) in a.iter().zip(&b).zip(index) {
            let f = &plan.fields[i];
            let cmp = shown(&f.marker, &original);
            ensure!(
                a.marker == f.marker
                    && b.marker == f.marker
                    && a.key
                        == if multi(&f.marker) {
                            cmp.trim_end_matches('\n')
                        } else {
                            cmp.trim()
                        },
                "{} 的原文或标记已变化：{}",
                file,
                f.id
            );
            let requested = if a.key == b.key
                && (!multi(&f.marker)
                    || edited(&f.marker, &origin, a) == edited(&f.marker, &target, b))
            {
                original.clone()
            } else {
                edited(&f.marker, &target, b)
            };
            let next = match &f.dest {
                Dest::Body {
                    code: 401, face, ..
                } if requested != original => layout.message(&requested, *face),
                Dest::Parameter { quest: true, .. } if requested != original => {
                    layout.detail(&requested)
                }
                _ => requested,
            };
            if next == f.current {
                continue;
            }
            ensure!(!changed, "{} 的目标已在 Windy 以外修改：{}", file, f.id);
            // Without a last-applied record (first import or historical legacy
            // cache), ownership is established by the observed source only.
            ensure!(
                f.current == original
                    || last.get(&f.id).and_then(Value::as_str) == Some(&f.current),
                "目标与原文/上次写回不一致：{}",
                f.id
            );
            last.insert(f.id.clone(), next.clone().into());
            store[&f.id] = original.into();
            pending.insert(i, next);
        }
    }
    let mut changes = BTreeMap::new();
    if export {
        ensure!(total > 0, "未找到可导出的文本");
    } else {
        let mut by_doc = BTreeMap::<usize, Vec<(usize, String)>>::new();
        for (i, text) in pending {
            by_doc
                .entry(plan.fields[i].source)
                .or_default()
                .push((i, text));
        }
        for (source, edits) in by_doc {
            let original = &plan.docs[source];
            checked_game_file(&p.game, &original.path)?;
            let mut doc = Doc::load(original.path.clone(), original.kind)?;
            ensure!(
                doc.digest == original.digest,
                "导入期间源文件发生变化：{}",
                doc.path.display()
            );
            // Right-to-left edits keep original byte and event offsets stable.
            for (i, text) in edits.into_iter().rev() {
                let f = &plan.fields[i];
                apply(&mut doc, &f.dest, &text, &f.current).with_context(|| f.id.clone())?;
                total += 1;
            }
            changes.insert(doc.path.clone(), doc.encode()?);
        }
    }
    let cache_changes = store != old_store.0 || last != old_store.1;
    if cache_changes {
        store[APPLIED] = Value::Object(last);
        changes.insert(cache.clone(), serde_json::to_vec_pretty(&store)?);
    }
    ensure!(
        read_cache()? == cache_before,
        "任务期间 MV/MZ 原文快照已变化"
    );
    commit(changes)?;
    if export {
        if let Err(e) = engine::publish(p, &scripts_dir) {
            if cache_changes {
                if let Some(bytes) = cache_before {
                    atomic(&cache, |w| {
                        w.write_all(&bytes)?;
                        Ok(())
                    })?
                } else {
                    fs::remove_file(&cache)?
                }
            }
            return Err(e);
        }
    }
    out.status(&format!(
        "{}完成，{total} 条",
        if export {
            "导出文本"
        } else {
            "导入文本"
        }
    ));
    Ok(())
}
fn apply(doc: &mut Doc, dest: &Dest, text: &str, expected: &str) -> Result<()> {
    if let Dest::Slice { span, kind } = dest {
        let Payload::Text(raw) = &mut doc.content else {
            bail!("不是文本文件")
        };
        let part = match kind {
            Slice::Html => plugin::html_encode(text),
            Slice::Js(q) => plugin::quote(text, *q),
        };
        raw.replace_range(span.clone(), &part);
        return Ok(());
    }
    let Payload::Json { value, .. } = &mut doc.content else {
        bail!("不是 JSON 文件")
    };
    match dest {
        Dest::Plain(ptr) => *value.pointer_mut(ptr).context("目标字段不存在")? = text.into(),
        Dest::Body {
            list,
            first,
            count,
            code,
            ..
        } => {
            let a = value
                .pointer_mut(list)
                .and_then(Value::as_array_mut)
                .context("事件序列不存在")?;
            let source = &a[*first..*first + *count];
            let mut repl = Vec::new();
            for (i, line) in text.split('\n').enumerate() {
                let mut c = source.get(i).unwrap_or(&source[source.len() - 1]).clone();
                ensure!(
                    c["code"] == *code && c["parameters"][0].is_string(),
                    "缺少事件续行"
                );
                c["parameters"][0] = line.into();
                repl.push(c)
            }
            a.splice(*first..*first + *count, repl);
        }
        Dest::Tag { ptr, tag, name_pop } => {
            let field = value.pointer_mut(ptr).context("备注不存在")?;
            let s = field.as_str().context("备注不是文本")?;
            let range = plugin::tag_span(s, tag, *name_pop).context("备注标签已变化")?;
            ensure!(
                !text.contains('>') && (!name_pop || !text.contains([' ', '\t', '\n'])),
                "译文无法安全写入备注标签"
            );
            let mut new = s.to_owned();
            new.replace_range(range, text);
            *field = new.into();
        }
        Dest::Argument {
            list,
            index,
            key,
            quoted,
        } => {
            let a = value
                .pointer_mut(list)
                .and_then(Value::as_array_mut)
                .context("事件序列不存在")?;
            let raw = a[*index]["parameters"][3][key]
                .as_str()
                .context("命令参数不存在")?
                .to_owned();
            let encoded = plugin::encoded(text, *quoted)?;
            a[*index]["parameters"][3][key] = encoded.clone().into();
            for c in a
                .iter_mut()
                .skip(*index + 1)
                .take_while(|c| c["code"] == 657)
            {
                if let Some(params) = c["parameters"].as_array_mut() {
                    for p in params {
                        if let Some(s) = p.as_str() {
                            let new = if s.contains(&raw) {
                                s.replace(&raw, &encoded)
                            } else {
                                s.replace(expected, text)
                            };
                            *p = new.into()
                        }
                    }
                }
            }
        }
        Dest::Parameter {
            ptr, steps, quoted, ..
        } => {
            let v = value.pointer_mut(ptr).context("插件参数不存在")?;
            plugin::set_leaf(v, steps, &plugin::encoded(text, *quoted)?)?;
        }
        Dest::Slice { .. } => unreachable!(),
    }
    Ok(())
}
