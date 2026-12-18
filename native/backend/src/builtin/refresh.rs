//! Only rewrite the map revision inside the party-location chunk.
use super::*;
use chrono::{DateTime, Local, Utc};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    time::SystemTime,
};

pub const WARNING:&str="下次读档时将重新加载当前地图和事件，保留玩家位置、开关、变量和队伍数据。\n事件执行进度会重置，NPC 位置、移动路线和临时删除状态可能重置，并行事件可能重新执行。\n请先关闭游戏，勿使用剧情、强制移动或乘降载具过程中的存档。";
const SAVE: &[u8] = b"\x0bLcfSaveData";
const MAP: &[u8] = b"\x0aLcfMapUnit";
const REV: u32 = 0x83;
fn bytes(path: &Path) -> Result<Vec<u8>> {
    const LIMIT: u64 = 128 * 1024 * 1024;
    let mut v = vec![];
    fs::File::open(path)?.take(LIMIT + 1).read_to_end(&mut v)?;
    ensure!(
        v.len() as u64 <= LIMIT,
        "文件超过 128 MiB，未处理：{}",
        path.display()
    );
    Ok(v)
}
fn uint(data: &[u8], i: &mut usize) -> Result<u32> {
    let mut n = 0u32;
    for _ in 0..5 {
        let b = *data.get(*i).context("LCF 整数字段被截断。")?;
        *i += 1;
        n = n.checked_mul(128).context("LCF 整数字段超过 32 位。")? | u32::from(b & 127);
        if b & 128 == 0 {
            return Ok(n);
        }
    }
    anyhow::bail!("LCF 整数字段长度异常。")
}
fn encode(mut n: u32) -> Vec<u8> {
    let mut v = vec![(n & 127) as u8];
    n >>= 7;
    while n > 0 {
        v.push((n & 127) as u8 | 128);
        n >>= 7;
    }
    v.reverse();
    v
}
#[derive(Clone, Copy)]
struct Chunk {
    start: usize,
    len_at: usize,
    data: usize,
    end: usize,
}
struct Chunks<'a> {
    raw: &'a [u8],
    fields: BTreeMap<u32, Chunk>,
    stop: usize,
}
impl<'a> Chunks<'a> {
    fn parse(raw: &'a [u8], mut i: usize, terminated: bool) -> Result<Self> {
        let mut fields = BTreeMap::new();
        while i < raw.len() {
            let start = i;
            let tag = uint(raw, &mut i)?;
            if tag == 0 {
                ensure!(i == raw.len(), "LCF 结束标记之后存在额外数据，未处理。");
                return Ok(Self {
                    raw,
                    fields,
                    stop: start,
                });
            }
            let len_at = i;
            let n = uint(raw, &mut i)? as usize;
            ensure!(n <= raw.len() - i, "LCF 区块 0x{tag:X} 长度越界。");
            ensure!(
                fields
                    .insert(
                        tag,
                        Chunk {
                            start,
                            len_at,
                            data: i,
                            end: i + n
                        }
                    )
                    .is_none(),
                "LCF 包含重复区块 0x{tag:X}，未处理。"
            );
            i += n;
        }
        ensure!(!terminated, "玩家位置区块缺少结束标记。");
        Ok(Self {
            raw,
            fields,
            stop: i,
        })
    }
    fn int(&self, key: u32) -> Result<u32> {
        let Some(c) = self.fields.get(&key) else {
            return Ok(0);
        };
        let mut i = c.data;
        let n = uint(&self.raw[..c.end], &mut i)?;
        ensure!(i == c.end, "LCF 整数区块 0x{key:X} 长度不正确。");
        Ok(n)
    }
    fn without_revision(&self) -> Vec<u8> {
        match self.fields.get(&REV) {
            Some(c) => [&self.raw[..c.start], &self.raw[c.end..]].concat(),
            None => self.raw.to_vec(),
        }
    }
}
fn party(raw: &[u8]) -> Result<(Chunk, Chunks<'_>)> {
    ensure!(raw.starts_with(SAVE), "文件不是标准 LcfSaveData 存档。");
    let block = *Chunks::parse(raw, SAVE.len(), false)?
        .fields
        .get(&0x68)
        .context("存档缺少玩家位置区块。")?;
    let fields = Chunks::parse(&raw[block.data..block.end], 0, true)?;
    ensure!(
        (1..=9999).contains(&fields.int(11)?),
        "存档地图编号不在标准 Map0001–Map9999 范围内。"
    );
    Ok((block, fields))
}
fn patch(raw: &[u8], value: u32) -> Result<Vec<u8>> {
    let (outer, p) = party(raw)?;
    let mut payload = p.raw.to_vec();
    let val = encode(value);
    let mut replacement = vec![];
    let (start, end) = if let Some(c) = p.fields.get(&REV) {
        (c.len_at, c.end)
    } else {
        let pos = p
            .fields
            .range((REV + 1)..)
            .map(|(_, v)| v.start)
            .min()
            .unwrap_or(p.stop);
        replacement.extend(encode(REV));
        (pos, pos)
    };
    replacement.extend(encode(val.len() as u32));
    replacement.extend(val);
    payload.splice(start..end, replacement);
    let mut candidate = raw[..outer.len_at].to_vec();
    candidate.extend(encode(payload.len() as u32));
    candidate.extend(payload);
    candidate.extend(&raw[outer.end..]);
    let (new, next) = party(&candidate)?;
    ensure!(
        next.int(REV)? == value
            && next.without_revision() == p.without_revision()
            && raw[..outer.start] == candidate[..new.start]
            && raw[outer.end..] == candidate[new.end..],
        "候选存档的字节保留校验失败，未写入。"
    );
    Ok(candidate)
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
struct Plan {
    original: Vec<u8>,
    candidate: Vec<u8>,
    map: PathBuf,
    hash: String,
}
pub struct Entry {
    pub name: String,
    pub map: String,
    pub modified: String,
    pub status: String,
    pub enabled: bool,
}
fn inspect(project: &Path, path: &Path) -> Result<(u32, Plan)> {
    ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lsd")),
        "请选择 .lsd 存档文件。"
    );
    let original = bytes(path)?;
    let (_, p) = party(&original)?;
    let id = p.int(11)?;
    let file = format!("Map{id:04}.lmu");
    let matches: Vec<_> = fs::read_dir(project)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|f| f.file_name().is_some_and(|n| n.eq_ignore_ascii_case(&file)) && f.is_file())
        .collect();
    ensure!(
        matches.len() == 1,
        "游戏目录中没有唯一的 {file}，无法确定地图计数。"
    );
    let map = matches.into_iter().next().unwrap();
    let data = bytes(&map)?;
    ensure!(data.starts_with(MAP), "{file} 不是标准 LcfMapUnit 地图。");
    let m = Chunks::parse(&data, MAP.len(), false)?;
    let counts = [m.int(0x5b)?, m.int(0x5a)?];
    let old = p.int(REV)?;
    let changed = counts.contains(&old);
    println!(
        "存档：{}\n地图：{file}　玩家坐标：({}, {})\n状态：{}",
        path.display(),
        p.int(12)?,
        p.int(13)?,
        if changed {
            "可标记重载"
        } else {
            "无需重复标记重载"
        }
    );
    let candidate = if changed {
        patch(&original, (0..3).find(|v| !counts.contains(v)).unwrap())?
    } else {
        vec![]
    };
    Ok((
        id,
        Plan {
            original,
            candidate,
            map,
            hash: digest(&data),
        },
    ))
}
fn replace(path: &Path, original: &[u8], new: &[u8], action: &str, backup: bool) -> Result<()> {
    ensure!(
        bytes(path)? == original,
        "存档在读取后发生变化，请关闭游戏并重新读取。"
    );
    if original == new {
        return Ok(());
    }
    if backup {
        let stamp = Utc::now().format("%Y%m%dT%H%M%S%6fZ");
        let file = path.with_file_name(format!(
            "{}.{action}.{stamp}.{}.bak",
            path.file_name().unwrap().to_string_lossy(),
            &digest(original)[..12]
        ));
        let mut out = fs::File::create_new(&file)?;
        out.write_all(original)?;
        out.sync_all()?;
        drop(out);
        ensure!(bytes(&file)? == original, "备份校验失败，原存档未修改。");
        println!(
            "{}：{}",
            if action == "map-refresh" {
                "原存档备份"
            } else {
                "恢复前备份"
            },
            file.display()
        );
    }
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("无效路径")?)?;
    tmp.write_all(new)?;
    tmp.as_file().sync_all()?;
    ensure!(
        bytes(tmp.path())? == new,
        "临时存档校验失败，原存档未修改。"
    );
    tmp.as_file()
        .set_permissions(fs::metadata(path)?.permissions())?;
    ensure!(
        bytes(path)? == original,
        "存档在写入前发生变化，请关闭游戏并重新读取。"
    );
    tmp.persist(path)?;
    Ok(())
}
fn restore(target: &Path, backup: &Path, ack: bool) -> Result<()> {
    let target = target.canonicalize()?;
    let backup = backup.canonicalize()?;
    let name = target
        .file_name()
        .context("请选择目标存档")?
        .to_string_lossy();
    let pattern = regex::Regex::new(&format!(
        r"(?i)^{}\.(?:map-refresh|before-restore)\.[0-9]{{8}}T[0-9]{{12}}Z\.([a-f0-9]{{12}})\.bak$",
        regex::escape(&name)
    ))?;
    let file = backup.file_name().context("无效备份")?.to_string_lossy();
    let captures = pattern
        .captures(&file)
        .context("请选择由本工具为同名存档生成的备份。")?;
    let data = bytes(&backup)?;
    ensure!(
        digest(&data)[..12].eq_ignore_ascii_case(&captures[1]),
        "备份内容与文件名中的校验值不一致，未恢复。"
    );
    party(&data)?;
    if !ack&&!confirm("恢复存档警告",&format!("请先关闭游戏。\n\n使用备份：\n{}\n\n恢复到：\n{}\n\n恢复前会另行备份当前文件。继续恢复？",backup.display(),target.display())){println!("已取消，未修改存档。");return Ok(())}
    replace(&target, &bytes(&target)?, &data, "before-restore", true)?;
    println!("已恢复：{}", target.display());
    Ok(())
}
pub fn run(
    args: &Args,
    pick: impl FnOnce(&Path, &[Entry], bool) -> Result<Option<(Vec<usize>, bool)>>,
) -> Result<i32> {
    let (apply, dry, ack, no_backup, restore_mode) = (
        args.flag("--apply"),
        args.flag("--dry-run"),
        args.flag("--acknowledge-reset"),
        args.flag("--no-backup"),
        args.flag("--restore-backup"),
    );
    ensure!(
        !(apply && restore_mode)
            && (!no_backup || apply)
            && (!dry || !(ack || apply || restore_mode))
            && (!apply || ack)
            && (!ack || apply || restore_mode),
        "写入需要 --apply --acknowledge-reset，预览、写入与恢复选项不能混用。"
    );
    let base = PathBuf::from(args.get("--project").unwrap_or("."));
    let target = args.get("--save").map(|v| base.join(v));
    if restore_mode {
        restore(
            target
                .as_deref()
                .context("恢复备份必须用 --save 指定目标存档。")?,
            &args.path("--restore-backup")?,
            ack,
        )?;
        return Ok(0);
    }
    let dir = args.path("--project")?.canonicalize()?;
    ensure!(dir.is_dir(), "请选择汉化后的游戏目录。");
    let mut paths = vec![];
    if let Some(target) = target {
        paths.push(target.canonicalize()?);
    } else {
        let regex = regex::Regex::new(r"(?i)^Save[0-9]+\.lsd$")?;
        for f in fs::read_dir(&dir)? {
            let p = f?.path();
            if p.is_file() && regex.is_match(&p.file_name().unwrap().to_string_lossy()) {
                if p.canonicalize()?.parent() == Some(dir.as_path()) {
                    paths.push(p)
                } else {
                    println!("跳过指向当前目录之外的存档：{}", p.display());
                }
            }
        }
    }
    if paths.is_empty() {
        println!("根目录未找到 Save数字.lsd，未修改任何文件。");
        return Ok(0);
    }
    let modified = |path: &Path| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    };
    paths.sort_by_cached_key(|p| {
        (
            std::cmp::Reverse(modified(p)),
            p.to_string_lossy().to_lowercase(),
        )
    });
    let mut rows = vec![];
    let mut plans = BTreeMap::new();
    let mut failures = 0;
    for (i, path) in paths.iter().enumerate() {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let mut row = Entry {
            name,
            map: "—".into(),
            modified: DateTime::<Local>::from(modified(path))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            status: "预检失败（见日志）".into(),
            enabled: false,
        };
        match inspect(&dir, path) {
            Ok((map, plan)) => {
                row.map = map.to_string();
                row.enabled = !plan.candidate.is_empty();
                row.status = if row.enabled {
                    "可更新"
                } else {
                    "无需更新"
                }
                .into();
                if row.enabled {
                    plans.insert(i, plan);
                }
            }
            Err(err) => {
                failures += 1;
                println!("预检失败，跳过 {}：{err}", row.name);
            }
        }
        rows.push(row);
    }
    let unchanged = paths.len() - plans.len() - failures;
    println!(
        "预检完成：待处理 {} 个，无需修改 {unchanged} 个，失败 {failures} 个。",
        plans.len()
    );
    if dry {
        println!("只读预览，未写入，也未弹出确认窗口。");
        return Ok(i32::from(failures > 0));
    }
    if plans.is_empty() {
        return Ok(i32::from(failures > 0));
    }
    let (indices, backup) = if ack {
        (plans.keys().copied().collect(), !no_backup)
    } else if let Some(sel) = pick(&dir, &rows, true)? {
        sel
    } else {
        println!("已取消，未修改任何存档。");
        return Ok(0);
    };
    let mut changed = 0;
    for i in indices {
        let plan = plans.remove(&i).context("无效的选择")?;
        let result = (|| -> Result<()> {
            ensure!(
                digest(&bytes(&plan.map)?) == plan.hash,
                "地图在预览后发生变化，请重新读取存档。"
            );
            replace(
                &paths[i],
                &plan.original,
                &plan.candidate,
                "map-refresh",
                backup,
            )
        })();
        match result {
            Ok(()) => {
                changed += 1;
                println!("已标记重载：{}", rows[i].name);
            }
            Err(e) => {
                failures += 1;
                println!("处理失败 {}：{e}", rows[i].name);
            }
        }
    }
    println!("处理结束：更新 {changed} 个，无需修改 {unchanged} 个，失败 {failures} 个。");
    if changed > 0 {
        println!("请在游戏中读档确认效果；确认正常后重新保存。");
    }
    Ok(i32::from(failures > 0))
}
