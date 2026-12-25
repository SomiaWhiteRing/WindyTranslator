//! Reaching definitions across event pages and common calls. Unknown uses are not display proof.
use super::*;
use regex::Regex;
use std::{
    collections::{BTreeSet as Set, VecDeque},
    sync::LazyLock,
};
static VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\\(cself|s)\[(\d+)\]").unwrap());
static DB_RES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[/\\_])(?:picture(?:_ui)?|bgm|bgs|sound|se|charachip|mapdata|fog(?:_background)?|battleeffect|face|movie)(?:$|[/\\_])").unwrap()
});
static LOGIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:\^|◆|変数\d+$)|_dbgids=|\(\?:|---END_SCENE---|\.\*\??").unwrap()
});
// Callback-argument schemas have meaning only when the callback field is actually read
// into a dynamic dispatch. The translated strings themselves never supply the proof.
static CALLBACK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:コモン|common\s*(?:event|ev)?)").unwrap());
static ARG_SLOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:引数|arg(?:ument)?)(.*)").unwrap());
static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
static EVENT_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:コモン.*(?:ID|番号)|common.*id)").unwrap());
static WRAPPER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:<動的定義>(.+?)\s*-\s*cmd\[[+-]?[0-9]+\]|<コモン内定義:\s*(.+?)\.[+-]?[0-9]+>)$",
    )
    .unwrap()
});
const DYNAMIC_TARGET: u8 = 16;
const DISPLAY: u8 = 1;
const LOGIC_USE: u8 = 2;
const UNKNOWN: u8 = 4;
const COMPARE: u8 = 8;
fn code(c: &Value) -> i64 {
    c["code"].as_i64().unwrap_or(-1)
}
fn arg(c: &Value, i: usize) -> i64 {
    c["intArgs"][i].as_i64().unwrap_or(-1)
}
fn strings(c: &Value) -> impl Iterator<Item = (usize, &str)> {
    list(&c["stringArgs"])
        .iter()
        .enumerate()
        .filter_map(|(i, v)| Some((i, v.as_str()?)))
}
fn var(n: i64) -> bool {
    (1_600_000..1_700_000).contains(&n) || (3_000_000..3_100_000).contains(&n)
}
fn vars(s: &str) -> impl Iterator<Item = i64> + '_ {
    VAR.captures_iter(s).filter_map(|c| {
        Some(
            if c[1].eq_ignore_ascii_case("s") {
                3_000_000
            } else {
                1_600_000
            } + c[2].parse::<i64>().ok()?,
        )
    })
}
fn pic(c: &Value) -> bool {
    code(c) == 150 && (arg(c, 0) >> 4) & 7 == 2
}
fn code_path(path: &[Value], i: usize, j: usize) -> Vec<Value> {
    let mut p = path.to_vec();
    p.extend([i.into(), "stringArgs".into(), j.into()]);
    p
}
fn node_id(file: &str, path: &[Value]) -> String {
    format!("{file}:{}", json!(path))
}
fn fieldpath(t: usize, r: usize, f: usize) -> Vec<Value> {
    vec![
        "types".into(),
        t.into(),
        "data".into(),
        r.into(),
        "data".into(),
        f.into(),
        "value".into(),
    ]
}
fn namepath(t: usize, r: usize) -> Vec<Value> {
    vec![
        "types".into(),
        t.into(),
        "data".into(),
        r.into(),
        "name".into(),
    ]
}
fn event_arg(id: i64, s: i64) -> String {
    format!("@arg/{id}/{s}")
}
fn event_ret(id: i64) -> String {
    format!("@return/{id}")
}
#[derive(Default)]
struct Graph {
    nodes: BTreeMap<String, usize>,
    roles: Vec<u8>,
    upstream: Vec<Set<usize>>,
    comparison_uses: BTreeMap<(String, String), (Vec<Value>, String, Set<usize>)>,
}
impl Graph {
    fn node(&mut self, k: String) -> usize {
        let next = self.roles.len();
        *self.nodes.entry(k).or_insert_with(|| {
            self.roles.push(0);
            self.upstream.push(Set::new());
            next
        })
    }
    fn add(&mut self, from: &Set<usize>, to: usize) {
        self.upstream[to].extend(from.iter().copied());
    }
    fn mark(&mut self, from: &Set<usize>, r: u8) {
        for k in from {
            self.roles[*k] |= r;
        }
    }
    fn ancestors(&self, nodes: &Set<usize>) -> Set<usize> {
        let mut seen = Set::new();
        let mut q = nodes.iter().copied().collect::<Vec<_>>();
        while let Some(n) = q.pop() {
            if seen.insert(n) {
                q.extend(self.upstream[n].iter().copied());
            }
        }
        seen
    }
    fn finish(&mut self) {
        let mut q: VecDeque<_> = (0..self.roles.len())
            .filter(|i| self.roles[*i] != 0)
            .collect();
        while let Some(i) = q.pop_front() {
            for j in &self.upstream[i] {
                let n = self.roles[*j] | self.roles[i];
                if n != self.roles[*j] {
                    self.roles[*j] = n;
                    q.push_back(*j);
                }
            }
        }
    }
    fn role(&self, k: &str) -> u8 {
        self.nodes.get(k).map(|i| self.roles[*i]).unwrap_or(0)
    }
}
#[derive(Default)]
struct Names {
    numeric: bool,
    named: bool,
    opaque: bool,
    missing: Set<String>,
    edges: BTreeMap<String, Vec<Value>>,
}
type Ns = (String, usize);
struct Seq<'a> {
    file: &'a str,
    path: Vec<Value>,
    cmd: &'a [Value],
    id: Option<i64>,
    next: Vec<Vec<usize>>,
    reachable: Set<usize>,
}
fn successors(cs: &[Value]) -> Result<Vec<Vec<usize>>> {
    let n = cs.len();
    let mut next = (0..n)
        .map(|i| if i + 1 < n { vec![i + 1] } else { vec![] })
        .collect::<Vec<_>>();
    if n == 0 {
        return Ok(next);
    }
    for (i, c) in cs.iter().enumerate() {
        ensure!(
            c["index"].as_u64() == Some(i as u64) && c["indent"].is_number(),
            "WOLF 指令缺少完整索引/缩进"
        );
    }
    let indent = |i: usize| cs[i]["indent"].as_u64().unwrap_or(0);
    let labels = cs
        .iter()
        .enumerate()
        .filter(|(_, c)| code(c) == 212)
        .map(|(i, c)| (s(&c["stringArgs"][0]), i))
        .collect::<BTreeMap<_, _>>();
    let mut exits = vec![];
    let mut loops = vec![];
    for (i, c) in cs.iter().enumerate() {
        match code(c) {
            172 | 174 | 175 => next[i].clear(),
            213 => {
                let v = s(&c["stringArgs"][0]);
                if let Some(x) = labels.get(v) {
                    next[i] = vec![*x]
                } else if v.trim().eq_ignore_ascii_case("end") {
                    next[i].clear()
                } else if VAR.is_match(v) {
                    next[i].extend(labels.values().copied());
                }
            }
            102 | 111 | 112 => {
                let Some(end) =
                    (i + 1..n).find(|j| indent(*j) == indent(i) && code(&cs[*j]) == 499)
                else {
                    continue;
                };
                let cases = (i + 1..end)
                    .filter(|j| {
                        indent(*j) == indent(i) && matches!(code(&cs[*j]), 401 | 402 | 420 | 421)
                    })
                    .collect::<Vec<_>>();
                if cases.is_empty() {
                    continue;
                }
                next[i] = cases.clone();
                if end + 1 < n && !cases.iter().any(|j| matches!(code(&cs[*j]), 420 | 421)) {
                    next[i].push(end + 1);
                }
                for (j, idx) in cases.iter().enumerate() {
                    let boundary = cases.get(j + 1).copied().unwrap_or(end);
                    let body = idx + 1;
                    if body < boundary {
                        next[*idx] = vec![body];
                        exits.push((body, boundary, end + 1));
                    } else {
                        next[*idx] = (end + 1 < n).then_some(end + 1).into_iter().collect();
                    }
                }
            }
            170 | 179 => {
                let end = (i + 1..n)
                    .find(|j| code(&cs[*j]) == 498 && indent(*j) == indent(i))
                    .context("WOLF 循环未闭合")?;
                loops.push((i, end));
                if code(c) == 179 && end + 1 < n {
                    next[i].push(end + 1)
                }
                next[end] = next[i].clone();
            }
            171 | 176 => {
                let (_, end) = loops
                    .iter()
                    .filter(|(s, e)| s < &i && e > &i && indent(*s) < indent(i))
                    .next_back()
                    .context("WOLF 无效循环控制")?;
                let t = end + usize::from(code(c) == 171);
                next[i] = (t < n).then_some(t).into_iter().collect();
            }
            _ => {}
        }
    }
    for (i, ns) in next.iter_mut().enumerate() {
        for j in ns.iter_mut() {
            while let Some((_, _, after)) = exits
                .iter()
                .find(|(body, boundary, _)| *body <= i && i < *boundary && *j == *boundary)
            {
                *j = *after;
            }
        }
        ns.retain(|j| *j < n);
        ns.sort();
        ns.dedup();
    }
    Ok(next)
}
fn seq<'a>(file: &'a str, path: Vec<Value>, cmd: &'a Value, id: Option<i64>) -> Result<Seq<'a>> {
    let cmd = list(cmd);
    let next = successors(cmd)?;
    let mut reachable = Set::new();
    if !cmd.is_empty() {
        let mut q = vec![0];
        while let Some(i) = q.pop() {
            if reachable.insert(i) {
                q.extend(next[i].iter().copied());
            }
        }
    }
    Ok(Seq {
        file,
        path,
        cmd,
        id,
        next,
        reachable,
    })
}
struct Call {
    target: Option<i64>,
    slots: Vec<(usize, bool, i64)>,
    output: Option<i64>,
}
fn call(
    c: &Value,
    owner: Option<i64>,
    names: &BTreeMap<String, Option<i64>>,
    ids: &Set<i64>,
) -> Option<Call> {
    let flags = u32::try_from(arg(c, 1)).ok()?;
    let n = (flags & 15) as usize;
    let k = ((flags >> 4) & 15) as usize;
    let literal = (flags >> 12) & 1023;
    let output = flags & 0x01000000 != 0;
    if flags & !0x0101F1FF != 0
        || n > 5
        || k > 5
        || literal >> k != 0
        || list(&c["intArgs"]).len() != 2 + n + k + usize::from(output)
    {
        return None;
    }
    let target = match code(c) {
        210 => {
            let n = arg(c, 0);
            if n == 600100 {
                owner
            } else {
                n.checked_sub(500000).filter(|x| ids.contains(x))
            }
        }
        300 if flags & 0x100 == 0 => names
            .get(&fold(s(&c["stringArgs"][0]).trim()))
            .copied()
            .flatten(),
        _ => None,
    };
    let slots = (0..k)
        .map(|i| (i, (literal & (1 << i)) != 0, arg(c, 2 + n + i)))
        .collect::<Vec<_>>();
    if slots
        .iter()
        .any(|(i, lit, _)| *lit && !c["stringArgs"][i + 1].is_string())
    {
        return None;
    }
    Some(Call {
        target,
        slots,
        output: output.then(|| arg(c, 2 + n + k)),
    })
}
fn database<'a>(docs: &'a Docs, c: &Value) -> Option<(&'a str, &'a Value)> {
    let flags = arg(c, 3);
    if flags < 0 {
        return None;
    }
    let db = match (flags >> 8) & 15 {
        0 => "cdatabase.json",
        1 => "sysdatabase.json",
        2 => "database.json",
        _ => return None,
    };
    docs.iter()
        .find(|(p, _)| p.to_lowercase() == format!("databases/{db}"))
        .map(|(k, v)| (k.as_str(), v))
}
fn select(items: &[Value], key: i64, named: bool, name: &str) -> Vec<usize> {
    if named {
        items
            .iter()
            .enumerate()
            .filter(|(_, v)| fold(s(&v["name"]).trim()) == fold(name.trim()))
            .map(|(i, _)| i)
            .collect()
    } else if key >= 1_000_000 {
        (0..items.len()).collect()
    } else {
        usize::try_from(key)
            .ok()
            .filter(|i| *i < items.len())
            .into_iter()
            .collect()
    }
}
fn symbols(s: &str) -> Vec<String> {
    if resources::resource(s) || s.contains(['\\', '\r', '\n']) {
        return vec![];
    }
    let mut out = vec![];
    for part in s.split('|') {
        let mut v = part.trim();
        while v.starts_with('<') {
            let Some((_, tail)) = v.split_once('>') else {
                return vec![];
            };
            v = tail.trim();
        }
        if !v.is_empty() && v != "INVALID_IGNORE" && v.parse::<f64>().is_err() {
            out.push(fold(v));
        }
    }
    out
}
fn id_of(r: &Value) -> &str {
    r["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| s(&r["data"][0]["value"]))
}
fn record_indexes(data: &Value, c: &Value) -> Vec<usize> {
    let rows = list(&data["data"]);
    if arg(c, 3) & 0x20000 != 0 {
        let key = fold(s(&c["stringArgs"][2]).trim());
        if key.contains('\\') {
            return (0..rows.len()).collect();
        }
        rows.iter()
            .enumerate()
            .filter(|(_, r)| fold(id_of(r).trim()) == key)
            .map(|(i, _)| i)
            .collect()
    } else {
        select(rows, arg(c, 1), false, "")
    }
}
fn db_nodes(
    g: &mut Graph,
    docs: &Docs,
    c: &Value,
    rel: &str,
    path: &[Value],
    profiles: &mut BTreeMap<Ns, Names>,
) -> Set<usize> {
    let mut out = Set::new();
    let Some((file, db)) = database(docs, c) else {
        return out;
    };
    if list(&c["intArgs"]).len() < 5
        || list(&c["stringArgs"]).len() < 4
        || arg(c, 3) & 0x20000 == 0 && matches!(arg(c, 1), 0xffffffff | 0xfffffffe)
    {
        return out;
    }
    let flags = arg(c, 3);
    let types = list(&db["types"]);
    let tname = s(&c["stringArgs"][1]);
    let fname = s(&c["stringArgs"][3]);
    let typ = if flags & 0x10000 != 0 && tname.contains('\\') {
        (0..types.len()).collect()
    } else {
        select(types, arg(c, 0), flags & 0x10000 != 0, tname)
    };
    for t in typ {
        let ty = &types[t];
        let ns = profiles.entry((file.to_owned(), t)).or_default();
        let dyn_type = flags & 0x10000 != 0 && tname.contains('\\')
            || flags & 0x10000 == 0 && arg(c, 0) >= 1_000_000;
        let rows = record_indexes(ty, c);
        let refname = s(&c["stringArgs"][2]);
        let dynamic_name = refname.contains('\\');
        let fields = list(&ty["fields"]);
        let fidx = if flags & 0x40000 != 0 && fname.contains('\\') {
            (0..fields.len()).collect()
        } else {
            select(fields, arg(c, 2), flags & 0x40000 != 0, fname)
        };
        ns.opaque |= dyn_type || flags & 0x20000 != 0 && dynamic_name;
        if flags & 0x20000 == 0 {
            ns.numeric = true;
        } else if !dynamic_name {
            if rows.is_empty() {
                ns.missing.insert(fold(refname.trim()));
            } else {
                ns.named = true;
                let entry = json!({"file":rel,"path":path,"expected_original":refname,"reference_kind":"database_selector","target_data_indexes":rows});
                let es = ns.edges.entry(fold(refname.trim())).or_default();
                if !es.contains(&entry) {
                    es.push(entry);
                }
            }
        }
        for r in rows {
            for f in &fidx {
                let v = &ty["data"][r]["data"][*f]["value"];
                if v.is_string() {
                    out.insert(g.node(node_id(file, &fieldpath(t, r, *f))));
                }
            }
        }
    }
    out
}
pub(super) struct Analysis {
    pub(super) entries: BTreeMap<String, Vec<Entry>>,
    pub(super) scenes: Set<String>,
}
pub(super) fn analyze(docs: &Docs) -> Result<Analysis> {
    let mut seqs = vec![];
    let (mut names, mut ids) = (BTreeMap::new(), Set::new());
    let (mut comparisons, mut scenes) = (Set::new(), Set::new());
    let mut refs = vec![];
    for d in docs.values() {
        resources::references(d, &mut refs);
    }
    let maps = refs
        .iter()
        .filter_map(|v| {
            let v = v.trim().replace('\\', "/");
            let n = v.rsplit('/').next()?;
            let (i, ext) = n.rsplit_once('.')?;
            ext.eq_ignore_ascii_case("mps")
                .then(|| fold(&format!("{i}.json")))
        })
        .collect::<Set<_>>();
    let dynamic_map = refs
        .iter()
        .any(|v| v.to_lowercase().contains("mapdata") && VAR.is_match(v));
    for (file, d) in docs {
        let (p, n) = file.split_once('/').unwrap_or(("", file));
        if p.eq_ignore_ascii_case("common") {
            let id = d["id"].as_i64().context("WOLF 公共事件缺少编号")?;
            ensure!(ids.insert(id), "WOLF 公共事件 ID 重复");
            let nm = fold(s(&d["name"]).trim());
            names
                .entry(nm)
                .and_modify(|v| *v = None)
                .or_insert(Some(id));
            ensure!(
                list(&d["arguments"]).len() == 10
                    && list(&d["arguments"]).iter().all(Value::is_string)
                    && d["activation"]["raw"].as_u64().is_some()
                    && list(&d["activation"]["extra"]).len() == 7,
                "WOLF 公共事件启动/参数元数据缺失"
            );
            seqs.push(seq(
                file,
                vec!["commands".into()],
                &d["commands"],
                Some(id),
            )?);
        } else if p.eq_ignore_ascii_case("maps")
            && (dynamic_map || maps.is_empty() || maps.contains(&fold(n)))
        {
            for (e, event) in list(&d["events"]).iter().enumerate() {
                for (p, page) in list(&event["pages"]).iter().enumerate() {
                    seqs.push(seq(
                        file,
                        vec![
                            "events".into(),
                            e.into(),
                            "pages".into(),
                            p.into(),
                            "list".into(),
                        ],
                        &page["list"],
                        None,
                    )?);
                }
            }
        } else if p.eq_ignore_ascii_case("databases") {
            for t in list(&d["types"]) {
                for r in list(&t["data"]) {
                    for f in list(&r["data"]) {
                        let n = fold(s(&f["name"]));
                        if n.contains("scenario") || n.contains("シナリオ") {
                            scenes.insert(fold(s(&f["value"]).trim()));
                        }
                    }
                }
            }
        }
    }
    let mut active: Set<i64> = seqs
        .iter()
        .filter_map(|sq| {
            sq.id.filter(|_| {
                docs[sq.file]["activation"]["raw"]
                    .as_u64()
                    .is_some_and(|v| v & 255 == 0x23)
            })
        })
        .collect();
    let mut known = BTreeSet::<(String, usize, usize, usize)>::new();
    let (graph, mut profiles) = loop {
        let mut g = Graph::default();
        let mut pr = BTreeMap::new();
        let previous = active.clone();
        let before = known.len();
        for sq in &seqs {
            if sq.id.is_some_and(|k| !previous.contains(&k)) {
                continue;
            }
            trace(sq, &mut g, docs, &names, &ids, &mut pr)?;
            for &i in &sq.reachable {
                let c = &sq.cmd[i];
                if matches!(code(c), 210 | 300) {
                    if let Some(t) = call(c, sq.id, &names, &ids).and_then(|v| v.target) {
                        active.insert(t);
                    }
                }
            }
        }
        let mut next = known.clone();
        for (file, db) in docs
            .iter()
            .filter(|(f, _)| f.to_lowercase().starts_with("databases/"))
        {
            for (t, ty) in list(&db["types"]).iter().enumerate() {
                for (r, record) in list(&ty["data"]).iter().enumerate() {
                    let fs = list(&record["data"]);
                    let label = |f: usize| {
                        ty["fields"][f]["name"]
                            .as_str()
                            .or_else(|| fs[f]["name"].as_str())
                            .unwrap_or("")
                    };
                    for (f, spec) in fs.iter().enumerate() {
                        let key = (file.clone(), t, r, f);
                        let is_used = known.contains(&key);
                        if !is_used && !CALLBACK.is_match(label(f)) {
                            continue;
                        }
                        let sink = g.node(node_id(file, &fieldpath(t, r, f)));
                        g.roles[sink] |= LOGIC_USE;
                        let target = if is_used {
                            if let Some(raw) = spec["value"].as_str() {
                                let raw = raw.trim();
                                let cap = WRAPPER.captures(raw);
                                let name = cap
                                    .as_ref()
                                    .and_then(|m| m.get(1).or_else(|| m.get(2)))
                                    .map(|n| n.as_str().trim())
                                    .unwrap_or(raw);
                                names.get(&fold(name)).copied().flatten()
                            } else if EVENT_ID.is_match(label(f)) {
                                spec["value"].as_i64().filter(|id| ids.contains(id))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(id) = target {
                            active.insert(id);
                        }
                        for j in (f + 1)..fs.len().min(f + 6) {
                            let name = label(j);
                            if CALLBACK.is_match(name) {
                                break;
                            }
                            let Some(c) = ARG_SLOT.captures(name) else {
                                break;
                            };
                            let Some(slot) = NUM
                                .find_iter(&c[1])
                                .last()
                                .and_then(|x| x.as_str().parse::<i64>().ok())
                                .filter(|x| (1..=5).contains(x))
                            else {
                                break;
                            };
                            let n = g.node(node_id(file, &fieldpath(t, r, j)));
                            if let Some(id) = target {
                                let to = g.node(event_arg(id, slot + 4));
                                g.add(&Set::from([n]), to);
                            } else {
                                g.roles[n] |= UNKNOWN;
                            }
                        }
                    }
                }
            }
        }
        g.finish();
        for (file, db) in docs
            .iter()
            .filter(|(f, _)| f.to_lowercase().starts_with("databases/"))
        {
            for (t, ty) in list(&db["types"]).iter().enumerate() {
                for (r, record) in list(&ty["data"]).iter().enumerate() {
                    for (f, _) in list(&record["data"]).iter().enumerate() {
                        if g.role(&node_id(file, &fieldpath(t, r, f))) & DYNAMIC_TARGET != 0 {
                            next.insert((file.clone(), t, r, f));
                        }
                    }
                }
            }
        }
        known = next;
        if before == known.len() && previous == active {
            break (g, pr);
        }
    };
    for sq in &seqs {
        for c in sq.cmd {
            if code(c) == 112 {
                for (_, v) in strings(c) {
                    if !v.trim().is_empty() {
                        comparisons.insert(v.to_owned());
                    }
                }
            } else if code(c) == 300 {
                for (_, v) in strings(c).filter(|(i, _)| *i > 0) {
                    scenes.insert(fold(v.trim()));
                }
            }
        }
    }
    // A same-spelling first-string ID in another database is not evidence of an alias.
    let mut namespaces = BTreeMap::<String, Set<Ns>>::new();
    let mut decl = BTreeMap::<(Ns, String), Vec<usize>>::new();
    let mut source_nodes = BTreeMap::<usize, Ns>::new();
    for (file, db) in docs
        .iter()
        .filter(|(f, _)| f.to_lowercase().starts_with("databases/"))
    {
        for (t, ty) in list(&db["types"]).iter().enumerate() {
            let ns = (file.clone(), t);
            for (r, record) in list(&ty["data"]).iter().enumerate() {
                if s(&record["name"]).trim().is_empty() {
                    let id = fold(s(&record["data"][0]["value"]).trim());
                    if !id.is_empty() {
                        namespaces.entry(id.clone()).or_default().insert(ns.clone());
                        decl.entry((ns.clone(), id)).or_default().push(r);
                        if let Some(n) = graph.nodes.get(&node_id(file, &fieldpath(t, r, 0))) {
                            source_nodes.insert(*n, ns.clone());
                        }
                    }
                }
            }
        }
    }
    let mut verified_compare = Set::new();
    let mut opaque_compare = Set::new();
    for ((file, _), (path, raw, uses)) in &graph.comparison_uses {
        let anchors = graph
            .ancestors(uses)
            .into_iter()
            .filter_map(|n| Some((n, source_nodes.get(&n)?.clone())))
            .collect::<Vec<_>>();
        let spaces = anchors.iter().map(|(_, ns)| ns).collect::<Set<_>>();
        if spaces.is_empty() {
            continue;
        }
        let tokens = symbols(raw);
        if spaces.len() != 1 || tokens.is_empty() {
            opaque_compare.extend(anchors.iter().map(|(n, _)| *n));
            continue;
        }
        let ns = (*spaces.first().unwrap()).clone();
        let Some(profile) = profiles.get_mut(&ns) else {
            continue;
        };
        let hay = fold(raw);
        let mut allowed = true;
        let mut linked = false;
        let unique = tokens.iter().cloned().collect::<Set<_>>();
        for token in unique {
            let Some(targets) = decl.get(&(ns.clone(), token.clone())) else {
                profile.missing.insert(token);
                continue;
            };
            if hay.matches(&token).count() != tokens.iter().filter(|v| **v == token).count()
                || namespaces.get(&token).is_none_or(|n| n.len() != 1)
            {
                allowed = false;
                continue;
            }
            let edge = json!({"file":file,"path":path,"target_data_indexes":targets,"expected_original":raw,"reference_kind":"string_comparison"});
            let edges = profile.edges.entry(token).or_default();
            if !edges.contains(&edge) {
                edges.push(edge);
            }
            linked = true;
        }
        if allowed && linked {
            profile.named = true;
            verified_compare.extend(anchors.iter().map(|(n, _)| *n));
        } else {
            opaque_compare.extend(anchors.iter().map(|(n, _)| *n));
        }
    }
    // Every corpus occurrence must be either the declaration or a typed, synchronized
    // reference. Count matching leaves once even for repeated tokens in the same expression.
    let name_keys: Vec<_> = namespaces.keys().cloned().collect();
    let mut mentions = BTreeMap::<String, usize>::new();
    if !name_keys.is_empty() {
        let ac = aho_corasick::AhoCorasick::new(&name_keys)?;
        let mut stamp = vec![0usize; name_keys.len()];
        for (i, raw) in refs.iter().enumerate() {
            let hay = fold(raw.trim());
            for hit in ac.find_overlapping_iter(&hay) {
                let n = hit.pattern().as_usize();
                if stamp[n] != i + 1 {
                    stamp[n] = i + 1;
                    *mentions.entry(name_keys[n].clone()).or_default() += 1;
                }
            }
        }
    }
    let mut entries = BTreeMap::<String, Vec<Entry>>::new();
    for sq in &seqs {
        let out = entries.entry(sq.file.to_string()).or_default();
        for (i, c) in sq.cmd.iter().enumerate() {
            let op = code(c);
            let is_call = matches!(op, 210 | 300);
            if !matches!(op, 101 | 102 | 112 | 122 | 210 | 300) && !pic(c) {
                continue;
            }
            let reachable =
                sq.reachable.contains(&i) && sq.id.is_none_or(|id| active.contains(&id));
            let parsed = if is_call {
                call(c, sq.id, &names, &ids)
            } else {
                None
            };
            for (j, v) in strings(c) {
                if is_call
                    && (j == 0
                        || parsed
                            .as_ref()
                            .is_some_and(|cc| !cc.slots.iter().any(|(s, l, _)| *l && *s + 1 == j)))
                {
                    continue;
                }
                let path = code_path(&sq.path, i, j);
                let r = graph.role(&node_id(sq.file, &path));
                let marker = if !reachable
                    || op == 112
                    || is_call && r != DISPLAY
                    || op == 122
                        && (comparisons.contains(v)
                            || LOGIC.is_match(v)
                            || r & (LOGIC_USE | COMPARE | UNKNOWN) != 0)
                {
                    "WOLFLogic"
                } else if pic(c) {
                    "StringPicture"
                } else if is_call {
                    "WOLFText"
                } else {
                    "Message"
                };
                let mut m = json!({"file":sq.file,"path":path,"kind":"json","marker":marker});
                if marker == "WOLFLogic" {
                    m["logic_role"] = (if !reachable {
                        "unreachable"
                    } else if matches!(op, 112 | 122) {
                        "comparison"
                    } else {
                        "call_argument"
                    })
                    .into();
                }
                add(out, m, v, true)?;
            }
        }
    }
    for (file, d) in docs {
        if file.to_lowercase().starts_with("game/") {
            for k in ["Title", "TitlePlus", "StartUpMsg", "TitleMsg"] {
                add(
                    entries.entry(file.clone()).or_default(),
                    json!({"kind":"json","file":file,"path":[k],"marker":"Message"}),
                    s(&d[k]),
                    false,
                )?;
            }
            continue;
        }
        if !file.to_lowercase().starts_with("databases/") {
            continue;
        }
        let out = entries.entry(file.clone()).or_default();
        for (t, ty) in list(&d["types"]).iter().enumerate() {
            let profile = profiles.get(&(file.clone(), t));
            let db = file.rsplit('/').next().unwrap().to_lowercase();
            for (r, rec) in list(&ty["data"]).iter().enumerate() {
                let mut logic_name = s(&rec["name"]).trim_start().starts_with('#')
                    || comparisons.contains(s(&rec["name"]))
                    || profile.is_some_and(|p| p.edges.contains_key(&fold(s(&rec["name"]).trim())));
                for (f, field) in list(&rec["data"]).iter().enumerate() {
                    let Some(v) = field["value"].as_str().filter(|v| *v != "INVALID_IGNORE") else {
                        continue;
                    };
                    let path = fieldpath(t, r, f);
                    let role = graph.role(&node_id(file, &path));
                    let compared = graph.nodes.get(&node_id(file, &path)).is_some_and(|k| {
                        verified_compare.contains(k) && !opaque_compare.contains(k)
                    });
                    let mut ok = (role == DISPLAY
                        || f == 0 && role == DISPLAY | COMPARE && compared)
                        && !v.trim_start().starts_with('#')
                        && !list(&ty["fields"][f]["stringArgs"])
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|s| DB_RES.is_match(s));
                    let first = f == 0 && s(&rec["name"]).trim().is_empty() && !v.trim().is_empty();
                    let key = fold(v.trim());
                    let mut m = json!({"kind":"json","file":file,"path":path});
                    if first {
                        let (policy, collision) = match profile {
                            Some(p) if !p.opaque && p.named => ("name_closed", "name_referenced"),
                            Some(p) if !p.opaque && p.numeric => ("numeric_only", "numeric_only"),
                            _ => ("unsafe", "unknown"),
                        };
                        let edges = profile
                            .and_then(|p| p.edges.get(&key))
                            .cloned()
                            .unwrap_or_default();
                        // Name-based release can only change a symbol with a unique, closed reference set.
                        let uniq = list(&ty["data"])
                            .iter()
                            .filter(|r| fold(id_of(r).trim()) == key)
                            .count()
                            == 1;
                        let unknown = policy == "name_closed"
                            && (namespaces.get(&key).is_some_and(|n| n.len() > 1)
                                || mentions.get(&key).copied().unwrap_or(0) != 1 + edges.len());
                        ok &= policy != "unsafe"
                            && (policy != "name_closed"
                                || (uniq
                                    && !unknown
                                    && (!comparisons.contains(v)
                                        || edges.iter().any(|e| {
                                            e["reference_kind"] == "string_comparison"
                                                && e["expected_original"] == v
                                        }))));
                        m["identifier_namespace"] = json!([db, t]);
                        m["identifier_record"] = json!([db, t, r]);
                        m["identifier_translation_policy"] = policy.into();
                        m["identifier_collision_policy"] = collision.into();
                        m["identifier_reference_complete"] = ok.into();
                        m["identifier_references"] = json!(edges);
                        m["identifier_missing_names"] =
                            json!(profile.map(|p| p.missing.clone()).unwrap_or_default());
                    } else if profile.is_some_and(|p| p.edges.contains_key(&key))
                        && fold(s(&rec["name"]).trim()) == key
                    {
                        ok = false;
                    }
                    m["marker"] = (if ok { "WOLFText" } else { "WOLFLogic" }).into();
                    if !ok {
                        m["logic_role"] = "identifier".into();
                        if v == s(&rec["name"]) {
                            logic_name = true;
                        }
                    }
                    add(out, m, v, true)?;
                }
                if logic_name {
                    add(
                        out,
                        json!({"kind":"json","file":file,"path":namepath(t,r),"marker":"WOLFLogic","logic_role":"identifier"}),
                        s(&rec["name"]),
                        false,
                    )?;
                }
            }
        }
    }
    Ok(Analysis { entries, scenes })
}
type State = BTreeMap<i64, Set<usize>>;
fn definitions(g: &mut Graph, state: &State, v: i64) -> Set<usize> {
    let mut r = state.get(&v).cloned().unwrap_or_default();
    if (3_000_000..3_100_000).contains(&v) {
        r.insert(g.node(format!("@global/{v}")));
    }
    r
}
fn trace(
    sq: &Seq<'_>,
    g: &mut Graph,
    docs: &Docs,
    names: &BTreeMap<String, Option<i64>>,
    ids: &Set<i64>,
    profiles: &mut BTreeMap<Ns, Names>,
) -> Result<()> {
    let mut states = vec![State::new(); sq.cmd.len()];
    if states.is_empty() {
        return Ok(());
    }
    if let Some(id) = sq.id {
        for i in 5..10 {
            states[0]
                .entry(1_600_000 + i)
                .or_default()
                .insert(g.node(event_arg(id, i)));
        }
    }
    let (mut q, mut started) = (VecDeque::from([0]), Set::new());
    while let Some(i) = q.pop_front() {
        let c = &sq.cmd[i];
        let mut st = states[i].clone();
        let op = code(c);
        let values = strings(c).collect::<Vec<_>>();
        let mut used = Set::new();
        for (_, v) in &values {
            for n in vars(v) {
                used.extend(definitions(g, &st, n));
            }
        }
        let mut dest = None;
        let mut defs = Set::new();
        match op {
            101 | 102 => g.mark(&used, DISPLAY),
            150 => g.mark(&used, if pic(c) { DISPLAY } else { UNKNOWN }),
            112 => {
                if values.iter().any(|(_, v)| !v.is_empty()) {
                    for x in list(&c["intArgs"])
                        .iter()
                        .skip(1)
                        .filter_map(Value::as_i64)
                        .filter(|x| var(*x))
                    {
                        used.extend(definitions(g, &st, x));
                    }
                    for (j, literal) in &values {
                        let path = code_path(&sq.path, i, *j);
                        let e = g
                            .comparison_uses
                            .entry((sq.file.to_owned(), json!(path).to_string()))
                            .or_insert_with(|| (path, (*literal).to_owned(), Set::new()));
                        e.2.extend(used.iter().copied());
                    }
                    g.mark(&used, COMPARE);
                }
            }
            122 => {
                for n in list(&c["intArgs"])
                    .iter()
                    .skip(1)
                    .filter_map(Value::as_i64)
                    .filter(|x| var(*x))
                {
                    used.extend(definitions(g, &st, n));
                }
                dest = Some(arg(c, 0));
                for (j, v) in &values {
                    let k = g.node(node_id(sq.file, &code_path(&sq.path, i, *j)));
                    defs.insert(k);
                    if resources::resource(v) || LOGIC.is_match(v) {
                        g.mark(&used, LOGIC_USE);
                    }
                }
                defs.extend(used.iter().copied());
            }
            210 | 300 => {
                if let Some(cc) = call(c, sq.id, names, ids) {
                    let nm = s(&c["stringArgs"][0]);
                    for n in vars(nm) {
                        let a = definitions(g, &st, n);
                        // Do not infer what an interpolated prefix/suffix will dispatch to.
                        let exact = VAR.find(nm.trim()).is_some_and(|v| v.as_str() == nm.trim());
                        g.mark(
                            &a,
                            if exact {
                                LOGIC_USE | DYNAMIC_TARGET
                            } else {
                                LOGIC_USE | UNKNOWN
                            },
                        );
                    }
                    for (j, lit, num) in cc.slots {
                        let mut input = Set::new();
                        if lit {
                            let val = s(&c["stringArgs"][j + 1]);
                            let k = g.node(node_id(sq.file, &code_path(&sq.path, i, j + 1)));
                            input.insert(k);
                            for n in vars(val) {
                                input.extend(definitions(g, &st, n));
                            }
                        } else {
                            input = definitions(g, &st, num)
                        }
                        if let Some(t) = cc.target {
                            let k = g.node(event_arg(t, j as i64 + 5));
                            g.add(&input, k);
                        } else {
                            g.mark(&input, UNKNOWN);
                        }
                    }
                    dest = cc.output;
                    if let Some(t) = cc.target {
                        defs.insert(g.node(event_ret(t)));
                    }
                } else {
                    for (j, _) in values.iter().filter(|(j, _)| *j > 0) {
                        used.insert(g.node(node_id(sq.file, &code_path(&sq.path, i, *j))));
                    }
                    for n in list(&c["intArgs"])
                        .iter()
                        .filter_map(Value::as_i64)
                        .filter(|n| var(*n))
                    {
                        used.extend(definitions(g, &st, n));
                    }
                    g.mark(&used, UNKNOWN);
                }
            }
            250 => {
                let nodes = db_nodes(g, docs, c, sq.file, &code_path(&sq.path, i, 2), profiles);
                let flags = arg(c, 3);
                let a = arg(c, 4);
                for (j, n) in [(0, 0x10000), (1, 0x20000), (2, 0x40000)] {
                    if flags & n == 0 && var(arg(c, j)) {
                        let a = definitions(g, &st, arg(c, j));
                        g.mark(&a, LOGIC_USE);
                    }
                }
                g.mark(&used, LOGIC_USE);
                if flags & 0x1000 != 0 {
                    dest = Some(a);
                    defs = nodes;
                } else if var(a) {
                    let v = definitions(g, &st, a);
                    if nodes.is_empty() {
                        g.mark(&v, UNKNOWN)
                    }
                    for n in nodes {
                        g.add(&v, n);
                    }
                }
            }
            103 | 106 => {}
            _ => {
                for n in list(&c["intArgs"])
                    .iter()
                    .filter_map(Value::as_i64)
                    .filter(|n| var(*n))
                {
                    used.extend(definitions(g, &st, n));
                }
                g.mark(
                    &used,
                    if matches!(op, 140 | 213) {
                        LOGIC_USE
                    } else {
                        UNKNOWN
                    },
                );
            }
        }
        if let Some(n) = dest.filter(|n| var(*n)) {
            if n >= 3_000_000 {
                let k = g.node(format!("@global/{n}"));
                g.add(&defs, k);
            }
            st.insert(n, defs);
        }
        if sq.next[i].is_empty() {
            if let Some(id) = sq.id {
                let ret = g.node(event_ret(id));
                let inputs = definitions(g, &st, 1_600_005);
                g.add(&inputs, ret);
            }
        }
        for &j in &sq.next[i] {
            let mut changed = false;
            for (n, v) in &st {
                let row = states[j].entry(*n).or_default();
                let before = row.len();
                row.extend(v);
                changed |= before != row.len();
            }
            if changed || started.insert(j) {
                q.push_back(j);
            }
        }
    }
    Ok(())
}
