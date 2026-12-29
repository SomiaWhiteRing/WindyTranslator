use crate::project::*;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
};
use windy_project_index::Pair;

fn validate(meta: &Value, original: &str, value: &str) -> Result<()> {
    if value.is_empty() && meta["rm3020_receipt"].is_string() {
        return Ok(()); // Explicit manual clear; an absent translation is not an edit.
    }
    crate::api::validate(meta, original, value)
}

#[derive(Default)]
pub struct Editor {
    pub name: String,
    pub rows: Vec<Value>,
    pub owners: Vec<Pair>,
    pub meta: Vec<Value>,
}
impl Editor {
    pub fn open(p: &Project, group: &str) -> Result<Self> {
        let mut e = Self {
            name: group.to_owned(),
            ..Self::default()
        };
        let mut source = HashMap::new();
        let mut results = HashMap::new();
        for (file, key) in p.progress.pairs(group)? {
            if !source.contains_key(file) {
                source.insert(file, document(&p.catalog, false, file)?);
            }
            let m = &source[file][key];
            let (f, k) = pair(file, key, m);
            if !results.contains_key(&f) {
                results.insert(f.clone(), document(&p.catalog, true, &f)?);
            }
            let row = &results[&f][&k];
            let original = p.catalog.original(file, key);
            let id = s(&m["picture_id"]);
            let typ = match s(&m["picture_type"]) {
                "dialogue" => "图片对白框",
                "banner" => "文字横幅",
                "complex" => "复杂图片",
                _ => s(&m["original_marker"]),
            };
            let owner = (f, k);
            let issue = p.issues.get(&owner);
            let complete = p.catalog.completed(&owner.0, &owner.1);
            let problem = if complete {
                p.states.get(id).map(String::as_str) == Some("issue")
            } else {
                issue.is_some() || row["status"] == "fallback"
            };
            let done = complete && !p.states.contains_key(id);
            let reason = issue
                .map(|x| x.1.as_str())
                .or_else(|| p.album.problems.get(id).map(String::as_str))
                .unwrap_or(s(&row["failure_context"]));
            let value = issue.map(|x| x.0.as_str()).unwrap_or(s(&row["text"]));
            let status = if problem {
                "待修正"
            } else if done {
                if row["manual"] == true {
                    "手动已保存"
                } else {
                    "已译"
                }
            } else if complete {
                "待导入"
            } else {
                "未译"
            };
            e.rows.push(json!({"index":e.rows.len(),"title":format!("{file}　{typ}"),"original":original,"value":value,"issue":problem,"done":done,"reason":if problem{reason}else{""},"status":status,"retry":problem&&!reason.contains("拒绝"),"save":problem&&!value.trim().is_empty()}));
            e.meta.push(m.clone());
            e.owners.push(owner);
        }
        Ok(e)
    }
    fn row(&self, p: &Project, i: usize) -> Value {
        let mut row = self.rows[i].clone();
        let draft = p.drafts.get(&self.owners[i]);
        row["dirty"] = draft.is_some().into();
        if let Some(value) = draft {
            row["value"] = value.clone().into();
            row["retry"] = false.into();
            row["status"] = "未保存".into();
        }
        if draft.is_some() || row["issue"] == true {
            let v = s(&row["value"]);
            let problem = validate(&self.meta[i], s(&row["original"]), v);
            let kana = v.chars().any(|c| matches!(c,'ぁ'..='ゖ'|'ァ'..='ヺ'));
            row["save"] = problem.is_ok().into();
            if let Err(err) = problem {
                row["status"] = err.to_string().into();
            } else if kana {
                row["status"] = format!("{}　含日语假名，请核对后保存。", s(&row["status"])).into();
            }
        }
        row
    }
    pub fn event(&self, p: &Project) -> Value {
        let rows: Vec<_> = (0..self.rows.len()).map(|i| self.row(p, i)).collect();
        json!({"event":"pairs","group":self.name,"rows":rows,"locked":false})
    }
    pub fn change(&self, p: &mut Project, msg: &Value) -> Result<Value> {
        let action = s(&msg["action"]);
        let idx: Vec<usize> = serde_json::from_value(msg["indices"].clone())?;
        ensure!(
            !idx.is_empty() && idx.iter().all(|i| *i < self.rows.len()),
            "译文行不存在"
        );
        let mut owners = HashSet::new();
        let mut edits = HashMap::new();
        for &i in &idx {
            let key = self.owners[i].clone();
            owners.insert(key.clone());
            match action {
                "edit" if msg["value"] != self.rows[i]["value"] => {
                    p.drafts.insert(key, s(&msg["value"]).to_owned());
                }
                "edit" | "undo" => {
                    p.drafts.remove(&key);
                }
                "keep" | "save" => {
                    let original = s(&self.rows[i]["original"]);
                    let value = if action == "keep" {
                        original
                    } else {
                        p.drafts
                            .get(&key)
                            .map(String::as_str)
                            .unwrap_or(s(&self.rows[i]["value"]))
                    };
                    validate(&self.meta[i], original, value)?;
                    edits.insert(key, value.to_string());
                }
                "details" => {
                    let mut lines = Vec::new();
                    if i > 0 && self.owners[i - 1].0 == key.0 {
                        for field in ["original", "value"] {
                            lines.push(s(&self.rows[i - 1][field]).to_owned());
                        }
                    }
                    if let Ok(f) =
                        File::open(p.paths.output.with_file_name("translation_requests.jsonl"))
                    {
                        for line in BufReader::new(f).lines().map_while(Result::ok) {
                            let Ok(d) = serde_json::from_str::<Value>(&line) else {
                                continue;
                            };
                            if d["file"] != key.0 {
                                continue;
                            }
                            for a in list(&d["sources"]) {
                                if a["original"] == key.1 {
                                    if let Some(note) = d["issues"][a["id"].to_string()].as_str() {
                                        lines.push(note.to_owned())
                                    }
                                }
                            }
                        }
                    }
                    if lines.is_empty() {
                        lines.push(s(&self.rows[i]["reason"]).to_string());
                    }
                    return Ok(json!({"event":"details","index":i,"text":lines.join("\n")}));
                }
                _ => anyhow::bail!("未知编辑操作"),
            }
        }
        if !edits.is_empty() {
            p.persist(&edits, None, &HashMap::new())
                .context("保存译文失败")?;
            for key in edits.keys() {
                p.drafts.remove(key);
            }
            return Ok(Value::Null);
        }
        let rows: Vec<_> = self
            .owners
            .iter()
            .enumerate()
            .filter(|(_, k)| owners.contains(*k))
            .map(|(i, _)| self.row(p, i))
            .collect();
        Ok(json!({"event":"pair_rows","finished":action!="edit","rows":rows}))
    }
}
