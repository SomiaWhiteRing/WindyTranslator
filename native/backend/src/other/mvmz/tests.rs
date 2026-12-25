use crate::{engine, storage::*, Events};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, mpsc::channel, Arc},
};

fn json_file(path: impl AsRef<Path>, data: Value) {
    fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap()
}
fn file_json(path: impl AsRef<Path>) -> Value {
    serde_json::from_str(&read(path.as_ref()).unwrap()).unwrap()
}
fn run(root: &Path, paths: &Paths, name: &str) -> anyhow::Result<()> {
    let ev = Events {
        queue: channel().0,
        send: Box::new(|_, _| {}),
        epoch: 0,
        stop: Arc::new(AtomicBool::new(false)),
        logfile: None,
    };
    engine::task(
        name,
        paths,
        &root.join("modules"),
        &json!({}),
        &json!({}),
        &ev,
    )
}
fn fixture(root: &Path, www: bool) -> (Paths, PathBuf) {
    let game = root.join("generated-project");
    let app = if www { game.join("www") } else { game.clone() };
    fs::create_dir_all(app.join("data")).unwrap();
    fs::create_dir_all(app.join("js/plugins")).unwrap();
    json_file(
        app.join("data/MapInfos.json"),
        json!([null,{"id":1,"name":"編集用地図"}]),
    );
    json_file(
        app.join("data/Items.json"),
        json!([null,{"id":1,"name":"薬草","description":"体力を治す","note":"<other:秘密><ExtendDesc:使う説明>"}]),
    );
    json_file(
        app.join("data/System.json"),
        json!({"gameTitle":"物語","advanced":{"fontSize":20,"uiAreaWidth":240},"faceSize":60,"editor":{"messageWidth1":14,"messageWidth2":6},"terms":{"messages":{"victory":"勝利"}}}),
    );
    fn cmd(code: u32, args: Value) -> Value {
        json!({"code":code,"indent":1,"parameters":args})
    }
    json_file(
        app.join("data/Map001.json"),
        json!({"displayName":"表示する地図","events":[null,{"id":1,"note":"<namePop:門番 12>","pages":[{"list":[
        cmd(108,json!(["<namePop:案内人 4>"])),cmd(101,json!(["Face_A",1,0,2,"話し手"])),cmd(401,json!(["顔ありの原文"])),cmd(401,json!([""])),
        cmd(105,json!([2,false])),cmd(405,json!(["スクロール上"])),cmd(405,json!(["スクロール下"])),
        cmd(357,json!(["BookReader","showBook","label",{"textData":"\"一行目\\n二行目\"","image":"地図"}])),cmd(657,json!(["textData = 一行目"])),
        cmd(357,json!(["Unknown","showBook","?",{"textData":"これは除外"}])),cmd(108,json!(["<namePop:無視 2>"])),
        cmd(102,json!([["はい","いいえ"],1,0,2,0])),cmd(402,json!([0,"はい"])),cmd(402,json!([1,"いいえ"])),cmd(0,json!([]))]}]}]}),
    );
    let structure=serde_json::to_string(&vec![serde_json::to_string(&json!({"title":"依頼の名","detailNote":"\"代筆\\n依頼\"","faceName":"立ち絵","fontList":{"name":"書体"}})).unwrap()]).unwrap();
    let plugins = json!([{"name":"Demo","status":true,"parameters":{"MenuText":"購入する","FaceName":"立ち絵"}},
        {"name":"QuestSystem","status":true,"parameters":{"Quests":structure}},
        {"name":"DescriptionExtend","status":true,"parameters":{}},{"name":"BookReader","status":true,"parameters":{}},
        {"name":"TMNamePop","status":true,"parameters":{}},{"name":"Mano_InputConfig","status":true,"parameters":{}},
        {"name":"Deactivated","status":false,"parameters":{}}]);
    fs::write(
        app.join("js/plugins.js"),
        format!("// generated\nvar $plugins =\n{};\n", plugins),
    )
    .unwrap();
    fs::write(
        app.join("js/plugins/Demo.js"),
        "// addCommand('注釈のみ', 0)\nthis.addCommand('購入する', 'buy'); unrelated('素材名');\n",
    )
    .unwrap();
    fs::write(
        app.join("js/plugins/Mano_InputConfig.js"),
        r#"new MultiLanguageText("Back", "戻る");"#,
    )
    .unwrap();
    fs::write(
        app.join("js/plugins/Deactivated.js"),
        r#"this.addCommand("無効", "x");"#,
    )
    .unwrap();
    json_file(
        game.join("package.json"),
        json!({"name":"Game","window":{"title":"窓の題"}}),
    );
    fs::write(
        app.join("index.html"),
        "<!doctype html>\n<title>頁の題</title>\n<p>不変</p>",
    )
    .unwrap();
    (Paths::new(root, &game).unwrap(), app)
}
fn text(paths: &Paths, name: &str) -> String {
    read(&paths.scripts.join(name)).unwrap()
}
fn set(paths: &Paths, name: &str, from: &str, to: &str) {
    let value = text(paths, name);
    assert!(value.contains(from), "{name} misses {from:?}: {value}");
    fs::write(paths.scripts.join(name), value.replace(from, to)).unwrap()
}
#[test]
fn actual_entry_exposes_display_name_and_window_source() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, _app) = fixture(tmp.path(), false);
    run(tmp.path(), &p, "export").unwrap();
    assert!(text(&p, "Database/MapInfos/MapInfos.txt").contains("編集用地図"));
    assert!(text(&p, "Database/MapDisplayNames/MapDisplayNames.txt").contains("表示する地図"));
    assert!(text(&p, "Database/Metadata/Metadata.txt").contains("頁の題"));
}
#[test]
fn actual_entry_rebuilds_continuations() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), false);
    run(tmp.path(), &p, "export").unwrap();
    set(
        &p,
        "Map001.txt",
        "顔ありの原文\n\n##",
        "天地玄黄宇宙洪荒日月盈昃辰宿列張\n\n##",
    );
    set(&p, "Map001.txt", "スクロール上\nスクロール下", "天\n地\n人");
    run(tmp.path(), &p, "import").unwrap();
    let m = file_json(app.join("data/Map001.json"));
    let list = m
        .pointer("/events/1/pages/0/list")
        .unwrap()
        .as_array()
        .unwrap();
    let bodies = |code| {
        list.iter()
            .filter(|v| v["code"] == code)
            .map(|v| v["parameters"][0].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert!(bodies(401).len() > 4);
    assert_eq!(bodies(401).last(), Some(&""));
    assert_eq!(bodies(405), ["天", "地", "人"]);
}
#[test]
fn actual_entry_second_export_still_owns_original_db_key() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), true);
    run(tmp.path(), &p, "export").unwrap();
    let item = "Database/Items/Items.txt";
    set(&p, item, "薬草", "药草");
    run(tmp.path(), &p, "import").unwrap();
    assert_eq!(file_json(app.join("data/Items.json"))[1]["name"], "药草");
    run(tmp.path(), &p, "export").unwrap();
    assert!(text(&p, item).contains("薬草"));
    set(&p, item, "薬草", "药用草");
    run(tmp.path(), &p, "import").unwrap();
    assert_eq!(file_json(app.join("data/Items.json"))[1]["name"], "药用草");
}

fn release(p: &Paths, edits: &[(&str, &str, &str)]) {
    crate::scripts::create(p).unwrap();
    let src = file_json(&p.source);
    let mut out = json!({});
    for &(file, key, text) in edits {
        let rel = file.replace('/', std::path::MAIN_SEPARATOR_STR);
        assert!(
            src[&rel].get(key).is_some(),
            "missing {:?} {} in {}",
            key,
            file,
            src[&rel]
        );
        out[&rel][key] = json!({"text":text})
    }
    save(&p.output, &out).unwrap();
    crate::scripts::release(p, &p.output).unwrap();
}
#[test]
fn official_catalog_release_import_roundtrip_native_and_www() {
    for www in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (p, app) = fixture(root, www);
        run(root, &p, "export").unwrap();
        let f_map = "Map001.txt";
        let f_plugins = "Database/Plugins/Plugins.txt";
        let js_demo = "Database/PluginScripts/Demo.txt";
        let js_mano = "Database/PluginScripts/Mano_InputConfig.txt";
        let db_items = "Database/Items/Items.txt";
        let title = "Database/Metadata/Metadata.txt";
        let nested = text(&p, f_plugins);
        assert!(nested.contains("代筆\\n依頼"));
        for no in ["立ち絵", "書体"] {
            assert!(!nested.contains(no))
        }
        let map = text(&p, f_map);
        for no in ["無視", "これは除外"] {
            assert!(!map.contains(no))
        }
        for no in ["注釈のみ", "素材名"] {
            assert!(!text(&p, js_demo).contains(no))
        }
        assert!(!p
            .scripts
            .join("Database/PluginScripts/Deactivated.txt")
            .exists());
        let old_files: Vec<_> = crate::scripts::files(&p.scripts)
            .unwrap()
            .into_iter()
            .map(|p1| {
                (
                    p1.strip_prefix(&p.scripts).unwrap().to_owned(),
                    read(&p1).unwrap(),
                )
            })
            .collect();
        let js_src = fs::read_to_string(app.join("js/plugins/Demo.js")).unwrap();
        let qsrc = fs::read_to_string(app.join("js/plugins/Deactivated.js")).unwrap();
        let tx = "天地玄黄宇宙洪荒日月盈昃辰宿列張";
        release(
            &p,
            &[
                ("Database/MapInfos/MapInfos.txt", "編集用地図", "编辑器用"),
                (
                    "Database/MapDisplayNames/MapDisplayNames.txt",
                    "表示する地図",
                    "玩家看见的地图",
                ),
                (f_map, "門番", "守门人"),
                (f_map, "案内人", "向导"),
                (f_map, "顔ありの原文", &format!("{tx}\n")),
                (f_map, "話し手", "讲述者"),
                (f_map, "スクロール上\nスクロール下", "天\n地\n人"),
                (f_map, "一行目\n二行目", "书中文字\n第二行"),
                (f_map, "はい", "是"),
                (db_items, "使う説明", "两行\n说明"),
                (db_items, "薬草", "药草"),
                (f_plugins, "購入する", "购买"),
                (f_plugins, "依頼の名", "任务名"),
                (f_plugins, "代筆\\n依頼", "新\n行"),
                (title, "窓の題", "窗名"),
                (title, "頁の題", "A & B < C"),
                (js_demo, "購入する", "购'买\\道具"),
                (js_mano, "戻る", "Back"),
            ],
        );
        run(root, &p, "import").unwrap();
        let map = file_json(app.join("data/Map001.json"));
        assert_eq!(map["displayName"], "玩家看见的地图");
        assert_eq!(
            file_json(app.join("data/MapInfos.json"))[1]["name"],
            "编辑器用"
        );
        let event = &map["events"][1];
        assert_eq!(event["note"], "<namePop:守门人 12>");
        let a = event["pages"][0]["list"].as_array().unwrap();
        assert_eq!(a[0]["parameters"][0], "<namePop:向导 4>");
        assert_eq!(
            a.iter().find(|c| c["code"] == 101).unwrap()["parameters"],
            json!(["Face_A", 1, 0, 2, "讲述者"])
        );
        let lines = |code| {
            a.iter()
                .filter(|c| c["code"] == code)
                .map(|c| c["parameters"][0].as_str().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines(401),
            ["天地玄", "黄宇宙", "洪荒日", "月盈昃", "辰宿列", "張", ""]
        );
        assert_eq!(lines(405), ["天", "地", "人"]);
        let book = a
            .iter()
            .find(|c| c["code"] == 357 && c["parameters"][0] == "BookReader")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<String>(book["parameters"][3]["textData"].as_str().unwrap())
                .unwrap(),
            "书中文字\n第二行"
        );
        assert_eq!(book["parameters"][3]["image"], "地図");
        assert!(a
            .iter()
            .any(|c| c["code"] == 108 && c["parameters"][0] == "<namePop:無視 2>"));
        assert_eq!(
            a.iter().find(|c| c["code"] == 102).unwrap()["parameters"][0],
            json!(["是", "いいえ"])
        );
        assert_eq!(
            file_json(app.join("data/Items.json"))[1]["note"],
            "<other:秘密><ExtendDesc:两行\n说明>"
        );
        let manifest = fs::read_to_string(app.join("js/plugins.js")).unwrap();
        assert!(
            manifest.starts_with("// generated\nvar $plugins =\n") && manifest.ends_with(";\n")
        );
        let (_, _, plugins) = super::plugin::manifest(&manifest).unwrap();
        assert_eq!(plugins[0]["parameters"]["FaceName"], "立ち絵");
        let list: Vec<String> =
            serde_json::from_str(plugins[1]["parameters"]["Quests"].as_str().unwrap()).unwrap();
        let q: Value = serde_json::from_str(&list[0]).unwrap();
        assert_eq!(q["title"], "任务名");
        assert_eq!(q["faceName"], "立ち絵");
        assert_eq!(q["fontList"]["name"], "書体");
        assert_eq!(
            serde_json::from_str::<String>(q["detailNote"].as_str().unwrap()).unwrap(),
            "新\n行"
        );
        assert_eq!(
            file_json(p.game.join("package.json"))["window"]["title"],
            "窗名"
        );
        assert_eq!(
            fs::read_to_string(app.join("index.html")).unwrap(),
            "<!doctype html>\n<title>A &amp; B &lt; C</title>\n<p>不変</p>"
        );
        assert_eq!(
            fs::read_to_string(app.join("js/plugins/Demo.js")).unwrap(),
            js_src.replace("'購入する'", r"'购\'买\\道具'")
        );
        assert!(
            fs::read_to_string(app.join("js/plugins/Mano_InputConfig.js"))
                .unwrap()
                .contains(r#""Back", "Back""#)
        );
        assert_eq!(
            fs::read_to_string(app.join("js/plugins/Deactivated.js")).unwrap(),
            qsrc
        );
        let runtime1 = fs::read(app.join("data/Map001.json")).unwrap();
        run(root, &p, "import").unwrap();
        assert_eq!(fs::read(app.join("data/Map001.json")).unwrap(), runtime1);
        run(root, &p, "export").unwrap();
        for (name, t) in &old_files {
            assert_eq!(read(&p.scripts.join(name)).unwrap(), *t, "{:?}", name)
        }
        // The same saved translation JSON can be applied a second time without
        // inventing new keys, duplicating 401s or growing a nested JSON string.
        crate::scripts::release(&p, &p.output).unwrap();
        run(root, &p, "import").unwrap();
        assert_eq!(fs::read(app.join("data/Map001.json")).unwrap(), runtime1);
    }
}
#[test]
fn conflict_rejects_every_write_then_explicit_reexport_adopts_genuine_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), false);
    run(tmp.path(), &p, "export").unwrap();
    set(&p, "Database/Items/Items.txt", "薬草", "药草");
    set(&p, "Database/Metadata/Metadata.txt", "窓の題", "不应写入");
    let mut items = file_json(app.join("data/Items.json"));
    items[1]["name"] = "作者の改訂".into();
    json_file(app.join("data/Items.json"), items);
    let snap = fs::read(p.game.join("RTA_MVMZ_ORIGINAL_DB.json")).unwrap();
    let before = fs::read(p.game.join("package.json")).unwrap();
    assert!(format!("{:#}", run(tmp.path(), &p, "import").unwrap_err()).contains("以外修改"));
    assert_eq!(before, fs::read(p.game.join("package.json")).unwrap());
    assert_eq!(
        snap,
        fs::read(p.game.join("RTA_MVMZ_ORIGINAL_DB.json")).unwrap()
    );
    run(tmp.path(), &p, "export").unwrap();
    assert!(text(&p, "Database/Items/Items.txt").contains("作者の改訂"));
}
#[test]
fn db_reuses_python_cache_and_refuses_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), false);
    let mut items = file_json(app.join("data/Items.json"));
    items[1]["name"] = "从前翻过的药草".into();
    json_file(app.join("data/Items.json"), items);
    json_file(
        p.game.join("RTA_MVMZ_ORIGINAL_DB.json"),
        json!({"Items.json:1:name":"薬草"}),
    );
    run(tmp.path(), &p, "export").unwrap();
    assert!(text(&p, "Database/Items/Items.txt").contains("薬草"));
    set(&p, "Database/Items/Items.txt", "薬草", "本次译名");
    run(tmp.path(), &p, "import").unwrap();
    assert_eq!(
        file_json(app.join("data/Items.json"))[1]["name"],
        "本次译名"
    );
    fs::write(p.game.join("RTA_MVMZ_ORIGINAL_DB.json"), "{oops").unwrap();
    let previous = fs::read(p.scripts.join("Map001.txt")).unwrap();
    assert!(run(tmp.path(), &p, "export").is_err());
    assert_eq!(previous, fs::read(p.scripts.join("Map001.txt")).unwrap());
}
#[test]
fn actual_command_family_and_notes_preserve_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), false);
    let manifest = app.join("js/plugins.js");
    let (_, _, mut plugins) =
        super::plugin::manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
    for name in [
        "LL_InfoPopupWIndow",
        "Mano_CurrencyUnit",
        "Mano_StateWindowOnBattle",
    ] {
        plugins
            .as_array_mut()
            .unwrap()
            .push(json!({"name":name,"status":true,"parameters":{}}))
    }
    fs::write(manifest, format!("var $plugins={plugins};")).unwrap();
    let map = app.join("data/Map001.json");
    let mut m = file_json(&map);
    let rows = m["events"][1]["pages"][0]["list"].as_array_mut().unwrap();
    rows.truncate(0);
    for (name, cmd, args) in [
        (
            "LL_InfoPopupWIndow",
            "showMessage",
            json!({"messageText":"通知","path":"素材"}),
        ),
        ("Mano_CurrencyUnit", "setWalletItem", json!({"unit":"枚数"})),
        (
            "Mano_CurrencyUnit",
            "setWalletVariable",
            json!({"unit":"別通貨"}),
        ),
        (
            "QuestSystem",
            "ChangeDetail",
            json!({"DetailNote":"\"活動\\n詳細\"","Detail":"要約","other":"別物"}),
        ),
    ] {
        rows.push(json!({"code":357,"indent":3,"parameters":[name,cmd,"Editor label",args]}));
        rows.push(json!({"code":657,"indent":3,"parameters":["Editor: 通知; 活動\n詳細; 枚数; 別通貨; 要約"]}));
    }
    json_file(&map, m);
    json_file(
        app.join("data/States.json"),
        json!([null,{"name":"状態","note":"<説明:状態説明><別:保存>"}]),
    );
    run(tmp.path(), &p, "export").unwrap();
    let entries = text(&p, "Map001.txt");
    for k in ["通知", "枚数", "別通貨", "活動\n詳細", "要約"] {
        assert!(entries.contains(k))
    }
    assert!(!entries.contains("素材") && !entries.contains("別物"));
    release(
        &p,
        &[
            ("Map001.txt", "通知", "消息"),
            ("Map001.txt", "枚数", "张"),
            ("Map001.txt", "別通貨", "枚"),
            ("Map001.txt", "活動\n詳細", "任务\n细节"),
            ("Map001.txt", "要約", "摘要"),
            ("Database/States/States.txt", "状態説明", "状态说明"),
        ],
    );
    run(tmp.path(), &p, "import").unwrap();
    let m = file_json(&map);
    let a = &m["events"][1]["pages"][0]["list"];
    assert_eq!(
        a[0]["parameters"][3],
        json!({"messageText":"消息","path":"素材"})
    );
    assert_eq!(a[2]["parameters"][3]["unit"], "张");
    assert_eq!(a[4]["parameters"][3]["unit"], "枚");
    assert_eq!(
        serde_json::from_str::<String>(a[6]["parameters"][3]["DetailNote"].as_str().unwrap())
            .unwrap(),
        "任务\n细节"
    );
    assert_eq!(a[6]["parameters"][3]["Detail"], "摘要");
    assert_eq!(a[6]["parameters"][3]["other"], "別物");
    for (idx, expected) in [
        (1, "消息"),
        (3, "张"),
        (5, "枚"),
        (7, "任务\n细节"),
        (7, "摘要"),
    ] {
        assert!(a[idx]["parameters"][0].as_str().unwrap().contains(expected))
    }
    assert_eq!(
        file_json(app.join("data/States.json"))[1]["note"],
        "<説明:状态说明><別:保存>"
    );
}

#[test]
#[ignore = "requires pinned MIT rpgtkoolmv/corescript JS and an offline Node/Pillow renderer"]
fn official_mv_runtime_reads_real_imported_commands_and_paginates() {
    use std::process::Command;
    let cores = std::env::var("WINDY_TEST_MV_CORE")
        .expect("set WINDY_TEST_MV_CORE to pinned official JavaScript files");
    let t = tempfile::tempdir().unwrap();
    let (p, app) = fixture(t.path(), true);
    // Same input and same code path as release; actual interpreter and window
    // read this resulting Map001.json, never hand-supplied expected line breaks.
    run(t.path(), &p, "export").unwrap();
    release(
        &p,
        &[
            (
                "Map001.txt",
                "顔ありの原文",
                "天地玄黄宇宙洪荒日月盈昃辰宿列張\n",
            ),
            ("Map001.txt", "スクロール上\nスクロール下", "天\n地\n人"),
        ],
    );
    run(t.path(), &p, "import").unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mvmz_runtime_oracle.py");
    let mut cmd = Command::new("python3");
    cmd.arg(script).arg(cores).arg(app.join("data/Map001.json"));
    if let Ok(dir) = std::env::var("WINDY_TEST_MV_EVIDENCE") {
        cmd.arg(dir);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    println!("{}", String::from_utf8_lossy(&out.stdout));
}

#[test]
#[ignore = "reads the complete historical Git object locally"]
fn frozen_python_and_native_same_semantic_rows_and_translated_data() {
    for tail_empty in [false, true] {
        let oldtemp = tempfile::tempdir().unwrap();
        let newtemp = tempfile::tempdir().unwrap();
        let (old, oldapp) = fixture(oldtemp.path(), false);
        let (new, newapp) = fixture(newtemp.path(), false);
        if !tail_empty {
            for app in [&oldapp, &newapp] {
                let path = app.join("data/Map001.json");
                let mut m = file_json(&path);
                m["events"][1]["pages"][0]["list"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|c| !(c["code"] == 401 && c["parameters"][0] == ""));
                json_file(path, m);
            }
        }
        fs::write(
            oldtemp.path().join("permit-synthetic-python-oracle"),
            "synthetic fixture",
        )
        .unwrap();
        let oracle = |action: &str| {
            let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mvmz_python_oracle.py");
            let o = std::process::Command::new("python3")
                .arg(script)
                .arg(action)
                .arg(&old.game)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        oracle("export");
        run(newtemp.path(), &new, "export").unwrap();
        fn as_keys(
            p: &Paths,
        ) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
            crate::scripts::files(&p.scripts)
                .unwrap()
                .into_iter()
                .map(|path| {
                    let keys = crate::scripts::parse(&read(&path).unwrap(), false)
                        .unwrap()
                        .into_iter()
                        .map(|b| b.key)
                        .collect();
                    (
                        path.strip_prefix(&p.scripts)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                        keys,
                    )
                })
                .collect()
        }
        let mut oldkeys = as_keys(&old);
        let newkeys = as_keys(&new);
        // Python regex also picked a dead example in a JS comment. Rust's
        // tokenizer deliberately restricts that specific false positive.
        assert!(oldkeys
            .get_mut("Database/PluginScripts/Demo.txt")
            .unwrap()
            .remove("注釈のみ"));
        assert_eq!(oldkeys, newkeys);
        let edits = [
            ("Database/Items/Items.txt", "薬草", "药草"),
            ("Database/Items/Items.txt", "使う説明", "扩展说明"),
            (
                "Database/MapDisplayNames/MapDisplayNames.txt",
                "表示する地図",
                "地图",
            ),
            ("Database/Metadata/Metadata.txt", "窓の題", "窗名"),
            ("Database/Plugins/Plugins.txt", "依頼の名", "任务名"),
            ("Map001.txt", "門番", "守门人"),
            ("Map001.txt", "案内人", "向导"),
            (
                "Map001.txt",
                "顔ありの原文",
                "天地玄黄宇宙洪荒日月盈昃辰宿列張",
            ),
            (
                "Map001.txt",
                "スクロール上\nスクロール下",
                "天地\n玄黄\n宇宙",
            ),
            ("Map001.txt", "一行目\n二行目", "文字\n第二行"),
            ("Database/PluginScripts/Demo.txt", "購入する", "购买"),
        ];
        for &(f, k, t) in &edits {
            set(&old, f, k, t)
        }
        release(&new, &edits);
        oracle("import");
        run(newtemp.path(), &new, "import").unwrap();
        for rel in ["data/Items.json", "package.json"] {
            assert_eq!(file_json(oldapp.join(rel)), file_json(newapp.join(rel)));
        }
        let mut om = file_json(oldapp.join("data/Map001.json"));
        let mut nm = file_json(newapp.join("data/Map001.json"));
        let rows = om["events"][1]["pages"][0]["list"].as_array_mut().unwrap();
        // Old engine stores source markers as inline 108 commands and strips the
        // original trailing blank when reflowing. Native keeps provenance outside
        // game events, so compare the actual playable commands.
        rows.retain(|r| {
            r["code"] != 108
                || !r["parameters"][0]
                    .as_str()
                    .unwrap()
                    .starts_with("<RTA_MVMZ_")
        });
        if tail_empty {
            // A genuine defect in Python 6f9af60: a source with an empty
            // final 401 is silently left untranslated. Pin both outcomes, rather
            // than accepting old == new at the cost of restoring this bug.
            let old_body = rows
                .iter()
                .filter(|c| c["code"] == 401)
                .map(|c| c["parameters"][0].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(old_body, ["顔ありの原文", ""]);
            rows.retain(|c| c["code"] != 401);
            let new_rows = nm["events"][1]["pages"][0]["list"].as_array_mut().unwrap();
            let new_body = new_rows
                .iter()
                .filter(|c| c["code"] == 401)
                .map(|c| c["parameters"][0].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                new_body,
                ["天地玄", "黄宇宙", "洪荒日", "月盈昃", "辰宿列", "張"]
            );
            new_rows.retain(|c| c["code"] != 401);
        }
        assert_eq!(om, nm);
        assert_eq!(
            fs::read_to_string(oldapp.join("js/plugins/Demo.js")).unwrap(),
            fs::read_to_string(newapp.join("js/plugins/Demo.js")).unwrap()
        );
        for (app, expected) in [(&newapp, "任务名"), (&oldapp, "任务名")] {
            let (_, _, plugins) =
                super::plugin::manifest(&fs::read_to_string(app.join("js/plugins.js")).unwrap())
                    .unwrap();
            let v: Vec<String> =
                serde_json::from_str(plugins[1]["parameters"]["Quests"].as_str().unwrap()).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&v[0]).unwrap()["title"],
                expected
            );
        }
    }
}

#[test]
fn pure_mv_packages_common_troops_and_legacy_plugin_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), true);
    let one = app.join("data/Map001.json");
    let mut m = file_json(&one);
    let a = m["events"][1]["pages"][0]["list"].as_array_mut().unwrap();
    a.retain(|c| !matches!(c["code"].as_u64(), Some(357 | 657)));
    a.iter_mut().find(|c| c["code"] == 101).unwrap()["parameters"]
        .as_array_mut()
        .unwrap()
        .truncate(4);
    a.push(json!({"code":356,"indent":0,"parameters":["Unknown 素材名"]}));
    json_file(&one, m);
    let make = |s: &str| json!([{"code":101,"indent":0,"parameters":["",0,0,2]},{"code":401,"indent":0,"parameters":[s]},{"code":0,"indent":0,"parameters":[]}]);
    json_file(
        app.join("data/CommonEvents.json"),
        json!([null,{"id":1,"list":make("共通台詞")} ]),
    );
    json_file(
        app.join("data/Troops.json"),
        json!([null,{"id":1,"pages":[{"list":make("戦闘前")},{"list":make("戦闘後")}]}]),
    );
    let manifest = app.join("js/plugins.js");
    let (_, _, mut plugins) =
        super::plugin::manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
    plugins[0]["parameters"]["MenuText"] = "Shop".into();
    fs::write(&manifest, format!("var $plugins = {plugins};")).unwrap();
    let demo = app.join("js/plugins/Demo.js");
    fs::write(&demo, "this.addCommand('Shop', 'buy');").unwrap();
    json_file(
        p.game.join("RTA_MVMZ_ORIGINAL_DB.json"),
        json!({"plugins.js:0:parameters.MenuText:$":"元の売買","plugin_script:Demo:17:addCommand":"元のスクリプト"}),
    );
    run(tmp.path(), &p, "export").unwrap();
    assert!(!text(&p, "Map001.txt").contains("Unknown 素材名"));
    release(
        &p,
        &[
            ("CommonEvents.txt", "共通台詞", "中文公共事件"),
            ("Troops.txt", "戦闘前", "战前"),
            ("Troops.txt", "戦闘後", "战后"),
            ("Database/Plugins/Plugins.txt", "元の売買", "交易"),
            (
                "Database/PluginScripts/Demo.txt",
                "元のスクリプト",
                "商店脚本",
            ),
        ],
    );
    run(tmp.path(), &p, "import").unwrap();
    let common = file_json(app.join("data/CommonEvents.json"));
    assert_eq!(common[1]["list"][1]["parameters"][0], "中文公共事件");
    let troops = file_json(app.join("data/Troops.json"));
    assert_eq!(troops[1]["pages"][0]["list"][1]["parameters"][0], "战前");
    assert_eq!(troops[1]["pages"][1]["list"][1]["parameters"][0], "战后");
    let (_, _, now) = super::plugin::manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
    assert_eq!(now[0]["parameters"]["MenuText"], "交易");
    assert_eq!(
        fs::read_to_string(demo).unwrap(),
        "this.addCommand('商店脚本', 'buy');"
    );
    assert_eq!(
        file_json(one)["events"][1]["pages"][0]["list"][1]["parameters"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}
#[test]
fn javascript_ambiguous_noncode_and_json_literal_content_are_not_owned() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), false);
    let name = app.join("js/plugins/Demo.js");
    let js = r#"
/* addCommand("注釈", 1) */
let fragment = "addCommand('断片', 'dead')";
let regexp = /addCommand('正規式', 'no')/;
let style = `addCommand('雛形', 1)`;
this.addCommand('動く\\値', 'identifier');
this.addCommand('二列目', 19);
"#;
    fs::write(&name, js).unwrap();
    run(tmp.path(), &p, "export").unwrap();
    let f = "Database/PluginScripts/Demo.txt";
    let exported = text(&p, f);
    assert!(exported.contains("動く\\値") && exported.contains("二列目"));
    for s in ["注釈", "断片", "正規式", "雛形"] {
        assert!(!exported.contains(s))
    }
    release(
        &p,
        &[
            (f, "動く\\値", "FIRST value considerably longer"),
            (f, "二列目", "后'句"),
        ],
    );
    run(tmp.path(), &p, "import").unwrap();
    assert_eq!(
        fs::read_to_string(&name).unwrap(),
        js.replace(r"'動く\\値'", "'FIRST value considerably longer'")
            .replace("'二列目'", r"'后\'句'")
    );
    run(tmp.path(), &p, "export").unwrap();
    assert_eq!(text(&p, f), exported);
}

#[test]
fn interrupted_publish_and_reserved_marker_keep_previous_working_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, app) = fixture(tmp.path(), false);
    run(tmp.path(), &p, "export").unwrap();
    crate::scripts::create(&p).unwrap();
    let before = text(&p, "Map001.txt");
    let snapfile = p.game.join("RTA_MVMZ_ORIGINAL_DB.json");
    let snap = fs::read(&snapfile).unwrap();
    save(
        &p.output,
        &json!({"Map001.txt":{"顔ありの原文":{"text":"开始\n##\n后续"}}}),
    )
    .unwrap();
    assert!(
        format!("{:#}", crate::scripts::release(&p, &p.output).unwrap_err()).contains("结束标记")
    );
    assert_eq!(text(&p, "Map001.txt"), before);
    let mut items = file_json(app.join("data/Items.json"));
    items[1]["name"] = "作者新版".into();
    json_file(app.join("data/Items.json"), items);
    let mut fail = p.clone();
    fail.scripts = p.game.join("nonexistent-parent/StringScripts");
    assert!(run(tmp.path(), &fail, "export").is_err());
    assert_eq!(fs::read(&snapfile).unwrap(), snap);
    assert_eq!(
        read(&p.game.join("StringScripts_Origin/Map001.txt")).unwrap(),
        before
    );
}

#[test]
fn actual_release_keep_original_restores_previously_translated_owned_fields_then_retranslates() {
    for www in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (p, app) = fixture(root, www);
        let paths = [
            app.join("data/Map001.json"),
            app.join("data/MapInfos.json"),
            app.join("data/Items.json"),
            app.join("js/plugins.js"),
            app.join("js/plugins/Demo.js"),
            app.join("js/plugins/Mano_InputConfig.js"),
            p.game.join("package.json"),
            app.join("index.html"),
        ];
        let snapshot = || {
            paths
                .iter()
                .map(|path| {
                    if path.extension().and_then(|s| s.to_str()) == Some("json") {
                        file_json(path)
                    } else if path.file_name().and_then(|s| s.to_str()) == Some("plugins.js") {
                        super::plugin::manifest(&fs::read_to_string(path).unwrap())
                            .unwrap()
                            .2
                    } else {
                        Value::String(fs::read_to_string(path).unwrap())
                    }
                })
                .collect::<Vec<_>>()
        };
        let original = snapshot();
        run(root, &p, "export").unwrap();
        crate::scripts::create(&p).unwrap();
        let entries = [
            (
                "Database/MapDisplayNames/MapDisplayNames.txt",
                "表示する地図",
                "玩家地图",
                "真正新地图",
            ),
            (
                "Database/MapInfos/MapInfos.txt",
                "編集用地図",
                "编辑地图",
                "编辑用地",
            ),
            ("Database/Items/Items.txt", "薬草", "草药", "药用草"),
            (
                "Database/Items/Items.txt",
                "使う説明",
                "说明\n附录",
                "新的扩展",
            ),
            ("Map001.txt", "門番", "守门人", "门卫"),
            ("Map001.txt", "案内人", "向导", "接引"),
            ("Map001.txt", "話し手", "讲者", "解说"),
            ("Map001.txt", "はい", "是", "对"),
            (
                "Map001.txt",
                "顔ありの原文",
                "天地玄黄宇宙洪荒日月盈昃辰宿列張\n",
                "新对白\n后话",
            ),
            (
                "Map001.txt",
                "スクロール上\nスクロール下",
                "天\n地\n人",
                "滚动新文",
            ),
            (
                "Map001.txt",
                "一行目\n二行目",
                "新书文字\n下一行",
                "重译书文",
            ),
            ("Database/Plugins/Plugins.txt", "購入する", "购买", "购物"),
            (
                "Database/Plugins/Plugins.txt",
                "依頼の名",
                "任务名",
                "新任务",
            ),
            (
                "Database/Plugins/Plugins.txt",
                "代筆\\n依頼",
                "新\n行",
                "新委托",
            ),
            (
                "Database/PluginScripts/Demo.txt",
                "購入する",
                "购物",
                "购买二",
            ),
            (
                "Database/PluginScripts/Mano_InputConfig.txt",
                "戻る",
                "Back",
                "后退",
            ),
            ("Database/Metadata/Metadata.txt", "窓の題", "窗题", "新窗题"),
            ("Database/Metadata/Metadata.txt", "頁の題", "页题", "新页题"),
        ];
        let result = |round: usize| -> Value {
            let mut out = json!({});
            for (i, (file, key, t1, t2)) in entries.iter().enumerate() {
                let rel = file.replace('/', std::path::MAIN_SEPARATOR_STR);
                if round == 1 && i % 3 == 1 {
                    continue;
                } // unset, distinct from text=original
                out[&rel][key] = match round {
                    0 => json!({"text":t1,"status":"success"}),
                    1 if i % 3 == 2 => json!({"text":null}),
                    1 => json!({"text":key}),
                    2 => json!({"text":t2}),
                    _ => unreachable!(),
                };
            }
            out
        };
        let apply = |round| {
            save(&p.output, &result(round)).unwrap();
            crate::scripts::release(&p, &p.output).unwrap();
            run(root, &p, "import")
        };
        apply(0).unwrap();
        let first = snapshot();
        assert_ne!(original, first);
        // Exercise the two real desktop review actions through the Rust
        // pair editor, not just an artificial translation JSON.
        for (i, (file, key, _, _)) in entries.iter().enumerate() {
            let rel = file.replace('/', std::path::MAIN_SEPARATOR_STR);
            let mut project = crate::project::Project::open(&p).unwrap();
            assert!(project.catalog.completed(&rel, key));
            let editor = crate::pairs::Editor::open(&project, &rel).unwrap();
            let idx = editor
                .owners
                .iter()
                .position(|(f, k)| f == &rel && k == key)
                .unwrap();
            assert_ne!(editor.rows[idx]["value"], *key);
            if i % 2 == 0 {
                editor
                    .change(&mut project, &json!({"action":"keep","indices":[idx]}))
                    .unwrap();
            } else {
                editor
                    .change(
                        &mut project,
                        &json!({"action":"edit","indices":[idx],"value":key}),
                    )
                    .unwrap();
                editor
                    .change(&mut project, &json!({"action":"save","indices":[idx]}))
                    .unwrap();
            }
            let updated = file_json(&p.output);
            assert_eq!(updated[&rel][key]["text"], *key);
            assert_eq!(updated[&rel][key]["manual"], true);
            assert_eq!(updated[&rel][key]["status"], "success");
            assert!(crate::project::Project::open(&p)
                .unwrap()
                .catalog
                .completed(&rel, key));
        }
        crate::scripts::release(&p, &p.output).unwrap();
        run(root, &p, "import").unwrap();
        assert_eq!(
            snapshot(),
            original,
            "UI Keep/Save actually restore game files"
        );
        apply(0).unwrap();
        assert_eq!(snapshot(), first);
        apply(1).unwrap();
        assert_eq!(
            snapshot(),
            original,
            "explicit original, unset, and null must restore the actual engine payload"
        );
        run(root, &p, "export").unwrap();
        assert!(text(&p, "Map001.txt").contains("顔ありの原文\n\n##"));
        assert!(text(&p, "Database/Items/Items.txt").contains("薬草"));
        apply(2).unwrap();
        assert_ne!(snapshot(), original);
        assert_ne!(snapshot(), first);
        let doc = file_json(app.join("data/Map001.json"));
        assert_eq!(doc["displayName"], "真正新地图");
        assert_eq!(file_json(app.join("data/Items.json"))[1]["name"], "药用草");
        assert_eq!(
            fs::read_to_string(app.join("js/plugins/Mano_InputConfig.js")).unwrap(),
            r#"new MultiLanguageText("Back", "后退");"#
        );
        let mut data = file_json(app.join("data/Items.json"));
        data[1]["name"] = "作者更改".into();
        json_file(app.join("data/Items.json"), data);
        let before = snapshot();
        let cache = p.game.join("RTA_MVMZ_ORIGINAL_DB.json");
        let old_cache = fs::read(&cache).unwrap();
        let err = apply(1).unwrap_err();
        assert!(format!("{err:#}").contains("以外修改"));
        assert_eq!(snapshot(), before);
        assert_eq!(fs::read(&cache).unwrap(), old_cache);
    }
}
