//! Local Japanese OCR is a review aid for antialiased panels. It runs after
//! native ownership is sealed and never generates a script or a write proof.
use super::{catalog_export::FreshCatalog, decode};
use crate::{
    storage::{child, Paths},
    Events,
};
use serde_json::{json, Value};
use windows::{
    core::h,
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
};

fn read(
    engine: &OcrEngine,
    pixels: &[u8],
    width: usize,
    height: usize,
    scale: usize,
) -> windows::core::Result<Vec<Value>> {
    let (w, h) = ((width + 8) * scale, (height + 8) * scale);
    let mut input =
        image::GrayImage::from_pixel((width + 8) as u32, (height + 8) as u32, image::Luma([255]));
    for (y, row) in pixels.chunks_exact(width).enumerate() {
        let start = (y + 4) * (width + 8) + 4;
        input.as_mut()[start..start + width].copy_from_slice(row);
    }
    let buf = image::imageops::resize(
        &input,
        w as u32,
        h as u32,
        image::imageops::FilterType::Triangle,
    )
    .into_raw();
    let writer = DataWriter::new()?;
    writer.WriteBytes(&buf)?;
    let image = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Gray8,
        w as i32,
        h as i32,
    )?;
    let result = engine.RecognizeAsync(&image)?.join()?;
    let mut rows = vec![];
    for line in result.Lines()? {
        let mut text = String::new();
        let (mut l, mut t, mut r, mut b) = (width, height, 0, 0);
        for word in line.Words()? {
            let rect = word.BoundingRect()?;
            let from = |v: f32| (v as usize / scale).saturating_sub(4);
            let to = |v: f32| (v.ceil() as usize).div_ceil(scale).saturating_sub(4);
            l = l.min(from(rect.X));
            t = t.min(from(rect.Y));
            r = r.max(to(rect.X + rect.Width).min(width));
            b = b.max(to(rect.Y + rect.Height).min(height));
            text.push_str(&word.Text()?.to_string_lossy());
        }
        if r > l
            && b > t
            && text
                .chars()
                .filter(|c| matches!(c,'ぁ'..='ヺ'|'㐀'..='鿿'))
                .count()
                >= 2
        {
            rows.push(json!({"text":text,"box":[l,t,r,b],"origin":"supplemental-panel-ocr","scope":"review","reason":"antialiased-panel","write_authorized":false,"blocking":false,"size":b-t,"scale":1}));
        }
    }
    Ok(rows)
}

pub(super) fn supplement(
    p: &Paths,
    catalog: &mut FreshCatalog,
    out: &Events,
) -> anyhow::Result<()> {
    let mut engine = None;
    for (name, info) in &mut catalog.inventory {
        if !info["grid"].is_null()
            || !info["issue"].is_null()
            || !info["schema3_pending"].is_null() && info["candidates"].is_null()
        {
            continue;
        }
        let owned = catalog.assets_by_resource.contains_key(name);
        if !owned && !info["candidates"].is_null() {
            continue;
        }
        let w = info["size"][0].as_u64().unwrap_or_default() as usize;
        let h = info["size"][1].as_u64().unwrap_or_default() as usize;
        if !(60..=512).contains(&w) || !(16..=160).contains(&h) {
            continue;
        }
        out.running()?;
        let dir = if name.contains(['/', '\\']) {
            p.game.clone()
        } else {
            p.game.join("Picture")
        };
        let Ok(raw) = std::fs::read(child(&dir, name)?) else {
            continue;
        };
        if info["source"] != crate::raster::fingerprint(&raw) {
            continue;
        }
        let Ok(im) = decode::load_image(&raw) else {
            continue;
        };
        if (im.rgba.width, im.rgba.height) != (w, h) {
            continue;
        }
        let mut hist = [0usize; 256];
        let mut gray = Vec::with_capacity(w * h);
        for &[r, g, b, a] in &im.rgba.data {
            let v = if a < 128 {
                255
            } else {
                ((r as usize * 77 + g as usize * 150 + b as usize * 29) >> 8) as u8
            };
            hist[v as usize] += 1;
            gray.push(v)
        }
        // A large uniform light/dark field with many intermediate tones.
        let (bg, n) = hist.iter().enumerate().max_by_key(|(_, n)| *n).unwrap();
        if *n * 4 < w * h || (48..208).contains(&bg) || hist.iter().filter(|&&n| n > 0).count() < 64
        {
            continue;
        }

        if bg < 128 {
            for v in &mut gray {
                *v = 255 - *v
            }
        }
        // Isolate an icon column only at a measured, continuous blank gutter.
        // Never feed the icon into OCR as a leading digit or kana.
        let mut gap = 0;
        let mut start = 0;
        for x in 0..w * 2 / 3 {
            let dark = gray.chunks_exact(w).filter(|row| row[x] < 208).count();
            gap = if dark == 0 { gap + 1 } else { 0 };
            if gap >= 3
                && x >= 16
                && w - x >= 22
                && gray
                    .chunks_exact(w)
                    .any(|row| row[..x - gap + 1].iter().filter(|&&v| v < 180).count() >= 10)
            {
                start = x + 1;
                break;
            }
        }
        if start == 0 || w - start < 22 {
            continue;
        }
        let Some(engine) = engine.get_or_insert_with(|| {
            Language::CreateLanguage(h!("ja-JP"))
                .and_then(|language| OcrEngine::TryCreateFromLanguage(&language))
                .ok()
        }) else {
            return Ok(());
        };
        // A separate short line recognizer avoids interpreting a narrow column
        // as vertical Japanese. Require an actual blank scan line at each break.
        let mut bands = vec![];
        let mut first = None;
        for y in 0..=h {
            if y < h && gray[y * w + start..(y + 1) * w].iter().any(|v| *v < 175) {
                first.get_or_insert(y);
            } else if let Some(top) = first.take() {
                if (7..=24).contains(&(y - top)) {
                    bands.push((top, y));
                }
            }
        }
        let mut areas = vec![(0, h)];
        if bands.len() >= 2 {
            if h > w {
                areas.extend(bands)
            } else if bands[0].0 < h / 3 {
                areas.push(bands[0])
            }
        }
        let mut matches: Vec<Value> = vec![];
        for (top, bottom) in areas {
            let stripe = gray[top * w..bottom * w]
                .chunks_exact(w)
                .flat_map(|r| r[start..].iter().copied())
                .collect::<Vec<_>>();
            let width = w - start;
            let high = stripe
                .iter()
                .map(|&v| if v < 155 { 0 } else { 255 })
                .collect::<Vec<_>>();
            let mut runs = vec![];
            for (buf, scale) in [(&stripe, 3), (&stripe, 4), (&high, 3)] {
                if let Ok(list) = read(engine, buf, width, bottom - top, scale) {
                    runs.push(list);
                }
            }
            for row in runs.iter().flatten() {
                let same = |v: &Value| {
                    v["text"] == row["text"]
                        && (0..4).all(|i| {
                            v["box"][i]
                                .as_u64()
                                .unwrap()
                                .abs_diff(row["box"][i].as_u64().unwrap())
                                <= 3
                        })
                };
                if runs.iter().filter(|list| list.iter().any(same)).count() < 2 {
                    continue;
                }
                let mut v = row.clone();
                let mut area: [usize; 4] = serde_json::from_value(v["box"].clone())?;
                for (val, offset) in area.iter_mut().zip([start, top, start, top]) {
                    *val += offset;
                }
                let [l, t, r, b] = area;
                let overlaps = |box_: &Value| {
                    let a = [0, 1, 2, 3].map(|i| box_[i].as_u64().unwrap_or(0) as usize);
                    l < a[2] && a[0] < r && t < a[3] && a[1] < b
                };
                if matches.iter().any(|m| overlaps(&m["box"]))
                    || crate::project::list(&info["candidates"])
                        .iter()
                        .any(|m| overlaps(&m["box"]))
                {
                    continue;
                }
                if catalog.assets_by_resource.get(name).is_some_and(|ids| {
                    ids.iter().any(|id| {
                        let field = &catalog.layout["assets"][id];
                        let bounds = crate::photos::bounds(field);
                        overlaps(&json!(bounds))
                    })
                }) {
                    continue;
                }
                v["box"] = json!(area);
                matches.push(v);
            }
        }
        matches.sort_by_key(|v| v["box"][1].as_u64());
        if !matches.is_empty() {
            let pending=matches.iter().map(|v|json!({"state":"pending","kind":"supplemental-read","candidate":v,"box":v["box"],"reason":v["reason"]})).collect::<Vec<_>>();
            if info["candidates"].is_null() {
                info["candidates"] = json!([]);
            }
            info["candidates"].as_array_mut().unwrap().extend(matches);
            let entries = catalog.pending.entry(name.clone()).or_default();
            entries.extend(pending);
            info["schema3_pending"] = json!(entries);
        }
    }
    Ok(())
}
