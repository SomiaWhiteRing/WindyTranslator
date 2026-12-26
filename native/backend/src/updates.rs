//! Validate indexed or full release archives before handing the staged files to the
//! existing Windows updater. Source checkouts never replace themselves.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    time::{Duration, Instant},
};
const SITE: &str = "https://viprpg.org";
mod delta;
#[cfg(windows)]
mod recovery;
#[cfg(windows)]
pub use recovery::Installation;
const MANIFEST: &str = "package-files.json";
const BUILD: &str = "_internal/build-info.json";
const MAX_MANIFEST: u64 = 8 * 1024 * 1024;
const HELPER: &str = "_internal/WindyUpdater.exe";
pub(crate) fn site_url(value: &str) -> Result<String> {
    if value.starts_with('/') && !value.starts_with("//") {
        return Ok(format!("{SITE}{value}"));
    }
    ensure!(value.starts_with("https://viprpg.org/"), "更新地址无效");
    Ok(value.into())
}
pub fn installed(root: &Path) -> Result<String> {
    let info = object(&root.join("_internal/build-info.json"))?;
    Ok(s(&info["applicationBuildId"]).into())
}
pub fn acknowledge(root: &Path) -> Result<()> {
    let Some(dir) = std::env::var_os("WINDY_UPDATE_TASK").map(PathBuf::from) else {
        return Ok(());
    };
    ensure!(
        dir.parent() == Some(root)
            && dir
                .file_name()
                .is_some_and(|f| f.to_string_lossy().starts_with(".windy-update-"))
            && !dir.symlink_metadata()?.is_symlink(),
        "更新任务路径无效。"
    );
    let task = object(&dir.join("task.json"))?;
    let id = installed(root)?;
    ensure!(
        !id.is_empty() && task["buildId"] == id && Path::new(s(&task["install"])) == root,
        "更新重启身份不匹配。"
    );
    save(
        &dir.join("started.json"),
        &json!({"pid":std::process::id(),"buildId":id}),
    )
}
pub fn check(root: &Path) -> Result<Value> {
    let build = installed(root)?;
    let mut url = format!("{SITE}/api/tools/windy-translator/updates/stable/windows-x64");
    if !build.is_empty() {
        ensure!(
            build
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"._:-".contains(&v)),
            "无效的构建 ID"
        );
        url += &format!("?applicationBuildId={build}");
    }
    let mut r = api::agent(15)
        .get(&url)
        .header("Accept", "application/json")
        .call()?;
    let data: Value = serde_json::from_reader(r.body_mut().as_reader().take(262145))?;
    ensure!(
        data["schemaVersion"] == 1
            && data["tool"] == "windy-translator"
            && data["channel"] == "stable"
            && data["target"] == "windows-x64",
        "网站返回了不匹配的更新信息"
    );
    if data["status"] != "available" {
        return Ok(Value::Null);
    }
    let old = &data["installedRelease"];
    ensure!(
        old.is_null() || (old.is_object() && !build.is_empty()),
        "已安装版本与当前程序不匹配"
    );
    if old.is_null() {
        return Ok(data);
    }
    ensure!(
        old["applicationBuildId"] == build,
        "已安装版本与当前程序不匹配"
    );
    if data["releaseSequence"].as_u64().context("发布序号无效")?
        <= old["releaseSequence"]
            .as_u64()
            .context("缺少已安装版本序号")?
    {
        return Ok(Value::Null);
    }
    Ok(data)
}
fn managed(name: &str) -> Result<()> {
    ensure!(
        (name == MANIFEST
            || name == "WindyTranslator.exe"
            || name == "WindyUpdater.exe"
            || name.starts_with("_internal/")
            || name.starts_with("tools/"))
            && !name.contains(['\\', ':', '*', '?', '<', '>', '|', '"'])
            && name.split('/').all(|s| !s.is_empty()
                && !s.ends_with([' ', '.'])
                && !s.chars().any(char::is_control)),
        "更新包路径无效：{name}"
    );
    Ok(())
}
fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn manifest(dir: &Path) -> Result<Value> {
    let file = dir.join(MANIFEST);
    ensure!(fs::metadata(&file)?.len() <= MAX_MANIFEST, "更新清单过大");
    let data = object(&file)?;
    let files = data["files"].as_object().context("缺少程序清单")?;
    ensure!(
        data["schemaVersion"] == 1
            && files.len() <= 40000
            && files.contains_key("WindyTranslator.exe")
            && files.contains_key(BUILD)
            && (files.contains_key(HELPER) || files.contains_key("WindyUpdater.exe")),
        "缺少程序清单"
    );
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for (name, entry) in files {
        managed(name)?;
        let hash = s(&entry["sha256"]);
        let size = entry["size"].as_u64().context("无效文件大小")?;
        total = total.checked_add(size).context("文件过大")?;
        ensure!(
            name != MANIFEST
                && seen.insert(fold(name))
                && total <= 2 * 1024 * 1024 * 1024
                && hash.len() == 64
                && hash.bytes().all(|c| c.is_ascii_hexdigit()),
            "无效的更新文件记录：{name}"
        );
    }
    Ok(data)
}

fn verify(dir: &Path, previous: Option<&Value>) -> Result<Value> {
    let data = manifest(dir)?;
    let base = dir.canonicalize()?;
    for (name, entry) in map(&data["files"]) {
        // The installed tree was verified before fetching the delta. The
        // updater reads staged bytes only for changed files and build metadata.
        if name != BUILD && previous.is_some_and(|old| old["files"][name] == *entry) {
            continue;
        }
        let file = child(dir, name)?;
        ensure!(
            file.canonicalize()?.starts_with(&base)
                && fs::metadata(&file)?.len() == entry["size"].as_u64().unwrap()
                && digest(&file)? == entry["sha256"],
            "更新文件校验失败：{name}"
        );
    }
    let build = object(&dir.join(BUILD))?;
    ensure!(
        build["autoUpdateProtocol"] == 1
            && build["applicationBuildId"] == data["applicationBuildId"],
        "更新清单身份不匹配"
    );
    Ok(data)
}
fn extract<R: Read>(mut entry: zip::read::ZipFile<'_, R>, stage: &Path, name: &str) -> Result<()> {
    let path = child(stage, name)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let mut file = fs::File::create_new(path)?;
    let bytes = entry.size();
    ensure!(
        std::io::copy(&mut entry.by_ref().take(bytes + 1), &mut file)? == bytes,
        "解压长度不符"
    );
    file.flush()?;
    Ok(())
}
fn full(stage: &Path, artifact: &Value, size: u64) -> Result<Value> {
    let mut response = api::agent(1800)
        .get(site_url(s(&artifact["url"]))?)
        .header("Accept-Encoding", "identity")
        .call()?;
    let mut data = vec![];
    response
        .body_mut()
        .as_reader()
        .take(size + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == size
            && format!("{:x}", Sha256::digest(&data)) == s(&artifact["sha256"]).to_lowercase(),
        "更新包校验失败"
    );
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))?;
    let mut seen = HashSet::new();
    let mut total = 0u64;
    ensure!(zip.len() <= 80000, "更新包文件数量过多");
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .strip_prefix("WindyTranslator/")
            .context("无效安装包")?
            .to_owned();
        managed(&name)?;
        ensure!(seen.insert(fold(&name)), "重复文件");
        total = total.checked_add(entry.size()).context("文件过大")?;
        ensure!(total <= 2 * 1024 * 1024 * 1024, "更新包过大");
        extract(entry, stage, &name)?;
    }
    let new = verify(stage, None)?;
    ensure!(
        seen.len() == map(&new["files"]).count() + 1,
        "压缩包和清单不一致"
    );
    Ok(new)
}
fn stage(work: &Path, artifact: &Value, size: u64, old: &Value, out: &Events) -> Result<Value> {
    let stage = work.join("staged");
    if !s(&artifact["fileIndexUrl"]).is_empty() {
        let partial = tempfile::tempdir_in(work)?;
        match delta::download(partial.path(), artifact, size, old, out) {
            Ok(data) => {
                fs::rename(partial.path(), &stage)?;
                return Ok(data);
            }
            Err(error) => {
                out.running()?;
                out.log(&format!("差量更新不可用，回退完整 ZIP：{error:#}"));
            }
        }
    }
    full(&stage, artifact, size)
}
fn lock_key(root: &Path) -> String {
    format!("{:x}", Sha256::digest(fold(&display_path(root)).as_bytes()))
}
pub fn install(root: &Path, info: &Value, out: &Events) -> Result<()> {
    // Selection may have changed while the update window was open.
    let fresh = check(root)?;
    ensure!(
        fresh["releaseId"] == info["releaseId"]
            && fresh["releaseSequence"] == info["releaseSequence"]
            && fresh["artifact"] == info["artifact"]
            && !fresh.is_null(),
        "推荐版本已改变，请重新检查更新。"
    );
    prepare(root, &fresh, out)
}

fn prepare(root: &Path, info: &Value, out: &Events) -> Result<()> {
    let id = installed(root)?;
    ensure!(
        !id.is_empty() && info["installedRelease"]["applicationBuildId"] == id,
        "源码运行不支持替换程序，请使用完整 Windows 安装包。"
    );
    let old = verify(root, None)?;
    ensure!(old["applicationBuildId"] == id, "当前清单身份不匹配");
    let old_hash = digest(&root.join(MANIFEST))?;
    let artifact = &info["artifact"];
    let next = s(&artifact["applicationBuildId"]);
    let size = artifact["sizeBytes"].as_u64().context("缺少更新大小")?;
    ensure!(
        artifact["format"] == "zip" && (1..=95_000_000).contains(&size) && !next.is_empty(),
        "更新包参数无效"
    );
    let work = tempfile::Builder::new()
        .prefix(".windy-update-")
        .tempdir_in(root)?;
    let new = stage(work.path(), artifact, size, &old, out)?;
    let stage = work.path().join("staged");
    let backup = work.path().join("backup");
    ensure!(
        new["applicationBuildId"] == next && digest(&root.join(MANIFEST))? == old_hash,
        "更新清单身份不匹配"
    );
    out.running()?;
    for (name, _) in map(&new["files"]) {
        ensure!(
            old["files"].get(name).is_some() || !root.join(name).try_exists()?,
            "更新会覆盖额外文件：{name}"
        );
    }
    for name in map(&old["files"])
        .filter(|(k, v)| new["files"][*k] != **v)
        .map(|(k, _)| k.as_str())
        .chain([MANIFEST])
    {
        let dest = child(&backup, name)?;
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::copy(root.join(name), &dest)?;
        let expected = if name == MANIFEST {
            &old_hash
        } else {
            s(&old["files"][name]["sha256"])
        };
        ensure!(digest(&dest)? == expected, "备份校验失败");
    }
    let helper = work.path().join("WindyUpdater.exe");
    let source = if old["files"][HELPER].is_object() {
        HELPER
    } else {
        "WindyUpdater.exe"
    };
    fs::copy(root.join(source), &helper)?;
    ensure!(
        digest(&helper)? == old["files"][source]["sha256"],
        "更新助手校验失败"
    );
    let key = lock_key(root);
    let task = json!({"schemaVersion":1,"install":root,"parentPid":std::process::id(),"oldManifestHash":old_hash,"newManifestHash":digest(&stage.join(MANIFEST))?,"buildId":next,"lockKey":key,"state":"prepared"});
    save(&work.path().join("task.json"), &task)?;
    let mut child = engine::command(&helper)
        .arg(work.path())
        .current_dir(work.path())
        .spawn()?;
    let kept = work.keep();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(45) {
        if object(&kept.join("ready.json"))?["pid"] == child.id() {
            out.status("准备完成，正在重启更新…");
            return Ok(());
        }
        ensure!(child.try_wait()?.is_none(), "更新助手未能启动");
        std::thread::sleep(Duration::from_millis(80));
    }
    fs::write(kept.join("cancel"), "")?;
    bail!("更新助手启动超时")
}
