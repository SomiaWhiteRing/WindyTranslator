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
