//! Each native tool runs in its own process. Built-ins re-enter this executable
//! through an allowlisted ID. Script tools share a private CPython runtime.
use super::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    process::Stdio,
    thread,
};

// Built-ins and the bundled host use UTF-8. Standalone console tools may
// still emit the current Windows ANSI code page, like the old Python host.
fn log_line(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.into();
    }
    #[cfg(windows)]
    if let Ok(len) = i32::try_from(bytes.len()) {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
        let mut wide = vec![0u16; bytes.len()];
        let n =
            unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), len) };
        if n > 0 {
            return String::from_utf16_lossy(&wide[..n as usize]).into();
        }
    }
    String::from_utf8_lossy(bytes)
}

fn identifier(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn arguments(args: &Value) -> Result<()> {
    ensure!(args.is_null() || args.is_array(), "arguments 必须是数组");
    let mut names = HashSet::new();
    for arg in list(args) {
        let name = s(&arg["name"]);
        ensure!(
            !name.trim().is_empty() && !s(&arg["flag"]).trim().is_empty() && names.insert(name),
            "参数名称或 flag 无效或重复：{name}"
        );
        let kind = s(&arg["type"]);
        ensure!(
            (kind == "fixed") == arg.get("value").is_some(),
            "参数 {name} 的 value 无效"
        );
        match kind {
            "fixed" | "target_language" => {
                ensure!(arg["source"].is_null(), "参数 {name} 不应包含 source")
            }
            "game_path" if arg["source"].is_null() => {}
            "game_path" | "current_game_file" | "modules" => {
                child(Path::new("."), s(&arg["source"]))?;
            }
            _ => bail!("不支持的参数类型：{kind}"),
        }
    }
    Ok(())
}

fn load_manifest(dir: &Path, path: &Path) -> Result<Value> {
    let mut m = object(path)?;
    let id = s(&m["id"]);
    ensure!(m["manifest_version"] == 1, "只支持 manifest_version=1");
    ensure!(
        identifier(id) && dir.file_name().is_some_and(|n| n == id),
        "id 必须与工具目录名一致"
    );
    if m.get("name").is_none() {
        m["name"] = m["id"].clone();
    }
    if m.get("runtime").is_none() {
        m["runtime"] = "host_python".into();
    }
    ensure!(
        matches!(s(&m["runtime"]), "host_python" | "exe" | "builtin"),
        "不支持的 runtime"
    );
    ensure!(
        m.get("category").is_none() || matches!(s(&m["category"]), "gui" | "cli"),
        "不支持的 category"
    );
    child(dir, s(&m["entry"]))?;
    if let Some(v) = m.get("working_directory") {
        child(dir, s(v))?;
    }
    ensure!(
        m.get("resources").is_none() || m["resources"].is_array(),
        "resources 必须是数组"
    );
    if let Some(shortcut) = m.get("pro_shortcut") {
        let label = s(&shortcut["short_name"]);
        ensure!(
            map(shortcut).count() == 1 && !label.trim().is_empty() && !label.contains(['\n', '\r']),
            "快捷名称必须是非空单行字符串"
        );
    }
    arguments(&m["arguments"])?;
    if !m["launch_options"].is_null() {
        let options = list(&m["launch_options"]);
        ensure!(
            !options.is_empty() && list(&m["arguments"]).is_empty(),
            "启动选项不能为空或与顶层参数同时使用"
        );
        let mut ids = HashSet::new();
        for option in options {
            let id = s(&option["id"]);
            ensure!(
                identifier(id)
                    && ids.insert(id)
                    && !s(&option["name"]).trim().is_empty()
                    && !list(&option["arguments"]).is_empty(),
                "启动选项无效或重复：{id}"
            );
            arguments(&option["arguments"])?;
        }
    }
    if let Some(v) = m.get("launch_options_label") {
        ensure!(
            !s(v).trim().is_empty() && !m["launch_options"].is_null(),
            "启动选项标签无效"
        );
    }
    Ok(m)
}

#[derive(Default)]
pub struct Tools {
    manifests: HashMap<String, Value>,
    running: HashSet<String>,
    pub directory: Option<PathBuf>,
}
impl Tools {
    fn command(root: &Path, dir: &Path, m: &Value) -> Result<std::process::Command> {
        let cwd = child(dir, m["working_directory"].as_str().unwrap_or("."))?;
        ensure!(
            cwd.is_dir() && cwd.canonicalize()?.starts_with(dir.canonicalize()?),
            "工作目录无效"
        );
        for resource in list(&m["resources"]) {
            let file = child(dir, s(resource))?;
            ensure!(
                file.exists() && file.canonicalize()?.starts_with(dir.canonicalize()?),
                "资源不存在或不在工具目录内：{}",
                s(resource)
            );
        }
        if m["runtime"] == "builtin" {
            ensure!(
                m["id"] == m["entry"] && builtin::IDS.contains(&s(&m["id"])),
                "未知内置工具"
            );
            let mut cmd = crate::engine::command(&std::env::current_exe()?);
            cmd.args(["--run-tool", s(&m["id"])]);
            return Ok(cmd);
        }
        let raw = child(dir, s(&m["entry"]))?;
        if m["runtime"] == "host_python"
            && raw
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
        {
            let runtime = if root.join("_internal/tool-python").is_dir() {
                root.join("_internal/tool-python")
            } else {
                root.join("build/tool-python")
            };
            let interpreter = runtime.join("python.exe");
            let launcher = runtime.join("launch.py");
            if interpreter.is_file() && launcher.is_file() && raw.is_file() {
                ensure!(
                    raw.canonicalize()?.starts_with(dir.canonicalize()?),
                    "工具入口无效"
                );
                let mut cmd = crate::engine::command(&interpreter);
                cmd.args(["-I", "-B", "-u", "-X", "utf8"])
                    .arg(launcher)
                    .arg(dir)
                    .arg(raw);
                return Ok(cmd);
            }
        }
        let exe = match s(&m["runtime"]) {
            "exe" => raw,
            "host_python" => raw.with_extension("exe"),
            _ => bail!("不支持的工具类型"),
        };
        ensure!(
            exe.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                && exe.is_file()
                && exe.canonicalize()?.starts_with(dir.canonicalize()?),
            "未找到独立工具程序"
        );
        Ok(crate::engine::command(&exe))
    }
    pub fn any_running(&self) -> bool {
        !self.running.is_empty()
    }
    pub fn finished(&mut self, id: &str, result: &str, root: &Path, cfg: &Value, out: &Events) {
        self.running.remove(id);
        out.push(json!({"event":"tool_log","text":result}));
        self.scan(root, cfg, out, false);
    }
    pub fn discover(&mut self, root: &Path, cfg: &Value, out: &Events) {
        self.scan(root, cfg, out, true);
    }
    fn scan(&mut self, root: &Path, cfg: &Value, out: &Events, diagnose: bool) {
        self.manifests.clear();
        let mut items = vec![];
        let mut errors = vec![];
        for entry in fs::read_dir(root.join("tools"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let manifest = path.join("manifest.json");
            if !manifest.is_file() {
                continue;
            }
            let m = match load_manifest(&path, &manifest) {
                Ok(m) => m,
                Err(err) => {
                    errors.push(format!("{}: {err}", entry.file_name().to_string_lossy()));
                    continue;
                }
            };
            let id = s(&m["id"]).to_owned();
            let options = list(&m["launch_options"])
                .iter()
                .map(|o| json!([o["id"], o["name"]]))
                .collect::<Vec<_>>();
            let check = Self::command(root, &path, &m);
            let available = check.is_ok();
            if let Err(err) = check {
                errors.push(format!("{id}: {err}"));
            }
            items.push(json!({"name":m["name"],"id":id,"version":m["version"],"author":m["author"],"description":m["description"],"available":available,"running":self.running.contains(&id),"options":options,"label":m["launch_options_label"].as_str().unwrap_or("启动选项"),"shortcut":m["pro_shortcut"]["short_name"].is_string()}));
            self.manifests.insert(id, m);
        }
        if diagnose && !errors.is_empty() {
            out.push(
                json!({"event":"tool_log","text":format!("工具扫描诊断：{}",errors.join("; "))}),
            );
        }
        items.sort_by(|a, b| s(&a["id"]).cmp(s(&b["id"])));
        out.push(json!({"event":"tools","items":items,"shortcut":cfg["tools"]["pro_shortcut"]}));
    }
    pub fn shortcut(&self, root: &Path, cfg: &Value) -> Value {
        let id = s(&cfg["tools"]["pro_shortcut"]["tool_id"]);
        if let Some(m) = self
            .manifests
            .get(id)
            .filter(|m| m["pro_shortcut"]["short_name"].is_string())
        {
            let option = &cfg["tools"]["pro_shortcut"]["launch_option_id"];
            let valid = option.is_null()
                || list(&m["launch_options"])
                    .iter()
                    .any(|v| v["id"] == *option);
            return json!([
                m["pro_shortcut"]["short_name"]
                    .as_str()
                    .unwrap_or("问题审阅"),
                valid
                    && !self.running.contains(id)
                    && Self::command(root, &root.join("tools").join(id), m).is_ok()
            ]);
        }
        json!(["工具不可用", false])
    }
    pub fn launch(
        &mut self,
        msg: &Value,
        root: &Path,
        modules: &Path,
        p: Option<&Paths>,
        cfg: &mut Value,
        out: &Events,
    ) -> Result<()> {
        let id = s(&msg["id"]);
        let m = self.manifests.get(id).context("工具不可用")?;
        let dir = root.join("tools").join(id);
        let external = msg["op"] == "tool_args";
        let builtin = m["runtime"] == "builtin";
        let options = list(&m["launch_options"]);
        let option = if msg["option"].is_null() {
            options.first()
        } else {
            options.iter().find(|o| o["id"] == msg["option"])
        };
        ensure!(options.is_empty() || option.is_some(), "启动选项无效");
        if msg["shortcut"] == true {
            ensure!(
                m["pro_shortcut"]["short_name"].is_string(),
                "快捷工具不可用"
            );
            Self::command(root, &dir, m)?;
            cfg["tools"]["pro_shortcut"] = json!({"tool_id":id,"launch_option_id":msg["option"]});
            self.scan(root, cfg, out, false);
            return Ok(());
        }
        ensure!(!self.running.contains(id), "工具已在运行");
        let cwd = child(&dir, m["working_directory"].as_str().unwrap_or("."))?;
        let game_dir = p.map(|p| &p.game).or(self.directory.as_ref());
        let mut args = Vec::<String>::new();
        for a in list(&option.unwrap_or(m)["arguments"]) {
            let src = s(&a["source"]);
            let path = match s(&a["type"]) {
                "fixed" => {
                    let v = &a["value"];
                    PathBuf::from(match v {
                        Value::String(v) => v.clone(),
                        Value::Bool(true) => "True".into(),
                        Value::Bool(false) => "False".into(),
                        Value::Null => String::new(),
                        _ => v.to_string(),
                    })
                }
                "target_language" => settings::language(cfg).into(),
                "modules" => child(modules, src)?,
                "current_game_file" => {
                    if let Some(p) = p {
                        child(&p.work, src)?
                    } else if let Some(dir) = game_dir {
                        child(&root.join("Works").join(game_name(dir)?), src)?
                    } else {
                        PathBuf::new()
                    }
                }
                "game_path" => {
                    if let Some(game) = game_dir {
                        if src.is_empty() {
                            game.clone()
                        } else {
                            child(game, src)?
                        }
                    } else {
                        PathBuf::new()
                    }
                }
                _ => bail!("无效的工具参数"),
            };
            if path.as_os_str().is_empty() {
                ensure!(a["required"] != true, "请先选择有效的游戏目录");
                continue;
            }
            if matches!(s(&a["type"]), "game_path" | "modules" | "current_game_file")
                && a["required"] == true
            {
                ensure!(path.exists(), "未找到 {}", path.display());
            }
            args.push(s(&a["flag"]).into());
            args.push(path.to_string_lossy().to_string());
        }
        if external {
            if builtin {
                out.push(
                    json!({"event":"tool_args","runtime":"builtin","id":id,"cwd":cwd,"args":args}),
                );
                return Ok(());
            }
            ensure!(m["runtime"] == "host_python", "该工具不是 Python 脚本");
            let script = child(&dir, s(&m["entry"]))?;
            ensure!(
                script.is_file() && script.extension().is_some_and(|v| v == "py"),
                "工具入口不存在"
            );
            out.push(json!({"event":"tool_args","entry":script,"cwd":cwd,"args":args}));
            return Ok(());
        }
        // One pipe preserves the child's write order across both streams.
        let (reader, writer) = std::io::pipe()?;
        let mut process = Self::command(root, &dir, m)?
            .current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .spawn()?;
        let display = s(&m["name"]).to_owned();
        self.running.insert(id.into());
        let to_main = msg["from_shortcut"] == true;
        let message = format!("已启动：{display}");
        if to_main {
            out.log(&message);
        }
        out.push(json!({"event":"tool_log","text":message}));
        self.scan(root, cfg, out, false);
        let id = id.to_owned();
        let game = p.map(|p| p.game.clone());
        let queue = out.queue.clone();
        thread::spawn(move || {
            for bytes in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
                let line = log_line(&bytes);
                let _ = queue.send(Incoming::ToolLog(
                    format!("[{display}] {}", line.trim_end()),
                    to_main,
                ));
            }
            let code = process.wait().ok().and_then(|v| v.code()).unwrap_or(-1);
            let _ = queue.send(Incoming::ToolFinished {
                id,
                game,
                failed: code != 0,
                result: format!("[{display}] 工具已退出，退出码：{code}"),
            });
        });
        Ok(())
    }
    pub fn action(
        &mut self,
        name: &str,
        root: &Path,
        modules: &Path,
        p: Option<&Paths>,
        cfg: &mut Value,
        out: &Events,
    ) -> Result<()> {
        match name {
            "shortcut" => {
                let t = &cfg["tools"]["pro_shortcut"];
                ensure!(self.manifests.get(s(&t["tool_id"])).is_some_and(|m| m["pro_shortcut"]["short_name"].is_string()),"快捷工具不可用，请在小工具 Tab 使用“设为快捷工具”重新选择。");
                self.launch(
                    &json!({"id":t["tool_id"],"option":t["launch_option_id"],"from_shortcut":true}),
                    root,
                    modules,
                    p,
                    cfg,
                    out,
                )?;
            }
            "tools_folder" => {
                fs::create_dir_all(root.join("tools"))?;
                shell::open(root.join("tools").as_os_str())?;
            }
            "tools_help" => out.push(
                json!({"event":"tools_help","text":"该页面展示的是tools文件夹下的翻译辅助工具。\n如果你有自己在用的RM2K翻译辅助工具，只需要按照tools文件夹下的`小工具文档.md`填写manifest.json后放入tools就可以让其通过WindyTranslator启动~\n（可以把文档发给AI帮忙写）"}),
            ),
            _ => self.discover(root, cfg, out),
        }
        Ok(())
    }
}
