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

    // Generate these scenes only from the real installed system providers.
    // On Linux the bodies are still type-checked but are not registered as
    // tests: a substitute system font would not be evidence for Windows.
    #[allow(dead_code)]
    mod e_windows_live_profiles {
        use super::*;
        use crate::picture_migration::{
            glyph::GlyphCell,
            render::{self, FieldRecord, TargetGlyph, TargetGlyphs},
            types::{FrameTransform, LayerKind, PixelMask, Rect, VariantKind},
        };
        use std::collections::{BTreeMap, BTreeSet};

        const PAPER: u8 = 2;
        const INK: u8 = 1;
        const SHADE: u8 = 3;
        const RAIL: u8 = 6;
        const ALIAS: u8 = 4;
        const HALF: u8 = 5;
        const OTHER: u8 = 7;
        type Dots = BTreeSet<(usize, usize)>;

        fn profile(face: u8) -> u8 {
            let size = if face == 1 { 10 } else { 12 };
            let source = glyphs()
                .sources
                .iter()
                .find(|s| s.face == face && s.height == size)
                .expect("an actual installed Windows provider, no fallback");
            assert!(
                source.loaded && source.cells > 0 && !source.sha256.is_empty(),
                "missing installed provider: {source:?}"
            );
            println!(
                "Windows natural fixture face={face}, size={size}, provider={}, edition={}, source_sha={}, cells={}",
                source.provider, source.edition, source.sha256, source.cells
            );
            size as u8
        }

        fn cell(face: u8, size: u8, ch: char) -> Option<&'static GlyphCell> {
            glyphs()
                .cells
                .iter()
                .find(|g| g.face == face && g.height == usize::from(size) && g.ch == ch)
        }

        fn literal_cell(g: &GlyphCell, grid: bool) -> bool {
            let Some(left) = g.columns.iter().position(|&v| v != 0) else {
                return false;
            };
            let right = g.columns.iter().rposition(|&v| v != 0).unwrap() + 1;
            if grid
                && (g.columns.len() != g.height
                    || right >= g.height
                    || g.columns.iter().any(|&v| v >> (g.height - 1) != 0))
            {
                // In a closed cell there must be room for the real cast.
                return false;
            }
            let shapes = glyphs().exact_shapes(g.height as u8, &g.columns[left..right]);
            shapes.iter().any(|s| {
                s.anchor
                    && !s.clipped
                    && s.variants.iter().any(|v| {
                        v.kind == VariantKind::Exact
                            && v.ch == g.ch
                            && v.face == g.face
                            && v.bearing == left as i16
                            && v.advance == g.columns.len() as i16
                    })
                    // Equal complete geometry across different providers
                    // is fine. An actual alternative reading is not.
                    && s.variants.iter().filter(|v| {
                        v.kind == VariantKind::Exact
                            && v.bearing == left as i16
                            && v.advance == g.columns.len() as i16
                    }).all(|v| v.ch == g.ch)
            })
        }

        // Choose only by installed literal advance/anchor geometry, before
        // scanning or building a paper proof. Never select on recognition
        // success or use a known game filename/word as a test override.
        fn labels(face: u8, size: u8) -> Vec<String> {
            let labels = [
                "青葉通路",
                "銀雪山道",
                "木立水辺",
                "朝霧森林",
                "春風山路",
                "白雲草原",
                "深山湖畔",
                "海辺野原",
                "静寂庭園",
                "月夜小径",
                "秋色山景",
                "風光明媚",
                "遠方風景",
                "雨天散策",
                "夕暮灯火",
            ]
            .into_iter()
            .filter(|w| {
                w.chars()
                    .all(|ch| cell(face, size, ch).is_some_and(|g| literal_cell(g, false)))
            })
            .take(2)
            .map(str::to_owned)
            .collect::<Vec<_>>();
            assert_eq!(
                labels.len(),
                2,
                "profile face={face}: not enough predeclared literal labels"
            );
            labels
        }

        fn grid_labels(face: u8, size: u8) -> Vec<String> {
            let chars = "春夏秋冬海山森鳥草葉雪雲雨花風光明朝夕木水火土青白赤黄"
                .chars()
                .filter(|&ch| cell(face, size, ch).is_some_and(|g| literal_cell(g, true)))
                .take(3)
                .map(|ch| ch.to_string())
                .collect::<Vec<_>>();
            assert_eq!(
                chars.len(),
                3,
                "three complete, non-ambiguous physical cells"
            );
            chars
        }

        struct Target(u8);
        impl TargetGlyphs for Target {
            fn measure(&mut self, size: u8, ch: char) -> anyhow::Result<TargetGlyph> {
                let g = cell(self.0, size, ch)
                    .ok_or_else(|| anyhow::anyhow!("actual target cell unavailable: {ch}"))?;
                Ok(TargetGlyph {
                    advance: g.columns.len() as i32,
                    dots: g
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

        #[derive(Debug)]
        struct Label {
            text: String,
            primary: Dots,
            shadow: Dots,
        }

        struct Scene {
            w: usize,
            h: usize,
            paper: Vec<u8>,
            input: Vec<u8>,
            labels: Vec<Label>,
            transparent: bool,
        }
        impl Scene {
            fn new(w: usize, h: usize, transparent: bool) -> Self {
                let paper = vec![PAPER; w * h];
                Self {
                    w,
                    h,
                    input: paper.clone(),
                    paper,
                    labels: vec![],
                    transparent,
                }
            }

            fn rail(&mut self, r: Rect) {
                assert!(r.within(self.w, self.h));
                for y in r.top..r.bottom {
                    for x in r.left..r.right {
                        self.paper[y * self.w + x] = RAIL;
                        self.input[y * self.w + x] = RAIL;
                    }
                }
            }

            fn label(
                &mut self,
                face: u8,
                size: u8,
                text: &str,
                x: usize,
                y: usize,
                tracking: usize,
            ) {
                let mut primary = Dots::new();
                let mut pen = x;
                // Calculate the independent original primary and shadow
                // from raw advance bits, not the locator or proof results.
                for ch in text.chars() {
                    let g = cell(face, size, ch).unwrap();
                    for (dx, &col) in g.columns.iter().enumerate() {
                        for dy in 0..usize::from(size) {
                            if col >> dy & 1 == 1 {
                                primary.insert((pen + dx, y + dy));
                            }
                        }
                    }
                    pen += g.columns.len() + tracking;
                }
                let shadow: Dots = primary
                    .iter()
                    .map(|&(x, y)| (x + 1, y + 1))
                    .filter(|p| !primary.contains(p))
                    .collect();
                assert!(!primary.is_empty() && !shadow.is_empty());
                for (&(x, y), c) in primary
                    .iter()
                    .map(|p| (p, INK))
                    .chain(shadow.iter().map(|p| (p, SHADE)))
                {
                    assert!(x < self.w && y < self.h && self.input[y * self.w + x] == PAPER);
                    self.input[y * self.w + x] = c;
                }
                self.labels.push(Label {
                    text: text.into(),
                    primary,
                    shadow,
                });
            }

            fn encode(&self) -> Vec<u8> {
                let mut bytes = Vec::new();
                {
                    let mut e = png::Encoder::new(&mut bytes, self.w as u32, self.h as u32);
                    e.set_color(png::ColorType::Indexed);
                    e.set_depth(png::BitDepth::Eight);
                    let mut palette = vec![
                        93, 41, 125, // unused index zero; never the transparent key
                        248, 242, 228, // actual ink
                        37, 51, 69, // native paper, nonzero alpha key when transparent
                        12, 8, 6, // independently exact +1,+1 cast
                        62, 28, 71, // only the alias negative will duplicate paper RGB
                        71, 31, 74, // only the half-alpha negative duplicates ink RGB
                        121, 84, 32, // physical divider, not ink or cast
                        197, 43, 83, // unexplained point control
                    ];
                    if self.input.contains(&ALIAS) {
                        palette[12..15].copy_from_slice(&[37, 51, 69]);
                    }
                    if self.input.contains(&HALF) {
                        palette[15..18].copy_from_slice(&[248, 242, 228]);
                    }
                    e.set_palette(palette);
                    e.set_trns(vec![
                        255,
                        255,
                        if self.transparent { 0 } else { 255 },
                        255,
                        if self.transparent && self.input.contains(&ALIAS) {
                            0
                        } else {
                            255
                        },
                        if self.input.contains(&HALF) { 128 } else { 255 },
                        255,
                        255,
                    ]);
                    e.write_header()
                        .unwrap()
                        .write_image_data(&self.input)
                        .unwrap();
                }
                bytes
            }
        }

        fn scan_scene(scene: &Scene) -> (SourceRaster, AssetResult) {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("Picture")).unwrap();
            let path = dir.path().join("Picture/live.png");
            let original = scene.encode();
            fs::write(&path, &original).unwrap();
            let frames = frame_file(
                dir.path(),
                &json!({"live":[{"Item1":0,"Item2":0,"Item3":0}]}),
            );
            let (_, _, _, result) = scan(dir.path(), "live.png", &frames);
            let sent = fs::read(&path).unwrap();
            assert_eq!(sent, original, "natural scan never edits its source");
            let source = SourceRaster::from_bytes(sent).unwrap();
            assert_eq!(source.indices.as_ref().unwrap(), &scene.input);
            assert_eq!(
                source.palette[PAPER as usize][3],
                if scene.transparent { 0 } else { 255 }
            );
            (source, result)
        }

        fn dots(mask: &PixelMask) -> Dots {
            (mask.rect.top..mask.rect.bottom)
                .flat_map(|y| {
                    (mask.rect.left..mask.rect.right)
                        .filter(move |&x| mask.get(x, y))
                        .map(move |x| (x, y))
                })
                .collect()
        }

        fn verify_natural_scene(face: u8, size: u8, scene: &Scene) {
            let (source, result) = scan_scene(scene);
            let mut actual = BTreeMap::new();
            for row in &result.rows {
                let record: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
                assert_eq!(
                    record.transform,
                    FrameTransform {
                        origin_x: 0,
                        origin_y: 0,
                        scale: 1
                    }
                );
                let label = scene
                    .labels
                    .iter()
                    .find(|l| l.text == record.text)
                    .unwrap_or_else(|| {
                        panic!(
                            "unexpected confirmed natural field {:?}; expected {:?}",
                            record.text,
                            scene.labels.iter().map(|l| &l.text).collect::<Vec<_>>()
                        )
                    });
                assert!(
                    actual.insert(record.text.clone(), ()).is_none(),
                    "duplicate owner"
                );
                assert_eq!(
                    record.lines.len(),
                    1,
                    "independent fields must not be joined"
                );
                let line = &record.lines[0];
                assert_eq!(line.size, size);
                assert!(record.inline_art.is_empty(), "rail must not become artwork");
                assert!(line.grid.is_none(), "this fixture has no hidden foreground");

                assert_eq!(
                    dots(&line.ink),
                    label.primary,
                    "literal physical full primary"
                );
                let shadow: Dots = line
                    .layers
                    .iter()
                    .filter(|l| l.kind == LayerKind::Shadow)
                    .flat_map(|l| dots(&l.mask))
                    .collect();
                assert_eq!(shadow, label.shadow, "literal physical full +1,+1 shadow");
                for y in line.paper.rect.top..line.paper.rect.bottom {
                    for x in line.paper.rect.left..line.paper.rect.right {
                        let i = (y - line.paper.rect.top) * line.paper.rect.width() + x
                            - line.paper.rect.left;
                        assert_eq!(
                            line.paper.pixels[i].index,
                            Some(scene.paper[y * scene.w + x]),
                            "source native paper at {x},{y}"
                        );
                    }
                }
                let view = source.view(record.frame.rect, false).unwrap();
                let tables = SystemTables::default();
                let original = source.original_bytes().to_vec();
                for clear in [true, false] {
                    let texts = if clear { "" } else { &label.text };
                    let edits = render::paint(
                        &view,
                        &record,
                        texts,
                        &mut Target(face),
                        &tables,
                        &[],
                        clear,
                    )
                    .unwrap_or_else(|err| {
                        panic!(
                            "proof-checked painter face={face} {:?} clear={clear}: {err:#}",
                            label.text
                        )
                    });
                    let output =
                        SourceRaster::from_bytes(source.encode_patch(&edits).unwrap()).unwrap();
                    assert_eq!(
                        output.palette, source.palette,
                        "original palette/alpha/aliases"
                    );
                    let got = output.indices.as_ref().unwrap();
                    for y in 0..scene.h {
                        for x in 0..scene.w {
                            let i = y * scene.w + x;
                            let expected = if clear
                                && (label.primary.contains(&(x, y))
                                    || label.shadow.contains(&(x, y)))
                            {
                                scene.paper[i]
                            } else {
                                scene.input[i]
                            };
                            assert_eq!(
                                got[i], expected,
                                "native index face={face} {:?} clear={clear} at {x},{y}",
                                label.text
                            );
                            assert_eq!(output.rgba[i], source.palette[expected as usize]);
                        }
                    }
                    assert_eq!(source.original_bytes(), &original);
                }
            }
            assert_eq!(
                actual.len(),
                scene.labels.len(),
                "face={face} size={size} transparent={}, expected {:?}, got {:?}; pending {:?}",
                scene.transparent,
                scene.labels.iter().map(|l| &l.text).collect::<Vec<_>>(),
                actual.keys().collect::<Vec<_>>(),
                result.candidates
            );
        }

        fn positive_body() {
            for face in 1..=4 {
                let size = profile(face);
                let words = labels(face, size);
                for transparent in [false, true] {
                    for tracking in [0, 1] {
                        let mut scene = Scene::new(100, 38, transparent);
                        scene.label(face, size, &words[0], 9, 9, tracking);
                        verify_natural_scene(face, size, &scene);
                    }
                }

                // Independently generated labels on either side of a real
                // divider spanning the complete source line height.
                let mut columns = Scene::new(172, 36, false);
                columns.rail(Rect::new(84, 2, 86, 34));
                columns.label(face, size, &words[0], 9, 10, 0);
                columns.label(face, size, &words[1], 104, 10, 0);
                verify_natural_scene(face, size, &columns);

                // Literal isolated full-cell Japanese label in its own short
                // strip. The whole source supports a single independent owner.
                let singles = grid_labels(face, size);
                for label in &singles {
                    let mut single =
                        Scene::new(usize::from(size) + 12, usize::from(size) + 8, false);
                    single.label(face, size, label, 5, 3, 0);
                    verify_natural_scene(face, size, &single);
                }

                // Closed physical 3-cell corridor: provider duplicates of
                // the same reading may not suppress the independent labels,
                // and the original rails must not become words.
                let n = usize::from(size);
                let right = 2 + 3 * (n + 1);
                let mut cells = Scene::new(right + 3, n + 6, false);
                for x in [2, 2 + n + 1, 2 + 2 * (n + 1), right] {
                    cells.rail(Rect::new(x, 2, x + 1, 2 + n + 2));
                }
                for y in [2, 2 + n + 1] {
                    cells.rail(Rect::new(2, y, right + 1, y + 1));
                }
                for (i, label) in singles.iter().enumerate() {
                    cells.label(face, size, label, 3 + i * (n + 1), 3, 0);
                }
                verify_natural_scene(face, size, &cells);
            }
        }

        fn contains_none_of(result: &AssetResult, points: &Dots) {
            for row in &result.rows {
                let record: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
                assert!(
                    !record.lines.iter().any(|l| points.iter().any(|&(x, y)| {
                        l.ink.get(x, y) || l.layers.iter().any(|p| p.mask.get(x, y))
                    })),
                    "unsafe confirmed source effect {:?}",
                    record.text
                );
            }
        }

        fn aliases(face: u8, size: u8) -> (char, char) {
            let mut seen: BTreeMap<Vec<u16>, char> = BTreeMap::new();
            for g in glyphs().cells.iter().filter(|g| {
                g.face == face
                    && g.height == usize::from(size)
                    && g.columns.iter().any(|&v| v != 0)
                    && (g.ch.is_alphanumeric())
            }) {
                let Some(left) = g.columns.iter().position(|&v| v != 0) else {
                    continue;
                };
                let right = g.columns.iter().rposition(|&v| v != 0).unwrap() + 1;
                if !glyphs()
                    .exact_shapes(size, &g.columns[left..right])
                    .iter()
                    .any(|s| s.anchor)
                {
                    continue;
                }
                if let Some(&prior) = seen.get(&g.columns) {
                    if prior != g.ch {
                        return (prior, g.ch);
                    }
                } else {
                    seen.insert(g.columns.clone(), g.ch);
                }
            }
            panic!("actual provider lacks a literal same-cell unicode alias face={face}");
        }

        fn negative_body() {
            for face in 1..=4 {
                let size = profile(face);
                let words = labels(face, size);
                // Same visible RGB, different alpha for genuinely semi-
                // transparent ink. It must not authorize an opaque rewrite.
                let mut half = Scene::new(96, 32, false);
                half.label(face, size, &words[0], 8, 8, 0);
                for &(x, y) in &half.labels[0].primary {
                    half.input[y * half.w + x] = HALF;
                }
                let (_, result) = scan_scene(&half);
                contains_none_of(&result, &half.labels[0].primary);

                // Distinct raw codepoints but identical complete advance cells
                // of the same actual provider: no reading can be inferred.
                let (a, b) = aliases(face, size);
                println!(
                    "same-cell source ambiguity face={face}: U+{:04X}/U+{:04X}",
                    a as u32, b as u32
                );
                let outer = words[0].chars().next().unwrap();
                let end = words[0].chars().last().unwrap();
                let text = format!("{outer}{a}{end}");
                let mut alias = Scene::new(96, 32, false);
                let x = 8 + cell(face, size, outer).unwrap().columns.len();
                let advance = cell(face, size, a).unwrap().columns.len();
                alias.label(face, size, &text, 8, 8, 0);
                let ambiguous: Dots = alias.labels[0]
                    .primary
                    .iter()
                    .copied()
                    .filter(|&(px, _)| (x..x + advance).contains(&px))
                    .collect();
                assert!(!ambiguous.is_empty());
                let (_, result) = scan_scene(&alias);
                contains_none_of(&result, &ambiguous);

                // Native aliases with equal RGB and no observed law choosing
                // which original index is below the text. A candidate may be
                // reviewed, but it may not invent an original native index.
                let mut native_alias = Scene::new(96, 32, false);
                let mut seed = 0x73a2_25f1u32;
                for i in 0..native_alias.paper.len() {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    if seed & 1 != 0 {
                        native_alias.paper[i] = ALIAS;
                        native_alias.input[i] = ALIAS;
                    }
                }
                // Paint on a temporary ordinary-paper scene, then transfer
                // only the independently measured original effect.
                let mut literal = Scene::new(96, 32, false);
                literal.label(face, size, &words[0], 8, 8, 0);
                let label = literal.labels.pop().unwrap();
                for &(x, y) in &label.primary {
                    native_alias.input[y * 96 + x] = INK;
                }
                for &(x, y) in &label.shadow {
                    native_alias.input[y * 96 + x] = SHADE;
                }
                let (_, result) = scan_scene(&native_alias);
                contains_none_of(&result, &label.primary);

                // An unexplained physical point next to the last source
                // stroke is not permission to erase it, even if a separate
                // nearby field is proved. Check the real clear path for any
                // field which is still independently accepted.
                let mut neighbor = Scene::new(96, 32, false);
                neighbor.label(face, size, &words[0], 8, 8, 0);
                let &(xx, yy) = neighbor.labels[0].primary.iter().next_back().unwrap();
                let point = (xx + 2, yy);
                assert!(
                    !neighbor.labels[0].primary.contains(&point)
                        && !neighbor.labels[0].shadow.contains(&point)
                );
                neighbor.input[point.1 * neighbor.w + point.0] = OTHER;
                let (source, result) = scan_scene(&neighbor);
                for row in &result.rows {
                    let r: FieldRecord = serde_json::from_value(row["evidence"].clone()).unwrap();
                    let view = source.view(r.frame.rect, false).unwrap();
                    let edits = render::paint(
                        &view,
                        &r,
                        "",
                        &mut Target(face),
                        &SystemTables::default(),
                        &[],
                        true,
                    )
                    .expect("accepted isolated field must support safe clear");
                    let output =
                        SourceRaster::from_bytes(source.encode_patch(&edits).unwrap()).unwrap();
                    assert_eq!(
                        output.indices.unwrap()[point.1 * neighbor.w + point.0],
                        OTHER
                    );
                }
            }
        }

        fn punctuation_alias_diagnostics() {
            for face in 1..=4 {
                profile(face);
            }
            for (a, b) in [('。', '｡'), ('、', '､')] {
                let mut identical = BTreeMap::<(u8, u8, i16, bool), usize>::new();
                let mut unequal_advance = BTreeMap::<(u8, u8, i16, i16, bool), usize>::new();
                for (&height, shapes) in &glyphs().shapes {
                    for shape in shapes {
                        for x in shape
                            .variants
                            .iter()
                            .filter(|v| v.ch == a && v.kind == VariantKind::Exact)
                        {
                            for y in shape
                                .variants
                                .iter()
                                .filter(|v| v.ch == b && v.kind == VariantKind::Exact)
                            {
                                if x.face != y.face || x.bearing != y.bearing || x.bold != y.bold {
                                    continue;
                                }
                                if x.advance == y.advance {
                                    *identical
                                        .entry((height, x.face, x.advance, x.bold))
                                        .or_default() += 1;
                                } else {
                                    *unequal_advance
                                        .entry((height, x.face, x.advance, y.advance, x.bold))
                                        .or_default() += 1;
                                }
                            }
                        }
                    }
                }
                println!("punctuation U+{:04X}/U+{:04X}: identical physical shape, face, bearing, advance,bold={identical:?}; same shape,face,bearing,bold but different advance={unequal_advance:?}",a as u32,b as u32);
            }
        }

        #[test]
        fn generated_native_profile_scene_harness_uses_real_bundled_bitmap() {
            let words = labels(0, 8);
            let mut scene = Scene::new(76, 32, false);
            scene.label(0, 8, &words[0], 8, 8, 0);
            verify_natural_scene(0, 8, &scene);
        }

        #[test]
        fn measured_rail_preserves_both_actual_glyphs_and_complete_exterior_cast() {
            let words = labels(0, 8);
            // The last visible primary column is not the actual divider.
            // Paint two real bitmap-label owners, with their observed +1
            // cast and empty bearings between actual ink and the rail.
            // The original divider is an independent raw palette index.
            for transparent in [false, true] {
                let mut scene = Scene::new(132, 32, transparent);
                scene.rail(Rect::new(64, 3, 65, 29));
                scene.label(0, 8, &words[0], 8, 10, 0);
                scene.label(0, 8, &words[1], 80, 10, 0);
                verify_natural_scene(0, 8, &scene);
            }
        }

        #[cfg(windows)]
        #[test]
        fn actual_windows_literal_punctuation_alias_diagnostics() {
            punctuation_alias_diagnostics();
        }

        #[cfg(windows)]
        #[test]
        fn actual_windows_profiles_natural_complete_fields_and_native_repaint() {
            positive_body();
        }

        #[cfg(windows)]
        #[test]
        fn actual_windows_profiles_natural_ambiguous_native_alpha_neighbor_controls() {
            negative_body();
        }
    }
}
