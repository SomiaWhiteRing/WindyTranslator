use super::*;
use crate::{
    pairs::Editor,
    project::Project,
    scripts,
    storage::{self, Paths},
};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
};

fn record(index: u32, source: &str) -> Record {
    Record {
        file: "Map0001.lmu".into(),
        kind: "map".into(),
        event: 5,
        page: 2,
        ordinal: index,
        indent: 1,
        args: vec![0, -1, 0, 1, 1, 0, 0],
        encoding: 65001,
        raw: STANDARD.encode(source),
        source: source.into(),
        target: Value::Null,
    }
}
fn wire(r: &Record) -> String {
    format!(
        "{PREFIX}{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(r).unwrap())
    )
}
fn literal(j: &str) -> String {
    format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(j))
}
fn selection(r: &Record, src: &str, value: &str) -> Result<(String, Value)> {
    let (key, mut row) = r
        .source_rows()?
        .into_iter()
        .find(|(_, v)| v["text_to_translate"] == src)
        .unwrap();
    row["text"] = value.into();
    Ok((key, row))
}
#[test]
fn only_known_versioned_object_schema_accepted() -> Result<()> {
    let mut good = record(4, "word");
    good.args.clear(); // The dependency classifies short argument vectors as well.
    Record::decode(&wire(&good))?;
    let raw = serde_json::to_string(&good)?;
    let mut missing = serde_json::to_value(&good)?;
    missing.as_object_mut().unwrap().remove("target");
    for bad in [
        serde_json::to_string(&missing)?,
        raw.replace("\"ordinal\":4", "\"ordinal\":4,\"ordinal\":5"),
        raw.replace("\"kind\":\"map\"", "\"kind\":\"common\""),
        raw.replace("\"target\":null", "\"target\":0"),
        raw.replace("\"source\":\"word\"", "\"source\":\"foreign\""),
        raw.replace("\"target\":null", "\"target\":null,\"new\":1"),
        raw.replace("\"d29yZA==\"", "\"???\""),
        raw.replace("\"page\":2", "\"page\":0"),
        "[]".into(),
    ] {
        assert!(Record::decode(&literal(&bad)).is_err(), "{bad}");
    }
    for bad in [
        "@RM3020V3 abc",
        "@RM3020V2 ??",
        " @RM3020V2 bad",
        "#ManiacsStringVariable#\ntampered\n##",
    ] {
        assert!(scripts::parse_mode(bad, false, true).is_err());
    }
    let both = format!("{}\n{}\n", wire(&good), wire(&good));
    assert!(scripts::parse_mode(&both, false, true).is_err());
    Ok(())
}
#[test]
fn text_spans_clear_vs_null_and_glyphs() -> Result<()> {
    for s in [
        "",
        "\n",
        "\r\n",
        "\r",
        "　 \t\r\n ",
        "\\V[12]\\.\\!",
        "\x00",
    ] {
        let r = record(1, s);
        assert!(r.source_rows()?.is_empty(), "{s:?}");
        assert!(r
            .render(&json!({}), &json!({}), &mut HashSet::new(), None)?
            .is_none());
    }
    let r = record(2, "　~\r\n\t 消息 \\V[1]新  \n尾\r");
    let rows = Value::Object(r.source_rows()?);
    let mut vals = json!({});
    for (src, tgt) in [("消息", "普通~"), ("新", "")] {
        let (k, v) = selection(&r, src, tgt)?;
        vals[k] = v;
    }
    let (line, n) = r.render(&vals, &rows, &mut HashSet::new(), None)?.unwrap();
    assert_eq!(n, 2);
    let next = Record::decode(&line)?;
    assert_eq!(next.target, "　~\r\n\t 普通~ \\V[1]  \n尾\r");
    let mut chars = BTreeSet::new();
    let stage = Record::decode(&next.stage(true, &mut chars).unwrap())?;
    assert_eq!(stage.target, "　~\r\n\t 普通～ \\V[1]  \n尾\r");
    assert!(
        chars.contains(&'普')
            && chars.contains(&'尾')
            && chars.contains(&'～')
            && chars.contains(&'~')
    );
    let duplicate = record(4, "甲~\n乙");
    let clone = Record::decode(&duplicate.line_with("甲~\n甲~"))?;
    assert_eq!(
        Record::decode(&clone.stage(true, &mut chars).unwrap())?.target,
        "甲~\n甲～"
    );
    assert!(!chars.contains(&'@') && !chars.contains(&'['));
    assert!(!crate::api::validate(&json!({"rm3020_receipt":"test"}), "消息", "").is_ok());
    Ok(())
}
#[test]
fn catalog_editor_search_release_and_stale_rollback() -> Result<()> {
    let root = tempfile::tempdir()?;
    let game = root.path().join("silent-test");
    fs::create_dir_all(&game)?;
    fs::write(game.join("RPG_RT.lmt"), b"engine marker only")?;
    let p = Paths::new(root.path(), &game)?;
    fs::create_dir_all(&p.scripts)?;
    let a = record(0, "  同文\r\n\t ");
    let b = record(1, "同文");
    let c = record(2, "\n\n");
    let source = format!(
        "{}\r\n#Message#\r\n隣の行\r\n##\r\n{}\r\n{}\r\n",
        wire(&a),
        wire(&b),
        wire(&c)
    );
    fs::write(p.scripts.join("Map0001.txt"), &source)?;
    scripts::copy_tree(&p.scripts, &game.join("StringScripts_Origin"))?;
    assert_eq!(scripts::create(&p)?, 3);
    let cat = storage::object(&p.source)?;
    let group = "Map0001.lmu";
    let mut project = Project::open(&p)?;
    let e = Editor::open(&project, group)?;
    assert_eq!(e.rows.iter().filter(|r| r["original"] == "同文").count(), 2);
    assert!(project.progress.search("@rm3020v2").is_empty());
    let id = |r: &Record| {
        e.owners
            .iter()
            .position(|(_, k)| k == r.source_rows().unwrap().keys().next().unwrap())
            .unwrap()
    };
    e.change(&mut project, &json!({"action":"keep","indices":[id(&a)]}))?;
    assert_eq!(scripts::release(&p, &p.output)?, 0);
    assert_eq!(fs::read_to_string(p.scripts.join("Map0001.txt"))?, source);
    // Editing one identical visible string never changes the other occurrence.
    e.change(
        &mut project,
        &json!({"action":"edit","indices":[id(&b)],"value":"译名"}),
    )?;
    e.change(&mut project, &json!({"action":"save","indices":[id(&b)]}))?;
    assert_eq!(scripts::release(&p, &p.output)?, 1);
    let output = fs::read_to_string(p.scripts.join("Map0001.txt"))?;
    let decoded = scripts::parse_mode(&output, false, true)?;
    assert!(decoded[0].rm.as_ref().unwrap().target.is_null());
    assert_eq!(decoded[2].rm.as_ref().unwrap().target, "译名");
    assert!(decoded[3].rm.as_ref().unwrap().target.is_null());
    let mut saved = storage::object(&p.output)?;
    let kb = b.source_rows()?.keys().next().unwrap().clone();
    assert_ne!(cat["Map0001.txt"][&kb]["rm3020_receipt"], Value::Null);
    saved["Map0001.txt"][&kb]["rm3020_receipt"] = "stale".into();
    storage::save(&p.output, &saved)?;
    assert!(scripts::release(&p, &p.output).is_err());
    assert_eq!(fs::read_to_string(p.scripts.join("Map0001.txt"))?, output);
    let mut vals = json!({});
    let (foreign, v) = selection(&record(7, "同文"), "同文", "别处")?;
    vals[&foreign] = v;
    assert!(Record::validate_orphans(&vals, &HashSet::new()).is_err());
    let other = scripts::catalog_rows(
        "other.txt",
        "#Message#\n@RM3020V2 plain prose\n##\n",
        false,
        true,
        &Value::Null,
        &mut HashMap::new(),
    )?;
    assert!(other.contains_key("@RM3020V2 plain prose"));
    Ok(())
}
