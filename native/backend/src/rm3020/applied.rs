//! A receipt is meaningful only for one game's exported origin generation.
//! The dependency, not this bookkeeping, verifies the actual LCF operand.
//! Windy only carries receipts across successful atomic project commits.
use super::Record;
use crate::storage::{object, Paths};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const CLI: &str = ".rpgrewriter-3020-applied.json";
const PROJECT: &str = "rm3020-applied-v2.json";

pub(crate) struct State {
    origin: Value,
    saved: Value,
    // User-level intended text, before writer-specific encoding compatibility.
    // This lets a selective second edit preserve other already-translated spans.
    previous: BTreeMap<String, String>,
}
impl State {
    pub fn load(p: &Paths) -> Result<Self> {
        let origin = if p.game.join("StringScripts_Origin").is_dir() {
            crate::supplement::identity(p)?
        } else {
            json!([p.key, "standalone"])
        }; // direct CLI-produced text, no Windy Origin tree
        let cached = object(&p.work.join(PROJECT))?;
        let (saved, previous) = if cached["origin"] == origin {
            ensure!(
                cached["schema"] == 1 && cached["dependency"].is_array(),
                "3020 已应用凭据损坏"
            );
            (
                cached["dependency"].clone(),
                serde_json::from_value(cached["previous"].clone())?,
            )
        } else {
            (Value::Null, BTreeMap::new())
        };
        Ok(Self {
            origin,
            saved,
            previous,
        })
    }
    pub fn previous(&self, r: &Record) -> Option<&str> {
        self.previous.get(&r.receipt()).map(String::as_str)
    }
    pub fn restore(&self, scripts: &Path) -> Result<()> {
        let path = scripts.join(CLI);
        // Do not inherit arbitrary receipts from an editable or copied TXT directory.
        if path.try_exists()? {
            fs::remove_file(&path)?;
        }
        if !self.saved.is_null() {
            fs::write(path, serde_json::to_vec(&self.saved)?)?;
        }
        Ok(())
    }
    pub fn observe(&mut self, r: &Record) {
        if let Some(value) = r.target.as_str() {
            let key = r.receipt();
            if value == r.source {
                self.previous.remove(&key);
            } else {
                self.previous.insert(key, value.into());
            }
        }
    }
    pub fn capture(
        self,
        p: &Paths,
        scripts: &Path,
        changes: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<()> {
        let path = scripts.join(CLI);
        if !path.is_file() {
            ensure!(
                self.previous.is_empty() && self.saved.is_null(),
                "依赖未生成本次 3020 写入凭据，未提交游戏修改"
            );
            return Ok(());
        }
        let dependency: Value = serde_json::from_slice(&fs::read(&path)?)?;
        ensure!(
            dependency.get(0).and_then(Value::as_str) == Some("RM3020-APPLIED-1"),
            "意外的 3020 已应用凭据格式"
        );
        changes.insert(
            p.work.join(PROJECT),
            serde_json::to_vec(&json!({
                "schema":1,"origin":self.origin,"dependency":dependency,"previous":self.previous
            }))?,
        );
        Ok(())
    }
}
