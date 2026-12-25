use super::*;
use crate::{project::commit, raster::Glyphs};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    process::{Command, Stdio},
};
pub fn command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}
#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
#[cfg(windows)]
pub fn confirm(title: &str, message: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // SAFETY: both UTF-16 strings are terminated and live through MessageBoxW.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(message).as_ptr(),
            wide(title).as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        ) == IDYES
    }
}
#[cfg(windows)]
pub fn browse() -> Option<String> {
    use windows_sys::Win32::{System::Com::*, UI::Shell::*};
    let title = wide("选择游戏目录");
    let mut buffer = [0u16; 260];
    // SAFETY: the shell owns the PIDL until CoTaskMemFree. Both buffers live
    // for the entire modal call on the session thread.
    unsafe {
        let initialized = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let info = BROWSEINFOW {
            lpszTitle: title.as_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..Default::default()
        };
        let id = SHBrowseForFolderW(&info);
        let ok = !id.is_null() && SHGetPathFromIDListW(id, buffer.as_mut_ptr()) != 0;
        if !id.is_null() {
            CoTaskMemFree(id.cast());
        }
        if initialized {
            CoUninitialize();
        }
        ok.then(|| {
            String::from_utf16_lossy(
                &buffer[..buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len())],
            )
        })
    }
}
#[cfg(not(windows))]
pub fn confirm(_: &str, _: &str) -> bool {
    false
}
#[cfg(not(windows))]
pub fn browse() -> Option<String> {
    None
}
pub fn detect_encoding(p: &Paths, modules: &Path) -> Result<String> {
    detect_with_player(&p.game, &modules.join("EasyRPG/Player.exe"))
}
pub(crate) fn detect_with_player(game: &Path, player: &Path) -> Result<String> {
    let output = command(player)
        .current_dir(game)
        .arg("--detect-encoding")
        .output()?;
    ensure!(output.status.success(), "EasyRPG 编码检测失败");
    let code = match String::from_utf8(output.stdout)?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "utf-8" | "utf8" => "65001",
        "ibm-943_p15a-2003" => "932",
        "windows-936-2000" => "936",
        "windows-949-2000" => "949",
        "big5" | "windows-950" => "950",
        "windows-874-2000" => "874",
        "ibm-5348_p100-1997" | "windows-1252" => "1252",
        "ibm-5346_p100-1998" | "windows-1250" => "1250",
        "ibm-5347_p100-1998" | "windows-1251" => "1251",
        other => bail!("未知编码 {other}"),
    };
    Ok(code.into())
}
fn codec(code: &str) -> Result<&'static encoding_rs::Encoding> {
    use encoding_rs::*;
    Ok(match code {
        "932" => SHIFT_JIS,
        "936" => GBK,
        "950" => BIG5,
        "949" => EUC_KR,
        "874" => WINDOWS_874,
        "1250" => WINDOWS_1250,
        "1251" => WINDOWS_1251,
        "1252" => WINDOWS_1252,
        "65001" => UTF_8,
        _ => bail!("编码无效：{code}"),
    })
}
pub(crate) fn compatible(c: char) -> char {
    match c {
        '・' => '·',
        'ー' | '—' => '―',
        '♪' | '~' => '～',
        '⋯' => '…',
        '≫' => '》',
        '≪' => '《',
        '⇒' => '→',
        _ => c,
    }
}

/// Encoding= describes game data, not necessarily the encoding of the INI itself.
pub(crate) fn ini(path: &Path, code: &str) -> Result<String> {
    if !path.is_file() {
        return Ok(String::new());
    }
    let bytes = fs::read(path)?;
    if let Some(b) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return Ok(std::str::from_utf8(b)
            .context("RPG_RT.ini 的 UTF-8 BOM 与正文不符")?
            .to_owned());
    }
    if let Ok(v) = std::str::from_utf8(&bytes) {
        return Ok(v.to_owned());
    }
    let raw = String::from_utf8_lossy(&bytes);
    let hint = ini_value(&raw, "EasyRPG", "Encoding").unwrap_or("").trim();
    let mut seen = std::collections::HashSet::new();
    let mut choices = [
        code, hint, "932", "936", "950", "949", "874", "1252", "1250", "1251",
    ]
    .into_iter()
    .filter(|id| seen.insert(*id))
    .filter_map(|id| {
        let text = codec(id)
            .ok()?
            .decode_without_bom_handling_and_without_replacement(&bytes)?;
        Some((text, id))
    });
    let (first, id) = choices.next().context("RPG_RT.ini 解码失败")?;
    let half = |v: &str| v.chars().any(|c| ('｡'..='ﾟ').contains(&c));
    let kana = |v: &str| {
        v.chars()
            .filter(|c| matches!(c,'ぁ'..='ゖ'|'ァ'..='ヺ'))
            .count()
    };
    if id != hint && half(&first) {
        if let Some((v, _)) =
            choices.find(|(v, k)| *k == hint && !half(v) && kana(v) > kana(&first))
        {
            return Ok(v.into_owned());
        }
    }
    Ok(first.into_owned())
}

pub(crate) fn ini_value<'a>(raw: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut active = false;
    for line in raw.lines() {
        let stripped = line.trim();
        if let Some(name) = stripped.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            active = name.trim().eq_ignore_ascii_case(section);
        } else if active {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Only the original, root-level Japanese notes are eligible. Unrepresentable
/// text is kept byte-for-byte and reported instead of substituting '?'.
fn convert_notes(game: &Path, out: &Events) -> Result<()> {
    let mut changes = BTreeMap::new();
    for entry in fs::read_dir(game)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file()
            || !path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("txt"))
        {
            continue;
        }
        let raw = fs::read(&path)?;
        if std::str::from_utf8(&raw).is_ok() || raw.contains(&0) {
            continue;
        }
        for enc in [encoding_rs::SHIFT_JIS, encoding_rs::EUC_JP] {
            let Some(text) = enc.decode_without_bom_handling_and_without_replacement(&raw) else {
                continue;
            };
            if !text.chars().any(|c| matches!(c,'ぁ'..='ゖ'|'ァ'..='ヺ')) {
                continue;
            }
            let (bytes, _, loss) = encoding_rs::GBK.encode(&text);
            if loss {
                out.log(&format!(
                    "说明文件含 GBK 不能表示的字符，保留原始字节：{}",
                    path.display()
                ));
            } else if bytes.as_ref() != raw {
                changes.insert(path, bytes.into_owned());
            }
            break;
        }
    }
    commit(changes)
}
fn set_ini(text: &str, section: &str, key: &str, value: &str) -> String {
    let mut result = Vec::new();
    let mut active = false;
    let mut found = false;
    let header = format!("[{section}]");
    for line in text.lines() {
        if line.trim().starts_with('[') {
            if active && !found {
                result.push(format!("{key}={value}"));
                found = true;
            }
            active = line.trim().eq_ignore_ascii_case(&header);
        }
        if active
            && line
                .split_once('=')
                .is_some_and(|t| t.0.trim().eq_ignore_ascii_case(key))
        {
            if !found {
                result.push(format!("{key}={value}"));
                found = true;
            }
        } else {
            result.push(line.to_string());
        }
    }
    if !found {
        if !active {
            result.push(header);
        }
        result.push(format!("{key}={value}"));
    }
    result.join("\r\n") + "\r\n"
}
fn install_rtp(p: &Paths, modules: &Path, cfg: &Value) -> Result<()> {
    let selected: Vec<_> = map(&cfg["pro_mode_settings"]["rtp_options"])
        .filter_map(|(k, v)| (v == true).then_some(k))
        .collect();
    if selected.is_empty() {
        return Ok(());
    }
    install_packs(
        &p.game,
        &modules.join("RTPCollection/rtp-content.zip"),
        selected.into_iter().map(String::as_str),
    )
}
pub(crate) fn install_packs<'a>(
    game: &Path,
    archive: &Path,
    selected: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(archive)?)?;
    let manifest: Value = serde_json::from_reader(zip.by_name("manifest.json")?)?;
    ensure!(manifest["schema"] == 1, "不支持的 RTP 资源库");
    for pack in selected {
        let entries = manifest["packs"][pack]
            .as_array()
            .context("未知 RTP 类型")?;
        for record in entries {
            if record["directory"] == true {
                continue;
            }
            let mut raw = STANDARD.decode(s(&record["name"]))?;
            // The original RTP ZIP writer changed trail byte 0x5c into 0x2f.
            if matches!(pack, "2000fix" | "2003zh_tw") {
                if let Some(first) = raw.iter().position(|b| *b == b'/') {
                    for b in &mut raw[first + 1..] {
                        if *b == b'/' {
                            *b = b'\\';
                        }
                    }
                }
            }
            let enc = match pack {
                "2000fix" => encoding_rs::GBK,
                "2003zh_tw" => encoding_rs::BIG5,
                _ if std::str::from_utf8(&raw).is_ok() => encoding_rs::UTF_8,
                _ => encoding_rs::SHIFT_JIS,
            };
            let (name, _, bad) = enc.decode(&raw);
            ensure!(!bad, "RTP 文件名解码失败");
            ensure!(!name.contains(['\\', ':']), "无效的 RTP 路径：{name}");
            let target = child(game, &name)?;
            if target.exists()
                || target
                    .extension()
                    .is_some_and(|n| n.eq_ignore_ascii_case("png"))
                    && target.with_extension("xyz").exists()
            {
                continue;
            }
            let hash = s(&record["sha256"]);
            let mut bytes = vec![];
            zip.by_name(&format!("blobs/{hash}"))?
                .read_to_end(&mut bytes)?;
            ensure!(
                record["size"] == bytes.len() && format!("{:x}", Sha256::digest(&bytes)) == hash,
                "RTP 资源校验失败"
            );
            let dir = target.parent().unwrap();
            fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(&bytes)?;
            temp.persist_noclobber(target)?;
        }
    }
    Ok(())
}
fn rewrite(modules: &Path, dir: &Path, args: &[&str], answer: bool) -> Result<()> {
    run_rewriter(
        &modules.join("RPGRewriter/RPGRewriter.exe"),
        dir,
        args,
        answer,
    )
}
pub(crate) fn run_rewriter(exe: &Path, dir: &Path, args: &[&str], answer: bool) -> Result<()> {
    let mut cmd = command(exe);
    // RPGRewriter rejects Win32 verbatim paths but still exits with code zero.
    let dir = PathBuf::from(crate::storage::display_path(&std::path::absolute(dir)?));
    cmd.current_dir(&dir).arg(dir.join("RPG_RT.lmt")).args(args);
    let mut process = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if answer {
        process.stdin.take().unwrap().write_all(b"Y\n")?;
    }
    let output = process.wait_with_output()?;
    ensure!(
        output.status.success(),
        "RPGRewriter 失败：{} {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(())
}
pub(crate) fn lcf_copy(game: &Path, to: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    for entry in fs::read_dir(game)? {
        let path = entry?.path();
        let ext = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if path.is_file()
            && (matches!(ext.as_str(), "lmt" | "lmu" | "ldb")
                || matches!(
                    path.file_name().unwrap().to_str(),
                    Some("input.txt" | "UserSettings.txt")
                ))
        {
            fs::copy(&path, to.join(path.file_name().unwrap()))?;
            if ext != "txt" {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}
pub(crate) fn export_args<'a>(code: &'a str, scope: &Value) -> Vec<&'a str> {
    let mut args = vec![
        "-export",
        "-readcode",
        code,
        "-filereadcode",
        code,
        "-miscreadcode",
        code,
    ];
    for (k, flag) in [
        ("map_names", "-mapnames"),
        ("map_event_names", "-mapeventnames"),
        ("switch_names", "-switchnames"),
        ("variable_names", "-variablenames"),
        ("common_event_names", "-commoneventnames"),
        ("troop_names", "-troopnames"),
    ] {
        args.extend([flag, if scope[k] == true { "Y" } else { "N" }]);
    }
    args
}
fn export(p: &Paths, modules: &Path, cfg: &Value, code: &str, out: &Events) -> Result<()> {
    let temp = tempfile::tempdir_in(&p.game)?;
    let stage = temp.path();
    let lcf_snapshot = crate::legacy_picture::runtime::lcf_identity(p)?;
    lcf_copy(&p.game, stage)?;
    ensure!(
        crate::legacy_picture::runtime::lcf_identity(p)? == lcf_snapshot,
        "原工程在复制实际帧数据时已变化"
    );
    let scope = &cfg["pro_mode_settings"]["export_scope"];
    let mut args = export_args(code, scope);
    let full = stage.join("FullScopeScripts");
    let frame_index = stage.join("frames.json");
    let scope_args = [
        "-mapnames",
        "Y",
        "-mapeventnames",
        "Y",
        "-switchnames",
        "Y",
        "-variablenames",
        "Y",
        "-commoneventnames",
        "Y",
        "-troopnames",
        "Y",
    ]
    .map(str::to_owned)
    .to_vec();
    let frames = crate::legacy_picture::project_scan::load_references(
        &frame_index,
        code,
        Some((&full, scope_args)),
        None,
        |args| {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            rewrite(modules, stage, &args, false)
        },
    )?;
    let mut inventory = supplement::inventory(p, modules, &full, code)?;
    let picture_folder = stage.join("WindyPictureText");
    let japanese = crate::legacy_picture::runtime::japanese_source(
        cfg["translate_config"]["source_language"]
            .as_str()
            .unwrap_or("日语"),
    );
    let (records, picture_snapshot) = crate::legacy_picture::runtime::prepare(
        p,
        modules,
        &picture_folder,
        code,
        japanese,
        frames.usages,
        out,
    )?;
    let index = picture_folder.join("blocks.json");
    if index.is_file() {
        args.extend(["-pictureblocks", index.to_str().context("无效路径")?]);
    }
    rewrite(modules, stage, &args, false)?;
    let scripts = stage.join("StringScripts");
    ensure!(scripts.is_dir(), "RPGRewriter 未生成 StringScripts");
    {
        if let Some(title) = ini_value(
            &ini(&p.game.join("RPG_RT.ini"), code)?,
            "RPG_RT",
            "GameTitle",
        ) {
            if scope["game_title"] == true {
                fs::write(
                    scripts.join("title.txt"),
                    format!("#GameTitle#\r\n{}\r\n", title.trim()),
                )?;
            }
            if !title.trim().is_empty() {
                inventory["missing"]["game_title"]["title.txt"] =
                    json!([["", "", "GameTitle", title.trim()]]);
            }
        }
    }
    if picture_folder.exists() {
        scripts::copy_tree(&picture_folder, &scripts.join("PictureText"))?;
    }
    picture_snapshot.verify(p, modules, code)?;
    ensure!(
        crate::legacy_picture::runtime::lcf_identity(p)? == lcf_snapshot,
        "实际帧/源工程在导出时变化，请重试"
    );
    supplement::subtract_existing(&mut inventory, &scripts)?;
    publish(p, &scripts)?;
    inventory["origin"] = supplement::identity(p)?;
    save(&p.work.join("extraction_inventory.json"), &inventory)?;
    save(&p.pictures.join("inventory.json"), &records)?;
    let mut settings = object(&p.settings())?;
    let rec = &mut settings["game_paths"][&p.key];
    rec["picture_text_scan_schema"] = crate::legacy_picture::runtime::SCHEMA.into();
    rec["picture_source_japanese"] = japanese.into();
    rec["picture_catalog_pending"] = true.into();
    save(&p.settings(), &settings)
}
pub fn publish(p: &Paths, scripts: &Path) -> Result<()> {
    let origin = p.game.join("StringScripts_Origin");
    // Finish both new trees before touching the user's two working trees.
    let stage = tempfile::tempdir_in(&p.game)?;
    let copy = stage.path().join("origin");
    scripts::copy_tree(scripts, &copy)?;
    let backup = tempfile::Builder::new()
        .prefix("windy-export-")
        .tempdir_in(&p.game)?;
    let mut moves = Vec::new();
    for current in [&p.scripts, &origin] {
        if current.exists() {
            moves.push((
                current.clone(),
                backup.path().join(current.file_name().unwrap()),
            ));
        }
    }
    let had_previous = !moves.is_empty();
    moves.extend([(scripts.to_owned(), p.scripts.clone()), (copy, origin)]);
    for (i, (src, dest)) in moves.iter().enumerate() {
        if let Err(e) = fs::rename(src, dest) {
            for (a, b) in moves[..i].iter().rev() {
                if fs::rename(b, a).is_err() {
                    let recovery = backup.keep();
                    bail!("脚本恢复失败，原文件保留在 {}", recovery.display());
                }
            }
            return Err(e.into());
        }
    }
    if had_previous {
        let _ = backup.keep();
    }
    Ok(())
}
fn rename(p: &Paths, modules: &Path, code: &str, out: &Events) -> Result<()> {
    let saved_layout = object(&p.scripts.join("PictureText/layout.json"))?;
    let active = crate::legacy_picture::runtime::active_layout(&saved_layout);
    let snapshot = if active {
        ensure!(
            object(&p.game.join("StringScripts_Origin/PictureText/layout.json"))? == saved_layout,
            "实际原始脚本与当前新布局不一致"
        );
        Some(crate::legacy_picture::runtime::SourceSnapshot::capture(
            p, modules, code,
        )?)
    } else {
        None
    };
    let lcf_snapshot = crate::legacy_picture::runtime::lcf_identity(p)?;
    let dir = tempfile::tempdir_in(&p.game)?;
    let stage = dir.path();
    let files = lcf_copy(&p.game, stage)?;
    // RPGRewriter -F enumerates physical resource directories, not just
    // the LCF references. Match the original flow by staging those files
    // before asking for its actual filename list.
    let mut resources = vec![];
    for folder in [
        "Backdrop",
        "Battle",
        "Battle2",
        "BattleCharSet",
        "BattleWeapon",
        "CharSet",
        "ChipSet",
        "FaceSet",
        "Frame",
        "GameOver",
        "Monster",
        "Movie",
        "Music",
        "Panorama",
        "Picture",
        "Sound",
        "System",
        "System2",
        "Title",
    ] {
        let src = p.game.join(folder);
        if src.is_dir() {
            scripts::copy_tree(&src, &stage.join(folder))?;
            resources.push(folder);
        }
    }
    let staged_sources = snapshot
        .as_ref()
        .map(|_| crate::legacy_picture::runtime::capture_stage_rename_sources(stage))
        .transpose()?;
    rewrite(
        modules,
        stage,
        &[
            "-F",
            "Y",
            "-readcode",
            code,
            "-filereadcode",
            code,
            "-miscreadcode",
            code,
        ],
        false,
    )?;
    let list = read(&stage.join("filelist.txt"))?;
    let mut input = String::new();
    let mut previous = "";
    for line in list.lines() {
        if line.trim() == "___" && !previous.is_empty() {
            for ch in previous.chars() {
                if ch.is_ascii() {
                    input.push(ch)
                } else {
                    input.push_str(&format!("u{:04x}", ch as u32));
                }
            }
            previous = "";
        } else {
            input.push_str(line);
            previous = line;
        }
        input.push_str("\r\n");
    }
    fs::write(stage.join("input.txt"), input.as_bytes())?;
    rewrite(
        modules,
        stage,
        &[
            "-rewrite",
            "-all",
            "-readcode",
            code,
            "-filereadcode",
            code,
            "-miscreadcode",
            code,
            "-writecode",
            code,
            "-filewritecode",
            code,
            "-miscwritecode",
            code,
            "-log",
            "null",
        ],
        true,
    )?;
    let mut changed = BTreeMap::new();
    for f in files {
        let bytes = fs::read(stage.join(f.file_name().unwrap()))?;
        ensure!(!bytes.is_empty(), "重写结果为空");
        if bytes != fs::read(&f)? {
            changed.insert(f, bytes);
        }
    }
    let mut todo = resources
        .into_iter()
        .map(|f| stage.join(f))
        .collect::<Vec<_>>();
    while let Some(dir) = todo.pop() {
        for e in fs::read_dir(dir)? {
            let item = e?;
            let f = item.path();
            if item.file_type()?.is_dir() {
                todo.push(f);
                continue;
            }
            let rel = f.strip_prefix(stage)?;
            let dest = p.game.join(rel);
            if !dest.exists() {
                changed.insert(dest, fs::read(&f)?);
            }
        }
    }
    changed.insert(p.game.join("input.txt"), input.into_bytes());
    if let Some(snapshot) = snapshot {
        let (catalog, names, aliases) = crate::legacy_picture::runtime::stage_rename_catalog(
            p,
            stage,
            modules,
            code,
            &saved_layout,
            staged_sources.as_ref().context("缺少重命名临时原图身份")?,
            out,
        )?;
        // Raw inventory apart from already recorded writeback/status must
        // also stay equal. The new actual filename and its extensionless
        // alias are the only allowable layout mutations.
        let previous_inventory = object(&p.pictures.join("inventory.json"))?;
        let mut inventory = serde_json::to_value(&catalog.inventory)?;
        ensure!(
            map(&inventory).count() == map(&previous_inventory).count(),
            "重命名后原图片源集合变化"
        );
        for (name, row) in inventory.as_object_mut().unwrap() {
            let mut previous = previous_inventory[name].clone();
            let old = previous.as_object_mut().context("缺少原图片记录")?;
            let wb = old.remove("writeback");
            let result = old.remove("result");
            ensure!(&previous == row, "重命名后实际图片记录变化：{name}");
            if let Some(v) = wb {
                row["writeback"] = v;
            }
            if let Some(v) = result {
                row["result"] = v;
            }
        }
        for root in [&p.scripts, &p.game.join("StringScripts_Origin")] {
            let folder = root.join("PictureText");
            changed.insert(
                folder.join("layout.json"),
                serde_json::to_vec_pretty(&catalog.layout)?,
            );
            changed.insert(
                folder.join("blocks.json"),
                serde_json::to_vec_pretty(&catalog.blocks)?,
            );
            changed.insert(
                folder.join("pending.json"),
                serde_json::to_vec_pretty(&catalog.pending)?,
            );
        }
        changed.insert(
            p.pictures.join("inventory.json"),
            serde_json::to_vec(&inventory)?,
        );
        changed.insert(
            p.pictures.join("filenames_v3.json"),
            serde_json::to_vec(&names)?,
        );
        changed.insert(
            p.pictures.join("renamed_sources_v3.json"),
            serde_json::to_vec(&aliases)?,
        );
        snapshot.verify(p, modules, code)?;
    }
    ensure!(
        crate::legacy_picture::runtime::lcf_identity(p)? == lcf_snapshot,
        "原工程在重写文件名期间已变化"
    );
    commit(changed)
}
fn import(
    p: &Paths,
    modules: &Path,
    cfg: &Value,
    src: &str,
    target: &str,
    out: &Events,
) -> Result<()> {
    let temp = tempfile::tempdir_in(&p.game)?;
    let dir = temp.path();
    let lcf_snapshot = crate::legacy_picture::runtime::lcf_identity(p)?;
    let paths = lcf_copy(&p.game, dir)?;
    ensure!(
        crate::legacy_picture::runtime::lcf_identity(p)? == lcf_snapshot,
        "原工程在复制实际帧数据时已变化"
    );
    let mut picture_guard = None;
    let scripts = dir.join("StringScripts");
    scripts::copy_tree(&p.scripts, &scripts)?;
    let mut changes = BTreeMap::new();
    // Kai and the staged writer must see the same actual text. The structural
    // prefix/suffix, event headers, resource names and comments are not text.
    let mut chars = std::collections::BTreeSet::from([' ', '\\']);
    for f in scripts::files(&scripts)? {
        let raw = read(&f)?;
        let mut staged = String::with_capacity(raw.len());
        let mut last = 0;
        for block in scripts::parse(&raw, false)? {
            staged.push_str(&raw[last..block.span.start]);
            if block.picture.is_none() {
                for c in raw[block.span.clone()].chars() {
                    let c = if target == "65001" { c } else { compatible(c) };
                    staged.push(c);
                    if !matches!(c, '\r' | '\n') {
                        chars.insert(c);
                    }
                }
            }
            last = block.span.end;
        }
        staged.push_str(&raw[last..]);
        if staged != raw {
            fs::write(f, staged)?;
        }
    }
    if p.scripts.join("PictureText/layout.json").exists() {
        let mut project = Project::open(p)?;
        if project.album.stale {
            out.log("旧图片布局已失效。本次只导入普通文本；请重新识别图片文字后再应用新图片译文。");
        } else {
            project.album.read_scripts(p, &project.catalog)?;
            let mut glyphs = Glyphs::new(p, modules, target, settings::language(cfg));
            let plan = import_images::Plan::inspect(&project, &mut glyphs, false, true, out)?;
            let count = plan
                .outcomes
                .values()
                .filter(|(action, _)| matches!(*action, "skip" | "mixed"))
                .count();
            if count > 0 {
                out.log(&format!("本次导入有{count}张图片需要核对。"));
            }
            picture_guard = Some(plan.guard);
            changes.extend(plan.files);
        }
    }
    if target != src {
        fs::write(dir.join(".windy-encoding-input.txt"), "")?;
        rewrite(
            modules,
            dir,
            &[
                "-rewrite",
                "-all",
                "-keepresourcepaths",
                "-input",
                ".windy-encoding-input",
                "-log",
                "null",
                "-nolimit",
                "2",
                "-readcode",
                src,
                "-filereadcode",
                src,
                "-miscreadcode",
                src,
                "-writecode",
                target,
                "-filewritecode",
                target,
                "-miscwritecode",
                target,
                "-forceresave",
            ],
            true,
        )?;
    }
    let player = modules.join("EasyRPG/Player.exe");
    let mut widths = Vec::new();
    for query in [false, true] {
        let mut cmd = command(&player);
        cmd.args(["--measure-widths", target, "--project-path"])
            .arg(&p.game);
        if query {
            cmd.arg("--message-font-slots");
        } else {
            cmd.args(["--font-language", settings::language(cfg)]);
        }
        let mut proc = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if !query {
            let text = chars
                .iter()
                .map(|c| (*c as u32).to_string())
                .collect::<Vec<_>>()
                .join(" ");
            proc.stdin.take().unwrap().write_all(text.as_bytes())?;
        }
        let result = proc.wait_with_output()?;
        ensure!(result.status.success(), "EasyRPG 字宽测量失败");
        widths.extend(result.stdout);
    }
    let table = dir.join("kai-message-widths.txt");
    fs::write(&table, widths)?;
    rewrite(
        modules,
        dir,
        &[
            "-import",
            "-keepresourcepaths",
            "-readcode",
            target,
            "-filereadcode",
            target,
            "-miscreadcode",
            target,
            "-writecode",
            target,
            "-filewritecode",
            target,
            "-miscwritecode",
            target,
            "-nolimit",
            if target == "65001" { "2" } else { "1" },
            "-widthtable",
            table.to_str().context("无效路径")?,
        ],
        false,
    )?;
    for path in paths {
        let bytes = fs::read(dir.join(path.file_name().unwrap()))?;
        ensure!(!bytes.is_empty(), "游戏数据为空，已停止写回");
        if fs::read(&path)? != bytes {
            changes.insert(path, bytes);
        }
    }
    let file = p.game.join("RPG_RT.ini");
    let mut text = ini(&file, src)?;
    if p.scripts.join("title.txt").is_file() {
        if let Some(title) = read(&p.scripts.join("title.txt"))?.lines().nth(1) {
            text = set_ini(&text, "RPG_RT", "GameTitle", title);
        }
    }
    if target != "65001" {
        if let Some(title) = ini_value(&text, "RPG_RT", "GameTitle") {
            text = set_ini(
                &text,
                "RPG_RT",
                "GameTitle",
                &title.chars().map(compatible).collect::<String>(),
            );
        }
    }
    text = set_ini(
        &set_ini(&text, "RPG_RT", "FullPackageFlag", "1"),
        "EasyRPG",
        "Encoding",
        target,
    );
    let (encoded, _, bad) = codec(target)?.encode(&text);
    ensure!(!bad, "标题无法编码");
    let mut ini_bytes = if target == "65001" {
        b"\xef\xbb\xbf".to_vec()
    } else {
        Vec::new()
    };
    ini_bytes.extend_from_slice(&encoded);
    changes.insert(file, ini_bytes);
    let meta = p.game.join("language/default/meta.ini");
    let old = if meta.exists() {
        read(&meta)?
    } else {
        String::new()
    };
    changes.insert(
        meta,
        set_ini(&old, "Language", "Code", settings::language(cfg)).into_bytes(),
    );
    let mut config = object(&p.settings())?;
    config["game_paths"][&p.key]["source_encoding"] = target.into();
    changes.insert(p.settings(), serde_json::to_vec_pretty(&config)?);
    ensure!(
        crate::legacy_picture::runtime::lcf_identity(p)? == lcf_snapshot,
        "原工程在导入提交前已变化"
    );
    if let Some(guard) = picture_guard {
        guard.verify(p, modules)?;
    }
    commit(changes)
}
pub fn task(
    name: &str,
    p: &Paths,
    modules: &Path,
    cfg: &Value,
    settings: &Value,
    out: &Events,
) -> Result<()> {
    if name == "start_game" {
        let local = p.game.join("Player.exe");
        let _lock = p.lock()?;
        let persisted = object(&p.settings())?;
        let profile = if persisted.as_object().is_some_and(|m| m.is_empty()) {
            settings
        } else {
            &persisted
        };
        let src = s(&profile["game_paths"][&p.key]["source_encoding"]);
        let bundled = modules.join("EasyRPG/Player.exe");
        let utf8 = p.engine == Engine::Rm
            && if bundled.is_file() {
                // A current game can have replaced bytes at the same path.
                // Do not use an obsolete profile to launch a legacy interpreter
                // for UTF-8 data. A detection error must not launch a player.
                detect_encoding(p, modules)? == "65001"
            } else {
                // A legacy game with a previously registered encoding may still
                // have only its own native executable, as in the Python path.
                // Without a detector, never guess an unknown encoding.
                ensure!(
                    !src.is_empty() && src != "auto",
                    "缺少兼容播放器且无法确认当前游戏的数据编码"
                );
                src == "65001"
            };
        let program = if utf8 {
            [local, bundled]
                .into_iter()
                .find(|f| f.is_file())
                .context("UTF-8 游戏需要工程内或随附的兼容 Player.exe；未启动 RPG_RT.exe。")?
        } else {
            [local, p.game.join("Game.exe"), p.game.join("RPG_RT.exe")]
                .into_iter()
                .find(|f| f.is_file())
                .context("未在游戏目录中找到 Player.exe、Game.exe 或 RPG_RT.exe。")?
        };
        Command::new(&program)
            .current_dir(&p.game)
            .spawn()
            .with_context(|| format!("启动游戏失败：{}", program.display()))?;
        return Ok(());
    }
    let _lock = p.lock()?;
    if p.engine != Engine::Rm {
        return crate::other::task(name, p, modules, out);
    }
    // Read the persisted project profile under the same lock as the task.
    // The empty fallback only covers a yet-to-be-persisted explicit profile.
    let persisted = object(&p.settings())?;
    let settings = if persisted.as_object().is_some_and(|m| m.is_empty()) {
        settings
    } else {
        &persisted
    };
    let code = s(&settings["game_paths"][&p.key]["source_encoding"]);
    let src = if name == "initialize" || code == "auto" || code.is_empty() {
        let actual = detect_encoding(p, modules)?;
        if name == "initialize" && actual != code {
            // Easy flow uses the same initialization and reloads the saved
            // profile before export. Existing optional-field/picture metadata
            // and unrelated path profiles are left intact.
            let mut updated = settings.clone();
            updated["game_paths"][&p.key]["source_encoding"] = actual.clone().into();
            save(&p.settings(), &updated)?;
        }
        actual
    } else {
        code.to_owned()
    };
    let target = if settings["output_settings"]["mode"] == "legacy" {
        s(&settings["output_settings"]["legacy_encoding"])
    } else {
        "65001"
    };
    match name {
        "initialize" => {
            install_rtp(p, modules, cfg)?;
            if settings["output_settings"]["mode"] == "legacy" && src == "932" {
                convert_notes(&p.game, out)?;
            }
            let player = p.game.join("Player.exe");
            if !player.exists() {
                fs::copy(modules.join("EasyRPG/Player.exe"), player)?;
            }
            out.status("初始化完成");
        }
        "export" => {
            export(p, modules, cfg, &src, out)?;
            out.status("导出文本完成");
        }
        "import" => {
            import(p, modules, cfg, &src, target, out)?;
            out.status("导入文本完成");
        }
        "rename" if target == "65001" => out.status("已保留原文件名"),
        "rename" => {
            rename(p, modules, &src, out)?;
            out.status("文件名重写完成");
        }
        _ => bail!("不支持该引擎任务：{name}"),
    }
    Ok(())
}

#[cfg(windows)]
pub fn notify(success: bool) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn visit(hwnd: HWND, flag: isize) -> i32 {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != std::process::id() || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            if GetForegroundWindow() == hwnd {
                return 0;
            }
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_INFO | NIF_TIP,
                dwInfoFlags: if flag != 0 { NIIF_INFO } else { NIIF_WARNING },
                ..Default::default()
            };
            let title = wide("WindyTranslator");
            let message = wide(if flag != 0 {
                "当前任务已完成"
            } else {
                "当前任务出现问题"
            });
            data.szTip[..title.len()].copy_from_slice(&title);
            data.szInfoTitle[..title.len()].copy_from_slice(&title);
            data.szInfo[..message.len()].copy_from_slice(&message);
            Shell_NotifyIconW(NIM_DELETE, &data);
            Shell_NotifyIconW(NIM_ADD, &data);
            FlashWindow(hwnd, 1);
        }
        0
    }
    unsafe {
        EnumWindows(Some(visit), success as isize);
    }
}
#[cfg(not(windows))]
pub fn notify(_: bool) {}
