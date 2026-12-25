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
mod flow;
pub(crate) mod font_files;
mod resources;
pub(crate) mod transport;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
type Docs = BTreeMap<String, Value>;
type Entry = (Value, String);
struct Change {
    meta: Value,
    source: String,
    target: String,
}
fn rel(path: &Path, root: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_str()
        .context("WOLF 文件路径不是 Unicode")?
        .replace('\\', "/"))
}
fn hash_bytes(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn docs(root: &Path) -> Result<Docs> {
    let mut files = vec![];
    walk(root, &mut files)?;
    let mut items = BTreeMap::new();
    for f in files {
        if f.extension()
            .is_some_and(|c| c.eq_ignore_ascii_case("json"))
        {
            items.insert(rel(&f, root)?, object(&f)?);
        }
    }
    Ok(items)
}
fn add(rows: &mut Vec<Entry>, mut m: Value, value: &str, protect_resource: bool) -> Result<()> {
    if value.trim().is_empty() {
        return Ok(());
    }
    if resources::resource(value) {
        if !protect_resource {
            return Ok(());
        }
        m["marker"] = "WOLFLogic".into();
        m["logic_role"] = "resource".into();
    }
    let raw = value.trim_end_matches(['\r', '\n']);
    let core = raw.replace("\r\n", "\n").replace('\r', "\n");
    ensure!(
        !core.lines().any(|l| l.trim() == "##"),
        "WOLF 文本含独立的 ## 结束标记，不能无损导出：{}",
        m["file"]
    );
    m["newline"] = (if value.contains("\r\n") {
        "\r\n"
    } else if value.contains('\r') {
        "\r"
    } else {
        "\n"
    })
    .into();
    m["suffix"] = value[raw.len()..].into();
    m["wolf_export_schema"] = 8.into();
    let kind = s(&m["kind"]).to_uppercase();
    let loc = match kind.as_str() {
        "JSON" => m["path"].clone(),
        "TXT" => json!([m["start"], m["end"]]),
        "CSV" => json!([m["row"], m["column"]]),
        _ => bail!("未知 WOLF 定位"),
    };
    m["wolf_code"] = format!("{kind}:{}:{loc}", s(&m["file"])).into();
    let key = transport::encode(&mut m, &core)?;
    rows.push((m, key));
    Ok(())
}
fn encoded_script(rows: &[Entry]) -> Result<String> {
    let mut out = String::new();
    for (m, text) in rows {
        let blob = URL_SAFE_NO_PAD.encode(serde_json::to_vec(m)?);
        out.push_str(&format!(
            "@WOLF {blob}\n#{}#\n{text}\n##\n",
            s(&m["marker"])
        ));
    }
    Ok(out)
}
fn records(raw: &str) -> Result<Vec<Value>> {
    raw.lines()
        .filter_map(|l| l.strip_prefix("@WOLF "))
        .map(|tag| {
            Ok(serde_json::from_slice(
                &URL_SAFE_NO_PAD.decode(tag.trim_end_matches('='))?,
            )?)
        })
        .collect()
}
fn source_rows(raw: &str) -> Result<Vec<(Value, String)>> {
    let blocks = scripts::parse(raw, true)?;
    let ms = records(raw)?;
    ensure!(blocks.len() == ms.len(), "WOLF 项目记录数不一致");
    Ok(ms
        .into_iter()
        .zip(blocks)
        .map(|(v, b)| (v, b.key))
        .collect())
}
fn node_mut<'a>(d: &'a mut Value, path: &Value) -> Result<&'a mut Value> {
    let mut v = d;
    let path = path
        .as_array()
        .filter(|x| !x.is_empty())
        .context("WOLF 无效位置")?;
    for p in path {
        v = if let Some(k) = p.as_str() {
            v.get_mut(k)
        } else {
            v.get_mut(p.as_u64().context("无效 WOLF 下标")? as usize)
        }
        .context("WOLF 定位已不存在")?;
    }
    Ok(v)
}
fn row_metadata(m: &Value) -> Value {
    let mut r = json!({"wolf_codes":[m["wolf_code"]],"original_marker":m["marker"]});
    if m["wolf_transport"].is_object() {
        r["wolf_transports"] = json!([m["wolf_transport"]]);
    }
    r
}
fn proven_literal_rename(m: &Value, key: &str, lit: &str) -> bool {
    key == lit
        && m["marker"] == "WOLFText"
        && m["identifier_reference_complete"] == true
        && m["identifier_translation_policy"] == "name_closed"
        && list(&m["identifier_references"])
            .iter()
            .any(|e| e["reference_kind"] == "string_comparison" && e["expected_original"] == key)
}
fn protected(rows: &[(Value, String)]) -> BTreeSet<String> {
    rows.iter()
        .filter(|(m, _)| {
            m["marker"] == "WOLFLogic"
                && m["logic_role"].as_str().unwrap_or("comparison") == "comparison"
        })
        .flat_map(|(_, v)| [v.clone(), scripts::katakana(v)])
        .collect()
}
pub(crate) fn source_metadata(raw: &str) -> Result<BTreeMap<String, Value>> {
    // Rows retaining the same key may differ in optionality. Apply all source contracts.
    let mut out = BTreeMap::new();
    for (m, key) in source_rows(raw)? {
        let row = out
            .entry(key)
            .or_insert_with(|| json!({"wolf_transports":[],"wolf_protected_literals":[]}));
        if m["wolf_transport"].is_object()
            && !list(&row["wolf_transports"]).contains(&m["wolf_transport"])
        {
            row["wolf_transports"]
                .as_array_mut()
                .unwrap()
                .push(m["wolf_transport"].clone());
        }
        for lit in list(&m["protected_literals"]) {
            if !list(&row["wolf_protected_literals"]).contains(lit) {
                row["wolf_protected_literals"]
                    .as_array_mut()
                    .unwrap()
                    .push(lit.clone());
            }
        }
    }
    Ok(out)
}
fn scan_origin(p: &Paths) -> Result<BTreeMap<String, Vec<(Value, String)>>> {
    let root = p.game.join("StringScripts_Origin");
    let mut all = BTreeMap::new();
    for f in scripts::files(&root)? {
        let n = rel(&f, &root)?;
        if n.to_lowercase().starts_with("wolf/") {
            all.insert(n, source_rows(&read(&f)?)?);
        }
    }
    Ok(all)
}
/// Read the authoritative v8 origins even when resuming a pre-migration catalog.
pub(crate) fn project_contracts(
    p: &Paths,
) -> Result<(BTreeMap<(String, String), Value>, Vec<String>)> {
    let all = scan_origin(p)?;
    let literals = protected(&all.values().flatten().cloned().collect::<Vec<_>>());
    let mut index = BTreeMap::new();
    for (f, rows) in all {
        for (m, key) in rows {
            let k = (f.clone(), key.clone());
            let e = index
                .entry(k)
                .or_insert_with(|| json!({"wolf_transports":[],"wolf_protected_literals":[]}));
            for l in literals.iter().filter(|l| {
                !l.is_empty() && key.contains(l.as_str()) && !proven_literal_rename(&m, &key, l)
            }) {
                if !list(&e["wolf_protected_literals"]).iter().any(|v| v == l) {
                    e["wolf_protected_literals"]
                        .as_array_mut()
                        .unwrap()
                        .push(l.clone().into());
                }
            }
            if m["wolf_transport"].is_object()
                && !list(&e["wolf_transports"]).contains(&m["wolf_transport"])
            {
                e["wolf_transports"]
                    .as_array_mut()
                    .unwrap()
                    .push(m["wolf_transport"].clone());
            }
        }
    }
    Ok((index, literals.into_iter().collect()))
}
/// A source made on Windows can be resumed on another platform. Ambiguous duplicate aliases
/// are never accepted, even if one alias appears to contain a valid owner receipt.
pub(crate) fn normalize_catalog_paths(v: &mut Value) -> Result<()> {
    let map = v.as_object_mut().context("WOLF 项目目录不是对象")?;
    let old = std::mem::take(map);
    for (name, rows) in old {
        let name = name.replace('\\', "/");
        ensure!(!map.contains_key(&name), "WOLF 项目含重复相对路径：{name}");
        map.insert(name, rows);
    }
    Ok(())
}
pub(crate) fn release_check(p: &Paths, values: &Value) -> Result<()> {
    let sources = scan_origin(p)?;
    let app_root = p
        .work
        .parent()
        .and_then(Path::parent)
        .context("WOLF 项目缺少配置根目录")?;
    let cfg = config(app_root)?;
    let lang = &cfg["translate_config"];
    let mut codes = BTreeMap::<(String, String), BTreeSet<String>>::new();
    let mut ids = vec![];
    let lits = protected(&sources.values().flatten().cloned().collect::<Vec<_>>());
    for (f, rows) in &sources {
        for (m, key) in rows {
            codes
                .entry((f.clone(), key.clone()))
                .or_default()
                .insert(s(&m["wolf_code"]).into());
        }
    }
    let by_path = map(values)
        .map(|(k, r)| (k.replace('\\', "/"), r))
        .collect::<BTreeMap<_, _>>();
    for (f, rows) in &sources {
        for (m, key) in rows {
            let result = by_path.get(f).map(|r| &r[key]).unwrap_or(&Value::Null);
            let logic = m["marker"] == "WOLFLogic";
            let target = if logic && result.is_null() {
                key.as_str()
            } else {
                ensure!(
                    result["status"] != "fallback",
                    "WOLF 有待复核的 fallback 译文"
                );
                let t = result["text"]
                    .as_str()
                    .filter(|v| !v.trim().is_empty())
                    .context("WOLF 缺失译文")?;
                if !logic {
                    let actual = list(&result["wolf_codes"])
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<BTreeSet<_>>();
                    ensure!(
                        result["wolf_export_schema"] == 8
                            && actual == codes[&(f.clone(), key.clone())],
                        "WOLF 源码位置集不符：{f}"
                    );
                }
                t
            };
            validate_text(m, key, target, &lits)?;
            if !logic {
                let allowed = quoted_literals(key, &lits);
                api::wolf_release_quality(key, target, lang, &allowed)
                    .with_context(|| format!("WOLF 发布质量：{f}: {key}"))?;
            }
            if m["identifier_namespace"].is_array() {
                ids.push((m.clone(), key.clone(), target.to_owned()));
            }
        }
    }
    for (f, rows) in by_path {
        if f.to_lowercase().starts_with("wolf/") {
            for (k, _) in map(rows) {
                ensure!(
                    codes.contains_key(&(f.clone(), k.clone())),
                    "译文含未知 WOLF 原文：{f}"
                );
            }
        }
    }
    validate_ids(&ids)?;
    Ok(())
}
fn quoted_literals(source: &str, literals: &BTreeSet<String>) -> Vec<String> {
    literals
        .iter()
        .filter(|v| {
            source == v.as_str()
                || [("「", "」"), ("『", "』"), ("\"", "\""), ("'", "'")]
                    .iter()
                    .any(|(l, r)| source.contains(&format!("{l}{v}{r}")))
        })
        .cloned()
        .collect()
}
fn validate_text(m: &Value, source: &str, target: &str, literals: &BTreeSet<String>) -> Result<()> {
    let mut meta = row_metadata(m);
    let used = quoted_literals(source, literals)
        .into_iter()
        .filter(|l| !proven_literal_rename(m, source, l))
        .collect::<Vec<_>>();
    meta["wolf_protected_literals"] = json!(used);
    api::validate(&meta, source, target)?;
    transport::validate_row(&meta, source, target)?;
    ensure!(
        m["marker"] != "WOLFLogic" || source == target,
        "WOLF 逻辑值不能改写"
    );
    Ok(())
}
fn validate_ids(rows: &[(Value, String, String)]) -> Result<()> {
    let mut names = BTreeMap::<(String, String), BTreeSet<String>>::new();
    for (m, src, target) in rows {
        let ns = m["identifier_namespace"].to_string();
        let policy = s(&m["identifier_translation_policy"]);
        if src != target {
            ensure!(
                m["identifier_reference_complete"] == true
                    && matches!(policy, "numeric_only" | "name_closed"),
                "WOLF 数据库标识引用未闭合"
            );
            ensure!(
                !resources::resource(target)
                    && !list(&m["identifier_missing_names"])
                        .iter()
                        .any(|n| fold(s(n).trim()) == fold(target.trim())),
                "WOLF 标识会激活缺失名称或变为资源"
            );
        }
        if policy != "numeric_only" {
            names
                .entry((ns, fold(target.trim())))
                .or_default()
                .insert(fold(src.trim()));
        }
    }
    ensure!(
        names.values().all(|x| x.len() <= 1),
        "WOLF 数据库译名发生碰撞"
    );
    Ok(())
}
fn sync_identifiers(docs: &mut Docs, rows: &[(Value, String, String)]) -> Result<()> {
    let mut edits = BTreeMap::<(String, String), (Value, String, BTreeMap<String, String>)>::new();
    for (m, a, b) in rows {
        if a == b || m["identifier_translation_policy"] != "name_closed" {
            continue;
        }
        let ns = &m["identifier_namespace"];
        let file = docs
            .keys()
            .find(|f| f.to_lowercase() == format!("databases/{}", s(&ns[0]).to_lowercase()))
            .context("WOLF 标识数据库缺失")?
            .clone();
        let t = ns[1].as_u64().context("无效的命名空间")? as usize;
        let records = list(&docs[&file]["types"][t]["data"]);
        let targets = records
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                s(&r["name"]).trim().is_empty()
                    && fold(s(&r["data"][0]["value"]).trim()) == fold(b.trim())
            })
            .map(|(i, _)| i)
            .collect::<BTreeSet<_>>();
        ensure!(!targets.is_empty(), "WOLF 译名已不能解析");
        for edge in list(&m["identifier_references"]) {
            let idx = list(&edge["target_data_indexes"])
                .iter()
                .filter_map(Value::as_u64)
                .map(|i| i as usize)
                .collect::<BTreeSet<_>>();
            ensure!(idx == targets, "WOLF 目标记录集合变动");
            let f = s(&edge["file"]);
            let path = &edge["path"];
            let expected = edge["expected_original"].as_str().unwrap_or(a);
            let e = edits
                .entry((f.into(), path.to_string()))
                .or_insert_with(|| (path.clone(), expected.into(), BTreeMap::new()));
            ensure!(e.1 == expected, "WOLF 引用证明冲突");
            e.2.insert(a.clone(), b.clone());
        }
    }
    for ((file, _), (path, expected, mapping)) in edits {
        let keys = {
            let mut ks = mapping.keys().collect::<Vec<_>>();
            ks.sort_by_key(|k| std::cmp::Reverse(k.len()));
            ks.into_iter()
                .map(|s| regex::escape(s))
                .collect::<Vec<_>>()
                .join("|")
        };
        let re = regex::RegexBuilder::new(&keys)
            .case_insensitive(true)
            .build()?;
        let new = re.replace_all(&expected, |cap: &regex::Captures<'_>| {
            mapping
                .iter()
                .find(|(a, _)| fold(a) == fold(&cap[0]))
                .map(|(_, b)| b.as_str())
                .unwrap_or("")
                .to_owned()
        });
        ensure!(new != expected, "WOLF 引用未能证明原名");
        let dest = node_mut(docs.get_mut(&file).context("WOLF 引用文件缺失")?, &path)?;
        ensure!(
            *dest == expected || *dest == new.as_ref(),
            "WOLF 引用原值已变化"
        );
        *dest = new.to_string().into();
    }
    Ok(())
}
pub(crate) fn apply_extra(
    p: &Paths,
    modules: &Path,
    snapshot: &Path,
    mut changes: BTreeMap<PathBuf, Vec<u8>>,
) -> Result<()> {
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
                verify.is_file() && object(&f)? == object(&verify)?,
                "WOLF 写入校验不一致：{}",
                f.display()
            );
        }
    }

    let mut generated = vec![];
    walk(&stage, &mut generated)?;
    for f in generated {
        let target = data.join(f.strip_prefix(&stage)?);
        let bytes = fs::read(f)?;
        if !target.exists() || fs::read(&target)? != bytes {
            if let Some(other) = changes.get(&target) {
                ensure!(
                    *other == bytes,
                    "WOLF 物理写入位置冲突：{}",
                    target.display()
                );
            }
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
            let docs = docs(&snapshot)?;
            let mut analysis = flow::analyze(&docs)?;
            let resources = resources::discover(&data, &docs, &analysis.scenes)?;
            let lits = protected(
                &analysis
                    .entries
                    .values()
                    .flatten()
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            let mut total = 0;
            for (file, rows) in &mut analysis.entries {
                for (m, key) in rows.iter_mut().filter(|(m, _)| m["marker"] != "WOLFLogic") {
                    let linked: Vec<_> = lits
                        .iter()
                        .filter(|l| {
                            !l.is_empty()
                                && key.contains(l.as_str())
                                && !proven_literal_rename(m, key, l)
                        })
                        .collect();
                    if !linked.is_empty() {
                        m["protected_literals"] = json!(linked);
                    }
                }
                for (logic, dir) in [(false, "Binary"), (true, "Logic")] {
                    let group = rows
                        .iter()
                        .filter(|(m, _)| (m["marker"] == "WOLFLogic") == logic)
                        .cloned()
                        .collect::<Vec<_>>();
                    if group.is_empty() {
                        continue;
                    }
                    let target = scripts.join("WOLF").join(dir).join(format!("{file}.txt"));
                    fs::create_dir_all(target.parent().unwrap())?;
                    fs::write(target, encoded_script(&group)?)?;
                    total += group.len();
                }
            }
            for (file, rows) in resources {
                let target = scripts
                    .join("WOLF/Resources")
                    .join(format!("{file}.strings.txt"));
                fs::create_dir_all(target.parent().unwrap())?;
                fs::write(target, encoded_script(&rows)?)?;
                let copy = child(&snapshot.join("_resources"), &file)?;
                fs::create_dir_all(copy.parent().unwrap())?;
                fs::copy(child(&data, &file)?, copy)?;
                total += rows.len();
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
                let restore = (|| -> std::io::Result<()> {
                    if original.exists() {
                        fs::rename(&original, tmp.path().join("failed-export"))?;
                    }
                    if old.exists() {
                        fs::rename(&old, &original)?;
                    }
                    Ok(())
                })();
                if let Err(why) = restore {
                    let recovery = tmp.keep();
                    bail!(
                        "WOLF 导出失败：{err}；恢复失败：{why}，前态保存在 {}",
                        recovery.display()
                    );
                }
                return Err(err.into());
            }
            out.status("导出文本完成");
        }
        "import" => {
            let folder = tempfile::tempdir_in(&p.game)?;
            let stage = folder.path().join("json");
            scripts::copy_tree(&original, &stage)?;
            let mut docs = docs(&stage)?;
            let sources = scan_origin(p)?;
            let mut changes = BTreeMap::<String, Vec<Change>>::new();
            let mut ids = vec![];
            let lits = protected(&sources.values().flatten().cloned().collect::<Vec<_>>());
            let present = scripts::files(&p.scripts)?
                .into_iter()
                .map(|f| rel(&f, &p.scripts))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .filter(|s| s.to_lowercase().starts_with("wolf/"))
                .collect::<BTreeSet<_>>();
            ensure!(
                present == sources.keys().cloned().collect(),
                "WOLF 脚本集合改变"
            );
            for (name, before) in sources {
                let after = source_rows(&read(&child(&p.scripts, &name)?)?)?;
                ensure!(before.len() == after.len(), "WOLF 脚本条数变化");
                for ((m, a), (n, b)) in before.into_iter().zip(after) {
                    ensure!(m == n, "WOLF 元数据改变");
                    validate_text(&m, &a, &b, &lits)?;
                    let src = transport::decode(&a, &m)?;
                    let dst = transport::decode(&b, &m)?;
                    if m["identifier_namespace"].is_array() {
                        ids.push((m.clone(), src.clone(), dst.clone()));
                    }
                    if m["kind"] == "json" {
                        let node = node_mut(
                            docs.get_mut(s(&m["file"])).context("WOLF 文件缺失")?,
                            &m["path"],
                        )?;
                        ensure!(*node == src, "WOLF 位置与原文不一致");
                        *node = dst.into();
                    } else {
                        ensure!(matches!(s(&m["kind"]), "txt" | "csv"), "未知 WOLF 源类型");
                        changes
                            .entry(s(&m["file"]).to_owned())
                            .or_default()
                            .push(Change {
                                meta: m,
                                source: src,
                                target: dst,
                            });
                    }
                }
            }
            validate_ids(&ids)?;
            sync_identifiers(&mut docs, &ids)?;
            let file = state.join("manifest.json");
            let mut manifest = object(&file)?;
            font_files::verify_managed(p, &manifest["font_revision"])?;
            if let Some(game) = docs.get_mut("game/Game.json") {
                font_files::overlay(game, &manifest)?;
            }
            let mut extra = BTreeMap::new();
            for (rel, edits) in changes {
                let live = child(&data, &rel)?;
                let archived = child(&original.join("_resources"), &rel)?;
                let existing = fs::read(&live)?;
                let base = if archived.is_file() {
                    archived.clone()
                } else {
                    live.clone()
                };
                let bytes = resources::changed(&base, &edits)?;
                if archived.is_file() {
                    ensure!(
                        existing == fs::read(&archived)?
                            || existing == bytes
                            || manifest["resource_import_hashes"][&rel] == hash_bytes(&existing),
                        "WOLF 外部资源在导出后已被其他程序更改：{rel}"
                    );
                } else {
                    extra.insert(archived, existing);
                }
                manifest["resource_import_hashes"][&rel] = hash_bytes(&bytes).into();
                extra.insert(live, bytes);
            }
            for (rel, doc) in docs {
                save(&child(&stage, &rel)?, &doc)?;
            }
            if manifest.is_object() {
                extra.insert(file, serde_json::to_vec_pretty(&manifest)?);
            }
            apply_extra(p, modules, &stage, extra)?;
            out.status("导入文本完成");
        }
        _ => bail!("该 WOLF 工程不支持此操作"),
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(all(test, windows))]
mod wire_test;
