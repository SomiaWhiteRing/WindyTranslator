//! Plain, hand-authored WOLF 2.x project; no borrowed game, archive, protected data or executables.
//! In a Windows checkout run: cargo test --manifest-path native/backend/Cargo.toml packaged_wolf_dat
//! The external program is the stock modules/UberWolf/WolfRPGText.exe, not a substitute bridge.
use super::*;
fn u32le(out: &mut Vec<u8>, x: usize) {
    out.extend_from_slice(&(x as u32).to_le_bytes());
}
fn string(out: &mut Vec<u8>, s: &str) {
    assert!(s.is_ascii());
    u32le(out, s.len() + 1);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}
fn game_dat() -> Vec<u8> {
    let mut out = b"\0W\0\0OL\0FM\0".to_vec();
    u32le(&mut out, 21);
    out.extend_from_slice(&[
        16, 4, 4, 0, 60, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 4, 4, 1, 0, 0, 0,
    ]);
    u32le(&mut out, 9);
    string(&mut out, "Snow/Day");
    string(&mut out, "0000-0000");
    u32le(&mut out, 0);
    for s in ["Original", "A", "B", "C", "", "Scripts/story.txt"] {
        string(&mut out, s)
    }
    let size_at = out.len();
    u32le(&mut out, 0);
    u32le(&mut out, 0);
    u32le(&mut out, 19);
    for v in [
        0u16, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 0, 320, 240, 224,
    ] {
        out.extend(v.to_le_bytes());
    }
    u32le(&mut out, 0);
    u32le(&mut out, 0);
    out.extend_from_slice(&[0; 32]);
    out.push(0xc2);
    let n = (out.len() - 1) as u32;
    out[size_at..size_at + 4].copy_from_slice(&n.to_le_bytes());
    out
}
fn common_dat() -> Vec<u8> {
    let mut out = b"\0W\0\0OL\0FC\0".to_vec();
    out.push(0x8f);
    u32le(&mut out, 1);
    out.push(0x8e);
    u32le(&mut out, 0);
    u32le(&mut out, 0x23);
    out.extend_from_slice(&[0; 7]);
    string(&mut out, "Smoke");
    u32le(&mut out, 1);
    out.push(1);
    u32le(&mut out, 101);
    out.push(0);
    out.push(1);
    string(&mut out, "#Date 12/25");
    out.push(0);
    string(&mut out, "");
    string(&mut out, "");
    out.push(0x8f);
    for _ in 0..4 {
        u32le(&mut out, 0)
    }
    out.extend_from_slice(&[0; 29]);
    for _ in 0..100 {
        string(&mut out, "");
    }
    out.push(0x91);
    string(&mut out, "");
    out.push(0x91);
    out.push(0x8f);
    out
}
#[test]
fn packaged_wolf_dat() {
    let tmp = tempfile::tempdir().unwrap();
    let game = tmp.path().join("game");
    let basic = game.join("Data/BasicData");
    fs::create_dir_all(&basic).unwrap();
    fs::create_dir_all(game.join("Data/Scripts")).unwrap();
    fs::write(game.join("Game.exe"), b"not executable; detection only").unwrap();
    fs::write(basic.join("Game.dat"), game_dat()).unwrap();
    fs::write(basic.join("CommonEvent.dat"), common_dat()).unwrap();
    fs::write(game.join("Data/Scripts/story.txt"), "Synthetic text\r\n").unwrap();
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let paths = Paths::new(tmp.path(), &game).unwrap();
    let out = Events {
        queue: std::sync::mpsc::channel().0,
        send: Box::new(|_, _| {}),
        epoch: 1,
        stop: Arc::new(false.into()),
        logfile: None,
    };
    task("initialize", &paths, &modules, &out).unwrap();
    task("export", &paths, &modules, &out).unwrap();
    let origin = scan_origin(&paths).unwrap();
    assert!(origin
        .get("WOLF/Resources/Scripts/story.txt.strings.txt")
        .is_some());
    assert!(origin.values().flatten().any(|(_, k)| k == "#Date 12/25"));
    // The UI and subsequent import must share the same proven four physical slots.
    let mut fonts = crate::fonts::Fonts::load(&paths, &modules)
        .unwrap()
        .unwrap();
    fonts
        .handle(
            &paths,
            &modules,
            &json!({"name":"pick","slot":2,"index":1}),
            &out,
        )
        .unwrap();
    fonts
        .handle(&paths, &modules, &json!({"name":"apply"}), &out)
        .unwrap();
    let mut values = json!({});
    for (file, rows) in &origin {
        for (m, src) in rows {
            if m["marker"] == "WOLFLogic" {
                continue;
            }
            let dst = src
                .replace("Snow/Day", "Snow/Night")
                .replace("#Date 12/25", "#Date 12/26")
                .replace("Synthetic text", "Rewritten text");
            let v = &mut values[file][src];
            v["text"] = dst.into();
            v["wolf_export_schema"] = 8.into();
            if !v["wolf_codes"].is_array() {
                v["wolf_codes"] = json!([])
            }
            v["wolf_codes"]
                .as_array_mut()
                .unwrap()
                .push(m["wolf_code"].clone());
        }
    }
    let catalog = tmp.path().join("translations.json");
    save(&catalog, &values).unwrap();
    scripts::release(&paths, &catalog).unwrap();
    task("import", &paths, &modules, &out).unwrap();
    let verify = tmp.path().join("reread");
    run(&modules, "dump", &game.join("Data"), &verify, None).unwrap();
    let checked = docs(&verify).unwrap();
    assert_eq!(checked["game/Game.json"]["Title"], "Snow/Night");
    assert_eq!(checked["game/Game.json"]["SubFonts"], json!(["A", "", "C"]));
    assert!(checked
        .values()
        .any(|v| v["commands"][0]["stringArgs"][0] == "#Date 12/26"));
    assert_eq!(
        fs::read(game.join("Data/Scripts/story.txt")).unwrap(),
        b"Rewritten text\r\n"
    );
    task("export", &paths, &modules, &out).unwrap();
    assert!(scan_origin(&paths)
        .unwrap()
        .values()
        .flatten()
        .any(|(_, k)| k == "#Date 12/26"));
}
