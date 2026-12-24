// Independent synthetic fixtures use only the bundled Misaki 8px font.
use super::*;
use crate::recognition;
use serde_json::json;

fn difference(a: &RgbaImage, b: &RgbaImage, except: Option<[i32; 4]>) -> usize {
    assert_eq!(a.dimensions(), b.dimensions());
    a.enumerate_pixels()
        .filter(|(x, y, p)| {
            let (x, y) = (*x as i32, *y as i32);
            let checked = except.is_none_or(|r| x < r[0] || y < r[1] || x >= r[2] || y >= r[3]);
            checked && **p != *b.get_pixel(x as u32, y as u32)
        })
        .count()
}
fn misaki(modules: &Path) -> Glyphs {
    let mut z = zip::ZipArchive::new(
        fs::File::open(modules.join("PictureFonts/misaki-gothic.zip")).unwrap(),
    )
    .unwrap();
    let mut b = vec![];
    z.by_name("2021.columns")
        .unwrap()
        .read_to_end(&mut b)
        .unwrap();
    let mut items = HashMap::new();
    for r in b.chunks_exact(13) {
        let Some(c) = char::from_u32(u32::from_le_bytes(r[..4].try_into().unwrap())) else {
            continue;
        };
        let w = r[4] as usize;
        if w > 8 {
            continue;
        }
        let mut pixels = vec![];
        for x in 0..w {
            for y in 0..8 {
                if r[5 + x] & (128 >> y) != 0 {
                    pixels.push((x as i32, y as i32));
                }
            }
        }
        items.insert(
            (8, c),
            Glyph {
                advance: w as i32,
                pixels,
            },
        );
    }
    Glyphs {
        player: PathBuf::new(),
        game: PathBuf::new(),
        encoding: "932".into(),
        lang: "ja".into(),
        stream: None,
        items,
    }
}
#[test]
fn local_scan_and_writer_independent_fixtures() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let modules = root.join("../../modules");
    let dir = root.join("tests/fixtures/picture-local");
    let expectations: Vec<Value> =
        serde_json::from_slice(&fs::read(dir.join("expectations.json")).unwrap()).unwrap();
    for row in expectations {
        let name = row["file"].as_str().unwrap();
        let path = dir.join(name);
        let ground = Raster::read(&dir.join(row["background"].as_str().unwrap())).unwrap();
        let source = Raster::read(&path).unwrap();
        let found = recognition::recognize(&source, name, &modules).unwrap();
        if matches!(
            name,
            "input/04-corrupted.png"
                | "input/05-beam-art.png"
                | "input/08-texture.png"
                | "input/11-random-bg.png"
                | "input/12-blank.png"
                | "input/13-transparent-target.png"
        ) {
            assert!(found.is_empty(), "{name}: unexpected {found:?}");
            continue;
        }
        assert_eq!(found.len(), 1, "{name}: {found:?}");
        let r = &found[0];
        assert_eq!(r["text"], row["word"], "{name}");
        let a = [
            num(&r["x"]),
            num(&r["y"]),
            num(&r["x"]) + num(&r["width"]),
            num(&r["y"]) + num(&r["height"]),
        ];
        let safe: [i32; 4] =
            serde_json::from_value(row["authorized_source_pixel_region"].clone()).unwrap();
        assert!(
            a[0] >= safe[0] && a[1] >= safe[1] && a[2] <= safe[2] && a[3] <= safe[3],
            "{name}: {a:?}"
        );
        let mut glyphs = misaki(&modules);
        let mut canvas = Raster::read(&path).unwrap();
        canvas
            .draw(r, "", &Value::Null, &mut glyphs, true, false)
            .unwrap();
        assert_eq!(
            difference(&canvas.image, &ground.image, None),
            0,
            "{name}: source erase"
        );
        let mut canvas = Raster::read(&path).unwrap();
        canvas
            .draw(
                r,
                r["text"].as_str().unwrap(),
                &Value::Null,
                &mut glyphs,
                false,
                false,
            )
            .unwrap();
        assert_eq!(
            difference(&canvas.image, &source.image, None),
            0,
            "{name}: forced original repaint"
        );
        let mut canvas = Raster::read(&path).unwrap();
        canvas
            .draw(r, "項目", &Value::Null, &mut glyphs, false, false)
            .unwrap();
        assert_eq!(
            difference(&canvas.image, &source.image, Some(a)),
            0,
            "{name}: outside source"
        );
        let tmp = tempfile::NamedTempFile::new().unwrap();
        fs::write(tmp.path(), canvas.encode().unwrap()).unwrap();
        assert_eq!(
            difference(
                &canvas.image,
                &Raster::read(tmp.path()).unwrap().image,
                None
            ),
            0,
            "{name}: encode"
        );
        if r["exact_local"] == true {
            let mut canvas = Raster::read(&path).unwrap();
            let outside = json!({"bounds":[a[0]-1,a[1],a[2],a[3]],"align":"left"});
            assert!(canvas
                .draw(r, "項目", &outside, &mut glyphs, false, false)
                .is_err());
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: rejected placement must be atomic"
            );
            let mut wrong = r.clone();
            let mut paper = unpack(&wrong["source_background"]).unwrap();
            let original_ink = unpack(&wrong["ink"]).unwrap();
            let i = (0..paper.len())
                .find(|i| original_ink[i / 8] & (128 >> (i % 8)) != 0)
                .unwrap();
            paper[i] = unpack(&wrong["ink_palette"]).unwrap()[0];
            wrong["source_background"] = recognition::packed(&paper).unwrap().into();
            assert!(canvas
                .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, false)
                .is_err());
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: concealed paper"
            );
            let mut wrong = r.clone();
            let color = unpack(&wrong["source_background"]).unwrap()[0];
            wrong["source_ink_rows"] = json!(vec![color; num(&wrong["font_size"]) as usize]);
            assert!(canvas
                .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, false)
                .is_err());
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: modified ink style"
            );
            let mut wrong = r.clone();
            wrong["kind"] = "banner".into();
            assert!(canvas
                .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, true)
                .is_err());
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: banner mutation"
            );
        }
    }
}

#[test]
fn unknown_nearby_word_spacing_is_not_independent_by_default() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let modules = root.join("../../modules");
    let dir = root.join("tests/fixtures/picture-spacing");
    for f in [
        "gap1.png",
        "gap2.png",
        "gap4.png",
        "gap8.png",
        "divider.png",
        "independent-paper.png",
        "tracking1.png",
        "tracking2.png",
    ] {
        let source = Raster::read(&dir.join("input").join(f)).unwrap();
        let found = recognition::recognize(&source, f, &modules).unwrap();
        let texts: Vec<_> = found.iter().map(|r| r["text"].as_str().unwrap()).collect();
        if f.starts_with("tracking") {
            assert_eq!(texts, ["準備完了"], "{f}");
            assert_eq!(
                found[0]["source_tracking"],
                if f == "tracking1.png" { 1 } else { 2 }
            );
            let mut canvas = Raster::read(&dir.join("input").join(f)).unwrap();
            let mut g = misaki(&modules);
            canvas
                .draw(&found[0], "準備完了", &Value::Null, &mut g, false, false)
                .unwrap();
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{f}: source tracking repaint"
            );
        } else if f == "divider.png" || f == "independent-paper.png" {
            assert_eq!(texts, ["準備", "完了"], "{f}");
        } else {
            assert!(
                texts.is_empty() || texts == ["準備完了"] || texts == ["準備 完了"],
                "{f} is not an independent partial field: {texts:?}"
            );
        }
    }
}

#[test]
fn independently_proven_windows_and_neighbour_components() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let modules = root.join("../../modules");
    for category in ["picture-neighbor", "picture-window"] {
        let dir = root.join("tests/fixtures").join(category);
        let specifications: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.join("expectations.json")).unwrap()).unwrap();
        for spec in specifications {
            let name = spec["file"].as_str().unwrap();
            let f = dir.join(name);
            let source = Raster::read(&f).unwrap();
            let rows = recognition::recognize(&source, name, &modules).unwrap();
            let positive =
                name.contains("01-") || category == "picture-neighbor" && name.contains("02-");
            if !positive {
                assert!(rows.is_empty(), "{name}: {rows:?}");
                continue;
            }
            assert_eq!(rows.len(), 1, "{name}: {rows:?}");
            let r = &rows[0];
            assert_eq!(r["text"], spec["word"], "{name}");
            let a = [
                num(&r["x"]),
                num(&r["y"]),
                num(&r["x"]) + num(&r["width"]),
                num(&r["y"]) + num(&r["height"]),
            ];
            let g = Raster::read(&dir.join(spec["background"].as_str().unwrap())).unwrap();
            let mut glyphs = misaki(&modules);
            let mut canvas = Raster::read(&f).unwrap();
            canvas
                .draw(r, "", &Value::Null, &mut glyphs, true, false)
                .unwrap();
            assert_eq!(
                difference(&canvas.image, &g.image, None),
                0,
                "{name}: background"
            );
            let mut canvas = Raster::read(&f).unwrap();
            canvas
                .draw(
                    r,
                    r["text"].as_str().unwrap(),
                    &Value::Null,
                    &mut glyphs,
                    false,
                    false,
                )
                .unwrap();
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: same"
            );
            let mut canvas = Raster::read(&f).unwrap();
            canvas
                .draw(r, "項目", &Value::Null, &mut glyphs, false, false)
                .unwrap();
            assert_eq!(
                difference(&canvas.image, &source.image, Some(a)),
                0,
                "{name}: outside box"
            );
            if r.get("source_window").is_some() {
                let mut wrong = r.clone();
                wrong["source_window"] = json!([0, source.image.width()]);
                let mut untouched = Raster::read(&f).unwrap();
                assert!(untouched
                    .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, false)
                    .is_err());
                assert_eq!(
                    difference(&untouched.image, &source.image, None),
                    0,
                    "{name}: altered evidence"
                );
            }
        }
    }
}

#[test]
fn no_partial_rewrite_of_contiguous_mixed_style_fields() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let modules = root.join("../../modules");
    let dir = root.join("tests/fixtures/picture-mixed-style");
    let cases: Vec<Value> =
        serde_json::from_slice(&fs::read(dir.join("expectations.json")).unwrap()).unwrap();
    for spec in cases {
        let name = spec["file"].as_str().unwrap();
        let f = dir.join(name);
        let original = Raster::read(&f).unwrap();
        let found = recognition::recognize(&original, name, &modules).unwrap();
        let words: Vec<_> = found.iter().map(|r| r["text"].as_str().unwrap()).collect();
        if name.contains("01-")
            || name.contains("02-")
            || name.contains("05-")
            || name.contains("06-")
        {
            assert!(words.is_empty(), "{name}: {words:?}");
            continue;
        }
        if name.contains("03-") {
            assert_eq!(words, ["項目", "選択"], "{name}");
        } else {
            assert_eq!(words, ["項目選択"], "{name}");
        }
        let ground = Raster::read(&dir.join(spec["background"].as_str().unwrap())).unwrap();
        let mut glyphs = misaki(&modules);
        let mut canvas = Raster::read(&f).unwrap();
        for r in &found {
            canvas
                .draw(r, "", &Value::Null, &mut glyphs, true, false)
                .unwrap();
        }
        assert_eq!(
            difference(&canvas.image, &ground.image, None),
            0,
            "{name}: all safe backgrounds"
        );
        let mut canvas = Raster::read(&f).unwrap();
        for r in &found {
            canvas
                .draw(
                    r,
                    r["text"].as_str().unwrap(),
                    &Value::Null,
                    &mut glyphs,
                    false,
                    false,
                )
                .unwrap();
        }
        assert_eq!(
            difference(&canvas.image, &original.image, None),
            0,
            "{name}: exact same paint"
        );
    }
}
