//! StringScripts <-> ordered JSON. Counted picture blocks can contain literal marker lines.
use crate::{rm3020, storage::*};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};
use std::io::Write;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

static PAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:-{5,}Page\d+-{5,}|={5,}Page\d+={5,}|\*{5,}Entry\d+\*{5,})$").unwrap()
});
static FACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\{\{.*?Select Face Graphic:([^}]*)\}\}+$").unwrap());
pub fn files(root: &Path) -> Result<Vec<PathBuf>> {
    fn visit(dir: &Path, list: &mut Vec<PathBuf>) -> Result<()> {
        let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        let mut dirs = Vec::new();
        for entry in entries {
            let ty = entry.file_type()?;
            if ty.is_dir() {
                dirs.push(entry.path());
            } else if ty.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
            {
                list.push(entry.path());
            }
        }
        for d in dirs {
            visit(&d, list)?;
        }
        Ok(())
    }
    let mut names = Vec::new();
    visit(root, &mut names)?;
    Ok(names)
}
pub(crate) fn katakana(s: &str) -> String {
    static FULL: LazyLock<Vec<char>> = LazyLock::new(|| {
        "。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン゛゜".chars().collect()
    });
    let mut result = String::with_capacity(s.len());
    for c in s.chars() {
        let c = if ('｡'..='ﾟ').contains(&c) {
            FULL[c as usize - '｡' as usize]
        } else {
            c
        };
        if c == '゛' || c == '゜' {
            if let Some(before) = result.pop() {
                let (from, to) = if c == '゛' {
                    (
                        "カキクケコサシスセソタチツテトハヒフヘホウ",
                        "ガギグゲゴザジズゼゾダヂヅデドバビブベボヴ",
                    )
                } else {
                    ("ハヒフヘホ", "パピプペポ")
                };
                if let Some(pos) = from.chars().position(|x| x == before) {
                    result.push(to.chars().nth(pos).unwrap());
                    continue;
                }
                result.push(before);
            }
        }
        result.push(c);
    }
    result
}
fn wolf_code(encoded: &str) -> Result<(String, String)> {
    let m: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded.trim().trim_end_matches('='))?)?;
    ensure!(
        m["wolf_export_schema"] == 8,
        "WOLF StringScripts 版本已过期，请重新导出翻译文本"
    );
    let kind = m["kind"].as_str().unwrap_or("unknown").to_uppercase();
    let loc = match kind.as_str() {
        "JSON" => m["path"].clone(),
        "TXT" => json!([m["start"], m["end"]]),
        "CSV" => json!([m["row"], m["column"]]),
        _ => Value::Null,
    };
    let code = format!("{kind}:{}:{loc}", m["file"].as_str().unwrap_or_default());
    ensure!(
        m["wolf_code"] == code,
        "WOLF StringScripts 结构 Code 无效，请重新导出翻译文本"
    );
    Ok((code, m["marker"].as_str().unwrap_or("Message").into()))
}
pub struct Block<'a> {
    pub marker: &'a str,
    pub key: String,
    pub text: String,
    pub picture: Option<&'a str>,
    speaker: String,
    wolf: Option<String>,
    pub span: std::ops::Range<usize>,
    multi: bool,
    pub(crate) rm: Option<rm3020::Record>,
}
pub fn parse(text: &str, wolf_required: bool) -> Result<Vec<Block<'_>>> {
    parse_mode(text, wolf_required, false)
}

pub(crate) fn parse_mode(text: &str, wolf_required: bool, rm: bool) -> Result<Vec<Block<'_>>> {
    let mut owners = HashSet::new();
    let mut counts = HashMap::<&str, usize>::new();
    let mut result = Vec::new();
    let mut speaker = "NARRATION".to_string();
    let (mut pending, mut seen) = (None, false);
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut offsets = vec![0];
    for line in &lines {
        offsets.push(offsets.last().unwrap() + line.len());
    }
    let mut i = 0;
    while i < lines.len() {
        let start = i;
        let line = lines[i].trim_end_matches(['\n', '\r']);
        i += 1;
        if rm && line.trim_start().starts_with("@RM3020") {
            let record = rm3020::Record::decode(line).with_context(||format!("3020 记录无效，行 {i}"))?;
            ensure!(owners.insert(record.owner()), "3020 记录身份重复，行 {i}");
            result.push(Block {
                marker: rm3020::MARKER, key: String::new(), text: String::new(),
                picture: None, speaker: "SYSTEM".into(), wolf: None,
                span: offsets[start]..offsets[i], multi: false, rm: Some(record),
            });
            continue;
        }
        if let Some(header) = line.strip_prefix("#PictureText# ") {
            let (n, id) = header.split_once(' ').context("无效的 PictureText 标题")?;
            ensure!(
                !n.starts_with('0')
                    && n.bytes().all(|c| c.is_ascii_digit())
                    && !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
                "无效的 PictureText 标题"
            );
            let end = i.checked_add(n.parse()?).context("图片文字行数无效")?;
            ensure!(
                lines
                    .get(end)
                    .is_some_and(|l| l.trim_end_matches(['\r', '\n']) == "##"),
                "图片文字块不完整，行 {i}"
            );
            let value = lines[i..end]
                .iter()
                .map(|l| l.trim_end_matches(['\r', '\n']))
                .collect::<Vec<_>>()
                .join("\n");
            let count = counts.entry(id).or_default();
            *count += 1;
            i = end + 1;
            result.push(Block {
                marker: "PictureText",
                key: format!("{value}\n@PictureText {id} {count}"),
                text: value,
                picture: Some(id),
                speaker: "NARRATION".into(),
                wolf: None,
                span: offsets[start]..offsets[i],
                multi: true,
                rm: None,
            });
            continue;
        }
        if let Some(encoded) = line.strip_prefix("@WOLF ") {
            ensure!(pending.is_none(),"WOLF 重复元数据"); pending = Some(wolf_code(encoded)?);
            seen = true;
            continue;
        }
        let trim = line.trim();
        if PAGE.is_match(trim) {
            speaker = "NARRATION".into();
            continue;
        }
        if let Some(found) = FACE.captures(trim) {
            let mut parts = found[1].split(',').map(str::trim);
            let name = parts.next().unwrap_or("").trim_matches(['\'', '"']);
            speaker = if name.is_empty() || name.eq_ignore_ascii_case("erase") {
                "NARRATION".into()
            } else if let Some(idx) = parts
                .next()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            {
                format!("{name}_{idx}")
            } else {
                name.into()
            };
            continue;
        }
        let Some((marker, _)) = trim
            .strip_prefix('#')
            .and_then(|rest| rest.rsplit_once('#'))
            .filter(|(m, _)| !m.is_empty())
        else {
            continue;
        };
        ensure!(
            !wolf_required || pending.is_some(),
            "WOLF StringScripts 缺少当前版本元数据，请重新导出翻译文本"
        );
        let code = if let Some((code, expected)) = pending.take() {
            ensure!(marker == expected, "WOLF 文本标记与元数据不一致");
            Some(code)
        } else {
            None
        };
        ensure!(!rm || marker != rm3020::MARKER,
            "旧版 3020 脚本不能无损识别换行，请使用完整原工程重新导出翻译文本");
        let multi = matches!(
            marker,
            "Message" | "StringPicture" | "ScrollText" | "MonsterBookDescription" | "WOLFText" | "WOLFLogic"
        ) || marker.starts_with("PluginCommand_");
        let block = multi || marker == "Choice";
        let mut end = i;
        if block {
            while end < lines.len() && lines[end].trim() != "##" {
                end += 1
            }
        } else if i < lines.len() {
            end += 1
        }
        if wolf_required && block {ensure!(end<lines.len(),"WOLF 条目未终止");}
        while i < end {
            let stop = if multi { end } else { i + 1 };
            let span = offsets[i]..offsets[stop];
            let raw = &text[span.clone()];
            let key = if multi {
                raw.replace("\r\n", "\n").trim_end_matches('\n').to_owned()
            } else {
                raw.trim().to_owned()
            };
            if !key.is_empty() {
                result.push(Block {
                    marker,
                    text: katakana(&key),
                    key,
                    picture: None,
                    speaker: if marker == "Message" {
                        speaker.clone()
                    } else {
                        "SYSTEM".into()
                    },
                    wolf: code.clone(),
                    span,
                    multi,
                    rm: None,
                });
            }
            i = stop;
        }
        i = end + usize::from(block);
    }
    ensure!(
        pending.is_none() && (!wolf_required || seen),
        "WOLF StringScripts 不含完整元数据"
    );
    Ok(result)
}
pub(crate) fn catalog_rows(
    name: &str,
    raw: &str,
    wolf: bool,
    rm: bool,
    layout: &Value,
    owners: &mut HashMap<String, (String, String)>,
) -> Result<serde_json::Map<String, Value>> {
    let source = raw.replace("\r\n", "\n").replace('\r', "\n");
    let blocks = parse_mode(&source, wolf, rm).with_context(|| name.to_string())?;
    let contracts=if wolf{crate::wolf::source_metadata(&source)?}else{Default::default()};
    let indexed = blocks.iter().any(|b| b.picture.is_some());
    let mut rows = serde_json::Map::new();
    for (i, b) in blocks.into_iter().enumerate() {
        if let Some(record) = &b.rm {
            for (key, mut row) in record.source_rows()? {
                if indexed { row["source_positions"] = json!([i]); }
                ensure!(rows.insert(key, row).is_none(), "3020 来源键重复：{name}");
            }
            continue;
        }
        if let Some(id) = b.picture {
            if !crate::legacy_picture::runtime::active_layout(layout) {
                // Retired picture layout cannot produce current translation
                // work. Ordinary non-picture script blocks remain intact.
                continue;
            }
            let measured = layout["assets"]
                .get(id)
                .context("图片脚本ID不属于新实际原图布局")?;
            ensure!(
                measured["text"].as_str() == Some(b.text.as_str()),
                "图片脚本原文不符完整实际字段：{name}"
            );
        }
        ensure!(!rows.get(&b.key).is_some_and(|r| r.get("rm3020_receipt").is_some()),
            "普通文本与 3020 来源键冲突：{name}");
        let row=rows.entry(&b.key).or_insert_with(||json!({"text_to_translate":b.text,"original_marker":b.marker,"speaker_id":b.speaker}));
        if let Some(w)=contracts.get(&b.key){for(k,v)in w.as_object().unwrap(){row[k]=v.clone();}}
        if let Some(id) = b.picture {
            row["picture_id"] = id.into();
            let receipt = &layout["source_proofs"][id]["field_identity_sha256"];
            ensure!(
                receipt.as_str().is_some_and(|v| v.len() == 64),
                "新图片完整原像owner凭据缺失"
            );
            row["picture_source_receipt"] = receipt.clone();
            if let Some(file) = layout["assets"][id]["file"].as_str() {
                if let Some(kind) = layout["picture_types"][file].as_str() {
                    row["picture_type"] = kind.into();
                }
            }
            if let Some(pair) = owners.get(id) {
                row["picture_ref"] = json!(pair);
            } else {
                owners.insert(id.into(), (name.to_owned(), b.key));
            }
        }
        if let Some(c) = b.wolf {
            let codes = row
                .as_object_mut()
                .unwrap()
                .entry("wolf_codes")
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap();
            if !codes.iter().any(|v| v == &c) {
                codes.push(c.into())
            }
            row["wolf_export_schema"] = 8.into();
        }
        if indexed {
            row.as_object_mut()
                .unwrap()
                .entry("source_positions")
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap()
                .push(i.into());
        }
    }
    Ok(rows)
}
pub fn create(paths: &Paths) -> Result<usize> {
    let _lock = paths.lock()?;
    let layout = object(&paths.scripts.join("PictureText/layout.json"))?;
    let mut owners = HashMap::<String, (String, String)>::new();
    let mut docs = json!({});
    let mut total = 0;
    let scripts = files(&paths.scripts)?;
    // Read small batches in parallel. Publish in traversal order because the
    // first occurrence of a picture is the shared owner for every other file.
    for batch in scripts.chunks(128) {
        let contents = batch
            .par_iter()
            .map(|f| read(f))
            .collect::<Result<Vec<_>>>()?;
        for (file, raw) in batch.iter().zip(contents) {
            let name = file
                .strip_prefix(&paths.scripts)?
                .to_string_lossy()
                .to_string();
            let lower = name.replace('\\', "/").to_lowercase();
            if lower.starts_with("wolf/logic/") {
                continue;
            }
            let rows = catalog_rows(
                &name,
                &raw,
                paths.engine == Engine::Wolf || lower.starts_with("wolf/"),
                paths.engine == Engine::Rm,
                &layout,
                &mut owners,
            )?;
            if rows.is_empty() {
                continue;
            }
            total += rows.len();
            docs[name] = Value::Object(rows);
        }
    }
    let mut conf = object(&paths.settings())?;
    let record = &mut conf["game_paths"][&paths.key];
    let pending = record["picture_catalog_pending"] == true;
    if pending {
        if record["picture_text_scan_schema"].as_i64()
            == Some(crate::legacy_picture::runtime::SCHEMA)
        {
            ensure!(
                crate::legacy_picture::runtime::active_layout(&layout),
                "新识别图片布局未完成"
            );
        }
        record
            .as_object_mut()
            .unwrap()
            .remove("picture_catalog_pending");
    }
    if paths.engine == Engine::Rm && paths.game.join("StringScripts_Origin").is_dir() {
        // The catalog and origin must be bound in one transaction: Works is
        // named by the folder basename and can outlive a replaced game.
        conf["supplement_catalog_origin"] = crate::supplement::identity(paths)?;
        crate::project::commit(std::collections::BTreeMap::from([
            (paths.source.clone(), serde_json::to_vec_pretty(&docs)?),
            (paths.settings(), serde_json::to_vec_pretty(&conf)?),
        ]))?;
    } else {
        save(&paths.source, &docs)?;
        if pending { save(&paths.settings(), &conf)?; }
    }
    Ok(total)
}
pub fn patch(
    text: &str,
    blocks: &[Block<'_>],
    values: &Value,
    pics: &HashMap<String, String>,
) -> Result<(String, usize)> {
    patch_with_format(text, blocks, values, pics, false, None)
}
fn patch_with_format(
    text: &str,
    blocks: &[Block<'_>],
    values: &Value,
    pics: &HashMap<String, String>,
    mvmz: bool,
    rm_catalog: Option<(&Value,&rm3020::applied::State)>,
) -> Result<(String, usize)> {
    let mut found = HashSet::new();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut n = 0;
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    for b in blocks {
        if let Some(record) = &b.rm {
            if let Some((catalog, applied)) = rm_catalog {
                if let Some((line, changed)) = record.render(values, catalog, &mut found, applied.previous(record))? {
                    let original = &text[b.span.clone()];
                    out.push_str(&text[last..b.span.start]);
                    out.push_str(&line);
                    out.push_str(&original[original.trim_end_matches(['\r','\n']).len()..]);
                    last = b.span.end;
                    n += changed;
                }
            }
            continue;
        }
        if rm_catalog.is_some() {
            if let Some(row)=values.get(&b.key) {
                ensure!(row.get("rm3020_receipt").is_none() && row["original_marker"]!=rm3020::MARKER,
                    "3020 译文错误地指向普通文本");
                found.insert(b.key.clone());
            }
        }
        let value = if let Some(id) = b.picture {
            pics.get(id).map(String::as_str)
        } else {
            values[&b.key]["text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
        };
        let Some(v) = value else { continue };
        let original = &text[b.span.clone()];
        out.push_str(&text[last..b.span.start]);
        last = b.span.end;
        n += 1;
        let value = v.replace("\r\n", "\n").replace('\n', nl);
        if let Some(id) = b.picture {
            out.push_str(&format!(
                "#PictureText# {} {id}{nl}{value}{nl}##{nl}",
                v.matches('\n').count() + 1
            ));
        } else if mvmz && v == b.key {
            out.push_str(original);
        } else if mvmz && b.multi {
            // A final newline between content and ## is a delimiter, not a
            // runtime empty 401/405. Keep authored trailing blank lines.
            out.push_str(&value);
            if original.ends_with('\n') {
                out.push_str(nl);
            }
        } else if b.multi {
            if b.marker == "StringPicture" {
                out.push_str(value.trim_end_matches(['\n', '\r']));
                out.push_str(&original[original.trim_end_matches(['\n', '\r']).len()..]);
            } else {
                out.push_str(&value);
                if !value.ends_with('\n') && original.ends_with('\n') {
                    out.push_str(nl)
                }
            }
        } else {
            out.push_str(&original[..original.len() - original.trim_start().len()]);
            if mvmz {
                out.push_str(&value.trim().replace("\r\n", "\n").replace('\n', "\\n"));
            } else {
                out.push_str(value.trim());
            }
            out.push_str(&original[original.trim_end().len()..]);
        }
    }
    out.push_str(&text[last..]);
    if rm_catalog.is_some() { rm3020::Record::validate_orphans(values, &found)?; }
    Ok((out, n))
}
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), dest)?;
        } else {
            bail!("不支持的文件类型：{}", entry.path().display());
        }
    }
    Ok(())
}
pub fn release(paths: &Paths, selected: &Path) -> Result<usize> {
    let _lock = paths.lock()?;
    ensure!(selected.is_file(), "翻译 JSON 不存在");
    let mut values = object(selected)?;
    if paths.engine==Engine::Wolf { crate::wolf::normalize_catalog_paths(&mut values)?; }
    if paths.engine==Engine::Wolf{crate::wolf::release_check(paths,&values)?;}
    for (file, rows) in values.as_object().unwrap() {
        ensure!(
            child(&paths.game.join("StringScripts_Origin"), file)?.is_file(),
            "翻译 JSON 中的源文件不在 StringScripts_Origin 中: {file}"
        );
        for (key, v) in rows.as_object().context("无效的 JSON 文件分组")? {
            ensure!(
                v.get("text").is_some_and(|s| s.is_string() || s.is_null()),
                "{file} 的 {key} 缺少有效 text"
            );
        }
    }
    let origin = paths.game.join("StringScripts_Origin");
    ensure!(origin.is_dir(), "未找到 StringScripts_Origin");
    let folder = tempfile::tempdir_in(&paths.game)?;
    let stage = folder.path().join("scripts");
    copy_tree(&origin, &stage)?;
    let layout = object(&stage.join("PictureText/layout.json"))?;
    let fresh_picture_layout = crate::legacy_picture::runtime::active_layout(&layout);
    let original_catalog = object(&paths.source)?;
    let applied_state = if paths.engine==Engine::Rm {Some(rm3020::applied::State::load(paths)?)} else {None};
    let editor = object(&paths.scripts.join("PictureText/editor.json"))?;
    let mut fit: BTreeSet<String> =
        serde_json::from_value(editor["fit_width"].clone()).unwrap_or_default();
    let mut pics = HashMap::new();
    let files = files(&stage)?;
    for file in &files {
        let name = file.strip_prefix(&stage)?.to_string_lossy();
        let name=if paths.engine==Engine::Wolf { std::borrow::Cow::Owned(name.replace('\\',"/")) } else { name };
        let src = read(file)?;
        for b in parse_mode(&src, false, paths.engine == Engine::Rm)? {
            if b.rm.is_some() { continue; }
            let entry = &values[name.as_ref()][&b.key];
            if paths.engine == Engine::Mv && (b.multi || b.marker == "Choice") {
                ensure!(
                    !entry["text"]
                        .as_str()
                        .is_some_and(|s| s.lines().any(|l| l.trim() == "##")),
                    "{name} 的译文含有保留的块结束标记 ##，未写入"
                );
            }
            if let Some(id) = b.picture {
                if !fresh_picture_layout {
                    continue;
                }
                let row = layout["assets"].get(id).context("原图片脚本不属于新布局")?;
                ensure!(
                    row["text"].as_str() == Some(b.text.as_str()),
                    "图片原文/owner与原始布局不符：{name}"
                );
                let source = &original_catalog[name.as_ref()][&b.key];
                ensure!(
                    source["picture_id"].as_str() == Some(id)
                        && source["text_to_translate"].as_str() == Some(b.text.as_str()),
                    "图片译文源目录owner/原文不符：{name}"
                );
                if let Some(provided) = entry["picture_id"].as_str() {
                    ensure!(provided == id, "图片译文ID不符实际原始owner");
                }
                let receipt = &layout["source_proofs"][id]["field_identity_sha256"];
                ensure!(
                    receipt.as_str().is_some_and(|v| v.len() == 64)
                        && source["picture_source_receipt"] == *receipt,
                    "图片源目录不符真实原像owner凭据"
                );
                if let Some(provided) = entry["picture_source_receipt"].as_str() {
                    ensure!(receipt.as_str() == Some(provided), "图片译文原像凭据不符");
                }
                if let Some(v) = entry["text"].as_str().filter(|s| *s != b.text) {
                    ensure!(
                        entry["picture_id"].as_str() == Some(id)
                            && entry["picture_source_receipt"].as_str() == receipt.as_str(),
                        "图片译文缺少本次完整真实原像/字段身份凭据"
                    );
                    if let Some(prev) = pics.insert(id.into(), v.to_owned()) {
                        ensure!(prev == v, "{name}: conflicting PictureText translations");
                    }
                }
                if let Some(f) = layout["assets"][id]["file"].as_str() {
                    match entry["picture_fit_width"].as_bool() {
                        Some(true) => {
                            fit.insert(f.into());
                        }
                        Some(false) => {
                            fit.remove(f);
                        }
                        None => {}
                    }
                }
            }
            if let Some(code) = b.wolf {
                if !entry.is_null() {
                    ensure!(
                        entry["wolf_export_schema"] == 8
                            && entry["wolf_codes"]
                                .as_array()
                                .is_some_and(|v| v.iter().any(|k| k == &code)),
                        "WOLF 翻译完整性校验失败：{name}"
                    );
                }
            }
        }
    }
    let mut applied = 0;
    for file in files {
        let name = file.strip_prefix(&stage)?.to_string_lossy();
        let name=if paths.engine==Engine::Wolf { std::borrow::Cow::Owned(name.replace('\\',"/")) } else { name };
        let src = read(&file)?;
        let (output, n) = patch_with_format(
            &src,
            &parse_mode(&src, false, paths.engine == Engine::Rm)?,
            &values[name.as_ref()],
            &pics,
            paths.engine == Engine::Mv,
            applied_state.as_ref().map(|state| (&original_catalog[name.as_ref()],state)),
        )?;
        if n > 0 {
            atomic(&file, |w| {
                w.write_all(output.as_bytes())?;
                Ok(())
            })?;
            applied += n;
        }
    }
    if layout.get("assets").is_some() {
        save(
            &stage.join("PictureText/editor.json"),
            &json!({"fit_width":fit,"released":true,"result_file":selected.file_name().and_then(|n|n.to_str())}),
        )?;
    }
    let old = folder.path().join("previous");
    if paths.scripts.exists() {
        fs::rename(&paths.scripts, &old)?;
    }
    if let Err(e) = fs::rename(&stage, &paths.scripts) {
        if old.exists() && fs::rename(&old, &paths.scripts).is_err() {
            bail!("旧脚本保留在 {}", folder.keep().display());
        }
        return Err(e.into());
    }
    Ok(applied)
}
