//! Standalone tools are separate processes. A host_python manifest can ship a
//! sibling executable; no interpreter lookup or script execution in the desktop.
use super::*;
use std::{
    collections::HashMap,
    fs,
    process::{Child, Command},
};
#[derive(Default)]
pub struct Tools {
    manifests: HashMap<String, Value>,
    children: HashMap<String, Child>,
}
impl Tools {
    fn exe(dir: &Path, m: &Value) -> Result<PathBuf> {
        let raw = child(dir, s(&m["entry"]))?;
        let exe = if m["runtime"] == "exe" {
            raw
        } else {
            raw.with_extension("exe")
        };
        ensure!(
            exe.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                && exe.is_file(),
            "未找到独立工具程序"
        );
        Ok(exe)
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
            let available = Self::exe(&path, &m).is_ok();
            items.push(json!({"name":m["name"],"id":id,"version":m["version"],"author":m["author"],"description":m["description"],"available":available,"options":options,"label":m["launch_options_label"].as_str().unwrap_or("启动选项"),"shortcut":m["pro_shortcut"]["short_name"].is_string()}));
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
                Self::exe(&root.join("tools").join(id), m).is_ok()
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
        let exe = if external {
            ensure!(m["runtime"] == "host_python", "该工具不是 Python 脚本");
            let script = child(&dir, s(&m["entry"]))?;
            ensure!(
                script.is_file() && script.extension().is_some_and(|v| v == "py"),
                "工具入口不存在"
            );
            script
        } else {
            Self::exe(&dir, m)?
        };
        let options = list(&m["launch_options"]);
        let option = if msg["option"].is_null() {
            options.first()
        } else {
            options.iter().find(|o| o["id"] == msg["option"])
        };
        ensure!(options.is_empty() || option.is_some(), "启动选项无效");
        if msg["shortcut"] == true {
            cfg["tools"]["pro_shortcut"] = json!({"tool_id":id,"launch_option_id":msg["option"]});
            self.discover(root, cfg, out);
            return Ok(());
        }
        if let Some(child) = self.children.get_mut(id) {
            ensure!(child.try_wait()?.is_some(), "工具已在运行");
        }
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
            out.push(json!({"event":"tool_args","entry":exe,"cwd":cwd,"args":args}));
            return Ok(());
        }
        let mut cmd = Command::new(exe);
        cmd.current_dir(cwd).args(args);
        self.children.insert(id.into(), cmd.spawn()?);
        out.push(json!({"event":"tool_log","text":format!("已启动：{}",s(&m["name"]))}));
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
                Command::new("explorer.exe")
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
