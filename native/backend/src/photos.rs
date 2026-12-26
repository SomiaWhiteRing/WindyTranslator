use super::*;
use crate::legacy_picture::{native_source::SourceRaster, native_source_types::Rect, runtime};
use crate::raster::{self, num, rect, Glyphs, Raster};
use indexmap::IndexMap;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const LABELS: [(&str, &str); 26] = [
    ("missing-reference", "脚本缺少图片文字"),
    ("source-layer", "仅识别此色层，非整行"),
    ("source-limited-fonts", "字模吻合，缺完整字体对照"),
    ("source-readonly", "文字已读，不可自动写回"),
    ("partial", "可能漏字"),
    ("replaced", "有新文字未翻译"),
    ("conflict", "同一处有不同译文"),
    ("changed", "图片已变更"),
    ("no-original", "缺少原图备份"),
    ("source-missing", "文件缺失"),
    ("source-modified", "外部修改"),
    ("mixed", "部分写入"),
    ("single-cell", "单个字符"),
    ("empty", "未识别到文字"),
    ("fields", "待翻译"),
    ("translated", "已填译文"),
    ("hint", "疑似文字"),
    ("reading", "核对原文"),
    ("decode", "读取失败"),
    ("invalid-grid", "分帧方式不一致"),
    ("grid-size", "图片无法等分"),
    ("runtime", "运行时字库"),
    ("external", "手动修图"),
    ("keep", "保留当前"),
    ("ignore", "非文字"),
    ("error", "导入问题"),
];
const PENDING: [&str; 12] = [
    "error",
    "mixed",
    "changed",
    "decode",
    "invalid-grid",
    "grid-size",
    "reading",
    "partial",
    "source-readonly",
    "source-limited-fonts",
    "replaced",
    "external",
];
const KINDS: [&str; 7] = [
    "",
    "待翻译",
    "已填译文",
    "未保存",
    "待确认",
    "部分写入",
    "无法导入",
];
const ALIGN: [&str; 3] = ["left", "center", "right"];
const ACTIONS: [(&str, &str); 6] = [
    ("write", "写入"),
    ("mixed", "部分写入"),
    ("restore", "恢复"),
    ("keep", "保留当前"),
    ("skip", "跳过"),
    ("none", "不改动"),
];
fn label(state: &str) -> &str {
    LABELS
        .iter()
        .chain(&ACTIONS)
        .find(|a| a.0 == state)
        .map(|t| t.1)
        .unwrap_or(state)
}
fn pending(state: &str) -> bool {
    PENDING.contains(&state)
}
pub(crate) fn bounds(r: &Value) -> [i32; 4] {
    let scale = num(&r["scale"]).max(1);
    let (x, y) = (num(&r["x"]), num(&r["y"]));
    [x, y, x + num(&r["width"]), y + num(&r["height"])].map(|i| i * scale)
}
fn actual<'a>(p: &'a Project, n: &'a str) -> &'a str {
    p.album.names[n].as_str().unwrap_or(n)
}
fn short(p: &Project, n: &str, txt: &str) -> String {
    txt.strip_prefix(n)
        .or_else(|| txt.strip_prefix(actual(p, n)))
        .unwrap_or(txt)
        .trim_start_matches([' ', ':', '：'])
        .into()
}
pub enum Effect {
    None,
    Saved,
    Close,
}
// All motion is measured from the press, so rounding, frame edges and skipped
// preview updates cannot accumulate drift. No edges means move the whole box.
struct BoxDrag {
    area: [i32; 4],
    edges: Vec<usize>,
    original: Value,
}

impl BoxDrag {
    fn moved(&self, region: &Value, size: [i32; 2], delta: [f64; 2]) -> [i32; 4] {
        let scale = num(&region["scale"]).max(1);
        let columns = num(&region["grid"][0]).max(1);
        let rows = num(&region["grid"][1]).max(1);
        let frame = num(&region["frame"]).max(1) - 1;
        let mut area = self.area;
        for axis in 0..2 {
            let cell = size[axis] / scale / [columns, rows][axis];
            let min = [frame % columns, frame / columns][axis] * cell;
            let max = min + cell;
            let (lo, hi) = (self.area[axis], self.area[axis + 2]);
            let shift = (delta[axis] / f64::from(scale)).round() as i32;
            if self.edges.is_empty() {
                if hi - lo <= cell {
                    let distance = shift.clamp(min - lo, max - hi);
                    area[axis] += distance;
                    area[axis + 2] += distance;
                }
            } else if self.edges.contains(&axis) && hi > min {
                area[axis] = lo.saturating_add(shift).clamp(min, hi - 1);
            } else if self.edges.contains(&(axis + 2)) && lo < max {
                area[axis + 2] = hi.saturating_add(shift).clamp(lo + 1, max);
            }
        }
        area
    }
}

/// Display evidence retains its provenance even after sorting or multi-select.
/// A supplemental observation is never an implicit input to manual correction.
struct ReviewField {
    id: String,
    area: [i32; 4],
    text: String,
    readonly_tag: Option<&'static str>,
}
impl ReviewField {
    fn formal(id: &str, region: &Value) -> Self {
        Self {
            id: id.to_owned(),
            area: bounds(region),
            text: crate::legacy_picture::selection::reading(region)
                .unwrap_or_else(|_| raster::strip_colors(s(&region["text"]))),
            readonly_tag: None,
        }
    }
    fn candidate(v: &Value) -> Option<Self> {
        Some(Self {
            id: String::new(),
            area: serde_json::from_value(v["box"].clone()).ok()?,
            text: s(&v["text"]).to_owned(),
            readonly_tag: ReadHint::from_candidate(v).map(ReadHint::tag),
        })
    }
}

pub struct Editor {
    name: String,
    key: String,
    ids: Vec<String>,
    visible: Vec<String>,
    mode: i32,
    page: i32,
    query: String,
    category: usize,
    kind: usize,
    pin: bool,
    drafts: HashMap<String, String>,
    places: Value,
    widths: HashMap<String, bool>,
    hidden: HashSet<String>,
    drag: Option<BoxDrag>,
    image_size: [i32; 2],
    glyphs: Glyphs,
    verified: Option<runtime::VerifiedCatalog>,
    multi: BTreeSet<String>,
    selected: BTreeSet<usize>,
    fields: Vec<ReviewField>,
    text: String,
    selection: Option<[i32; 4]>,
    restore: bool,
    plan: HashMap<String, (&'static str, String)>,
    notice: String,
    errors: HashMap<String, String>,
    pending: usize,
    modules: PathBuf,
    edits: Vec<correction::ManualEdit>,
    original_text: String,
}
impl Editor {
    pub fn open(
        p: &mut Project,
        modules: &Path,
        enc: &str,
        lang: &str,
        result: bool,
    ) -> Result<Self> {
        ensure!(!p.album.stale, "旧图片布局已失效，请重新导出图片文字");
        if !p.album.loaded
            && !result
            && p.album.grouped.len() > 14
            && !std::env::args_os().any(|v| v == "--stdio")
        {
            p.album.read_scripts_for(&p.paths, &p.catalog, 14)?;
        } else {
            p.album.read_scripts(&p.paths, &p.catalog)?;
        }
        let page = if result {
            1
        } else if p.album.grouped.is_empty() {
            2
        } else {
            0
        };
        Ok(Self {
            name: String::new(),
            key: String::new(),
            ids: vec![],
            visible: vec![],
            mode: if page == 0 { 2 } else { 0 },
            page,
            query: String::new(),
            category: 0,
            kind: 0,
            pin: false,
            drafts: HashMap::new(),
            places: p.album.placements.clone(),
            widths: HashMap::new(),
            hidden: HashSet::new(),
            drag: None,
            image_size: [0; 2],
            glyphs: Glyphs::new(&p.paths, modules, enc, lang),
            verified: None,
            multi: BTreeSet::new(),
            selected: BTreeSet::new(),
            fields: vec![],
            text: String::new(),
            selection: None,
            restore: false,
            plan: HashMap::new(),
            notice: String::new(),
            errors: p.album.problems.clone(),
            pending: 0,
            modules: modules.to_owned(),
            edits: vec![],
            original_text: String::new(),
        })
    }
    fn value<'a>(&'a self, p: &'a Project, id: &str) -> &'a str {
        self.drafts
            .get(id)
            .map(String::as_str)
            .unwrap_or_else(|| p.album.value(id))
    }
    fn fit(&self, p: &Project, name: &str) -> bool {
        self.widths
            .get(name)
            .copied()
            .unwrap_or_else(|| p.album.fit.contains(name))
    }
    fn dirty(&self, p: &Project) -> bool {
        !self.drafts.is_empty() || !self.widths.is_empty() || self.places != p.album.placements
    }
    pub fn needs_save_before_review(&self, p: &Project) -> bool {
        self.page == 0 && self.dirty(p)
    }
    fn report(&self, p: &Project, out: &Events) -> Result<()> {
        let suggested = Path::new("图片处理清单.json");
        let file = if shell::interactive() {
            let Some(path) = shell::pick(shell::Picker::PictureReport)? else {
                return Ok(());
            };
            path
        } else {
            p.paths.work.join(suggested)
        };
        let a = &p.album;
        let mut rows = Vec::with_capacity(self.visible.len());
        for name in &self.visible {
            let record = &a.records[name];
            let (action, reason) = self
                .plan
                .get(name)
                .map(|(action, reason)| (*action, reason.as_str()))
                .unwrap_or_else(|| {
                    (
                        record["result"][0].as_str().unwrap_or("none"),
                        s(&record["result"][1]),
                    )
                });
            let mut fields = Vec::new();
            for id in a.grouped.get(name).into_iter().flatten() {
                let r = &a.layout["assets"][id];
                let text = if self.page == 3 {
                    a.live.get(id).map_or("", String::as_str)
                } else {
                    self.value(p, id)
                };
                fields.push(json!({
                    "原文": crate::legacy_picture::selection::reading(r)?,
                    "译文": if text==s(&r["text"]) {""} else {text},
                    "帧":r["frame"], "位置":bounds(r), "引用数":p.catalog.references(id)?.len(),
                    "问题":self.errors.get(id).map_or("",String::as_str)
                }));
            }
            rows.push(json!({
                "文件":actual(p,name), "原路径":name, "状态":label(a.state(name)),
                "动作":label(action), "原因":label(reason), "原图":raster::path(p,name,false)?,
                "待确认":list(&record["candidates"]), "译项":fields
            }));
        }
        save(&file, &rows)?;
        out.log(&file.display().to_string());
        Ok(())
    }
    fn status(&self, p: &Project, n: &str) -> &'static str {
        let a = &p.album;
        let Some(ids) = a.grouped.get(n) else {
            return "";
        };
        if list(&a.records[n]["candidates"])
            .iter()
            .any(|c| c["blocking"] == true && ReadHint::from_candidate(c).is_none())
        {
            return "待确认";
        }
        if ids.iter().any(|k| self.errors.contains_key(k)) {
            return if a.records[n]["result"][0] == "mixed" {
                "部分写入"
            } else {
                "无法导入"
            };
        }
        if self.widths.contains_key(n)
            || ids
                .iter()
                .any(|k| self.drafts.contains_key(k) || self.places[k] != a.placements[k])
        {
            return "未保存";
        }
        if a.state(n) == "translated" {
            "已填译文"
        } else {
            "待翻译"
        }
    }
    pub fn refresh(&mut self, p: &Project, out: &Events) -> Result<()> {
        self.publish(p, out, false)
    }
    pub fn initial(&mut self, p: &mut Project, out: &Events) -> Result<()> {
        self.refresh(p, out)?;
        if !p.album.loaded {
            if let Err(err) = p.album.read_scripts(&p.paths, &p.catalog) {
                out.push(json!({"event":"picture_closed"}));
                return Err(err);
            }
            self.errors.extend(p.album.problems.clone());
            self.publish(p, out, true)?;
        }
        Ok(())
    }
    fn publish(&mut self, p: &Project, out: &Events, keep_preview: bool) -> Result<()> {
        let a = &p.album;
        let mut folders = vec!["全部目录".to_string()];
        let mut types = vec!["全部状态".to_owned()];
        let folder = |name: &str| {
            name.rsplit_once('/')
                .map(|t| t.0)
                .unwrap_or("Picture")
                .to_string()
        };
        let names: Vec<_> = if a.loaded {
            map(&a.records).map(|(n, _)| n.as_str()).collect()
        } else {
            vec![]
        };
        self.pending = names.iter().filter(|n| pending(a.state(n))).count();
        let mut files = if self.page == 0 {
            a.grouped
                .keys()
                .take(if a.loaded { usize::MAX } else { 14 })
                .map(String::as_str)
                .collect::<Vec<_>>()
        } else {
            names
        };
        if self.page > 0 {
            folders.extend(files.iter().map(|n| folder(n)).collect::<BTreeSet<_>>());
            if self.page == 3 {
                types.extend(ACTIONS.map(|a| a.1.to_owned()));
            } else {
                for n in &files {
                    let state = a.state(n);
                    if self.page == 1 && !pending(state) {
                        continue;
                    }
                    let v = label(state).to_owned();
                    if !types.contains(&v) {
                        types.push(v);
                    }
                }
            }
            files.sort();
            if self.page == 1 {
                files.sort_by_cached_key(|n| {
                    let state = a.state(n);
                    PENDING.iter().position(|s| *s == state).unwrap_or(99)
                });
            }
        }
        let mut rows = Vec::new();
        for n in files {
            let state = a.state(n);
            if self.page == 1 && !pending(state) {
                continue;
            }
            let ids = a.grouped.get(n);
            if self.category > 0 {
                if self.page == 0 {
                    let Some(kind) = ["", "dialogue", "banner", "complex"]
                        .get(self.category)
                        .copied()
                    else {
                        continue;
                    };
                    if a.layout["picture_types"][n] != kind {
                        continue;
                    }
                } else if folders.get(self.category) != Some(&folder(n)) {
                    continue;
                }
            }
            let text = match self.page {
                0 => self.status(p, n),
                3 => label(self.plan.get(n).map(|v| v.0).unwrap_or("none")),
                _ => label(state),
            };
            let kind = if self.page == 0 {
                KINDS.get(self.kind).copied()
            } else {
                types.get(self.kind).map(String::as_str)
            };
            if self.kind > 0 && kind != Some(text) {
                continue;
            }
            if !self.query.is_empty()
                && ![n, actual(p, n)]
                    .iter()
                    .any(|v| fold(v).contains(&self.query))
                && !ids.into_iter().flatten().any(|id| {
                    fold(self.value(p, id)).contains(&self.query)
                        || fold(s(&a.layout["assets"][id]["text"])).contains(&self.query)
                })
                && !list(&a.records[n]["candidates"])
                    .iter()
                    .any(|c| fold(s(&c["text"])).contains(&self.query))
            {
                continue;
            }
            let warning = if self.page == 0 {
                matches!(text, "部分写入" | "无法导入")
            } else {
                pending(state)
            };
            rows.push(json!([n, n.rsplit('/').next(), text, warning]));
        }
        if self.pin && self.page == 0 {
            rows.sort_by_key(|r| r[3] != true);
        }
        self.visible = rows.iter().map(|v| s(&v[0]).to_owned()).collect();
        let current = self
            .visible
            .iter()
            .position(|n| n == &self.name)
            .unwrap_or(0);
        out.push(json!({"event":"photo_list","items":rows,"current":if rows.is_empty(){-1}else{current as i32},"complete":a.loaded,"pending":self.pending,"page":self.page,"all":map(&a.records).count(),"readable":true,"translatable":!a.grouped.is_empty(),"folders":folders,"categories":types,"query":self.query,"folder":self.category,"kind":self.kind,"notice":self.notice}));
        if let Some(name) = self.visible.get(current).cloned() {
            if keep_preview && name == self.name {
                self.info(p, out);
                return Ok(());
            }
            self.choose(p, out, &name)?;
        } else {
            self.name.clear();
            self.ids.clear();
            self.key.clear();
            self.fields.clear();
            self.selected.clear();
            self.selection = None;
            self.text.clear();
            self.original_text.clear();
        }
        Ok(())
    }
    fn choose(&mut self, p: &Project, out: &Events, name: &str) -> Result<()> {
        let a = &p.album;
        ensure!(
            a.records.get(name).is_some() || a.grouped.contains_key(name),
            "未找到图片"
        );
        self.name = name.into();
        self.drag = None;
        self.selection = None;
        self.multi = BTreeSet::from([name.into()]);
        self.ids = a.grouped.get(name).cloned().unwrap_or_default();
        self.ids.sort_by_key(|k| {
            let r = &a.layout["assets"][k];
            (num(&r["y"]), num(&r["x"]))
        });
        if self.page == 0 {
            if !self.ids.contains(&self.key) {
                self.key = self
                    .ids
                    .iter()
                    .find(|id| self.errors.contains_key(*id))
                    .or(self.ids.first())
                    .context("图片没有文字")?
                    .clone();
            }
            let rows:Vec<Value>=self.ids.iter().map(|k|{
                let r=&a.layout["assets"][k];let original=s(&r["text"]);let value=self.value(p,k);
                json!({"id":k,"original":original,"value":value,"banner":r["kind"]=="banner","lines":(1+original.matches('\n').count().max(value.matches('\n').count())).min(7),"invalid":self.errors.contains_key(k),"detail":self.detail(p,k),"align":self.align(p,k)})
            }).collect();
            out.push(json!({"event":"photo_rows","name":name,"filename":actual(p,name),"rows":rows,"active":self.ids.iter().position(|k|k==&self.key),"hidden":self.hidden.contains(name),"fit":self.fit(p,name),"dirty":self.dirty(p)}));
        } else {
            self.mode = if self.page == 3 {
                match self.plan.get(name).map(|v| v.0) {
                    Some("write" | "mixed") => 2,
                    Some("keep" | "skip") => 3,
                    _ => 0,
                }
            } else {
                0
            };
            self.fields = self.ids.iter()
                .map(|k| ReviewField::formal(k, &a.layout["assets"][k]))
                .chain(list(&a.records[name]["candidates"]).iter().filter_map(ReviewField::candidate))
                .collect();
            self.fields.sort_by_key(|f| (f.area[1], f.area[0]));
            let idx = self.fields.iter().position(|f| self.errors.contains_key(&f.id)).unwrap_or(0);
            self.selected.clear();
            if !self.fields.is_empty() {
                self.selected.insert(idx);
            }
            self.review(p, out);
        }
        self.render(p, out, true);
        Ok(())
    }
    fn detail(&self, p: &Project, key: &str) -> String {
        if let Some(e) = self.errors.get(key) {
            return short(p, &self.name, e);
        }
        if self.ids.iter().any(|k| self.errors.contains_key(k)) {
            return "其他区域无法导入".into();
        }
        let count = list(&p.album.records[&self.name]["candidates"]).len();
        if count > 0 {
            let state = p.album.state(&self.name);
            return format!(
                "{}项，{}{count}处",
                self.ids.len(),
                if pending(state) {
                    label(state)
                } else {
                    "疑似文字"
                }
            );
        }
        let frame = p.album.layout["assets"][key]["frame"]
            .as_i64()
            .map(|i| format!("第{i}帧，"))
            .unwrap_or_default();
        format!("{frame}{}项", self.ids.len())
    }
    fn align(&self, p: &Project, k: &str) -> usize {
        let r = &p.album.layout["assets"][k];
        let a = self.places[k]
            .get("align")
            .or_else(|| r["center_layout"].get("align"))
            .unwrap_or(&r["placement"]["align"]);
        ALIGN.iter().position(|x| *x == a).unwrap_or(0)
    }
    fn info(&self, p: &Project, out: &Events) {
        if self.key.is_empty() {
            return;
        }
        let mut boxes = vec![];
        for k in &self.ids {
            let r = &p.album.layout["assets"][k];
            let scale = num(&r["scale"]).max(1);
            let [x, y, b, h] = if self.mode == 2
                && (k == &self.key
                    || self.value(p, k) != s(&r["text"])
                    || !self.places[k].is_null())
            {
                rect(r, &self.places[k]).map(|v| v * scale)
            } else {
                bounds(r)
            };
            boxes.push(json!([x, y, b, h, self.errors.contains_key(k)]));
        }
        out.push(json!({"event":"photo_info","name":self.name,"boxes":boxes,"detail":self.detail(p,&self.key),"pending":self.pending,"dirty":self.dirty(p),"align":self.align(p,&self.key),"apply":p.album.layout["assets"][&self.key]["frame"].is_number(),"fit":self.fit(p,&self.name),"label":self.status(p,&self.name),"warning":self.ids.iter().any(|k|self.errors.contains_key(k))}));
    }
    fn review(&mut self, p: &Project, out: &Events) {
        let n = &self.name;
        let a = &p.album;
        let mut rows = vec![];
        let mut boxes = vec![];
        let mut refs = 0;
        for (i, field) in self.fields.iter().enumerate() {
            let ReviewField { id: k, area: [l,t,r,b], text, readonly_tag } = field;
            let selected = self.selected.contains(&i);
            if selected {
                refs += p.catalog.references(k).map(|v| v.len()).unwrap_or(0);
            }
            let tag = if let Some(kind) = readonly_tag {
                format!("【{kind}】")
            } else if k.is_empty() {
                "【待确认】".into()
            } else {
                format!("（{l},{t}）")
            };
            rows.push(json!([
                format!("{tag}{}", text.replace('\n', " ")),
                selected,
                self.errors.contains_key(k)
            ]));
            boxes.push(json!([
                l,
                t,
                r,
                b,
                self.errors.contains_key(k),
                selected,
                usize::from(k.is_empty())
            ]));
        }
        if let Some([l, t, r, b]) = self.selection {
            boxes.push(json!([l, t, r, b, false, false, 2]));
        }
        for b in list(&a.decisions[n]["protected"]) {
            boxes.push(json!([b[0], b[1], b[2], b[3], false, false, 3]));
        }
        if self.mode != 0 {
            boxes.clear();
        }
        let item = self.selected.first().and_then(|i| self.fields.get(*i));
        self.text = item
            .filter(|_| self.selected.len() == 1)
            .map(|f| f.text.clone())
            .unwrap_or_default();
        let mut detail = if refs > 0 {
            format!("{refs}处引用")
        } else if self.fields.is_empty() {
            "在原图上拖选文字".into()
        } else {
            String::new()
        };
        if let Some((op, why)) = self.plan.get(n) {
            detail = format!(
                "{}{}{}",
                label(op),
                if why.is_empty() { "" } else { "，" },
                label(why)
            );
        } else if let Some(problem) = item.and_then(|f| self.errors.get(&f.id)) {
            detail = short(p, n, problem);
        }
        self.original_text = self.text.clone();
        let hint = item.is_some_and(|f| f.id.is_empty()) && self.selected.len() == 1;
        let readonly = self.has_readonly_selection();
        let mut actions = vec![];
        if readonly {
            detail = "补读线索仅供核对，不作为翻译项或自动写回依据。".into();
        } else {
            actions.push(json!(["add", "识别选区", self.selection.is_some() || hint]));
            if self.selected.len() == 1 && !hint {
                actions.push(json!(["split", "拆分", true]));
                actions.push(json!(["correct", "校正", true]));
            }
            if self.selected.len() > 1 {
                actions.push(json!(["merge", "合并", true]));
            }
            if !self.selected.is_empty() && !hint {
                actions.push(json!(["remove", "移除", true]));
            }
        }
        if !readonly && !self.edits.is_empty() {
            actions.push(json!(["undo", "撤销", true]));
        }
        if !readonly && self.selection.is_some() {
            actions.push(json!(["protect", "保护", true]));
        }
        if !readonly && !self.ids.is_empty() {
            actions.push(json!(["translate", "译文校对", true]));
        }
        out.push(json!({"event":"photo_review","name":n,"filename":format!("{}（{}）",actual(p,n),label(a.state(n))),"rows":rows,"boxes":boxes,"text":self.text,"actions":actions,"mode":self.mode,"region_commands":!readonly && !n.is_empty(),"editable":!readonly && (self.selection.is_some() || self.selected.len()==1),"detail":detail,"hidden":self.hidden.contains(n),"dirty":!self.edits.is_empty(),"notice":self.notice}));
    }
    fn render(&mut self, p: &Project, out: &Events, reset: bool) {
        if self.name.is_empty() {
            return;
        }
        let result = (|| -> Result<_> {
            if matches!(self.mode, 1 | 2) {
                // No simplified per-field renderer: preview the same complete
                // original-authorized numeric plan used by staged imports.
                let current_lcf = runtime::lcf_identity(&p.paths)?;
                if self.verified.as_ref().is_none_or(|v| {
                    v.catalog.layout != p.album.layout
                        || v.lcf != current_lcf
                        || v.snapshot.verify(&p.paths, &self.modules, &v.code).is_err()
                }) {
                    self.glyphs.invalidate_legacy();
                    self.verified = Some(runtime::verify_live_catalog(
                        &p.paths,
                        &self.modules,
                        &p.album.layout,
                        out,
                    )?);
                }
                let native =
                    SourceRaster::from_bytes(std::fs::read(raster::path(p, &self.name, false)?)?)?;
                let mut targets = BTreeMap::new();
                let mut places = IndexMap::new();
                for k in &self.ids {
                    let row = &p.album.layout["assets"][k];
                    targets.insert(
                        k.clone(),
                        if self.mode == 1 {
                            s(&row["text"]).into()
                        } else {
                            self.value(p, k).to_owned()
                        },
                    );
                    if self.mode == 2 && self.places[k].is_object() {
                        places.insert(k.clone(), self.places[k].clone());
                    }
                }
                let fit = self.fit(p, &self.name);
                let protected = list(&p.album.decisions[&self.name]["protected"])
                    .iter()
                    .map(|v| {
                        let [l, t, r, b]: [usize; 4] = serde_json::from_value(v.clone())?;
                        let rect = Rect::new(l, t, r, b);
                        ensure!(rect.within(native.width, native.height), "无效保护区域");
                        Ok(rect)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let verified = self.verified.as_ref().unwrap();
                let table = self.glyphs.legacy_table(
                    verified
                        .catalog
                        .assets_by_resource
                        .get(&self.name)
                        .into_iter()
                        .flatten()
                        .map(|id| {
                            let r = &verified.catalog.layout["assets"][id];
                            (
                                r,
                                targets.get(id).map(String::as_str).unwrap_or(s(&r["text"])),
                            )
                        }),
                )?;
                let plan = runtime::render_resource(
                    &verified.catalog,
                    &self.name,
                    &native,
                    &targets,
                    &places,
                    table,
                    fit,
                    &protected,
                    self.mode == 1,
                );
                let output = match plan {
                    Ok(v) => {
                        for k in &self.ids {
                            self.errors.remove(k);
                        }
                        for (k, e) in v.errors {
                            self.errors.insert(k, e);
                        }
                        if let Some(bytes) = v.bytes {
                            SourceRaster::from_bytes(bytes)?
                        } else {
                            native
                        }
                    }
                    Err(e) => {
                        for k in &self.ids {
                            self.errors.insert(k.clone(), e.to_string());
                        }
                        native
                    }
                };
                self.image_size = [output.width as i32, output.height as i32];
                let rgba = output.rgba.iter().flatten().copied().collect();
                Ok(
                    image::RgbaImage::from_raw(output.width as u32, output.height as u32, rgba)
                        .context("无效原生预览")?,
                )
            } else {
                let img = Raster::read(&raster::path(p, &self.name, self.mode == 3)?)?;
                self.image_size = [img.image.width() as i32, img.image.height() as i32];
                Ok(img.image)
            }
        })();
        if self.page == 0 {
            self.info(p, out);
        }
        match result{
            Ok(image)=>out.emit(json!({"event":"photo_preview","name":self.name,"reset":reset,"notice":self.notice}),Some(image)),
            Err(e)=>out.push(json!({"event":"photo_info","name":self.name,"notice":format!("{e:#}")}))
        }
    }
    fn has_readonly_selection(&self) -> bool {
        self.selected.iter().filter_map(|i| self.fields.get(*i)).any(|f| f.readonly_tag.is_some())
    }
    fn correcting(&self) -> bool {
        self.page != 0 && (!self.edits.is_empty() || self.text != self.original_text)
    }
    fn update_regions(&mut self, p: &Project, out: &Events, op: &str, cursor: usize) -> Result<()> {
        // All region mutators share this boundary, including toolbar rescan.
        // A rescan otherwise clears previously saved manual correction actions.
        ensure!(!self.has_readonly_selection(), "补读线索只读，不能作为校正选区");
        let initial = correction::original(p, &self.name);
        if op == "undo" {
            self.edits.pop();
        } else {
            let previous = self.edits.last().map(|e| &e.rows).unwrap_or(&initial);
            let keys = self
                .selected
                .iter()
                .filter_map(|i| self.fields.get(*i))
                .filter(|f| !f.id.is_empty())
                .map(|f| f.id.clone())
                .collect::<Vec<_>>();
            let area = self.selection.or_else(|| {
                self.selected
                    .first()
                    .and_then(|i| self.fields.get(*i))
                    .filter(|f| f.id.is_empty())
                    .map(|f| f.area)
            });
            let next = correction::change(
                p,
                &self.name,
                previous,
                self.edits.last(),
                op,
                &keys,
                area,
                &self.text,
                cursor,
                &self.modules,
                out,
            )?;
            if &next.rows != previous || op == "rescan" {
                self.edits.push(next);
            }
        }
        let next = self.edits.last().map(|e| &e.rows).unwrap_or(&initial);
        self.fields = next.iter().map(|(id, r)| ReviewField::formal(id, r)).collect();
        self.fields.sort_by_key(|f| (f.area[1], f.area[0]));
        self.selection = None;
        self.selected.clear();
        if !self.fields.is_empty() {
            self.selected.insert(0);
        }
        self.review(p, out);
        Ok(())
    }
    pub fn dispatch(&mut self, p: &mut Project, m: &Value, out: &Events) -> Result<Effect> {
        let op = s(&m["action"]);
        if !matches!(op, "resize" | "thumbs") {
            self.drag = None;
        }
        let n = self.name.clone();
        if self.correcting()
            && matches!(
                op,
                "choose" | "review" | "translate" | "filter" | "mark" | "protect"
            )
        {
            if !engine::confirm("图片翻译", "放弃尚未保存的校正？") {
                out.push(json!({"event":"photo_reselect","index":self.visible.iter().position(|x|*x==n)}));
                return Ok(Effect::None);
            }
            self.edits.clear();
            self.text = self.original_text.clone();
        }
        match op {
            "close" => {
                if !(self.dirty(p) || self.correcting())
                    || engine::confirm("关闭图片翻译", "有未保存的修改。确定放弃修改并关闭吗？")
                {
                    return Ok(Effect::Close);
                }
            }
            "thumbs" => {
                for name in list(&m["names"]).iter().take(60).map(s) {
                    if let Ok(img) =
                        raster::path(p, name, false).and_then(|path| Raster::read(&path))
                    {
                        let ratio = (64.0 / img.image.width() as f32)
                            .min(38.0 / img.image.height() as f32)
                            .min(1.0);
                        let thumb = image::imageops::resize(
                            &img.image,
                            (img.image.width() as f32 * ratio).max(1.) as u32,
                            (img.image.height() as f32 * ratio).max(1.) as u32,
                            image::imageops::FilterType::Nearest,
                        );
                        out.emit(json!({"event":"photo_thumb","name":name}), Some(thumb));
                    }
                }
            }
            "choose" => self.choose(p, out, s(&m["name"]))?,
            "filter" => {
                self.query = fold(s(&m["query"]).trim());
                self.category = num(&m["category"]) as usize;
                self.kind = num(&m["kind"]) as usize;
                self.pin = m["pin"] == true;
                if self.pin {
                    self.name.clear()
                }
                self.refresh(p, out)?;
            }
            "review" | "translate" => {
                if op == "translate" {
                    if let Some(f) = self.selected.first().and_then(|i| self.fields.get(*i)) {
                        self.key = f.id.clone();
                    }
                }
                self.page = num(&m["page"]);
                if self.page != 3 {
                    self.plan.clear();
                }
                self.query.clear();
                self.category = 0;
                self.kind = 0;
                self.pin = false;
                self.notice.clear();
                self.mode = if self.page == 0 { 2 } else { 0 };
                if self.page == 3 {
                    self.preflight(p, out)?;
                }
                self.refresh(p, out)?;
            }
            "select" if self.page == 0 => {
                if self.ids.iter().any(|x| *x == m["key"]) {
                    self.key = s(&m["key"]).into();
                    self.info(p, out);
                }
            }
            "edit" if self.page == 0 => {
                let k = s(&m["key"]);
                let val = s(&m["value"]);
                ensure!(self.ids.iter().any(|x| x == k), "无效的译文条目");
                if p.album.value(k) == val && !p.album.conflicts.contains(k) {
                    self.drafts.remove(k);
                } else {
                    self.drafts.insert(k.into(), val.into());
                }
                self.mode = 2;
                self.render(p, out, false);
            }
            "view" => {
                self.mode = num(&m["mode"]);
                if self.page != 0 {
                    self.review(p, out);
                }
                self.render(p, out, true);
            }
            "hide" => {
                if m["value"] == true {
                    self.hidden.insert(n);
                } else {
                    self.hidden.remove(&n);
                }
            }
            "fit" => {
                if self.widths.remove(&n).is_none() {
                    self.widths.insert(n, !p.album.fit.contains(&self.name));
                }
                self.render(p, out, false);
            }
            "drag" if self.page == 0 && self.mode == 2 && !self.hidden.contains(&n) => {
                let region = &p.album.layout["assets"][&self.key];
                let original = self.places[&self.key].clone();
                self.drag = Some(BoxDrag {
                    area: rect(region, &original),
                    edges: serde_json::from_value(m["edges"].clone())?,
                    original,
                });
            }
            "align" | "resize" if self.page == 0 && !self.key.is_empty() => {
                let region = &p.album.layout["assets"][&self.key];
                let place = if op == "align" {
                    let index = num(&m["index"]);
                    if index < 0 {
                        Value::Null
                    } else {
                        json!({"align":ALIGN.get(index as usize).context("无效对齐方式")?,
                            "bounds":rect(region, &self.places[&self.key])})
                    }
                } else {
                    let Some(drag) = &self.drag else {
                        return Ok(Effect::None);
                    };
                    let delta = serde_json::from_value(m["delta"].clone())?;
                    let area = drag.moved(region, self.image_size, delta);
                    if area == drag.area {
                        drag.original.clone()
                    } else {
                        json!({"align":ALIGN[self.align(p,&self.key)],"bounds":area})
                    }
                };
                if place == self.places[&self.key] && self.mode == 2 {
                    return Ok(Effect::None);
                }
                if place.is_null() {
                    self.places.as_object_mut().unwrap().remove(&self.key);
                } else {
                    self.places[&self.key] = place;
                }
                self.mode = 2;
                self.render(p, out, false);
            }
            "apply" => {
                let a = &p.album.layout["assets"];
                let r = &a[&self.key];
                for id in &self.ids {
                    let other = &a[id];
                    if other["frame"] == r["frame"]
                        || other["text"] != r["text"]
                        || r["grid"] != other["grid"]
                        || r["ink"] != other["ink"]
                    {
                        continue;
                    }
                    let dx = num(&other["x"]) - num(&r["x"]);
                    let dy = num(&other["y"]) - num(&r["y"]);
                    let [l, t, r, b] = rect(r, &self.places[&self.key]);
                    self.places[id] = json!({"align":ALIGN[self.align(p,&self.key)],"bounds":[l+dx,t+dy,r+dx,b+dy]});
                }
                self.render(p, out, false);
            }
            "save" if self.page != 0 => {
                ensure!(!self.has_readonly_selection() || !self.correcting(), "补读线索只读，不能提交当前校正");
                if self.text != self.original_text {
                    self.update_regions(
                        p,
                        out,
                        if self.selection.is_some() {
                            "add"
                        } else {
                            "correct"
                        },
                        0,
                    )?;
                }
                if let Some(changes) = self.edits.last() {
                    correction::publish(p, &n, changes, &self.modules, out)?;
                }
                self.edits.clear();
                if m["advance"] == true {
                    if let Some(next) = self
                        .visible
                        .iter()
                        .position(|k| *k == n)
                        .and_then(|i| self.visible.get(i + 1))
                    {
                        self.name = next.clone();
                    }
                }
                out.push(json!({"event":"photo_saved"}));
                return Ok(Effect::Saved);
            }
            "save" => {
                let mut edits = HashMap::new();
                for (k, v) in &self.drafts {
                    let (f, key) = p.catalog.references(k)?[0];
                    edits.insert((f.into(), key.into()), v.clone());
                }
                if self.dirty(p) {
                    p.persist(&edits, Some(&self.places), &self.widths)?;
                }
                self.drafts.clear();
                self.widths.clear();
                if m["advance"] == true {
                    if let Some(next) = self
                        .visible
                        .iter()
                        .position(|k| *k == n)
                        .and_then(|i| self.visible.get(i + 1))
                    {
                        self.name = next.clone();
                    }
                }
                out.push(json!({"event":"photo_saved"}));
                return Ok(Effect::Saved);
            }
            "multi" => {
                let name = s(&m["name"]);
                ensure!(self.visible.iter().any(|v| v == name), "未找到图片");
                if !self.multi.remove(name) {
                    self.multi.insert(name.into());
                }
                out.push(json!({"event":"photo_multi","names":self.multi}));
            }
            "source_select" => {
                let i = num(&m["index"]) as usize;
                ensure!(i < self.fields.len(), "无效的区域");
                if m["add"] != true {
                    self.selected.clear();
                }
                self.selected.insert(i);
                self.selection = None;
                self.review(p, out);
            }
            "source_box" => {
                let b = &m["box"];
                let area = [0, 1, 2, 3].map(|i| b[i].as_f64().unwrap_or(0.).round() as i32);
                if area[2] > area[0] + 2 && area[3] > area[1] + 2 {
                    self.selection = Some(area);
                    self.selected.clear();
                    self.review(p, out);
                }
            }
            "source_text" => {
                ensure!(!self.has_readonly_selection(), "补读线索只读，不能修改原文");
                self.text = s(&m["value"]).into();
            }
            "mark" | "protect" => {
                let Some(first) = self.multi.first() else {
                    return Ok(Effect::None);
                };
                let choice = s(&m["choice"]);
                if self.multi.len() > 1 {
                    ensure!(
                        op == "mark"
                            && matches!(choice, "ignore" | "keep" | "")
                            && self.multi.iter().all(|name| {
                                let state = p.album.state(name);
                                !p.album.grouped.contains_key(name)
                                    && list(&p.album.records[name]["candidates"]).is_empty()
                                    && if choice.is_empty() {
                                        matches!(state, "ignore" | "keep")
                                    } else {
                                        state == "empty"
                                    }
                            }),
                        "只能批量标记没有文字框和疑似文字的图片"
                    );
                    let action = if choice.is_empty() {
                        "撤销标记"
                    } else {
                        label(choice)
                    };
                    if shell::interactive()
                        && !engine::confirm(
                            "处理图片",
                            &format!("{first}等{}张图片，{action}？", self.multi.len()),
                        )
                    {
                        return Ok(Effect::None);
                    }
                } else if choice == "use-source" && p.album.state(first) != "replaced" {
                    return Ok(Effect::None);
                }
                let _lock = p.paths.lock()?;
                let mut decisions = p.album.decisions.clone();
                for name in &self.multi {
                    let record = &p.album.records[name];
                    let mut base = json!({});
                    for key in ["source", "grid", "frames", "numbers"] {
                        if let Some(v) = record.get(key) {
                            base[key] = v.clone();
                        }
                    }
                    let d = &mut decisions[name];
                    d["base"] = base;
                    if op == "protect" {
                        let b = self.selection.context("请先框选范围")?;
                        d.as_object_mut()
                            .unwrap()
                            .entry("protected")
                            .or_insert(json!([]))
                            .as_array_mut()
                            .context("无效保护区域")?
                            .push(json!(b));
                    } else {
                        ensure!(
                            matches!(choice, "" | "ignore" | "external" | "keep" | "use-source"),
                            "无效标记"
                        );
                        if choice == "use-source" {
                            d.as_object_mut().unwrap().remove("awaiting");
                        } else {
                            d["action"] = choice.into();
                        }
                    }
                }
                save(&p.paths.pictures.join("decisions_v3.json"), &decisions)?;
                return Ok(Effect::Saved);
            }
            "restore" => {
                self.restore = m["value"] == true;
                self.preflight(p, out)?;
                self.refresh(p, out)?;
            }
            "report" => self.report(p, out)?,
            "undo" if self.text != self.original_text => {
                ensure!(!self.has_readonly_selection(), "补读线索只读，不能作为校正选区");
                self.review(p, out);
            }
            "correct" | "add" | "remove" | "split" | "merge" | "undo" | "reset" | "rescan" => {
                self.update_regions(p, out, op, num(&m["cursor"]) as usize)?;
            }
            "cancel" => {
                self.selection = None;
                self.review(p, out);
            }
            _ => bail!("无法处理该图片操作：{op}"),
        }
        Ok(Effect::None)
    }
    fn preflight(&mut self, p: &Project, out: &Events) -> Result<()> {
        out.push(json!({"event":"photo_operation","active":true,"notice":"按已释放脚本检查…","cancel":false}));
        let plan = import_images::Plan::inspect(p, &mut self.glyphs, self.restore, false, out);
        if let Err(error) = &plan {
            out.push(json!({"event":"photo_operation","active":false,"notice":error.to_string()}));
        }
        let plan = plan?;
        self.plan = plan.outcomes;
        self.errors = plan.failures;
        let mut counts = HashMap::new();
        for (action, _) in self.plan.values() {
            *counts.entry(*action).or_insert(0usize) += 1;
        }
        self.notice = ACTIONS
            .iter()
            .filter(|t| t.0 != "none")
            .map(|(k, v)| format!("{v}{}", counts.get(k).copied().unwrap_or(0)))
            .collect::<Vec<_>>()
            .join("，");
        out.push(json!({"event":"photo_operation","active":false,"notice":self.notice}));
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod review_checks;
