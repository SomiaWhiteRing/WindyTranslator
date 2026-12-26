use super::*;
const RTP: [(&str, &str); 5] = [
    ("2000", "RPG Maker 2000"),
    ("2000en", "RPG Maker 2000 (英文版)"),
    ("2003", "RPG Maker 2003"),
    ("2003steam", "RPG Maker 2003 (Steam版)"),
    ("2003zh_tw", "RPG Maker 2003 (繁體中文版)"),
];
const SCOPE: [(&str, &str); 8] = [
    ("game_text", "游戏正文"),
    ("game_title", "游戏标题"),
    ("map_names", "地图名称"),
    ("map_event_names", "地图事件名称"),
    ("switch_names", "开关名称"),
    ("variable_names", "变量名称"),
    ("common_event_names", "公共事件名称"),
    ("troop_names", "敌群名称"),
];
const CODES: [(&str, &str); 10] = [
    ("auto", "自动检测"),
    ("65001", "UTF-8"),
    ("932", "日语 (Shift-JIS)"),
    ("936", "中文简体 (GBK)"),
    ("950", "中文繁体 (Big5)"),
    ("949", "韩语 (EUC-KR)"),
    ("874", "泰语"),
    ("1252", "拉丁语系 (西欧)"),
    ("1250", "东欧"),
    ("1251", "西里尔字母"),
];
const LANGS: [&str; 9] = [
    "简体中文",
    "繁体中文",
    "英语",
    "日语",
    "韩语",
    "俄语",
    "法语",
    "德语",
    "西班牙语",
];
pub fn language(c: &Value) -> &'static str {
    let i = LANGS
        .iter()
        .position(|v| *v == c["translate_config"]["target_language"])
        .unwrap_or(0);
    [
        "zh_CN", "zh_TW", "en_US", "ja_JP", "ko_KR", "ru_RU", "fr_FR", "de_DE", "es_ES",
    ][i]
}
fn legacy(code: &str) -> String {
    let label = match code {
        "936" => "GBK",
        "950" => "Big5",
        "932" => "Shift-JIS",
        "949" => "韩语",
        _ => code,
    };
    format!("传统兼容（{label}）")
}
impl Session {
    fn output(&self) -> &Value {
        &self.settings["output_settings"]
    }
    pub fn target(&self) -> &str {
        if self.output()["mode"] == "legacy" {
            self.encoding()
        } else {
            "65001"
        }
    }
    fn encoding(&self) -> &str {
        self.output()["legacy_encoding"]
            .as_str()
            .unwrap_or(s(&self.cfg["output_settings"]["legacy_encoding"]))
    }
    pub fn state(&self) {
        let pro = &self.cfg["pro_mode_settings"];
        let selected: Vec<_> = RTP
            .iter()
            .filter_map(|(k, _)| (pro["rtp_options"][k] == true).then_some(*k))
            .collect();
        let desc = match selected.as_slice() {
            [] => "无".into(),
            ["2003zh_tw"] => "2003繁中".into(),
            [id] => id.to_string(),
            v => format!("{}个", v.len()),
        };
        let format = if self.paths.as_ref().is_some_and(|p| p.engine == Engine::Rm) {
            if self.target() == "65001" {
                "UTF-8".to_owned()
            } else {
                legacy(self.encoding())
            }
        } else {
            String::new()
        };
        self.out.push(json!({"event":"state","mode":self.cfg["selected_mode"],"busy":false,"modal":false,"wolf":self.fonts.is_some(),
          "format":format,"utf8":self.output()["mode"]=="utf8","notice":self.cfg["output_settings"]["upgrade_notice_pending"],
          "encoding":self.encoding(),"auto":pro["auto_import_after_release"],"notify":self.cfg["enable_completion_notification"],
          "shortcut":self.tools.shortcut(&self.root,&self.cfg),"rtp":format!("RTP选择: {desc}")}));
    }
    pub fn ensure_profile(&mut self) -> Result<()> {
        let p = self.paths()?;
        let existing = p.work.is_dir();
        let has_mode = self.output()["mode"].is_string();
        let has_source = self.settings["game_paths"][&p.key]["source_encoding"].is_string();
        let key = p.key.clone();
        let code = self.encoding().to_owned();
        let mut source = self.cfg["pro_mode_settings"]["export_source_encoding"].clone();
        if !has_source && existing {
            if let Ok(enc) = engine::detect_encoding(p, &self.modules) {
                source = enc.into();
            } else {
                let choices: Vec<_> = CODES[1..]
                    .iter()
                    .map(|(k, n)| format!("{n} - {k}"))
                    .collect();
                self.out.push(json!({"event":"options","kind":"list","title":"确认当前游戏的数据编码","prompt":format!("已有工程尚未记录此路径，请选择这份游戏当前的数据编码。\n{}",p.game.display()),"choices":choices,"selected":-1,"confirm":"使用此编码"}));
                self.choice = "source".into();
                return Ok(());
            }
        }
        if !has_source || !has_mode {
            let _lock = p.lock()?;
            if !has_mode {
                self.settings["output_settings"] = json!({"mode":if existing{"legacy"}else{s(&self.cfg["output_settings"]["default_mode"])},"legacy_encoding":code,"legacy_project":existing});
            }
            if !has_source {
                self.settings["game_paths"][key]["source_encoding"] = source;
            }
            self.save_project()?;
        }
        if self.cfg["output_settings"]["onboarding_seen"] != true {
            self.dialog("output")?;
        }
        Ok(())
    }
    fn save_project(&self) -> Result<()> {
        save(&self.paths()?.settings(), &self.settings)
    }
    pub fn option(&mut self, m: &Value) -> Result<()> {
        match s(&m["name"]) {
            "legacy_encoding" => {
                ensure!(CODES[2..].iter().any(|t| t.0 == m["value"]), "无效的编码");
                if let Some(p) = self.paths.as_ref().filter(|p| p.engine == Engine::Rm) {
                    let _lock = p.lock()?;
                    self.settings["output_settings"]["legacy_encoding"] = m["value"].clone();
                    self.save_project()?;
                } else {
                    self.cfg["output_settings"]["legacy_encoding"] = m["value"].clone();
                }
            }
            "notify" => {
                let mut enabled = m["value"] == true;
                #[cfg(windows)]
                if enabled && shell::interactive() {
                    enabled = notifications::register(true).unwrap_or_else(|e| {
                        self.out.log(&format!("注册提醒失败：{e:#}"));
                        builtin::message(
                            "注册失败",
                            "未能注册 Windows 通知身份，完成提醒已自动关闭。",
                            false,
                        );
                        false
                    });
                    self.cfg["completion_notification_identity_registered"] = enabled.into();
                }
                self.cfg["enable_completion_notification"] = enabled.into();
            }
            "auto_import_after_release" => {
                self.cfg["pro_mode_settings"]["auto_import_after_release"] = m["value"].clone()
            }
            _ => bail!("无效设置"),
        }
        self.save_config()?;
        self.state();
        Ok(())
    }
    pub fn answer(&mut self, m: &Value) -> Result<()> {
        let choice = std::mem::take(&mut self.choice);
        if m["accepted"] != true {
            if choice == "release" {
                self.out.log("取消选择翻译文件。");
            }
            return Ok(());
        }
        let i = m["index"].as_u64().unwrap_or(0) as usize;
        let checks = list(&m["checks"]);
        match choice.as_str() {
            "supplement" => {
                let selected = self
                    .options
                    .iter()
                    .zip(checks)
                    .filter(|(_, v)| **v == true)
                    .map(|(k, _)| k.clone())
                    .collect::<Vec<_>>();
                supplement::apply(self.paths()?, &selected, &self.project()?.supplement_origin)?;
                self.reload()?;
                self.out.status("补充提取完成。");
                return Ok(());
            }
            "release" => {
                let f = self.options.get(i).context("文件不存在")?.clone();
                return self.release(&f);
            }
            "source" => {
                let p = self.paths()?;
                let key = p.key.clone();
                let lock = p.lock()?;
                self.settings["game_paths"][key]["source_encoding"] =
                    CODES[1..].get(i).context("无效编码")?.0.into();
                self.save_project()?;
                drop(lock);
                self.ensure_profile()?;
                self.upgrade_pictures()?;
                self.reload()?;
            }
            "output" => {
                let lock = self.paths()?.lock()?;
                let mode = if i == 0 { "utf8" } else { "legacy" };
                self.settings["output_settings"]["mode"] = mode.into();
                self.cfg["output_settings"]["onboarding_seen"] = true.into();
                if checks.first() == Some(&Value::Bool(true)) {
                    self.cfg["output_settings"]["default_mode"] = mode.into();
                    self.cfg["output_settings"]["legacy_encoding"] = self.encoding().into();
                }
                self.save_project()?;
                drop(lock);
            }
            "select_rtp" => {
                for ((k, _), v) in RTP.iter().zip(checks) {
                    self.cfg["pro_mode_settings"]["rtp_options"][k] = v.clone();
                }
            }
            "export_settings" => {
                for ((k, _), v) in SCOPE.iter().zip(checks) {
                    self.cfg["pro_mode_settings"]["export_scope"][k] = v.clone();
                }
                self.cfg["pro_mode_settings"]["export_scope"]["game_text"] = true.into();
                let code = CODES.get(i).context("无效编码")?.0;
                if let Some(p) = self.paths.as_ref().filter(|p| p.engine == Engine::Rm) {
                    let _lock = p.lock()?;
                    self.settings["game_paths"][&p.key]["source_encoding"] = code.into();
                    self.save_project()?;
                } else {
                    self.cfg["pro_mode_settings"]["export_source_encoding"] = code.into();
                }
            }
            _ => return Ok(()),
        }
        self.save_config()?;
        self.state();
        Ok(())
    }
    pub fn dialog(&mut self, name: &str) -> Result<()> {
        let pro = &self.cfg["pro_mode_settings"];
        let mut event = json!({"event":"options","confirm":"确定","selected":0});
        match name {
            "dismiss" => {
                self.cfg["output_settings"]["upgrade_notice_pending"] = false.into();
                self.save_config()?;
                self.state();
                return Ok(());
            }
            "update" => return self.update(&json!({"action":"open"})),
            "edit_dictionary" => {
                self.base = false;
                return self.dict(&json!({"action":"open"}));
            }
            "configure_gemini" | "configure_deepseek" => {
                self.world = name == "configure_gemini";
                return self.api(&json!({"action":"open"}));
            }
            "output" => {
                self.paths()?;
                let initial = self.cfg["output_settings"]["onboarding_seen"] != true;
                let existing = self.output()["legacy_project"] == true;
                event["kind"] = "output".into();
                event["title"] = if initial {
                    "选择本作品的运行方式"
                } else {
                    "更改本作品的输出方式"
                }
                .into();
                event["choices"] = json!(["UTF-8（推荐）", legacy(self.encoding())]);
                event["selected"] = usize::from(self.target() != "65001").into();
                event["checks"] = json!([["同时设为今后新作品的默认方式", initial && !existing]]);
                event["existing"] = existing.into();
                event["confirm"] = if initial {
                    "使用所选方式"
                } else {
                    "应用到当前作品"
                }
                .into();
            }
            "supplement" => {
                let p = self.project()?;
                let mut kinds = vec![];
                let mut checks = vec![];
                for (k, title) in SCOPE {
                    if let Some(records) = p.missing.get(k) {
                        let count: usize = map(records).map(|(_, v)| list(v).len()).sum();
                        kinds.push(k.to_owned());
                        checks.push(json!([format!("{title}（{count}）"), false]));
                    }
                }
                self.options = kinds;
                event = json!({"event":"options","kind":"supplement","title":"补充提取","prompt":"未提取的文本类型","checks":checks,"confirm":"补充提取"});
            }
            "select_rtp" => {
                event["kind"] = "rtp".into();
                event["title"] = "选择RTP".into();
                event["prompt"] = "选择要安装的RTP文件:".into();
                event["checks"] = RTP
                    .iter()
                    .map(|(k, label)| json!([label, pro["rtp_options"][k]]))
                    .collect();
            }
            "export_settings" => {
                let code = self
                    .paths
                    .as_ref()
                    .and_then(|p| self.settings["game_paths"][&p.key]["source_encoding"].as_str())
                    .unwrap_or(s(&pro["export_source_encoding"]));
                event["kind"] = "export".into();
                event["title"] = "导出设置".into();
                event["prompt"] = "文本编码".into();
                event["checks"] = SCOPE
                    .iter()
                    .map(|(k, label)| json!([label, pro["export_scope"][k]]))
                    .collect();
                event["choices"] = CODES.iter().map(|(k, n)| format!("{n} - {k}")).collect();
                event["selected"] = CODES.iter().position(|t| t.0 == code).unwrap_or(0).into();
            }
            _ => bail!("未知窗口"),
        }
        self.choice = name.into();
        self.out.push(event);
        Ok(())
    }
    pub(super) fn game_base_dictionary(&self) -> Result<Option<[dictionary::Table; 2]>> {
        if self.paths()?.engine == Engine::Wolf {
            return Ok(None);
        }
        let files = dictionary::paths(&self.cfg, &self.root, true)?;
        dictionary::sync_base(&files, &self.modules)?;
        Ok(Some(dictionary::load(&files)?))
    }
    pub fn dict(&mut self, m: &Value) -> Result<()> {
        let folder = if self.base {
            &self.root
        } else {
            &self.paths()?.work
        };
        let paths = dictionary::paths(&self.cfg, folder, self.base)?;
        let title = if self.base {
            "基础字典编辑器".to_owned()
        } else {
            format!("游戏字典编辑器 - {}", game_name(&self.paths()?.game)?)
        };
        match s(&m["action"]) {
            "open" => {
                if self.base {
                    dictionary::sync_base(&paths, &self.modules)?;
                }
                self.out.push(dictionary::open(&paths, &title, self.base)?);
            }
            "close" => self.out.push(json!({"event":"dictionary_close"})),
            "remove" => {
                if engine::confirm(
                    "确认删除",
                    &format!(
                        "确定要删除选中的 {} 行吗？\n(在 '{}' 表格中)",
                        m["count"],
                        if m["page"] == 1 {
                            "事物词典"
                        } else {
                            "人物词典"
                        }
                    ),
                ) {
                    self.out.push(json!({"event":"dictionary_delete"}));
                }
            }
            "save" | "apply" => {
                let mut tables: [dictionary::Table; 2] =
                    serde_json::from_value(m["tables"].clone())?;
                for (rows, headers) in tables.iter().zip(dictionary::HEADERS) {
                    ensure!(
                        rows.iter().all(|r| r.len() == headers.len()),
                        "字典 CSV 无效"
                    );
                }
                if !self.base && m["action"] == "apply" {
                    if let Some(base) = self.game_base_dictionary()? {
                        dictionary::apply(&mut tables, &base, self.project.as_ref())?;
                    }
                }
                dictionary::store(&paths, &tables)?;
                if m["action"] == "apply" {
                    self.out.push(dictionary::open(&paths, &title, self.base)?);
                    if shell::interactive() && !self.base {
                        builtin::message("操作完成", "应用基础字典已完成。", false);
                    }
                }
                self.out.log("字典数据已手动保存。");
            }
            _ => bail!("未知的字典操作"),
        }
        Ok(())
    }
    pub fn api(&mut self, m: &Value) -> Result<()> {
        let key = if self.world {
            "world_dict_config"
        } else {
            "translate_config"
        };
        let prompts = if self.world {
            ["character_prompt_template", "entity_prompt_template"]
        } else {
            ["system_prompt", "user_prompt_template"]
        };
        let mut cfg = self.cfg[key].clone();
        let rev = &m["revision"];
        let op = s(&m["action"]);
        match op {
            "open" => {
                self.tested = None;
                let defaults = defaults();
                let has_key = !s(&cfg["api_key"]).is_empty();
                let has_url = !s(&cfg["api_url"]).is_empty();
                let note = match (
                    self.world,
                    has_key && (has_url || cfg["provider"] == "gemini"),
                ) {
                    (true, true) => "配置已加载",
                    (true, false) => "请输入必要信息并测试连接",
                    (false, true) => "配置已加载，请测试连接",
                    (false, false) => "请输入 API URL 和 Key 并测试连接",
                };
                let mut fields = json!({});
                for k in [
                    "model",
                    "provider",
                    "api_url",
                    "openai_temperature",
                    "openai_max_tokens",
                    "enable_base_dictionary",
                    "source_language",
                    "target_language",
                    "batch_size",
                    "context_lines",
                    "concurrency",
                    "retry_failed_items_only",
                ] {
                    fields[k] = cfg[k].clone();
                }
                self.out.push(json!({"event":"api","world":self.world,"has_key":has_key,"data":fields,"note":note,"targets":LANGS,"langs":["日语","英语","简体中文","繁体中文","韩语","俄语","法语","德语","西班牙语","自动检测"],"models":["gemini-2.5-pro-preview-05-06","gemini-1.5-pro-latest","gemini-1.5-flash-latest","gemini-pro"],"prompts":prompts.map(|k|&cfg[k]),"defaults":prompts.map(|k|&defaults[key][k])}));
            }
            "close" => {
                self.tested = None;
                self.out.push(json!({"event":"api_close"}));
            }
            "base" => {
                self.base = true;
                self.dict(&json!({"action":"open"}))?;
            }
            "show" => self
                .out
                .push(json!({"event":"api_show","key":cfg["api_key"]})),
            "test" | "models" | "save" => {
                if m["changed"] == true {
                    cfg["api_key"] = s(&m["key"]).trim().into();
                }
                cfg["api_url"] = s(&m["url"]).trim().into();
                cfg["model"] = s(&m["model"]).trim().into();
                if self.world {
                    cfg["provider"] = if m["gemini"] == true {
                        "gemini"
                    } else {
                        "openai"
                    }
                    .into();
                }
                if op == "models" {
                    let (models, note) = match api::models(&cfg) {
                        Ok(v) if !v.is_empty() => {
                            let label = format!("已获取 {} 个模型", v.len());
                            (v, label)
                        }
                        Ok(_) => (vec![], "接口未返回可用模型。".into()),
                        Err(e) => (vec![], e.to_string()),
                    };
                    self.out.push(
                        json!({"event":"api_models","models":models,"note":note,"revision":rev}),
                    );
                } else if op == "test" {
                    let result = api::chat(&api::agent(30), &cfg, "", "Reply with OK");
                    self.tested = result.is_ok().then_some(cfg);
                    let note = match result {
                        Ok(_) => "连接成功!".into(),
                        Err(e) => e.to_string(),
                    };
                    self.out.push(json!({"event":"api_test","ok":self.tested.is_some(),"note":note,"revision":rev}));
                } else {
                    ensure!(
                        self.tested.as_ref() == Some(&cfg),
                        "请先成功测试连接后再保存。"
                    );
                    for (k, v) in prompts.iter().zip(list(&m["prompts"])) {
                        cfg[k] = v.clone();
                    }
                    if self.world {
                        cfg["enable_base_dictionary"] = m["base"].clone();
                        cfg["openai_temperature"] = s(&m["temp"])
                            .parse::<f64>()
                            .context("OpenAI 温度必须是数字。")?
                            .into();
                        cfg["openai_max_tokens"] = if s(&m["tokens"]).is_empty() {
                            Value::Null
                        } else {
                            s(&m["tokens"]).parse::<u32>()?.into()
                        };
                    } else {
                        for (k, min, max) in [
                            ("batch_size", 1, 100),
                            ("context_lines", 0, 50),
                            ("concurrency", 1, 256),
                        ] {
                            cfg[k] = s(&m[k]).parse::<u64>()?.clamp(min, max).into();
                        }
                        cfg["retry_failed_items_only"] = m["retry"].clone();
                        cfg["source_language"] = m["source"].clone();
                        cfg["target_language"] = m["target"].clone();
                    }
                    self.cfg[key] = cfg;
                    self.save_config()?;
                    self.tested = None;
                    self.out.push(json!({"event":"api_close"}));
                }
            }
            _ => bail!("未知接口操作"),
        }
        Ok(())
    }
    pub fn show_update(&mut self, info: Value) {
        let official = info["installedRelease"].is_object();
        self.out.push(json!({"event":"update","version":format!("当前版本：{}",version(&self.root)),
            "status":format!("WindyTranslator {} 有新版本了",s(&info["version"])),"notes":info["notes"],
            "auto":self.cfg["updates"]["check_on_startup"],"report":self.cfg["report_error_logs"],
            "busy":false,"primary":if official{"立即更新"}else{"前往网站"},"later":"稍后"}));
        self.update_info = info;
    }
    pub fn update(&mut self, m: &Value) -> Result<()> {
        match s(&m["action"]) {
            "close" => {
                self.out.push(json!({"event":"update_close"}));
                return Ok(());
            }
            "preferences" => {
                self.cfg["updates"]["check_on_startup"] = m["auto"].clone();
                let enabled = m["report"] == true;
                if !enabled {
                    let cleared = self.reports.set_enabled(false);
                    self.cfg["report_error_logs"] = false.into();
                    self.save_config()?;
                    cleared?;
                } else {
                    self.cfg["report_error_logs"] = true.into();
                    self.save_config()?;
                    if let Err(e) = self.reports.set_enabled(true) {
                        self.cfg["report_error_logs"] = false.into();
                        self.save_config()?;
                        return Err(e);
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        let mut event = json!({"event":"update","version":format!("当前版本：{}",version(&self.root)),"auto":self.cfg["updates"]["check_on_startup"],"report":self.cfg["report_error_logs"],"busy":true,"status":"正在检查更新…","primary":"重新检查","later":"关闭"});
        if m["action"] == "primary" && !self.update_info.is_null() {
            if self.update_info["installedRelease"].is_null()
                || updates::installed(&self.root)?.is_empty()
            {
                let link = updates::site_url(s(&self.update_info["notesUrl"]))?;
                shell::open(link.as_ref())?;
                return Ok(());
            }
            if self.tools.any_running()
                || self.photos.is_some()
                || !self.pairs.name.is_empty()
                || !self.choice.is_empty()
            {
                event["status"] = "请先关闭运行中的工具和编辑窗口，再更新 WindyTranslator。".into();
                event["busy"] = false.into();
                event["primary"] = "立即更新".into();
                event["later"] = "稍后".into();
                event["notes"] = self.update_info["notes"].clone();
                self.out.push(event);
                return Ok(());
            }
            self.save_config()?;
            event["status"] = "正在下载更新…".into();
            event["updating"] = true.into();
            self.out.push(event.clone());
            match updates::install(&self.root, &self.update_info, &self.out) {
                Ok(()) => {
                    self.updating = true;
                    return Ok(());
                }
                Err(e) => {
                    event["busy"] = false.into();
                    event["updating"] = false.into();
                    event["status"] = e.to_string().into();
                    self.update_info = Value::Null;
                    self.out.push(event);
                    return Ok(());
                }
            }
        }
        self.out.push(event.clone());
        event["busy"] = false.into();
        self.update_info = Value::Null;
        match updates::check(&self.root) {
            Ok(info) if !info.is_null() => {
                self.show_update(info);
                return Ok(());
            }
            Ok(_) => event["status"] = "暂无可用更新。".into(),
            Err(_) => event["status"] = "暂时无法检查更新，请稍后重试。".into(),
        }
        self.out.push(event);
        Ok(())
    }
}
