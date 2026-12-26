use super::*;
use crate::wolf::font_files::{self, Candidate};
use std::collections::BTreeSet;

#[cfg(windows)]
fn installed() -> BTreeSet<String> {
    use windows_sys::Win32::Graphics::Gdi::*;
    unsafe extern "system" fn add(
        font: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        param: isize,
    ) -> i32 {
        // EnumFontFamiliesW calls synchronously. Its LOGFONTW is valid until return.
        let bytes = unsafe { &(*font).lfFaceName };
        let len = bytes.iter().position(|c| *c == 0).unwrap_or(bytes.len());
        let name = String::from_utf16_lossy(&bytes[..len]);
        if !name.starts_with('@') && !name.is_empty() {
            unsafe { &mut *(param as *mut BTreeSet<String>) }.insert(name);
        }
        1
    }
    let mut result = BTreeSet::new();
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if !dc.is_null() {
            EnumFontFamiliesW(
                dc,
                std::ptr::null(),
                Some(add),
                &mut result as *mut BTreeSet<String> as isize,
            );
            DeleteDC(dc);
        }
    }
    result
}
#[cfg(not(windows))]
fn installed() -> BTreeSet<String> {
    BTreeSet::new()
}

pub struct Fonts {
    original: [String; 4],
    current: [String; 4],
    selected: [usize; 4],
    sample: String,
    size: i32,
    available: Vec<Candidate>,
    checks: String,
    required: BTreeSet<char>,
    from_scripts: bool,
}
impl Fonts {
    pub fn load(p: &Paths, modules: &Path) -> Result<Option<Self>> {
        let folder = p.game.join(".windy_wolf");
        if !p.game.join("Data/BasicData/Game.dat").is_file() {
            return Ok(None);
        }
        let tmp = tempfile::tempdir_in(&p.game)?;
        let snap = tmp.path().join("current");
        wolf::run(modules, "dump", &p.game.join("Data"), &snap, None)?;
        let actual = object(&snap.join("game/Game.json"))?;
        if !actual["MainFont"].is_string() {
            return Ok(None);
        }
        let source = object(&folder.join("original_json/game/Game.json"))?;
        let data = if source["MainFont"].is_string() {
            source
        } else {
            actual.clone()
        };
        let manifest = object(&folder.join("manifest.json"))?;
        let revision = &manifest["font_revision"];
        let mut original: [String; 4] = [
            s(&data["MainFont"]).into(),
            s(&data["SubFonts"][0]).into(),
            s(&data["SubFonts"][1]).into(),
            s(&data["SubFonts"][2]).into(),
        ];
        if let Ok(slots) = serde_json::from_value(revision["original_slots"].clone()) {
            original = slots;
        }
        let current: [String; 4] = [
            s(&actual["MainFont"]).into(),
            s(&actual["SubFonts"][0]).into(),
            s(&actual["SubFonts"][1]).into(),
            s(&actual["SubFonts"][2]).into(),
        ];
        let mut available = font_files::discover(p, modules, &installed())?;
        for name in original.iter().chain(&current).filter(|n| !n.is_empty()) {
            if !available.iter().any(|c| c.family == *name) {
                available.push(Candidate {
                    family: name.to_owned(),
                    kind: "current",
                    files: vec![],
                })
            }
        }
        let sample =
            "中文：风雪之夜，勇者获得新技能。  日本語：風雪の夜、勇者は新しい技を覚えた。  ABC 123"
                .to_string();
        let (required, from_scripts) = font_files::required(p, &sample);
        let mut obj = Self {
            original,
            current,
            selected: [0; 4],
            sample,
            size: 12,
            available,
            checks: String::new(),
            required,
            from_scripts,
        };
        obj.checks = font_files::verify_managed(p, revision)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        Ok(Some(obj))
    }
    fn values(&self) -> [String; 4] {
        std::array::from_fn(|i| match self.selected[i] {
            0 => self.current[i].clone(),
            1 => String::new(),
            j => self.available[j - 2].family.clone(),
        })
    }
    pub fn send(&self, out: &Events) {
        let mut opts = vec!["保持当前字体".into(), "清空槽位".into()];
        opts.extend(self.available.iter().map(|v| {
            format!(
                "[{}] {}",
                match v.kind {
                    "module" => "随附",
                    "game" => "游戏",
                    "current" => "当前",
                    _ => "系统",
                },
                v.family
            )
        }));
        let values = self.values();
        let mut details = vec![format!("已加载 {} 个字体选项", self.available.len())];
        for (i, f) in values.iter().enumerate().filter(|(_, v)| !v.is_empty()) {
            if let Some(c) = self.available.iter().find(|c| c.family == *f) {
                match font_files::coverage(c, &self.required) {
                    Ok(v) if !v.is_empty() => details.push(format!(
                        "槽 {} 缺 {} 个字：{}",
                        i + 1,
                        v.len(),
                        v.iter().take(15).collect::<String>()
                    )),
                    Err(_) => details.push(format!("槽 {} 无法验证字形", i + 1)),
                    _ => {}
                }
            }
        }
        if !self.checks.is_empty() {
            details.push(self.checks.clone());
        }
        out.push(json!({"event":"fonts","slots":["主字体  font[0]","二号字体  font[1]","三号字体  font[2]","四号字体  font[3]"],"choices":[opts,opts,opts,opts],"selected":self.selected,"families":values,"original":self.original.each_ref().map(|v|if v.is_empty(){"未设置"}else{v.as_str()}),"sample":self.sample,"size":self.size,"status":details.join("；"),"enabled":!values[0].is_empty()}));
    }
    pub fn handle(&mut self, p: &Paths, modules: &Path, m: &Value, out: &Events) -> Result<()> {
        match s(&m["name"]) {
            "pick" => {
                let i = m["slot"].as_u64().context("字体槽位无效")? as usize;
                let j = m["index"].as_u64().context("字体无效")? as usize;
                ensure!(i < 4 && j < self.available.len() + 2, "字体无效");
                self.selected[i] = j;
            }
            "restore" => {
                for i in 0..4 {
                    self.selected[i] = self
                        .available
                        .iter()
                        .position(|f| f.family == self.original[i])
                        .map(|n| n + 2)
                        .unwrap_or(1);
                }
            }
            "sample" => {
                self.sample = s(&m["value"]).into();
                self.size = raster::num(&m["size"]).clamp(8, 48);
                (self.required, self.from_scripts) = font_files::required(p, &self.sample);
            }
            "apply" => {
                let _lock = p.lock()?;
                let values = self.values();
                ensure!(!values[0].is_empty(), "主字体不能为空");
                let folder = p.game.join(".windy_wolf");
                let temp = tempfile::tempdir_in(&p.game)?;
                let snapshot = temp.path().join("snapshot");
                wolf::run(modules, "dump", &p.game.join("Data"), &snapshot, None)?;
                let path = snapshot.join("game/Game.json");
                let mut data = object(&path)?;
                ensure!(data["MainFont"].is_string(), "缺少 WOLF 字体配置");
                data["MainFont"] = values[0].clone().into();
                data["SubFonts"] = json!(values[1..]);
                save(&path, &data)?;
                let file = folder.join("manifest.json");
                let mut manifest = object(&file)?;
                let choices: [Option<&Candidate>; 4] = std::array::from_fn(|i| {
                    self.selected[i]
                        .checked_sub(2)
                        .and_then(|j| self.available.get(j))
                });
                let ack: BTreeSet<_> = choices
                    .iter()
                    .flatten()
                    .filter(|c| c.kind == "system")
                    .map(|c| c.family.clone())
                    .collect();
                if !ack.is_empty() {
                    let names = ack.iter().cloned().collect::<Vec<_>>().join("\n");
                    ensure!(shell::interactive(), "复制系统字体前必须确认字体授权");
                    if !engine::confirm("系统字体授权确认",&format!("将把以下系统字体复制到游戏目录：\n{names}\n\n请确认你有权随译版分发这些字体。")) {
                        return Ok(());
                    }
                }
                if self.from_scripts {
                    let mut problems = Vec::new();
                    for (i, family) in values.iter().enumerate().filter(|(_, v)| !v.is_empty()) {
                        let Some(c) = choices[i]
                            .or_else(|| self.available.iter().find(|c| c.family == *family))
                        else {
                            continue;
                        };
                        if let Ok(missing) = font_files::coverage(c, &self.required) {
                            if !missing.is_empty() {
                                problems.push(format!(
                                    "槽位 {} {}：缺少 {} 字 {}",
                                    i + 1,
                                    family,
                                    missing.len(),
                                    missing.iter().take(20).collect::<String>()
                                ));
                            }
                        }
                    }
                    if !problems.is_empty()
                        && shell::interactive()
                        && !engine::confirm(
                            "字体仍有缺字",
                            &format!("{}\n\n仍要应用该字体方案吗？", problems.join("\n")),
                        )
                    {
                        return Ok(());
                    }
                }
                let (mut extra, mut revision) =
                    font_files::copy_plan(p, &manifest, &choices, &values, &ack)?;
                revision["original_slots"] = json!(self.original);
                manifest["font_revision"] = revision;
                extra.insert(file.clone(), serde_json::to_vec_pretty(&manifest)?);
                wolf::apply_extra(p, modules, &snapshot, extra)?;
                font_files::verify_managed(p, &manifest["font_revision"])?;
                self.checks = font_files::retire(p, &mut manifest, &file)
                    .err()
                    .map(|e| format!("已应用；旧字体未清理：{e}"))
                    .unwrap_or_default();
                self.current = values;
                self.selected = [0; 4];
            }
            _ => bail!("未知字体操作"),
        }
        self.send(out);
        Ok(())
    }
}
