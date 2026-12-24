//! Constructed original bitmap with genuinely invisible native-index ink.
//! The natural scanner, persisted evidence, original-format encoder and
//! target painter must preserve every other physical cell.
use super::{
    glyph::GlyphCatalog,
    grid, pipeline,
    render::{self, FieldRecord, TargetGlyph, TargetGlyphs},
    roles::{Resource, RuntimeBanks},
    source::SourceRaster,
    types::*,
};
use std::{collections::HashSet, path::PathBuf};

struct Target<'a>(&'a GlyphCatalog);
impl TargetGlyphs for Target<'_> {
    fn measure(&mut self, size: u8, c: char) -> anyhow::Result<TargetGlyph> {
        let glyph = self
            .0
            .cells
            .iter()
            .find(|g| g.face == 0 && g.height == usize::from(size) && g.ch == c)
            .ok_or_else(|| anyhow::anyhow!("fixture glyph missing"))?;
        Ok(TargetGlyph {
            advance: glyph.columns.len() as i32,
            dots: glyph
                .columns
                .iter()
                .enumerate()
                .flat_map(|(x, &bits)| {
                    (0..size)
                        .filter(move |&y| bits & (1 << y) != 0)
                        .map(move |y| (x as i32, i32::from(y)))
                })
                .collect(),
        })
    }
}
fn scene(cat: &GlyphCatalog, mixed: bool) -> (SourceRaster, Vec<u8>) {
    let (w, h) = (48, 28);
    let colors = [
        [243, 231, 178],
        [255, 255, 255],
        [105, 105, 105],
        [21, 57, 104],
        [180, 147, 29],
        [226, 84, 52],
    ];
    let mut paper = vec![0; w * h];
    for x in [4, 13, 22, 31, 40] {
        for y in 4..23 {
            paper[y * w + x] = 4;
        }
    }
    for y in [4, 13, 22] {
        for x in 4..41 {
            paper[y * w + x] = 4;
        }
    }
    let mut input = paper.clone();
    for (row, text) in ["腕雲腕認", "選択項目"].into_iter().enumerate() {
        for (col, ch) in text.chars().enumerate() {
            let (left, top) = (5 + 9 * col, 5 + 9 * row);
            let bg = if row == 0 && col == 2 { 1 } else { 3 };
            let g = Target(cat).measure(8, ch).unwrap();
            let dots: HashSet<_> = g.dots.iter().copied().collect();
            for y in 0..8 {
                for x in 0..8 {
                    let i = (top + y) * w + left + x;
                    paper[i] = bg;
                    input[i] = if dots.contains(&(x as i32, y as i32)) {
                        if mixed && row == 0 && (col == 0 || col == 2) && x <= 1 {
                            5
                        } else {
                            1
                        }
                    } else if dots.contains(&(x as i32 - 1, y as i32 - 1)) {
                        2
                    } else {
                        bg
                    };
                }
            }
            assert!(g.dots.iter().all(|&(x, y)| x < 7 && y < 7));
        }
    }
    let mut bytes = vec![];
    {
        let mut e = png::Encoder::new(&mut bytes, w as u32, h as u32);
        e.set_color(png::ColorType::Indexed);
        e.set_depth(png::BitDepth::Eight);
        e.set_palette(colors.as_flattened().to_vec());
        e.write_header().unwrap().write_image_data(&input).unwrap();
    }
    (SourceRaster::from_bytes(bytes).unwrap(), paper)
}
#[test]
fn actual_hidden_grid_export_and_writeback_are_independent_of_donor_cells() {
    let modules = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let cat = GlyphCatalog::build(&modules).unwrap();
    for mixed in [false, true] {
        let (source, paper) = scene(&cat, mixed);
        let identity = source.identity("Picture/generated.png");
        let frame = FrameSpec {
            rect: Rect::new(0, 0, source.width, source.height),
            grid: None,
            number: None,
        };
        let resource = Resource {
            name: identity.relative_path.clone(),
            actual_name: identity.relative_path.clone(),
            path: PathBuf::new(),
            aliases: vec![],
        };
        let plan = AssetPlan {
            identity,
            frames: vec![frame],
            roles: vec![],
        };
        let tables = SystemTables::default();
        let result = pipeline::scan_source(
            &resource,
            &source,
            &plan,
            &cat,
            &tables,
            &RuntimeBanks::default(),
        )
        .unwrap();
        let row = result
            .rows
            .iter()
            .find(|r| r["x"] == 23 && r["y"] == 5)
            .unwrap_or_else(|| {
                panic!(
                    "target missing, rows {:?}, pending {:?}",
                    result
                        .rows
                        .iter()
                        .map(|r| (&r["text"], &r["x"], &r["y"]))
                        .collect::<Vec<_>>(),
                    result.candidates
                )
            });
        assert_eq!(row["text"], "腕");
        let record: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
        let view = source.view(frame.rect, false).unwrap();
        let line = &record.lines[0];
        let witness = line.grid.as_ref().unwrap();
        grid::verify_with_catalog_roles(&view, witness, &line.ink, &cat, &[]).unwrap();
        assert_eq!(line.ink.count(), if mixed { 28 } else { 18 });
        let target_rect = Rect::new(23, 5, 31, 13);
        let original = source.indices.as_ref().unwrap();
        for (text, clear) in [("腕", false), ("雲", false), ("", true)] {
            let edits = render::paint(&view, &record, text, &mut Target(&cat), &tables, &[], clear)
                .unwrap();
            let output = SourceRaster::from_bytes(source.encode_patch(&edits).unwrap()).unwrap();
            let got = output.indices.as_ref().unwrap();
            let dot: HashSet<_> = if clear {
                HashSet::new()
            } else {
                Target(&cat)
                    .measure(8, text.chars().next().unwrap())
                    .unwrap()
                    .dots
                    .into_iter()
                    .collect()
            };
            for y in 0..source.height {
                for x in 0..source.width {
                    let i = y * source.width + x;
                    let want = if target_rect.contains(x, y) {
                        let (dx, dy) = ((x - 23) as i32, (y - 5) as i32);
                        if dot.contains(&(dx, dy)) && mixed && dx <= 1 {
                            5
                        } else if !dot.contains(&(dx, dy)) && dot.contains(&(dx - 1, dy - 1)) {
                            2
                        } else {
                            paper[i]
                        }
                    } else {
                        original[i]
                    };
                    assert_eq!(got[i], want, "{text} at {x},{y}");
                }
            }
        }
        let mut bogus = record.clone();
        bogus.lines[0].grid.as_mut().unwrap().shade = witness.target_paper;
        assert!(
            render::paint(&view, &bogus, "雲", &mut Target(&cat), &tables, &[], false).is_err()
        );
        let protected = RoleEvidence {
            kind: RoleKind::RuntimeGlyphBank,
            rect: Some(witness.donor),
            mask: None,
            detail: "fixture true donor protection".into(),
        };
        assert!(
            grid::verify_with_catalog_roles(&view, witness, &line.ink, &cat, &[protected]).is_err()
        );
    }
}

#[test]
fn transparent_stored_paper_is_proved_without_guessing_the_scene_or_palette_alias() {
    let modules = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let cat = GlyphCatalog::build(&modules).unwrap();
    let (w, h) = (56, 24);
    let mut original_paper = vec![3u8; w * h];
    // An independent nontext object outside the text field, with a distinct
    // opaque native index. It must survive both erase and redraw.
    for y in 5..13 {
        for x in 44..49 {
            original_paper[y * w + x] = 0;
        }
    }
    let mut raw = original_paper.clone();
    let mut dots = HashSet::new();
    let mut x = 8;
    for ch in "確認".chars() {
        let g = Target(&cat).measure(8, ch).unwrap();
        for (dx, dy) in g.dots {
            dots.insert((x + dx as usize, 7 + dy as usize));
        }
        x += g.advance as usize;
    }
    for &(x, y) in &dots {
        raw[(y + 1) * w + x + 1] = 2;
    }
    for &(x, y) in &dots {
        raw[y * w + x] = 1;
    }
    let make = |raw: &[u8]| {
        let mut bytes = vec![];
        {
            let colors = vec![
                80, 120, 50, 245, 250, 255, 19, 20, 21, 13, 65, 72, 13, 65, 72, 13, 65, 72,
            ];
            let mut e = png::Encoder::new(&mut bytes, w as u32, h as u32);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Four);
            e.set_palette(colors);
            e.set_trns(vec![255, 255, 255, 0, 0, 127]);
            let packed = raw
                .chunks_exact(2)
                .map(|c| (c[0] << 4) | c[1])
                .collect::<Vec<_>>();
            e.write_header().unwrap().write_image_data(&packed).unwrap();
        }
        SourceRaster::from_bytes(bytes).unwrap()
    };
    let scan = |s: &SourceRaster| {
        let id = s.identity("Picture/constructed.png");
        let frame = FrameSpec {
            rect: Rect::new(0, 0, w, h),
            grid: None,
            number: None,
        };
        let resource = Resource {
            name: id.relative_path.clone(),
            actual_name: id.relative_path.clone(),
            path: PathBuf::new(),
            aliases: vec![],
        };
        let plan = AssetPlan {
            identity: id,
            frames: vec![frame],
            roles: vec![],
        };
        pipeline::scan_source(
            &resource,
            s,
            &plan,
            &cat,
            &SystemTables::default(),
            &RuntimeBanks::default(),
        )
        .unwrap()
    };
    let source = make(&raw);
    let got = scan(&source);
    let row = got
        .rows
        .iter()
        .find(|r| r["text"] == "確認")
        .unwrap_or_else(|| panic!("{:?}", got.candidates));
    let record: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
    assert_eq!(record.lines[0].paper.kind, PaperKind::TransparentSolid);
    let image = source.view(Rect::new(0, 0, w, h), false).unwrap();
    assert!(record.lines[0]
        .paper
        .pixels
        .iter()
        .all(|p| p.rgba == [13, 65, 72, 0] && p.index == Some(3)));
    let edits = render::paint(
        &image,
        &record,
        "",
        &mut Target(&cat),
        &SystemTables::default(),
        &[],
        true,
    )
    .unwrap();
    let erased = SourceRaster::from_bytes(source.encode_patch(&edits).unwrap()).unwrap();
    assert_eq!(erased.indices.unwrap(), original_paper);
    let edits = render::paint(
        &image,
        &record,
        "確認",
        &mut Target(&cat),
        &SystemTables::default(),
        &[],
        false,
    )
    .unwrap();
    let same = SourceRaster::from_bytes(source.encode_patch(&edits).unwrap()).unwrap();
    assert_eq!(same.indices.unwrap(), raw);
    let r = record.lines[0].rect;
    let sample = (r.top..r.bottom)
        .flat_map(|y| (r.left..r.right).map(move |x| (x, y)))
        .find(|&(x, y)| raw[y * w + x] == 3)
        .unwrap();
    for index in [4, 5] {
        let mut bad = raw.clone();
        bad[sample.1 * w + sample.0] = index;
        assert!(!scan(&make(&bad)).rows.iter().any(|r| r["text"] == "確認"));
    }
}
fn effect_audit_points(r: Rect) -> impl Iterator<Item = (usize, usize)> {
    (r.top..r.bottom).flat_map(move |y| (r.left..r.right).map(move |x| (x, y)))
}
#[test]
fn stored_alpha_and_complete_effect_domain_survive_record_exchange() {
    let modules = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let cat = GlyphCatalog::build(&modules).unwrap();
    let (w, h) = (56usize, 24usize);
    let area = Rect::new(0, 0, w, h);
    let mut dots = HashSet::new();
    let mut left = 8;
    for ch in "確認".chars() {
        let g = Target(&cat).measure(8, ch).unwrap();
        for (x, y) in g.dots {
            dots.insert((left + x as usize, 7 + y as usize));
        }
        left += g.advance as usize;
    }
    let rgb = [
        [13, 65, 72],
        [245, 250, 255],
        [19, 20, 21],
        [13, 65, 72],
        [13, 65, 72],
        [13, 65, 72],
        [13, 65, 72],
        [123, 56, 91],
    ];
    for (case, bg, alphas, direct) in [
        (
            "opaque-index-0",
            0,
            [255, 255, 255, 0, 0, 127, 255, 0],
            false,
        ),
        (
            "transparent-index-0",
            0,
            [0, 255, 255, 255, 0, 127, 255, 0],
            false,
        ),
        (
            "transparent-index-3",
            3,
            [255, 255, 255, 0, 0, 127, 255, 0],
            false,
        ),
        (
            "transparent-direct-rgba",
            3,
            [255, 255, 255, 0, 0, 127, 255, 0],
            true,
        ),
    ] {
        let original_paper = vec![bg; w * h];
        let mut paper = original_paper.clone();
        let foreign = if bg == 3 { 0 } else { 3 };
        for y in 5..13 {
            for x in 44..49 {
                paper[y * w + x] = foreign;
            }
        }
        let mut raw = paper.clone();
        for &(x, y) in &dots {
            raw[(y + 1) * w + x + 1] = 2;
        }
        for &(x, y) in &dots {
            raw[y * w + x] = 1;
        }
        let plane = |raw: &[u8]| -> Vec<PixelColor> {
            raw.iter()
                .map(|&i| {
                    let [r, g, b] = rgb[i as usize];
                    PixelColor {
                        rgba: [r, g, b, alphas[i as usize]],
                        index: (!direct).then_some(i),
                    }
                })
                .collect()
        };
        let make = |raw: &[u8]| {
            let mut bytes = vec![];
            {
                let mut e = png::Encoder::new(&mut bytes, w as u32, h as u32);
                if direct {
                    e.set_color(png::ColorType::Rgba);
                    e.set_depth(png::BitDepth::Eight);
                    e.write_header()
                        .unwrap()
                        .write_image_data(
                            &plane(raw).iter().flat_map(|q| q.rgba).collect::<Vec<_>>(),
                        )
                        .unwrap();
                } else {
                    e.set_color(png::ColorType::Indexed);
                    e.set_depth(png::BitDepth::Four);
                    e.set_palette(rgb.concat());
                    e.set_trns(alphas.to_vec());
                    let data = raw
                        .chunks_exact(2)
                        .map(|c| (c[0] << 4) | c[1])
                        .collect::<Vec<_>>();
                    e.write_header().unwrap().write_image_data(&data).unwrap();
                }
            }
            SourceRaster::from_bytes(bytes).unwrap()
        };
        let scan = |s: &SourceRaster| {
            let id = s.identity("Picture/independent.png");
            let res = Resource {
                name: id.relative_path.clone(),
                actual_name: id.relative_path.clone(),
                path: PathBuf::new(),
                aliases: vec![],
            };
            let plan = AssetPlan {
                identity: id,
                frames: vec![FrameSpec {
                    rect: area,
                    grid: None,
                    number: None,
                }],
                roles: vec![],
            };
            pipeline::scan_source(
                &res,
                s,
                &plan,
                &cat,
                &SystemTables::default(),
                &RuntimeBanks::default(),
            )
            .unwrap()
        };
        let source = make(&raw);
        let image = source.view(area, false).unwrap();
        let got = scan(&source);
        let row = got
            .rows
            .iter()
            .find(|r| r["text"] == "確認")
            .unwrap_or_else(|| panic!("case {case}: {:?}", got.candidates));
        let record: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
        let l = &record.lines[0];
        assert_eq!(
            l.paper.kind,
            if alphas[bg as usize] == 0 {
                PaperKind::TransparentSolid
            } else {
                PaperKind::Solid
            }
        );
        assert!(l.paper.pixels.iter().all(|p| *p == plane(&[bg])[0]));
        let paint = |r: &FieldRecord, t: &str, clear: bool| {
            render::paint(
                &image,
                r,
                t,
                &mut Target(&cat),
                &SystemTables::default(),
                &[],
                clear,
            )
        };
        let restore = |edits: &[PixelEdit]| {
            SourceRaster::from_bytes(source.encode_patch(edits).unwrap()).unwrap()
        };
        for (t, clear, want) in [("", true, &paper), ("確認", false, &raw)] {
            let result = restore(&paint(&record, t, clear).unwrap());
            for ((x, y), p) in effect_audit_points(area).zip(plane(want)) {
                assert_eq!(result.pixel(x, y), Some(p), "{case} {x},{y}");
            }
        }
        let sample = effect_audit_points(l.rect)
            .find(|&(x, y)| raw[y * w + x] == bg)
            .unwrap();
        for j in [4, 5, 6, 7, foreign] {
            if plane(&[bg])[0] == plane(&[j])[0] {
                continue;
            }
            let mut bad = raw.clone();
            bad[sample.1 * w + sample.0] = j;
            assert!(
                !scan(&make(&bad)).rows.iter().any(|r| r["text"] == "確認"),
                "{case} partial/alias {j}"
            );
        }
        // Preserve the same source fingerprint and original glyph dots, but omit the
        // real outer source-shadow stripe and reconstruct only the shortened field.
        let primary = l
            .layers
            .iter()
            .find(|p| p.kind == LayerKind::Primary)
            .unwrap();
        let shadow = l
            .layers
            .iter()
            .find(|p| p.kind == LayerKind::Shadow)
            .unwrap();
        let prim_max_x = effect_audit_points(l.rect)
            .filter(|&(x, y)| primary.mask.get(x, y))
            .map(|(x, _)| x)
            .max()
            .unwrap();
        let sha_max_x = effect_audit_points(l.rect)
            .filter(|&(x, y)| shadow.mask.get(x, y))
            .map(|(x, _)| x)
            .max()
            .unwrap();
        let prim_max_y = effect_audit_points(l.rect)
            .filter(|&(x, y)| primary.mask.get(x, y))
            .map(|(_, y)| y)
            .max()
            .unwrap();
        let sha_max_y = effect_audit_points(l.rect)
            .filter(|&(x, y)| shadow.mask.get(x, y))
            .map(|(_, y)| y)
            .max()
            .unwrap();
        assert!(sha_max_x > prim_max_x || sha_max_y > prim_max_y);
        let rect = if sha_max_x > prim_max_x {
            Rect::new(l.rect.left, l.rect.top, sha_max_x, l.rect.bottom)
        } else {
            Rect::new(l.rect.left, l.rect.top, l.rect.right, sha_max_y)
        };
        let crop_mask = |m: &PixelMask| {
            PixelMask::new(
                rect,
                effect_audit_points(rect)
                    .map(|(x, y)| u8::from(m.get(x, y)))
                    .collect(),
            )
            .unwrap()
        };
        let oldrect = l.rect;
        let mut forged = record.clone();
        let f = &mut forged.lines[0];
        f.rect = rect;
        f.ink = crop_mask(&f.ink);
        f.paper.rect = rect;
        f.paper.pixels = effect_audit_points(rect)
            .map(|(x, y)| l.paper.pixels[(y - oldrect.top) * oldrect.width() + x - oldrect.left])
            .collect();
        f.paper.exposed = crop_mask(&l.paper.exposed);
        f.capacity = None;
        for layer in &mut f.layers {
            let map = effect_audit_points(oldrect)
                .filter(|&(x, y)| layer.mask.get(x, y))
                .zip(layer.colors.iter().copied())
                .collect::<std::collections::HashMap<_, _>>();
            layer.mask = crop_mask(&layer.mask);
            layer.colors = effect_audit_points(rect)
                .filter_map(|xy| map.get(&xy).copied())
                .collect();
        }
        forged.rect = rect;
        forged.banner = None;
        forged.continuation.clear();
        let forged: FieldRecord =
            serde_json::from_slice(&serde_json::to_vec(&forged).unwrap()).unwrap();
        let err = paint(&forged, "", true)
            .expect_err("truncated original cast must not erase a partial field");
        assert!(
            err.to_string().contains("原图效果层可能延伸到证据域外"),
            "{case}: {err:#}"
        );
        assert!(paint(&forged, "確認", false).is_err());
        assert!(effect_audit_points(area)
            .zip(plane(&raw))
            .all(|((x, y), p)| source.pixel(x, y) == Some(p)));
    }
}
#[test]
fn actual_grid_short_glyph_rejects_complete_effect_omission_including_horizontal_only_crop() {
    let modules = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let cat = GlyphCatalog::build(&modules).unwrap();
    let (w, h) = (48, 28);
    let palette = [
        243, 231, 178, 255, 255, 255, 105, 105, 105, 21, 57, 104, 180, 147, 29,
    ];
    for target in ['一', '丶', '亅'] {
        let mut paper = vec![0; w * h];
        for x in [4, 13, 22, 31, 40] {
            for y in 4..23 {
                paper[y * w + x] = 4;
            }
        }
        for y in [4, 13, 22] {
            for x in 4..41 {
                paper[y * w + x] = 4;
            }
        }
        let mut raw = paper.clone();
        for (row, text) in [format!("腕{target}雲認"), "選択項目".to_owned()]
            .into_iter()
            .enumerate()
        {
            for (col, ch) in text.chars().enumerate() {
                let (left, top) = (5 + 9 * col, 5 + 9 * row);
                let shape = Target(&cat).measure(8, ch).unwrap();
                let dots: HashSet<_> = shape.dots.iter().copied().collect();
                for y in 0..8 {
                    for x in 0..8 {
                        let k = (top + y) * w + left + x;
                        paper[k] = 3;
                        raw[k] = if dots.contains(&(x as i32, y as i32)) {
                            1
                        } else if dots.contains(&(x as i32 - 1, y as i32 - 1)) {
                            2
                        } else {
                            3
                        };
                    }
                }
                assert!(shape.dots.iter().all(|&(x, y)| x < 7 && y < 7));
            }
        }
        let mut bytes = vec![];
        {
            let mut e = png::Encoder::new(&mut bytes, w as u32, h as u32);
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Eight);
            e.set_palette(palette.to_vec());
            e.write_header().unwrap().write_image_data(&raw).unwrap();
        }
        let source = SourceRaster::from_bytes(bytes).unwrap();
        let area = Rect::new(0, 0, w, h);
        let image = source.view(area, false).unwrap();
        let id = source.identity("Picture/constructed.png");
        let frame = FrameSpec {
            rect: area,
            grid: None,
            number: None,
        };
        let res = Resource {
            name: id.relative_path.clone(),
            actual_name: id.relative_path.clone(),
            path: PathBuf::new(),
            aliases: vec![],
        };
        let plan = AssetPlan {
            identity: id,
            frames: vec![frame],
            roles: vec![],
        };
        let tables = SystemTables::default();
        let out = pipeline::scan_source(
            &res,
            &source,
            &plan,
            &cat,
            &tables,
            &RuntimeBanks::default(),
        )
        .unwrap();
        assert_eq!(out.rows.len(), 8);
        let row = out
            .rows
            .iter()
            .find(|r| r["text"] == target.to_string() && r["x"] == 14 && r["y"] == 5)
            .expect("actual enclosed weak glyph must be naturally confirmed");
        let record: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
        let l = &record.lines[0];
        assert_eq!(record.lines.len(), 1);
        assert!(l.grid.is_none());
        let original = l.rect;
        let primary = l
            .layers
            .iter()
            .find(|p| p.kind == LayerKind::Primary)
            .unwrap();
        let shadow = l
            .layers
            .iter()
            .find(|p| p.kind == LayerKind::Shadow)
            .unwrap();
        let points = effect_audit_points(l.rect)
            .filter(|&(x, y)| primary.mask.get(x, y))
            .collect::<Vec<_>>();
        let tight = Rect::new(
            points.iter().map(|p| p.0).min().unwrap(),
            points.iter().map(|p| p.1).min().unwrap(),
            1 + points.iter().map(|p| p.0).max().unwrap(),
            1 + points.iter().map(|p| p.1).max().unwrap(),
        );
        let mut cuts = vec![(tight, false)];
        if target == '丶' {
            cuts.push((
                Rect::new(tight.left, original.top, tight.right, original.bottom),
                true,
            ));
        }
        let paint = |r: &FieldRecord, t: &str, clear| {
            render::paint(&image, r, t, &mut Target(&cat), &tables, &[], clear)
        };
        let expected = |x: usize, y: usize| {
            if original.contains(x, y) {
                paper[y * w + x]
            } else {
                raw[y * w + x]
            }
        };
        let good = SourceRaster::from_bytes(
            source
                .encode_patch(&paint(&record, "", true).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert!(effect_audit_points(area)
            .all(|(x, y)| good.pixel(x, y).unwrap().index == Some(expected(x, y))));
        let same = SourceRaster::from_bytes(
            source
                .encode_patch(&paint(&record, &target.to_string(), false).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(same.indices.as_ref().unwrap(), &raw);
        for (rect, horizontal_only) in cuts {
            assert!(!effect_audit_points(rect).any(|(x, y)| shadow.mask.get(x, y)));
            let crop_mask = |m: &PixelMask| {
                PixelMask::new(
                    rect,
                    effect_audit_points(rect)
                        .map(|(x, y)| u8::from(m.get(x, y)))
                        .collect(),
                )
                .unwrap()
            };
            let mut forged = record.clone();
            let f = &mut forged.lines[0];
            f.rect = rect;
            f.ink = crop_mask(&f.ink);
            f.paper.rect = rect;
            f.paper.pixels = effect_audit_points(rect)
                .map(|(x, y)| {
                    l.paper.pixels[(y - original.top) * original.width() + x - original.left]
                })
                .collect();
            f.paper.exposed = crop_mask(&l.paper.exposed);
            f.capacity = None;
            f.layers.retain(|p| p.kind != LayerKind::Shadow);
            let p = &mut f.layers[0];
            p.mask = crop_mask(&p.mask);
            forged.rect = rect;
            forged.banner = None;
            forged.continuation.clear();
            let forged: FieldRecord =
                serde_json::from_slice(&serde_json::to_vec(&forged).unwrap()).unwrap();
            let err = paint(&forged, "", true)
                .expect_err("the complete original effect cannot disappear from exchange evidence");
            let why = if horizontal_only {
                "证据域可能遗漏整个原图效果层"
            } else {
                "证据域切去原字格真实名义范围"
            };
            assert!(
                err.to_string().contains(why),
                "{target} {horizontal_only} {err:#}"
            );
            assert!(paint(&forged, &target.to_string(), false).is_err());
            assert_eq!(source.indices.as_ref().unwrap(), &raw);
        }
    }
}
