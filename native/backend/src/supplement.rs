use super::*;
use std::collections::BTreeMap;
pub fn merge(src: &str, records: &Value) -> String {
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = src.lines().map(str::to_owned).collect::<Vec<_>>();
    for rec in list(records) {
        let (anchor, header, tag, value) = (s(&rec[0]), s(&rec[1]), s(&rec[2]), s(&rec[3]));
        let pos = if anchor.is_empty() {
            0
        } else {
            lines
                .iter()
                .position(|l| l.starts_with(anchor))
                .map(|i| i + 1)
                .unwrap_or_else(|| {
                    lines.push(header.into());
                    lines.len()
                })
        };
        let marker = format!("#{tag}#");
        if lines.get(pos) == Some(&marker) {
            if let Some(next) = lines.get_mut(pos + 1) {
                if next.trim().is_empty() {
                    *next = value.into();
                }
            }
        } else {
            lines.splice(pos..pos, [marker, value.into(), String::new()]);
        }
    }
    lines.join(nl) + nl
}
pub fn apply(p: &Paths, kinds: &[String]) -> Result<()> {
    let _lock = p.lock()?;
    let path = p.work.join("extraction_inventory.json");
    let mut inv = object(&path)?;
    ensure!(inv["origin"][0] == p.key, "提取清单与游戏路径不匹配");
    let mut source = object(&p.source)?;
    let mut changes = BTreeMap::new();
    for kind in kinds {
        for (name, records) in map(&inv["missing"][kind]) {
            for folder in [p.game.join("StringScripts_Origin"), p.scripts.clone()] {
                let f = child(&folder, name)?;
                let raw = if f.exists() {
                    std::fs::read_to_string(&f)?
                } else {
                    String::new()
                };
                changes.insert(f, merge(&raw, records).into_bytes());
            }
            for r in list(records) {
                let text = s(&r[3]);
                if source[name].get(text).is_none() {
                    source[name][text] = json!({"text_to_translate":scripts::katakana(text),"original_marker":r[2],"speaker_id":"SYSTEM"});
                }
            }
        }
        if let Some(obj) = inv["missing"].as_object_mut() {
            obj.remove(kind);
        }
    }
    changes.insert(path, serde_json::to_vec_pretty(&inv)?);
    changes.insert(p.source.clone(), serde_json::to_vec_pretty(&source)?);
    commit(changes)
}
pub fn inventory(p: &Paths, dir: &Path, scope: &Value) -> Result<Value> {
    let mut inv = json!({"origin":[p.key,0],"maps":{},"missing":{}});
    let doc = object(&dir.join("inventory.json"))?;
    for (name, text) in map(&doc) {
        let n = name.replace('\\', "/").to_lowercase();
        let (kind, tag) = match n.as_str() {
            "database/maptree.txt" => ("map_names", "Name"),
            "database/switches.txt" => ("switch_names", ""),
            "database/variables.txt" => ("variable_names", ""),
            "database/troops.txt" => ("troop_names", "TroopName"),
            _ if n.starts_with("map") => ("map_event_names", "EventName"),
            _ if n.starts_with("database/commons/common") => {
                ("common_event_names", "CommonEventName")
            }
            _ => continue,
        };
        let mut anchor = "";
        let lines = s(text).lines().collect::<Vec<_>>();
        for row in lines.windows(2) {
            if row[0].starts_with("*****") {
                anchor = row[0];
            }
            let Some(marker) = row[0].strip_prefix('#').and_then(|v| v.strip_suffix('#')) else {
                continue;
            };
            if marker != tag && !(tag.is_empty() && marker.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let value = row[1].trim();
            if value.is_empty() {
                continue;
            }
            if kind == "map_names" {
                if let Ok(id) = anchor
                    .trim_matches('*')
                    .trim_start_matches("Entry")
                    .parse::<usize>()
                {
                    inv["maps"][format!("map{id:04}.txt")] = value.into();
                }
            }
            if scope[kind] != true {
                let items = &mut inv["missing"][kind][name];
                if !items.is_array() {
                    *items = json!([]);
                }
                items
                    .as_array_mut()
                    .unwrap()
                    .push(json!([anchor, anchor, marker, value]));
            }
        }
    }
    Ok(inv)
}
