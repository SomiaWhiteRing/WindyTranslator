#![windows_subsystem = "windows"]

mod bridge;
mod builtin;
mod dialogs;
mod pairs;
mod pictures;
mod review;

use bridge::{Event, Link};
use serde_json::{json, Value};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer,
    SharedString, Timer, TimerMode, VecModel,
};
use std::{
    collections::HashSet,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

slint::include_modules!();

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn yes(v: &Value) -> bool {
    v.as_bool().unwrap_or(false)
}
fn int(v: &Value) -> i32 {
    v.as_i64().unwrap_or_default() as i32
}
fn number(v: &Value) -> f32 {
    v.as_f64().unwrap_or_default() as f32
}
fn string(v: &Value) -> SharedString {
    text(v).into()
}
fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn model<T: 'static + Clone>(rows: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(rows)).into()
}
fn strings(v: &Value) -> ModelRc<SharedString> {
    model(array(v).iter().map(string).collect())
}
fn pixels(img: image::RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}
fn icon() -> Image {
    let data = include_bytes!("../../../assets/icon.ico");
    image::load_from_memory_with_format(data, image::ImageFormat::Ico)
        .map(|img| pixels(img.to_rgba8()))
        .unwrap_or_default()
}

const ENCODINGS: [&str; 8] = ["932", "936", "950", "949", "874", "1252", "1250", "1251"];

struct Desktop {
    win: Main,
    link: Link,
    dialogs: dialogs::Dialogs,
    online: bool,
    epoch: u64,
    editing: bool,
    dialog: bool,
    tab: i32,
    files: Vec<Group>,
    selected: HashSet<String>,
    tools: Vec<Value>,
    fonts: HashSet<String>,
    shortcut: Value,
    tool_choices: std::collections::HashMap<String, String>,
    project: Option<Instant>,
    search: Option<Instant>,
    last_click: Option<(i32, Instant)>,
    pictures: Option<pictures::Editor>,
    pairs: Option<pairs::Editor>,
}

fn append_line(previous: SharedString, value: &Value) -> SharedString {
    let mut log = previous.to_string();
    if !log.is_empty() {
        log.push('\n');
    }
    log.push_str(text(value));
    if log.len() > 100_000 {
        if let Some((i, _)) = log
            .char_indices()
            .find(|(i, c)| *i >= log.len() - 80000 && *c == '\n')
        {
            log.drain(..=i);
        }
    }
    log.into()
}

impl Desktop {
    fn new(win: Main, link: Link) -> Self {
        let l = link.clone();
        win.on_path_edited(move |path| l.local(json!({"edit_path":path.as_str()})));
        let l = link.clone();
        win.on_filter(move |_| l.local(json!({"search":true})));
        let l = link.clone();
        win.on_click_row(move |i| l.local(json!({"click":i})));
        let l = link.clone();
        win.on_mark(move |i| l.local(json!({"mark":i})));
        let l = link.clone();
        win.on_act(move |name| l.local(json!({"action":name.as_str()})));
        let l = link.clone();
        win.on_tab(move |page| l.local(json!({"tab":page})));
        let l = link.clone();
        win.on_set_encoding(move |i| l.local(json!({"encoding":i})));
        let l = link.clone();
        win.on_open_pictures(move || l.local(json!({"action":"pictures"})));
        let l = link.clone();
        win.on_open_group(move |i| l.local(json!({"group":i})));
        let l = link.clone();
        win.on_tool_change(move |i, j| l.local(json!({"tool":i,"index":j})));
        let l = link.clone();
        win.on_font_choice(move |i, j| {
            l.send(json!({"op":"font","name":"pick","slot":i,"index":j}))
        });
        let l = link.clone();
        win.on_change_sample(move || l.local(json!({"sample":true})));
        let l = link.clone();
        win.window().on_close_requested(move || {
            l.local(json!({"close":true}));
            CloseRequestResponse::KeepWindowShown
        });
        Self {
            win,
            link,
            dialogs: dialogs::Dialogs::default(),
            online: false,
            epoch: 0,
            editing: false,
            dialog: false,
            tab: 0,
            files: vec![],
            selected: HashSet::new(),
            tools: vec![],
            fonts: HashSet::new(),
            shortcut: Value::Null,
            tool_choices: Default::default(),
            project: None,
            search: None,
            last_click: None,
            pictures: None,
            pairs: None,
        }
    }

    fn request(&self, mut msg: Value) {
        msg["epoch"] = self.epoch.into();
        self.link.send(msg);
    }

    fn reset_path(&mut self) {
        self.search = None;
        self.last_click = None;
        self.win.set_wolf(false);
        self.win.set_fonts(model(vec![]));
        self.selected.clear();
        self.files.clear();
        self.win.set_groups(model(vec![]));
        self.win.set_selected(0);
        self.win.set_marked(false);
        self.win.set_ready(false);
        self.win.set_can_submit(false);
        self.win.set_has_progress(false);
        self.win.set_search(SharedString::default());
        self.win.set_pending(0);
        self.win.set_missing(false);
        self.fault("");
        if self.win.get_page() >= 2 && self.win.get_page() != 3 {
            self.win.set_page(self.tab);
        }
    }

    fn submit_path(&mut self) {
        self.project = None;
        self.epoch += 1;
        self.request(json!({"op":"path","path":self.win.get_path().trim()}));
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self.online && self.project.is_some_and(|t| t <= now) {
            self.submit_path();
        }
        if self.search.is_some_and(|t| t <= now) {
            self.search = None;
            self.win.invoke_reset_scroll();
            self.request(json!({"op":"search","query":self.win.get_search().as_str()}));
        }
        if let Some(p) = self.pictures.as_mut() {
            p.tick();
        }
    }

    fn flags(&self) {
        self.win
            .set_locked(self.editing || self.dialog || self.dialogs.open());
    }

    fn user(&mut self, v: Value) {
        if self.dialogs.user(&v, &self.link) {
            self.flags();
            return;
        }
        if v.get("close").is_some() {
            if let Some(p) = &self.pictures {
                p.request_close();
            } else if let Some(editor) = &self.pairs {
                editor.request_close();
            } else if !self.dialog {
                if self.win.get_busy()
                    && !windy_backend::builtin::confirm(
                        "确认退出",
                        "有后台任务正在运行，确定停止任务并退出吗？",
                    )
                {
                    return;
                }
                self.win.set_status("正在停止并保存…".into());
                self.link.send(json!({"op":"close"}));
            }
            return;
        }
        if self.editing || self.dialog {
            return;
        }
        if let Some(path) = v.get("edit_path") {
            self.reset_path();
            self.project = Some(
                Instant::now() + Duration::from_millis(if text(path).len() > 8 { 60 } else { 250 }),
            );
            return;
        }
        if self.project.is_some() && self.online {
            self.submit_path();
        }
        if let Some(index) = v.get("tab") {
            let tab = int(index);
            if tab <= 1 {
                self.tab = tab;
                self.request(json!({"op":"mode","mode":if tab==0 {"easy"}else{"pro"}}));
            }
            self.request(json!({"op":"tab","tab":tab}));
        } else if v.get("search").is_some() {
            self.search = Some(Instant::now() + Duration::from_millis(90));
        } else if let Some(index) = v.get("click") {
            let i = int(index);
            self.mark(i);
            if self
                .last_click
                .is_some_and(|(id, t)| id == i && t.elapsed() < Duration::from_millis(500))
            {
                self.last_click = None;
                self.user(json!({"group":i}));
            } else {
                self.last_click = Some((i, Instant::now()));
            }
        } else if let Some(index) = v.get("mark") {
            self.mark(int(index));
        } else if let Some(index) = v.get("group") {
            if let Some(row) = self.files.get(int(index) as usize) {
                self.request(json!({"op":"pairs","name":row.file.as_str()}));
            }
        } else if let Some(index) = v.get("encoding") {
            self.request(json!({"op":"option","name":"legacy_encoding","value":ENCODINGS[int(index) as usize]}));
        } else if let Some(index) = v.get("tool") {
            self.tool(int(index) as usize, int(&v["index"]));
        } else if v.get("sample").is_some() {
            if let Ok(size) = self.win.get_sample_size().parse::<i32>() {
                self.request(json!({"op":"font","name":"sample","size":size.clamp(8,48),"value":self.win.get_sample().as_str()}));
            }
        } else if let Some(name) = v.get("action") {
            match text(name) {
                "focus"=>{},
                "notify"=>self.request(json!({"op":"option","name":"notify","value":!self.win.get_notify()})),
                "auto"=>self.request(json!({"op":"option","name":"auto_import_after_release","value":!self.win.get_auto_import()})),
                "restore_font"|"apply_font"=>self.request(json!({"op":"font","name":if name=="restore_font" {"restore"} else {"apply"}})),
                "submit"=>{
                    let names:Vec<_>=self.files.iter().filter(|r|r.checked).map(|r|r.file.as_str()).collect();
                    self.request(json!({"op":"submit","names":names}));
                }
                "pictures"|"results"=>{
                    self.editing=true;
                    self.flags();
                    self.request(json!({"op":"pictures","result":name=="results"}));
                }
                "run_tool"|"set_tool"=>self.launch_tool(name=="set_tool"),
                _=>self.request(json!({"op":"action","name":name})),
            }
        }
    }

    fn mark(&mut self, index: i32) {
        let all = self.win.get_marked();
        for (i, row) in self.files.iter_mut().enumerate() {
            if row.done || (index >= 0 && i != index as usize) {
                continue;
            }
            row.checked = if index < 0 { !all } else { !row.checked };
            if row.checked {
                self.selected.insert(row.file.to_string());
            } else {
                self.selected.remove(row.file.as_str());
            }
            self.win.get_groups().set_row_data(i, row.clone());
        }
        self.update_selection();
    }

    fn update_selection(&self) {
        let count = self.files.iter().filter(|r| r.checked).count();
        self.win.set_selected(count as i32);
        self.win
            .set_marked(count > 0 && self.files.iter().all(|r| r.checked || r.done));
        self.win
            .set_can_submit(self.files.iter().any(|r| r.checked && r.available));
    }

    fn progress(&mut self, msg: &Value) {
        if text(&msg["query"]) != self.win.get_search().trim() {
            return;
        }
        self.files = array(&msg["groups"])
            .iter()
            .map(|v| {
                let (n, total) = (int(&v[2]), int(&v[4]));
                let done = n == total;
                let percent = if done {
                    100
                } else {
                    (100. * n as f64 / total as f64).round_ties_even().min(99.) as i32
                };
                if done {
                    self.selected.remove(text(&v[0]));
                }
                Group {
                    file: string(&v[0]),
                    title: string(&v[1]),
                    done,
                    available: yes(&v[5]),
                    checked: self.selected.contains(text(&v[0])),
                    ratio: if done { 1. } else { n as f32 / total as f32 },
                    numbers: format!("{n} / {total}   {percent}%").into(),
                    status: if int(&v[3]) > 0 {
                        "需修正"
                    } else if done {
                        "已完成"
                    } else if yes(&v[6]) {
                        "待导入"
                    } else {
                        "待翻译"
                    }
                    .into(),
                }
            })
            .collect();
        self.win.set_groups(model(self.files.clone()));
        self.win.set_ready(yes(&msg["pictures"]));
        self.win.set_missing(yes(&msg["missing"]));
        self.win.set_has_progress(yes(&msg["visible"]));
        self.fault(text(&msg["fault"]));
        self.update_selection();
    }

    fn fault(&self, kind: &str) {
        let (label, button) = match kind {
            "" => ("", ""),
            "authentication" => ("密钥或权限异常", "检查并继续"),
            "quota" => ("余额不足", "检查并继续"),
            "configuration" => ("接口配置异常", "检查并继续"),
            "busy" => ("另一实例正在处理此作品", "检查占用"),
            "transient" => ("连接失败或响应不完整", "稍后续跑"),
            "rate" => ("接口限流", "稍后续跑"),
            "empty" => ("接口未返回有效译文", "检查并继续"),
            _ => ("接口调用失败", "检查并继续"),
        };
        self.win.set_fault(if kind.is_empty() {
            SharedString::default()
        } else {
            format!("任务暂停：{label}").into()
        });
        self.win.set_config_allowed(kind != "busy");
        self.win.set_recovery(button.into());
    }

    fn tool(&mut self, idx: usize, option: i32) {
        let Some(t) = self.tools.get(idx) else {
            self.win.set_tool_info(
                "未发现可用工具。请将带 manifest.json 的工具目录放入 tools。".into(),
            );
            self.win.set_tool_options(model(vec![]));
            self.win.set_tool_shortcut(false);
            self.win.set_tool_can_run(false);
            return;
        };
        self.win.set_tool_index(idx as i32);
        let registered = t["id"] == self.shortcut["tool_id"];
        let opts = array(&t["options"]);
        let id = text(&t["id"]);
        if let Some(item) = opts.get(option as usize) {
            self.tool_choices
                .insert(id.to_owned(), text(&item[0]).to_owned());
        }
        let saved = if registered && option < 0 {
            self.shortcut["launch_option_id"].as_str()
        } else {
            self.tool_choices.get(id).map(String::as_str)
        };
        let chosen = opts
            .iter()
            .position(|o| o[0].as_str() == saved)
            .unwrap_or(0) as i32;
        self.win
            .set_tool_options(model(opts.iter().map(|o| string(&o[1])).collect()));
        self.win.set_tool_option(chosen);
        self.win.set_tool_info(
            format!(
                "{}\n版本：{}\n作者：{}\n\n{}{}",
                text(&t["name"]),
                text(&t["version"]),
                text(&t["author"]),
                text(&t["description"]),
                if yes(&t["available"]) {
                    ""
                } else {
                    "\n状态检查未通过"
                }
            )
            .into(),
        );
        self.win
            .set_tool_can_run(yes(&t["available"]) && !yes(&t["running"]));
        self.win
            .set_tool_shortcut(yes(&t["shortcut"]) && yes(&t["available"]));
        self.win.set_tool_registered(registered);
        self.win.set_tool_label(string(&t["label"]));
        if registered && option >= 0 {
            self.launch_tool(true);
        }
    }

    fn launch_tool(&self, shortcut: bool) {
        if let Some(t) = self.tools.get(self.win.get_tool_index() as usize) {
            self.request(json!({"op":"tool","id":t["id"],"option":t["options"][self.win.get_tool_option() as usize][0],"shortcut":shortcut}));
        }
    }

    fn receive(
        &mut self,
        v: Value,
        img: Option<image::RgbaImage>,
    ) -> Result<(), slint::PlatformError> {
        let event = text(&v["event"]);
        if !matches!(
            event,
            "log" | "ready" | "tools" | "tool_log" | "working" | "state" | "status"
        ) && v["epoch"].as_u64() != Some(self.epoch)
        {
            if event == "options" {
                // The controller waits synchronously for every options reply.
                self.link.send(json!({"op":"answer","accepted":false}));
            }
            return Ok(());
        }
        let w = &self.win;
        match event {
            "ready" => {
                self.online = true;
                w.set_version(string(&v["version"]));
                self.tab = if v["mode"] == "pro" { 1 } else { 0 };
                w.set_page(self.tab);
                w.set_connected(true);
                if let Some(path) = bridge::argument("--game") {
                    w.set_path(path.to_string_lossy().as_ref().into());
                    self.submit_path();
                }
            }
            "state" => {
                w.set_busy(yes(&v["busy"]));
                w.set_format(string(&v["format"]));
                w.set_utf8(yes(&v["utf8"]));
                w.set_upgrade(yes(&v["notice"]));
                w.set_wolf(yes(&v["wolf"]));
                w.set_notify(yes(&v["notify"]));
                w.set_auto_import(yes(&v["auto"]));
                w.set_shortcut(string(&v["shortcut"][0]));
                w.set_shortcut_ok(yes(&v["shortcut"][1]));
                w.set_rtp(string(&v["rtp"]));
                w.set_encoding(
                    ENCODINGS
                        .iter()
                        .position(|c| *c == text(&v["encoding"]))
                        .unwrap_or(1) as i32,
                );
                self.dialog = yes(&v["modal"]);
                self.flags();
            }
            "working" => {
                self.dialogs.busy(yes(&v["busy"]));
                w.set_busy(yes(&v["busy"]));
                if let Some(p) = self.pairs.as_ref() {
                    p.busy(yes(&v["busy"]));
                }
            }
            "status" => w.set_status(string(&v["text"])),
            "log" => {
                w.set_log(append_line(w.get_log(), &v["text"]));
                w.invoke_end_log();
            }
            "tools_help" => {
                windy_backend::builtin::message("这是什么", text(&v["text"]), false);
            }
            "tool_log" => {
                w.set_tool_log(append_line(w.get_tool_log(), &v["text"]));
                w.invoke_end_tools();
            }
            "easy_status" => w.set_easy_message(string(&v["text"])),
            "easy_progress" => w.set_percent(number(&v["value"])),
            "path" => {
                if self.project.is_none() && w.get_path().as_str() != text(&v["path"]) {
                    self.reset_path();
                    self.win.set_path(string(&v["path"]));
                }
            }
            "availability" => {
                if !yes(&v["loading"]) || yes(&v["visible"]) {
                    w.set_has_progress(yes(&v["visible"]));
                }
                if !yes(&v["visible"]) && !yes(&v["loading"]) && w.get_page() == 2 {
                    w.set_page(self.tab);
                }
                w.set_ready(false);
            }
            "progress" => self.progress(&v),
            "picture_result" => w.set_pending(int(&v["count"])),
            "fault" => self.fault(text(&v["kind"])),
            "tools" => {
                let selected = self
                    .tools
                    .get(w.get_tool_index() as usize)
                    .map(|item| &item["id"])
                    .unwrap_or(&v["shortcut"]["tool_id"])
                    .clone();
                self.tools = array(&v["items"]).to_vec();
                self.shortcut = v["shortcut"].clone();
                w.set_tools(model(
                    self.tools.iter().map(|t| string(&t["name"])).collect(),
                ));
                let idx = self
                    .tools
                    .iter()
                    .position(|item| item["id"] == selected)
                    .unwrap_or(0);
                self.tool(idx, -1);
            }
            "font_status" => {
                w.set_font_state(string(&v["status"]));
                w.set_sample(string(&v["sample"]));
                w.set_sample_size(int(&v["size"]).to_string().into());
                w.set_fonts(model(vec![]));
                w.set_apply_font(false);
            }
            "fonts" => {
                for file in array(&v["paths"]).iter().map(text) {
                    if self.fonts.insert(file.to_owned()) {
                        if let Ok(bytes) = std::fs::read(file) {
                            let blob = slint::fontique_011::fontique::Blob::new(
                                std::sync::Arc::new(bytes),
                            );
                            slint::fontique_011::shared_collection().register_fonts(blob, None);
                        }
                    }
                }
                w.set_sample(string(&v["sample"]));
                w.set_sample_size(int(&v["size"]).to_string().into());
                w.set_size(number(&v["size"]));
                w.set_font_state(string(&v["status"]));
                w.set_apply_font(yes(&v["enabled"]));
                w.set_fonts(model(
                    (0..4)
                        .map(|i| FontSlot {
                            title: string(&v["slots"][i]),
                            original: string(&v["original"][i]),
                            family: string(&v["families"][i]),
                            coverage: string(&v["coverage"][i]),
                            options: strings(&v["choices"][i]),
                            current: int(&v["selected"][i]).max(0),
                        })
                        .collect(),
                ));
            }
            "update" | "update_close" | "options" | "api" | "api_show" | "api_models"
            | "api_test" | "api_close" | "dictionary" | "dictionary_close"
            | "dictionary_delete" => {
                if let Err(e) = self.dialogs.receive(&v, &self.link) {
                    if event == "options" {
                        self.link.send(json!({"op":"answer","accepted":false}));
                    }
                    return Err(e);
                }
                self.flags();
            }
            "failed" => {
                w.set_status(string(&v["text"]));
                if let Some(p) = &self.pictures {
                    p.error(string(&v["text"]));
                }
                if let Some(p) = &self.pairs {
                    p.error(string(&v["text"]));
                }
                self.editing = self.pictures.is_some() || self.pairs.is_some();
                self.flags();
            }
            "pairs" | "pair_rows" | "details" => {
                if event == "pairs" && self.pairs.is_none() {
                    self.pairs = Some(pairs::Editor::new(self.link.clone())?);
                    self.editing = true;
                    self.flags();
                }
                if let Some(p) = self.pairs.as_mut() {
                    p.receive(&v)?;
                }
            }
            "pairs_closed" => {
                self.pairs = None;
                self.editing = false;
                self.flags();
            }
            "picture_closed" => {
                self.pictures = None;
                self.editing = false;
                self.flags();
            }
            e if e.starts_with("photo_") => {
                if event == "photo_list" && self.pictures.is_none() {
                    self.pictures = Some(pictures::Editor::new(self.link.clone())?);
                    self.editing = true;
                    self.flags();
                }
                if let Some(p) = self.pictures.as_mut() {
                    p.receive(&v, img)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "--run-tool")
    {
        std::process::exit(builtin::run());
    }
    if std::env::args_os().nth(1).is_some_and(|a| a == "--stdio") {
        return bridge::stdio();
    }
    #[cfg(windows)]
    let _installation = match windy_backend::Installation::start(&bridge::root()?) {
        Ok(Some(guard)) => guard,
        Ok(None) => return Ok(()),
        Err(error) => {
            windy_backend::builtin::message("WindyTranslator", &format!("{error:#}"), false);
            return Err(error.into());
        }
    };
    let (tx, rx) = mpsc::channel();
    let win = Main::new()?;
    // Do not acknowledge an update if window creation or rendering fails.
    win.set_app_icon(icon());
    win.show()?;
    let link = bridge::spawn(tx)?;
    let mut app = Desktop::new(win, link);
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(8), move || {
        for message in rx.try_iter().take(100) {
            match message {
                Event::User(v) => app.user(v),
                Event::Data(v, pixels) => {
                    if let Err(e) = app.receive(v, pixels) {
                        app.win.set_status(e.to_string().into());
                    }
                }
                Event::Error(e) => app.win.set_status(e.into()),
                Event::Exit => {
                    let _ = slint::quit_event_loop();
                    return;
                }
            }
        }
        app.tick();
    });
    slint::run_event_loop_until_quit()?;
    drop(timer);
    Ok(())
}
