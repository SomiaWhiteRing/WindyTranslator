//! Independent end-to-end source integration tests: constructed games only.
//! These exercise real bundled font cells and disk image/LCF/frame index input;
//! no synthetic GlyphHit, FieldProposal or AssetPlan is injected.
#[cfg(test)]
mod d_pipeline_source_fixture {
    use crate::picture_migration::{
        glyph::GlyphCatalog,
        pipeline::{self, AssetResult},
        roles::{self, FrameIndex, ProgramRoles, Resource, ResourceCatalog, RuntimeBanks},
        source::SourceRaster,
        types::{RoleKind, SystemTables},
    };
    use serde_json::{json, Value};
    use std::{fs, io::Write, path::Path, sync::OnceLock};

    static BANK: OnceLock<GlyphCatalog> = OnceLock::new();
    fn glyphs() -> &'static GlyphCatalog {
        BANK.get_or_init(|| {
            let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
            assert!(
                modules.join("PictureFonts/misaki-gothic.zip").is_file(),
                "actual bundled bitmap font fixture"
            );
            GlyphCatalog::build(&modules).unwrap()
        })
    }
    fn paint(raw: &mut [u8], width: usize, height: usize, x: usize, y: usize, text: &str) {
        let mut x = x;
        for ch in text.chars() {
            let g = glyphs()
                .cells
                .iter()
                .find(|g| g.face == 0 && g.height == 8 && g.ch == ch)
                .unwrap();
            assert!(x + g.columns.len() <= width && y + 8 <= height);
            for (i, &m) in g.columns.iter().enumerate() {
                for j in 0..8 {
                    if m & (1 << j) != 0 {
                        raw[(y + j) * width + x + i] = 1;
                    }
                }
            }
            x += g.columns.len();
        }
    }
    fn pack(raw: &[u8], width: usize, bits: usize) -> Vec<u8> {
        let stride = (width * bits).div_ceil(8);
        let mut out = vec![0; stride * (raw.len() / width)];
        for (y, row) in raw.chunks_exact(width).enumerate() {
            for (x, &p) in row.iter().enumerate() {
                out[y * stride + x * bits / 8] |= p << (8 - bits - x * bits % 8);
            }
        }
        out
    }
    fn png_indexed(width: usize, height: usize, raw: &[u8], depth: png::BitDepth) -> Vec<u8> {
        let mut out = vec![];
        let mut e = png::Encoder::new(&mut out, width as u32, height as u32);
        e.set_color(png::ColorType::Indexed);
        e.set_depth(depth);
        e.set_palette(vec![250, 250, 250, 24, 24, 24]);
        e.write_header()
            .unwrap()
            .write_image_data(&pack(raw, width, depth as usize))
            .unwrap();
        out
    }
    fn bmp8(width: usize, height: usize, raw: &[u8]) -> Vec<u8> {
        let stride = width.next_multiple_of(4);
        let start = 62;
        let mut out = vec![0u8; start + stride * height];
        out[..2].copy_from_slice(b"BM");
        let n = out.len() as u32;
        out[2..6].copy_from_slice(&n.to_le_bytes());
        out[10..14].copy_from_slice(&(start as u32).to_le_bytes());
        out[14..18].copy_from_slice(&40u32.to_le_bytes());
        out[18..22].copy_from_slice(&(width as i32).to_le_bytes());
        out[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
        out[26..28].copy_from_slice(&1u16.to_le_bytes());
        out[28..30].copy_from_slice(&8u16.to_le_bytes());
        out[34..38].copy_from_slice(&((stride * height) as u32).to_le_bytes());
        out[46..50].copy_from_slice(&2u32.to_le_bytes());
        out[54..58].copy_from_slice(&[250, 250, 250, 0]);
        out[58..62].copy_from_slice(&[24, 24, 24, 0]);
        for (y, row) in raw.chunks_exact(width).enumerate() {
            out[start + y * stride..start + y * stride + width].copy_from_slice(row);
        }
        out
    }
    fn xyz(width: usize, height: usize, raw: &[u8]) -> Vec<u8> {
        let mut out = b"XYZ1".to_vec();
        out.extend((width as u16).to_le_bytes());
        out.extend((height as u16).to_le_bytes());
        let mut z = flate2::write::ZlibEncoder::new(&mut out, flate2::Compression::default());
        let mut pal = [0u8; 768];
        pal[..6].copy_from_slice(&[250, 250, 250, 24, 24, 24]);
        z.write_all(&pal).unwrap();
        z.write_all(raw).unwrap();
        z.finish().unwrap();
        out
    }
    fn rgba_high_frame(width: usize, height: usize, raw: &[u8]) -> Vec<u8> {
        let mut colors: Vec<_> = raw
            .iter()
            .map(|p| {
                if *p == 0 {
                    [250, 250, 250, 255]
                } else {
                    [24, 24, 24, 255]
                }
            })
            .collect();
        // Entire first physical frame has unrelated truecolour/alpha.
        // Second frame remains genuine two-colour source.
        for y in 0..height {
            for x in 0..width / 2 {
                colors[y * width + x] = [
                    (x % 255) as u8,
                    (y % 255) as u8,
                    ((x * y) % 255) as u8,
                    ((x + y) % 255) as u8,
                ];
            }
        }
        let mut out = vec![];
        let mut e = png::Encoder::new(&mut out, width as u32, height as u32);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()
            .unwrap()
            .write_image_data(colors.as_flattened())
            .unwrap();
        out
    }
    fn frame_file(game: &Path, json: &Value) -> FrameIndex {
        // Exactly the disk shape produced by RPGRewriter -pictureframes.
        // The Linux test verifies the receiving entry, not the Windows
        // executable's invocation. The LCF role below is real binary source.
        let file = game.join("frames.json");
        fs::write(&file, serde_json::to_vec(json).unwrap()).unwrap();
        FrameIndex::parse(&fs::read(file).unwrap()).unwrap()
    }
    fn scan(
        game: &Path,
        name: &str,
        index: &FrameIndex,
    ) -> (roles::ResourceCatalog, RuntimeBanks, Resource, AssetResult) {
        let catalog = ResourceCatalog::discover(game, &Value::Null).unwrap();
        let program = ProgramRoles::from_game(game, "932");
        let banks = RuntimeBanks::prove(&catalog, &program, |r| SourceRaster::read(&r.path));
        let resource = catalog
            .files
            .iter()
            .find(|r| r.name == name)
            .unwrap()
            .clone();
        let source = SourceRaster::read(&resource.path).unwrap();
        let plan = roles::plan_asset(&resource, &source, index, &program, &banks);
        let tables = SystemTables::default();
        let got =
            pipeline::scan_source(&resource, &source, &plan, glyphs(), &tables, &banks).unwrap();
        (catalog, banks, resource, got)
    }
    fn texts(a: &AssetResult) -> Vec<&str> {
        a.rows.iter().map(|r| r["text"].as_str().unwrap()).collect()
    }
    fn check_frame(row: &Value, number: u64, left: u64, right: u64) {
        assert_eq!(row["frame"], number);
        assert_eq!(row["recognition_schema"], pipeline::SCHEMA);
        let x = row["x"].as_u64().unwrap();
        let width = row["width"].as_u64().unwrap();
        assert!(
            x >= left && x + width <= right,
            "absolute physical frame: {row:?}"
        );
        assert!(row["evidence"].is_object());
    }

    #[test]
    fn actual_image_formats_and_event_frame_index_naturally_scan_only_referenced_frame() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path();
        fs::create_dir_all(game.join("Picture")).unwrap();
        let (w, h) = (144usize, 32usize);
        let mut raw = vec![0; w * h];
        paint(&mut raw, w, h, 8, 10, "通常攻撃");
        paint(&mut raw, w, h, 80, 10, "項目選択");
        let formats = [
            ("p1.png", png_indexed(w, h, &raw, png::BitDepth::One)),
            ("p2.png", png_indexed(w, h, &raw, png::BitDepth::Two)),
            ("p4.png", png_indexed(w, h, &raw, png::BitDepth::Four)),
            ("p8.png", png_indexed(w, h, &raw, png::BitDepth::Eight)),
            ("native.bmp", bmp8(w, h, &raw)),
            ("native.xyz", xyz(w, h, &raw)),
            ("high.png", rgba_high_frame(w, h, &raw)),
        ];
        for (name, bytes) in &formats {
            fs::write(game.join("Picture").join(name), bytes).unwrap();
        }
        let refs: serde_json::Map<String, Value> = formats
            .iter()
            .map(|(name, _)| ((*name).into(), json!([{"Item1":2,"Item2":1,"Item3":2}])))
            .collect();
        let index = frame_file(game, &Value::Object(refs));
        for (name, _) in &formats {
            let (_, _, _, got) = scan(game, name, &index);
            println!(
                "{name}: {} {:?}; pending {}",
                got.rows.len(),
                texts(&got),
                got.candidates.len()
            );
            assert_eq!(
                texts(&got),
                vec!["項目選択"],
                "{name}: {:?}",
                got.candidates
            );
            check_frame(&got.rows[0], 2, 72, 144);
            assert_eq!(got.rows[0]["grid"], json!([2, 1]));
        }
        let both = frame_file(game, &json!({"p4":[{"Item1":2,"Item2":1,"Item3":0}]}));
        let (_, _, _, got) = scan(game, "p4.png", &both);
        assert_eq!(
            texts(&got),
            vec!["通常攻撃", "項目選択"],
            "{:?}",
            got.candidates
        );
        check_frame(&got.rows[0], 1, 0, 72);
        check_frame(&got.rows[1], 2, 72, 144);
        let conflict = frame_file(
            game,
            &json!({"p4":[{"Item1":2,"Item2":1,"Item3":2},{"Item1":1,"Item2":2,"Item3":1}]}),
        );
        let (_, _, _, got) = scan(game, "p4.png", &conflict);
        assert!(got.rows.is_empty());
        assert!(got.candidates[0]["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "UnsupportedFrame"));
    }

    #[test]
    fn actual_numeric_sprite_frames_keep_independent_text_frame() {
        let digits = [
            ["111", "101", "101", "101", "111"],
            ["010", "110", "010", "010", "111"],
            ["111", "001", "111", "100", "111"],
            ["111", "001", "111", "001", "111"],
            ["101", "101", "111", "001", "001"],
            ["111", "100", "111", "001", "111"],
            ["111", "100", "111", "101", "111"],
            ["111", "001", "010", "010", "010"],
            ["111", "101", "111", "101", "111"],
            ["111", "101", "111", "001", "111"],
        ];
        let d = tempfile::tempdir().unwrap();
        let game = d.path();
        fs::create_dir_all(game.join("Picture")).unwrap();
        let (w, h, fw, fh, cols) = (480usize, 80usize, 48usize, 16usize, 10usize);
        let mut raw = vec![0; w * h];
        for i in 0..40 {
            let ox = i % cols * fw + 3;
            let oy = i / cols * fh + 3;
            for (k, num) in i.to_string().bytes().enumerate() {
                for (y, line) in digits[(num - b'0') as usize].iter().enumerate() {
                    for (x, p) in line.bytes().enumerate() {
                        if p == b'1' {
                            raw[(oy + y) * w + ox + k * 4 + x] = 1;
                        }
                    }
                }
            }
        }
        paint(&mut raw, w, h, 6, 4 * fh + 4, "項目選択");
        fs::write(
            game.join("Picture/numbers.png"),
            png_indexed(w, h, &raw, png::BitDepth::Four),
        )
        .unwrap();
        let index = frame_file(game, &json!({"numbers":[{"Item1":10,"Item2":5,"Item3":0}]}));
        let (catalog, banks, r, got) = scan(game, "numbers.png", &index);
        let src = SourceRaster::read(&r.path).unwrap();
        let program = ProgramRoles::from_game(game, "932");
        let plan = roles::plan_asset(&r, &src, &index, &program, &banks);
        assert_eq!(
            plan.roles
                .iter()
                .filter(|v| v.kind == RoleKind::RuntimeNumberBank)
                .count(),
            40
        );
        assert_eq!(catalog.files.len(), 1);
        assert_eq!(plan.frames.len(), 10);
        assert_eq!(texts(&got), vec!["項目選択"], "{:?}", got.candidates);
        check_frame(&got.rows[0], 41, 0, 48);
        assert_eq!(got.rows[0]["grid"], json!([10, 5]));
    }

    fn ber(mut v: u32) -> Vec<u8> {
        let mut a = vec![(v & 127) as u8];
        v >>= 7;
        while v > 0 {
            a.push(((v & 127) as u8) | 128);
            v >>= 7;
        }
        a.reverse();
        a
    }
    fn blob(out: &mut Vec<u8>, v: &[u8]) {
        out.extend(ber(v.len() as u32));
        out.extend(v);
    }
    fn chunk(out: &mut Vec<u8>, tag: u32, v: &[u8]) {
        out.extend(ber(tag));
        blob(out, v);
    }
    fn runtime_ldb() -> Vec<u8> {
        let mut bank = ber(4);
        for ev in 1..=4 {
            bank.extend(ber(ev));
            let mut script = vec![];
            for i in 0..48 {
                script.extend(ber(11110));
                script.push(0);
                blob(&mut script, format!("runtime{i}").as_bytes());
                script.extend(ber(14));
                let mut p = [0u32; 14];
                p[0] = ev;
                p[1] = 1;
                p[5] = 100;
                for n in p {
                    script.extend(ber(n));
                }
            }
            script.extend([0, 0, 0, 0]);
            chunk(&mut bank, 0x01, b"Generated runtime fixture");
            chunk(&mut bank, 0x15, &ber(script.len() as u32));
            chunk(&mut bank, 0x16, &script);
            bank.push(0);
        }
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        db
    }
    #[test]
    fn event_runtime_bitmap_role_is_real_and_unreferenced_normal_text_still_scans() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path();
        fs::create_dir_all(game.join("Picture")).unwrap();
        fs::write(game.join("RPG_RT.ldb"), runtime_ldb()).unwrap();
        for i in 0..48 {
            let mut raw = vec![0; 12 * 12];
            paint(&mut raw, 12, 12, 2, 2, "腕");
            fs::write(
                game.join(format!("Picture/runtime{i}.png")),
                png_indexed(12, 12, &raw, png::BitDepth::Eight),
            )
            .unwrap();
        }
        let mut ordinary = vec![0; 72 * 28];
        paint(&mut ordinary, 72, 28, 8, 8, "項目選択");
        fs::write(
            game.join("Picture/ordinary.png"),
            png_indexed(72, 28, &ordinary, png::BitDepth::Eight),
        )
        .unwrap();
        let index = frame_file(game, &json!({}));
        let (_, banks, _, runtime) = scan(game, "runtime0.png", &index);
        assert_eq!(banks.names.len(), 48);
        assert!(runtime.rows.is_empty());
        assert!(runtime.candidates[0]["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["kind"] == "RuntimeGlyphBank"));
        let (_, _, _, button) = scan(game, "ordinary.png", &index);
        assert_eq!(texts(&button), vec!["項目選択"], "{:?}", button.candidates);
        assert!(button.rows[0].get("frame").is_none());
    }

    /// Verifies the bundled application's actual Rewriter command, not a
    /// fixture-made index. Explicit Windows CI smoke (not executed on Linux).
    /// Enable with: cargo test --lib actual_windows_rewriter_frame_idx -- --ignored --nocapture
    #[cfg(windows)]
    #[test]
    #[ignore = "requires bundled Windows Rewriter; run explicitly on Windows CI"]
    fn actual_windows_rewriter_frame_idx() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path();
        fs::create_dir_all(game.join("Picture")).unwrap();
        let (w, h) = (144usize, 32usize);
        let mut raw = vec![0; w * h];
        paint(&mut raw, w, h, 8, 10, "通常攻撃");
        paint(&mut raw, w, h, 80, 10, "項目選択");
        fs::write(
            game.join("Picture/framesheet.png"),
            png_indexed(w, h, &raw, png::BitDepth::Eight),
        )
        .unwrap();
        fs::write(
            game.join("RPG_RT.ini"),
            b"[RPG_RT]\r\nGameTitle=Generated frame fixture\r\n",
        )
        .unwrap();
        let mut lmt = vec![];
        blob(&mut lmt, b"LcfMapTree");
        // No maps: map count, tree list count, last opened, end marker.
        lmt.extend([0, 0, 0, 0]);
        fs::write(game.join("RPG_RT.lmt"), lmt).unwrap();
        let mut script = vec![];
        script.extend(ber(11110));
        script.push(0);
        blob(&mut script, b"framesheet");
        script.extend(ber(30));
        // Show Picture extended 2003 spritesheet: columns 22, rows 23,
        // static/animate 24, frame or speed 25, from public Command.cs.
        let mut p = [0u32; 30];
        p[0] = 1;
        p[2] = 160;
        p[3] = 120;
        p[5] = 100;
        p[8] = 100;
        p[9] = 100;
        p[10] = 100;
        p[11] = 100;
        p[22] = 2;
        p[23] = 1;
        p[24] = 0;
        p[25] = 1;
        for n in p {
            script.extend(ber(n));
        }
        script.extend([0, 0, 0, 0]);
        let mut bank = ber(1);
        bank.extend(ber(1));
        chunk(&mut bank, 0x01, b"Generated frame fixture");
        chunk(&mut bank, 0x15, &ber(script.len() as u32));
        chunk(&mut bank, 0x16, &script);
        bank.push(0);
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        fs::write(game.join("RPG_RT.ldb"), db).unwrap();
        let exe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules/RPGRewriter/RPGRewriter.exe");
        assert!(exe.is_file(), "bundled actual RPGRewriter required");
        let index_path = game.join("actual-frames.json");
        crate::engine::run_rewriter(
            &exe,
            game,
            &[
                "-export",
                "-pictureframes",
                index_path.to_str().unwrap(),
                "-readcode",
                "932",
                "-filereadcode",
                "932",
                "-miscreadcode",
                "932",
            ],
            false,
        )
        .unwrap();
        let data = fs::read(&index_path).expect("actual Rewriter must produce frame-index file");
        let index = FrameIndex::parse(&data).unwrap();
        let catalog = ResourceCatalog::discover(game, &Value::Null).unwrap();
        let resource = catalog
            .files
            .iter()
            .find(|r| r.name == "framesheet.png")
            .unwrap();
        let uses = index.for_resource(resource);
        assert_eq!(
            uses.len(),
            1,
            "actual index payload {}",
            String::from_utf8_lossy(&data)
        );
        assert_eq!((uses[0].columns, uses[0].rows), (2, 1));
        assert!(
            (1..=2).contains(&uses[0].number),
            "explicit nonanimated frame must resolve to one physical slot"
        );
        let (_, _, _, got) = scan(game, "framesheet.png", &index);
        let number = uses[0].number as u64;
        let want = if number == 1 {
            "通常攻撃"
        } else {
            "項目選択"
        };
        assert_eq!(texts(&got), vec![want], "{:?}", got.candidates);
        check_frame(&got.rows[0], number, (number - 1) * 72, number * 72);
    }

    /// CP932 has two byte encodings of U+9ED1 (NEC-selected IBM and IBM
    /// extension). Test actual Windows RPGRewriter, not a guessed replacement
    /// for an unresolvable frame reference. This name shares the CI filter with
    /// the ordinary actual frame-index smoke above.
    #[cfg(windows)]
    #[test]
    #[ignore = "requires actual bundled Windows Rewriter; run explicitly on Windows CI"]
    fn actual_windows_rewriter_frame_idx_cp932_vendor() {
        let d = tempfile::tempdir().unwrap();
        let game = d.path();
        fs::create_dir_all(game.join("Picture")).unwrap();
        let fixtures: [(&[u8], &str); 4] = [
            (b"a_\xee\xec_end", "a_黑_end"),
            (b"b_\xfc\x4b_end", "b_黑_end"),
            // 0x5C here is a Shift-JIS trail byte, not a path separator.
            (b"c_\x83\x5c_end", "c_ソ_end"),
            (b"d_\x81\x40_end", "d_　_end"),
        ];
        let nominal = png_indexed(16, 8, &vec![0; 16 * 8], png::BitDepth::Eight);
        for (_, expected) in fixtures {
            fs::write(
                game.join("Picture").join(format!("{expected}.png")),
                &nominal,
            )
            .unwrap();
        }
        fs::write(
            game.join("RPG_RT.ini"),
            b"[RPG_RT]\r\nGameTitle=CP932 frame fixture\r\n",
        )
        .unwrap();
        let mut lmt = vec![];
        blob(&mut lmt, b"LcfMapTree");
        lmt.extend([0, 0, 0, 0]);
        fs::write(game.join("RPG_RT.lmt"), lmt).unwrap();
        let mut script = vec![];
        for (i, (bytes, _)) in fixtures.iter().enumerate() {
            script.extend(ber(11110));
            script.push(0);
            blob(&mut script, bytes);
            script.extend(ber(30));
            let mut p = [0u32; 30];
            p[0] = (i + 1) as u32;
            p[2] = 160;
            p[3] = 120;
            p[5] = 100;
            p[8..12].fill(100);
            p[22..26].copy_from_slice(&[2, 1, 0, 1]);
            for n in p {
                script.extend(ber(n));
            }
        }
        script.extend([0, 0, 0, 0]);
        let mut bank = ber(1);
        bank.extend(ber(1));
        chunk(&mut bank, 0x01, b"CP932 vendor frame fixture");
        chunk(&mut bank, 0x15, &ber(script.len() as u32));
        chunk(&mut bank, 0x16, &script);
        bank.push(0);
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        fs::write(game.join("RPG_RT.ldb"), db).unwrap();
        let exe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules/RPGRewriter/RPGRewriter.exe");
        let output = game.join("actual-cp932-frames.json");
        crate::engine::run_rewriter(
            &exe,
            game,
            &[
                "-export",
                "-pictureframes",
                output.to_str().unwrap(),
                "-readcode",
                "932",
                "-filereadcode",
                "932",
                "-miscreadcode",
                "932",
            ],
            false,
        )
        .unwrap();
        let data = fs::read(&output).expect("actual Rewriter must produce CP932 frame index");
        let raw: Value =
            serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))
                .expect("actual CP932 index must be valid JSON");
        // Check the actual tool's decoded spelling, so a '?' replacement or
        // a valid Unicode variant that resolves a different physical asset is
        // a red gate rather than a fuzzy match in Windy.
        assert_eq!(
            raw.as_object().unwrap().len(),
            fixtures.len(),
            "actual CP932 index: {raw}"
        );
        let index = FrameIndex::parse(&data).unwrap();
        let catalog = ResourceCatalog::discover(game, &Value::Null).unwrap();
        assert_eq!(catalog.files.len(), fixtures.len());
        for (_, expected) in fixtures {
            assert_eq!(
                raw[expected],
                json!([{"Item1":2,"Item2":1,"Item3":1}]),
                "actual Windows Rewriter did not preserve {expected:?}; actual index: {raw}"
            );
            let filename = format!("{expected}.png");
            let resource = catalog.files.iter().find(|r| r.name == filename).unwrap();
            let uses = index.for_resource(resource);
            assert_eq!(uses.len(), 1, "exact physical owner {filename:?}");
            assert_eq!((uses[0].columns, uses[0].rows, uses[0].number), (2, 1, 1));
            let source = SourceRaster::read(&resource.path).unwrap();
            let frames = index.frames(resource, &source).unwrap();
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].number, Some(1));
            let grid = frames[0].grid.unwrap();
            assert_eq!((grid.columns, grid.rows), (2, 1));
            assert_eq!(frames[0].rect.xyxy(), [0, 0, 8, 8]);
        }
    }

    #[test]
    fn actual_prepare_disk_preserves_frame_owner_and_rejects_stale_originals() {
        use crate::{
            storage::{Engine, Paths},
            Events,
        };
        use std::sync::{atomic::AtomicBool, mpsc, Arc};
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let game = root.join("game");
        let work = root.join("work");
        fs::create_dir_all(game.join("Picture")).unwrap();
        fs::create_dir_all(&work).unwrap();
        let paths = Paths {
            game: game.clone(),
            work: work.clone(),
            key: "synthetic-project".into(),
            engine: Engine::Rm,
            scripts: game.join("StringScripts"),
            pictures: work.join("PictureText"),
            source: work.join("source.json"),
            output: work.join("output.json"),
        };
        let modules = root.join("Modules");
        fs::create_dir_all(modules.join("PictureFonts")).unwrap();
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../modules/PictureFonts/misaki-gothic.zip"),
            modules.join("PictureFonts/misaki-gothic.zip"),
        )
        .unwrap();
        let (w, h) = (144usize, 32usize);
        let mut raw = vec![0; w * h];
        paint(&mut raw, w, h, 8, 10, "通常攻撃");
        paint(&mut raw, w, h, 80, 10, "項目選択");
        let png = png_indexed(w, h, &raw, png::BitDepth::Four);
        let bmp = bmp8(w, h, &raw);
        fs::write(game.join("Picture/sheet.bmp"), &bmp).unwrap();
        fs::write(game.join("Picture/sheet.png"), &png).unwrap();
        fs::write(game.join("Picture/conflict.png"), &png).unwrap();
        let frame = game.join("frames.json");
        fs::write(
            &frame,
            serde_json::to_vec(&json!({
                "sheet":[{"Item1":2,"Item2":1,"Item3":2}],
                "sheet.png":[{"Item1":2,"Item2":1,"Item3":1}],
                "conflict":[{"Item1":2,"Item2":1,"Item3":2},{"Item1":1,"Item2":2,"Item3":1}]
            }))
            .unwrap(),
        )
        .unwrap();
        let output = work.join("new-layout");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir_all(game.join("StringScripts_Origin/PictureText")).unwrap();
        fs::create_dir_all(&paths.pictures).unwrap();
        // Neither old layout data nor an existing old inventory is a valid
        // source of fields in the new scheme.
        let stale = json!({"assets":{"legacy":{"file":"sheet.bmp","text":"stale old layout"}}});
        for path in [
            output.join("layout.json"),
            game.join("StringScripts_Origin/PictureText/layout.json"),
            paths.pictures.join("inventory.json"),
        ] {
            fs::write(path, serde_json::to_vec(&stale).unwrap()).unwrap();
        }
        let (queue, _rx) = mpsc::channel();
        let events = Events {
            queue,
            send: Box::new(|_, _| {}),
            epoch: 0,
            stop: Arc::new(AtomicBool::new(false)),
            logfile: None,
        };
        let read_json = |p: &Path| serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap();
        let records = pipeline::prepare(&paths, &modules, &output, &frame, "932", &events).unwrap();
        let layout = read_json(&output.join("layout.json"));
        let blocks = read_json(&output.join("blocks.json"));
        assert_eq!(layout["schema"], pipeline::SCHEMA);
        assert!(layout["assets"].get("legacy").is_none());
        let fields = layout["assets"].as_object().unwrap();
        assert_eq!(fields.len(), 2);
        for row in fields.values() {
            if row["file"] == "sheet.bmp" {
                assert_eq!(row["text"], "項目選択");
                check_frame(row, 2, 72, 144);
            } else {
                assert_eq!(row["file"], "sheet.png");
                assert_eq!(row["text"], "通常攻撃");
                check_frame(row, 1, 0, 72);
            }
        }
        assert_eq!(blocks["sheet|2x1|2"], blocks["sheet.bmp|2x1|2"]);
        assert!(blocks["sheet|2x1|2"].as_str().unwrap().contains("項目選択"));
        assert!(blocks["sheet.png|2x1|1"]
            .as_str()
            .unwrap()
            .contains("通常攻撃"));
        assert!(
            blocks.get("sheet|2x1|1").is_none(),
            "same-stem only selected engine resource can own extensionless reference"
        );
        assert!(records["conflict.png"]["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["kind"] == "UnsupportedFrame"));
        assert_eq!(
            fs::read(paths.pictures.join("original/sheet.bmp")).unwrap(),
            bmp
        );
        assert_eq!(
            fs::read(paths.pictures.join("original/sheet.png")).unwrap(),
            png
        );
        let again = pipeline::prepare(&paths, &modules, &output, &frame, "932", &events).unwrap();
        assert_eq!(again, records);
        assert_eq!(read_json(&output.join("layout.json")), layout);
        assert_eq!(read_json(&output.join("blocks.json")), blocks);
        let mut external = bmp.clone();
        external.extend_from_slice(b"external edit");
        fs::write(game.join("Picture/sheet.bmp"), &external).unwrap();
        let rendered = json!({"sheet.png":crate::raster::fingerprint(&png)});
        fs::write(
            paths.pictures.join("rendered.json"),
            serde_json::to_vec(&rendered).unwrap(),
        )
        .unwrap();
        fs::remove_file(paths.pictures.join("original/sheet.png")).unwrap();
        let failed = pipeline::prepare(&paths, &modules, &output, &frame, "932", &events).unwrap();
        assert!(failed["sheet.bmp"]["issue"]
            .as_str()
            .unwrap()
            .contains("独立修改"));
        assert!(failed["sheet.png"]["issue"]
            .as_str()
            .unwrap()
            .contains("缺少原图备份"));
        assert!(read_json(&output.join("layout.json"))["assets"]
            .as_object()
            .unwrap()
            .is_empty());
        assert_eq!(fs::read(game.join("Picture/sheet.bmp")).unwrap(), external);
        assert_eq!(
            fs::read(paths.pictures.join("original/sheet.bmp")).unwrap(),
            bmp
        );
        assert_eq!(fs::read(game.join("Picture/sheet.png")).unwrap(), png);
    }
    #[test]
    fn manual_publication_preserves_distinct_frame_owners_and_resolves_only_its_pending_area() {
        use crate::{
            storage::{Engine, Paths},
            Events,
        };
        use std::sync::{atomic::AtomicBool, mpsc, Arc};
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let work = root.path().join("work");
        fs::create_dir_all(game.join("Picture")).unwrap();
        fs::create_dir_all(&work).unwrap();
        let paths = Paths {
            game: game.clone(),
            work: work.clone(),
            key: "fixture".into(),
            engine: Engine::Rm,
            scripts: game.join("StringScripts"),
            pictures: work.join("PictureText"),
            source: work.join("source.json"),
            output: work.join("output.json"),
        };
        let modules = root.path().join("Modules");
        fs::create_dir_all(modules.join("PictureFonts")).unwrap();
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../modules/PictureFonts/misaki-gothic.zip"),
            modules.join("PictureFonts/misaki-gothic.zip"),
        )
        .unwrap();
        let (w, h) = (144usize, 32usize);
        let mut raw = vec![0; w * h];
        paint(&mut raw, w, h, 8, 10, "通常攻撃");
        paint(&mut raw, w, h, 80, 10, "項目選択");
        fs::write(
            game.join("Picture/two.png"),
            png_indexed(w, h, &raw, png::BitDepth::Four),
        )
        .unwrap();
        let index = game.join("frames.json");
        fs::write(
            &index,
            serde_json::to_vec(&json!({"two":[{"Item1":2,"Item2":1,"Item3":0}]})).unwrap(),
        )
        .unwrap();
        let (queue, _rx) = mpsc::channel();
        let events = Events {
            queue,
            send: Box::new(|_, _| {}),
            epoch: 0,
            stop: Arc::new(AtomicBool::new(false)),
            logfile: None,
        };
        let package = paths.scripts.join("PictureText");
        fs::create_dir_all(&package).unwrap();
        let mut inventory =
            pipeline::prepare(&paths, &modules, &package, &index, "932", &events).unwrap();
        let layout: Value =
            serde_json::from_slice(&fs::read(package.join("layout.json")).unwrap()).unwrap();
        let rows = layout["assets"].as_object().unwrap();
        assert_eq!(rows.len(), 2);
        let frame1 = rows.iter().find(|(_, r)| r["frame"] == 1).unwrap();
        let frame2 = rows.iter().find(|(_, r)| r["frame"] == 2).unwrap();
        let rect = crate::photos::bounds(frame1.1);
        inventory["two.png"]["candidates"] =
            json!([{"source":frame1.1["source"],"status":"Pending","bounds":rect}]);
        crate::storage::save(&paths.pictures.join("inventory.json"), &inventory).unwrap();
        let origin = game.join("StringScripts_Origin");
        fs::create_dir_all(origin.join("PictureText")).unwrap();
        fs::copy(
            package.join("layout.json"),
            origin.join("PictureText/layout.json"),
        )
        .unwrap();
        for (file, (id, row)) in [("first.txt", frame1), ("second.txt", frame2)] {
            let text = format!(
                "#PictureText# 1 {id}
{}
##
",
                row["text"].as_str().unwrap()
            );
            fs::write(paths.scripts.join(file), &text).unwrap();
            fs::write(origin.join(file), &text).unwrap();
        }
        crate::storage::save(&paths.settings(),&json!({"game_paths":{"fixture":{"source_encoding":"932","picture_text_scan_schema":pipeline::SCHEMA}}})).unwrap();
        assert_eq!(crate::scripts::create(&paths).unwrap(), 2);
        let p = crate::project::Project::open(&paths).unwrap();
        let mut regions = crate::correction::original(&p, "two.png");
        let old = frame1.0.clone();
        let old_row = regions.remove(&old).unwrap();
        let new_id = format!("{old}_manual");
        regions.insert(new_id.clone(), old_row);
        crate::correction::publish(&p, "two.png", &regions).unwrap();
        let first = fs::read_to_string(paths.scripts.join("first.txt")).unwrap();
        let second = fs::read_to_string(paths.scripts.join("second.txt")).unwrap();
        assert!(first.contains(&new_id));
        assert!(!second.contains(&new_id));
        assert!(second.contains(frame2.0));
        let updated: Value =
            serde_json::from_slice(&fs::read(paths.pictures.join("inventory.json")).unwrap())
                .unwrap();
        assert_eq!(updated["two.png"]["candidates"][0]["resolved_by"], new_id);
        assert_eq!(
            fs::read(game.join("Picture/two.png")).unwrap(),
            fs::read(paths.pictures.join("original/two.png")).unwrap()
        );
    }
}
