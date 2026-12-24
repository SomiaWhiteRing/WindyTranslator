//! Explicit user manual actions replayed against freshly read original source.
//! No saved final row is accepted as proof. The automatic reader inventory
//! and proposals remain untouched; regenerated manual rows are separate
//! candidates for the independent native source/role/write authority.
use super::{font::LegacyFontIndex, joining, selection, types::*};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManualAction {
    pub op: String,
    #[serde(default, alias = "retire_ids")]
    pub retire_ordinals: Vec<usize>,
    #[serde(default, alias = "box")]
    pub box_px: Option<Bounds>,
    #[serde(default, alias = "value")]
    pub text: Option<String>,
    #[serde(default)]
    pub split: Option<usize>,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ManualReplay {
    pub rows: Vec<Value>,
    pub ordinals: Vec<usize>,
    pub retired_ordinals: BTreeSet<usize>,
    pub manual_ordinals: BTreeSet<usize>,
    pub protected: Vec<Bounds>,
    pub inventory: Value,
}
fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_i64() != Some(0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn valid(b: Bounds, image: &DecodedBitmap) -> bool {
    0 <= b[0]
        && b[0] < b[2]
        && b[2] <= image.rgba.width as i32
        && 0 <= b[1]
        && b[1] < b[3]
        && b[3] <= image.rgba.height as i32
}
fn contains(outer: Bounds, inner: Bounds) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}
fn union(rows: &[&Value]) -> Result<Bounds> {
    let first = rows.first().context("请选择要替换的整项")?;
    let mut b = selection::bounds(first)?;
    for r in &rows[1..] {
        let q = selection::bounds(r)?;
        b[0] = b[0].min(q[0]);
        b[1] = b[1].min(q[1]);
        b[2] = b[2].max(q[2]);
        b[3] = b[3].max(q[3]);
    }
    Ok(b)
}
fn box_of(v: &Value) -> Result<Bounds> {
    Ok(serde_json::from_value(v["box"].clone())?)
}
fn update_review(inventory: &mut Value, new_rows: &[Value]) -> Result<()> {
    let boxes = new_rows
        .iter()
        .map(selection::bounds)
        .collect::<Result<Vec<_>>>()?;
    if let Some(old) = inventory["candidates"].as_array() {
        let left = old
            .iter()
            .filter_map(|c| match box_of(c) {
                Ok(b) if boxes.iter().any(|a| selection::overlaps(*a, b)) => None,
                _ => Some(c.clone()),
            })
            .collect::<Vec<_>>();
        if left.is_empty() {
            inventory
                .as_object_mut()
                .context("源图库存无效")?
                .remove("candidates");
        } else {
            inventory["candidates"] = Value::Array(left);
        }
    }
    Ok(())
}
fn preserve_prior_readings(rows: &mut Vec<Value>, prior: &[&Value]) -> Result<()> {
    let mut ordered = prior.to_vec();
    ordered.sort_by_key(|r| {
        (
            r["y"].as_i64().unwrap_or_default(),
            r["x"].as_i64().unwrap_or_default(),
        )
    });
    let mut old = String::new();
    for r in ordered {
        old.push_str(&selection::reading(r)?.replace('\n', ""));
    }
    let mut new = String::new();
    for r in rows.iter() {
        new.push_str(&selection::reading(r)?.replace('\n', ""));
    }
    // Original SourceEdit.select reuses the actual prior reading on the same
    // number of physical cells, keeping intentional approved literal changes.
    if old != new && old.chars().count() == new.chars().count() {
        let mut chars = old.chars();
        for r in rows.iter_mut() {
            let value = selection::reading(r)?
                .chars()
                .map(|c| {
                    if c == '\n' {
                        Ok('\n')
                    } else {
                        chars.next().context("请核对原文")
                    }
                })
                .collect::<Result<String>>()?;
            *r = selection::correct(r, &value)?;
        }
    }
    Ok(())
}
/// Replay against one current, source-identity-verified resource. Ordinals
/// identify the actual current raw scanner rows, including pending fields.
/// Every inserted (or corrected) manual proposal gets a monotonically
/// appended ordinal; original raw fields are never rewritten. The caller
/// must separately authenticate original bytes, current project frame/role
/// inventory, and every resulting native source/write certificate.
pub(crate) fn replay(
    name: &str,
    image: &DecodedBitmap,
    info: &Value,
    raw: &[Value],
    raw_ordinals: &[usize],
    actions: &[ManualAction],
    tables: &SystemTables,
    index: &LegacyFontIndex,
    modules: &Path,
    known_protected: &[Bounds],
) -> Result<ManualReplay> {
    ensure!(!name.is_empty() && info.is_object(), "源图库存无效");
    if let Some(size) = info.get("size") {
        ensure!(
            size == &serde_json::json!([image.rgba.width, image.rgba.height]),
            "原图尺寸已经变化"
        );
    }
    ensure!(
        raw.iter().all(|r| r["file"].as_str() == Some(name)),
        "原文字段不属于当前原图"
    );
    ensure!(
        known_protected.iter().all(|&b| valid(b, image)),
        "原图保护区超出范围"
    );
    ensure!(
        raw.len() == raw_ordinals.len() && raw_ordinals.windows(2).all(|o| o[0] < o[1]),
        "原文字段编号无效"
    );
    ensure!(
        !present(&info["issue"]) || actions.is_empty(),
        "这张图片暂时无法添加文字"
    );
    // Preserve the complete original review evidence separately from the old
    // UI list. The old list deliberately removes overlapping hints after
    // manual selection; that overlap alone is not a new physical owner.
    let blocking_reviews = info["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["blocking"] == true)
        .filter_map(|v| box_of(v).ok().filter(|&b| valid(b, image)))
        .collect::<Vec<_>>();
    let mut active = raw_ordinals
        .iter()
        .copied()
        .zip(raw.iter().cloned())
        .collect::<BTreeMap<_, _>>();
    let mut next = raw_ordinals
        .last()
        .map(|n| n.checked_add(1).context("字段编号溢出"))
        .transpose()?
        .unwrap_or(0);
    let mut retired = BTreeSet::new();
    let mut manual = BTreeSet::new();
    let mut protected = known_protected.to_vec();
    let mut inventory = info.clone();
    for action in actions {
        let requested = action
            .retire_ordinals
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        ensure!(
            requested.len() == action.retire_ordinals.len(),
            "重复字段编号"
        );
        let prior = action
            .retire_ordinals
            .iter()
            .map(|i| active.get(i).context("要替换的字段不存在"))
            .collect::<Result<Vec<_>>>()?;
        if let Some(b) = action.box_px {
            ensure!(valid(b, image), "选区超出原图");
        }
        let mut new_rows = match action.op.as_str() {
            "remove" | "delete" => {
                ensure!(
                    !prior.is_empty()
                        && action.text.is_none()
                        && action.split.is_none()
                        && action.box_px.is_none(),
                    "请选择要移除的字段"
                );
                vec![]
            }
            "protect" => {
                ensure!(
                    prior.is_empty() && action.text.is_none() && action.split.is_none(),
                    "保护区操作无效"
                );
                let b = action.box_px.context("请选择保护区")?;
                for r in active.values() {
                    ensure!(
                        !selection::overlaps(b, selection::bounds(r)?),
                        "保护区与原文重叠"
                    );
                }
                if let Some(old) = inventory["candidates"].as_array() {
                    let left = old
                        .iter()
                        .filter(|c| !box_of(c).is_ok_and(|inner| contains(b, inner)))
                        .cloned()
                        .collect::<Vec<_>>();
                    inventory["candidates"] = Value::Array(left);
                }
                if !protected.contains(&b) {
                    protected.push(b);
                }
                continue;
            }
            "correct" => {
                ensure!(
                    action.split.is_none() && prior.len() <= 1,
                    "请选择要校正的字段"
                );
                let value = action.text.as_deref().context("请核对原文")?;
                if let Some(r) = prior.first() {
                    if let Some(b) = action.box_px {
                        ensure!(contains(b, selection::bounds(r)?), "请选择要替换的整项");
                    }
                    let changed = selection::correct(r, value)?;
                    if changed == **r {
                        continue;
                    }
                    vec![changed]
                } else {
                    let b = action.box_px.context("请选择要校正的原文")?;
                    ensure!(
                        inventory["candidates"]
                            .as_array()
                            .is_some_and(|v| v.iter().any(|c| box_of(c).is_ok_and(|q| q == b))),
                        "选区不是当前可校对的原文疑点"
                    );
                    let mut proposals = selection::prove_selection(
                        image, &inventory, b, tables, None, None, &protected, index, modules,
                    )?;
                    ensure!(proposals.len() == 1, "请先核对原图与帧");
                    vec![selection::correct(&proposals.remove(0), value)?]
                }
            }
            "add" | "select" | "replace" | "split" | "merge" => {
                let regroup = matches!(action.op.as_str(), "split" | "merge");
                if action.op == "add" {
                    ensure!(prior.is_empty(), "请选择要替换的整项");
                }
                if action.op == "replace" {
                    ensure!(!prior.is_empty(), "请选择要替换的整项");
                }
                if action.op == "split" {
                    ensure!(
                        prior.len() == 1 && action.split.is_some() && action.text.is_none(),
                        "请在两行或两个字之间拆分"
                    );
                }
                if action.op == "merge" {
                    ensure!(
                        prior.len() >= 2 && action.split.is_none() && action.text.is_none(),
                        "请选择要合并的整项"
                    );
                    ensure!(
                        !prior.iter().any(|r| present(&r["preserve_left_margin"])),
                        "不能跨越预留栏位"
                    );
                }
                let b = if regroup {
                    let union = union(&prior)?;
                    ensure!(
                        action.box_px.is_none_or(|v| v == union),
                        "请选择要替换的整项"
                    );
                    union
                } else {
                    let b = action.box_px.context("请选择原图文字")?;
                    for r in &prior {
                        ensure!(contains(b, selection::bounds(r)?), "请选择要替换的整项");
                    }
                    b
                };
                let mut rows = selection::prove_selection(
                    image,
                    &inventory,
                    b,
                    tables,
                    action.split,
                    action.text.as_deref(),
                    &protected,
                    index,
                    modules,
                )?;
                if !prior.is_empty() {
                    preserve_prior_readings(&mut rows, &prior)?;
                }
                rows
            }
            _ => anyhow::bail!("不支持的手工操作"),
        };
        if matches!(action.op.as_str(), "remove" | "delete") {
            // Retired original source pixels are no longer owned by a
            // translation. Keep their entire measured slots protected from
            // another field's destination overflow. Regroup/split replace
            // an owner with newly proven owners, so do not reserve them here.
            for old in &prior {
                let b = selection::bounds(old)?;
                if !protected.contains(&b) {
                    protected.push(b);
                }
            }
        }
        // Transaction remains local until all actual source proposals satisfy
        // these original edit/role conditions. No neighboring field is retired
        // implicitly and the selection rectangle never authorizes a pixel.
        let mut survivors = active
            .iter()
            .filter(|(i, _)| !requested.contains(i))
            .map(|(_, r)| selection::bounds(r))
            .collect::<Result<Vec<_>>>()?;
        for r in &mut new_rows {
            r["file"] = name.into();
            // Fresh namespaced picture_id is assigned from the append ordinal by the
            // catalog gate, not copied from any previously corrected row.
            if let Some(v) = r.as_object_mut() {
                v.remove("picture_id");
            }
            let b = selection::bounds(r)?;
            ensure!(valid(b, image), "选区超出原图");
            ensure!(
                !survivors.iter().any(|&q| selection::overlaps(b, q)),
                "选区与其他译项重叠，请先选择要替换的整项"
            );
            ensure!(
                !protected.iter().any(|&q| selection::overlaps(b, q)),
                "原文触及保护区"
            );
            if present(&info["controls"]) {
                ensure!(
                    info["controls"]
                        .as_array()
                        .is_some_and(|v| v.iter().any(|x| x == &r["limits"])),
                    "仅可修改已核对的按钮文字"
                );
            }
            survivors.push(b);
        }
        update_review(&mut inventory, &new_rows)?;
        for &i in &requested {
            active.remove(&i);
            manual.remove(&i);
            retired.insert(i);
        }
        for r in new_rows {
            let id = next;
            next = next.checked_add(1).context("字段编号溢出")?;
            ensure!(active.insert(id, r).is_none(), "字段编号冲突");
            manual.insert(id);
        }
    }
    // Old edit commit requires every newly entered reading to be resolved.
    // Raw automatic inventory/candidates remain separate diagnostic evidence.
    for (&i, r) in &active {
        if manual.contains(&i) {
            ensure!(
                !r["text"].as_str().unwrap_or("").contains(joining::UNKNOWN),
                "请核对空方框处的原文"
            );
        }
    }
    // Only a currently active, freshly proved manual rectangle which
    // completely contains the original blocking review can discharge that
    // review's post-reader protection. A partial overlap (including two
    // separate split fields) may change the old UI list but proves no
    // independent ownership of the still unresolved original area. Removing
    // the manual owner on a later replay automatically restores protection.
    let manual_bounds = active
        .iter()
        .filter(|(i, _)| manual.contains(i))
        .map(|(_, r)| selection::bounds(r))
        .collect::<Result<Vec<_>>>()?;
    for b in blocking_reviews {
        if !manual_bounds.iter().any(|&m| contains(m, b)) && !protected.contains(&b) {
            protected.push(b);
        }
    }
    let (ordinals, rows) = active.into_iter().unzip();
    Ok(ManualReplay {
        rows,
        ordinals,
        retired_ordinals: retired,
        manual_ordinals: manual,
        protected,
        inventory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy_picture::{font::glyph_cells, recognition};
    use serde_json::json;
    fn matrix(v: &Value) -> Matrix<u8> {
        let rows: Vec<Vec<u8>> = serde_json::from_value(v.clone()).unwrap();
        Matrix::new(
            rows[0].len(),
            rows.len(),
            rows.into_iter().flatten().collect(),
        )
        .unwrap()
    }
    fn bitmap(c: &Value) -> DecodedBitmap {
        let indices = matrix(&c["pixels"]);
        let palette: Vec<Rgb> = serde_json::from_value(c["palette"].clone()).unwrap();
        DecodedBitmap {
            mode: Mode::P,
            rgba: Matrix::new(
                indices.width,
                indices.height,
                indices
                    .data
                    .iter()
                    .map(|&i| {
                        let [r, g, b] = palette[i as usize];
                        [r, g, b, 255]
                    })
                    .collect(),
            )
            .unwrap(),
            indices: Some(indices),
            palette,
            transparency: Transparency::None,
        }
    }
    fn native(image: &DecodedBitmap) -> Result<crate::legacy_picture::native_source::SourceRaster> {
        let indices = image.indices.as_ref().context("actual indexed fixture")?;
        let mut bytes = vec![];
        {
            let mut encoder =
                png::Encoder::new(&mut bytes, indices.width as u32, indices.height as u32);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(image.palette.iter().flatten().copied().collect::<Vec<_>>());
            encoder.write_header()?.write_image_data(&indices.data)?;
        }
        crate::legacy_picture::native_source::SourceRaster::from_bytes(bytes)
    }
    fn independent_native_proof(image: &DecodedBitmap, row: &Value) -> Result<()> {
        use crate::legacy_picture::{
            native_source_types::Rect,
            write_gate,
            write_proof::{self, FieldFrame},
        };
        let native = native(image)?;
        let id = native.identity("fresh.png");
        let proof = write_proof::verify_field_native(&native, &id, row, FieldFrame::Whole, &[])?;
        write_gate::verify_source_effect_closure(&native, &proof, row)?;
        assert!(
            proof.primary.data.iter().any(|&v| v),
            "physical manual source ink"
        );
        let b = proof.bounds;
        let role = Rect::new(b.left, b.top, b.right, b.bottom);
        // An independent actual protected owner can never become manual
        // writeable simply because the original user selected the rectangle.
        if let Ok(guarded) =
            write_proof::verify_field_native(&native, &id, row, FieldFrame::Whole, &[role])
        {
            assert!(!guarded.allowed.data.iter().any(|&v| v));
        }
        let wrong = native.identity("another.png");
        assert!(
            write_proof::verify_field_native(&native, &wrong, row, FieldFrame::Whole, &[]).is_err()
        );
        Ok(())
    }
    fn action(
        op: &str,
        ids: &[usize],
        box_px: Option<Bounds>,
        text: Option<&str>,
        split: Option<usize>,
    ) -> ManualAction {
        ManualAction {
            op: op.into(),
            retire_ordinals: ids.to_vec(),
            box_px,
            text: text.map(str::to_owned),
            split,
        }
    }
    #[test]
    #[ignore = "requires explicit original f788 selection fixture on actual licensed bitmap cells"]
    fn manual_replay_actual_source_stable_ordinals_roles_and_source_proof() -> Result<()> {
        let file = std::env::var_os("WINDY_LEGACY_SELECTION_ORACLE")
            .context("actual original selection fixture")?;
        let data: Value = serde_json::from_reader(std::fs::File::open(file)?)?;
        let cases = data["cases"].as_array().unwrap();
        let c = cases.iter().find(|a| a["name"] == "whole").unwrap();
        let image = bitmap(c);
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
        let cells = glyph_cells(&modules, None)?
            .into_iter()
            .filter(|c| c.face == 0)
            .collect::<Vec<_>>();
        let idx = LegacyFontIndex::from_cells(&cells);
        let tables = SystemTables::default();
        let mut review = vec![];
        let (scale, mut raw) =
            recognition::recognize(&image, &tables, false, None, Some(&mut review), &idx)?
                .context("actual fresh old automatic input")?;
        assert_eq!(raw.len(), 1);
        for r in &mut raw {
            r["file"] = "fresh.png".into();
            r["scale"] = scale.into();
        }
        let initial = raw.clone();
        let info = json!({"size":[image.rgba.width,image.rgba.height],"candidates":review});
        let b = selection::bounds(&raw[0])?;
        let actions = vec![
            action("split", &[7], Some(b), None, Some(2)),
            action("merge", &[8, 9], Some(b), None, None),
            action("correct", &[10], None, Some("確認項選"), None),
            action("correct", &[11], None, Some("確認項選"), None), // exact no-op
        ];
        let run = |actions: &[ManualAction], roles: &[Bounds], info: &Value| {
            replay(
                "fresh.png",
                &image,
                info,
                &raw,
                &[7],
                actions,
                &tables,
                &idx,
                &modules,
                roles,
            )
        };
        let actual = run(&actions, &[], &info)?;
        assert_eq!(actual.ordinals, vec![11]);
        assert_eq!(actual.retired_ordinals, BTreeSet::from([7, 8, 9, 10]));
        assert_eq!(actual.manual_ordinals, BTreeSet::from([11]));
        assert!(
            actual.protected.is_empty(),
            "regroup must not protect its newly proved ownership"
        );

        assert_eq!(selection::reading(&actual.rows[0])?, "確認項選");
        assert_eq!(selection::bounds(&actual.rows[0])?, b);
        independent_native_proof(&image, &actual.rows[0])?;
        assert_eq!(raw, initial, "raw reader proposal modified");
        assert_eq!(
            actual,
            run(&actions, &[], &info)?,
            "deterministic replay from current source"
        );
        // Real role boundary is independent from user's editable rectangle.
        for invalid in [
            vec![action("correct", &[7], None, Some("確認項選"), None)],
            vec![action("split", &[7], Some(b), None, Some(2))],
        ] {
            assert!(run(&invalid, &[b], &info).is_err());
        }
        assert!(run(
            &[action("correct", &[99], None, Some("確認項選"), None)],
            &[],
            &info
        )
        .is_err());
        assert!(run(&[action("remove", &[7, 7], None, None, None)], &[], &info).is_err());
        assert!(run(
            &[action("add", &[], Some([-1, 0, 8, 8]), None, None)],
            &[],
            &info
        )
        .is_err());
        assert!(run(&[action("add", &[], Some(b), None, None)], &[], &info).is_err());
        assert!(run(&[action("protect", &[], Some(b), None, None)], &[], &info).is_err());
        let mut blocked = info.clone();
        blocked["controls"] = json!([[0, 0, 2, 2]]);
        assert!(run(
            &[action("correct", &[7], None, Some("確認項選"), None)],
            &[],
            &blocked
        )
        .is_err());
        let removed_only = run(&[action("remove", &[7], None, None, None)], &[], &info)?;
        assert!(
            removed_only.rows.is_empty() && removed_only.protected.contains(&b),
            "unowned retired source slot remains protected"
        );
        let removed = run(
            &[
                action("remove", &[7], None, None, None),
                action("protect", &[], Some(b), None, None),
            ],
            &[],
            &info,
        )?;
        assert!(removed.rows.is_empty());
        assert!(removed.protected.contains(&b));
        assert!(removed.retired_ordinals.contains(&7));
        // Actual original partial strokes: supplied manual reading is old
        // shape proof, not an inferred glyph. Extra-stroke negative remains.
        for (name, positive) in [
            ("literal-damaged-cell", true),
            ("literal-extra-stroke", false),
        ] {
            let c = cases.iter().find(|a| a["name"] == name).unwrap();
            let im = bitmap(c);
            let b: Bounds = serde_json::from_value(c["box"].clone())?;
            let a = action("add", &[], Some(b), c["text"].as_str(), None);
            let mut review = vec![];
            let raw = recognition::recognize(&im, &tables, false, None, Some(&mut review), &idx)?;
            assert!(
                raw.is_none(),
                "actual old damaged automatic recognition should remain pending"
            );
            let info = json!({"size":[im.rgba.width,im.rgba.height],"candidates":review});
            let out = replay(
                "fresh.png",
                &im,
                &info,
                &[],
                &[],
                &[a.clone()],
                &tables,
                &idx,
                &modules,
                &[],
            );
            assert_eq!(out.is_ok(), positive, "{name}");
            if let Ok(out) = out {
                assert_eq!(out.manual_ordinals, BTreeSet::from([0]));
                assert_eq!(selection::reading(&out.rows[0])?, "確認項選");
                independent_native_proof(&im, &out.rows[0])?;
                let old = info["candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["blocking"] == true)
                    .unwrap();
                let old_box = box_of(old)?;
                assert!(contains(selection::bounds(&out.rows[0])?, old_box));
                assert!(
                    !out.protected.contains(&old_box),
                    "complete actual user proof discharges exact original review"
                );
                let split = action("add", &[], Some(b), c["text"].as_str(), Some(2));
                let partial = replay(
                    "fresh.png",
                    &im,
                    &info,
                    &[],
                    &[],
                    &[split],
                    &tables,
                    &idx,
                    &modules,
                    &[],
                )?;
                assert_eq!(partial.rows.len(), 2);
                assert!(partial
                    .rows
                    .iter()
                    .all(|r| !contains(selection::bounds(r).unwrap(), old_box)));
                assert!(partial.protected.contains(&old_box),"partial old review remains physically protected even after original UI list removed the hints");
                assert!(partial.inventory["candidates"].is_null());
                let deleted = replay(
                    "fresh.png",
                    &im,
                    &info,
                    &[],
                    &[],
                    &[a, action("remove", &[0], None, None, None)],
                    &tables,
                    &idx,
                    &modules,
                    &[],
                )?;
                assert!(
                    deleted.rows.is_empty() && deleted.protected.contains(&old_box),
                    "removing manual owner restores original unresolved review"
                );
            }
        }
        Ok(())
    }
}
