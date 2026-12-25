//! VX Ace source/catalog ownership: immutable original text and the last
//! write we verified. Only an unchanged source or a known translation may be
//! rewritten. All changed databases and their applied state commit together.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, ops::Range};
mod vocab;

const STORE: &str = "RTA_VXACE_ORIGINAL_DB.json";
const APPLIED: &str = "__windy_v2_applied";
#[derive(Clone)]
enum Part {
    Direct,
    Note(usize),
    Vocab(String),
}
#[derive(Clone)]
struct Owner {
    stem: String,
    path: String,
    part: Part,
    key: String,
    live: String,
    original: String,
}
struct Cache {
    values: serde_json::Map<String, Value>,
    before: Option<Vec<u8>>,
}
impl Cache {
    fn load(path: &Path) -> Result<Self> {
        let before = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let values = match &before {
            None => Default::default(),
            Some(b) => {
                serde_json::from_slice::<Value>(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b))?
                    .as_object()
                    .cloned()
                    .context("VX Ace 原文缓存格式异常")?
            }
        };
        ensure!(
            values.get(APPLIED).is_none_or(Value::is_object),
            "VX Ace 写回记录格式异常"
        );
        Ok(Self { values, before })
    }
    fn owner(
        &mut self,
        stem: &str,
        path: &str,
        kind: Part,
        base: String,
        live: &str,
    ) -> Result<Owner> {
        let (original, key) = match kind {
            Part::Note(n) => {
                let a = self
                    .values
                    .entry(&base)
                    .or_insert_with(|| Value::Array(vec![]))
                    .as_array_mut()
                    .context("图鉴原文缓存格式异常")?;
                if n == a.len() {
                    a.push(live.into())
                }
                (
                    a.get(n)
                        .and_then(Value::as_str)
                        .context("图鉴条目原文缓存异常")?
                        .to_string(),
                    format!("{base}/{n}"),
                )
            }
            _ => {
                let v = self
                    .values
                    .entry(&base)
                    .or_insert_with(|| live.into())
                    .as_str()
                    .context("VX Ace 字段原文缓存异常")?
                    .to_string();
                (v, base)
            }
        };
        Ok(Owner {
            stem: stem.into(),
            path: path.into(),
            part: kind,
            key,
            live: live.into(),
            original,
        })
    }
    fn applied(&self, k: &str) -> Option<&str> {
        self.values.get(APPLIED)?.get(k)?.as_str()
    }
    fn remember(&mut self, key: &str, value: &str) {
        self.values.entry(APPLIED).or_insert_with(|| json!({}))[key] = value.into();
    }
    fn encoded_if_changed(&self) -> Result<Option<Vec<u8>>> {
        if let Some(b) = &self.before {
            if serde_json::from_slice::<Value>(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b))?
                .as_object()
                == Some(&self.values)
            {
                return Ok(None);
            }
        }
        Ok(Some(serde_json::to_vec_pretty(&self.values)?))
    }
}
#[derive(Default)]
struct Sheet {
    raw: String,
    fields: Vec<(String, String, Vec<Owner>)>,
}
impl Sheet {
    fn append(&mut self, s: Script, owners: &BTreeMap<String, Owner>) -> Result<()> {
        self.raw.push_str(&s.raw);
        for f in s.fields {
            let list = f
                .addresses
                .iter()
                .map(|k| owners.get(k).cloned().context("VX Ace 导出字段定位不一致"))
                .collect::<Result<Vec<_>>>()?;
            self.fields.push((f.marker, f.text, list));
        }
        Ok(())
    }
    fn simple(&mut self, marker: &str, owner: Owner) -> Result<()> {
        let mut s = Script::default();
        s.add(
            marker,
            vec![(owner.key.clone(), normalized(&owner.original))],
        );
        self.append(s, &BTreeMap::from([(owner.key.clone(), owner)]))
    }
    fn edit(&self, source: &str, target: &str, cache: &Cache) -> Result<Vec<(Owner, String)>> {
        let a = scripts::parse(source, false)?;
        let b = scripts::parse(target, false)?;
        ensure!(
            a.len() == b.len() && a.len() == self.fields.len(),
            "VX Ace 字段条数与原工程不一致"
        );
        let mut changes = Vec::new();
        for ((a, b), (marker, expected, owners)) in a.iter().zip(&b).zip(&self.fields) {
            ensure!(
                &a.marker == marker && a.marker == b.marker && &a.key == expected,
                "VX Ace 原文或标记不一致，请重新导出"
            );
            if a.key == b.key {
                // Equal source/target text is also how a user requests that a
                // prior translation be undone. Use the exact cached original
                // (not the normalized StringScripts representation), but only
                // when a verified previous write establishes ownership.
                for o in owners {
                    if let Some(applied) = cache.applied(&o.key).filter(|v| *v != o.original) {
                        ensure!(
                            o.live == applied || o.live == o.original,
                            "VX Ace 游戏字段已被外部更改，未写入：{}",
                            o.key
                        );
                        changes.push((o.clone(), o.original.clone()));
                    }
                }
                continue;
            }
            let mut values = if owners.len() == 1 {
                vec![if matches!(
                    marker.as_str(),
                    "Message" | "ScrollText" | "Choice" | "MonsterBookDescription"
                ) {
                    b.key.clone()
                } else {
                    b.key.replace("\\n", "\n")
                }]
            } else {
                b.key.split('\n').map(str::to_string).collect()
            };
            // StringScripts omits trailing blank 401 lines. They remain physical
            // commands and must not be dropped or reassigned on import.
            if matches!(marker.as_str(), "Message" | "ScrollText")
                && values.len() < owners.len()
                && owners[values.len()..].iter().all(|o| o.original.is_empty())
            {
                values.resize(owners.len(), String::new())
            }
            ensure!(
                values.len() == owners.len(),
                "VX Ace 译文行数与原工程不一致"
            );
            for (o, v) in owners.iter().zip(values) {
                if v == o.live && cache.applied(&o.key) == Some(v.as_str()) {
                    continue;
                }
                ensure!(
                    o.live == o.original || o.live == v || cache.applied(&o.key) == Some(&o.live),
                    "VX Ace 游戏字段已被外部更改，未写入：{}",
                    o.key
                );
                changes.push((o.clone(), v))
            }
        }
        Ok(changes)
    }
}
fn normalized(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}
fn key(stem: &str, path: &str) -> String {
    let p = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
    match p.as_slice() {
        [i, k] if i.parse::<usize>().is_ok() => format!("{stem}.rvdata2:{i}:{k}"),
        _ => format!("{stem}.rvdata2:{path}"),
    }
}
fn note_ranges(note: &str) -> Vec<Range<usize>> {
    const PREFIX: &str = "<図鑑説明:";
    let mut out = Vec::new();
    let mut off = 0;
    for raw in note.split_inclusive(['\n', '\r']) {
        let line = raw.trim();
        if let Some(value) = line
            .strip_prefix(PREFIX)
            .and_then(|v| v.strip_suffix('>'))
            .filter(|v| !v.is_empty())
        {
            let start = off + raw.find(line).unwrap() + PREFIX.len();
            out.push(start..start + value.len())
        }
        off += raw.len()
    }
    out
}
const GROUPS: &[(&str, &[&str])] = &[
    (
        "basic",
        &[
            "Level",
            "LevelShort",
            "HP",
            "HPShort",
            "MP",
            "MPShort",
            "TP",
            "TPShort",
        ],
    ),
    (
        "params",
        &[
            "MaxHP",
            "MaxMP",
            "Offense",
            "Defense",
            "Mind",
            "MagicDefense",
            "Agility",
            "Luck",
        ],
    ),
    ("etypes", &["Arms", "Shield", "Helmet", "Armor", "Other"]),
    (
        "commands",
        &[
            "Fight",
            "Escape",
            "Attack",
            "Defend",
            "Item",
            "Skill",
            "Equip",
            "Status",
            "Formation",
            "Save",
            "EndGame",
            "",
            "WeaponCategory",
            "ArmorCategory",
            "KeyItem",
            "Equip2",
            "Optimize",
            "Clear",
            "NewGame",
            "Continue",
            "Quit",
            "ToTitle",
            "Cancel",
        ],
    ),
];
type Sheets = BTreeMap<String, Sheet>;
fn catalog(
    stem: &str,
    f: &marshal::File<'_>,
    live: &Value,
    cache: &mut Cache,
    sheets: &mut Sheets,
) -> Result<()> {
    if stem == "System" {
        if let Some(v) = live["game_title"].as_str() {
            let o = cache.owner(
                stem,
                "/game_title",
                Part::Direct,
                "System.rvdata2:0:game_title".into(),
                v,
            )?;
            sheets
                .entry("Database/System/System.txt".into())
                .or_default()
                .simple("Name", o)?;
        }
        // Keep the Rust export's existing System fields in addition to the
        // original VX Ace Vocab. Known terms move to their stable marker once;
        // plugin-defined term groups and extended indexes are not discarded.
        let system = sheets
            .entry("Database/System/System.txt".into())
            .or_default();
        for (k, marker) in [("gameTitle", "GameTitle"), ("currencyUnit", "CurrencyUnit")] {
            if let Some(v) = live[k].as_str() {
                let p = format!("/{k}");
                system.simple(
                    marker,
                    cache.owner(stem, &p, Part::Direct, key(stem, &p), v)?,
                )?
            }
        }
        for k in [
            "elements",
            "skillTypes",
            "weaponTypes",
            "armorTypes",
            "equipTypes",
            "skill_types",
            "weapon_types",
            "armor_types",
            "equip_types",
        ] {
            for (i, value) in entries(&live[k]) {
                if let Some(v) = value.as_str() {
                    let p = format!("/{k}/{i}");
                    system.simple(k, cache.owner(stem, &p, Part::Direct, key(stem, &p), v)?)?
                }
            }
        }
        for (k, values) in map(&live["terms"]) {
            for (i, value) in entries(values) {
                let named = GROUPS
                    .iter()
                    .find(|(group, _)| group == k)
                    .and_then(|(_, names)| names.get(i.parse::<usize>().ok()?))
                    .is_some_and(|v| !v.is_empty());
                if !named {
                    if let Some(v) = value.as_str() {
                        let p = format!(
                            "/terms/{}/{}",
                            k.replace('~', "~0").replace('/', "~1"),
                            i.replace('~', "~0").replace('/', "~1")
                        );
                        system.simple(k, cache.owner(stem, &p, Part::Direct, key(stem, &p), v)?)?
                    }
                }
            }
        }
        let s = sheets.entry("Database/Vocab.txt".into()).or_default();
        if let Some(v) = live["currency_unit"].as_str() {
            s.simple(
                "CurrencyUnit",
                cache.owner(
                    stem,
                    "/currency_unit",
                    Part::Direct,
                    "System.rvdata2:0:currency_unit".into(),
                    v,
                )?,
            )?
        }
        for (g, names) in GROUPS {
            for (i, name) in names.iter().enumerate() {
                let p = format!("/terms/{g}/{i}");
                if !name.is_empty() {
                    if let Some(v) = live.pointer(&p).and_then(Value::as_str) {
                        s.simple(
                            name,
                            cache.owner(
                                stem,
                                &p,
                                Part::Direct,
                                format!("System.rvdata2:terms.{g}:{i}"),
                                v,
                            )?,
                        )?
                    }
                }
            }
        }
        return Ok(());
    }
    if stem == "Scripts" {
        let Some(rows) = live.as_array() else {
            bail!("VX Ace Scripts 应为数组")
        };
        let Some((i, _)) = rows.iter().enumerate().find(|(_, r)| {
            r.get(1)
                .and_then(Value::as_str)
                .is_some_and(|n| n.contains("Vocab"))
        }) else {
            return Ok(());
        };
        let p = format!("/{i}/2");
        let source = vocab::Source::open(f.bytes(&p)?)?;
        let s = sheets.entry("Database/Vocab.txt".into()).or_default();
        let mut used = s
            .fields
            .iter()
            .map(|v| v.0.clone())
            .collect::<BTreeSet<_>>();
        for l in source.fields() {
            if used.insert(l.name.clone()) {
                let o = cache.owner(
                    stem,
                    &p,
                    Part::Vocab(l.name.clone()),
                    format!("Scripts.rvdata2:Vocab:{}", l.name),
                    &l.text,
                )?;
                let marker = if matches!(
                    l.name.as_str(),
                    "Message"
                        | "ScrollText"
                        | "Choice"
                        | "StringPicture"
                        | "MonsterBookDescription"
                        | "WOLFText"
                        | "WOLFLogic"
                ) || l.name.starts_with("PluginCommand_")
                {
                    format!("Vocab.{}", l.name)
                } else {
                    l.name
                };
                s.simple(&marker, o)?
            }
        }
        return Ok(());
    }
    if stem == "Enemies" {
        let s = sheets
            .entry("Database/Enemies/Enemies.txt".into())
            .or_default();
        for (index, item) in entries(live) {
            if !item.is_object() {
                continue;
            }
            s.raw.push_str(&format!("*****Entry{index}*****\n"));
            for (name, mark) in [
                ("name", "Name"),
                ("nickname", "Nickname"),
                ("profile", "Profile"),
                ("description", "Description"),
                ("message1", "Message1"),
                ("message2", "Message2"),
                ("message3", "Message3"),
                ("message4", "Message4"),
            ] {
                if let Some(v) = item[name].as_str() {
                    let p = format!("/{index}/{name}");
                    s.simple(mark, cache.owner(stem, &p, Part::Direct, key(stem, &p), v)?)?
                }
            }
            if let Some(note) = item["note"].as_str() {
                let p = format!("/{index}/note");
                let mut owners = Vec::new();
                for (n, r) in note_ranges(note).into_iter().enumerate() {
                    owners.push(cache.owner(
                        stem,
                        &p,
                        Part::Note(n),
                        format!("Enemies.rvdata2:{index}:note.図鑑説明"),
                        &note[r],
                    )?)
                }
                if !owners.is_empty() {
                    let text = owners
                        .iter()
                        .map(|o| o.original.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    ensure!(
                        !text.lines().any(|l| l.trim() == "##"),
                        "图鉴文字含不可表示的结束标记"
                    );
                    s.raw
                        .push_str(&format!("#MonsterBookDescription#\n{text}\n##\n"));
                    s.fields
                        .push(("MonsterBookDescription".into(), text, owners));
                }
            }
        }
        return Ok(());
    }
    let Some((relative, seen)) = collect(stem, live) else {
        return Ok(());
    };
    let mut doc = live.clone();
    let mut owners = BTreeMap::new();
    for field in &seen.fields {
        for p in &field.addresses {
            let v = live
                .pointer(p)
                .and_then(Value::as_str)
                .context("VX Ace 字段类型与事件不符")?;
            let o = cache.owner(stem, p, Part::Direct, key(stem, p), v)?;
            *doc.pointer_mut(p).unwrap() = normalized(&o.original).into();
            owners.insert(p.clone(), o);
        }
    }
    if let Some((_, orig)) = collect(stem, &doc) {
        sheets.entry(relative).or_default().append(orig, &owners)?
    }
    Ok(())
}
fn rewrite(raw: &[u8], edits: &[(Owner, String)]) -> Result<Vec<u8>> {
    let (f, _) = marshal::File::read(raw)?;
    let mut direct = BTreeMap::new();
    let mut notes = BTreeMap::<&str, BTreeMap<usize, String>>::new();
    let mut vocab = BTreeMap::<&str, BTreeMap<String, String>>::new();
    for (o, v) in edits {
        if o.live == *v {
            continue;
        } // Adopt a proven preexisting translation without touching its bytes.
        match &o.part {
            Part::Direct => {
                ensure!(
                    direct
                        .insert(o.path.clone(), f.encode_text(&o.path, v)?)
                        .is_none(),
                    "数据库写入目标重复"
                )
            }
            Part::Note(i) => {
                ensure!(
                    !v.contains(['\n', '\r']) && !v.is_empty(),
                    "图鉴标签翻译不可为空或跨行"
                );
                ensure!(
                    notes
                        .entry(&o.path)
                        .or_default()
                        .insert(*i, v.clone())
                        .is_none(),
                    "图鉴条目重复"
                )
            }
            Part::Vocab(k) => {
                ensure!(
                    vocab
                        .entry(&o.path)
                        .or_default()
                        .insert(k.clone(), v.clone())
                        .is_none(),
                    "Vocab 常量重复"
                )
            }
        }
    }
    for (p, values) in notes {
        let mut text = f.text(p)?;
        let runs = note_ranges(&text);
        for (i, v) in values.into_iter().rev() {
            text.replace_range(runs.get(i).context("图鉴标签位置已改变")?.clone(), &v);
        }
        ensure!(
            direct.insert(p.into(), f.encode_text(p, &text)?).is_none(),
            "图鉴目标重叠"
        );
    }
    for (p, values) in vocab {
        let bytes = vocab::Source::open(f.bytes(p)?)?.rewrite(&values)?;
        ensure!(direct.insert(p.into(), bytes).is_none(), "Vocab 目标重叠");
    }
    f.write_bytes(&direct)
}
pub(super) fn database(p: &Paths, export: bool, out: &Events) -> Result<()> {
    let file = p.game.join(STORE);
    let mut cache = Cache::load(&file)?;
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(p.game.join("Data"))? {
        let e = entry?;
        let path = e.path();
        if !path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("rvdata2"))
        {
            continue;
        }
        let stem = path.file_stem().and_then(|x| x.to_str()).unwrap_or("");
        if !(matches!(
            stem,
            "Scripts"
                | "Actors"
                | "Classes"
                | "Items"
                | "Skills"
                | "Weapons"
                | "Armors"
                | "Enemies"
                | "States"
                | "System"
                | "MapInfos"
                | "CommonEvents"
                | "Troops"
        ) || stem
            .strip_prefix("Map")
            .is_some_and(|s| s.parse::<u32>().is_ok()))
        {
            continue;
        }
        ensure!(e.file_type()?.is_file(), "VX Ace 数据路径不是普通文件");
        ensure!(
            files.insert(stem.to_owned(), path).is_none(),
            "VX Ace 数据文件重复"
        );
    }
    let mut sheets = Sheets::new();
    let mut digests = BTreeMap::new();
    // Terms have first claim on legacy Vocab markers, then the script.
    for (stem, path) in files
        .iter()
        .filter(|(n, _)| n.as_str() != "Scripts")
        .chain(files.iter().filter(|(n, _)| n.as_str() == "Scripts"))
    {
        out.running()?;
        let raw = fs::read(path)?;
        let (f, live) = marshal::File::read(&raw).with_context(|| stem.clone())?;
        catalog(stem, &f, &live, &mut cache, &mut sheets).with_context(|| stem.clone())?;
        if !export {
            digests.insert(stem, Sha256::digest(&raw));
        }
    }
    let mut count = 0;
    if export {
        let tmp = tempfile::tempdir_in(&p.game)?;
        let stage = tmp.path().join("scripts");
        for (relative, s) in &sheets {
            if s.fields.is_empty() {
                continue;
            }
            let dest = stage.join(relative);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(dest, format!("\u{feff}{}", s.raw))?;
            count += s.fields.len();
        }
        ensure!(count > 0, "未找到可导出的文本");
        let new = cache.encoded_if_changed()?;
        if let Some(v) = &new {
            commit(BTreeMap::from([(file.clone(), v.clone())]))?;
        }
        if let Err(error) = engine::publish(p, &stage) {
            if new.is_some() {
                match cache.before {
                    Some(old) => commit(BTreeMap::from([(file, old)]))?,
                    None => fs::remove_file(file)?,
                }
            }
            return Err(error);
        }
    } else {
        let mut groups = BTreeMap::<String, Vec<(Owner, String)>>::new();
        for (relative, s) in &sheets {
            if s.fields.is_empty() || !p.scripts.join(relative).is_file() {
                continue;
            }
            let src = read(&p.game.join("StringScripts_Origin").join(relative))?;
            let dest = read(&p.scripts.join(relative))?;
            for (o, v) in s
                .edit(&src, &dest, &cache)
                .with_context(|| relative.clone())?
            {
                groups.entry(o.stem.clone()).or_default().push((o, v));
            }
        }
        let mut writes = BTreeMap::new();
        for (stem, edits) in groups {
            let path = &files[&stem];
            let raw = fs::read(path)?;
            ensure!(
                digests.get(&stem) == Some(&Sha256::digest(&raw)),
                "VX Ace 数据正在被其他程序修改"
            );
            writes.insert(path.clone(), rewrite(&raw, &edits).with_context(|| stem)?);
            for (o, value) in edits {
                cache.remember(&o.key, &value);
                count += 1
            }
        }
        if let Some(new) = cache.encoded_if_changed()? {
            writes.insert(file, new);
        }
        commit(writes)?;
    }
    out.status(&format!(
        "{}完成，{count} 条",
        if export {
            "导出文本"
        } else {
            "导入文本"
        }
    ));
    Ok(())
}

#[cfg(test)]
mod tests;
