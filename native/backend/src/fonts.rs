use super::*;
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
    available: Vec<String>,
}
impl Fonts {
    pub fn load(p: &Paths) -> Result<Option<Self>> {
        let folder = p.game.join(".windy_wolf");
        let data = object(&folder.join("original_json/game/Game.json"))?;
        if data["MainFont"].as_str().is_none() {
            return Ok(None);
        }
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
        let mut current = original.clone();
        for (slot, item) in current.iter_mut().zip(list(&revision["applied_slots"])) {
            if let Some(value) = item["family"].as_str().or_else(|| item.as_str()) {
                *slot = value.into();
            }
        }
        let mut names = installed();
        names.extend(
            original
                .iter()
                .chain(&current)
                .filter(|n| !n.is_empty())
                .cloned(),
        );
        Ok(Some(Self{original,current,selected:[0;4],sample:"中文：风雪之夜，勇者获得新技能。  日本語：風雪の夜、勇者は新しい技を覚えた。  ABC 123".into(),size:12,available:names.into_iter().collect()}))
    }
    fn values(&self) -> [String; 4] {
        std::array::from_fn(|i| match self.selected[i] {
            0 => self.current[i].clone(),
            1 => String::new(),
            j => self.available[j - 2].clone(),
        })
    }
    pub fn send(&self, out: &Events) {
        let mut opts = vec!["保持当前字体".into(), "清空槽位".into()];
        opts.extend(self.available.iter().map(|v| format!("[系统] {v}")));
        let values = self.values();
        out.push(json!({"event":"fonts","slots":["主字体  font[0]","二号字体  font[1]","三号字体  font[2]","四号字体  font[3]"],"choices":[opts,opts,opts,opts],"selected":self.selected,"families":values,"original":self.original.each_ref().map(|v|if v.is_empty(){"未设置"}else{v.as_str()}),"sample":self.sample,"size":self.size,"status":format!("已加载 {} 个字体选项",self.available.len()),"enabled":!values[0].is_empty()}));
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
                        .position(|f| f == &self.original[i])
                        .map(|n| n + 2)
                        .unwrap_or(1);
                }
            }
            "sample" => {
                self.sample = s(&m["value"]).into();
                self.size = raster::num(&m["size"]).clamp(8, 48);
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
                wolf::apply(p, modules, &snapshot)?;
                let file = folder.join("manifest.json");
                let mut manifest = object(&file)?;
                manifest["font_revision"]["original_slots"] = json!(self.original);
                manifest["font_revision"]["applied_slots"] = json!(values);
                save(&file, &manifest)?;
                self.current = values;
                self.selected = [0; 4];
            }
            _ => bail!("未知字体操作"),
        }
        self.send(out);
        Ok(())
    }
}
