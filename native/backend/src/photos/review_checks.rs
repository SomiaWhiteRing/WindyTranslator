//! Uses a fresh catalog from natural, source-backed scans, not hand-labelled
//! mock rows. Drive the same picture editor events as the packaged desktop.
use super::*;
use crate::legacy_picture::catalog_export::FreshCatalog;
use std::{fs, sync::Mutex};

pub(crate) fn verify(
    game: &Path, root: &Path, modules: &Path, catalog: &FreshCatalog,
) -> Result<()> {
    fs::write(game.join("RPG_RT.lmt"), [])?;
    let p = Paths::new(root, game)?;
    save(&p.scripts.join("PictureText/layout.json"), &catalog.layout)?;
    save(&p.pictures.join("inventory.json"), &catalog.inventory)?;
    let id = &catalog.assets_by_resource["old.png"][0];
    let original = s(&catalog.layout["assets"][id]["text"]);
    save(&p.source, &json!({"Map0001.txt":{"old":{
        "original_marker":"PictureText","picture_id":id,"text_to_translate":original
    }}}))?;
    fs::write(p.scripts.join("Map0001.txt"), format!("#PictureText# 1 {id}\n{original}\n##\n"))?;
    let mut project = Project::open(&p)?;
    // A previously rendered/marked resource can still need user action even
    // when all current reader candidates are only supplemental observations.
    for name in ["new.png", "layer.png"] {
        let record = project.album.records[name].clone();
        for (result,state) in [("skip","error"), ("mixed","mixed")] {
            project.album.records[name]["result"] = json!([result]);
            assert_eq!(project.album.state(name), state);
        }
        project.album.records[name] = record.clone();
        let mut base = json!({});
        for k in ["source","grid","frames","numbers"] {
            if let Some(value) = record.get(k) { base[k] = value.clone(); }
        }
        project.album.decisions[name] = json!({"base":base,"awaiting":["previous-field"]});
        assert_eq!(project.album.state(name), "replaced");
        project.album.decisions.as_object_mut().unwrap().remove(name);
    }
    let messages = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = messages.clone();
    let out = Events {
        queue: std::sync::mpsc::channel().0, send: Box::new(move |v, _| log.lock().unwrap().push(v)),
        epoch: 0, stop: Arc::new(AtomicBool::new(false)), logfile: None,
    };
    let latest = |kind: &str| messages.lock().unwrap().iter().rev()
        .find(|e| e["event"] == kind).expect("expected desktop event").clone();
    let mut editor = Editor::open(&mut project, modules, "932", "日语", false)?;
    editor.dispatch(&mut project, &json!({"action":"review","page":2}), &out)?;
    editor.dispatch(&mut project, &json!({"action":"filter","query":"文字確認"}), &out)?;
    let files = latest("photo_list");
    for name in ["new.png", "layer.png", "old.png"] {
        assert!(list(&files["items"]).iter().any(|r| r[0] == name), "{name} not searchable");
    }
    for (name, expected) in [("new.png","文字带"),("layer.png","色层片段")] {
        let bytes = fs::read(game.join("Picture").join(name))?;
        editor.dispatch(&mut project, &json!({"action":"choose","name":name}), &out)?;
        let state = latest("photo_review");
        assert_eq!(state["text"], "文字確認");
        assert_eq!(state["editable"], false);
        assert_eq!(state["region_commands"], false);
        assert!(s(&state["rows"][0][0]).contains(expected));
        assert!(s(&state["rows"][0][0]).contains("只读"));
        assert!(!list(&state["actions"]).iter().any(|r| r[2] == true));
        for op in ["source_text","add","merge","split","remove","correct","rescan","reset","undo"] {
            let error = editor.dispatch(&mut project, &json!({"action":op,"value":"試験"}), &out)
                .err().expect("supplement accepted as a correction");
            assert!(error.to_string().contains("只读"), "{op}: {error}");
        }
        editor.dispatch(&mut project, &json!({"action":"save"}), &out)?;
        assert_eq!(editor.text,"文字確認");
        assert!(editor.edits.is_empty());
        assert_eq!(bytes, fs::read(game.join("Picture").join(name))?);
        assert!(!project.album.grouped.contains_key(name));
        assert!(!p.pictures.join("manual_actions_v3.json").exists());
        // A new hand-drawn selection is a separate request; it must start
        // without the hint's string, and then use the original proof path.
        editor.dispatch(&mut project, &json!({"action":"source_box","box":[1,1,21,13]}), &out)?;
        let reset = latest("photo_review");
        assert_eq!(reset["text"], "");
        assert_eq!(reset["editable"], true);
        assert_eq!(reset["region_commands"], true);
        assert!(list(&reset["actions"]).iter().any(|r| r[0]=="add" && r[2]==true));
    }
    editor.dispatch(&mut project, &json!({"action":"choose","name":"double.png"}), &out)?;
    assert_eq!(list(&latest("photo_review")["rows"]).len(), 2);
    editor.dispatch(&mut project, &json!({"action":"source_select","index":1,"add":true}), &out)?;
    let both = latest("photo_review");
    assert_eq!(both["editable"], false);
    assert_eq!(both["region_commands"], false);
    assert_eq!(list(&both["rows"]).iter().filter(|r|r[1]==true).count(), 2);
    assert!(!list(&both["actions"]).iter().any(|r|r[2]==true));
    for op in ["merge", "rescan"] {
        let why = editor.dispatch(&mut project,&json!({"action":op}),&out).err().unwrap();
        assert!(why.to_string().contains("只读"));
    }
    // A fresh catalog excludes legacy owners and clues on the same image.
    // Defensively exercise a stale mixed review by appending an ordinary row
    // to the actual open view without modifying the actual source or catalog.
    let id = catalog.assets_by_resource["old.png"][0].clone();
    let clue_text = editor.fields[0].text.clone();
    editor.fields.push(ReviewField::formal(&id, &catalog.layout["assets"][&id]));
    editor.dispatch(&mut project, &json!({"action":"source_select","index":2,"add":true}), &out)?;
    assert_eq!(latest("photo_review")["region_commands"], false);
    let locked = editor.dispatch(&mut project, &json!({"action":"rescan"}), &out).err().unwrap();
    assert!(locked.to_string().contains("只读"));
    assert!(editor.edits.is_empty());
    assert_eq!(editor.fields[0].text, clue_text);
    // Existing f788 candidates and formal rows keep their prior controls.
    editor.dispatch(&mut project, &json!({"action":"choose","name":"reserved.png"}), &out)?;
    let candidate = latest("photo_review");
    assert_eq!(candidate["editable"], true);
    assert!(list(&candidate["actions"]).iter().any(|r| r[0]=="add" && r[2]==true));
    editor.dispatch(&mut project, &json!({"action":"choose","name":"old.png"}), &out)?;
    let formal = latest("photo_review");
    assert_eq!(formal["editable"], true);
    assert_eq!(formal["region_commands"], true);
    assert!(list(&formal["actions"]).iter().any(|r| r[0]=="correct" && r[2]==true));

    // Import has no work items, files, or backup rights for either hint.
    let plan = import_images::Plan::inspect(&project,&mut editor.glyphs,false,false,&out)?;
    for name in ["new.png","layer.png"] {
        assert!(!plan.outcomes.contains_key(name));
        assert!(!p.pictures.join("original").join(name).exists());
    }
    assert!(plan.files.is_empty());
    Ok(())
}
