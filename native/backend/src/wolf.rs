use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::{collections::BTreeMap, fs};
fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            walk(&e.path(), files)?;
        } else if e.file_type()?.is_file() {
            files.push(e.path());
        }
    }
    Ok(())
}
pub(crate) fn run(
    modules: &Path,
    cmd: &str,
    src: &Path,
    snapshot: &Path,
    dst: Option<&Path>,
) -> Result<()> {
    let mut helper = engine::command(&modules.join("UberWolf/WolfRPGText.exe"));
    helper.arg(cmd).arg(src).arg(snapshot);
    if let Some(path) = dst {
        helper.arg(path);
    }
    let result = helper.output()?;
    ensure!(
        result.status.success(),
        "WOLF 工具执行失败：{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}
fn add(
    script: &mut String,
    file: &str,
    location: &[Value],
    value: &str,
    marker: &str,
) -> Result<()> {
    let core = value.trim_end_matches(['\r', '\n']);
    if core.trim().is_empty()
        || core.starts_with('#')
        || core.contains('/')
        || core.lines().any(|x| x.trim() == "##")
    {
        return Ok(());
    }
    let suffix = &value[core.len()..];
    let newline = if value.contains("\r\n") {
        "\r\n"
    } else if value.contains('\r') {
        "\r"
    } else {
        "\n"
    };
    let row = json!({"kind":"json","file":file,"path":location,"wolf_export_schema":8,"marker":marker,"wolf_code":format!("JSON:{file}:{}",serde_json::to_string(location)?),"newline":newline,"suffix":suffix});
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&row)?);
    script.push_str(&format!(
        "@WOLF {encoded}\n#{marker}#\n{}\n##\n",
        core.replace("\r\n", "\n").replace('\r', "\n")
    ));
    Ok(())
}
fn extract(file: &str, data: &Value, path: &mut Vec<Value>, script: &mut String) -> Result<()> {
    if data.is_array() {
        for (i, v) in list(data).iter().enumerate() {
            path.push(i.into());
            extract(file, v, path, script)?;
            path.pop();
        }
    } else if data.is_object() {
        if let Some(code) = data["code"].as_u64() {
            let marker = match code {
                101 | 102 => "Message",
                150 if (data["intArgs"][0].as_u64().unwrap_or_default() >> 4) & 7 == 2 => {
                    "StringPicture"
                }
                _ => return Ok(()),
            };
            for (i, v) in list(&data["stringArgs"]).iter().enumerate() {
                path.push("stringArgs".into());
                path.push(i.into());
                add(script, file, path, s(v), marker)?;
                path.pop();
                path.pop();
            }
        } else {
            for (k, v) in map(data) {
                path.push(k.clone().into());
                if matches!(
                    k.as_str(),
                    "Title" | "TitlePlus" | "StartUpMsg" | "TitleMsg"
                ) && file.to_lowercase().starts_with("game/")
                {
                    add(script, file, path, s(v), "Message")?;
                } else if matches!(k.as_str(), "events" | "pages" | "list" | "commands") {
                    extract(file, v, path, script)?;
                }
                path.pop();
            }
        }
    }
    Ok(())
}
fn decoded(value: &str, m: &Value) -> Result<String> {
    let mut out = value.to_owned();
    let transport = &m["wolf_transport"];
    if transport["encoded"] == value && transport["original"].is_string() {
        out = s(&transport["original"]).into();
    } else {
        for token in list(&transport["tokens"]) {
            let tag = s(&token[0]);
            let count = out.matches(tag).count();
            ensure!(
                count == 1 || (count == 0 && token[3] == false),
                "WOLF 控制码标签缺失或重复"
            );
            out = out.replacen(tag, s(&token[1]), 1);
        }
    }
    Ok(out.replace('\n', m["newline"].as_str().unwrap_or("\n")) + s(&m["suffix"]))
}
pub(crate) fn apply(p: &Paths, modules: &Path, snapshot: &Path) -> Result<()> {
    let temp = tempfile::tempdir_in(&p.game)?;
    let stage = temp.path().join("Data");
    let data = p.game.join("Data");
    scripts::copy_tree(&data, &stage)?;
    run(modules, "apply", &data, snapshot, Some(&stage))?;
    let check = temp.path().join("verify");
    run(modules, "dump", &stage, &check, None)?;
    let mut files = vec![];
    walk(snapshot, &mut files)?;
    for f in files {
        if f.extension().is_some_and(|e| e == "json") {
            let verify = check.join(f.strip_prefix(snapshot)?);
            ensure!(
                object(&f)? == object(&verify)?,
                "WOLF 写入校验不一致：{}",
                f.display()
            );
        }
    }
    let mut changes = BTreeMap::new();
    let mut generated = vec![];
    walk(&stage, &mut generated)?;
    for f in generated {
        let target = data.join(f.strip_prefix(&stage)?);
        let bytes = fs::read(f)?;
        if !target.exists() || fs::read(&target)? != bytes {
            changes.insert(target, bytes);
        }
    }
    commit(changes)
}
pub fn task(name: &str, p: &Paths, modules: &Path, out: &Events) -> Result<()> {
    let data = p.game.join("Data");
    let state = p.game.join(".windy_wolf");
    let original = state.join("original_json");
    match name {
        "initialize" => {
            if !data.join("BasicData/Game.dat").is_file() {
                let res = engine::command(&modules.join("UberWolf/UberWolfCli.exe"))
                    .arg(p.game.join("Game.exe"))
                    .output()?;
                ensure!(
                    res.status.success() && data.join("BasicData/Game.dat").is_file(),
                    "WOLF 数据解包失败"
                );
            }
            out.status("初始化完成");
        }
        "rename" => out.status("无需执行"),
        "export" => {
            let tmp = tempfile::tempdir_in(&p.game)?;
            let snapshot = tmp.path().join("original_json");
            let scripts = tmp.path().join("scripts");
            run(modules, "dump", &data, &snapshot, None)?;
            let mut files = vec![];
            walk(&snapshot, &mut files)?;
            let mut total = 0;
            for path in files {
                if path.extension().is_none_or(|e| e != "json") {
                    continue;
                }
                let rel = path
                    .strip_prefix(&snapshot)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let doc = object(&path)?;
                let mut text = String::new();
                extract(&rel, &doc, &mut vec![], &mut text)?;
                if text.is_empty() {
                    continue;
                }
                let target = scripts.join("WOLF/Binary").join(format!("{rel}.txt"));
                fs::create_dir_all(target.parent().unwrap())?;
                fs::write(target, text)?;
                total += 1;
            }
            ensure!(total > 0, "WOLF 未找到可导出的对话");
            fs::create_dir_all(&state)?;
            let old = tmp.path().join("previous");
            if original.exists() {
                fs::rename(&original, &old)?;
            }
            if let Err(err) = fs::rename(&snapshot, &original)
                .and_then(|_| engine::publish(p, &scripts).map_err(std::io::Error::other))
            {
                if old.exists() {
                    let recovery = tmp.keep();
                    bail!("WOLF 导出失败：{err}，已保留 {}", recovery.display())
                }
                return Err(err.into());
            }
            out.status("导出文本完成");
        }
        "import" => {
            let folder = tempfile::tempdir_in(&p.game)?;
            let stage = folder.path().join("json");
            scripts::copy_tree(&original, &stage)?;
            let mut cache = BTreeMap::new();
            let origin = p.game.join("StringScripts_Origin");
            for path in scripts::files(&origin)? {
                let src = read(&path)?;
                let dst = read(&p.scripts.join(path.strip_prefix(&origin)?))?;
                if src == dst {
                    continue;
                }
                let entries = |v: &str| {
                    v.lines()
                        .filter_map(|line| line.strip_prefix("@WOLF ").map(str::to_string))
                        .collect::<Vec<_>>()
                };
                let records = entries(&src);
                ensure!(records == entries(&dst), "WOLF 元数据已变化");
                let before = scripts::parse(&src, true)?;
                let after = scripts::parse(&dst, true)?;
                ensure!(
                    before.len() == after.len() && before.len() == records.len(),
                    "WOLF 条目不一致"
                );
                for ((a, b), encoded) in before.iter().zip(after).zip(records) {
                    if a.key == b.key {
                        continue;
                    }
                    let m: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
                    ensure!(
                        a.marker != "WOLFLogic"
                            && !m["identifier_namespace"].is_array()
                            && m["kind"] == "json",
                        "WOLF 逻辑、标识或资源引用不允许直接改写"
                    );
                    api::validate(&json!({"wolf_codes":[m["wolf_code"]]}), &a.key, &b.key)?;
                    let dest = child(&stage, s(&m["file"]))?;
                    if !cache.contains_key(&dest) {
                        cache.insert(dest.clone(), object(&dest)?);
                    }
                    let mut node = cache.get_mut(&dest).unwrap();
                    for part in list(&m["path"]) {
                        node = if let Some(key) = part.as_str() {
                            node.get_mut(key)
                        } else {
                            node.get_mut(part.as_u64().context("无效 WOLF 地址")? as usize)
                        }
                        .context("WOLF 地址不存在")?;
                    }
                    ensure!(*node == decoded(&a.key, &m)?, "WOLF 快照与原文不匹配");
                    *node = decoded(&b.key, &m)?.into();
                }
            }
            for (path, doc) in cache {
                save(&path, &doc)?;
            }
            apply(p, modules, &stage)?;
            out.status("导入文本完成");
        }
        _ => bail!("该 WOLF 工程不支持此操作"),
    }
    Ok(())
}
