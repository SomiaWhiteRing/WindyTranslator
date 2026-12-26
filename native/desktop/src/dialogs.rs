use super::*;

fn find(items: &Value, selected: &Value) -> i32 {
    array(items)
        .iter()
        .position(|s| s == selected)
        .unwrap_or_default() as i32
}

fn input(v: &Value) -> SharedString {
    if v.is_number() {
        v.to_string().into()
    } else {
        string(v)
    }
}

fn options(v: &Value, link: &Link) -> Result<Options, slint::PlatformError> {
    let w = Options::new()?;
    w.set_app_icon(icon());
    w.set_kind(string(&v["kind"]));
    w.set_heading(string(&v["title"]));
    w.set_confirm(string(&v["confirm"]));
    w.set_prompt(string(&v["prompt"]));
    w.set_existing(yes(&v["existing"]));
    w.set_choices(strings(&v["choices"]));
    w.set_pick(int(&v["selected"]));
    w.set_checks(model(
        array(&v["checks"])
            .iter()
            .map(|r| Choice {
                label: string(&r[0]),
                checked: yes(&r[1]),
            })
            .collect(),
    ));
    let weak = w.as_weak();
    w.on_toggle(move |i| {
        let w = weak.unwrap();
        if let Some(mut row) = w.get_checks().row_data(i as usize) {
            row.checked = !row.checked;
            w.get_checks().set_row_data(i as usize, row);
            w.set_valid(w.get_checks().iter().any(|r| r.checked));
        }
    });
    let weak = w.as_weak();
    let l = link.clone();
    w.on_answer(move |yes| {
        let w = weak.unwrap();
        let checks = w.get_checks().iter().map(|c| c.checked).collect::<Vec<_>>();
        l.send(json!({"op":"answer","accepted":yes,"index":w.get_pick(),"checks":checks}));
        l.local(json!({"answered":true}));
    });
    let weak = w.as_weak();
    w.window().on_close_requested(move || {
        weak.unwrap().invoke_answer(false);
        CloseRequestResponse::KeepWindowShown
    });
    w.show()?;
    Ok(w)
}

fn api(v: &Value, link: &Link) -> Result<Api, slint::PlatformError> {
    let w = Api::new()?;
    let d = &v["data"];
    w.set_app_icon(icon());
    w.set_world(yes(&v["world"]));
    w.set_gemini(w.get_world() && d["provider"] == "gemini");
    w.set_endpoint(string(&d["api_url"]));
    w.set_secret(SharedString::default());
    w.set_key_loaded(!yes(&v["has_key"]));
    w.set_model_name(string(&d["model"]));
    let gemini = strings(&v["models"]);
    if w.get_gemini() {
        w.set_models(gemini.clone());
    }
    w.set_temp(input(&d["openai_temperature"]));
    w.set_tokens(input(&d["openai_max_tokens"]));
    w.set_batch(input(&d["batch_size"]));
    w.set_context(input(&d["context_lines"]));
    w.set_concurrency(input(&d["concurrency"]));
    w.set_base(yes(&d["enable_base_dictionary"]));
    w.set_retry(yes(&d["retry_failed_items_only"]));
    w.set_langs(strings(&v["langs"]));
    w.set_targets(strings(&v["targets"]));
    w.set_source(find(&v["langs"], &d["source_language"]));
    w.set_target(find(&v["targets"], &d["target_language"]));
    w.set_prompt_a(string(&v["prompts"][0]));
    w.set_prompt_b(string(&v["prompts"][1]));
    w.set_default_a(string(&v["defaults"][0]));
    w.set_default_b(string(&v["defaults"][1]));
    w.set_note(string(&v["note"]));
    w.set_model_status(if yes(&v["has_key"]) && !w.get_endpoint().is_empty() {
        "等待获取模型列表...".into()
    } else {
        "等待 API 地址和 Key".into()
    });
    let weak = w.as_weak();
    let l = link.clone();
    let remembered = std::cell::RefCell::new([SharedString::default(), SharedString::default()]);
    w.on_command(move |op| {
        let w = weak.unwrap();
        if w.get_blocked() {
            return;
        }
        if op == "provider" {
            let mut names = remembered.borrow_mut();
            let i = usize::from(w.get_gemini());
            names[1 - i] = w.get_model_name();
            w.set_model_name(names[i].clone());
            w.set_models(if w.get_gemini() {
                gemini.clone()
            } else {
                model(vec![])
            });
            return;
        }
        let mut data = json!({"op":"api","action":op.as_str(),"revision":w.get_revision()});
        if matches!(op.as_str(), "models" | "test" | "save") {
            data["url"] = w.get_endpoint().as_str().into();
            data["gemini"] = w.get_gemini().into();
            data["changed"] = w.get_key_changed().into();
            if w.get_key_changed() {
                data["key"] = w.get_secret().as_str().into();
            }
            data["model"] = w.get_model_name().as_str().into();
        }
        if op == "test" {
            w.set_checking(true);
            w.set_verified(false);
            w.set_note("正在测试连接...".into());
        }
        if op == "models" {
            w.set_model_status("正在获取模型列表...".into());
        }
        if op == "save" {
            data["base"] = w.get_base().into();
            data["retry"] = w.get_retry().into();
            data["temp"] = w.get_temp().as_str().into();
            data["tokens"] = w.get_tokens().as_str().into();
            data["batch_size"] = w.get_batch().as_str().into();
            data["context_lines"] = w.get_context().as_str().into();
            data["concurrency"] = w.get_concurrency().as_str().into();
            data["source"] = w
                .get_langs()
                .row_data(w.get_source() as usize)
                .unwrap_or_default()
                .as_str()
                .into();
            data["target"] = w
                .get_targets()
                .row_data(w.get_target() as usize)
                .unwrap_or_default()
                .as_str()
                .into();
            data["prompts"] = json!([w.get_prompt_a().as_str(), w.get_prompt_b().as_str()]);
        }
        l.send(data);
    });
    let weak = w.as_weak();
    w.window().on_close_requested(move || {
        weak.unwrap().invoke_command("close".into());
        CloseRequestResponse::KeepWindowShown
    });
    w.show()?;
    Ok(w)
}

struct Table {
    window: Dictionary,
    pages: [ModelRc<WordRow>; 2],
    headers: [ModelRc<SharedString>; 2],
}
impl Table {
    fn pages(v: &Value) -> [ModelRc<WordRow>; 2] {
        [0usize, 1].map(|i| {
            model(
                array(&v["tables"][i])
                    .iter()
                    .map(|row| WordRow {
                        cells: strings(row),
                        chosen: false,
                    })
                    .collect(),
            )
        })
    }

    fn new(v: &Value, link: &Link) -> Result<Self, slint::PlatformError> {
        let w = Dictionary::new()?;
        w.set_app_icon(icon());
        w.set_heading(string(&v["title"]));
        w.set_base(yes(&v["base"]));
        let pages = Self::pages(v);
        let headers = [0usize, 1].map(|i| strings(&v["headers"][i]));
        let l = link.clone();
        w.on_switch_page(move |page| l.local(json!({"dict_page":page})));
        let l = link.clone();
        w.on_select(move |i, add| l.local(json!({"dict_select":i,"add":add})));
        let l = link.clone();
        w.on_command(move |op| l.local(json!({"dict_op":op.as_str()})));
        let l = link.clone();
        w.window().on_close_requested(move || {
            l.local(json!({"dict_op":"close"}));
            CloseRequestResponse::KeepWindowShown
        });
        let editor = Self {
            window: w,
            pages,
            headers,
        };
        editor.switch(0);
        editor.window.show()?;
        Ok(editor)
    }

    fn switch(&self, i: usize) {
        self.window.set_page(i as i32);
        self.window.set_columns(self.headers[i].clone());
        self.window.set_words(self.pages[i].clone());
        self.window
            .set_has_selection(self.pages[i].iter().any(|r| r.chosen));
        self.window.invoke_top();
    }
    fn select(&self, index: usize, add: bool) {
        let rows = self.window.get_words();
        for (i, mut r) in rows.iter().enumerate() {
            let chosen = if add {
                (i == index) != r.chosen
            } else {
                i == index
            };
            if r.chosen != chosen {
                r.chosen = chosen;
                rows.set_row_data(i, r);
            }
        }
        self.window.set_has_selection(rows.iter().any(|r| r.chosen));
    }
    fn command(&mut self, op: &str, link: &Link) {
        if self.window.get_busy() {
            return;
        }
        let p = self.window.get_page() as usize;
        let rows = &self.pages[p];
        if op == "add" || op == "delete" {
            let mut new_rows: Vec<_> = rows.iter().filter(|r| op == "add" || !r.chosen).collect();
            if op == "add" {
                for r in &mut new_rows {
                    r.chosen = false;
                }
                new_rows.push(WordRow {
                    cells: model(vec![SharedString::default(); self.headers[p].row_count()]),
                    chosen: true,
                });
            }
            self.pages[p] = model(new_rows);
            self.window.set_words(self.pages[p].clone());
            self.window.set_has_selection(op == "add");
            if op == "add" {
                self.window.invoke_scroll_end();
            }
        } else {
            let mut data = json!({"op":"dict","action":op,"page":p,"count":rows.iter().filter(|r|r.chosen).count()});
            if matches!(op, "save" | "apply") {
                let tables: Vec<Vec<Vec<String>>> = self
                    .pages
                    .iter()
                    .map(|t| {
                        t.iter()
                            .map(|row| row.cells.iter().map(|s| s.to_string()).collect())
                            .collect()
                    })
                    .collect();
                data["tables"] = json!(tables);
            }
            link.send(data);
        }
    }
}
impl Drop for Table {
    fn drop(&mut self) {
        let _ = self.window.hide();
    }
}

#[derive(Default)]
pub struct Dialogs {
    options: Option<Options>,
    api: Option<Api>,
    dictionary: Option<Table>,
    update: Option<Update>,
}
impl Dialogs {
    pub fn open(&self) -> bool {
        self.update.is_some()
            || self.api.is_some()
            || self.dictionary.is_some()
            || self.options.is_some()
    }
    pub fn user(&mut self, v: &Value, link: &Link) -> bool {
        if v.get("answered").is_some() {
            if let Some(w) = self.options.take() {
                let _ = w.hide();
            }
            return true;
        }
        if let Some(d) = self.dictionary.as_mut() {
            if let Some(page) = v.get("dict_page") {
                d.switch(int(page) as usize);
            }
            if let Some(index) = v.get("dict_select") {
                d.select(int(index) as usize, yes(&v["add"]));
            }
            if let Some(op) = v.get("dict_op") {
                d.command(text(op), link);
            }
            return true;
        }
        self.open()
    }

    pub fn busy(&self, b: bool) {
        if let Some(d) = &self.dictionary {
            d.window.set_busy(b);
        }
    }
    pub fn receive(&mut self, v: &Value, link: &Link) -> Result<(), slint::PlatformError> {
        match text(&v["event"]) {
            "update" => {
                if self.update.is_none() {
                    let w = Update::new()?;
                    w.set_app_icon(icon());
                    let l = link.clone();
                    let weak = w.as_weak();
                    w.on_command(move |op|{
                        let w=weak.unwrap();
                        l.send(json!({"op":"update","action":op.as_str(),"auto":w.get_automatic(),"report":w.get_reporting()}));
                    });
                    let weak = w.as_weak();
                    w.window().on_close_requested(move || {
                        weak.unwrap().invoke_command("close".into());
                        CloseRequestResponse::KeepWindowShown
                    });
                    w.show()?;
                    self.update = Some(w);
                }
                let w = self.update.as_ref().unwrap();
                w.set_status(string(&v["status"]));
                w.set_version(string(&v["version"]));
                w.set_notes(string(&v["notes"]));
                w.set_primary(string(&v["primary"]));
                w.set_later(string(&v["later"]));
                w.set_automatic(yes(&v["auto"]));
                w.set_reporting(yes(&v["report"]));
                w.set_busy(yes(&v["busy"]));
                w.set_updating(yes(&v["updating"]));
                w.set_percent(number(&v["progress"]));
            }
            "update_close" => {
                if let Some(w) = self.update.take() {
                    let _ = w.hide();
                }
            }
            "options" => self.options = Some(options(v, link)?),
            "api" => self.api = Some(api(v, link)?),
            "api_show" => {
                if let Some(w) = &self.api {
                    if !w.get_key_changed() {
                        w.set_secret(string(&v["key"]));
                        w.set_key_loaded(true);
                        w.set_reveal(true);
                    }
                }
            }
            "api_models" => {
                if let Some(w) = &self.api {
                    if int(&v["revision"]) == w.get_revision() {
                        w.set_models(strings(&v["models"]));
                        w.set_model_status(string(&v["note"]));
                    }
                }
            }
            "api_test" => {
                if let Some(w) = &self.api {
                    if int(&v["revision"]) == w.get_revision() {
                        w.set_note(string(&v["note"]));
                        w.set_verified(yes(&v["ok"]));
                        w.set_checking(false);
                    }
                }
            }
            "api_close" => {
                if let Some(w) = self.api.take() {
                    let _ = w.hide();
                }
            }
            "dictionary" => {
                if let Some(table) = &mut self.dictionary {
                    // Applying the base dictionary refreshes the open editor.
                    // Keep its HWND alive for the modal completion dialog.
                    table.pages = Table::pages(v);
                    table.switch(table.window.get_page() as usize);
                } else {
                    self.dictionary = Some(Table::new(v, link)?);
                }
                if let Some(w) = &self.api {
                    w.set_blocked(true);
                }
            }
            "dictionary_close" => {
                self.dictionary = None;
                if let Some(w) = &self.api {
                    w.set_blocked(false);
                }
            }
            "dictionary_delete" => {
                if let Some(d) = self.dictionary.as_mut() {
                    d.command("delete", link);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
