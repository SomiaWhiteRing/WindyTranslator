//! Ordered project snapshots shared by the Rust backend and the legacy Python bindings.
use caseless::Caseless;
use indexmap::IndexMap;
use rayon::prelude::*;
use rayon::ThreadPool;
use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

fn pool() -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap()
    })
}

fn invalid(err: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}
fn missing(key: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, key.to_owned())
}

pub type Pair = (String, String);
type Files = IndexMap<String, Document>;
type Position = (usize, usize);

// Keep the original per-file JSON for the existing editor and save path. Only
// the fields needed by the progress list stay decoded in the native index.
struct Document {
    raw: Box<RawValue>,
    rows: IndexMap<String, Row>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Metadata {
    original_marker: Option<String>,
    text_to_translate: Option<String>,
    text: Option<String>,
    status: Option<String>,
    manual: Option<bool>,
    picture_id: Option<String>,
    picture_ref: Option<Pair>,
    picture_fit_width: Option<bool>,
    wolf_codes: Option<Value>,
    wolf_export_schema: Option<Value>,
}

#[derive(Default)]
struct Row {
    text: Option<String>,
    picture: Option<Box<Picture>>,
    wolf: Option<Box<(Value, Option<Value>)>>,
    is_picture: bool,
    is_rm3020: bool,
    is_wolf_logic: bool,
    success: bool,
    fallback: bool,
    layout: bool,
    manual: bool,
    fit: bool,
}

// Serde's default struct parser also accepts positional arrays. Translation
// metadata is a JSON object even when it has no recognized fields.
struct Record(Metadata);

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = Record;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a translation record")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Record, M::Error> {
                Metadata::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Record)
            }
        }
        d.deserialize_map(Object)
    }
}

struct Picture {
    id: String,
    owner: Option<Pair>,
}

impl Row {
    fn from_metadata(meta: Metadata, source: bool) -> Row {
        let marker = meta.original_marker.as_deref();
        let status = meta.status.as_deref();
        let is_picture = marker == Some("PictureText");
        let is_rm3020 = marker == Some("ManiacsStringVariable");
        let wolf = meta.wolf_codes.filter(|value| match value {
            Value::Object(o) => !o.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.is_empty(),
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::Null => false,
        });
        Row {
            text: if source {
                if is_picture || is_rm3020 || meta.picture_id.is_some() {
                    meta.text_to_translate
                } else {
                    None
                }
            } else {
                meta.text
            },
            picture: meta.picture_id.filter(|id| !id.is_empty()).map(|id| {
                Box::new(Picture {
                    id,
                    owner: meta.picture_ref,
                })
            }),
            wolf: wolf.map(|codes| Box::new((codes, meta.wolf_export_schema))),
            is_picture,
            is_rm3020,
            is_wolf_logic: marker == Some("WOLFLogic"),
            success: status == Some("success"),
            fallback: status == Some("fallback"),
            layout: status == Some("layout"),
            manual: meta.manual.unwrap_or(false),
            fit: meta.picture_fit_width.unwrap_or(false),
        }
    }

    // Mirrors _is_reusable_translation_result, including manual blank pictures.
    fn completed(&self, result: &Row) -> bool {
        if result.layout {
            return true;
        }
        result.success
            && result.text.as_ref().is_some_and(|s| {
                ((self.is_picture || self.is_rm3020) && result.manual)
                    || s.chars()
                        .any(|c| !c.is_whitespace() && !('\x1c'..='\x1f').contains(&c))
            })
            && (!result.is_wolf_logic || self.is_wolf_logic)
            && self
                .wolf
                .as_ref()
                .is_none_or(|w| w.1.is_some() && self.wolf == result.wolf)
    }
}

fn parse_file(name: String, raw: Box<RawValue>, source: bool) -> io::Result<(String, Document)> {
    if name.is_empty() {
        return Err(invalid("Empty script name"));
    }
    let records: IndexMap<String, Record> = serde_json::from_str(raw.get()).map_err(invalid)?;
    let rows = records
        .into_iter()
        .map(|(k, meta)| (k, Row::from_metadata(meta.0, source)))
        .collect();
    Ok((name, Document { raw, rows }))
}

fn load(path: PathBuf, source: bool) -> io::Result<Files> {
    let raw: IndexMap<String, Box<RawValue>> =
        serde_json::from_str(std::fs::read_to_string(&path)?.trim_start_matches('\u{feff}'))
            .map_err(invalid)?;
    // Collect into a Vec first so parallel parsing preserves JSON file order.
    let files: Vec<_> = raw.into_iter().collect();
    let docs: Vec<_> = files
        .into_par_iter()
        .map(|(name, data)| parse_file(name, data, source))
        .collect();
    docs.into_iter().collect()
}

pub struct Catalog {
    source: Arc<Files>,
    results: Files,
    references: Arc<OnceLock<IndexMap<String, Vec<Position>>>>,
}

pub type PictureRow<'a> = (&'a str, Option<&'a str>, bool, bool, bool, &'a str);

impl Catalog {
    fn picture_index(&self) -> &IndexMap<String, Vec<Position>> {
        self.references.get_or_init(|| {
            let mut refs: IndexMap<String, Vec<Position>> = IndexMap::new();
            let mut owners = HashSet::new();
            for (fi, doc) in self.source.values().enumerate() {
                for (ri, row) in doc.rows.values().enumerate() {
                    if let Some(pic) = &row.picture {
                        let pairs = refs.entry(pic.id.clone()).or_default();
                        pairs.push((fi, ri));
                        if pic.owner.is_none() && owners.insert(&pic.id) {
                            pairs.rotate_right(1);
                        }
                    }
                }
            }
            refs
        })
    }

    fn files(&self, results: bool) -> &Files {
        if results {
            &self.results
        } else {
            &self.source
        }
    }
    pub fn completed(&self, name: &str, key: &str) -> bool {
        self.source
            .get(name)
            .and_then(|d| d.rows.get(key))
            .is_some_and(|r| r.completed(self.result(name, key)))
    }

    /// User-visible prose; transport/occurrence identifiers stay private to the catalog.
    pub fn original<'a>(&'a self, name: &str, key: &'a str) -> &'a str {
        self.source.get(name).and_then(|doc| doc.rows.get(key))
            .and_then(|row| row.text.as_deref()).unwrap_or(key)
    }

    fn result(&self, name: &str, key: &str) -> &Row {
        static EMPTY: std::sync::LazyLock<Row> = std::sync::LazyLock::new(Row::default);
        self.results
            .get(name)
            .and_then(|doc| doc.rows.get(key))
            .unwrap_or(&EMPTY)
    }
}

impl Catalog {
    pub fn new(source: PathBuf, results: Option<PathBuf>) -> io::Result<Self> {
        pool().install(|| {
            let (src, out) = rayon::join(
                || load(source, true),
                || {
                    results
                        .map(|p| load(p, false))
                        .unwrap_or_else(|| Ok(Files::new()))
                },
            );
            Ok(Self {
                source: Arc::new(src?),
                references: Arc::default(),
                results: out?,
            })
        })
    }

    pub fn with_results(&self, path: PathBuf) -> io::Result<Self> {
        let results = pool().install(|| load(path, false))?;
        Ok(Self {
            source: self.source.clone(),
            references: self.references.clone(),
            results,
        })
    }

    pub fn names(&self, results: bool) -> Vec<&str> {
        self.files(results).keys().map(String::as_str).collect()
    }

    pub fn document(&self, results: bool, name: &str) -> io::Result<&str> {
        self.files(results)
            .get(name)
            .map(|d| d.raw.get())
            .ok_or_else(|| missing(name))
    }

    pub fn pictures(&self) -> Vec<PictureRow<'_>> {
        self.picture_index()
            .iter()
            .map(|(id, pairs)| {
                let (fi, ri) = pairs[0];
                let (name, file) = self.source.get_index(fi).unwrap();
                let (key, source) = file.rows.get_index(ri).unwrap();
                let result = self.result(name, key);
                (
                    id.as_str(),
                    result.text.as_deref(),
                    result.fit,
                    result.layout,
                    source.completed(result),
                    source.text.as_deref().unwrap_or_default(),
                )
            })
            .collect()
    }

    pub fn references(&self, id: &str) -> io::Result<Vec<(&str, &str)>> {
        let positions = self.picture_index().get(id).ok_or_else(|| missing(id))?;
        Ok(positions
            .iter()
            .map(|&(fi, ri)| {
                let (name, file) = self.source.get_index(fi).unwrap();
                (name.as_str(), file.rows.get_index(ri).unwrap().0.as_str())
            })
            .collect())
    }

    pub fn scripts(&self, ids: Vec<String>) -> Vec<&str> {
        let refs = self.picture_index();
        let mut selected = vec![false; self.source.len()];
        for id in ids {
            if let Some(positions) = refs.get(&id) {
                for &(fi, _) in positions {
                    selected[fi] = true;
                }
            }
        }
        self.source
            .keys()
            .zip(selected)
            .filter_map(|(name, used)| used.then_some(name.as_str()))
            .collect()
    }

    pub fn progress(
        &self,
        groups: HashMap<String, String>,
        labels: HashMap<String, String>,
        excluded: HashSet<String>,
        pictures: HashMap<String, String>,
        issues: HashMap<Pair, String>,
    ) -> io::Result<Progress> {
        let inputs = ProgressInputs {
            excluded,
            pictures,
            issues: issues
                .iter()
                .map(|((file, key), text)| ((file.as_str(), key.as_str()), text.as_str()))
                .collect(),
        };
        let mut members: IndexMap<&str, Vec<usize>> = IndexMap::new();
        for (i, name) in self.source.keys().enumerate() {
            let group = groups.get(name).ok_or_else(|| missing(name))?;
            members.entry(group).or_default().push(i);
        }
        let members: Vec<_> = members.into_iter().collect();
        let sections: Vec<_> = pool().install(|| {
            members
                .into_par_iter()
                .map(|(group, files)| {
                    let label = labels.get(group).ok_or_else(|| missing(group))?;
                    self.section(group, label, files, &inputs)
                        .map(|s| (group.to_owned(), s))
                })
                .collect()
        });
        Ok(Progress {
            source: self.source.clone(),
            sections: sections.into_iter().collect::<io::Result<_>>()?,
        })
    }
}

struct ProgressInputs<'a> {
    excluded: HashSet<String>,
    pictures: HashMap<String, String>,
    issues: HashMap<(&'a str, &'a str), &'a str>,
}

impl Catalog {
    fn section(
        &self,
        group: &str,
        label: &str,
        files: Vec<usize>,
        inputs: &ProgressInputs<'_>,
    ) -> io::Result<Section> {
        let mut section = Section::default();
        let mut text = format!("{group}\n{label}");
        for fi in files {
            let (name, doc) = self.source.get_index(fi).unwrap();
            for (ri, (key, row)) in doc.rows.iter().enumerate() {
                if row
                    .picture
                    .as_ref()
                    .is_some_and(|p| inputs.excluded.contains(&p.id))
                {
                    continue;
                }
                // Repeated picture references have their own position and original,
                // but share status, translation and drafts with the canonical row.
                let owner = row.picture.as_ref().and_then(|p| p.owner.as_ref());
                let (file, entry, meta) = if let Some((f, k)) = owner {
                    let Some(meta) = self.source.get(f).and_then(|d| d.rows.get(k)) else {
                        return Err(invalid("Missing picture reference"));
                    };
                    (f, k, meta)
                } else {
                    (name, key, row)
                };
                let result = self.result(file, entry);
                let issue = inputs.issues.get(&(file.as_str(), entry.as_str())).copied();
                if meta.completed(result) {
                    match meta
                        .picture
                        .as_ref()
                        .and_then(|p| inputs.pictures.get(&p.id))
                        .map(String::as_str)
                    {
                        Some("issue") => section.issues += 1,
                        Some("pending") => section.pending = true,
                        _ => section.done += 1,
                    }
                } else if result.fallback || issue.is_some() {
                    section.issues += 1;
                } else {
                    section.new.push((fi, ri));
                }
                section.entries.push((fi, ri));
                let original = row.text.as_deref().unwrap_or(key);
                for field in [
                    name.as_str(),
                    original,
                    issue.or(result.text.as_deref()).unwrap_or_default(),
                ] {
                    text.push('\n');
                    text.push_str(field);
                }
            }
        }
        section.search = text.chars().default_case_fold().collect();
        Ok(section)
    }
}

#[derive(Default)]
struct Section {
    entries: Vec<Position>,
    new: Vec<Position>,
    issues: usize,
    done: usize,
    pending: bool,
    search: String,
}

pub struct Progress {
    source: Arc<Files>,
    sections: IndexMap<String, Section>,
}

impl Progress {
    fn pair(&self, (fi, ri): Position, canonical: bool) -> (&str, &str) {
        let (name, file) = self.source.get_index(fi).unwrap();
        let (key, row) = file.rows.get_index(ri).unwrap();
        if canonical {
            if let Some((f, k)) = row.picture.as_ref().and_then(|p| p.owner.as_ref()) {
                return (f, k);
            }
        }
        (name, key)
    }
}

impl Progress {
    pub fn pairs(&self, group: &str) -> io::Result<Vec<(&str, &str)>> {
        let section = self.sections.get(group).ok_or_else(|| missing(group))?;
        Ok(section
            .entries
            .iter()
            .map(|&pos| self.pair(pos, false))
            .collect())
    }

    pub fn new_pairs(&self, groups: Vec<String>) -> Vec<(&str, &str)> {
        groups
            .iter()
            .filter_map(|g| self.sections.get(g))
            .flat_map(|s| s.new.iter().map(|&pos| self.pair(pos, true)))
            .collect()
    }

    pub fn summary(&self, drafts: HashSet<Pair>) -> Vec<(&str, usize, usize, usize, bool, bool)> {
        let drafts: HashSet<_> = drafts
            .iter()
            .map(|(f, k)| (f.as_str(), k.as_str()))
            .collect();
        self.sections
            .iter()
            .filter(|(_, s)| !s.entries.is_empty())
            .map(|(name, s)| {
                let available = s
                    .new
                    .iter()
                    .any(|&pos| !drafts.contains(&self.pair(pos, true)));
                (
                    name.as_str(),
                    s.done,
                    s.issues,
                    s.entries.len(),
                    available,
                    s.pending && s.new.is_empty(),
                )
            })
            .collect()
    }

    pub fn search(&self, query: &str) -> Vec<String> {
        self.sections
            .iter()
            .filter(|(_, s)| !s.entries.is_empty() && s.search.contains(query))
            .map(|(name, _)| name.clone())
            .collect()
    }
}

pub fn picture_blocks(
    path: &std::path::Path,
    multiline: &HashSet<String>,
) -> io::Result<Vec<(String, String)>> {
    let bytes = std::fs::read(path)?;
    let decoded = String::from_utf8_lossy(&bytes);
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    let normalized;
    let text = if text.contains('\r') {
        normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        text
    };
    let lines: Vec<_> = text.split_terminator('\n').collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let Some((marker, _)) = line
            .trim()
            .strip_prefix('#')
            .and_then(|s| s.split_once('#'))
        else {
            continue;
        };
        if marker == "PictureText" {
            let invalid_header = || invalid(format!("Invalid PictureText header at line {i}"));
            let (count, id) = line
                .strip_prefix("#PictureText# ")
                .and_then(|s| s.split_once(' '))
                .ok_or_else(invalid_header)?;
            if count.starts_with('0')
                || !count.bytes().all(|c| c.is_ascii_digit())
                || id.is_empty()
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                return Err(invalid_header());
            }
            let end = count
                .parse::<usize>()
                .ok()
                .and_then(|n| i.checked_add(n))
                .filter(|n| lines.get(*n) == Some(&"##"))
                .ok_or_else(|| invalid(format!("Incomplete PictureText block at line {i}")))?;
            blocks.push((id.to_owned(), lines[i..end].join("\n")));
            i = end + 1;
        } else if multiline.contains(marker)
            || marker == "Choice"
            || marker.starts_with("PluginCommand_")
        {
            while i < lines.len() && lines[i].trim() != "##" {
                i += 1;
            }
            i += 1;
        } else if !marker.is_empty() {
            i += 1;
        }
    }
    Ok(blocks)
}
