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
    let declared = declared_encoding(&p.game.join("RPG_RT.ini"))?;
    let detected = detect_with_player(&p.game, &modules.join("EasyRPG/Player.exe"))?;
    if let Some(code) = declared {
        ensure!(
            code == detected,
            "RPG_RT.ini 声明的源编码是 {code}，EasyRPG 根据数据库推测为 {detected}。为避免导出乱码，已停止本步骤。请在专业模式的「导出设置」选择这份游戏的实际源编码后重试。"
        );
    }
    Ok(detected)
}

// The INI keys are ASCII even when unrelated values (e.g. GameTitle) are
// legacy-encoded. Never infer the LCF encoding from the INI text encoding.
fn declared_encoding(path: &Path) -> Result<Option<String>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("无法读取源编码声明 RPG_RT.ini"),
    };
    ensure!(!bytes.contains(&0) && !bytes.starts_with(b"\xff\xfe") && !bytes.starts_with(b"\xfe\xff"),
        "RPG_RT.ini 不是可识别的单字节或 UTF-8 文本。请在「导出设置」手动选择实际源编码后重试。");
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes));
    let mut easy = false;
    let mut declared = None;
    for line in text.split(['\r', '\n']) {
        let line = line.trim();
        if line.starts_with([';', '#']) {
            continue;
        }
        if let Some(head) = line.strip_prefix('[') {
            // inih ends the section at its first ']' and keeps the previous
            // section when a malformed header has no closing bracket.
            if let Some((section, _)) = head.split_once(']') {
                // A whitespace-prefixed ';' ends inih's bracket search early.
                if !section.as_bytes().windows(2).any(|w| w[0].is_ascii_whitespace() && w[1] == b';') {
                    easy = section.eq_ignore_ascii_case("EasyRPG");
                }
            }
        } else if let Some((key, value)) = line.split_once(['=', ':']) {
            if !easy || !key.trim().eq_ignore_ascii_case("Encoding") {
                continue;
            }
            let value = value.split([';', '#']).next().unwrap_or("").trim();
            let code = match value.parse::<u32>() {
                _ if value.is_empty() || value.eq_ignore_ascii_case("auto") => None,
                Ok(0) => None,
                Ok(n) if codec(&n.to_string()).is_ok() => Some(n.to_string()),
                _ => bail!("RPG_RT.ini 中的源编码声明 {value:?} 无法确认。请在「导出设置」手动选择实际源编码后重试。"),
            };
            ensure!(
                declared.as_ref().is_none_or(|old| old == &code),
                "RPG_RT.ini 中有互相冲突的源编码声明。请在「导出设置」手动选择实际源编码后重试。"
            );
            declared = Some(code);
        }
    }
    Ok(declared.flatten())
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
fn ini(path: &Path, code: &str) -> Result<String> {
    if !path.exists() {
        return Ok(String::new());
    }
    let bytes = fs::read(path)?;
    if let Ok(v) = std::str::from_utf8(&bytes) {
        return Ok(v.trim_start_matches('\u{feff}').to_string());
    }
    let (v, _, errors) = codec(code)?.decode(&bytes);
    ensure!(!errors, "RPG_RT.ini 解码失败");
    Ok(v.into_owned())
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
    lcf_copy(&p.game, stage)?;
    let scope = &cfg["pro_mode_settings"]["export_scope"];
    let mut args = export_args(code, scope);
    let full = stage.join("FullScopeScripts");
    let frame_index = stage.join("frames.json");
    let inv = [
        "-export",
        "-pictureframes",
        frame_index.to_str().context("无效路径")?,
        "-inventoryscripts",
        full.to_str().context("无效路径")?,
        "-readcode",
        code,
        "-filereadcode",
        code,
        "-miscreadcode",
        code,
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
    ];
    if let Err(err) = rewrite(modules, stage, &inv, false) {
        out.log(&err.to_string());
    }
    let mut inventory = supplement::inventory(p, &full, scope)?;
    let picture_folder = stage.join("WindyPictureText");
    let records = recognition::prepare(p, modules, &picture_folder, out)?;
    let index = picture_folder.join("blocks.json");
    if index.is_file() {
        args.extend(["-pictureblocks", index.to_str().context("无效路径")?]);
    }
    rewrite(modules, stage, &args, false)?;
    let scripts = stage.join("StringScripts");
    ensure!(scripts.is_dir(), "RPGRewriter 未生成 StringScripts");
    {
        if let Some((_, title)) = ini(&p.game.join("RPG_RT.ini"), code)?
            .lines()
            .filter_map(|l| l.split_once('='))
            .find(|x| x.0.trim().eq_ignore_ascii_case("GameTitle"))
        {
            if scope["game_title"] == true {
                fs::write(
                    scripts.join("title.txt"),
                    format!("#GameTitle#\r\n{}\r\n", title.trim()),
                )?;
            } else {
                inventory["missing"]["game_title"]["title.txt"] =
                    json!([["", "", "GameTitle", title.trim()]]);
            }
        }
    }
    if picture_folder.exists() {
        scripts::copy_tree(&picture_folder, &scripts.join("PictureText"))?;
    }
    publish(p, &scripts)?;
    if let Ok(time) = fs::metadata(p.game.join("StringScripts_Origin"))?.created() {
        if let Ok(duration) = time.duration_since(std::time::UNIX_EPOCH) {
            inventory["origin"][1] = (duration.as_nanos() as u64).into();
        }
    }
    save(&p.work.join("extraction_inventory.json"), &inventory)?;
    save(&p.pictures.join("inventory.json"), &records)?;
    let mut settings = object(&p.settings())?;
    let rec = &mut settings["game_paths"][&p.key];
    rec["picture_text_scan_schema"] = 1.into();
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
fn rename(p: &Paths, modules: &Path, code: &str) -> Result<()> {
    let dir = tempfile::tempdir_in(&p.game)?;
    let stage = dir.path();
    let files = lcf_copy(&p.game, stage)?;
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
    let mut paths = object(&p.pictures.join("filenames.json"))?;
    let inv = object(&p.pictures.join("inventory.json"))?;
    let mut todo = resources
        .into_iter()
        .map(|f| stage.join(f))
        .collect::<Vec<_>>();
    let mut names = std::collections::HashMap::<String, Vec<String>>::new();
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
                let bytes = fs::read(&f)?;
                let name = rel.to_string_lossy().replace('\\', "/");
                let key = name
                    .strip_prefix("Picture/")
                    .filter(|t| !t.contains('/'))
                    .unwrap_or(&name);
                names
                    .entry(crate::raster::fingerprint(&bytes))
                    .or_default()
                    .push(key.to_string());
                changed.insert(dest, bytes);
            }
        }
    }
    for (name, r) in map(&inv) {
        let now = paths[name].as_str().unwrap_or(name);
        let rel = if now.contains('/') {
            now.to_string()
        } else {
            format!("Picture/{now}")
        };
        if !child(stage, &rel)?.is_file() {
            if let Some([path]) = names.get(s(&r["source"])).map(Vec::as_slice) {
                paths[name] = path.clone().into();
            }
        }
    }
    changed.insert(p.game.join("input.txt"), input.into_bytes());
    if !names.is_empty() {
        changed.insert(
            p.pictures.join("filenames.json"),
            serde_json::to_vec(&paths)?,
        );
    }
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
    let paths = lcf_copy(&p.game, dir)?;
    let scripts = dir.join("StringScripts");
    scripts::copy_tree(&p.scripts, &scripts)?;
    let mut changes = BTreeMap::new();
    let mut chars = std::collections::BTreeSet::new();
    for f in scripts::files(&scripts)? {
        let raw = read(&f)?;
        let mut stripped = String::new();
        let mut last = 0;
        for b in scripts::parse(&raw, false)? {
            if b.picture.is_some() {
                stripped.push_str(&raw[last..b.span.start]);
                last = b.span.end;
            }
        }
        stripped.push_str(&raw[last..]);
        chars.extend(stripped.chars());
        if last != 0 {
            fs::write(f, stripped)?;
        }
    }
    if p.scripts.join("PictureText/layout.json").exists() {
        let mut project = Project::open(p)?;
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
        changes.extend(plan.files);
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
    text = set_ini(
        &set_ini(&text, "RPG_RT", "FullPackageFlag", "1"),
        "EasyRPG",
        "Encoding",
        target,
    );
    let (encoded, _, bad) = codec(target)?.encode(&text);
    ensure!(!bad, "标题无法编码");
    changes.insert(file, encoded.into_owned());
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
        let program = match p.engine {
            Engine::Rm => modules.join("EasyRPG/Player.exe"),
            _ => p.game.join("Game.exe"),
        };
        Command::new(program).current_dir(&p.game).spawn()?;
        return Ok(());
    }
    let _lock = p.lock()?;
    if p.engine != Engine::Rm {
        return crate::other::task(name, p, modules, out);
    }
    let code = s(&settings["game_paths"][&p.key]["source_encoding"]);
    let src = if code == "auto" || code.is_empty() {
        detect_encoding(p, modules)?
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
            rename(p, modules, &src)?;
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

#[cfg(test)]
mod source_encoding_tests {
    use super::*;
    fn fixture(temp: &Path) -> Result<Paths> {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source_encoding_conflict");
        let game = temp.join("game");
        fs::create_dir(&game)?;
        for name in ["RPG_RT.ini", "RPG_RT.ldb", "RPG_RT.lmt", "Map0001.lmu"] {
            fs::copy(source.join(name), game.join(name))?;
        }
        Paths::new(temp, &game)
    }

    #[test]
    #[cfg(unix)]
    fn auto_detection_rejects_conflict_and_preserves_matching_codepages() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let p = fixture(temp.path())?;
        let modules = temp.path().join("modules");
        let player = modules.join("EasyRPG/Player.exe");
        fs::create_dir_all(player.parent().unwrap())?;
        let ini = p.game.join("RPG_RT.ini");
        for (code, detector) in [
            ("932", "ibm-943_P15A-2003"),
            ("936", "windows-936-2000"),
            ("950", "Big5"),
            ("1252", "ibm-5348_P100-1997"),
            ("65001", "UTF-8"),
        ] {
            // Deterministic stand-in for the detector process on Unix. This
            // tests the Windy guard, not EasyRPG's detection accuracy.
            fs::write(&player, format!("#!/bin/sh\nprintf '%s\\n' '{detector}'\n"))?;
            fs::set_permissions(&player, fs::Permissions::from_mode(0o755))?;
            fs::write(&ini, format!("[EasyRPG]\nEncoding={code}"))?;
            assert_eq!(detect_encoding(&p, &modules)?, code);
            let other = if code == "932" { "1252" } else { "932" };
            fs::write(&ini, format!("[EasyRPG]\nEncoding={other}"))?;
            let error = detect_encoding(&p, &modules).unwrap_err().to_string();
            assert!(error.contains(code) && error.contains(other), "{error}");
            fs::remove_file(&ini)?;
            assert_eq!(detect_encoding(&p, &modules)?, code);
        }
        Ok(())
    }

    #[test]
    #[cfg(windows)]
    fn bundled_player_conflict_with_synthetic_lcf() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let p = fixture(temp.path())?;
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let guess = detect_with_player(&p.game, &modules.join("EasyRPG/Player.exe"))?;
        let ini = p.game.join("RPG_RT.ini");
        // The pinned Linux detector guessed 1252 on this fixture. Do not
        // hard-code the guess: ICU versions/platforms may improve it.
        let declared = if guess == "932" { "1252" } else { "932" };
        fs::write(&ini, format!("[EasyRPG]\nEncoding={declared}"))?;
        let error = detect_encoding(&p, &modules).unwrap_err().to_string();
        assert!(error.contains(&guess) && error.contains(declared));
        fs::write(&ini, format!("[EasyRPG]\nEncoding={guess}"))?;
        assert_eq!(detect_encoding(&p, &modules)?, guess);
        fs::remove_file(&ini)?;
        assert_eq!(detect_encoding(&p, &modules)?, guess);
        Ok(())
    }

    #[test]
    fn numeric_hint_is_scoped_to_easyrpg_and_binary_safe() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("RPG_RT.ini");
        assert_eq!(declared_encoding(&path)?, None);
        for value in ["932", "936", "950", "949", "874", "1250", "1251", "1252", "65001"] {
            let mut raw = b"\xef\xbb\xbf[RPG_RT]\r\nGameTitle=\x83\x51\x81\x5b\r\nEncoding=936\r\n[eAsYrPg]\r\n; Encoding=950\r\n".to_vec();
            raw.extend_from_slice(format!(" encoding = {value} ; test\r\n[Other]\nEncoding=1252\n").as_bytes());
            fs::write(&path, raw)?;
            assert_eq!(declared_encoding(&path)?.as_deref(), Some(value));
        }
        Ok(())
    }
    #[test]
    fn unset_automatic_and_conflicting_declarations() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("RPG_RT.ini");
        for value in ["0", "", "AUTO"] {
            fs::write(&path, format!("[EasyRPG]\r\nEncoding={value}\r\n"))?;
            assert_eq!(declared_encoding(&path)?, None);
        }
        fs::write(&path, "[EasyRPG]\nEncoding=932\n[EasyRPG]\nEncoding=932")?;
        assert_eq!(declared_encoding(&path)?.as_deref(), Some("932"));
        for (first, second) in [("auto", "932"), ("932", "0"), ("0", "932")] {
            fs::write(&path, format!("[EasyRPG]\nEncoding={first}\nEncoding={second}"))?;
            assert!(declared_encoding(&path).is_err());
        }
        fs::write(&path, "[EasyRPG]\nEncoding=932\nEncoding=1252")?;
        assert!(declared_encoding(&path).is_err());
        fs::write(&path, "[Other]\rEncoding=950\r[EasyRPG]\r# Encoding=1252\rEncoding:00932 ; explicit")?;
        assert_eq!(declared_encoding(&path)?.as_deref(), Some("932"));
        fs::write(&path, "[EasyRPG] trailing text\r[Other\rEncoding:932")?;
        assert_eq!(declared_encoding(&path)?.as_deref(), Some("932"));
        fs::write(&path, "[EasyRPG]\n[Other ; ]\nEncoding=932")?;
        assert_eq!(declared_encoding(&path)?.as_deref(), Some("932"));
        fs::write(&path, "[EasyRPG]\n[Other # ]\nEncoding=932")?;
        assert_eq!(declared_encoding(&path)?, None);
        fs::write(&path, "[ EasyRPG ]\rEncoding=932")?;
        assert_eq!(declared_encoding(&path)?, None);
        fs::write(&path, b"\xff\xfe[\0E\0")?;
        assert!(declared_encoding(&path).is_err());
        fs::write(&path, b"[EasyRPG]\nEncoding=932\0")?;
        assert!(declared_encoding(&path).is_err());
        fs::write(&path, "[EasyRPG]\nEncoding=1256")?;
        assert!(declared_encoding(&path).is_err());
        Ok(())
    }
}
