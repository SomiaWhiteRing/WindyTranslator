use crate::{scripts, storage::*};
use anyhow::{ensure, Result};
use caseless::Caseless;
use rayon::prelude::*;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::PathBuf,
};
use windy_project_index::{Catalog, Pair, Progress};

pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn fold(v: &str) -> String {
    v.chars().default_case_fold().collect()
}
pub fn map(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}
pub fn reuse(row: &mut Value, meta: &Value, text: &str, manual: bool) {
    if !row.is_object() {
        *row = json!({})
    }
    row["text"] = text.into();
    row["status"] = "success".into();
    row["failure_context"] = Value::Null;
    row.as_object_mut().unwrap().remove("layout_placement");
    if manual {
        row["manual"] = true.into()
    } else {
        row.as_object_mut().unwrap().remove("manual");
    }
    for k in [
        "original_marker",
        "speaker_id",
        "picture_type",
        "picture_id",
        "picture_source_receipt",
        "rm3020_receipt",
        "wolf_codes",
        "wolf_export_schema",
    ] {
        if let Some(val) = meta.get(k) {
            row[k] = val.clone();
        }
    }
    if row.get("original_marker").is_none() {
        row["original_marker"] = "UnknownMarker".into();
    }
    if row.get("speaker_id").is_none() {
        row["speaker_id"] = Value::Null;
    }
    if meta.get("picture_id").is_some() {
        row["original_text"] = meta["text_to_translate"].clone();
    }
}
pub fn pair(file: &str, key: &str, m: &Value) -> Pair {
    if let [a, b] = list(&m["picture_ref"]) {
        (s(a).into(), s(b).into())
    } else {
        (file.into(), key.into())
    }
}
pub fn document(cat: &Catalog, results: bool, file: &str) -> Result<Value> {
    match cat.document(results, file) {
        Ok(raw) => Ok(serde_json::from_str(raw)?),
        Err(_) if results => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}
/// Independent scan observations carry no editing, translation or write authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadHint { Whole, Limited, Layer, Other }
impl ReadHint {
    pub(crate) fn from_candidate(v: &Value) -> Option<Self> {
        match v["origin"].as_str()? {
            "supplemental-truecolor" if v["measured_source_faces"] == json!([0, 1, 2, 3, 4]) => Some(Self::Whole),
            "supplemental-truecolor" => Some(Self::Limited),
            "supplemental-isolated-palette" => Some(Self::Layer),
            origin if origin.starts_with("supplemental-") => Some(Self::Other),
            _ => None,
        }
    }
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Self::Whole => "完整文字带·只读",
            Self::Limited => "文字带·缺字体对照·只读",
            Self::Layer => "色层片段·只读",
            Self::Other => "补读·只读",
        }
    }
    fn state(self) -> &'static str {
        match self {
            Self::Whole => "source-readonly",
            Self::Limited => "source-limited-fonts",
            Self::Layer => "source-layer",
            Self::Other => "hint",
        }
    }
}

pub struct Album {
    pub stale: bool,
    pub layout: Value,
    pub records: Value,
    pub decisions: Value,
    pub placements: Value,
    pub editor: Value,
    pub names: Value,
    pub grouped: BTreeMap<String, Vec<String>>,
    pub problems: HashMap<String, String>,
    pub values: HashMap<String, String>,
    pub fit: HashSet<String>,
    pub live: HashMap<String, String>,
    pub loaded: bool,
    pub conflicts: HashSet<String>,
}
impl Album {
    fn load(p: &Paths) -> Result<Self> {
        let folder = p.scripts.join("PictureText");
        let layout_path = folder.join("layout.json");
        let layout = object(&layout_path)?;
        let active = crate::legacy_picture::runtime::active_layout(&layout);
        let stale = layout_path.is_file() && !active;
        // A previous schema has no current field/write authority. Do not
        // consume its assets, decisions, placements or old inventory.
        let (layout, records, editor, decisions, placements, names) = if active {
            (
                layout,
                object(&p.pictures.join("inventory.json"))?,
                object(&folder.join("editor.json"))?,
                object(&p.pictures.join("decisions_v3.json"))?,
                object(&folder.join("placements.json"))?,
                object(&p.pictures.join("filenames_v3.json"))?,
            )
        } else {
            (
                json!({}),
                json!({}),
                json!({}),
                json!({}),
                json!({}),
                json!({}),
            )
        };
        let fit = list(&editor["fit_width"])
            .iter()
            .map(|v| s(v).to_owned())
            .collect();
        let mut grouped = BTreeMap::<String, Vec<String>>::new();
        for (id, r) in map(&layout["assets"]) {
            let file = s(&r["file"]);
            child(&p.pictures, file)?;
            grouped.entry(file.into()).or_default().push(id.clone());
        }
        Ok(Self {
            stale,
            layout,
            records,
            decisions,
            placements,
            names,
            editor,
            grouped,
            fit,
            values: HashMap::new(),
            problems: HashMap::new(),
            live: HashMap::new(),
            loaded: false,
            conflicts: HashSet::new(),
        })
    }
    pub fn choice(&self, name: &str) -> &str {
        let d = &self.decisions[name];
        if d.is_object()
            && ["source", "grid", "frames", "numbers"]
                .iter()
                .any(|k| d["base"].get(k) != self.records[name].get(k))
        {
            return "changed";
        }
        s(&d["action"])
    }
    pub fn state(&self, name: &str) -> &str {
        let choice = self.choice(name);
        if matches!(choice, "keep" | "ignore" | "external" | "changed") {
            return choice;
        }
        let record = &self.records[name];
        if let Some(issue) = record["issue"].as_str() {
            return issue;
        }
        let hints = list(&record["candidates"]);
        // Hints from the old reader retain their old precedence. Optional
        // evidence must never cover an existing issue, pending edit or owner.
        if hints.iter().any(|c| c["blocking"] == true && ReadHint::from_candidate(c).is_none()) {
            return if hints.iter().any(|c| c["reason"] == "reading") {
                "reading"
            } else {
                "partial"
            };
        }
        if !list(&self.decisions[name]["awaiting"]).is_empty() {
            return "replaced";
        }
        let result = s(&record["result"][0]);
        if result == "mixed" {
            return "mixed";
        }
        if result == "skip"
            || self
                .grouped
                .get(name)
                .is_some_and(|keys| keys.iter().any(|id| self.problems.contains_key(id)))
        {
            return "error";
        }
        if let Some(keys) = self.grouped.get(name) {
            return if keys
                .iter()
                .all(|k| self.value(k) != s(&self.layout["assets"][k]["text"]))
            {
                "translated"
            } else {
                "fields"
            };
        }
        if let Some(kind) = hints.first().and_then(ReadHint::from_candidate) {
            if hints.iter().all(|c| ReadHint::from_candidate(c) == Some(kind)) {
                return kind.state();
            }
        }
        if !hints.is_empty() {
            "hint"
        } else {
            "empty"
        }
    }
    pub fn value<'a>(&'a self, id: &str) -> &'a str {
        self.values
            .get(id)
            .map(String::as_str)
            .unwrap_or_else(|| s(&self.layout["assets"][id]["text"]))
    }
    fn index(&mut self, c: &Catalog) -> Result<(HashSet<String>, HashMap<String, String>)> {
        let mut excluded = HashSet::new();
        let mut states = HashMap::new();
        let mut doc = (String::new(), Value::Null);
        for (id, text, fit, layout, completed, original) in c.pictures() {
            if self.layout["assets"].get(id).is_none() {
                // Old picture blocks remain inert drafts in the ordinary
                // catalog, not live translation or write authority.
                excluded.insert(id.to_owned());
                continue;
            }
            let region = &self.layout["assets"][id];
            let file = s(&region["file"]);
            if matches!(
                self.choice(file),
                "keep" | "ignore" | "external" | "changed"
            ) {
                excluded.insert(id.to_owned());
            }
            if self.editor.get("fit_width").is_none() && fit {
                self.fit.insert(file.into());
            }
            if self.editor["released"] != true {
                if let Some(t) = text {
                    self.values.insert(id.into(), t.into());
                }
            }
            if !completed {
                continue;
            }
            let entry = &self.records[file]["writeback"][id];
            let t = text.unwrap_or_default();
            let mut problem = None;
            if entry.is_array()
                && entry[0] == t
                && entry[1] == self.fit.contains(file)
                && entry[2] == self.placements[id]
            {
                problem = Some(s(&entry[3][2]).to_owned());
            } else if layout {
                let (f, k) = c.references(id)?[0];
                if doc.0 != f {
                    doc = (f.into(), document(c, true, f)?);
                }
                if doc.1[k]["layout_placement"] == self.placements[id] {
                    problem = Some(s(&doc.1[k]["failure_context"]).to_owned());
                }
            }
            if let Some(msg) = problem {
                if !msg.is_empty() {
                    self.problems.insert(id.into(), msg);
                    states.insert(id.into(), "issue".into());
                }
            } else if t != original || !entry.is_null() {
                states.insert(id.into(), "pending".into());
            }
        }
        self.grouped.retain(|_, ids| {
            ids.retain(|id| c.references(id).is_ok());
            !ids.is_empty()
        });
        Ok((excluded, states))
    }
    pub fn read_scripts(&mut self, p: &Paths, c: &Catalog) -> Result<()> {
        if self.loaded {
            return Ok(());
        }
        self.read_scripts_for(p, c, self.grouped.len())
    }
    pub fn read_scripts_for(&mut self, p: &Paths, c: &Catalog, limit: usize) -> Result<()> {
        let names = c.scripts(
            self.grouped
                .values()
                .take(limit)
                .flatten()
                .cloned()
                .collect(),
        );
        let multiline = [
            "Message",
            "StringPicture",
            "ScrollText",
            "WOLFText",
            "WOLFLogic",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let rows: Vec<_> = names
            .par_iter()
            .map(|name| -> Result<_> {
                Ok(windy_project_index::picture_blocks(
                    &child(&p.scripts, name)?,
                    &multiline,
                )?)
            })
            .collect::<Result<_>>()?;
        let mut texts = HashMap::new();
        for (id, text) in rows.into_iter().flatten() {
            if text == self.layout["assets"][&id]["text"] {
                continue;
            }
            if let Some(old) = texts.insert(id.clone(), text.clone()) {
                if text != old {
                    self.conflicts.insert(id.clone());
                    self.problems.insert(
                        id.clone(),
                        "同一图片在多个引用处的译文不一致，请统一译文。".into(),
                    );
                    texts.insert(id, old.min(text));
                }
            }
        }
        self.values.extend(texts.clone());
        self.live = texts;
        self.loaded = limit >= self.grouped.len();
        Ok(())
    }
}

pub struct Project {
    pub paths: Paths,
    pub catalog: Catalog,
    pub progress: Progress,
    pub album: Album,
    labels: HashMap<String, String>,
    pub missing: Value,
    pub(crate) supplement_origin: Value,
    pub states: HashMap<String, String>,
    pub issues: HashMap<Pair, (String, String)>,
    pub query: String,
    pub drafts: HashMap<Pair, String>,
}
impl Project {
    pub fn open(p: &Paths) -> Result<Self> {
        let (catalog, album) = rayon::join(
            || {
                Catalog::new(
                    p.source.clone(),
                    p.output.is_file().then(|| p.output.clone()),
                )
            },
            || Album::load(p),
        );
        let catalog = catalog?;
        let mut album = album?;
        let (excluded, states) = album.index(&catalog)?;
        let summary =
            object(&p.output.with_file_name("translation_run_summary.jsonl")).unwrap_or_default();
        let mut issues = HashMap::new();
        for (file, entries) in map(&summary["pending_review"]) {
            for (key, v) in map(entries) {
                if catalog.completed(file, key) {
                    continue;
                }
                let draft = s(&v["draft"]);
                issues.insert(
                    (file.clone(), key.clone()),
                    (
                        if draft.trim().is_empty() || draft.contains("[[C") || draft.contains("[[W")
                        {
                            catalog.original(file, key).to_owned()
                        } else {
                            draft.into()
                        },
                        s(&v["reason"]).into(),
                    ),
                );
            }
        }
        let inventory = crate::supplement::current(p)?;
        let mut groups = HashMap::new();
        let mut labels = HashMap::new();
        for file in catalog.names(false) {
            let lower = file.replace('\\', "/").to_lowercase();
            let (group, title) = if p.engine != Engine::Rm {
                (file.to_owned(), "")
            } else if lower.starts_with("map")
                && lower.ends_with(".txt")
                && lower[3..lower.len() - 4]
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            {
                (
                    format!("{}.lmu", &file[..file.len() - 4]),
                    s(&inventory["maps"][&lower]),
                )
            } else {
                match lower.as_str() {
                    "database/maptree.txt" => ("RPG_RT.lmt".into(), "地图树"),
                    "title.txt" => ("RPG_RT.ini".into(), "游戏配置"),
                    _ if lower.starts_with("database/") => ("RPG_RT.ldb".into(), "数据库"),
                    _ => (file.into(), ""),
                }
            };
            labels.insert(group.clone(), title.into());
            groups.insert(file.to_owned(), group);
        }
        let progress = catalog.progress(
            groups,
            labels.clone(),
            excluded,
            states.clone(),
            issues
                .iter()
                .map(|(k, v)| (k.clone(), v.0.clone()))
                .collect(),
        )?;
        Ok(Self {
            paths: p.clone(),
            catalog,
            progress,
            album,
            labels,
            states,
            issues,
            query: String::new(),
            drafts: HashMap::new(),
            missing: inventory["missing"].clone(),
            supplement_origin: inventory["origin"].clone(),
        })
    }
    pub fn summary(&self) -> Value {
        let hits = if self.query.is_empty() {
            None
        } else {
            Some(
                self.progress
                    .search(&fold(&self.query))
                    .into_iter()
                    .collect::<HashSet<_>>(),
            )
        };
        let mut rows = self.progress.summary(self.drafts.keys().cloned().collect());
        rows.sort_by_key(|x| x.0);
        let groups: Vec<_> = rows
            .into_iter()
            .filter(|r| hits.as_ref().is_none_or(|h| h.contains(r.0)))
            .map(|(name, n, issues, total, available, pending)| {
                json!([
                    name,
                    self.labels[name],
                    n,
                    issues,
                    total,
                    available,
                    pending
                ])
            })
            .collect();
        json!({"event":"progress","groups":groups,"query":self.query,"pictures":self.album.layout.get("assets").is_some(),"visible":true,"missing":map(&self.missing).next().is_some()})
    }
    pub fn persist(
        &self,
        edits: &HashMap<Pair, String>,
        places: Option<&Value>,
        widths: &HashMap<String, bool>,
    ) -> Result<()> {
        let p = &self.paths;
        let _lock = p.lock()?;
        let mut output = object(&p.output)?;
        let mut docs = HashMap::new();
        let mut changes = BTreeMap::new();
        let mut pics = HashMap::new();
        let mut affected = HashSet::new();
        let mut fit = self.album.fit.clone();
        for ((name, key), text) in edits {
            if !docs.contains_key(name) {
                docs.insert(name, document(&self.catalog, false, name)?);
            }
            let meta = &docs[name][key];
            ensure!(meta.is_object(), "原文已变更");
            let row = &mut output[name][key];
            reuse(row, meta, text, true);
            if let Some(id) = meta["picture_id"].as_str() {
                let r = &self.album.layout["assets"][id];
                if r["kind"] == "banner" {
                    row["picture_fit_width"] = fit.contains(s(&r["file"])).into();
                }
                pics.insert(id.into(), text.clone());
                for (f, _) in self.catalog.references(id)? {
                    affected.insert(f);
                }
            }
        }
        for (name, flag) in widths {
            if *flag {
                fit.insert(name.clone());
            } else {
                fit.remove(name);
            }
            for id in self.album.grouped.get(name).into_iter().flatten() {
                let (f, k) = self.catalog.references(id)?[0];
                if output[f][k].is_object() {
                    output[f][k]["picture_fit_width"] = (*flag).into();
                }
            }
        }
        for name in affected {
            let path = child(&p.scripts, name)?;
            let src = fs::read_to_string(&path)?;
            let raw = src.trim_start_matches('\u{feff}');
            let blocks = scripts::parse(raw, false)?;
            let (mut next, changed) = scripts::patch(raw, &blocks, &Value::Null, &pics)?;
            ensure!(changed > 0, "{name} 缺少图片文字块");
            if raw.len() != src.len() {
                next.insert(0, '\u{feff}');
            }
            changes.insert(path, next.into_bytes());
        }
        if !pics.is_empty() || !widths.is_empty() {
            let mut editor = self.album.editor.clone();
            editor["fit_width"] = json!(fit.into_iter().collect::<std::collections::BTreeSet<_>>());
            editor["result_file"] = "translation_translated.json".into();
            changes.insert(
                p.scripts.join("PictureText/editor.json"),
                serde_json::to_vec_pretty(&editor)?,
            );
        }
        if let Some(value) = places.filter(|v| **v != self.album.placements) {
            for folder in [&p.scripts, &p.game.join("StringScripts_Origin")] {
                if folder.join("PictureText").is_dir() {
                    changes.insert(
                        folder.join("PictureText/placements.json"),
                        serde_json::to_vec_pretty(value)?,
                    );
                }
            }
        }
        if !edits.is_empty() || !widths.is_empty() {
            let csv_path = p.output.with_file_name("fallback_corrections.csv");
            if csv_path.is_file() {
                let mut reader = csv::ReaderBuilder::new()
                    .has_headers(false)
                    .flexible(true)
                    .from_path(&csv_path)?;
                let mut writer = csv::WriterBuilder::new()
                    .flexible(true)
                    .quote_style(csv::QuoteStyle::Always)
                    .terminator(csv::Terminator::CRLF)
                    .from_writer(vec![0xef, 0xbb, 0xbf]);
                let mut changed = false;
                for row in reader.records() {
                    let row = row?;
                    if row.len() >= 2 && edits.contains_key(&(row[0].into(), row[1].into())) {
                        changed = true;
                        continue;
                    }
                    writer.write_record(&row)?;
                }
                if changed {
                    changes.insert(csv_path, writer.into_inner()?);
                }
            }
            changes.insert(p.output.clone(), serde_json::to_vec_pretty(&output)?);
        }
        commit(changes)
    }
}

pub fn commit(changes: BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    let mut previous: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    let originals = changes
        .keys()
        .map(|p| {
            if p.try_exists()? {
                fs::read(p).map(Some)
            } else {
                Ok(None)
            }
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    for ((path, data), old) in changes.into_iter().zip(originals) {
        if old.as_ref() == Some(&data) {
            continue;
        }
        if let Err(error) = atomic(&path, |w| {
            w.write_all(&data)?;
            Ok(())
        }) {
            for (p, b) in previous.iter().rev() {
                if let Some(v) = b {
                    atomic(p, |w| {
                        w.write_all(v)?;
                        Ok(())
                    })?;
                } else {
                    fs::remove_file(p)?;
                }
            }
            return Err(error);
        }
        previous.push((path, old));
    }
    Ok(())
}
