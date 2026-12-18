use anyhow::{ensure, Context, Result};
use blake2::{
    digest::{consts::U8, Digest},
    Blake2s,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

pub fn read(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    Ok(std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?.to_owned())
}
pub fn object(path: &Path) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    let data: Value =
        serde_json::from_str(&read(path)?).with_context(|| path.display().to_string())?;
    ensure!(
        data.is_object(),
        "JSON 根节点必须是对象：{}",
        path.display()
    );
    Ok(data)
}
pub fn atomic(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&mut File>) -> Result<()>,
) -> Result<()> {
    let dir = path.parent().context("缺少父目录")?;
    fs::create_dir_all(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    {
        let mut out = BufWriter::new(tmp.as_file_mut());
        write(&mut out)?;
        out.flush()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .with_context(|| format!("无法写入 {}", path.display()))?;
    Ok(())
}
pub fn save(path: &Path, data: &impl Serialize) -> Result<()> {
    atomic(path, |out| {
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        data.serialize(&mut serde_json::Serializer::with_formatter(&mut *out, fmt))?;
        writeln!(out)?;
        Ok(())
    })
}
pub fn child(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    ensure!(
        !relative.is_empty()
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "无效的相对路径：{relative}"
    );
    Ok(root.join(path))
}
pub fn path_key(path: &Path) -> Result<String> {
    let real = if path.try_exists()? {
        path.canonicalize()?
    } else {
        let mut base = path;
        while !base.try_exists()? {
            base = base.parent().context("无效路径")?;
        }
        base.canonicalize()?.join(path.strip_prefix(base)?)
    };
    let text = display_path(&real);
    Ok(if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    })
}
pub(crate) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(local) = text.strip_prefix(r"\\?\") {
            return local.to_owned();
        }
    }
    text.into_owned()
}
pub fn game_name(game: &Path) -> Result<String> {
    let mut s = game
        .file_name()
        .context("无效的游戏路径")?
        .to_string_lossy()
        .replace(['\\', '/', '*', '?', ':', '"', '<', '>', '|'], "_");
    s.retain(|c| c >= '\u{20}');
    let name = s.trim_end_matches([' ', '.']);
    let up = name.to_uppercase();
    Ok(if name.is_empty() {
        "untitled".into()
    } else if matches!(up.as_str(), "CON" | "NUL" | "PRN" | "AUX")
        || ((up.starts_with("COM") || up.starts_with("LPT"))
            && up.len() == 4
            && matches!(up.as_bytes()[3], b'1'..=b'9'))
    {
        format!("_{name}")
    } else {
        name.into()
    })
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Rm,
    Vx,
    Mv,
    Wolf,
}
pub fn detect(game: &Path) -> Option<Engine> {
    let has = |p: &str| game.join(p).is_file();
    if game.as_os_str().is_empty() {
        None
    } else if has("RPG_RT.lmt") {
        Some(Engine::Rm)
    } else if has("Data/MapInfos.rvdata2") {
        Some(Engine::Vx)
    } else if has("data/MapInfos.json") || has("www/data/MapInfos.json") {
        Some(Engine::Mv)
    } else if has("Game.exe")
        && (has("Data.wolf") || has("Data/BasicData.wolf") || has("Data/BasicData/Game.dat"))
    {
        Some(Engine::Wolf)
    } else {
        None
    }
}
#[derive(Clone)]
pub struct Paths {
    pub game: PathBuf,
    pub work: PathBuf,
    pub key: String,
    pub engine: Engine,
    pub scripts: PathBuf,
    pub pictures: PathBuf,
    pub source: PathBuf,
    pub output: PathBuf,
}
impl Paths {
    pub fn new(root: &Path, game: &Path) -> Result<Self> {
        let engine = detect(game)
            .context("选择的目录不是有效的受支持游戏目录（未找到可识别的游戏数据文件）。")?;
        let work = root.join("Works").join(game_name(game)?);
        let key = path_key(game)?;
        let id = Blake2s::<U8>::digest(key.as_bytes());
        Ok(Self {
            game: game.into(),
            scripts: game.join("StringScripts"),
            pictures: work.join("PictureText").join(format!("{id:x}")),
            source: work.join("untranslated/translation.json"),
            output: work.join("translated/translation_translated.json"),
            work,
            key,
            engine,
        })
    }
    pub fn settings(&self) -> PathBuf {
        self.work.join("project.json")
    }
    pub fn lock(&self) -> Result<Vec<File>> {
        // Same resource identities and first-byte range as exclusive_work / msvcrt.locking.
        let dir = std::env::temp_dir().join("WindyTranslator-task-locks");
        fs::create_dir_all(&dir)?;
        let mut keys = [self.key.clone(), path_key(&self.work)?]
            .map(|p| format!("{:x}.lock", sha2::Sha256::digest(p.as_bytes())));
        keys.sort();
        let mut files = Vec::new();
        for key in keys {
            let mut f = OpenOptions::new()
                .create(true)
                .read(true)
                .append(true)
                .open(dir.join(key))?;
            if f.metadata()?.len() == 0 {
                f.write_all(&[0])?;
            }
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::Storage::FileSystem::{
                    LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
                };
                // SAFETY: the handle is owned by files until the operation finishes.
                let ok = unsafe {
                    LockFileEx(
                        f.as_raw_handle(),
                        LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                        0,
                        1,
                        0,
                        &mut std::mem::zeroed(),
                    )
                };
                ensure!(
                    ok != 0,
                    "该作品或翻译目录已有任务正在运行，请等待其结束后再试。"
                );
            }
            #[cfg(not(windows))]
            f.try_lock().context("工程已被占用")?;
            files.push(f);
        }
        Ok(files)
    }
}
pub fn defaults() -> Value {
    serde_json::from_str(include_str!("../defaults.json")).expect("built-in settings")
}
pub fn config(root: &Path) -> Result<Value> {
    fn merge(default: &mut Value, other: Value) {
        if let Value::Object(values) = other {
            for (key, val) in values {
                if default[&key].is_object() {
                    merge(&mut default[&key], val);
                } else {
                    default[key] = val;
                }
            }
        }
    }
    let mut data = defaults();
    let path = root.join("app_config.json");
    let old = object(&path)?;
    if path.is_file() && !old["output_settings"].is_object() {
        data["output_settings"]["onboarding_seen"] = true.into();
        data["output_settings"]["upgrade_notice_pending"] = true.into();
        if let Some(enc) = old["pro_mode_settings"]["import_encoding"].as_str() {
            data["output_settings"]["legacy_encoding"] = enc.into();
        }
    }
    merge(&mut data, old);
    data["pro_mode_settings"]
        .as_object_mut()
        .unwrap()
        .remove("import_encoding");
    for k in [
        "prompt_template",
        "max_context_chars",
        "max_batch_chars",
        "max_tokens",
        "max_task_tokens",
    ] {
        data["translate_config"].as_object_mut().unwrap().remove(k);
    }
    Ok(data)
}
