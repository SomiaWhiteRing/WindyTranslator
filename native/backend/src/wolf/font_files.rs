//! Select and audit actual font files; never claim coverage from Windows family registration alone.
use super::*;
use freetype::Library;
use std::collections::BTreeSet;
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub family: String,
    pub kind: &'static str,
    pub files: Vec<PathBuf>,
}
fn slots(data: &Value) -> [String; 4] {
    [
        s(&data["MainFont"]).into(),
        s(&data["SubFonts"][0]).into(),
        s(&data["SubFonts"][1]).into(),
        s(&data["SubFonts"][2]).into(),
    ]
}
pub(crate) fn overlay(game: &mut Value, m: &Value) -> Result<()> {
    let mut families = slots(game);
    if let Some(v) = m["font_revision"].get("applied_slots") {
        let arr = v
            .as_array()
            .filter(|v| v.len() == 4)
            .context("WOLF 已应用字体槽数据无效")?;
        for (i, slot) in arr.iter().enumerate() {
            families[i] = slot
                .as_str()
                .or_else(|| slot["family"].as_str())
                .context("WOLF 已应用字体槽不是字体名")?
                .to_owned();
        }
    } else if let Some(legacy) = m["font"]["family"].as_str() {
        families[0] = legacy.to_owned()
    } else {
        return Ok(());
    }
    ensure!(!families[0].trim().is_empty(), "WOLF 主字体为空");
    game["MainFont"] = families[0].clone().into();
    game["SubFonts"] = json!(families[1..]);
    Ok(())
}
fn files(dir: &Path, recursive: bool) -> Result<Vec<PathBuf>> {
    let mut v = vec![];
    if !dir.is_dir() {
        return Ok(v);
    }
    for e in fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() && recursive {
            v.extend(files(&e.path(), true)?);
        } else if t.is_file()
            && e.path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "otf" | "ttf" | "ttc" | "otc"
                    )
                })
        {
            v.push(e.path())
        }
    }
    v.sort();
    Ok(v)
}
// FreeType's narrow filename API cannot reliably open Unicode paths on Windows.
// Keep the fast path for the system font directory, and share one buffer across
// every face of a collection when opening a non-ASCII filename.
pub(super) fn faces(lib: &Library, f: &Path) -> Vec<(String, freetype::Face)> {
    let bytes = if cfg!(windows) && !f.as_os_str().is_ascii() {
        let Ok(data) = fs::read(f) else { return vec![] };
        Some(std::rc::Rc::new(data))
    } else {
        None
    };
    let open = |index| match &bytes {
        Some(data) => lib.new_memory_face(data.clone(), index),
        None => lib.new_face(f, index),
    };
    let Ok(first) = open(0) else {
        return vec![];
    };
    let rest = (1..first.num_faces()).filter_map(|i| open(i as isize).ok());
    std::iter::once(first)
        .chain(rest)
        .filter_map(|face| Some((face.family_name()?, face)))
        .collect()
}
pub(crate) fn discover(
    p: &Paths,
    modules: &Path,
    installed: &BTreeSet<String>,
) -> Result<Vec<Candidate>> {
    let lib = Library::init()?;
    let mut choices = BTreeMap::new();
    let mut game = files(&p.game, false)?;
    game.extend(files(&p.game.join("Data"), false)?);
    let mut sys = vec![];
    if let Some(w) = std::env::var_os("WINDIR") {
        sys.extend(files(&PathBuf::from(w).join("Fonts"), false)?);
    }
    if let Some(w) = std::env::var_os("LOCALAPPDATA") {
        sys.extend(files(
            &PathBuf::from(w).join("Microsoft/Windows/Fonts"),
            false,
        )?);
    }
    for (rank, kind, paths) in [
        (0, "module", files(&modules.join("WOLF"), true)?),
        (1, "game", game),
        (2, "system", sys),
    ] {
        for f in paths {
            for (family, _) in faces(&lib, &f) {
                let k = (rank, fold(&family));
                let entry = choices.entry(k).or_insert(Candidate {
                    family,
                    kind,
                    files: vec![],
                });
                if !entry.files.contains(&f) {
                    entry.files.push(f.clone());
                }
            }
        }
    }
    for f in installed {
        if !choices.values().any(|c| fold(&c.family) == fold(f)) {
            choices.insert(
                (3, fold(f)),
                Candidate {
                    family: f.clone(),
                    kind: "installed",
                    files: vec![],
                },
            );
        }
    }
    let mut seen = BTreeSet::new();
    Ok(choices
        .into_values()
        .filter(|c| seen.insert(fold(&c.family)))
        .collect())
}
pub(crate) fn coverage(candidate: &Candidate, required: &BTreeSet<char>) -> Result<BTreeSet<char>> {
    ensure!(!candidate.files.is_empty(), "无法定位字体文件");
    let mut missing = required.clone();
    let lib = Library::init()?;
    let mut checked = false;
    for f in &candidate.files {
        for (family, face) in faces(&lib, f) {
            if fold(&family) != fold(&candidate.family) {
                continue;
            }
            checked = true;
            missing.retain(|c| face.get_char_index(*c as usize).is_none());
        }
    }
    ensure!(checked, "字体文件不再提供所选字族");
    Ok(missing)
}
pub(crate) fn required(p: &Paths, sample: &str) -> (BTreeSet<char>, bool) {
    let mut chars = BTreeSet::new();
    let mut translated = false;
    if let Ok(rows) = scan_origin(p) {
        for (f, before) in rows {
            let Ok(raw) = child(&p.scripts, &f).and_then(|f| read(&f)) else {
                continue;
            };
            let Ok(after) = source_rows(&raw) else {
                continue;
            };
            for ((m, a), (n, b)) in before.into_iter().zip(after) {
                if m["marker"] == "WOLFLogic" || n != m {
                    continue;
                }
                translated |= a != b;
                if let Ok(text) = transport::decode(&b, &m) {
                    let mut pos = 0;
                    for (i, t) in api::tokens(&text) {
                        chars.extend(text[pos..i].chars().filter(|v| resources::asian(*v)));
                        pos = i + t.len()
                    }
                    chars.extend(text[pos..].chars().filter(|v| resources::asian(*v)));
                }
            }
        }
    }
    if !translated {
        chars = sample.chars().filter(|c| resources::asian(*c)).collect()
    }
    (chars, translated)
}
/// Prepare copies and manifest as members of the same verified patch as Game.dat.
pub(crate) fn copy_plan(
    p: &Paths,
    m: &Value,
    choices: &[Option<&Candidate>; 4],
    families: &[String; 4],
    ack: &BTreeSet<String>,
) -> Result<(BTreeMap<PathBuf, Vec<u8>>, Value)> {
    let mut files = BTreeMap::new();
    let mut managed = BTreeMap::new();
    let mut selected = vec![];
    let previous = list(&m["font_revision"]["copied_files"]);
    for (i, c) in choices.iter().enumerate() {
        let mut processed = vec![];
        let kind = c.map(|c| c.kind).unwrap_or("current");
        ensure!(
            kind != "installed"
                || m["font_revision"]["original_slots"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|v| v == &families[i])),
            "WOLF 无法定位要复制的系统字体"
        );
        if let Some(c) = c.filter(|c| matches!(c.kind, "module" | "system")) {
            ensure!(
                c.kind != "system" || ack.contains(&c.family),
                "复制系统字体前必须确认字体授权"
            );
            let _ = coverage(c, &BTreeSet::new())?;
            for f in &c.files {
                let name = f
                    .file_name()
                    .and_then(|v| v.to_str())
                    .context("字体文件名无效")?;
                let dest = p.game.join(name);
                let bytes = fs::read(f)?;
                let digest = hash_bytes(&bytes);
                let owned = !dest.exists()
                    || previous
                        .iter()
                        .any(|v| v["filename"] == name && v["owned"] == true);
                if dest.exists() {
                    let old = hash_bytes(&fs::read(&dest)?);
                    ensure!(
                        old == digest
                            || previous.iter().any(|v| v["filename"] == name
                                && v["owned"] == true
                                && v["sha256"] == old),
                        "同名非托管字体不能覆盖：{name}"
                    );
                }
                if let Some(v) = files.get(&dest) {
                    ensure!(v == &bytes, "所选字体文件同名冲突");
                }
                files.insert(dest, bytes);
                let info = json!({"filename":name,"sha256":digest,"owned":owned});
                managed.insert(name.to_owned(), info.clone());
                processed.push(info);
            }
        }
        if c.is_none() {
            if let Some(old) = m["font_revision"]["selected_slots"]
                .get(i)
                .filter(|v| v["family"] == families[i])
            {
                selected.push(old.clone());
                continue;
            }
        }
        selected.push(json!({"family":families[i],"source":kind,"files":processed}));
    }
    // Never adopt or delete an unrelated file. Non-selected managed files remain recorded
    // until safely retired after the transaction.
    for v in previous {
        if let Some(n) = v["filename"].as_str() {
            managed.entry(n.to_owned()).or_insert_with(|| v.clone());
        }
    }
    let revision = json!({"selected_slots":selected,"applied_slots":selected,"copied_files":managed.into_values().collect::<Vec<_>>(),"system_font_copy_ack":ack});
    Ok((files, revision))
}
pub(crate) fn retire(p: &Paths, manifest: &mut Value, manifest_file: &Path) -> Result<()> {
    let revision = manifest["font_revision"].clone();
    let active = list(&revision["applied_slots"])
        .iter()
        .map(|v| {
            fold(
                v.as_str()
                    .or_else(|| v["family"].as_str())
                    .unwrap_or_default(),
            )
        })
        .collect::<BTreeSet<_>>();
    let active_files = list(&revision["applied_slots"])
        .iter()
        .flat_map(|v| list(&v["files"]))
        .filter_map(|v| v["filename"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    let library = Library::init()?;
    let temp = tempfile::tempdir_in(&p.game)?;
    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    let mut keep = vec![];
    let attempt = (|| -> Result<()> {
        for row in list(&revision["copied_files"]) {
            let Some(name) = row["filename"].as_str() else {
                keep.push(row.clone());
                continue;
            };
            let file = p.game.join(name);
            if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name)
                || active_files.contains(name)
                || row["owned"] != true
                || !file.is_file()
                || row["sha256"] != hash_bytes(&fs::read(&file)?)
                || faces(&library, &file)
                    .iter()
                    .any(|(f, _)| active.contains(&fold(f)))
            {
                keep.push(row.clone());
                continue;
            }
            let parked = temp.path().join(name);
            fs::rename(&file, &parked)?;
            moved.push((parked, file));
        }
        if !moved.is_empty() {
            manifest["font_revision"]["copied_files"] = json!(keep);
            save(manifest_file, manifest)?;
        }
        Ok(())
    })();
    if let Err(err) = attempt {
        for (from, to) in moved.into_iter().rev() {
            if let Err(e) = fs::rename(&from, &to) {
                let backup = temp.keep();
                bail!("WOLF 字体恢复失败 {e}，已保留 {}", backup.display());
            }
        }
        return Err(err);
    }
    Ok(())
}
pub(crate) fn verify_managed(p: &Paths, revision: &Value) -> Result<()> {
    let active = list(&revision["applied_slots"])
        .iter()
        .filter(|v| matches!(v["source"].as_str(), Some("module" | "system")))
        .flat_map(|v| list(&v["files"]));
    for item in active {
        let name = item["filename"].as_str().context("托管字体缺少文件名")?;
        ensure!(
            Path::new(name).file_name().and_then(|v| v.to_str()) == Some(name),
            "字体文件位置无效"
        );
        let bytes =
            fs::read(p.game.join(name)).with_context(|| format!("托管字体文件缺失：{name}"))?;
        ensure!(
            item["sha256"] == hash_bytes(&bytes),
            "托管字体文件不符：{name}"
        );
    }
    Ok(())
}
