use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::process::Command;

const DATA: &str = include_str!("../../../tests/vxace/mri48.b64");
fn fixture(root: &Path) -> Result<(Paths, Events)> {
    let game = root.join("fixture");
    fs::create_dir_all(game.join("Data"))?;
    for line in DATA.lines() {
        let (name, b) = line.split_once(' ').unwrap();
        fs::write(game.join("Data").join(name), STANDARD.decode(b)?)?;
    }
    fs::write(game.join("SYNTHETIC_VXACE_FIXTURE"), "1")?;
    let (queue, _) = std::sync::mpsc::channel();
    Ok((
        Paths::new(root, &game)?,
        Events {
            queue,
            send: Box::new(|_, _| {}),
            epoch: 0,
            stop: Default::default(),
            logfile: None,
        },
    ))
}
fn data(p: &Paths) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut v = BTreeMap::new();
    for e in fs::read_dir(p.game.join("Data"))? {
        let e = e?;
        v.insert(e.file_name().to_string_lossy().into(), fs::read(e.path())?);
    }
    Ok(v)
}
fn native(p: &Paths, round: u8) {
    if let Some(exe) = std::env::var_os("WINDY_TEST_RUBY") {
        assert!(Command::new(exe)
            .args([
                "--disable-gems",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vxace/oracle.rb"),
                "verify"
            ])
            .arg(&p.game)
            .arg(round.to_string())
            .status()
            .unwrap()
            .success());
    }
}
fn request(p: &Paths, e: &Events, name: &str) -> Result<()> {
    super::super::task(name, p, Path::new("unused"), e)
}
fn translated_json(p: &Paths, entries: &[(&str, &str, &str)]) -> Result<()> {
    let group = |f: &str| {
        Path::new(f)
            .components()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    };
    let mut dest = json!({});
    let orig = object(&p.source)?;
    for (f, k, v) in entries {
        let f = group(f);
        assert!(orig[&f].get(k).is_some(), "missing {f}/{k}");
        dest[&f][k] = json!({"text":v});
    }
    save(&p.output, &dest)?;
    scripts::release(p, &p.output)?;
    Ok(())
}
#[test]
fn vxace_real_pipeline_two_rounds_maintains_aliases_and_original_catalog() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (p, e) = fixture(t.path())?;
    request(&p, &e, "export")?;
    let count = scripts::create(&p)?;
    let initial = object(&p.source)?;
    assert!(count >= 10);
    let sys = read(&p.scripts.join("Database/System/System.txt"))?;
    for v in ["試験", "火", "魔法", "剣", "旧形式追加語"] {
        assert!(
            sys.contains(v),
            "missing existing/extended System field {v}"
        );
    }
    let vo = read(&p.scripts.join("Database/Vocab.txt"))?;
    assert!(vo.contains("#Notice#\n元の言葉 %s"));
    assert!(vo.contains("#Level#\nレベル"));
    assert!(!vo.contains("Dynamic") && !vo.contains("OUTSIDE") && !vo.contains("not an owner"));
    let ev = read(&p.scripts.join("CommonEvents.txt"))?;
    assert_eq!(ev.matches("#Message#\n発言\n##").count(), 2);
    translated_json(
        &p,
        &[
            ("Database/Items/Items.txt", "薬", "药品"),
            (
                "Database/Enemies/Enemies.txt",
                "第一行\n第二行",
                "一行译文\n二行译文",
            ),
            ("Database/Vocab.txt", "元の言葉 %s", "提示 %s #{tag}"),
            ("Database/Vocab.txt", "金", "金币"),
            ("Database/Vocab.txt", "レベル", "等级"),
            ("CommonEvents.txt", "発言", "台词甲"),
        ],
    )?;
    // StringScripts also allow independent edits to two physical occurrences
    // of a shared source (the ordinary translation JSON deduplicates by text).
    let evp = p.scripts.join("CommonEvents.txt");
    let mut ev = read(&evp)?;
    let j = ev.rfind("台词甲").unwrap();
    ev.replace_range(j..j + "台词甲".len(), "台词乙");
    fs::write(&evp, ev)?;
    request(&p, &e, "import")?;
    let after = data(&p)?;
    let (f, v) = marshal::File::read(&after["CommonEvents.rvdata2"])?;
    for (i, want) in [(0, "台词甲"), (2, "台词乙"), (4, "発言"), (5, "発言")] {
        assert_eq!(
            f.bytes(&format!("/1/list/{i}/parameters/0"))?,
            want.as_bytes()
        )
    }
    assert_eq!(v[1]["debug"][0], "発言");
    let (f, _) = marshal::File::read(&after["Scripts.rvdata2"])?;
    let src = vocab::Source::open(f.bytes("/1/2")?)?;
    assert!(src
        .text
        .contains(r#"Notice = "提示 %s \#{tag}"  # original marker"#));
    assert!(vocab::Source::open(f.bytes("/2/2")?)?
        .text
        .contains("元の言葉 %s"));
    let (f, _) = marshal::File::read(&after["Enemies.rvdata2"])?;
    assert_eq!(
        std::str::from_utf8(f.bytes("/1/note")?)?,
        " <図鑑説明:一行译文> \r\n<数値:31>\r\n<図鑑説明:>\r\n<図鑑説明:二行译文>\r\n備考"
    );
    native(&p, 1);
    request(&p, &e, "import")?;
    assert_eq!(after, data(&p)?, "unchanged import must be byte-identical");
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    assert_eq!(initial, object(&p.source)?);
    // The target now explicitly returns to the source, including owners
    // originally sharing payloads that must remain independent.
    translated_json(
        &p,
        &[
            ("Database/Items/Items.txt", "薬", "薬"),
            (
                "Database/Enemies/Enemies.txt",
                "第一行\n第二行",
                "第一行\n第二行",
            ),
            ("Database/Vocab.txt", "元の言葉 %s", "元の言葉 %s"),
            ("Database/Vocab.txt", "金", "金"),
            ("CommonEvents.txt", "発言", "発言"),
        ],
    )?;
    request(&p, &e, "import")?;
    let restored = data(&p)?;
    let (f, _) = marshal::File::read(&restored["Items.rvdata2"])?;
    assert_eq!(
        f.text("/1/name")?,
        "薬",
        "editing a translation back to its source must restore the game"
    );
    assert_eq!(f.text("/1/resource_key")?, "薬");
    let (f, _) = marshal::File::read(&restored["CommonEvents.rvdata2"])?;
    for i in [0, 2, 4, 5] {
        assert_eq!(f.text(&format!("/1/list/{i}/parameters/0"))?, "発言");
    }
    let (f, _) = marshal::File::read(&restored["Enemies.rvdata2"])?;
    assert_eq!(f.text("/1/note")?, f.text("/1/logic_note")?);
    let (f, _) = marshal::File::read(&restored["System.rvdata2"])?;
    assert_eq!(f.text("/currency_unit")?, "金");
    assert_eq!(f.text("/terms/basic/0")?, "レベル");
    let (f, _) = marshal::File::read(&restored["Scripts.rvdata2"])?;
    assert_eq!(
        vocab::Source::open(f.bytes("/1/2")?)?.text,
        vocab::Source::open(f.bytes("/2/2")?)?.text
    );
    let restored_cache = fs::read(p.game.join(STORE))?;
    let cache: Value = serde_json::from_slice(&restored_cache)?;
    assert_eq!(cache[APPLIED]["Items.rvdata2:1:name"], "薬");
    assert_eq!(
        cache[APPLIED]["Items.rvdata2:1:description"],
        Value::Null,
        "never-translated fields need no applied receipt"
    );
    native(&p, 0);
    request(&p, &e, "import")?;
    assert_eq!(restored, data(&p)?);
    assert_eq!(restored_cache, fs::read(p.game.join(STORE))?);
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    assert_eq!(initial, object(&p.source)?);
    // A fresh translation after recovery must still work for all owners.
    translated_json(
        &p,
        &[
            ("Database/Items/Items.txt", "薬", "新药"),
            (
                "Database/Enemies/Enemies.txt",
                "第一行\n第二行",
                "一行译文\n二行译文",
            ),
            ("Database/Vocab.txt", "元の言葉 %s", "提示 %s #{tag}"),
            ("Database/Vocab.txt", "金", "金币"),
            ("Database/Vocab.txt", "レベル", "等级"),
            ("CommonEvents.txt", "発言", "台词甲"),
        ],
    )?;
    let mut ev = read(&evp)?;
    let j = ev.rfind("台词甲").unwrap();
    ev.replace_range(j..j + "台词甲".len(), "台词乙");
    fs::write(evp, ev)?;
    request(&p, &e, "import")?;
    let b = fs::read(p.game.join("Data/Items.rvdata2"))?;
    let (f, _) = marshal::File::read(&b)?;
    assert_eq!(f.bytes("/1/name")?, "新药".as_bytes());
    assert_eq!(f.bytes("/1/resource_key")?, "薬".as_bytes());
    native(&p, 2);
    let cache = object(&p.game.join(STORE))?;
    assert_eq!(cache["Items.rvdata2:1:name"], "薬");
    assert_eq!(cache[APPLIED]["Items.rvdata2:1:name"], "新药");
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    assert_eq!(initial, object(&p.source)?);
    Ok(())
}
#[test]
fn vxace_external_change_and_misaligned_note_block_refuse_whole_import() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (p, e) = fixture(t.path())?;
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    translated_json(
        &p,
        &[
            ("Database/Items/Items.txt", "薬", "药品"),
            ("Database/Enemies/Enemies.txt", "第一行\n第二行", "行一"),
        ],
    )?;
    let first = data(&p)?;
    let cache_file = p.game.join(STORE);
    let cache_before = fs::read(&cache_file)?;
    assert!(request(&p, &e, "import").is_err());
    assert_eq!(first, data(&p)?);
    assert_eq!(cache_before, fs::read(&cache_file)?);
    let i = p.game.join("Data/Items.rvdata2");
    let raw = fs::read(&i)?;
    let (f, _) = marshal::File::read(&raw)?;
    fs::write(
        &i,
        f.write(&BTreeMap::from([("/1/name".into(), "外部编辑".into())]))?,
    )?;
    translated_json(
        &p,
        &[
            ("Database/Items/Items.txt", "薬", "药品"),
            ("Database/Enemies/Enemies.txt", "第一行\n第二行", "一\n二"),
        ],
    )?;
    let first = data(&p)?;
    assert!(request(&p, &e, "import").is_err());
    assert_eq!(first, data(&p)?);
    assert_eq!(cache_before, fs::read(&cache_file)?);
    fs::write(&cache_file, b"{broken")?;
    assert!(request(&p, &e, "export").is_err());
    assert_eq!(fs::read(cache_file)?, b"{broken");
    Ok(())
}
#[test]
fn vxace_binary_refs_and_cycles_fail_closed_without_removing_untouched_cycles() -> Result<()> {
    assert!(marshal::File::read(b"\x04\x08[\x06@\x08").is_err());
    let ascii = b"\x04\x08[\x06I\"\x06x\x06:\x06EF";
    let (f, v) = marshal::File::read(ascii)?;
    assert_eq!(v[0], "x");
    assert!(f
        .write(&BTreeMap::from([("/0".to_string(), "译".into())]))
        .is_err());
    assert!(f
        .write(&BTreeMap::from([("/0".to_string(), "y".into())]))
        .is_ok());
    // [ self, "x" ]: changing the self-referential root would split its identity.
    let bytes = b"\x04\x08[\x07@\0\"\x06x";
    let (f, _) = marshal::File::read(bytes)?;
    assert!(f
        .write(&BTreeMap::from([("/1".to_string(), "y".into())]))
        .is_err());
    // [ [self-of-child], "x" ]: an unrelated cycle is retained and valid.
    let b = b"\x04\x08[\x07[\x06@\x06\"\x06x";
    let (f, _) = marshal::File::read(b)?;
    assert_eq!(
        f.write(&BTreeMap::from([("/1".to_owned(), "y".into())]))?,
        b"\x04\x08[\x07[\x06@\x06\"\x06y"
    );
    Ok(())
}
#[test]
fn vxace_vocab_static_owners_and_original_encoding() -> Result<()> {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;
    fn packed(b: &[u8]) -> Result<Vec<u8>> {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(b)?;
        Ok(z.finish()?)
    }
    let src="module Vocab\r\n  A = '元'\r\n  B = \"#{computed}\"\r\n  X = <<END\r\n  H = 'fake'\r\nEND\r\nend\r\n";
    let bytes = encoding_rs::SHIFT_JIS.encode(src).0;
    let blob = packed(&bytes)?;
    let s = vocab::Source::open(&blob)?;
    assert_eq!(
        s.fields()
            .iter()
            .map(|l| l.name.as_str())
            .collect::<Vec<_>>(),
        ["A"]
    );
    let n = vocab::Source::open(&s.rewrite(&BTreeMap::from([("A".into(), "訳".into())]))?)?;
    assert_eq!(n.text, src.replace("'元'", "'訳'"));
    assert!(s
        .rewrite(&BTreeMap::from([("A".into(), "🪩".into())]))
        .is_err());
    let utf = vocab::Source::open(&packed(b"\xef\xbb\xbfmodule Vocab\nA = \"x\"\nend\n")?)?;
    let out = utf.rewrite(&BTreeMap::from([(
        "A".into(),
        "#{tag}\n\"\\#@literal".into(),
    )]))?;
    let check = vocab::Source::open(&out)?;
    assert_eq!(check.fields()[0].text, "#{tag}\n\"\\#@literal");
    Ok(())
}

#[test]
fn vxace_adopts_existing_python_snapshot_without_rewriting_its_matching_data() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (p, e) = fixture(t.path())?;
    let loc = p.game.join("Data/Items.rvdata2");
    let raw = fs::read(&loc)?;
    let (f, _) = marshal::File::read(&raw)?;
    let inherited = f.write(&BTreeMap::from([("/1/name".to_owned(), "旧译".into())]))?;
    fs::write(&loc, &inherited)?;
    save(
        &p.game.join(STORE),
        &json!({"Items.rvdata2:1:name":"薬","Enemies.rvdata2:1:note.図鑑説明":["第一行","第二行"]}),
    )?;
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    translated_json(&p, &[("Database/Items/Items.txt", "薬", "旧译")])?;
    request(&p, &e, "import")?;
    assert_eq!(
        fs::read(&loc)?,
        inherited,
        "a proven existing target must not touch Marshal bytes"
    );
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    translated_json(&p, &[("Database/Items/Items.txt", "薬", "新译")])?;
    request(&p, &e, "import")?;
    let raw = fs::read(loc)?;
    let (f, _) = marshal::File::read(&raw)?;
    assert_eq!(f.text("/1/name")?, "新译");
    assert_eq!(f.text("/1/resource_key")?, "薬");
    Ok(())
}

#[test]
fn vxace_vocab_later_direct_constants_survive_helpers_but_never_visit_nested_owners() -> Result<()>
{
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;
    let raw="module Vocab\nFirst='first'\nclass Nested\nHidden='not owned'\nend\ndef self.label(id); id.to_s; end\ndef self.long(id)\n if id == 0\n return 'ignore'\n end\nend\nLater = \"later\".freeze # keep\nend\nExternal = 'not owned'\n";
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(raw.as_bytes())?;
    let src = vocab::Source::open(&z.finish()?)?;
    assert_eq!(
        src.fields().into_iter().map(|l| l.name).collect::<Vec<_>>(),
        ["First", "Later"]
    );
    let b = src.rewrite(&BTreeMap::from([("Later".into(), "最后".into())]))?;
    assert_eq!(
        vocab::Source::open(&b)?.text,
        raw.replace("\"later\"", "\"最后\"")
    );
    Ok(())
}

#[test]
fn vxace_reverting_source_keeps_untranslated_external_fields_and_refuses_overwriting_external_translation(
) -> Result<()> {
    let t = tempfile::tempdir()?;
    let (p, e) = fixture(t.path())?;
    request(&p, &e, "export")?;
    scripts::create(&p)?;
    let fp = p.game.join("Data/MapInfos.rvdata2");
    // A field this translation never wrote: leave a newer external value alone.
    let raw = fs::read(&fp)?;
    let (f, _) = marshal::File::read(&raw)?;
    let external_map = f.write(&BTreeMap::from([("/1/name".into(), "外部地图".into())]))?;
    fs::write(&fp, &external_map)?;
    translated_json(
        &p,
        &[
            ("Database/Items/Items.txt", "薬", "药品"),
            (
                "Database/Enemies/Enemies.txt",
                "第一行\n第二行",
                "一行译文\n二行译文",
            ),
        ],
    )?;
    request(&p, &e, "import")?;
    assert_eq!(fs::read(&fp)?, external_map);
    // A known previously-translated field was subsequently edited externally.
    // Choosing the original text must not overwrite the unverified value, nor
    // commit a pending valid restoration from another database.
    let i = p.game.join("Data/Items.rvdata2");
    let raw = fs::read(&i)?;
    let (f, _) = marshal::File::read(&raw)?;
    fs::write(
        &i,
        f.write(&BTreeMap::from([("/1/name".into(), "第三方编辑".into())]))?,
    )?;
    translated_json(&p, &[])?;
    let game = data(&p)?;
    let snapshot = fs::read(p.game.join(STORE))?;
    let result = request(&p, &e, "import").unwrap_err();
    assert!(format!("{result:#}").contains("外部更改"));
    assert_eq!(game, data(&p)?);
    assert_eq!(snapshot, fs::read(p.game.join(STORE))?);
    Ok(())
}

#[test]
fn vxace_original_restore_uses_exact_owner_value_and_keeps_other_equal_occurrences_independent(
) -> Result<()> {
    let raw = " 日本語\r\n第二行\n";
    let seen = Owner {
        stem: "Items".into(),
        path: "/0/name".into(),
        part: Part::Direct,
        key: "item0".into(),
        live: "译文".into(),
        original: raw.into(),
    };
    let untouched = Owner {
        key: "item1".into(),
        path: "/1/name".into(),
        live: "别处外部更新".into(),
        ..seen.clone()
    };
    let c = Cache {
        values: json!({(APPLIED):{"item0":"译文"}})
            .as_object()
            .unwrap()
            .clone(),
        before: None,
    };
    let mut sheet = Sheet::default();
    sheet.simple("Name", seen)?;
    sheet.simple("Name", untouched)?;
    let edits = sheet.edit(&sheet.raw, &sheet.raw, &c)?;
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].0.key, "item0");
    assert_eq!(edits[0].1, raw);
    Ok(())
}
