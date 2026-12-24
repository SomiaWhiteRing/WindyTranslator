//! Test-only exact old f788 project reader stage receipts. No image matrices are
//! persisted, and no production decisions or source paths are modified.
use super::{decode, font::LegacyFontIndex, recognition, system_tables, types::*};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap, fs, path::PathBuf};
thread_local! { static TRACE:RefCell<Option<Value>>=const {RefCell::new(None)}; }
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn digest(v: &Value) -> String {
    sha(&serde_json::to_vec(v).unwrap())
}
fn m8(a: &Matrix<u8>) -> Value {
    json!([[a.height, a.width], sha(&a.data)])
}
fn mb(a: &Matrix<bool>) -> Value {
    json!([
        [a.height, a.width],
        sha(&a.data.iter().map(|v| u8::from(*v)).collect::<Vec<_>>())
    ])
}
fn mrgb(a: &Matrix<Rgb>) -> Value {
    json!([
        [a.height, a.width, 3],
        sha(&a.data.iter().flatten().copied().collect::<Vec<_>>())
    ])
}
fn palette(a: &[Rgb]) -> Value {
    json!([
        [a.len(), 3],
        sha(&a.iter().flatten().copied().collect::<Vec<_>>())
    ])
}
fn variant(v: &Variant) -> Value {
    json!([
        v.face,
        v.ch,
        v.bearing,
        v.advance,
        v.bold,
        v.cropped_bottom,
        v.missing_column
    ])
}
fn hit(h: &Hit) -> Value {
    let s = &h.shape;
    json!([
        h.left,
        h.right,
        s.height,
        s.columns,
        s.variants.iter().map(variant).collect::<Vec<_>>(),
        s.area,
        s.anchor,
        s.clipped
    ])
}
fn line(l: &Line) -> Value {
    json!([
        l.top,
        l.size,
        l.letters
            .iter()
            .map(|c| json!([hit(&c.hit), variant(&c.variant), c.dy]))
            .collect::<Vec<_>>(),
        l.column_end,
        l.column_start,
        l.strip,
        l.bounds(),
        l.text()
    ])
}
fn line_summary(l: &Line) -> Value {
    json!([
        l.bounds(),
        l.size,
        l.text(),
        l.column_start,
        l.column_end,
        l.strip,
        l.letters.len(),
        l.letters.iter().filter(|c| c.hit.shape.anchor).count(),
        digest(&line(l))
    ])
}
fn maskproof(p: &Plate) -> Value {
    json!([
        m8(&p.pixels),
        p.shade,
        mb(&p.shadow),
        p.outline,
        p.protected,
        p.source_only,
        p.sampled_repeat,
        p.inner_shadow
    ])
}
fn proof(v: &ProvedRow) -> Value {
    json!([
        line_summary(&v.line),
        v.bounds,
        mb(&v.ink),
        maskproof(&v.plate),
        digest(&json!([
            line(&v.line),
            v.bounds,
            mb(&v.ink),
            maskproof(&v.plate)
        ]))
    ])
}
fn sorted_json(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let sorted = o.iter().collect::<BTreeMap<_, _>>();
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(k, v)| (k.clone(), sorted_json(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted_json).collect()),
        _ => v.clone(),
    }
}
fn region(r: &Value) -> Value {
    let s = r["scale"].as_i64().unwrap_or(1);
    let x = r["x"].as_i64().unwrap();
    let y = r["y"].as_i64().unwrap();
    let w = r["width"].as_i64().unwrap();
    let h = r["height"].as_i64().unwrap();
    json!({"text":r["text"],"box":[s*x,s*y,s*(x+w),s*(y+h)],"scale":s,"font_size":r["font_size"].as_i64().unwrap_or(12),"kind":r["kind"],"frame":r["frame"],"grid":r["grid"],"region_sha256":digest(&sorted_json(r))})
}
fn hex(data: &[u8]) -> String {
    data.iter().map(|v| format!("{v:02x}")).collect()
}
fn transparency(t: &Transparency) -> Value {
    match t {
        Transparency::None => Value::Null,
        Transparency::Index(v) => json!(v),
        Transparency::Bytes(v) => json!(hex(v)),
        Transparency::RgbKey(v) => json!(v),
        Transparency::GrayKey(v) => json!(v),
    }
}
fn pending_field(p: &recognition::PendingField) -> Value {
    let b = &p.band;
    let k = &b.key;
    json!([
        line_summary(&p.line),
        p.bounds,
        mb(&p.ink),
        digest(&json!([
            [k.height, k.width],
            k.x,
            k.y,
            k.bottom,
            hex(&k.boundary_rgb)
        ])),
        mrgb(&b.rgb),
        mb(&b.visible),
        mb(&b.shadow)
    ])
}
fn set(k: &str, v: Value) {
    TRACE.with(|t| {
        if let Some(tr) = t.borrow_mut().as_mut() {
            tr[k] = v;
        }
    });
}
fn push(k: &str, v: Value) {
    TRACE.with(|t| {
        if let Some(tr) = t.borrow_mut().as_mut() {
            if tr.get(k).is_none() {
                tr[k] = json!([])
            };
            tr[k].as_array_mut().unwrap().push(v);
        }
    });
}
fn active() -> bool {
    TRACE.with(|t| t.borrow().is_some())
}
pub(crate) fn raster(r: Option<&Raster>) {
    if active() {
        set(
            "raster",
            r.map(|r| {
                json!([
                    m8(&r.pixels),
                    palette(&r.palette),
                    r.scale,
                    transparency(&r.transparency)
                ])
            })
            .unwrap_or(Value::Null),
        );
    }
}
pub(crate) fn located(rows: &Rows) {
    if active() {
        let rs: Vec<_> = rows
            .iter()
            .map(|(&(top, size), hs)| {
                let mut vv: Vec<_> = hs.iter().map(hit).collect();
                vv.sort_by_cached_key(|v| serde_json::to_vec(v).unwrap());
                json!([top, size, vv.len(), digest(&json!(vv))])
            })
            .collect();
        set(
            "locator",
            json!({"row_order":rs,"sha256":digest(&json!(rs)),"hit_count":rs.iter().map(|r|r[2].as_u64().unwrap()).sum::<u64>()}),
        );
    }
}
pub(crate) fn candidates(lines: &[Line]) {
    if active() {
        set(
            "candidate",
            json!({"ordered":lines.iter().map(line_summary).collect::<Vec<_>>(),"sha256":digest(&json!(lines.iter().map(line).collect::<Vec<_>>()))}),
        );
    }
}
pub(crate) fn field_line(l: &Line, v: &[Line]) {
    if active() {
        push(
            "field_lines",
            json!([
                line_summary(l),
                v.iter().map(line_summary).collect::<Vec<_>>()
            ]),
        );
    }
}
pub(crate) fn proved(v: &[ProvedRow]) {
    if active() {
        push(
            "proved_rows",
            json!(v.iter().map(proof).collect::<Vec<_>>()),
        );
    }
}
pub(crate) fn plate(b: Bounds, ink: &Matrix<bool>, outline: usize, p: Option<&Plate>) {
    if active() {
        push(
            "plate_attempts",
            json!([b, mb(ink), outline, p.map(maskproof)]),
        );
    }
}
pub(crate) fn fields(v: &[Value]) {
    if active() {
        push("fields", json!(v.iter().map(region).collect::<Vec<_>>()));
    }
}
fn read(path: &std::path::Path) -> Value {
    serde_json::from_reader(fs::File::open(path).unwrap()).unwrap()
}
fn mode(m: Mode) -> &'static str {
    match m {
        Mode::P => "P",
        Mode::Rgb => "RGB",
        Mode::Rgba => "RGBA",
        Mode::L => "L",
        Mode::Other => "Other",
    }
}
/// Actual one-call recognizer result plus optional original stage receipt.
/// The project scanner retains the actual region, pending and review objects;
/// the trace is observational and cannot select a candidate or write source.
pub(crate) fn trace_with_result(
    im: &DecodedBitmap,
    t: &SystemTables,
    index: &LegacyFontIndex,
    sheet: bool,
    has_pending: bool,
    has_review: bool,
) -> anyhow::Result<(
    Option<(u8, Vec<Value>)>,
    Vec<recognition::PendingField>,
    Vec<Value>,
    Value,
)> {
    TRACE.with(|v| *v.borrow_mut() = Some(json!({})));
    let mut p = vec![];
    let mut review = vec![];
    let result = recognition::recognize(
        im,
        t,
        sheet,
        has_pending.then_some(&mut p),
        has_review.then_some(&mut review),
        index,
    );
    let mut tr = TRACE.with(|v| v.borrow_mut().take().unwrap());
    let result = result?;
    tr["image"] = json!([im.rgba.width, im.rgba.height, mode(im.mode)]);
    tr["sheet"] = json!(sheet);
    tr["returned"] = result
        .as_ref()
        .map(
            |(scale, v)| json!({"scale":scale,"regions":v.iter().map(region).collect::<Vec<_>>() }),
        )
        .unwrap_or(Value::Null);
    tr["pending"] = if has_pending {
        json!(p.iter().map(pending_field).collect::<Vec<_>>())
    } else {
        Value::Null
    };
    tr["review"] = if has_review {
        json!(&review)
    } else {
        Value::Null
    };
    Ok((result, p, review, tr))
}
fn trace(
    im: &DecodedBitmap,
    t: &SystemTables,
    index: &LegacyFontIndex,
    sheet: bool,
    has_pending: bool,
    has_review: bool,
) -> anyhow::Result<Value> {
    Ok(trace_with_result(im, t, index, sheet, has_pending, has_review)?.3)
}

#[test]
#[ignore = "requires the authorized fresh original f788 natural stage oracle, verified static source and exact Mono frame evidence"]
fn f788_actual_natural_reader_stage_parity() {
    let base = PathBuf::from(
        std::env::var_os("WINDY_LEGACY_STAGE_ORACLE").expect("original stage output"),
    );
    let src = PathBuf::from(
        std::env::var_os("WINDY_LEGACY_STAGE_SOURCE").expect("verified static project source"),
    );
    let frame_path = PathBuf::from(
        std::env::var_os("WINDY_LEGACY_STAGE_FRAME_ORACLE").expect("actual frame output"),
    );
    let output = PathBuf::from(
        std::env::var_os("WINDY_LEGACY_STAGE_RESULT").expect("private stage result destination"),
    );
    let frame_data = read(&frame_path);
    let frames = frame_data["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["key"].as_str().unwrap(), v))
        .collect::<BTreeMap<_, _>>();
    let modules = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let idx = LegacyFontIndex::build(&modules).unwrap();
    let stages = [
        "image",
        "raster",
        "locator",
        "candidate",
        "field_lines",
        "plate_attempts",
        "proved_rows",
        "fields",
        "returned",
        "pending",
        "review",
    ];
    let mut roots = fs::read_dir(base)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().unwrap().to_string_lossy().starts_with("K26-")
                && p.extension().is_some_and(|x| x == "json")
        })
        .collect::<Vec<_>>();
    roots.sort();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut first = BTreeMap::<String, usize>::new();
    let mut mismatches = vec![];
    for path in &roots {
        let q = read(path);
        let root = q["root"].as_str().unwrap();
        let table = system_tables::system_tables(&src.join(root), &modules, "932").unwrap();
        let mut n = 0;
        let mut bad = 0;
        for r in q["resources"].as_array().unwrap() {
            let key = r["key"].as_str().unwrap();
            let plan = frames[key];
            let calls = r["natural_calls"].as_array().unwrap();
            if calls.is_empty() {
                continue;
            }
            if plan["kind"] != "sheet" && plan["kind"] != "whole" {
                *counts
                    .entry("diagnostic probes separately compared by project harness".into())
                    .or_default() += calls.len();
                continue;
            }
            let bytes = fs::read(src.join(key)).unwrap();
            assert_eq!(sha(&bytes), r["sha256"]);
            let image = decode::load_image(&bytes).unwrap();
            let crops = plan["crops"].as_array().unwrap();
            if plan["kind"] == "sheet" {
                assert_eq!(crops.len(), calls.len());
            } else {
                assert_eq!(calls.len(), 1);
            }
            for (i, old) in calls.iter().enumerate() {
                let sheet = old["sheet"].as_bool().unwrap();
                let crop = if sheet {
                    let xy: [usize; 4] = serde_json::from_value(crops[i]["rect"].clone()).unwrap();
                    Some(decode::crop_image(&image, xy).unwrap())
                } else {
                    None
                };
                let im = crop.as_ref().unwrap_or(&image);
                let mut current = trace(
                    im,
                    &table,
                    &idx,
                    sheet,
                    !old["pending"].is_null(),
                    !old["review"].is_null(),
                )
                .unwrap_or_else(|e| panic!("{key} call {i}: {e:#}"));
                // The original project oracle retains review dictionary
                // references: old read_frames updates these local boxes in
                // place to physical source coordinates and records frame ID.
                // Apply the identical measured frame offset for comparison,
                // not an OCR-coordinate normalization.
                if sheet {
                    let rect: [i64; 4] = serde_json::from_value(crops[i]["rect"].clone()).unwrap();
                    let frame = crops[i]["frame"].clone();
                    if let Some(v) = current["review"].as_array_mut() {
                        for note in v {
                            let b: [i64; 4] = serde_json::from_value(note["box"].clone()).unwrap();
                            note["box"] = json!([
                                b[0] + rect[0],
                                b[1] + rect[1],
                                b[2] + rect[0],
                                b[3] + rect[1]
                            ]);
                            note["frame"] = frame.clone();
                        }
                    }
                }
                n += 1;
                *counts.entry("reader calls".into()).or_default() += 1;
                let mut differences = vec![];
                for stage in stages {
                    let a = &old[stage];
                    let b = &current[stage];
                    // Mode::Other abstracts unsupported Pillow source modes, but both must
                    // reject the exact same original raster. Width/height remain exact.
                    let same = a == b
                        || (stage == "image"
                            && b[2] == "Other"
                            && a[0] == b[0]
                            && a[1] == b[1]
                            && old["raster"].is_null()
                            && current["raster"].is_null());
                    if same {
                        *counts.entry(format!("same {stage}")).or_default() += 1;
                    } else {
                        differences.push(stage);
                    }
                }
                if let Some(&f) = differences.first() {
                    bad += 1;
                    *first.entry(f.into()).or_default() += 1;
                    mismatches.push(json!({"key":key,"call":i,"frame":if sheet{crops[i]["frame"].clone()}else{Value::Null},"first":f,"all":differences,"old_first":old[f],"new_first":current[f]}));
                }
            }
        }
        eprintln!("{root}: {n} real calls, {bad} first mismatches");
    }
    fs::write(output,serde_json::to_vec(&json!({"roots_complete":roots.len(),"counts":counts,"first_mismatches":first,"mismatches":mismatches})).unwrap()).unwrap();
    eprintln!(
        "actual complete roots {}, parity counts {:?}, first mismatch {:?}",
        roots.len(),
        counts,
        first
    );
    assert!(!roots.is_empty());
    assert!(
        mismatches.is_empty(),
        "see private stage difference receipt"
    );
}
