//! Upgrade text-only RM projects without replacing edited scripts or translated JSON.
use super::*;
use regex::Regex;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    sync::LazyLock,
};

impl Session {
    pub(crate) fn upgrade_pictures(&mut self) -> Result<()> {
        let p = self.paths()?;
        let record = &self.settings["game_paths"][&p.key];
        let origin = p.game.join("StringScripts_Origin");
        if !record["source_encoding"].is_string()
            || record["picture_text_scan_schema"].as_i64()
                == Some(crate::legacy_picture::runtime::SCHEMA)
            || record["picture_catalog_pending"] == true
            || !origin.is_dir()
            || [&p.work, &origin, &p.scripts]
                .iter()
                .any(|d| d.join("PictureText").exists())
        {
            return Ok(());
        }
        let translated = fs::read_dir(p.work.join("translated"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|f| {
                f.path()
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            });
        let catalog = p.source.is_file() || translated;
        if !(catalog || p.work.join("extraction_inventory.json").is_file())
            || scripts::files(&origin)?.is_empty()
        {
            return Ok(());
        }
        self.out.push(json!({"event":"working","busy":true}));
        self.out.status("正在首次识别工程中的图片文字…");
        let result = upgrade(p, &self.modules, &self.cfg, &origin, catalog, &self.out);
        self.out.push(json!({"event":"working","busy":false}));
        match result {
            Ok((settings, count)) => {
                self.settings = settings;
                let msg = format!("图片文字识别完成，共{count}个文字区域。");
                self.out.status(&msg);
                self.out.log(&msg);
            }
            Err(err) => {
                // A failed scan must not prevent access to the existing text project.
                self.out.log(&format!("首次识别图片文字失败：{err:#}"));
                self.out.status("就绪");
            }
        }
        Ok(())
    }
}

fn upgrade(
    p: &Paths,
    modules: &Path,
    cfg: &Value,
    origin: &Path,
    catalog: bool,
    out: &Events,
) -> Result<(Value, usize)> {
    let _lock = p.lock()?;
    let mut settings = object(&p.settings())?;
    let record = &mut settings["game_paths"][&p.key];
    let cache = p.work.join("PictureText");
    ensure!(
        !cache.exists()
            && !origin.join("PictureText").exists()
            && !p.scripts.join("PictureText").exists()
            && record["picture_text_scan_schema"].as_i64()
                != Some(crate::legacy_picture::runtime::SCHEMA)
            && record["picture_catalog_pending"] != true,
        "工程图片数据已变化"
    );
    let temp = tempfile::tempdir_in(&p.work)?;
    let staged = temp.path().join("PictureText");
    let scan = Paths {
        pictures: staged.join(p.pictures.file_name().unwrap()),
        ..p.clone()
    };
    let package = temp.path().join("package");
    let code = match s(&record["source_encoding"]) {
        "" | "auto" => engine::detect_encoding(p, modules)?,
        v => v.to_owned(),
    };
    let japanese = crate::legacy_picture::runtime::japanese_source(
        cfg["translate_config"]["source_language"]
            .as_str()
            .unwrap_or("日语"),
    );
    let frames = crate::legacy_picture::runtime::actual_frame_usages(p, modules, &code)?;
    let (inventory, picture_snapshot) = crate::legacy_picture::runtime::prepare(
        &scan, modules, &package, &code, japanese, frames, out,
    )?;
    save(&scan.pictures.join("inventory.json"), &inventory)?;
    out.running()?;
    out.status("正在更新工程…");
    let layout = object(&package.join("layout.json"))?;
    let count = map(&layout["assets"]).count();
    let mut changes = BTreeMap::new();
    if package.is_dir() {
        let game = tempfile::tempdir_in(&p.game)?;
        let stage = game.path();
        let code = match s(&record["source_encoding"]) {
            "" | "auto" => engine::detect_encoding(p, modules)?,
            v => v.to_owned(),
        };
        let fresh = stage.join("StringScripts");
        fs::create_dir(&fresh)?;
        if count > 0 {
            engine::lcf_copy(&p.game, stage)?;
            let index = package.join("blocks.json");
            let mut args = engine::export_args(&code, &cfg["pro_mode_settings"]["export_scope"]);
            args.extend([
                "-pictureblocks",
                index.to_str().context("图片索引路径无效")?,
            ]);
            engine::run_rewriter(
                &modules.join("RPGRewriter/RPGRewriter.exe"),
                stage,
                &args,
                false,
            )?;
            ensure!(
                scripts::files(&fresh)?
                    .iter()
                    .any(|f| read(f).is_ok_and(|s| s.contains("#PictureText# "))),
                "RPGRewriter 未生成图片文字块"
            );
        }
        let live_empty = !p.scripts.is_dir() || scripts::files(&p.scripts)?.is_empty();
        if live_empty {
            for file in scripts::files(origin)? {
                changes.insert(p.scripts.join(file.strip_prefix(origin)?), fs::read(file)?);
            }
        }
        for target in [origin, p.scripts.as_path()] {
            for name in ["layout.json", "blocks.json", "pending.json"] {
                changes.insert(
                    target.join("PictureText").join(name),
                    fs::read(package.join(name))?,
                );
            }
        }
        let mut affected = BTreeMap::new();
        for script in scripts::files(&fresh)? {
            let exported = read(&script)?;
            if !exported.contains("#PictureText# ") {
                continue;
            }
            let rel = script.strip_prefix(&fresh)?;
            let reference = sections(&exported)?;
            for target in [origin, p.scripts.as_path()] {
                let src = if live_empty { origin } else { target };
                let old = src.join(rel);
                let original = if old.exists() {
                    fs::read_to_string(old)?
                } else {
                    String::new()
                };
                let merged = insert_blocks(&original, &reference)?;
                if target == origin {
                    affected.insert(rel.to_owned(), merged.clone());
                }
                if merged != original {
                    changes.insert(target.join(rel), merged.into_bytes());
                }
            }
        }
        if catalog && (!affected.is_empty() || !p.source.is_file()) {
            let docs = extend_catalog(p, origin, affected, &layout)?;
            changes.insert(p.source.clone(), serde_json::to_vec_pretty(&docs)?);
        }
    }
    out.running()?;
    record["picture_text_scan_schema"] = crate::legacy_picture::runtime::SCHEMA.into();
    record["picture_source_japanese"] = japanese.into();
    changes.insert(p.settings(), serde_json::to_vec_pretty(&settings)?);
    // Original bitmaps may be large. Move their staged directory on the same
    // volume instead of buffering the entire collection for the text commit.
    picture_snapshot.verify(&scan, modules, &code)?;
    fs::rename(&staged, &cache)?;
    if let Err(e) = commit(changes) {
        fs::rename(&cache, &staged)?;
        return Err(e);
    }
    Ok((settings, count))
}

fn extend_catalog(
    p: &Paths,
    origin: &Path,
    mut affected: BTreeMap<PathBuf, String>,
    layout: &Value,
) -> Result<Value> {
    let existing = p.source.is_file();
    let mut docs = object(&p.source)?;
    if !existing {
        for file in scripts::files(origin)? {
            let path = file.strip_prefix(origin)?.to_owned();
            if !affected.contains_key(&path) {
                affected.insert(path, read(&file)?);
            }
        }
    }
    let mut owners = HashMap::new();
    // Use the same directory traversal order as a full JSON export.
    let mut files: Vec<_> = affected.into_iter().collect();
    files.sort_by(|(a, _), (b, _)| (a.parent(), a.file_name()).cmp(&(b.parent(), b.file_name())));
    for (rel, raw) in files {
        let name = rel.to_string_lossy();
        let rows = scripts::catalog_rows(
            &name,
            raw.trim_start_matches('\u{feff}'),
            false,
            true,
            layout,
            &mut owners,
        )?;
        if !existing {
            if !rows.is_empty() {
                docs[&*name] = rows.into();
            }
            continue;
        }
        let previous = &mut docs[&*name];
        if previous.is_null() {
            *previous = json!({});
        }
        let prev = previous.as_object_mut().context("工程原文 JSON 格式无效")?;
        let mut additions = HashMap::<String, Vec<(String, Value)>>::new();
        let mut following = String::new();
        for (key, row) in rows.into_iter().rev() {
            if let Some(old) = prev.get_mut(&key) {
                if let Some(positions) = row.get("source_positions") {
                    old.as_object_mut()
                        .context("原文条目格式无效")?
                        .insert("source_positions".into(), positions.clone());
                }
                following = key;
            } else if row["picture_id"].is_string() {
                additions
                    .entry(following.clone())
                    .or_default()
                    .push((key, row));
            }
        }
        let mut merged = serde_json::Map::new();
        for (key, row) in std::mem::take(prev) {
            if let Some(items) = additions.remove(&key) {
                merged.extend(items.into_iter().rev());
            }
            merged.insert(key, row);
        }
        if let Some(items) = additions.remove("") {
            merged.extend(items.into_iter().rev());
        }
        *prev = merged;
    }
    Ok(docs)
}

// Body text may differ between the two trees. Anchor insertions by event,
// page, command type and occurrence, keeping leading comments with the command.
type Address = (u32, u32);
#[derive(Default)]
struct Section<'a> {
    header: &'a str,
    start: usize,
    end: usize,
    commands: Vec<((&'a str, usize), usize, Option<&'a str>)>,
}
fn sections(text: &str) -> Result<BTreeMap<Address, Section<'_>>> {
    static EVENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\*{3,}(?:Event|Troop|Common|Entry)\s*(\d+)\*{3,}").unwrap()
    });
    static PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^[-=]{3,}Page\s*(\d+)[-=]{3,}").unwrap());
    let mut result = BTreeMap::new();
    let mut address = (0, 0);
    let mut current = Section::default();
    let mut counts = HashMap::new();
    let mut offset = 0;
    let mut lines = text.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        let next = if let Some(c) = EVENT.captures(line) {
            Some((c[1].parse()?, 0))
        } else if let Some(c) = PAGE.captures(line) {
            Some((address.0, c[1].parse()?))
        } else {
            None
        };
        if let Some(next) = next {
            current.end = start;
            result.insert(address, current);
            current = Section {
                header: line,
                start,
                ..Default::default()
            };
            address = next;
            counts.clear();
            continue;
        }
        let mut picture = None;
        let key = if let Some(rest) = line.strip_prefix("#PictureText# ") {
            let (n, id) = rest.split_once(' ').context("无效的图片文字块")?;
            for _ in 0..n.parse::<usize>()? {
                offset += lines.next().context("图片文字块不完整")?.len();
            }
            let end = lines.next().context("图片文字块不完整")?;
            ensure!(end.trim() == "##", "无效的图片文字结束标记");
            offset += end.len();
            picture = Some(&text[start..offset]);
            id
        } else if let Some((tag, _)) = line
            .trim()
            .strip_prefix('#')
            .and_then(|v| v.split_once('#'))
            .filter(|(v, _)| !v.is_empty())
        {
            if matches!(
                tag,
                "Message" | "Choice" | "StringPicture" | "ScrollText" | "WOLFText" | "WOLFLogic"
            ) || tag.starts_with("PluginCommand_")
            {
                for body in lines.by_ref() {
                    offset += body.len();
                    if body.trim() == "##" {
                        break;
                    }
                }
            } else if let Some(body) = lines.next() {
                offset += body.len();
            }
            &line[..line.find('#').unwrap() + tag.len() + 2]
        } else if line.trim_start().starts_with("{{") {
            line.split(':').next().unwrap()
        } else {
            continue;
        };
        let index = counts.entry(key).or_insert(0);
        *index += 1;
        let mut at = start;
        while at > 0 {
            let prev = text[..at]
                .strip_suffix('\n')
                .unwrap_or(&text[..at])
                .rsplit_once('\n')
                .map_or(0, |(prefix, _)| prefix.len() + 1);
            if !text[prev..at].starts_with("//") {
                break;
            }
            at = prev;
        }
        current.commands.push(((key, *index), at, picture));
    }
    current.end = text.len();
    result.insert(address, current);
    Ok(result)
}
fn insert_blocks(raw: &str, fresh: &BTreeMap<Address, Section<'_>>) -> Result<String> {
    insert_selected_blocks(raw, fresh, None)
}
/// Manual new source owners are inserted only at the actual fresh
/// RPGRewriter event/page/frame reference. Keep all existing other owners
/// and ordinary translated commands.
pub(crate) fn insert_manual_blocks(
    raw: &str,
    fresh_raw: &str,
    ids: &HashSet<String>,
) -> Result<String> {
    let fresh = sections(fresh_raw)?;
    insert_selected_blocks(raw, &fresh, Some(ids))
}
fn insert_selected_blocks(
    raw: &str,
    fresh: &BTreeMap<Address, Section<'_>>,
    selected: Option<&HashSet<String>>,
) -> Result<String> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let old = sections(text)?;
    let mut events: HashSet<_> = old.keys().map(|p| p.0).collect();
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut adds = BTreeMap::<usize, String>::new();
    for (&address, section) in fresh {
        let target = old.get(&address);
        let spans: HashMap<_, _> = target
            .into_iter()
            .flat_map(|v| v.commands.iter().map(|&(k, i, _)| (k, i)))
            .collect();
        let end = target
            .map(|s| s.end)
            .or_else(|| old.range(address..).next().map(|(_, s)| s.start))
            .unwrap_or(text.len());
        let mut at = end;
        let mut pending = vec![];
        for &(key, _, block) in section.commands.iter().rev() {
            if let Some(&i) = spans.get(&key) {
                at = i;
            } else if let Some(block) = block {
                if selected.is_none_or(|ids| ids.contains(key.0)) {
                    pending.push((at, block));
                }
            }
        }
        if pending.is_empty() {
            continue;
        }
        if events.insert(address.0) {
            let header = fresh
                .get(&(address.0, 0))
                .context("图片文字缺少事件标题")?
                .header;
            adds.entry(end)
                .or_default()
                .push_str(&format!("{header}{nl}"));
        }
        if address.1 != 0 && target.is_none() {
            adds.entry(end)
                .or_default()
                .push_str(&format!("{}{nl}", section.header));
        }
        for (pos, block) in pending.into_iter().rev() {
            let added = adds.entry(pos).or_default();
            for line in block.lines() {
                added.push_str(line);
                added.push_str(nl);
            }
            added.push_str(nl);
        }
    }
    let mut result = raw[..raw.len() - text.len()].to_owned();
    let mut offset = 0;
    for (at, add) in adds {
        result.push_str(&text[offset..at]);
        if at > 0 && !text[..at].ends_with(['\n', '\r']) {
            result.push_str(nl);
        }
        result.push_str(&add);
        offset = at;
    }
    result.push_str(&text[offset..]);
    Ok(result)
}
