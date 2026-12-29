//! Optional RM fields are identified by their native (file, anchor, marker),
//! never by the text of a dialogue or by a translated display name.
use super::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::{fs, sync::LazyLock};

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(".txt"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
fn category(name: &str) -> Option<(&'static str, &'static str)> {
    let n = name.replace('\\', "/").to_ascii_lowercase();
    Some(match n.as_str() {
        "title.txt" => ("game_title", "GameTitle"),
        "database/maptree.txt" => ("map_names", "Name"),
        "database/switches.txt" => ("switch_names", ""),
        "database/variables.txt" => ("variable_names", ""),
        "database/troops.txt" => ("troop_names", "TroopName"),
        _ if numbered(&n, "map") => ("map_event_names", "EventName"),
        _ if numbered(&n, "database/commons/common") => ("common_event_names", "CommonEventName"),
        _ => return None,
    })
}
fn matches_tag(expected: &str, actual: &str) -> bool {
    if expected.is_empty() {
        !actual.is_empty() && actual.bytes().all(|b| b.is_ascii_digit())
    } else {
        expected == actual
    }
}
struct Index<'a> {
    headers: HashMap<&'a str, usize>,
    fields: Vec<(&'a str, &'a str, usize)>,
}
fn line_at<'a>(lines: &[&'a str], i: usize) -> &'a str {
    lines
        .get(i)
        .copied()
        .unwrap_or("")
        .trim_end_matches(['\r', '\n'])
}
fn scan<'a>(lines: &[&'a str], tag: &str) -> Result<Index<'a>> {
    static HEADER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\*+(?:Event|Entry|Troop)[0-9]+\*+").unwrap());
    let mut anchor = "";
    let mut res = Index {
        headers: HashMap::new(),
        fields: vec![],
    };
    let mut i = 0;
    while i < lines.len() {
        let line = line_at(lines, i);
        if let Some(m) = HEADER.find(line) {
            anchor = m.as_str();
            res.headers.insert(anchor, i);
        } else if let Some(header) = line.strip_prefix("#PictureText# ") {
            let n = header
                .split_once(' ')
                .context("无效的图片文字头")?
                .0
                .parse::<usize>()?;
            i = i
                .checked_add(n)
                .and_then(|n| n.checked_add(1))
                .context("无效的图片文字行数")?;
            ensure!(
                i < lines.len() && line_at(lines, i) == "##",
                "图片文字块不完整"
            );
        } else if matches!(
            line,
            "#Message#" | "#Choice#" | "#ScrollText#" | "#StringPicture#"
        ) {
            i += 1;
            while i < lines.len() && line_at(lines, i) != "##" {
                i += 1
            }
        } else if let Some((marker, _)) = line
            .strip_prefix('#')
            .and_then(|s| s.split_once('#'))
            .filter(|(m, _)| !m.is_empty())
        {
            if matches_tag(tag, marker) {
                res.fields.push((anchor, marker, i));
            }
            // A normal field's value may itself resemble a header.
            i += usize::from(i + 1 < lines.len());
        }
        i += 1;
    }
    Ok(res)
}
fn merge(src: &str, records: &Value, tag: &str) -> Result<String> {
    let body = src.strip_prefix('\u{feff}').unwrap_or(src);
    let lines: Vec<_> = body.split_inclusive('\n').collect();
    let nl = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let index = scan(&lines, tag)?;
    let mut present = index
        .fields
        .iter()
        .map(|&(a, t, i)| ((a, t), i))
        .collect::<HashMap<_, _>>();
    let mut insert: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut new_headers = HashSet::new();
    let mut replaced = BTreeMap::new();
    for r in list(records) {
        let (a, header, marker, v) = (s(&r[0]), s(&r[1]), s(&r[2]), s(&r[3]));
        ensure!(
            matches_tag(tag, marker) && !v.trim().is_empty() && !v.contains(['\r', '\n']),
            "补充字段格式无效"
        );
        if let Some(i) = present.insert((a, marker), usize::MAX) {
            if i != usize::MAX && line_at(&lines, i + 1).trim().is_empty() {
                if let Some(old) = lines.get(i + 1) {
                    let ending = &old[line_at(&lines, i + 1).len()..];
                    replaced.insert(i + 1, format!("{v}{ending}"));
                } else {
                    insert
                        .entry(lines.len())
                        .or_default()
                        .push(format!("{v}{nl}"));
                }
            }
            continue;
        }
        let at = if a.is_empty() {
            0
        } else {
            index.headers.get(a).map(|i| i + 1).unwrap_or(lines.len())
        };
        let buf = insert.entry(at).or_default();
        if !a.is_empty() && !index.headers.contains_key(a) && new_headers.insert(a) {
            ensure!(
                header.starts_with(a) && !header.contains(['\r', '\n']),
                "补充字段锚点无效"
            );
            buf.push(format!("{header}{nl}"));
        }
        buf.push(format!("#{marker}#{nl}{v}{nl}{nl}"));
    }
    let mut result = src[..src.len() - body.len()].to_string();
    for i in 0..=lines.len() {
        if let Some(rows) = insert.get(&i) {
            if i != 0 && !result.ends_with('\n') {
                result.push_str(nl);
            }
            for row in rows {
                result.push_str(row);
            }
        }
        if let Some(old) = lines.get(i) {
            result.push_str(replaced.get(&i).map(String::as_str).unwrap_or(old));
        }
    }
    Ok(result)
}

pub(super) fn identity(p: &Paths) -> Result<Value> {
    let m = fs::metadata(p.game.join("StringScripts_Origin"))?;
    let born = m
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string());
    #[cfg(unix)]
    let generation = {
        use std::os::unix::fs::MetadataExt;
        json!([m.dev(), m.ino(), born])
    };
    #[cfg(windows)]
    let generation = {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        };
        let dir = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(p.game.join("StringScripts_Origin"))?;
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: the handle remains live and the output buffer has the required size.
        if unsafe { GetFileInformationByHandle(dir.as_raw_handle().cast(), info.as_mut_ptr()) } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        // NTFS may tunnel a previous creation timestamp across a fast replace.
        json!([
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            born
        ])
    };
    #[cfg(not(any(unix, windows)))]
    let generation = json!(born.context("无法确认原脚本目录的创建身份")?);
    Ok(json!([p.key, generation]))
}
pub(super) fn current(p: &Paths) -> Result<Value> {
    if p.engine != Engine::Rm || !p.game.join("StringScripts_Origin").is_dir() {
        return Ok(json!({}));
    }
    let cached = object(&p.work.join("extraction_inventory.json"))?;
    Ok(if cached["origin"] == identity(p)? {
        cached
    } else {
        json!({})
    })
}
fn collect(inv: &mut Value, name: &str, text: &str) -> Result<()> {
    // The combined Rewriter JSON uses Windows separators even on other hosts.
    // Match scripts::create's native relative keys; never create a literal '\\' file.
    let normalized = name.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
    let name = normalized.as_str();
    let Some((kind, tag)) = category(name) else {
        return Ok(());
    };
    let lines: Vec<_> = text
        .trim_start_matches('\u{feff}')
        .split_inclusive('\n')
        .collect();
    let index = scan(&lines, tag)?;
    for &(anchor, marker, i) in &index.fields {
        let value = line_at(&lines, i + 1).trim();
        if value.is_empty() {
            continue;
        }
        if kind == "map_names" {
            if let Ok(id) = anchor
                .trim_matches('*')
                .trim_start_matches("Entry")
                .parse::<u32>()
            {
                inv["maps"][format!("map{id:04}.txt")] = value.into();
            }
        }
        let items = &mut inv["missing"][kind][name];
        if !items.is_array() {
            *items = json!([])
        }
        let header = index
            .headers
            .get(anchor)
            .map(|&i| line_at(&lines, i))
            .unwrap_or("");
        items
            .as_array_mut()
            .unwrap()
            .push(json!([anchor, header, marker, value]));
    }
    Ok(())
}
pub(super) fn subtract_existing(inv: &mut Value, root: &Path) -> Result<()> {
    for files in inv["missing"]
        .as_object_mut()
        .context("无效的补充清单")?
        .values_mut()
    {
        let docs = files.as_object_mut().context("无效的补充文件")?;
        for (name, records) in &mut *docs {
            let file = child(root, name)?;
            if !file.is_file() {
                continue;
            }
            let raw = read(&file)?;
            let lines = raw.split_inclusive('\n').collect::<Vec<_>>();
            let tag = category(name).context("未知的可选字段文件")?.1;
            let present = scan(&lines, tag)?
                .fields
                .into_iter()
                .filter(|(_, _, i)| !line_at(&lines, i + 1).trim().is_empty())
                .map(|(a, m, _)| (a, m))
                .collect::<HashSet<_>>();
            records
                .as_array_mut()
                .context("无效的补充条目")?
                .retain(|r| !present.contains(&(s(&r[0]), s(&r[2]))));
        }
        docs.retain(|_, r| !list(r).is_empty());
    }
    inv["missing"]
        .as_object_mut()
        .unwrap()
        .retain(|_, v| map(v).next().is_some());
    Ok(())
}
fn full_export(p: &Paths, modules: &Path, code: &str) -> Result<Value> {
    let temp = tempfile::tempdir_in(&p.game)?;
    engine::lcf_copy(&p.game, temp.path())?;
    let args = engine::export_args(
        code,
        &json!({"map_names":true,"map_event_names":true,"switch_names":true,"variable_names":true,"common_event_names":true,"troop_names":true}),
    );
    engine::run_rewriter(
        &modules.join("RPGRewriter/RPGRewriter.exe"),
        temp.path(),
        &args,
        false,
    )?;
    let stage = temp.path().join("StringScripts");
    let mut inv = json!({"maps":{},"missing":{}});
    for file in scripts::files(&stage)? {
        let name = file
            .strip_prefix(&stage)?
            .to_str()
            .context("无效的脚本名")?;
        if category(name).is_some() {
            collect(&mut inv, name, &read(&file)?)?;
        }
    }
    Ok(inv)
}
pub(super) fn inventory(p: &Paths, modules: &Path, dir: &Path, code: &str) -> Result<Value> {
    if !dir.is_dir() {
        return full_export(p, modules, code);
    }
    // Depending on the host, Rewriter emits inline texts and/or physical
    // files for -inventoryscripts. An empty JSON is not proof of no fields.
    let mut inv = json!({"maps":{},"missing":{}});
    let mut seen = HashSet::new();
    for f in scripts::files(dir)? {
        let name = f.strip_prefix(dir)?.to_str().context("无效的原始脚本名")?;
        if category(name).is_some() {
            collect(&mut inv, name, &read(&f)?)?;
            seen.insert(name.replace('\\', "/").to_ascii_lowercase());
        }
    }
    let manifest = dir.join("inventory.json");
    if !manifest.is_file() && seen.is_empty() {
        return full_export(p, modules, code);
    }
    for (name, text) in map(&object(&manifest)?) {
        if !seen.contains(&name.replace('\\', "/").to_ascii_lowercase()) {
            collect(&mut inv, name, text.as_str().context("无效的原始脚本清单")?)?;
        }
    }
    Ok(inv)
}
pub fn refresh(p: &Paths, modules: &Path, code: &str) -> Result<()> {
    let origin = p.game.join("StringScripts_Origin");
    if p.engine != Engine::Rm || !p.source.is_file() || !origin.is_dir() {
        return Ok(());
    }
    let _lock = p.lock()?;
    let path = p.work.join("extraction_inventory.json");
    let id = identity(p)?;
    if object(&path)?["origin"] == id {
        return Ok(());
    }
    let snapshot = crate::legacy_picture::runtime::lcf_identity(p)?;
    let enc = if code == "auto" || code.is_empty() {
        engine::detect_encoding(p, modules)?
    } else {
        code.to_owned()
    };
    let mut inv = full_export(p, modules, &enc)?;
    if let Some(title) = engine::ini_value(
        &engine::ini(&p.game.join("RPG_RT.ini"), &enc)?,
        "RPG_RT",
        "GameTitle",
    ) {
        collect(&mut inv, "title.txt", &format!("#GameTitle#\n{title}\n"))?;
    }
    subtract_existing(&mut inv, &origin)?;
    ensure!(
        identity(p)? == id && crate::legacy_picture::runtime::lcf_identity(p)? == snapshot,
        "工程在补充提取期间已改变，未写入清单"
    );
    inv["origin"] = id;
    save(&path, &inv)
}
// Old catalogs predate the binding. Verify the original entries before the
// first write, rather than pairing an arbitrary Works/<same-name> with a game.
fn verify_unbound(p: &Paths, source: &Value) -> Result<()> {
    let origin = p.game.join("StringScripts_Origin");
    let mut expected = HashSet::new();
    for doc in scripts::files(&origin)? {
        let name = doc
            .strip_prefix(&origin)?
            .to_str()
            .context("无效的原始脚本名")?;
        // Match the normal catalog's intentional non-text exclusions.
        if name
            .replace('\\', "/")
            .to_ascii_lowercase()
            .starts_with("wolf/logic/")
        {
            continue;
        }
        let raw = read(&doc)?;
        for b in scripts::parse_mode(&raw, false, true)? {
            if let Some(record) = b.rm {
                for (k, _) in record.source_rows()? { expected.insert((name.to_owned(), k)); }
            } else if b.picture.is_none() {
                expected.insert((name.to_owned(), b.key));
            }
        }
    }
    let mut actual = HashSet::new();
    for (name, rows) in map(source) {
        ensure!(rows.is_object(), "未翻译 JSON 中的文件条目不完整");
        for (key, row) in map(rows) {
            if row["original_marker"] == "PictureText"
                && row["picture_id"].as_str().is_some_and(|id| !id.is_empty())
            {
                continue;
            }
            actual.insert((name.clone(), key.clone()));
        }
    }
    // Subset checks allow unrelated stale entries in Works/<same-name>.
    // Compare in both directions; do not alter legitimate picture/catalog
    // metadata or delete the offending rows on a mismatch.
    ensure!(
        expected == actual,
        "当前未翻译 JSON 与此工程的原始脚本不一致，请核对作品后重新制作 JSON。"
    );
    Ok(())
}

pub fn apply(p: &Paths, kinds: &[String], expected: &Value) -> Result<()> {
    let _lock = p.lock()?;
    let path = p.work.join("extraction_inventory.json");
    let mut inv = object(&path)?;
    let id = identity(p)?;
    ensure!(
        inv["origin"] == id && *expected == id,
        "提取清单与游戏或原始脚本身份不匹配，请重新打开工程"
    );
    let mut source = object(&p.source)?;
    let mut changes: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    if kinds.is_empty() || !kinds.iter().any(|k| inv["missing"].get(k).is_some()) {
        return Ok(());
    }
    let mut settings = object(&p.settings())?;
    if settings["supplement_catalog_origin"].is_null() {
        verify_unbound(p, &source)?;
        settings["supplement_catalog_origin"] = id.clone();
        changes.insert(p.settings(), serde_json::to_vec_pretty(&settings)?);
    } else {
        ensure!(
            settings["supplement_catalog_origin"] == id,
            "未翻译 JSON 属于另一个原始脚本版本，请核对工程后重新制作 JSON。"
        );
    }
    for kind in kinds {
        for (name, records) in map(&inv["missing"][kind]) {
            let (actual, tag) = category(name).context("未知的可选字段文件")?;
            ensure!(actual == kind, "补充提取类型不符");
            let origin = child(&p.game.join("StringScripts_Origin"), name)?;
            let live = child(&p.scripts, name)?;
            let original = if origin.is_file() {
                fs::read_to_string(&origin)?
            } else {
                String::new()
            };
            let active = if live.is_file() {
                fs::read_to_string(&live)?
            } else {
                original.clone()
            };
            changes.insert(origin, merge(&original, records, tag)?.into_bytes());
            changes.insert(live, merge(&active, records, tag)?.into_bytes());
            for r in list(records) {
                let text = s(&r[3]);
                if source[name].get(text).is_none() {
                    source[name][text] = json!({"text_to_translate":scripts::katakana(text),"original_marker":r[2],"speaker_id":"SYSTEM"});
                }
            }
        }
        if let Some(o) = inv["missing"].as_object_mut() {
            o.remove(kind);
        }
    }
    ensure!(id == identity(p)?, "工程已改变，取消补充写入");
    changes.insert(path, serde_json::to_vec_pretty(&inv)?);
    changes.insert(p.source.clone(), serde_json::to_vec_pretty(&source)?);
    commit(changes)
}

#[cfg(test)]
mod optional_fields_tests {
    use super::*;
    #[test]
    fn only_numbered_files_and_real_syntactic_fields() {
        let raw = "***Event1*** native ~\r\n#EventName#\r\n旧名\r\n\r\n#Message#\n***Event99***\n#EventName#\n偽\n##\n#Choice#\n#EventName#\n偽\n##\n#ScrollText#\n#EventName#\n偽\n##\n#StringPicture#\n#EventName#\n偽\n##\n#PictureText# 3 test\n##\n#EventName#\n偽\n##\n***Event2*** restored\n#EventName#\n\n";
        let full = raw.replace("#EventName#\n\n", "#EventName#\n新名\n");
        let mut inv = json!({"maps":{},"missing":{}});
        for n in [
            "map_notes.txt",
            "map.txt",
            "sub/map0001.txt",
            "map01.txt.old",
            "Database/Commons/Common_notes.txt",
        ] {
            collect(&mut inv, n, &full).unwrap();
        }
        assert_eq!(inv["missing"], json!({}));
        collect(&mut inv, "map0001.txt", &full).unwrap();
        let rows = &inv["missing"]["map_event_names"]["map0001.txt"];
        assert_eq!(list(rows).len(), 2);
        let fixed = merge(raw, rows, "EventName").unwrap();
        assert_eq!(fixed, full);
        assert_eq!(merge(&fixed, rows, "EventName").unwrap(), fixed);
    }
}
