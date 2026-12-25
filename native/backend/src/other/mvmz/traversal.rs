use super::*;
use regex::Regex;
use std::sync::LazyLock;

fn map_id(stem: &str) -> Option<u32> {
    stem.strip_prefix("Map")
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()
}
pub(super) fn supported(stem: &str) -> bool {
    map_id(stem).is_some()
        || matches!(
            stem,
            "MapInfos"
                | "CommonEvents"
                | "Troops"
                | "System"
                | "Actors"
                | "Classes"
                | "Skills"
                | "Items"
                | "Weapons"
                | "Armors"
                | "Enemies"
                | "States"
        )
}
fn plain(
    plan: &mut Plan,
    file: &str,
    i: usize,
    id: String,
    marker: &str,
    ptr: String,
    value: &Value,
) {
    if let Some(s) = value.as_str() {
        plan.add(
            file,
            Field {
                source: i,
                id,
                marker: marker.into(),
                current: normalized(s),
                eligible: true,
                dest: Dest::Plain(ptr),
            },
        )
    }
}
fn note(
    plan: &mut Plan,
    file: &str,
    i: usize,
    id: String,
    marker: &str,
    ptr: String,
    raw: &Value,
    tags: &[&str],
    name_pop: bool,
    all: bool,
) {
    let Some(src) = raw.as_str() else { return };
    for &tag in tags {
        if let Some(span) = plugin::tag_span(src, tag, name_pop) {
            let current = normalized(&src[span]);
            plan.add(
                file,
                Field {
                    source: i,
                    id,
                    marker: marker.into(),
                    eligible: all || plugin::jp(&current),
                    current,
                    dest: Dest::Tag {
                        ptr,
                        tag: tag.into(),
                        name_pop,
                    },
                },
            );
            break;
        }
    }
}
pub(super) fn data(plan: &mut Plan, i: usize, stem: &str, active: &BTreeSet<String>) -> Result<()> {
    // Collect the read view without copying a potentially massive tile/event data
    // array. The payload is restored before imports are ever applied.
    let mut input = Value::Null;
    if let Payload::Json { value, .. } = &mut plan.docs[i].content {
        std::mem::swap(value, &mut input)
    }
    let d = &input;
    let map = map_id(stem);
    let db = format!("Database/{stem}/{stem}.txt");
    let events = format!("{stem}.txt");
    if let Some(id) = map {
        let file = "Database/MapDisplayNames/MapDisplayNames.txt";
        plan.head(file, format!("*****Entry{id}*****"));
        plain(
            plan,
            file,
            i,
            format!("{stem}.json:displayName"),
            "Name",
            "/displayName".into(),
            &d["displayName"],
        );
    }
    if map.is_some() || matches!(stem, "CommonEvents" | "Troops") {
        let rows = if map.is_some() { &d["events"] } else { d };
        for (key, e) in entries(rows) {
            if !e.is_object() {
                continue;
            }
            let id = e["id"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| key.clone());
            let p = if map.is_some() {
                format!("/events/{}", ptr_key(&key))
            } else {
                format!("/{}", ptr_key(&key))
            };
            let stable = format!("{stem}.json:events:{id}");
            plan.head(&events, format!("*****Entry{id}*****"));
            if map.is_some() && active.contains("TMNamePop") {
                note(
                    plan,
                    &events,
                    i,
                    format!("{stable}:note:namePop"),
                    "EventNote_TMNamePop_namePop",
                    format!("{p}/note"),
                    &e["note"],
                    &["namePop"],
                    true,
                    true,
                );
            }
            if stem == "CommonEvents" {
                plan.head(&events, "-----Page1-----".into());
                commands(
                    plan,
                    &events,
                    i,
                    &format!("{p}/list"),
                    &format!("{stable}:common"),
                    &e["list"],
                    active,
                );
            } else {
                for (j, page) in entries(&e["pages"]) {
                    plan.head(
                        &events,
                        format!("-----Page{}-----", j.parse::<u64>().unwrap_or(0) + 1),
                    );
                    commands(
                        plan,
                        &events,
                        i,
                        &format!("{p}/pages/{}/list", ptr_key(&j)),
                        &format!("{stable}:pages:{j}"),
                        &page["list"],
                        active,
                    );
                }
            }
        }
    } else if stem == "System" {
        for (key, marker) in [("gameTitle", "GameTitle"), ("currencyUnit", "CurrencyUnit")] {
            plain(
                plan,
                &db,
                i,
                format!("System.json:{key}"),
                marker,
                format!("/{key}"),
                &d[key],
            )
        }
        for key in [
            "elements",
            "skillTypes",
            "weaponTypes",
            "armorTypes",
            "equipTypes",
        ] {
            for (n, value) in entries(&d[key]) {
                plain(
                    plan,
                    &db,
                    i,
                    format!("System.json:{key}:{n}"),
                    key,
                    format!("/{key}/{}", ptr_key(&n)),
                    value,
                )
            }
        }
        for (k, group) in super::super::map(&d["terms"]) {
            for (n, value) in entries(group) {
                plain(
                    plan,
                    &db,
                    i,
                    format!("System.json:terms.{k}:{n}"),
                    k,
                    format!("/terms/{}/{}", ptr_key(k), ptr_key(&n)),
                    value,
                )
            }
        }
    } else {
        for (n, e) in entries(d) {
            if !e.is_object() {
                continue;
            }
            let row = e["id"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| n.clone());
            plan.head(&db, format!("*****Entry{row}*****"));
            for k in [
                "name",
                "nickname",
                "profile",
                "description",
                "message1",
                "message2",
                "message3",
                "message4",
            ] {
                plain(
                    plan,
                    &db,
                    i,
                    format!("{stem}.json:{row}:{k}"),
                    &(k[..1].to_uppercase() + &k[1..]),
                    format!("/{}/{k}", ptr_key(&n)),
                    &e[k],
                )
            }
            let desc = matches!(stem, "Skills" | "Items" | "Weapons" | "Armors")
                && active.contains("DescriptionExtend");
            let state = stem == "States" && active.contains("Mano_StateWindowOnBattle");
            if desc || state {
                let (m, tags): (&str, &[&str]) = if desc {
                    ("Note_ExtendDescription", &["拡張説明", "ExtendDesc"])
                } else {
                    ("Note_StateDescription", &["説明"])
                };
                note(
                    plan,
                    &db,
                    i,
                    format!("{stem}.json:{row}:note:{m}"),
                    m,
                    format!("/{}/note", ptr_key(&n)),
                    &e["note"],
                    tags,
                    false,
                    false,
                )
            }
        }
    }
    if let Payload::Json { value, .. } = &mut plan.docs[i].content {
        std::mem::swap(value, &mut input)
    }
    Ok(())
}
fn commands(
    plan: &mut Plan,
    file: &str,
    source: usize,
    list_ptr: &str,
    stable: &str,
    values: &Value,
    active: &BTreeSet<String>,
) {
    let Some(a) = values.as_array() else { return };
    let (mut n, mut seq, mut leading) = (0usize, 0usize, true);
    while n < a.len() {
        let c = &a[n];
        let code = c["code"].as_u64().unwrap_or(0);
        let args = &c["parameters"];
        let id = format!("{stable}:{seq}:{code}");
        let p = format!("{list_ptr}/{n}/parameters");
        match code {
            101 => {
                let face = s(&args[0]);
                let index = args[1].as_u64().unwrap_or(0);
                plan.head(
                    file,
                    if face.is_empty() {
                        "{{ Select Face Graphic: Erase }}".into()
                    } else {
                        format!("{{{{ Select Face Graphic: {face}, {index} }}}}")
                    },
                );
                plain(
                    plan,
                    file,
                    source,
                    format!("{id}:speaker"),
                    "SpeakerName",
                    format!("{p}/4"),
                    &args[4],
                );
            }
            401 | 405 => {
                let first = n;
                while n < a.len() && a[n]["code"] == code && a[n]["parameters"][0].is_string() {
                    n += 1
                }
                if n > first {
                    let text = a[first..n]
                        .iter()
                        .map(|c| s(&c["parameters"][0]))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let face = first > 0
                        && a[first - 1]["code"] == 101
                        && !s(&a[first - 1]["parameters"][0]).is_empty();
                    plan.add(
                        file,
                        Field {
                            source,
                            id,
                            marker: if code == 401 { "Message" } else { "ScrollText" }.into(),
                            current: normalized(&text),
                            eligible: true,
                            dest: Dest::Body {
                                list: list_ptr.into(),
                                first,
                                count: n - first,
                                code,
                                face,
                            },
                        },
                    );
                    leading = false;
                    seq += 1;
                    continue;
                }
            }
            102 => {
                plan.head(file, "#Choice#".into());
                for (j, v) in list(&args[0]).iter().enumerate() {
                    plain(
                        plan,
                        file,
                        source,
                        format!("{id}:{j}"),
                        "Choice",
                        format!("{p}/0/{j}"),
                        v,
                    )
                }
                plan.head(file, "##".into());
            }
            320 | 324 | 325 => plain(
                plan,
                file,
                source,
                format!("{id}:value"),
                match code {
                    320 => "Name",
                    324 => "Nickname",
                    _ => "Profile",
                },
                format!("{p}/1"),
                &args[1],
            ),
            108 | 408 if leading && active.contains("TMNamePop") => note(
                plan,
                file,
                source,
                format!("{id}:namePop"),
                "EventNote_TMNamePop_namePop",
                format!("{p}/0"),
                &args[0],
                &["namePop"],
                true,
                false,
            ),
            357 => {
                let name = s(&args[0]);
                let cmd = s(&args[1]);
                if active.contains(name) {
                    for &(key, note) in plugin::command(name, cmd) {
                        if let Some(raw) = args[3][key].as_str() {
                            let (current, quoted) = plugin::decode(raw, note);
                            plan.add(
                                file,
                                Field {
                                    source,
                                    id: format!("{id}:{name}:{cmd}:{key}"),
                                    eligible: plugin::jp(&current),
                                    current,
                                    marker: format!(
                                        "PluginCommand_{}_{}_{}",
                                        plugin::label(name),
                                        plugin::label(cmd),
                                        plugin::label(key)
                                    ),
                                    dest: Dest::Argument {
                                        list: list_ptr.into(),
                                        index: n,
                                        key: key.into(),
                                        quoted,
                                    },
                                },
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        if !matches!(code, 108 | 408) {
            leading = false
        }
        n += 1;
        seq += 1;
    }
}
pub(super) fn metadata(plan: &mut Plan, game: &Path, root: &Path) -> Result<()> {
    let file = "Database/Metadata/Metadata.txt";
    let outer = game.join("package.json");
    let inner = root.join("package.json");
    for (path, idx) in [(outer.clone(), 0), (inner.clone(), 1)] {
        if !path.is_file() || idx == 1 && inner == outer {
            continue;
        }
        checked_game_file(game, &path)?;
        let i = plan.doc(path, "json")?;
        let title = plan.docs[i]
            .json()
            .pointer("/window/title")
            .cloned()
            .unwrap_or_default();
        let id = if idx == 1 && outer.is_file() {
            "www/package.json:window.title"
        } else {
            "package.json:window.title"
        };
        plain(
            plan,
            file,
            i,
            id.into(),
            "PackageTitle",
            "/window/title".into(),
            &title,
        );
    }
    let path = root.join("index.html");
    if path.is_file() {
        checked_game_file(game, &path)?;
        let i = plan.doc(path, "text")?;
        let Payload::Text(src) = &plan.docs[i].content else {
            unreachable!()
        };
        static HTML: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?is)<!--.*?-->|<script\b[^>]*>.*?</script\s*>|<style\b[^>]*>.*?</style\s*>|<title(?:\s+[^>]*)?>(.*?)</title\s*>").unwrap()
        });
        if let Some(m) = HTML.captures_iter(src).find_map(|c| c.get(1)) {
            let raw = m.as_str();
            let suffix = raw.len() - raw.trim_end().len();
            let start = m.start() + raw.len() - raw.trim_start().len();
            let end = m.end() - suffix;
            if start < end {
                let current = plugin::html_decode(&src[start..end]);
                plan.add(
                    file,
                    Field {
                        source: i,
                        id: "index.html:title".into(),
                        marker: "HtmlTitle".into(),
                        current,
                        eligible: true,
                        dest: Dest::Slice {
                            span: start..end,
                            kind: Slice::Html,
                        },
                    },
                );
            }
        }
    }
    Ok(())
}
