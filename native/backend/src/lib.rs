//! One Rust session per window or external client. A single task thread owns
//! the project, so a save and a background refresh cannot publish mixed data.
pub mod api;
pub mod builtin;
mod correction;
pub mod dictionary;
mod engine;
mod fonts;
mod import_images;
// Original f788 direct reader/renderer with independent physical write authority.
#[allow(dead_code)]
pub(crate) mod legacy_picture;
mod marshal;
#[cfg(windows)]
mod notifications;
mod other;
pub mod pairs;
mod photos;
mod picture_upgrade;
pub mod project;
mod raster;
mod reports;
mod rm3020;
pub mod scripts;
mod settings;
pub mod shell;
pub mod storage;
mod supplement;
mod tools;
mod updates;
#[cfg(windows)]
pub use updates::Installation;
mod wolf;
use crate::{project::*, storage::*};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
};

enum Incoming {
    Request(Value),
    UpdateChecked,
    ToolLog(String, bool),
    ToolFinished {
        id: String,
        game: Option<PathBuf>,
        result: String,
        failed: bool,
    },
}

pub struct Events {
    queue: std::sync::mpsc::Sender<Incoming>,
    send: Box<dyn Fn(Value, Option<image::RgbaImage>) + Send>,
    epoch: u64,
    stop: Arc<AtomicBool>,
    logfile: Option<std::fs::File>,
}
impl Events {
    pub fn push(&self, data: Value) {
        self.emit(data, None)
    }
    pub fn emit(&self, mut data: Value, pixels: Option<image::RgbaImage>) {
        data["epoch"] = self.epoch.into();
        (self.send)(data, pixels);
    }
    pub fn log(&self, msg: &str) {
        let text = format!("[{}] {msg}", time_string());
        if let Some(mut file) = self.logfile.as_ref() {
            let _ = writeln!(file, "{text}");
        }
        self.push(json!({"event":"log","text":text}));
    }
    pub fn running(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed), "正在停止并保存…");
        Ok(())
    }
    pub fn status(&self, msg: &str) {
        self.push(json!({"event":"status","text":msg}));
    }
}
fn time_string() -> String {
    #[cfg(windows)]
    {
        let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
        format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}
pub struct Session {
    root: PathBuf,
    modules: PathBuf,
    cfg: Value,
    out: Events,
    reports: reports::Reporter,
    paths: Option<Paths>,
    project: Option<Project>,
    pairs: pairs::Editor,
    photos: Option<photos::Editor>,
    choice: String,
    options: Vec<String>,
    world: bool,
    tested: Option<Value>,
    base: bool,
    tools: tools::Tools,
    fonts: Option<fonts::Fonts>,
    settings: Value,
    dirty: bool,
    update_info: Value,
    updating: bool,
    config_valid: bool,
}
fn version(root: &Path) -> String {
    if let Ok(build) = object(&root.join("_internal/build-info.json")) {
        if let Some(v) = build["version"].as_str() {
            return v.into();
        }
    }
    format!(
        "{}（源码）",
        include_str!("../../../RELEASE.md")
            .lines()
            .next()
            .unwrap_or_default()
            .trim_start_matches("# ")
    )
}
impl Session {
    fn save_config(&mut self) -> Result<()> {
        ensure!(self.config_valid, "无法读取原配置，未覆盖 app_config.json");
        save(&self.root.join("app_config.json"), &self.cfg)?;
        self.dirty = false;
        Ok(())
    }
    fn paths(&self) -> Result<&Paths> {
        self.paths.as_ref().context("请先选择一个有效的游戏目录。")
    }
    fn project(&self) -> Result<&Project> {
        self.project.as_ref().context("请先制作 JSON 文件。")
    }
    fn reload(&mut self) -> Result<()> {
        let Some(path) = &self.paths else {
            return Ok(());
        };
        let previous = self.project.take();
        self.out
            .push(json!({"event":"availability","visible":path.source.is_file(),"loading":true}));
        if path.source.is_file()
            && self.settings["game_paths"][&path.key]["picture_catalog_pending"] != true
        {
            // Rebuild absent/replaced scope before displaying it. Failure
            // cannot publish old fields from another game.
            if let Err(e) = supplement::refresh(path, &self.modules, s(&self.settings["game_paths"][&path.key]["source_encoding"])) {
                self.out.log(&format!("补充提取清单未就绪：{e:#}"));
            }
            let mut p = Project::open(path)?;
            if let Some(prev) = previous {
                p.query = prev.query;
                p.drafts = prev.drafts;
            }
            self.out.push(p.summary());
            self.project = Some(p);
        } else {
            self.out
                .push(json!({"event":"availability","visible":false,"loading":false}));
        }
        Ok(())
    }
    fn open(&mut self, game: &str) -> Result<()> {
        ensure!(
            self.photos.is_none() && self.pairs.name.is_empty(),
            "请先关闭编辑窗口。"
        );
        self.project = None;
        self.paths = None;
        self.fonts = None;
        self.settings = json!({});
        self.choice.clear();
        let path = Path::new(game.trim().trim_matches('"'));
        self.out.push(json!({"event":"picture_result","count":0}));
        self.out
            .push(json!({"event":"availability","visible":false,"loading":false}));
        self.tools.directory = path.is_dir().then(|| path.to_path_buf());
        if detect(path).is_none() {
            self.state();
            return Ok(());
        }
        let paths = Paths::new(&self.root, path)?;
        let rm = paths.engine == Engine::Rm;
        self.settings = object(&paths.settings())?;
        if paths.engine == Engine::Wolf {
            self.fonts = fonts::Fonts::load(&paths,&self.modules)?;
            if let Some(f) = &self.fonts {
                f.send(&self.out);
            }
        }
        self.paths = Some(paths);
        if rm {
            let pack = if path.join("accord.dll").is_file() {
                "2003steam"
            } else if path.join("ultimate_rt_eb.dll").is_file() {
                "2003"
            } else {
                "2000"
            };
            if let Some(options) = self.cfg["pro_mode_settings"]["rtp_options"].as_object_mut() {
                for (id, enabled) in options {
                    *enabled = (id == pack).into();
                }
            }
            self.ensure_profile()?;
            self.upgrade_pictures()?;
        }
        self.state();
        self.reload()
    }
    fn progress(&mut self, msg: &Value) -> Result<()> {
        match s(&msg["op"]) {
            "search" => {
                if let Some(p) = self.project.as_mut() {
                    p.query = s(&msg["query"]).trim().into();
                    self.out.push(p.summary());
                }
            }
            "pairs" => {
                self.pairs = pairs::Editor::open(self.project()?, s(&msg["name"]))?;
                self.out.push(self.pairs.event(self.project()?));
            }
            "pair" if msg["action"] == "close" => {
                self.pairs = pairs::Editor::default();
                self.out.push(json!({"event":"pairs_closed"}));
                self.out.push(self.project()?.summary());
            }
            "pair" if msg["action"] == "retry" => {
                let keys = list(&msg["indices"])
                    .iter()
                    .filter_map(|n| self.pairs.owners.get(n.as_u64()? as usize).cloned())
                    .collect();
                self.translate(keys, false)?;
                self.refresh_pairs()?;
            }
            "pair" => {
                let p = self.project.as_mut().context("未打开工程")?;
                let event = self.pairs.change(p, msg)?;
                if event.is_null() {
                    self.reload()?;
                    self.refresh_pairs()?;
                } else {
                    self.out.push(event);
                }
            }
            "submit" => {
                let p = self.project()?;
                let names = serde_json::from_value(msg["names"].clone())?;
                let keys = p
                    .progress
                    .new_pairs(names)
                    .into_iter()
                    .map(|(f, k)| (f.to_owned(), k.to_owned()))
                    .filter(|k| !p.drafts.contains_key(k))
                    .collect();
                self.translate(keys, false)?;
            }
            "pictures" => {
                let encoding = self.target().to_owned();
                let p = self.project.as_mut().context("未打开工程")?;
                let mut e = photos::Editor::open(
                    p,
                    &self.modules,
                    &encoding,
                    settings::language(&self.cfg),
                    msg["result"] == true,
                )?;
                e.initial(p, &self.out)?;
                self.photos = Some(e);
            }
            "picture" => {
                if shell::interactive()
                    && msg["action"] == "review"
                    && self
                        .photos
                        .as_ref()
                        .zip(self.project.as_ref())
                        .is_some_and(|(e, p)| e.needs_save_before_review(p))
                {
                    if !engine::confirm("图片翻译", "保存译文后切换？") {
                        return Ok(());
                    }
                    // Reload saved scripts before the new tab performs its preflight.
                    self.progress(&json!({"op":"picture","action":"save"}))?;
                }
                let e = self.photos.as_mut().context("图片窗口已关闭")?;
                let p = self.project.as_mut().context("未打开工程")?;
                match e.dispatch(p, msg, &self.out)? {
                    photos::Effect::Close => {
                        self.photos = None;
                        self.out.push(json!({"event":"picture_closed"}));
                    }
                    photos::Effect::Saved => {
                        self.reload()?;
                        if let (Some(e), Some(p)) = (&mut self.photos, &mut self.project) {
                            p.album.read_scripts(&p.paths, &p.catalog)?;
                            e.refresh(p, &self.out)?;
                        }
                    }
                    photos::Effect::None => {}
                }
            }
            _ => bail!("未知操作"),
        }
        Ok(())
    }
    fn refresh_pairs(&mut self) -> Result<()> {
        if !self.pairs.name.is_empty() {
            self.pairs = pairs::Editor::open(self.project()?, &self.pairs.name)?;
            self.out.push(self.pairs.event(self.project()?));
        }
        Ok(())
    }
    fn translate(&mut self, keys: Vec<(String, String)>, full:bool) -> Result<()> {
        self.out.status("正在翻译…");
        let mut fault=String::from("transient");
        let result = api::translate(
            self.project()?,
            &self.cfg,
            &self.modules, keys, full,
            &self.out.stop,
            |done, total| {
                self.out.status(&format!("已翻译 {done} / {total}"));
                self.out
                    .push(json!({"event":"easy_progress","value":100.0*done as f32/total as f32}));
            },&mut fault,
        );
        self.reload()?;
        match result {
            Ok(n) => {
                self.out.push(json!({"event":"fault","kind":""}));
                self.out.status(&format!("翻译完成，共 {n} 条。"));
                Ok(())
            }
            Err(e) => {
                self.out.push(json!({"event":"fault","kind":fault}));
                Err(e)
            }
        }
    }
    fn task(&mut self, name: &str) -> Result<()> {
        match name {
            "create_json" => {
                self.out.status("正在提取文本并创建 JSON (按文件组织)...");
                let n = scripts::create(self.paths()?)?;
                self.settings = object(&self.paths()?.settings())?;
                self.out.log(&format!("总共提取到 {n} 个原文条目。"));
                self.out.status("创建 JSON 文件完成");
                self.reload()?;
            }
            "translate" | "resume" => {
                let p = self.project()?;
                let names = p.catalog.names(false);
                let mut keys = Vec::new();
                for file in names {
                    let rows = document(&p.catalog, false, file)?;
                    for (k, meta) in map(&rows) {
                        if meta["picture_ref"].is_array() || p.catalog.completed(file, k) {
                            continue;
                        }
                        let id = s(&meta["picture_id"]);
                        if !id.is_empty() && p.album.layout["assets"].get(id).is_none() {
                            continue;
                        }
                        let f = s(&p.album.layout["assets"][id]["file"]);
                        if !id.is_empty()
                            && matches!(
                                p.album.choice(f),
                                "changed" | "external" | "ignore" | "keep"
                            )
                        {
                            continue;
                        }
                        keys.push((file.into(), k.clone()));
                    }
                }
                self.translate(keys, true)?;
            }
            "generate_dictionary" => {
                let p = self.project()?;
                let base = if self.cfg["world_dict_config"]["enable_base_dictionary"] == true {
                    self.game_base_dictionary()?
                } else {
                    None
                };
                dictionary::generate(p, &self.cfg, base.as_ref(),&self.modules)?;
                self.out.status("字典生成完成");
            }
            "release_json" => {
                let dir = self.paths()?.work.join("translated");
                let mut files = std::fs::read_dir(&dir)?
                    .filter_map(|e| e.ok())
                    .filter(|f| {
                        let path = f.path();
                        path.extension()
                            .is_some_and(|x| x.eq_ignore_ascii_case("json"))
                            && path.is_file()
                    })
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect::<Vec<_>>();
                files.sort();
                ensure!(!files.is_empty(), "没有找到翻译 JSON");
                if files.len() == 1 {
                    self.release(&files[0])?;
                } else {
                    self.options = files;
                    self.choice = "release".into();
                    self.out.push(json!({"event":"options","kind":"list","title":"选择翻译文件","prompt":"请选择要释放的翻译 JSON 文件","choices":self.options,"selected":0,"confirm":"选择"}));
                }
            }
            "easy_flow" => {
                let steps = [
                    ("initialize", "初始化"),
                    ("export", "导出文本"),
                    ("rename", "重写文件名"),
                    ("create_json", "制作JSON文件"),
                    ("generate_dictionary", "生成世界观字典"),
                    ("translate", "翻译JSON文件"),
                    ("release_json", "释放JSON文件"),
                    ("import", "导入文本"),
                ];
                for (i, (step, title)) in steps.iter().enumerate() {
                    self.out.push(json!({"event":"easy_status","text":format!("({}/{}) 正在执行: {title}...",i+1,steps.len())}));
                    self.out
                        .push(json!({"event":"easy_progress","value":i*100/steps.len()}));
                    if *step == "release_json" {
                        let p = self.paths()?;
                        scripts::release(p, &p.output)?;
                    } else {
                        self.task(step)?;
                    }
                }
                self.out
                    .push(json!({"event":"easy_status","text":"翻译完成"}));
                self.out.push(json!({"event":"easy_progress","value":100}));
            }
            "initialize" | "export" | "rename" | "import" | "import_originals" | "start_game"
            | "supplement" => {
                engine::task(
                    name,
                    self.paths()?,
                    &self.modules,
                    &self.cfg,
                    &self.settings,
                    &self.out,
                )?;
                if name != "start_game" {
                    self.settings = object(&self.paths()?.settings())?;
                    if self.paths()?.engine == Engine::Wolf {
                        self.fonts = fonts::Fonts::load(self.paths()?,&self.modules)?;
                        if let Some(f) = &self.fonts {
                            f.send(&self.out);
                        }
                    }
                    self.reload()?;
                }
            }
            _ => bail!("未知任务：{name}"),
        }
        Ok(())
    }
    fn release(&mut self, file: &str) -> Result<()> {
        let paths = self.paths()?;
        let selected = child(&paths.work.join("translated"), file)?;
        let count = scripts::release(paths, &selected)?;
        self.out
            .log(&format!("JSON 文件释放完成。总应用 {count} 翻译。"));
        self.out.status("释放 JSON 完成");
        self.reload()?;
        if self.cfg["pro_mode_settings"]["auto_import_after_release"] == true {
            self.task("import")?;
        }
        Ok(())
    }
    fn dispatch(&mut self, msg: &Value) -> Result<()> {
        let name = s(&msg["name"]);
        match s(&msg["op"]) {
            "path" => {
                self.out.epoch = msg["epoch"].as_u64().unwrap_or(self.out.epoch + 1);
                self.open(s(&msg["path"]))?;
            }
            "tab" => {
                if msg["tab"] == 2 && self.project.is_none() {
                    self.reload()?;
                }
            }
            "mode" => {
                if matches!(s(&msg["mode"]), "easy" | "pro") {
                    self.cfg["selected_mode"] = msg["mode"].clone();
                    self.dirty = true;
                }
            }
            "search" | "pairs" | "pair" | "submit" | "pictures" | "picture" => {
                self.progress(msg)?
            }
            "action" if name == "browse" => {
                if let Some(folder) = shell::pick(shell::Picker::Folder)? {
                    let Some(engine) = detect(&folder) else {
                        let reason =
                            "选择的目录不是有效的受支持游戏目录（未找到可识别的游戏数据文件）。";
                        builtin::message("路径无效", reason, false);
                        self.out.log("选择了无效的游戏目录。");
                        return Ok(());
                    };
                    let path = folder.to_str().context("目录名称无法转换为 Unicode")?;
                    self.out.push(json!({"event":"path","path":path}));
                    self.open(path)?;
                    self.out
                        .log(&format!("已选择游戏目录: {path} ({engine:?})"));
                    self.out.status("游戏目录已选择，可以开始操作。");
                }
            }
            "tool_args" => self.tools.launch(
                msg,
                &self.root,
                &self.modules,
                self.paths.as_ref(),
                &mut self.cfg,
                &self.out,
            )?,
            "tool" => {
                self.tools.launch(
                    msg,
                    &self.root,
                    &self.modules,
                    self.paths.as_ref(),
                    &mut self.cfg,
                    &self.out,
                )?;
                if msg["shortcut"] == true {
                    self.save_config()?;
                }
                self.state();
            }
            "action"
                if matches!(
                    name,
                    "shortcut" | "tools_folder" | "tools_refresh" | "tools_help"
                ) =>
            {
                self.tools.action(
                    name,
                    &self.root,
                    &self.modules,
                    self.paths.as_ref(),
                    &mut self.cfg,
                    &self.out,
                )?;
                self.state();
            }
            "action"
                if matches!(
                    name,
                    "select_rtp"
                        | "export_settings"
                        | "supplement"
                        | "output"
                        | "dismiss"
                        | "configure_gemini"
                        | "configure_deepseek"
                        | "edit_dictionary"
                        | "update"
                ) =>
            {
                self.dialog(name)?
            }
            "action" => self.task(name)?,
            "answer" => self.answer(msg)?,
            "font" => self.fonts.as_mut().context("字体不可用")?.handle(
                self.paths.as_ref().context("无效工程")?,
                &self.modules,
                msg,
                &self.out,
            )?,
            "option" => self.option(msg)?,
            "dict" => self.dict(msg)?,
            "api" => self.api(msg)?,
            "update" => self.update(msg)?,
            "refresh" => self.reload()?,
            _ => bail!("未知操作：{}", s(&msg["op"])),
        }
        Ok(())
    }
}
pub fn run(
    root: PathBuf,
    requests: Receiver<Value>,
    send: impl Fn(Value, Option<image::RgbaImage>) + Send + 'static,
) -> Result<()> {
    let logdir = root.join("logs");
    let logfile = std::fs::create_dir_all(&logdir).ok().and_then(|_| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis();
        std::fs::File::create_new(logdir.join(format!("app_{stamp}_{}.log", std::process::id())))
            .ok()
    });
    // Closing a window must interrupt a long translation at its next checkpoint.
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    let (queue, inbox) = std::sync::mpsc::channel();
    let background = queue.clone();
    let tools_queue = queue.clone();
    std::thread::spawn(move || {
        for msg in requests {
            let close = msg["op"] == "close";
            if close {
                cancel.store(true, Ordering::Relaxed);
            }
            if queue.send(Incoming::Request(msg)).is_err() || close {
                return;
            }
        }
        let _ = queue.send(Incoming::Request(json!({"op":"close"})));
    });
    let out = Events {
        queue: tools_queue,
        logfile,
        stop,
        send: Box::new(send),
        epoch: 0,
    };
    let modules = if root.join("_internal/modules").is_dir() {
        root.join("_internal/modules")
    } else {
        root.join("modules")
    };
    let (cfg, valid) = match config(&root) {
        Ok(c) => (c, true),
        Err(e) => {
            out.log(&format!("{e:#}"));
            (defaults(), false)
        }
    };
    let reports = reports::Reporter::for_app(&root, &cfg, valid);
    let mut app = Session {
        root,
        modules,
        cfg,
        out,
        reports,
        paths: None,
        project: None,
        pairs: Default::default(),
        photos: None,
        choice: String::new(),
        options: vec![],
        world: false,
        tested: None,
        base: false,
        tools: Default::default(),
        fonts: None,
        settings: json!({}),
        dirty: false,
        config_valid: valid,
        update_info: Value::Null,
        updating: false,
    };
    app.out.push(
        json!({"event":"ready","mode":app.cfg["selected_mode"],"version":version(&app.root)}),
    );
    if shell::interactive() {
        updates::acknowledge(&app.root)?;
    }
    app.tools.discover(&app.root, &app.cfg, &app.out);
    app.state();
    app.out.log("程序已启动，请选择游戏目录");
    #[cfg(windows)]
    if shell::interactive() && app.cfg["enable_completion_notification"] == true {
        // Earlier Rust builds saved the toggle without a Windows identity.
        // Reuse an existing shortcut and request permission only if missing.
        let registered = app.cfg["completion_notification_identity_registered"] == true;
        match notifications::register(!registered) {
            Ok(true) if !registered => {
                app.cfg["completion_notification_identity_registered"] = true.into();
                app.dirty = true;
            }
            Ok(false) => {
                app.cfg["enable_completion_notification"] = false.into();
                app.dirty = true;
                app.state();
            }
            Err(e) => app.out.log(&format!("注册提醒失败：{e:#}")),
            _ => {}
        }
    }
    let mut startup = None;
    if !std::env::args_os().any(|arg| arg == "--stdio")
        && app.cfg["updates"]["check_on_startup"] == true
        && std::env::var_os("WINDY_SKIP_UPDATE_CHECK").is_none()
        && updates::installed(&app.root).is_ok_and(|v| !v.is_empty())
    {
        let root = app.root.clone();
        startup = Some(std::thread::spawn(move || {
            let result = updates::check(&root);
            let _ = background.send(Incoming::UpdateChecked);
            result
        }));
    } else {
        drop(background);
    }
    for item in inbox {
        let mut msg = match item {
            Incoming::Request(msg) => msg,
            Incoming::ToolLog(text, to_main) => {
                if to_main {
                    app.out.log(&text);
                }
                app.out.push(json!({"event":"tool_log","text":text}));
                continue;
            }
            Incoming::ToolFinished {
                id,
                game,
                result,
                failed,
            } => {
                if failed {
                    app.reports.capture("tool", &result);
                    app.out.log(&result);
                }
                app.tools
                    .finished(&id, &result, &app.root, &app.cfg, &app.out);
                app.state();
                if id == "translation_issue_review"
                    && game
                        .as_ref()
                        .is_some_and(|path| app.paths.as_ref().is_some_and(|p| p.game == *path))
                    && app.photos.is_none()
                    && app.pairs.name.is_empty()
                {
                    if let Err(e) = app.reload() {
                        app.out.log(&e.to_string());
                    }
                }
                continue;
            }
            Incoming::UpdateChecked => {
                if let Some(Ok(Ok(info))) = startup.take().map(|handle| handle.join()) {
                    if info["installedRelease"].is_object()
                        && app.cfg["updates"]["check_on_startup"] == true
                        && app.photos.is_none()
                        && app.pairs.name.is_empty()
                        && app.choice.is_empty()
                    {
                        app.show_update(info);
                    }
                }
                continue;
            }
        };
        if msg["op"] == "close" {
            if valid && app.dirty {
                if let Err(e) = app.save_config() {
                    app.out.log(&e.to_string());
                }
            }
            break;
        }
        if msg["op"] == "action" && msg["name"] == "update" {
            startup = None;
        }
        if app.out.stop.load(Ordering::Relaxed) {
            continue;
        }
        if msg["op"] != "path" && msg["epoch"].as_u64().is_some_and(|v| v != app.out.epoch) {
            if let Some(id) = msg.get("request_id") {
                app.out
                    .push(json!({"event":"done","request_id":id,"ok":true}));
            }
            continue;
        }
        // Ask only for the explicit desktop action. Easy mode, automatic
        // post-release import and external clients remain non-interactive.
        if shell::interactive()
            && msg["op"] == "action"
            && msg["name"] == "import"
            && app.paths.as_ref().is_some_and(|p| {
                p.engine == Engine::Rm
                    && [p.scripts.as_path(), &p.game.join("StringScripts_Origin")]
                        .iter()
                        .any(|dir| dir.join("PictureText/layout.json").is_file())
            })
        {
            match builtin::message(
                "导入图片译文",
                "是：导入图片译文，没译文的图片恢复原图。\n否：不导入图片译文，恢复原图。\n两种方式都会导入普通文本。",
                true,
            ) {
                Some(true) => {}
                Some(false) => msg["name"] = "import_originals".into(),
                None => continue,
            }
        }
        let answered_task = msg["op"] == "answer"
            && msg["accepted"] == true
            && matches!(app.choice.as_str(), "release" | "supplement");
        let operation = if answered_task {
            if app.choice == "release" {
                "release_json"
            } else {
                "supplement"
            }
        } else if msg["op"] == "submit" {
            "submit"
        } else {
            s(&msg["name"])
        };
        let busy = answered_task
            || msg["op"] == "submit"
            || msg["op"] == "action"
                && matches!(
                    s(&msg["name"]),
                    "easy_flow"
                        | "initialize"
                        | "export"
                        | "create_json"
                        | "translate"
                        | "release_json"
                        | "rename"
                        | "import"
                        | "import_originals"
                        | "generate_dictionary"
                        | "supplement"
                );
        if busy {
            app.out.push(json!({"event":"working","busy":true}));
        }
        let result = app.dispatch(&msg);
        if result.is_err() && msg["op"] == "path" {
            app.out
                .push(json!({"event":"availability","visible":false,"loading":false}));
        }
        if app.updating {
            break;
        }
        if busy {
            app.out.push(json!({"event":"working","busy":false}));
            if app.cfg["enable_completion_notification"] == true
                && shell::interactive()
                && !matches!(app.choice.as_str(), "release" | "supplement")
                && !app.out.stop.load(Ordering::Relaxed)
            {
                #[cfg(windows)]
                if let Err(error) = notifications::send(result.is_ok()) {
                    app.out.log(&format!("Windows 完成提醒发送失败：{error:#}"));
                }
            }
            app.state();
        }
        if let Err(e) = &result {
            let text = format!("{e:#}");
            if busy {
                app.reports.capture(operation, &text);
            } else if msg["op"] == "tool" || (msg["op"] == "action" && msg["name"] == "shortcut") {
                app.reports.capture("tool", &text);
            }
            if msg["op"] == "tool" || (msg["op"] == "action" && msg["name"] == "shortcut") {
                app.out
                    .push(json!({"event":"tool_log","text":format!("启动失败：{text}")}));
            }
            app.out.log(&text);
            if shell::interactive() {
                let title = match (s(&msg["op"]), s(&msg["name"]), s(&msg["action"])) {
                    ("action", "start_game", _) => Some("启动失败"),
                    ("dict", _, "apply") => Some("操作失败"),
                    ("action", "browse", _) => Some("选择游戏目录"),
                    ("action", "release_json", _) => Some("释放翻译文件"),
                    ("picture", _, "report") => Some("导出清单失败"),
                    _ => None,
                };
                if let Some(title) = title {
                    builtin::message(title, &text, false);
                }
            }
            app.out.push(json!({"event":"failed","text":text}));
        }
        if let Some(id) = msg.get("request_id") {
            app.out
                .push(json!({"event":"done","request_id":id,"ok":result.is_ok()}));
        }
    }
    Ok(())
}
