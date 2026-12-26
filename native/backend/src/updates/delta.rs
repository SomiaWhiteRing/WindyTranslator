//! Use the website's index to fetch just the directory and changed ZIP
//! members. All decompression and CRC checks still use the normal zip reader.
use super::*;
use std::{
    collections::HashMap,
    io::{Seek, SeekFrom},
};

struct Archive {
    url: String,
    size: u64,
    agent: ureq::Agent,
}
impl Archive {
    fn range(&self, start: u64, end: u64, mut dest: impl Write) -> Result<()> {
        ensure!(start < end && end <= self.size, "无效 ZIP 范围");
        let range = format!("{start}-{}", end - 1);
        let mut response = self
            .agent
            .get(&self.url)
            .header("Range", format!("bytes={range}"))
            .header("Accept-Encoding", "identity")
            .header("Accept", "application/zip")
            .call()?;
        let expected = format!("bytes {range}/{}", self.size);
        ensure!(
            response.status() == 206
                && response
                    .headers()
                    .get("Content-Range")
                    .is_some_and(|v| v == expected.as_str())
                && response
                    .headers()
                    .get("Content-Encoding")
                    .is_none_or(|v| v == "identity"),
            "网站未返回所需 ZIP 范围"
        );
        let size = end - start;
        let copied = std::io::copy(
            &mut response.body_mut().as_reader().take(size + 1),
            &mut dest,
        )?;
        ensure!(copied == size, "ZIP 范围不完整");
        Ok(())
    }
}

// The published index covers ordinary single-disk ZIPs. Each request ends
// at the next local header, including any optional data descriptor.
fn members(mut bytes: &[u8], directory: u64) -> Result<HashMap<String, (u64, u64, u64)>> {
    let mut entries = Vec::new();
    while bytes.starts_with(b"PK\x01\x02") {
        let header = bytes.get(..46).context("ZIP 目录不完整")?;
        let u16_at = |i: usize| u16::from_le_bytes([header[i], header[i + 1]]) as usize;
        let u32_at = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as u64;
        let end = 46 + u16_at(28);
        let name = std::str::from_utf8(bytes.get(46..end).context("ZIP 文件名不完整")?)?;
        entries.push((u32_at(42), name, u32_at(24)));
        ensure!(entries.len() <= 80000, "更新包文件数量过多");
        bytes = bytes
            .get(end + u16_at(30) + u16_at(32)..)
            .context("ZIP 目录长度不符")?;
    }
    ensure!(bytes.starts_with(b"PK\x05\x06"), "不支持此 ZIP 目录");
    entries.sort_unstable_by_key(|v| v.0);
    let mut end = directory;
    let mut files = HashMap::new();
    for (start, name, size) in entries.into_iter().rev() {
        ensure!(start < end, "ZIP 文件范围冲突");
        if !name.ends_with('/') {
            let name = name
                .strip_prefix("WindyTranslator/")
                .context("无效安装包")?;
            managed(name)?;
            ensure!(
                files.insert(name.to_owned(), (start, end, size)).is_none(),
                "重复文件"
            );
        }
        end = start;
    }
    Ok(files)
}

pub(super) fn download(
    stage: &Path,
    artifact: &Value,
    size: u64,
    old: &Value,
    out: &Events,
) -> Result<Value> {
    let index_url = site_url(s(&artifact["fileIndexUrl"]))?;
    let mut response = api::agent(15)
        .get(index_url)
        .header("Accept", "application/json")
        .call()?;
    let index: Value = serde_json::from_reader(response.body_mut().as_reader().take(4097))?;
    let directory = index["directoryOffset"]
        .as_u64()
        .context("缺少 ZIP 目录位置")?;
    ensure!(
        index["schemaVersion"] == 1
            && index["applicationBuildId"] == artifact["applicationBuildId"]
            && index["archiveSha256"] == artifact["sha256"]
            && (1..size).contains(&directory)
            && size - directory <= 8 * 1024 * 1024 + 65557,
        "差量更新索引不匹配"
    );

    let source = Archive {
        url: site_url(s(&artifact["url"]))?,
        size,
        agent: api::agent(45),
    };
    let mut tail = Vec::new();
    source.range(directory, size, &mut tail)?;
    let files = members(&tail, directory)?;
    let mut sparse = tempfile::tempfile_in(stage)?;
    sparse.seek(SeekFrom::Start(directory))?;
    sparse.write_all(&tail)?;
    let mut zip = zip::ZipArchive::new(sparse.try_clone()?)?;
    ensure!(
        zip.central_directory_start() == directory && zip.offset() == 0,
        "ZIP 目录位置不匹配"
    );
    let mut fetch = |name: &str, limit: u64| -> Result<()> {
        out.running()?;
        let &(start, end, bytes) = files.get(name).context("ZIP 缺少清单文件")?;
        ensure!(bytes <= limit, "更新文件过大");
        sparse.seek(SeekFrom::Start(start))?;
        source.range(start, end, &mut sparse)?;
        let entry = zip.by_name(&format!("WindyTranslator/{name}"))?;
        ensure!(
            entry.header_start() == start && entry.size() == bytes,
            "更新文件长度不符"
        );
        extract(entry, stage, name)
    };
    fetch(MANIFEST, MAX_MANIFEST)?;
    ensure!(
        digest(&stage.join(MANIFEST))? == index["manifestSha256"],
        "差量清单校验失败"
    );
    let new = manifest(stage)?;
    ensure!(
        new["applicationBuildId"] == artifact["applicationBuildId"]
            && map(&new["files"]).count() + 1 == files.len(),
        "差量清单身份不匹配"
    );
    for (name, entry) in map(&new["files"]) {
        let size = entry["size"].as_u64().unwrap();
        ensure!(
            files.get(name).is_some_and(|v| v.2 == size),
            "ZIP 与清单不匹配"
        );
        if name == BUILD || old["files"][name] != *entry {
            fetch(name, if name == BUILD { 16384 } else { size })?;
        }
    }
    verify(stage, Some(old))
}
