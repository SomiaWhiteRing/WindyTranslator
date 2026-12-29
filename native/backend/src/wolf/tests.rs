use super::*;
use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex},
};

fn fixture() -> Docs {
    serde_json::from_str(include_str!("fixtures/roundtrip.json")).unwrap()
}
#[test]
fn parity_with_python_v8_golden() {
    let x = flow::analyze(&fixture()).unwrap();
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/python-v8-expected.json")).unwrap();
    let mut count = 0;
    for row in golden.as_array().unwrap() {
        let f = s(&row["file"]);
        let (m, t) = x.entries[f]
            .iter()
            .find(|(m, _)| m["path"] == row["path"])
            .unwrap_or_else(|| panic!("missing {}", row["path"]));
        assert_eq!(t, s(&row["value"]));
        assert_eq!(m["marker"], row["marker"], "{t}");
        assert_eq!(m["wolf_transport"], row["m"]["wolf_transport"], "{t}");
        assert_eq!(
            m["identifier_translation_policy"],
            row["m"]["identifier_translation_policy"]
        );
        assert_eq!(m["wolf_code"], row["m"]["wolf_code"]);
        count += 1;
    }
    assert_eq!(x.entries.values().map(|v| v.len()).sum::<usize>(), count);
    assert_eq!(count, 21);
}
#[test]
fn dynamic_database_callbacks_follow_only_used_fields_and_known_event_targets() {
    let d: Docs = serde_json::from_str(include_str!("fixtures/callbacks.json")).unwrap();
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/callbacks-python-v8.json")).unwrap();
    let a = flow::analyze(&d).unwrap();
    for row in list(&golden) {
        let f = s(&row[0]);
        let (m, _) = a.entries[f]
            .iter()
            .find(|(m, _)| m["path"] == row[1])
            .unwrap();
        assert_eq!(m["marker"], row[2], "{} in {}", row[3], f);
    }
    assert_eq!(
        a.entries.values().map(Vec::len).sum::<usize>(),
        list(&golden).len()
    );
    assert_eq!(list(&golden).len(), 12);
    let mut d = d;
    // A coincidentally named callback column without runtime dispatch is not executable.
    d.get_mut("maps/Room.json").unwrap()["events"][0]["pages"][0]["list"][1]["stringArgs"][0] =
        "Unknown\\cself[11]".into();
    let a = flow::analyze(&d).unwrap();
    assert_eq!(
        a.entries["databases/DataBase.json"]
            .iter()
            .find(|(_, v)| v == "春の光")
            .unwrap()
            .0["marker"],
        "WOLFLogic"
    );
}
#[test]
fn a_bare_or_embedded_untyped_database_name_is_not_a_proven_reference() {
    for raw in ["泉の鍵", "再生=泉の鍵"] {
        let mut d = fixture();
        d.get_mut("maps/Room.json").unwrap()["events"][0]["pages"][0]["list"][14]["stringArgs"]
            [0] = raw.into();
        let a = flow::analyze(&d).unwrap();
        let (m, _) = a.entries["databases/DataBase.json"]
            .iter()
            .find(|(_, v)| v == "泉の鍵")
            .unwrap();
        assert_eq!(m["marker"], "WOLFLogic");
        assert_eq!(m["identifier_reference_complete"], false);
        let edges = m["identifier_references"].as_array().unwrap();
        assert_eq!(edges.len(), 1);
    }
}
#[test]
fn transport_preserves_ruby_order_literals_and_newlines() {
    let mut m = json!({"marker":"WOLFText"});
    let key = transport::encode(&mut m, r"\C[2]\r[鍵,かぎ]「ひらけ」\!").unwrap();
    let mut row = row_metadata(&m);
    row["wolf_protected_literals"] = json!(["ひらけ"]);
    let (masked, tags, opt) = transport::mask(&row, &key);
    assert!(!masked.contains("ひらけ") && !masked.contains("{{WINDY_WOLF"));
    assert_eq!((tags.len(), opt.len()), (4, 1));
    let ruby = opt.first().unwrap();
    let drop = masked.replace(ruby, "").replace('鍵', "钥");
    let decoded = transport::unmask(&drop, &tags, &opt).unwrap();
    transport::validate_row(&row, &key, &decoded).unwrap();
    assert_eq!(
        transport::decode(&decoded, &m).unwrap(),
        r"\C[2]钥「ひらけ」\!"
    );
    for bad in [
        masked.replace(&tags[0].0, ""),
        masked.replace(&tags[0].0, &tags[3].0),
        format!("{masked}{ruby}"),
        format!("{masked}[[W99:deadbeef]]"),
    ] {
        assert!(transport::unmask(&bad, &tags, &opt).is_err(), "{bad}");
    }
    for bad in [
        format!("{key}\n"),
        key.replace("ひらけ", "打开"),
        format!("{key}{{{{WINDY_WOLF_"),
        format!("{key}{}", s(&m["wolf_transport"]["tokens"][0][0])),
    ] {
        assert!(transport::validate_row(&row, &key, &bad).is_err(), "{bad}");
    }
    assert_eq!(
        transport::decode(&key, &m).unwrap(),
        r"\C[2]\r[鍵,かぎ]「ひらけ」\!"
    );
    let old = json!({"wolf_codes":["x"]});
    assert!(transport::validate_row(&old, "鍵[[W1:fea]]", "钥").is_err());
}
#[test]
fn resource_slash_is_not_a_separator() {
    for s in ["#今天12/25", "3/5 得点", "#開幕", "今天/明天"] {
        let mut out = vec![];
        add(
            &mut out,
            json!({"marker":"Message","kind":"json","file":"x","path":["a"]}),
            s,
            true,
        )
        .unwrap();
        assert_eq!(out[0].0["marker"], "Message");
    }
    for s in ["Picture/人.png", r"sound\曲.ogg", "MapData/Test.mps"] {
        let mut out = vec![];
        add(
            &mut out,
            json!({"marker":"Message","kind":"json","file":"x","path":["a"]}),
            s,
            true,
        )
        .unwrap();
        assert_eq!(out[0].0["marker"], "WOLFLogic");
    }
    let mut out = vec![];
    assert!(add(&mut out, json!({"file":"x"}), "一行\n  ## \n次", false).is_err());
    assert!(out.is_empty());
}
// Hand-authored translations for every synthetic displayed string. Test failures should
// exercise their intended owner/role/physical postcondition, not accidentally pass on kana.
#[cfg(unix)]
fn sample_zh(mut s: String) -> String {
    for (a, b) in [
        ("冬祭り", "冬祭"),
        ("今日は", "今天是"),
        ("12/25です", "12/25"),
        ("の夜", "之夜"),
        ("を選ぶ", "中选择"),
        ("の朝", "之晨"),
        ("泉の鍵", "泉之钥"),
        ("白い花", "白花"),
        ("美しい朝", "美丽的早晨"),
        ("物語の朝", "故事的清晨"),
        ("こんにちは;皆さん", "你好;各位"),
    ] {
        s = s.replace(a, b);
    }
    s
}
#[cfg(unix)]
struct Harness {
    _tmp: tempfile::TempDir,
    p: Paths,
    modules: PathBuf,
    out: Events,
    messages: Arc<Mutex<Vec<Value>>>,
}
#[cfg(unix)]
impl Harness {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        let data = game.join("Data");
        let modules = temp.path().join("modules");
        for (f, b) in [
            ("Game.exe", b"synthetic fixture only".as_slice()),
            ("Data/BasicData/Game.dat", b"unprotected-fixture"),
            ("Data/BasicData/CommonEvent.dat", b"unprotected-fixture"),
            ("Data/Scripts/本.txt", b"\xef\xbb\xbf"),
            ("Data/DevNotes/not runtime.txt", b"notes"),
        ] {
            let file = game.join(f);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b).unwrap();
        }
        fs::write(
            data.join("Scripts/本.txt"),
            "\u{feff}# scene\r\n:物語の朝\r\n---END_SCENE---\r\n",
        )
        .unwrap();
        fs::create_dir_all(data.join("Tables")).unwrap();
        fs::write(
            data.join("Tables/台詞.csv"),
            "\u{feff}ID;Text;Path\r\n1;\"こんにちは;皆さん\";Picture/顔.png\r\n",
        )
        .unwrap();
        fs::write(
            data.join("Scripts/unknown.txt"),
            "@COMMAND\n[script]\n守る\n",
        )
        .unwrap();
        let model = data.join("SyntheticDump");
        for (f, d) in fixture() {
            save(&model.join(f), &d).unwrap();
        }
        let bridge = modules.join("UberWolf/WolfRPGText.exe");
        fs::create_dir_all(bridge.parent().unwrap()).unwrap();
        fs::write(&bridge,"#!/bin/sh\nset -eu\nif [ \"$1\" = dump ]; then mkdir -p \"$3\"; cp -r \"$2/SyntheticDump/.\" \"$3/\"; elif [ \"$1\" = apply ]; then for d in \"$3\"/common \"$3\"/maps \"$3\"/game \"$3\"/databases; do cp -r \"$d/.\" \"$4/SyntheticDump/$(basename \"$d\")/\"; done; else exit 9; fi\n").unwrap();
        fs::set_permissions(&bridge, fs::Permissions::from_mode(0o700)).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../modules/WOLF/FusionPixel/fusion-pixel-12px-proportional-zh_hans.ttf");
        let dst = modules.join("WOLF/FusionPixel/fusion-pixel-12px-proportional-zh_hans.ttf");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::copy(src, dst).unwrap();
        let p = Paths::new(temp.path(), &game).unwrap();
        let messages = Arc::new(Mutex::new(vec![]));
        let got = messages.clone();
        let out = Events {
            send: Box::new(move |v, _| got.lock().unwrap().push(v)),
            queue: mpsc::channel().0,
            epoch: 1,
            stop: Arc::new(false.into()),
            logfile: None,
        };
        Self {
            _tmp: temp,
            p,
            modules,
            out,
            messages,
        }
    }
    fn task(&self, n: &str) -> Result<()> {
        task(n, &self.p, &self.modules, &self.out)
    }
    fn output(&self, mut trans: impl FnMut(&str, &str, &Value) -> String) -> Value {
        let mut out = json!({});
        for (f, rows) in scan_origin(&self.p).unwrap() {
            let raw = read(&self.p.game.join("StringScripts_Origin").join(&f)).unwrap();
            let catalog =
                scripts::catalog_rows(&f, &raw, true, false, &Value::Null, &mut HashMap::new()).unwrap();
            for (m, k) in rows {
                if m["marker"] == "WOLFLogic" {
                    continue;
                }
                let v = sample_zh(trans(&f, &k, &m));
                let r = &catalog[&k];
                reuse(&mut out[&f][&k], r, &v, false);
            }
        }
        out
    }
    fn release(&self, v: &Value) -> Result<usize> {
        let path = self._tmp.path().join("output.json");
        save(&path, v)?;
        scripts::release(&self.p, &path)
    }
}
#[cfg(unix)]
#[test]
fn workflow_with_physical_files_exercising_actual_tasks_and_font_ui() {
    let h = Harness::new();
    h.task("initialize").unwrap();
    h.task("export").unwrap();
    let d = &h.p.game.join("Data");
    let origin = h.p.game.join("StringScripts_Origin");
    assert!(!origin.join("WOLF/Resources/DevNotes").exists());
    assert!(!origin
        .join("WOLF/Resources/Scripts/unknown.txt.strings.txt")
        .exists());
    let mut fonts = crate::fonts::Fonts::load(&h.p, &h.modules)
        .unwrap()
        .unwrap();
    fonts.send(&h.out);
    let index = {
        let queue = h.messages.lock().unwrap();
        list(&queue.last().unwrap()["choices"][0])
            .iter()
            .position(|x| s(x).starts_with("[随附]"))
            .unwrap()
    };
    fonts
        .handle(
            &h.p,
            &h.modules,
            &json!({"name":"pick","slot":0,"index":index}),
            &h.out,
        )
        .unwrap();
    fonts
        .handle(
            &h.p,
            &h.modules,
            &json!({"name":"pick","slot":2,"index":1}),
            &h.out,
        )
        .unwrap();
    fonts
        .handle(&h.p, &h.modules, &json!({"name":"apply"}), &h.out)
        .unwrap();
    let manifest = object(&h.p.game.join(".windy_wolf/manifest.json")).unwrap();
    let plan = manifest["font_revision"]["applied_slots"]
        .as_array()
        .unwrap();
    let family = s(&plan[0]["family"]);
    assert!(family.contains("Fusion"));
    let font = h.p.game.join(s(&plan[0]["files"][0]["filename"]));
    assert_eq!(
        hash_bytes(&fs::read(&font).unwrap()),
        plan[0]["files"][0]["sha256"]
    );
    let result = h.output(|_, k, _| {
        k.replace("泉の鍵", "泉之钥")
            .replace("白い花", "白花")
            .replace("美しい朝", "美丽的早晨")
            .replace("物語の朝", "故事的清晨")
            .replace("こんにちは;皆さん", "你好;大家")
            .replace("12/25です", "12/25")
            .replace("今日は", "今天是")
    });
    assert!(h.release(&result).unwrap() > 0);
    h.task("import").unwrap();
    h.task("import").unwrap();
    // A real temporary Data tree, exact CSV/TXT bytes, root font file and real project manifest.
    // The Linux test helper models only the opaque native WOLF dat dump/apply boundary.
    assert_eq!(
        read(&d.join("Scripts/本.txt")).unwrap(),
        "# scene\r\n:故事的清晨\r\n---END_SCENE---\r\n"
    );
    assert_eq!(
        fs::read(d.join("Tables/台詞.csv")).unwrap(),
        "\u{feff}ID;Text;Path\r\n1;\"你好;大家\";Picture/顔.png\r\n".as_bytes()
    );
    assert_eq!(
        read(&d.join("Scripts/unknown.txt")).unwrap(),
        "@COMMAND\n[script]\n守る\n"
    );
    let mut g = object(&d.join("SyntheticDump/game/Game.json")).unwrap();
    assert_eq!(g["MainFont"], family);
    assert_eq!(g["SubFonts"], json!(["A", "", "C"]));
    let map = object(&d.join("SyntheticDump/maps/Room.json")).unwrap();
    let cmds = &map["events"][0]["pages"][0]["list"];
    assert_eq!(cmds[12]["stringArgs"][2], "泉之钥");
    assert_eq!(cmds[4]["stringArgs"][0], "ひらけ");
    assert_eq!(cmds[7]["stringArgs"][1], "決定キー");
    assert_eq!(cmds[6]["stringArgs"][1], "美丽的早晨");
    let db = object(&d.join("SyntheticDump/databases/DataBase.json")).unwrap();
    assert_eq!(db["types"][0]["data"][0]["data"][0]["value"], "泉之钥");
    assert_eq!(db["types"][0]["data"][0]["data"][1]["value"], "白花");
    assert_eq!(db["types"][0]["data"][0]["data"][2]["value"], "内部キー");
    let f = crate::fonts::Fonts::load(&h.p, &h.modules)
        .unwrap()
        .unwrap();
    f.send(&h.out);
    assert_eq!(
        h.messages.lock().unwrap().last().unwrap()["families"],
        json!([family, "A", "", "C"])
    );
    h.task("export").unwrap();
    let re = scan_origin(&h.p).unwrap();
    assert!(re.values().flatten().any(|(_, k)| k == "泉之钥"));
    assert!(re.values().flatten().any(|(_, k)| k == "故事的清晨"));
    // The UI reports a live external font change, not the old manifest label.
    g["MainFont"] = "External".into();
    save(&d.join("SyntheticDump/game/Game.json"), &g).unwrap();
    let f = crate::fonts::Fonts::load(&h.p, &h.modules)
        .unwrap()
        .unwrap();
    f.send(&h.out);
    assert_eq!(
        h.messages.lock().unwrap().last().unwrap()["families"][0],
        "External"
    );
}
#[cfg(unix)]
#[test]
fn negative_stages_preserve_previous_data_and_published_scripts() {
    let h = Harness::new();
    h.task("export").unwrap();
    let original_map = fs::read(h.p.game.join("Data/SyntheticDump/maps/Room.json")).unwrap();
    for bad in ["lost", "collision", "tag", "logic", "extra"] {
        let mut v = h.output(|_, k, _| k.to_owned());
        match bad {
            "lost" => {
                v["WOLF/Binary/game/Game.json.txt"]["冬祭り"]["wolf_codes"] = json!(["alien"]);
            }
            "collision" => {
                v["WOLF/Binary/databases/DataBase.json.txt"]["泉の鍵"]["text"] = "灯の鍵".into();
            }
            "tag" => {
                let f = &mut v["WOLF/Binary/maps/Room.json.txt"];
                let k = f
                    .as_object()
                    .unwrap()
                    .keys()
                    .find(|k| k.contains("WINDY_WOLF"))
                    .unwrap()
                    .clone();
                f[&k]["text"] = "标签都没了".into();
            }
            "logic" => {
                v["WOLF/Binary/maps/Room.json.txt"]["「ひらけ」を選ぶ"]["text"] =
                    "请选择「打开」".into();
            }
            _ => {
                v["WOLF/Binary/game/Game.json.txt"]["冬祭り"]["wolf_codes"]
                    .as_array_mut()
                    .unwrap()
                    .push("alien".into());
            }
        }
        assert!(h.release(&v).is_err(), "{bad}");
        assert_eq!(
            fs::read(h.p.game.join("Data/SyntheticDump/maps/Room.json")).unwrap(),
            original_map
        );
        assert_eq!(
            read(&h.p.scripts.join("WOLF/Binary/game/Game.json.txt")).unwrap(),
            read(
                &h.p.game
                    .join("StringScripts_Origin/WOLF/Binary/game/Game.json.txt")
            )
            .unwrap()
        );
    }
    let v = h.output(|_, k, _| k.replace("白い花", "白花"));
    h.release(&v).unwrap();
    fs::write(h.p.game.join("Data/Scripts/本.txt"), "changed elsewhere").unwrap();
    assert!(h.task("import").is_err());
    assert_eq!(
        read(&h.p.game.join("Data/Scripts/本.txt")).unwrap(),
        "changed elsewhere"
    );
    assert_eq!(
        fs::read(h.p.game.join("Data/SyntheticDump/maps/Room.json")).unwrap(),
        original_map
    );
}

#[cfg(unix)]
#[test]
fn historical_v8_origin_resume_release_import_without_new_sidecars() {
    let h = Harness::new();
    h.task("export").unwrap();
    let roots = [h.p.game.join("StringScripts_Origin"), h.p.scripts.clone()];
    // These are the real Python-emitted records, not a Rust re-export.
    let rows: Value =
        serde_json::from_str(include_str!("fixtures/python-v8-expected.json")).unwrap();
    let mut grouped = BTreeMap::<String, String>::new();
    for r in list(&rows) {
        let mut m = r["m"].clone();
        m["wolf_export_schema"] = 8.into();
        let group = if r["marker"] == "WOLFLogic" {
            "Logic"
        } else {
            "Binary"
        };
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&m).unwrap());
        let dst = grouped
            .entry(format!("WOLF/{group}/{}.txt", s(&r["file"])))
            .or_default();
        dst.push_str(&format!(
            "@WOLF {encoded}\n#{}#\n{}\n##\n",
            s(&r["marker"]),
            s(&r["value"])
        ));
    }
    for root in &roots {
        for (k, v) in &grouped {
            fs::write(root.join(k), v).unwrap();
        }
    }
    fs::remove_dir_all(h.p.game.join(".windy_wolf/original_json/_resources")).unwrap();
    let (contracts, lits) = project_contracts(&h.p).unwrap();
    assert!(lits.contains(&"ひらけ".to_string()));
    let r = contracts
        .iter()
        .find(|((_, k), _)| k == "「ひらけ」を選ぶ")
        .unwrap();
    assert_eq!(r.1["wolf_protected_literals"], json!(["ひらけ"]));
    let v = h.output(|_, src, m| {
        let mut out = src
            .replace("泉の鍵", "泉之钥")
            .replace("物語の朝", "新的一天")
            .replace("こんにちは;皆さん", "你好;各位");
        for t in list(&m["wolf_transport"]["tokens"]) {
            if t[3] == false {
                out = out.replace(s(&t[0]), "");
            }
        }
        out
    });
    h.release(&v).unwrap();
    h.task("import").unwrap();
    h.task("import").unwrap();
    let controls = object(&h.p.game.join("Data/SyntheticDump/maps/Room.json")).unwrap();
    let line = s(&controls["events"][0]["pages"][0]["list"][5]["stringArgs"][0]);
    assert!(line.contains('雪') && !line.contains("\\r[") && line.contains("\\C[1]"));
    assert_eq!(
        read(&h.p.game.join("Data/Scripts/本.txt")).unwrap(),
        "# scene\r\n:新的一天\r\n---END_SCENE---\r\n"
    );
}

#[cfg(unix)]
#[test]
fn release_checks_actual_target_and_only_exempts_quoted_logic_literals() {
    let h = Harness::new();
    h.task("export").unwrap();
    let mut v = h.output(|_, k, _| k.to_owned());
    h.release(&v).unwrap();
    v["WOLF/Binary/game/Game.json.txt"]["冬祭り"]["text"] = "夏祭り".into();
    let err = h.release(&v).unwrap_err();
    assert!(
        format!("{err:#}").contains("假名"),
        "unexpected rejection: {err:#}"
    );
    save(
        &h._tmp.path().join("app_config.json"),
        &json!({"translate_config":{"target_language":"日语"}}),
    )
    .unwrap();
    h.release(&v).unwrap();
    // Changing the language never relaxes semantic identity or tag ownership.
    v["WOLF/Binary/maps/Room.json.txt"]["「ひらけ」を選ぶ"]["text"] = "「あけ」から選ぶ".into();
    assert!(h.release(&v).is_err());
}
#[cfg(unix)]
#[test]
fn typed_name_comparisons_follow_the_same_database_row_through_import() {
    // The independent Python oracle emits a database_selector edge and a
    // string_comparison edge at exactly these source paths for each expression.
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/typed-python-v8.json")).unwrap();
    for expr in ["<choice>泉の鍵|灯の鍵", "泉の鍵"] {
        let h = Harness::new();
        let path = h.p.game.join("Data/SyntheticDump/maps/Room.json");
        let mut map_doc = object(&path).unwrap();
        let cs = map_doc["events"][0]["pages"][0]["list"]
            .as_array_mut()
            .unwrap();
        cs.insert(
            14,
            json!({"code":112,"indent":0,"intArgs":[1,1600013],"stringArgs":[expr]}),
        );
        for (i, c) in cs.iter_mut().enumerate() {
            c["index"] = i.into();
        }
        save(&path, &map_doc).unwrap();
        h.task("export").unwrap();
        let origin = scan_origin(&h.p).unwrap();
        let (m, key) = origin
            .values()
            .flatten()
            .find(|(m, k)| k == "泉の鍵" && m["identifier_namespace"].is_array())
            .unwrap();
        assert_eq!(
            json!([
                m["marker"],
                m["identifier_reference_complete"],
                m["identifier_references"]
            ]),
            golden[expr]
        );
        let (contracts, _) = project_contracts(&h.p).unwrap();
        let contract = &contracts[&(
            "WOLF/Binary/databases/DataBase.json.txt".into(),
            key.clone(),
        )];
        assert!(!list(&contract["wolf_protected_literals"])
            .iter()
            .any(|v| v == "泉の鍵"));
        h.release(&h.output(|_, k, _| k.to_owned())).unwrap();
        h.task("import").unwrap();
        let reread = object(&path).unwrap();
        let cs = &reread["events"][0]["pages"][0]["list"];
        assert_eq!(cs[14]["stringArgs"][0], expr.replace("泉の鍵", "泉之钥"));
        assert_eq!(cs[12]["stringArgs"][2], "泉之钥");
        assert_eq!(cs[4]["stringArgs"][0], "ひらけ");
        h.task("export").unwrap();
    }
}
#[cfg(unix)]
#[test]
fn catalog_accepts_windows_paths_but_rejects_alias_collisions() {
    let h = Harness::new();
    h.task("export").unwrap();
    let original = h.output(|_, k, _| k.to_owned());
    let mut win = json!({});
    for (k, v) in map(&original) {
        win[k.replace('/', "\\")] = v.clone();
    }
    h.release(&win).unwrap();
    let (k, entries) = map(&original).next().unwrap();
    win[k] = entries.clone();
    assert!(format!("{:#}", h.release(&win).unwrap_err()).contains("重复相对路径"));
}
#[test]
fn charset_coverage_and_font_integrity_checks_are_physical() {
    let f = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../modules/WOLF/FusionPixel/fusion-pixel-12px-proportional-zh_hans.ttf");
    let lib = freetype::Library::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("随附字体.ttf");
    fs::copy(&f, &copy).unwrap();
    let family = font_files::faces(&lib, &copy).remove(0).0;
    assert_eq!(family, "Fusion Pixel 12px Prop zh_hans");
    let c = font_files::Candidate {
        family,
        kind: "module",
        files: vec![copy],
    };
    let glyphs = ['风', '\u{10ffff}'].into_iter().collect();
    let missing = font_files::coverage(&c, &glyphs).unwrap();
    assert!(!missing.contains(&'风'));
    assert!(missing.contains(&'\u{10ffff}'));
}
