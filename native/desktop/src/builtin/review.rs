use super::*;
use anyhow::{ensure, Context};
use std::path::PathBuf;
use windy_backend::{
    builtin::review::{Book, Rule},
    project::fold,
};

type Loading = mpsc::Receiver<Result<Book>>;
struct Editor {
    root: PathBuf,
    game: Option<PathBuf>,
    csv: Option<PathBuf>,
    language: String,
    loading: Option<Loading>,
    book: Option<Book>,
    exported: Vec<(usize, String)>,
    visible: Vec<usize>,
    selected: Option<usize>,
    editing: Option<usize>,
    rules_dirty: bool,
}
fn labels(v: Vec<String>) -> ModelRc<SharedString> {
    model(v.into_iter().map(SharedString::from).collect())
}
fn report(w: &ReviewWindow, e: anyhow::Error) {
    w.set_status(format!("{e:#}").into());
    if w.get_rule_edit() {
        tools::message("规则错误", &format!("{e:#}"), false);
    }
}
impl Editor {
    fn load(&mut self, w: &ReviewWindow, file: PathBuf) {
        let (root, game, csv, language) = (
            self.root.clone(),
            self.game.clone(),
            self.csv.clone(),
            self.language.clone(),
        );
        w.set_status("正在加载翻译 JSON。".into());
        let (tx, rx) = mpsc::channel();
        self.loading = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(Book::load(&root, file, game, csv, &language));
        });
    }
    fn poll(&mut self, w: &ReviewWindow) -> Result<()> {
        let Some(rx) = &self.loading else {
            return Ok(());
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(_) => Err(anyhow::anyhow!("读取译文失败")),
        };
        self.loading = None;
        let book = result?;
        w.set_path(book.path.to_string_lossy().as_ref().into());
        w.set_status(
            format!(
                "已加载 {}，共 {} 条。",
                book.path.display(),
                book.entries.len()
            )
            .into(),
        );
        self.book = Some(book);
        self.exported.clear();
        self.selected = None;
        self.rules_dirty = false;
        w.set_selected_rule(-1);
        self.render_rules(w);
        self.filter(w)
    }
    fn filter(&mut self, w: &ReviewWindow) -> Result<()> {
        let Some(book) = self.book.as_ref() else {
            return Ok(());
        };
        let filters =
            [w.get_file_filter(), w.get_speaker_filter(), w.get_keyword()].map(|f| fold(f.trim()));
        self.visible.clear();
        let mut rows = vec![];
        let mut bad = 0;
        let mut fallback = 0;
        let mut dirty = 0;
        for (i, e) in book.entries.iter().enumerate() {
            bad += usize::from(e.overflow() > 0);
            fallback += usize::from(e.reason.is_some());
            dirty += usize::from(e.dirty());
            if !e.matches(w.get_filter_index(), &filters[0], &filters[1], &filters[2]) {
                continue;
            }
            self.visible.push(i);
            let summary = e
                .text
                .chars()
                .take(70)
                .collect::<String>()
                .replace('\n', " / ");
            let cells = labels(vec![
                e.file.clone(),
                e.issue().into(),
                e.marker.clone(),
                e.speaker.clone(),
                e.limit.map_or("-".into(), |n| n.to_string()),
                e.limit.map_or("-".into(), |_| e.maximum().to_string()),
                summary,
                e.status(),
            ]);
            rows.push(ReviewRow {
                cells,
                dirty: e.dirty(),
                issue: e.reason.is_some() || e.overflow() > 0,
            });
        }
        w.set_stats(
            format!(
                "显示 {} / {}　回退 {fallback}　超限 {bad}　已修改 {dirty}",
                rows.len(),
                book.entries.len()
            )
            .into(),
        );
        w.set_entries(model(rows));
        let pos = self
            .visible
            .iter()
            .position(|i| Some(*i) == self.selected)
            .unwrap_or(0);
        self.select(w, pos)
    }
    fn select(&mut self, w: &ReviewWindow, pos: usize) -> Result<()> {
        self.selected = self.visible.get(pos).copied();
        if let Some(i) = self.selected {
            let e = &self.book.as_ref().unwrap().entries[i];
            w.set_selected(pos as i32);
            w.invoke_see(pos as i32);
            w.set_original(e.key.as_str().into());
            w.set_translation(e.text.as_str().into());
            let line = e
                .widths
                .iter()
                .position(|&width| width > e.limit.unwrap_or(u32::MAX))
                .unwrap_or(0);
            let pos: usize = e.text.split_inclusive('\n').take(line).map(str::len).sum();
            self.metrics(w, w.get_translation().as_str())?;
            w.invoke_focus_translation(pos as i32);
        } else {
            w.set_selected(-1);
            w.set_original(SharedString::default());
            w.set_translation(SharedString::default());
            w.set_overview("未选择条目。".into());
            w.set_metrics(model(vec![]));
        }
        Ok(())
    }
    fn metrics(&mut self, w: &ReviewWindow, text: &str) -> Result<()> {
        let Some(i) = self.selected else {
            return Ok(());
        };
        let b = self.book.as_mut().unwrap();
        let widths = b.measure(i, text)?;
        let e = &b.entries[i];
        let max = widths.iter().max().copied().unwrap_or_default();
        let mut rows = vec![WidthRow {
            contents: "行　　　宽度　　 状态　　 内容".into(),
            overflow: false,
        }];
        let mut overflow = Vec::new();
        for (j, line) in text.split('\n').enumerate() {
            let width = widths.get(j).copied();
            let bad = width.zip(e.limit).is_some_and(|(a, b)| a > b);
            if bad {
                overflow.push((j + 1).to_string());
            }
            let status = if bad {
                "超限"
            } else if width.is_some() {
                "正常"
            } else {
                "—"
            };
            let n = width.map_or("—".into(), |v| v.to_string());
            rows.push(WidthRow {
                contents: format!("{:<6}　{n:<6}　{status}　　{line}", j + 1).into(),
                overflow: bad,
            });
        }
        let limit = e.limit.map_or("—".into(), |n| n.to_string());
        let reason = e
            .reason
            .as_ref()
            .map(|r| format!(" | 原因 {}", r.chars().take(80).collect::<String>()))
            .unwrap_or_default();
        let pending = if text != e.text {
            " | 有未应用修改"
        } else {
            ""
        };
        let issue = if overflow.is_empty() {
            "无".to_owned()
        } else {
            overflow.join(", ")
        };
        let speaker = if e.speaker.is_empty() {
            "无说话人"
        } else {
            &e.speaker
        };
        let max = e.limit.map_or("-".into(), |_| max.to_string());
        w.set_overview(format!(
            "{} | {} | {} | {speaker} | 限制 {limit} | 当前行数 {} / 原始行数 {} | 最宽行 {max} | 超限行 {issue}{pending}{reason}",
            e.file, e.issue(), e.marker, rows.len()-1, e.initial.split('\n').count()
        ).into());
        w.set_metrics(model(rows));
        Ok(())
    }
    fn apply(&mut self, w: &ReviewWindow) -> Result<()> {
        if let Some(i) = self.selected {
            self.book
                .as_mut()
                .unwrap()
                .set(i, w.get_translation().into(), true)?;
        }
        Ok(())
    }
    fn resolve(&mut self, w: &ReviewWindow, switching: bool) -> Result<bool> {
        let Some(i) = self.selected else {
            return Ok(true);
        };
        if self.book.as_ref().unwrap().entries[i].text == w.get_translation().as_str() {
            return Ok(true);
        }
        let choice = if switching && w.get_auto_apply() {
            Some(true)
        } else {
            tools::message("未应用修改","当前条目有未应用的修改。是否先应用？\n选择“是”会保存到本次会话数据；选择“否”会丢弃编辑器里的未应用内容。",true)
        };
        match choice {
            None => return Ok(false),
            Some(true) => self.apply(w)?,
            Some(false) => {
                w.set_translation(self.book.as_ref().unwrap().entries[i].text.as_str().into())
            }
        }
        Ok(true)
    }
    fn switch(&mut self, w: &ReviewWindow, index: i32) -> Result<()> {
        let Some(&next) = self.visible.get(index as usize) else {
            return Ok(());
        };
        if Some(next) == self.selected {
            return Ok(());
        }
        let changed = self.selected.is_some_and(|i| {
            self.book.as_ref().unwrap().entries[i].text != w.get_translation().as_str()
        });
        if !self.resolve(w, true)? {
            return Ok(());
        }
        if changed {
            self.selected = Some(next);
            self.filter(w)
        } else {
            self.select(w, index as usize)
        }
    }
    // Save As leaves the source and the review's original diff intact.
    // Only changes made since the last successful export need a warning.
    fn edits(book: &Book) -> impl Iterator<Item = (usize, &str)> {
        book.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.dirty())
            .map(|(i, e)| (i, e.text.as_str()))
    }
    fn needs_export(&self) -> bool {
        self.book.as_ref().is_some_and(|b| {
            Self::edits(b).ne(self.exported.iter().map(|(i, text)| (*i, text.as_str())))
        })
    }
    fn save(&mut self, w: &ReviewWindow) -> Result<bool> {
        if !w.get_integrated() {
            if !self.resolve(w, false)? {
                return Ok(false);
            }
        } else if let Some(i) = self.selected {
            if self.book.as_ref().unwrap().entries[i].text != w.get_translation().as_str() {
                self.apply(w)?;
            }
        }
        let Some(b) = self.book.as_mut() else {
            return Ok(true);
        };
        let file = if w.get_integrated() {
            b.path.clone()
        } else if let Some(path) =
            tools::choose_json(Some(&b.path.with_extension("linecheck_reviewed.json")))?
        {
            path
        } else {
            return Ok(false);
        };
        w.set_status(b.save(&file, w.get_integrated())?.into());
        if !w.get_integrated() {
            self.exported = Self::edits(b)
                .map(|(i, text)| (i, text.to_owned()))
                .collect();
        }
        self.filter(w)?;
        if !w.get_integrated() {
            tools::message(
                "导出完成",
                &format!("已保存到：\n{}", file.display()),
                false,
            );
        }
        Ok(true)
    }
    fn leave(&mut self, w: &ReviewWindow) -> Result<bool> {
        if w.get_rule_edit() {
            w.set_rule_edit(false);
            return Ok(false);
        }
        if w.get_integrated() {
            if !self.save(w)? {
                return Ok(false);
            }
        } else {
            if !self.resolve(w, false)? {
                return Ok(false);
            }
            if self.needs_export() {
                match tools::message("未保存修改", "是否将当前修改另存为？", true) {
                    None => return Ok(false),
                    Some(true) if !self.save(w)? => return Ok(false),
                    _ => {}
                }
            }
        }
        if self.rules_dirty {
            match tools::message("未保存规则", "规则有未保存修改。关闭前是否保存？", true)
            {
                None => return Ok(false),
                Some(true) => self.book.as_ref().unwrap().save_rules()?,
                Some(false) => {}
            }
        }
        Ok(true)
    }
    fn render_rules(&self, w: &ReviewWindow) {
        if let Some(book) = &self.book {
            w.set_rules(model(
                book.rules
                    .iter()
                    .map(|r| RuleRow {
                        enabled: r.enabled,
                        cells: labels(vec![
                            if r.enabled { "是" } else { "否" }.into(),
                            r.name.clone(),
                            r.flags.join("|"),
                            r.pattern.clone(),
                            r.replacement.clone(),
                        ]),
                    })
                    .collect(),
            ));
        }
    }
    fn command(&mut self, w: &ReviewWindow, op: &str) -> Result<()> {
        if self.loading.is_some() {
            return Ok(());
        }
        match op {
            "load" | "browse" => {
                let path = if op == "load" {
                    PathBuf::from(w.get_path().as_str())
                } else if let Some(f) = tools::choose_json(None)? {
                    f
                } else {
                    return Ok(());
                };
                let changed =
                    self.rules_dirty
                        || self.needs_export()
                        || self.book.as_ref().zip(self.selected).is_some_and(|(b, i)| {
                            b.entries[i].text != w.get_translation().as_str()
                        });
                if !changed
                    || tools::confirm(
                        "确认切换",
                        "当前存在未导出的修改或未保存的规则。切换文件将放弃这些修改，是否继续？",
                    )
                {
                    self.load(w, path);
                }
                return Ok(());
            }
            "help" | "fields" => {
                tools::message(
                    "规则说明",
                    if op == "help" {
                        include_str!("rules.txt")
                    } else {
                        include_str!("fields.txt")
                    },
                    false,
                );
                return Ok(());
            }
            _ => {}
        }
        ensure!(self.book.is_some(), "请先加载一个翻译 JSON 文件。");
        if matches!(op, "filter" | "clear" | "preview" | "run")
            && !self.resolve(w, matches!(op, "filter" | "clear"))?
        {
            return Ok(());
        }
        let b = self.book.as_mut().unwrap();
        let index = w.get_selected_rule() as usize;
        match op {
            "clear" | "filter" => {
                if op == "clear" {
                    w.set_file_filter("".into());
                    w.set_speaker_filter("".into());
                    w.set_keyword("".into());
                    w.set_filter_index(if w.get_integrated() { 0 } else { 2 });
                }
                self.filter(w)?;
            }
            "restore" => {
                if let Some(i) = self.selected {
                    if !tools::confirm(
                        "确认恢复",
                        "将当前条目恢复为文件中最初加载的译文，是否继续？",
                    ) {
                        return Ok(());
                    }
                    b.set(i, b.entries[i].initial.clone(), false)?;
                    self.filter(w)?;
                }
            }
            "apply" => {
                self.apply(w)?;
                self.filter(w)?;
                w.set_status("已应用当前条目的修改。".into());
            }
            "save" => {
                self.save(w)?;
            }
            "new" | "edit" => {
                let r = if op == "edit" {
                    Some(b.rules.get(index).context("请选择规则")?)
                } else {
                    None
                };
                self.editing = r.map(|_| index);
                w.set_rule_name(r.map_or("", |v| v.name.as_str()).into());
                w.set_pattern(r.map_or("", |v| v.pattern.as_str()).into());
                w.set_replacement(r.map_or("", |v| v.replacement.as_str()).into());
                let has = |name: &str| {
                    r.is_some_and(|v| v.flags.iter().any(|s| s.eq_ignore_ascii_case(name)))
                };
                w.set_enabled_rule(r.is_none_or(|v| v.enabled));
                w.set_ignore_case(has("IGNORECASE"));
                w.set_multiline(has("MULTILINE"));
                w.set_dot_all(has("DOTALL"));
                w.set_verbose(has("VERBOSE"));
                w.set_rule_edit(true);
            }
            "rule-ok" => {
                let flags = [
                    ("IGNORECASE", w.get_ignore_case()),
                    ("MULTILINE", w.get_multiline()),
                    ("DOTALL", w.get_dot_all()),
                    ("VERBOSE", w.get_verbose()),
                ]
                .into_iter()
                .filter(|(_, on)| *on)
                .map(|(name, _)| name.into())
                .collect();
                let r = Rule {
                    name: w.get_rule_name().trim().into(),
                    pattern: w.get_pattern().into(),
                    replacement: w.get_replacement().into(),
                    enabled: w.get_enabled_rule(),
                    flags,
                };
                r.validate()?;
                if let Some(i) = self.editing {
                    b.rules[i] = r;
                } else {
                    b.rules.push(r);
                    w.set_selected_rule(b.rules.len() as i32 - 1);
                }
                self.rules_dirty = true;
                self.render_rules(w);
                w.set_rule_edit(false);
            }
            "toggle" | "delete" => {
                let rule = b.rules.get_mut(index).context("请选择规则")?;
                if op == "toggle" {
                    rule.enabled = !rule.enabled;
                } else if tools::confirm("删除规则", &format!("确定删除规则「{}」？", rule.name))
                {
                    b.rules.remove(index);
                    w.set_selected_rule(-1);
                } else {
                    return Ok(());
                }
                self.rules_dirty = true;
                self.render_rules(w);
            }
            "rules-save" => {
                b.save_rules()?;
                self.rules_dirty = false;
                w.set_status("规则已保存。".into());
            }
            "preview" | "run" => {
                let single = self.selected.as_slice();
                let scope = if w.get_scope() == 0 {
                    single
                } else {
                    &self.visible
                };
                let p = b.preview(scope)?;
                w.set_preview(p.report.into());
                if op == "run"
                    && p.count > 0
                    && tools::confirm(
                        "确认应用规则",
                        &format!(
                            "将对 {} 条中的 {} 条执行规则替换，预计替换 {} 次。是否继续？",
                            scope.len(),
                            p.changes.len(),
                            p.count
                        ),
                    )
                {
                    for (i, value) in p.changes {
                        b.set(i, value, false)?;
                    }
                    self.filter(w)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn run(args: &Args) -> Result<()> {
    let w = ReviewWindow::new()?;
    let path = args
        .get("--translated-dir")
        .map(|dir| Path::new(dir).join("translation_translated.json"))
        .or_else(|| args.get("--initial-input").map(PathBuf::from));
    let integrated = path.is_some();
    w.set_integrated(integrated);
    w.set_app_icon(icon());
    w.set_filter_index(if integrated { 0 } else { 2 });
    w.set_status("请选择一个翻译 JSON 文件。".into());
    w.set_preview("尚未执行规则预览。".into());
    let mut editor = Editor {
        root: bridge::root()?,
        game: args.get("--game-path").map(PathBuf::from),
        csv: args.get("--initial-fallback-csv").map(PathBuf::from),
        language: args.get("--font-language").unwrap_or("").into(),
        loading: None,
        book: None,
        exported: vec![],
        visible: vec![],
        selected: None,
        editing: None,
        rules_dirty: false,
    };
    if let Some(path) = path {
        editor.load(&w, path);
    }
    let editor = Rc::new(RefCell::new(editor));
    let weak = w.as_weak();
    let e = editor.clone();
    w.on_select(move |index| {
        let win = weak.unwrap();
        if let Err(error) = e.borrow_mut().switch(&win, index) {
            report(&win, error);
        }
    });
    let weak = w.as_weak();
    let e = editor.clone();
    w.on_command(move |op| {
        let win = weak.unwrap();
        if let Err(error) = e.borrow_mut().command(&win, op.as_str()) {
            report(&win, error);
        }
    });
    let weak = w.as_weak();
    let e = editor.clone();
    w.on_changed_text(move |text| {
        let win = weak.unwrap();
        if let Err(error) = e.borrow_mut().metrics(&win, text.as_str()) {
            report(&win, error);
        }
    });
    let weak = w.as_weak();
    w.on_choose_rule(move |idx| weak.unwrap().set_selected_rule(idx));
    let weak = w.as_weak();
    let e = editor.clone();
    w.window().on_close_requested(move || {
        let win = weak.unwrap();
        match e.borrow_mut().leave(&win) {
            Ok(true) => CloseRequestResponse::HideWindow,
            Ok(false) => CloseRequestResponse::KeepWindowShown,
            Err(err) => {
                report(&win, err);
                CloseRequestResponse::KeepWindowShown
            }
        }
    });
    let timer = Timer::default();
    let weak = w.as_weak();
    let e = editor.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        if let Some(win) = weak.upgrade() {
            if let Err(err) = e.borrow_mut().poll(&win) {
                report(&win, err);
            }
        }
    });
    w.run()?;
    timer.stop();
    // The window closes immediately. Reap any in-flight EasyRPG query before exit.
    if let Some(rx) = editor.borrow_mut().loading.take() {
        let _ = rx.recv();
    }
    Ok(())
}
