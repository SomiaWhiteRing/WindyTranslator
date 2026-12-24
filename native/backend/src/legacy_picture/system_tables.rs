//! f788 picture/bitmap.py::_system_name and system_tables. Original ordered
//! RGB atlas candidates (including independent RGB565 variants), not a new
//! style scorer. Only actual static System image members are opened.
use super::{
    bitmap, decode, project,
    types::{DecodedBitmap, Matrix, Rgb, SystemTables},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::Read, path::Path};

fn integer(raw: &[u8], at: &mut usize) -> Result<u64> {
    // f788 _system_name.integer returns 0 at EOF, including an incomplete
    // continuation; valid LCF input is exactly the original BER sequence.
    let mut v = 0u64;
    while let Some(&b) = raw.get(*at) {
        *at += 1;
        v = v
            .checked_mul(128)
            .and_then(|v| v.checked_add(u64::from(b & 127)))
            .context("LCF System integer overflow")?;
        if b < 128 {
            return Ok(v);
        }
    }
    Ok(0)
}
fn chunk(raw: &[u8], mut at: usize, wanted: u64) -> Result<&[u8]> {
    loop {
        let tag = integer(raw, &mut at)?;
        if tag == 0 {
            return Ok(&[]);
        }
        let len = usize::try_from(integer(raw, &mut at)?)?;
        let end = at
            .checked_add(len)
            .context("LCF System chunk offset overflow")?;
        if tag == wanted {
            // Python stream.read(length) returns the available prefix.
            return Ok(raw.get(at..end.min(raw.len())).unwrap_or(&[]));
        }
        at = end;
    }
}
pub(crate) fn system_name(game: &Path, encoding: &str) -> Result<String> {
    let path = game.join("RPG_RT.ldb");
    if !path.try_exists()? {
        return Ok(String::new());
    }
    let raw = fs::read(path)?;
    let mut at = 0;
    let n = usize::try_from(integer(&raw, &mut at)?)?;
    let end = at.checked_add(n).context("LCF System header overflow")?;
    if raw.get(at..end) != Some(b"LcfDataBase".as_slice()) {
        return Ok(String::new());
    }
    let system = chunk(&raw, end, 0x16)?;
    let name = chunk(system, 0, 0x13)?;
    let name = project::decode_name(encoding, name, true).context("unknown source encoding")?;
    Ok(project::fold(&name))
}
fn image_ext(s: &str) -> bool {
    Path::new(s)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "png" | "bmp" | "xyz"))
}
fn add(tables: &mut SystemTables, system: &DecodedBitmap) -> Result<()> {
    let im = &system.rgba;
    if im.width < 160 || im.height < 80 {
        return Ok(());
    }
    let mut window = vec![];
    for y in 0..32 {
        for x in 0..32 {
            let p = im[(y, x)];
            window.push([p[0], p[1], p[2]]);
        }
    }
    let window = Matrix::new(32, 32, window)?;
    if !tables.windows.contains(&window) {
        tables.windows.push(window);
    }
    let original: Vec<Rgb> = (48..80)
        .flat_map(|y| {
            (0..160).map(move |x| {
                let p = im[(y, x)];
                [p[0], p[1], p[2]]
            })
        })
        .collect();
    for version in [
        original.clone(),
        original.into_iter().map(bitmap::rgb565).collect::<Vec<_>>(),
    ] {
        let mut atlas = vec![];
        // NumPy reshape(2,16,10,16,3).transpose(0,2,1,3,4).
        for row in 0..2 {
            for col in 0..10 {
                let mut tile = vec![];
                for j in 0..16 {
                    for i in 0..16 {
                        tile.push(version[(row * 16 + j) * 160 + col * 16 + i]);
                    }
                }
                atlas.push(Matrix::new(16, 16, tile)?);
            }
        }
        // Old each original and RGB565 atlas is an independent ordered
        // candidate and may deduplicate against any earlier atlas.
        if !tables.atlases.contains(&atlas) {
            tables.atlases.push(atlas);
        }
    }
    Ok(())
}
fn content_addressed(tables: &mut SystemTables, path: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
    let manifest: Value = serde_json::from_reader(archive.by_name("manifest.json")?)?;
    let packs = manifest["packs"]
        .as_object()
        .context("invalid RTP collection packs")?;
    let want = BTreeSet::from([
        "2000",
        "2000en",
        "2000fix",
        "2003",
        "2003steam",
        "2003zh_tw",
    ]);
    ensure!(
        manifest["schema"] == 1
            && packs.keys().map(String::as_str).collect::<BTreeSet<_>>() == want,
        "unsupported RTP collection"
    );
    let entries = packs["2000"]
        .as_array()
        .context("invalid original RTP2000 pack")?;
    for entry in entries {
        // Decode raw bytes before inspecting the directory, exactly as the
        // old RtpCollection entries method. Do not read unrelated blobs.
        let raw = STANDARD.decode(entry["name"].as_str().context("invalid RTP filename")?)?;
        let normalized = raw
            .iter()
            .map(|&v| {
                if v == b'\\' {
                    b'/'
                } else {
                    v.to_ascii_lowercase()
                }
            })
            .collect::<Vec<_>>();
        if entry["directory"] == true
            || !normalized.starts_with(b"system/")
            || ![b".png".as_slice(), b".bmp".as_slice(), b".xyz".as_slice()]
                .iter()
                .any(|x| normalized.ends_with(x))
        {
            continue;
        }
        let digest = entry["sha256"]
            .as_str()
            .context("invalid RTP content digest")?;
        ensure!(
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid RTP content digest"
        );
        let mut blob = archive.by_name(&format!("blobs/{digest}"))?;
        ensure!(
            entry["size"].as_u64() == Some(blob.size()),
            "RTP System source length mismatch"
        );
        let mut data = vec![];
        blob.read_to_end(&mut data)?;
        ensure!(
            format!("{:x}", Sha256::digest(&data)) == digest,
            "RTP System source hash mismatch"
        );
        add(tables, &decode::load_image(&data)?)?;
    }
    Ok(())
}
fn legacy_rtp_zip(tables: &mut SystemTables, path: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
    for i in 0..archive.len() {
        let mut f = archive.by_index(i)?;
        // Old legacy zip checks literal forward slash prefix, not a
        // normalized alternative name, and keeps archive insertion order.
        if !f.name().to_ascii_lowercase().starts_with("system/")
            || !image_ext(f.name())
            || f.is_dir()
        {
            continue;
        }
        let mut data = vec![];
        f.read_to_end(&mut data)?;
        add(tables, &decode::load_image(&data)?)?;
    }
    Ok(())
}
pub(crate) fn system_tables(game: &Path, modules: &Path, encoding: &str) -> Result<SystemTables> {
    let default = system_name(game, encoding)?;
    let folder = game.join("System");
    let mut paths = if folder.is_dir() {
        fs::read_dir(folder)?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .map(|e| e.path())
            .filter(|p| p.to_str().is_some_and(image_ext))
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    if cfg!(windows) {
        paths.sort_by_key(|p| p.to_string_lossy().to_lowercase())
    } else {
        paths.sort()
    }
    let mut project = vec![];
    for path in paths {
        if let Ok(im) = fs::read(&path)
            .ok()
            .context("System image read")
            .and_then(|v| decode::load_image(&v))
        {
            let preferred = path
                .file_stem()
                .and_then(|p| p.to_str())
                .is_some_and(|s| project::fold(s) == default);
            project.push((preferred, im));
        }
    }
    let mut tables = SystemTables::default();
    for (_, im) in project.iter().filter(|(preferred, _)| *preferred) {
        add(&mut tables, im)?;
    }
    let rtp = modules.join("RTPCollection/rtp-content.zip");
    if rtp.is_file() {
        content_addressed(&mut tables, &rtp)?;
    } else {
        let zip = modules.join("RTPCollection/2000.zip");
        if zip.is_file() {
            legacy_rtp_zip(&mut tables, &zip)?;
        }
    }
    for (_, im) in project.iter().filter(|(preferred, _)| !*preferred) {
        add(&mut tables, im)?;
    }
    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, path::PathBuf};
    fn system_image(color: Rgb) -> Vec<u8> {
        let mut raw = vec![];
        for _ in 0..160 * 80 {
            raw.extend(color);
        }
        let mut out = vec![];
        {
            let mut e = png::Encoder::new(&mut out, 160, 80);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            e.write_header().unwrap().write_image_data(&raw).unwrap();
        }
        out
    }
    fn named_system(name: &[u8]) -> Vec<u8> {
        let mut ldb = b"\x0bLcfDataBase".to_vec();
        let mut system = vec![0x13, name.len() as u8];
        system.extend(name);
        system.push(0);
        ldb.extend([0x16, system.len() as u8]);
        ldb.extend(system);
        ldb.push(0);
        ldb
    }
    #[test]
    fn f788_system_atlas_order_defaults_rtp_and_cross_variant_dedup() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path().join("game");
        let modules = d.path().join("modules");
        fs::create_dir_all(game.join("System")).unwrap();
        fs::create_dir_all(modules.join("RTPCollection")).unwrap();
        let a = system_image([3, 7, 11]);
        let b = system_image([9, 13, 19]);
        let c = system_image([65, 33, 17]);
        fs::write(game.join("System/a.png"), &a).unwrap();
        fs::write(game.join("System/黑.png"), &b).unwrap();
        fs::write(game.join("System/z.png"), &a).unwrap();
        fs::write(game.join("RPG_RT.ldb"), named_system(&[0xee, 0xec])).unwrap();
        assert_eq!(system_name(&game, "932").unwrap(), "黑");
        let zip = modules.join("RTPCollection/2000.zip");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(zip).unwrap());
            z.start_file("System/rtp.png", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&c).unwrap();
            z.finish().unwrap();
        }
        let t = system_tables(&game, &modules, "932").unwrap();
        assert_eq!(
            t.windows.iter().map(|v| v[(0, 0)]).collect::<Vec<_>>(),
            vec![[9, 13, 19], [65, 33, 17], [3, 7, 11]]
        );
        let expected = [
            [9, 13, 19],
            bitmap::rgb565([9, 13, 19]),
            [65, 33, 17],
            bitmap::rgb565([65, 33, 17]),
            [3, 7, 11],
            bitmap::rgb565([3, 7, 11]),
        ];
        assert_eq!(
            t.atlases.iter().map(|v| v[0][(0, 0)]).collect::<Vec<_>>(),
            expected
        );
        assert!(t
            .atlases
            .iter()
            .all(|a| a.len() == 20 && a.iter().all(|t| t.width == 16 && t.height == 16)));
    }
    #[test]
    fn f788_content_addressed_static_system_only_digest_checked() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path().join("game");
        let modules = d.path().join("modules");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(modules.join("RTPCollection")).unwrap();
        let data = system_image([12, 34, 56]);
        let hash = format!("{:x}", Sha256::digest(&data));
        let rec = serde_json::json!({"directory":false,"name":STANDARD.encode(b"System\\test.png"),"sha256":hash,"size":data.len()});
        let fake = serde_json::json!({"directory":false,"name":STANDARD.encode(b"Picture/not_system.png"),"sha256":"missing","size":17});
        let manifest = serde_json::json!({"schema":1,"packs":{"2000":[fake,rec],"2000en":[],"2000fix":[],"2003":[],"2003steam":[],"2003zh_tw":[]}});
        let zip = modules.join("RTPCollection/rtp-content.zip");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(zip).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("manifest.json", o).unwrap();
            z.write_all(&serde_json::to_vec(&manifest).unwrap())
                .unwrap();
            z.start_file(format!("blobs/{hash}"), o).unwrap();
            z.write_all(&data).unwrap();
            z.finish().unwrap();
        }
        let t = system_tables(&game, &modules, "932").unwrap();
        assert_eq!(t.windows.len(), 1);
        assert_eq!(t.windows[0][(0, 0)], [12, 34, 56]);
    }
    #[test]
    #[ignore = "private actual f788 ordered local System table oracle"]
    fn actual_legacy_ordered_system_private_oracle() {
        let root = PathBuf::from(std::env::var("WINDY_LEGACY_SOURCE_ROOT").unwrap());
        let modules = PathBuf::from(std::env::var("WINDY_LEGACY_MODULES").unwrap());
        assert!(!modules.join("RTPCollection").exists());
        let old: Value = serde_json::from_slice(
            &fs::read(std::env::var("WINDY_LEGACY_SYSTEM_ORACLE").unwrap()).unwrap(),
        )
        .unwrap();
        let sha = |bytes: Vec<u8>| format!("{:x}", Sha256::digest(bytes));
        let mut n = 0;
        for row in old["rows"].as_array().unwrap() {
            let k = row["root"].as_str().unwrap();
            assert!(k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
            let game = root.join(k);
            let tables = system_tables(&game, &modules, "932").unwrap();
            let windows = tables
                .windows
                .iter()
                .map(|v| sha(v.data.iter().flatten().copied().collect()))
                .collect::<Vec<_>>();
            let atlases = tables
                .atlases
                .iter()
                .map(|v| {
                    sha(v
                        .iter()
                        .flat_map(|t| t.data.iter().flatten().copied())
                        .collect())
                })
                .collect::<Vec<_>>();
            assert_eq!(
                serde_json::to_value(windows).unwrap(),
                row["windows"],
                "{k} old ordered windows"
            );
            assert_eq!(
                serde_json::to_value(atlases).unwrap(),
                row["atlases"],
                "{k} old ordered atlases"
            );
            assert_eq!(
                system_name(&game, "932").unwrap(),
                row["default"].as_str().unwrap(),
                "{k} default system"
            );
            n += 1;
        }
        assert_eq!(n, 29);
        println!("actual 29 ordered local System tables matched original");
    }
}
