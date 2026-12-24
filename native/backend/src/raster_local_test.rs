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
            assert!(
                canvas
                    .draw(r, "項目", &outside, &mut glyphs, false, false)
                    .is_err()
            );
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
            assert!(
                canvas
                    .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, false)
                    .is_err()
            );
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: concealed paper"
            );
            let mut wrong = r.clone();
            let color = unpack(&wrong["source_background"]).unwrap()[0];
            wrong["source_ink_rows"] = json!(vec![color; num(&wrong["font_size"]) as usize]);
            assert!(
                canvas
                    .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, false)
                    .is_err()
            );
            assert_eq!(
                difference(&canvas.image, &source.image, None),
                0,
                "{name}: modified ink style"
            );
            let mut wrong = r.clone();
            wrong["kind"] = "banner".into();
            assert!(
                canvas
                    .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, true)
                    .is_err()
            );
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
                assert!(
                    untouched
                        .draw(&wrong, "項目", &Value::Null, &mut glyphs, false, false)
                        .is_err()
                );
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

#[test]
fn complete_periodic_text_and_physical_wall_fixtures() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let modules = root.join("../../modules");
    for group in [
        "picture-periodic",
        "picture-graybars",
        "picture-same-ink-wall",
    ] {
        let dir = root.join("tests/fixtures").join(group);
        let cases: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.join("expectations.json")).unwrap()).unwrap();
        for spec in cases {
            let name = spec["file"].as_str().unwrap();
            let path = dir.join(name);
            let source = Raster::read(&path).unwrap();
            let found = recognition::recognize(&source, name, &modules).unwrap();
            if spec["expected"] == "forbid_partial" {
                assert!(found.is_empty(), "{group}/{name}: {found:?}");
                continue;
            }
            let expected = if let Some(fields) = spec["expected_fields"].as_array() {
                fields
                    .iter()
                    .map(|f| {
                        (
                            f["text"].as_str().unwrap(),
                            serde_json::from_value::<[i32; 4]>(f["box"].clone()).unwrap(),
                        )
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![(
                    spec["word"].as_str().unwrap(),
                    serde_json::from_value::<[i32; 4]>(spec["bbox_xyxy"].clone()).unwrap(),
                )]
            };
            assert_eq!(found.len(), expected.len(), "{group}/{name}: {found:?}");
            let ground = Raster::read(&dir.join(spec["background"].as_str().unwrap())).unwrap();
            let mut clean = Raster::read(&path).unwrap();
            let mut same = Raster::read(&path).unwrap();
            let mut glyphs = misaki(&modules);
            for (r, (word, expected_box)) in found.iter().zip(expected) {
                assert_eq!(r["text"], word, "{group}/{name}");
                let area: [i32; 4] = serde_json::from_value(r["limits"].clone()).unwrap();
                // A shadow may add only the independently verified plain
                // row/column. Known ink is compared via complete replay.
                assert!(
                    area[0] == expected_box[0]
                        && area[1] == expected_box[1]
                        && (expected_box[2]..=expected_box[2] + 1).contains(&area[2])
                        && (expected_box[3]..=expected_box[3] + 1).contains(&area[3]),
                    "{group}/{name}: {area:?} expected {expected_box:?}"
                );
                assert_eq!(r["exact_local"], true, "{group}/{name}");
                if group == "picture-periodic" {
                    assert_eq!(r["source_period"]["period"], spec["period"], "{name}");
                }
                clean
                    .draw(r, "", &Value::Null, &mut glyphs, true, false)
                    .unwrap();
                same.draw(r, word, &Value::Null, &mut glyphs, false, false)
                    .unwrap();
                let mut changed = Raster::read(&path).unwrap();
                changed
                    .draw(r, "項目", &Value::Null, &mut glyphs, false, false)
                    .unwrap();
                assert_eq!(
                    difference(&changed.image, &source.image, Some(area)),
                    0,
                    "{group}/{name}: outside"
                );
                let f = tempfile::NamedTempFile::new().unwrap();
                fs::write(f.path(), changed.encode().unwrap()).unwrap();
                let reopened = Raster::read(f.path()).unwrap();
                assert_eq!(
                    difference(&changed.image, &reopened.image, None),
                    0,
                    "{group}/{name}: encode"
                );
            }
            assert_eq!(
                difference(&clean.image, &ground.image, None),
                0,
                "{group}/{name}: exact clean"
            );
            assert_eq!(
                difference(&same.image, &source.image, None),
                0,
                "{group}/{name}: exact source redraw"
            );
        }
    }
}

#[cfg(test)]
mod c_period_specific_writer_guards {
    use super::*;
    use crate::recognition;
    use serde_json::{Value, json};
    use std::{fs, path::PathBuf};
    fn result(a: &Raster, orig: &RgbaImage, r: Result<()>) -> Value {
        json!({"accepted":r.is_ok(),"error":r.err().map(|e|e.to_string()),"pixels_or_dimensions_changed":a.image!=*orig})
    }
    #[test]
    fn c_period_specific_writer_guards() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let d = root.join("tests/fixtures/picture-periodic");
        let m = root.join("../../modules");
        let files: Vec<Value> =
            serde_json::from_slice(&fs::read(d.join("expectations.json")).unwrap()).unwrap();
        let mut report = vec![];
        for f in files {
            let path = d.join(f["file"].as_str().unwrap());
            let img = Raster::read(&path).unwrap();
            let orig = img.image.clone();
            for q in recognition::recognize(&img, "input", &m).unwrap() {
                if q["exact_local"] != true || q.get("source_period").is_none() {
                    continue;
                }
                let [x, y, w, h] = ["x", "y", "width", "height"].map(|k| num(&q[k]));
                let p = q["source_period"]["period"].as_u64().unwrap() as usize;
                let mut g = Glyphs {
                    player: PathBuf::new(),
                    game: PathBuf::new(),
                    encoding: "932".into(),
                    lang: "ja".into(),
                    stream: None,
                    items: HashMap::new(),
                };
                let mut tests = json!({});
                // A rotated profile is the same periodic texture with incorrect ORIGINAL absolute x phase.
                let mut a = Raster::read(&path).unwrap();
                let mut b = q.clone();
                let mut paper = unpack(&b["source_background"]).unwrap();
                for row in paper.chunks_exact_mut(w as usize) {
                    let first: Vec<u8> = row[..p].to_vec();
                    for (i, v) in row.iter_mut().enumerate() {
                        *v = first[(i + 1) % p];
                    }
                }
                b["source_background"] = recognition::packed(&paper).unwrap().into();
                let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                tests["phase_rotated"] = result(&a, &orig, r);
                let mut a = Raster::read(&path).unwrap();
                let mut b = q.clone();
                b["source_period"]["period"] = (if p == 2 { 4 } else { 2 }).into();
                let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                tests["wrong_minimal_period"] = result(&a, &orig, r);
                // Make the source domain exclude all externally observed source cycles.
                let mut a = Raster::read(&path).unwrap();
                let mut b = q.clone();
                b["source_period"]["domain"] = json!([x, x + w]);
                let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                tests["no_independent_exterior"] = result(&a, &orig, r);
                let mut a = Raster::read(&path).unwrap();
                let mut b = q.clone();
                b.as_object_mut().unwrap().remove("source_period");
                let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                tests["force_flat_background"] = result(&a, &orig, r);
                // Change a raw exterior witness, not the actual text or hidden metadata.
                let mut a = Raster::read(&path).unwrap();
                if x > 0 {
                    let evidence = q["source_period"]["evidence"].as_str().unwrap();
                    let xx = if evidence == "bilateral" {
                        x - 1
                    } else {
                        q["source_period"]["domain"][0].as_i64().unwrap() as i32
                    };
                    let yy = y + (h - 1) / 2;
                    if a.direct_color() {
                        a.image
                            .put_pixel(xx as u32, yy as u32, image::Rgba([250, 17, 149, 255]));
                    } else {
                        let at = a.indices[yy as usize * a.image.width() as usize + xx as usize];
                        let replacement = (0..a.palette.len())
                            .find(|&ix| {
                                a.palette[ix][3] == 255 && a.palette[ix] != a.palette[at as usize]
                            })
                            .unwrap() as u8;
                        a.paint(xx, yy, replacement).unwrap();
                    }
                    let stale = a.image.clone();
                    let r = a.draw(&q, "", &Value::Null, &mut g, true, false);
                    tests["external_source_witness_pixel_changed"] = result(&a, &stale, r);
                }
                // Alter a covered source background entry to another existing phase
                // with no visible source-pixel change; the row phase itself must veto it.
                let mut a = Raster::read(&path).unwrap();
                let mut b = q.clone();
                let mut paper = unpack(&b["source_background"]).unwrap();
                let mask = unpack(&b["ink"]).unwrap();
                if let Some((j, replacement)) = (0..paper.len()).find_map(|j| {
                    if mask[j / 8] & (128 >> (j % 8)) == 0 {
                        return None;
                    }
                    let off = (j / (w as usize)) * (w as usize);
                    let r = (0..p).map(|i| paper[off + i]).find(|&u| u != paper[j])?;
                    Some((j, r))
                }) {
                    paper[j] = replacement;
                    b["source_background"] = recognition::packed(&paper).unwrap().into();
                    let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                    tests["hidden_single_phase_changed"] = result(&a, &orig, r);
                }
                if img.direct_color() {
                    let (_, exact) = img.local_colors([x, y, x + w, y + h]).unwrap();
                    let colors: Vec<u32> =
                        serde_json::from_value(q["local_colors"].clone()).unwrap();
                    if colors.len() > exact.len() {
                        let extra = exact.len();
                        for (name, palette) in [
                            ("added_hidden_phase_wrong_color", {
                                let mut v = colors.clone();
                                v[extra] = u32::from_le_bytes([250, 17, 149, 255]);
                                v
                            }),
                            ("added_unused_opaque_color", {
                                let mut v = colors.clone();
                                v.push(u32::from_le_bytes([247, 13, 121, 255]));
                                v
                            }),
                            ("added_hidden_phase_duplicate", {
                                let mut v = colors.clone();
                                v[extra] = v[0];
                                v
                            }),
                            ("added_hidden_phase_transparent", {
                                let mut v = colors.clone();
                                v[extra] &= 0x00ff_ffff;
                                v
                            }),
                            ("original_visible_palette_prefix_reordered", {
                                let mut v = colors.clone();
                                v.swap(0, 1);
                                v
                            }),
                        ] {
                            let mut a = Raster::read(&path).unwrap();
                            let mut b = q.clone();
                            b["local_colors"] = json!(palette);
                            let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                            tests[name] = result(&a, &orig, r);
                        }
                        if colors.len() > extra + 1 {
                            let mut a = Raster::read(&path).unwrap();
                            let mut b = q.clone();
                            let mut v = colors.clone();
                            v.swap(extra, extra + 1);
                            b["local_colors"] = json!(v);
                            let mut paper = unpack(&b["source_background"]).unwrap();
                            // Retain the same colour per pixel but reorder two hidden indices: canonical order must reject.
                            for p in &mut paper {
                                if *p as usize == extra {
                                    *p = (extra + 1) as u8
                                } else if *p as usize == extra + 1 {
                                    *p = extra as u8
                                }
                            }
                            b["source_background"] = recognition::packed(&paper).unwrap().into();
                            let r = a.draw(&b, "", &Value::Null, &mut g, true, false);
                            tests["hidden_added_order_changed_same_colors"] = result(&a, &orig, r);
                        }
                    }
                }
                for (name, result) in tests.as_object().unwrap() {
                    assert_eq!(result["accepted"], false, "{name} {}: {result}", f["file"]);
                    assert_eq!(
                        result["pixels_or_dimensions_changed"], false,
                        "{name} {}: {result}",
                        f["file"]
                    );
                }
                report.push(tests);
            }
        }
        assert_eq!(report.len(), 13);
        assert_eq!(
            report
                .iter()
                .map(|v| v.as_object().unwrap().len())
                .sum::<usize>(),
            84
        );
    }
}
