//! Event and database traversal for JSON (MV/MZ) and Marshal (VX Ace).
use super::*;
mod mvmz;
mod vxace;
use crate::marshal;
use std::{collections::BTreeMap, fs};
struct Field {
    addresses: Vec<String>,
    marker: String,
    text: String,
}
#[derive(Default)]
struct Script {
    raw: String,
    fields: Vec<Field>,
}
impl Script {
    fn add(&mut self, marker: &str, values: Vec<(String, String)>) {
        if values.is_empty() {
            return;
        }
        let mut text = values
            .iter()
            .map(|v| v.1.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            return;
        }
        let multi = matches!(marker, "Message" | "ScrollText" | "Choice");
        if !multi {
            text = text.replace('\n', "\\n");
        }
        if text.lines().any(|line| line.trim() == "##") {
            return;
        }
        self.raw.push_str(&format!("#{marker}#\n{text}\n"));
        if multi {
            self.raw.push_str("##\n");
        }
        if marker == "Choice" {
            for (path, v) in values {
                if !v.trim().is_empty() {
                    self.fields.push(Field {
                        addresses: vec![path],
                        marker: marker.into(),
                        text: v.trim().into(),
                    });
                }
            }
        } else {
            self.fields.push(Field {
                addresses: values.into_iter().map(|v| v.0).collect(),
                marker: marker.into(),
                text: if multi {
                    text.trim_end_matches('\n').into()
                } else {
                    text.trim().into()
                },
            });
        }
    }
    fn single(&mut self, doc: &Value, path: &str, marker: &str) {
        if let Some(t) = doc
            .pointer(path)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            self.add(marker, vec![(path.into(), t.into())]);
        }
    }
    fn commands(&mut self, doc: &Value, path: &str) {
        let Some(items) = doc.pointer(path).and_then(Value::as_array) else {
            return;
        };
        let mut i = 0;
        while i < items.len() {
            let c = &items[i];
            let code = c["code"].as_u64().unwrap_or_default();
            let args = &c["parameters"];
            if code == 101 {
                let face = s(&args[0]);
                let index = args[1].as_u64().unwrap_or(0);
                if face.is_empty() {
                    self.raw.push_str("{{ Select Face Graphic: Erase }}\n");
                } else {
                    self.raw
                        .push_str(&format!("{{{{ Select Face Graphic: {face}, {index} }}}}\n"));
                }
                self.single(doc, &format!("{path}/{i}/parameters/4"), "SpeakerName");
            } else if code == 401 || code == 405 {
                let mut body = vec![];
                while i < items.len() && items[i]["code"] == code {
                    body.push((
                        format!("{path}/{i}/parameters/0"),
                        s(&items[i]["parameters"][0]).to_owned(),
                    ));
                    i += 1;
                }
                self.add(if code == 401 { "Message" } else { "ScrollText" }, body);
                continue;
            } else if code == 102 {
                let choices = list(&args[0])
                    .iter()
                    .enumerate()
                    .map(|(j, v)| (format!("{path}/{i}/parameters/0/{j}"), s(v).into()))
                    .collect();
                self.add("Choice", choices);
            } else if matches!(code, 320 | 324 | 325) {
                self.single(
                    doc,
                    &format!("{path}/{i}/parameters/1"),
                    match code {
                        320 => "Name",
                        324 => "Nickname",
                        _ => "Profile",
                    },
                );
            }
            i += 1;
        }
    }
}
fn entries(v: &Value) -> Vec<(String, &Value)> {
    if let Some(items) = v.as_array() {
        items
            .iter()
            .enumerate()
            .map(|(i, o)| (i.to_string(), o))
            .collect()
    } else {
        map(v).map(|(k, o)| (k.clone(), o)).collect()
    }
}
fn collect(stem: &str, doc: &Value) -> Option<(String, Script)> {
    let mut out = Script::default();
    let name = if stem.starts_with("Map") && stem[3..].parse::<u32>().is_ok()
        || matches!(stem, "CommonEvents" | "Troops")
    {
        let map = stem.starts_with("Map");
        let (rows, prefix) = if map {
            (&doc["events"], "/events")
        } else {
            (doc, "")
        };
        for (index, event) in entries(rows) {
            if !event.is_object() {
                continue;
            }
            out.raw.push_str(&format!("*****Entry{index}*****\n"));
            let path = format!("{prefix}/{index}");
            if stem == "CommonEvents" {
                out.raw.push_str("-----Page1-----\n");
                out.commands(doc, &format!("{path}/list"));
            } else {
                for (j, _) in entries(&event["pages"]) {
                    out.raw.push_str(&format!(
                        "-----Page{}-----\n",
                        j.parse::<usize>().unwrap_or_default() + 1
                    ));
                    out.commands(doc, &format!("{path}/pages/{j}/list"));
                }
            }
        }
        format!("{stem}.txt")
    } else {
        if stem == "System" {
            out.single(doc, "/gameTitle", "GameTitle");
            out.single(doc, "/currencyUnit", "CurrencyUnit");
            for key in [
                "elements",
                "skillTypes",
                "weaponTypes",
                "armorTypes",
                "equipTypes",
            ] {
                for (i, _) in entries(&doc[key]) {
                    out.single(doc, &format!("/{key}/{i}"), key);
                }
            }
            for (k, values) in map(&doc["terms"]) {
                for (i, _) in entries(values) {
                    out.single(doc, &format!("/terms/{k}/{i}"), k);
                }
            }
        } else if matches!(
            stem,
            "Actors"
                | "Classes"
                | "Items"
                | "Skills"
                | "Weapons"
                | "Armors"
                | "Enemies"
                | "States"
                | "MapInfos"
        ) {
            for (i, r) in entries(doc) {
                if !r.is_object() {
                    continue;
                }
                out.raw.push_str(&format!("*****Entry{i}*****\n"));
                for field in [
                    "name",
                    "nickname",
                    "profile",
                    "description",
                    "message1",
                    "message2",
                    "message3",
                    "message4",
                ] {
                    let marker = field[..1].to_uppercase() + &field[1..];
                    out.single(doc, &format!("/{i}/{field}"), &marker);
                }
            }
        } else {
            return None;
        }
        format!("Database/{stem}/{stem}.txt")
    };
    (!out.fields.is_empty()).then_some((name, out))
}
fn database(p: &Paths, export: bool, out: &Events) -> Result<()> {
    match p.engine {
        Engine::Mv => mvmz::database(p, export, out),
        Engine::Vx => vxace::database(p, export, out),
        _ => bail!("该工程不支持此操作"),
    }
}
pub fn task(name: &str, p: &Paths, modules: &Path, out: &Events) -> Result<()> {
    if p.engine == Engine::Wolf {
        return crate::wolf::task(name, p, modules, out);
    }
    match name {
        "rename" | "initialize" => out.status("无需执行"),
        "export" | "import" => database(p, name == "export", out)?,
        _ => bail!("该工程不支持此操作"),
    }
    Ok(())
}
