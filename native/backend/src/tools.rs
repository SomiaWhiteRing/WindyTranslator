//! Each native tool runs in its own process. Built-ins re-enter this executable
//! through an allowlisted ID. The two Tk tools share a private CPython runtime.
use super::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    process::Stdio,
    thread,
};

#[derive(Default)]
pub struct Tools {
    manifests: HashMap<String, Value>,
    running: HashSet<String>,
}
impl Tools {
    fn command(root: &Path, dir: &Path, m: &Value) -> Result<std::process::Command> {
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
            && matches!(
                (s(&m["id"]), s(&m["entry"])),
                ("rm2k3_asset_auditor", "rm_asset_auditor.py")
                    | ("rpg_maker_proofreading", "workbench_app.py")
            )
        {
            let runtime = if root.join("_internal").is_dir() {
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
                for resource in list(&m["resources"]) {
                    ensure!(child(dir, s(resource))?.is_file(), "工具资源不存在");
                }
                let mut cmd = crate::engine::command(&interpreter);
                cmd.args(["-I", "-B", "-u", "-X", "utf8"])
                    .arg(launcher)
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
    pub fn finished(&mut self, id: &str, result: &str, root: &Path, cfg: &Value, out: &Events) {
        self.running.remove(id);
        out.push(json!({"event":"tool_log","text":result}));
        self.discover(root, cfg, out);
    }
    pub fn discover(&mut self, root: &Path, cfg: &Value, out: &Events) {
        self.manifests.clear();
        let mut items = vec![];
        for entry in fs::read_dir(root.join("tools"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let Ok(m) = object(&path.join("manifest.json")) else {
                continue;
            };
            let id = s(&m["id"]).to_owned();
            if id.is_empty()
                || entry.file_name().to_string_lossy() != id
                || m["manifest_version"] != 1
            {
                continue;
            }
            let options = list(&m["launch_options"])
                .iter()
                .map(|o| json!([o["id"], o["name"]]))
                .collect::<Vec<_>>();
            let available = Self::command(root, &path, &m).is_ok();
            items.push(json!({"name":m["name"],"id":id,"version":m["version"],"author":m["author"],"description":m["description"],"available":available,"running":self.running.contains(&id),"options":options,"label":m["launch_options_label"].as_str().unwrap_or("启动选项"),"shortcut":m["pro_shortcut"]["short_name"].is_string()}));
            self.manifests.insert(id, m);
        }
        items.sort_by(|a, b| s(&a["id"]).cmp(s(&b["id"])));
        out.push(json!({"event":"tools","items":items,"shortcut":cfg["tools"]["pro_shortcut"]}));
    }
    pub fn shortcut(&self, root: &Path, cfg: &Value) -> Value {
        let id = s(&cfg["tools"]["pro_shortcut"]["tool_id"]);
        if let Some(m) = self.manifests.get(id) {
            return json!([
                m["pro_shortcut"]["short_name"]
                    .as_str()
                    .unwrap_or("问题审阅"),
                !self.running.contains(id)
                    && Self::command(root, &root.join("tools").join(id), m).is_ok()
            ]);
        }
        json!(["问题审阅", false])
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
            Self::command(root, &dir, m)?;
            cfg["tools"]["pro_shortcut"] = json!({"tool_id":id,"launch_option_id":msg["option"]});
            self.discover(root, cfg, out);
            return Ok(());
        }
        ensure!(!self.running.contains(id), "工具已在运行");
        let cwd = child(&dir, m["working_directory"].as_str().unwrap_or("."))?;
        let mut args = Vec::<String>::new();
        for a in list(&option.unwrap_or(m)["arguments"]) {
            let src = s(&a["source"]);
            let path = match s(&a["type"]) {
                "fixed" => PathBuf::from(s(&a["value"])),
                "target_language" => settings::language(cfg).into(),
                "modules" => child(modules, src)?,
                "current_game_file" => {
                    if let Some(p) = p {
                        child(&p.work, src)?
                    } else {
                        PathBuf::new()
                    }
                }
                "game_path" => {
                    if let Some(p) = p {
                        if src.is_empty() {
                            p.game.clone()
                        } else {
                            child(&p.game, src)?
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
        let mut process = Self::command(root, &dir, m)?
            .current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let display = s(&m["name"]).to_owned();
        self.running.insert(id.into());
        out.push(json!({"event":"tool_log","text":format!("已启动：{display}")}));
        self.discover(root, cfg, out);
        let id = id.to_owned();
        let game = p.map(|p| p.game.clone());
        let queue = out.queue.clone();
        let stdout = process.stdout.take().unwrap();
        let stderr = process.stderr.take().unwrap();
        thread::spawn(move || {
            let read = |pipe: Box<dyn std::io::Read + Send>| {
                let queue = queue.clone();
                let tag = display.clone();
                thread::spawn(move || {
                    for bytes in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
                        let line = String::from_utf8_lossy(&bytes);
                        let _ =
                            queue.send(Incoming::ToolLog(format!("[{tag}] {}", line.trim_end())));
                    }
                })
            };
            let a = read(Box::new(stdout));
            let b = read(Box::new(stderr));
            let code = process.wait().ok().and_then(|v| v.code()).unwrap_or(-1);
            let _ = a.join();
            let _ = b.join();
            let _ = queue.send(Incoming::ToolFinished {
                id,
                game,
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
                self.launch(
                    &json!({"id":t["tool_id"],"option":t["launch_option_id"]}),
                    root,
                    modules,
                    p,
                    cfg,
                    out,
                )?;
            }
            "tools_folder" => {
                std::process::Command::new("explorer.exe")
                    .arg(root.join("tools"))
                    .spawn()?;
            }
            "tools_help" => out.push(
                json!({"event":"tool_log","text":"该页面展示的是tools文件夹下的翻译辅助工具。"}),
            ),
            _ => self.discover(root, cfg, out),
        }
        Ok(())
    }
}
