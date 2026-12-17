use crate::{invalid, read};
use indexmap::IndexMap;
use pyo3::exceptions::{PyKeyError, PyValueError};
use pyo3::prelude::*;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Deserialize)]
struct Package {
    assets: IndexMap<String, Box<RawValue>>,
    picture_types: HashMap<String, String>,
    atlases: Vec<String>,
}

#[derive(Deserialize)]
struct Region {
    file: String,
    kind: String,
    text: String,
    inline_art: Option<Box<RawValue>>,
}

// Pixel masks and layout geometry are only decoded by Python for visible images.
#[pyclass(frozen, module = "core._windy_core")]
pub struct Layout {
    data: Package,
    regions: Vec<Region>,
}

#[pymethods]
impl Layout {
    #[new]
    fn new(py: Python<'_>, path: PathBuf) -> PyResult<Self> {
        py.detach(|| {
            let data: Package = serde_json::from_str(&read(&path)?).map_err(invalid)?;
            let regions = data
                .assets
                .values()
                .map(|raw| {
                    let region: Region = serde_json::from_str(raw.get()).map_err(invalid)?;
                    if !data.picture_types.contains_key(&region.file) {
                        return Err(PyValueError::new_err("Missing picture type"));
                    }
                    Ok(region)
                })
                .collect::<PyResult<_>>()?;
            Ok(Layout { data, regions })
        })
    }

    fn metadata(&self) -> Vec<(&str, &str, &str, &str, &str)> {
        self.data
            .assets
            .keys()
            .zip(&self.regions)
            .map(|(id, r)| {
                (
                    id.as_str(),
                    r.file.as_str(),
                    r.kind.as_str(),
                    r.text.as_str(),
                    self.data.picture_types[&r.file].as_str(),
                )
            })
            .collect()
    }

    fn inline_art(&self) -> HashMap<&str, &str> {
        self.data
            .assets
            .keys()
            .zip(&self.regions)
            .filter_map(|(id, r)| r.inline_art.as_ref().map(|v| (id.as_str(), v.get())))
            .collect()
    }

    fn atlases(&self) -> Vec<&str> {
        self.data.atlases.iter().map(String::as_str).collect()
    }

    fn region(&self, id: &str) -> PyResult<&str> {
        self.data
            .assets
            .get(id)
            .map(|v| v.get())
            .ok_or_else(|| PyKeyError::new_err(id.to_owned()))
    }
}

// Keep counted blocks separate from message bodies, which can contain literal
// marker lines. The caller supplies the same marker set used for JSON release.
#[pyfunction]
pub fn script_blocks(
    py: Python<'_>,
    path: PathBuf,
    multiline: HashSet<String>,
) -> PyResult<Vec<(String, String)>> {
    py.detach(|| {
        let bytes = std::fs::read(path)?;
        let decoded = String::from_utf8_lossy(&bytes);
        let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
        let normalized;
        let text = if text.contains('\r') {
            normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            normalized.as_str()
        } else {
            text
        };
        let lines: Vec<_> = text.split_terminator('\n').collect();
        let mut blocks = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            i += 1;
            let Some((marker, _)) = line
                .trim()
                .strip_prefix('#')
                .and_then(|s| s.split_once('#'))
            else {
                continue;
            };
            if marker == "PictureText" {
                let invalid_header =
                    || PyValueError::new_err(format!("Invalid PictureText header at line {i}"));
                let (count, id) = line
                    .strip_prefix("#PictureText# ")
                    .and_then(|s| s.split_once(' '))
                    .ok_or_else(invalid_header)?;
                if count.starts_with('0')
                    || !count.bytes().all(|c| c.is_ascii_digit())
                    || id.is_empty()
                    || !id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                {
                    return Err(invalid_header());
                }
                let end = count
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| i.checked_add(n))
                    .filter(|n| lines.get(*n) == Some(&"##"))
                    .ok_or_else(|| {
                        PyValueError::new_err(format!("Incomplete PictureText block at line {i}"))
                    })?;
                blocks.push((id.to_owned(), lines[i..end].join("\n")));
                i = end + 1;
            } else if multiline.contains(marker)
                || marker == "Choice"
                || marker.starts_with("PluginCommand_")
            {
                while i < lines.len() && lines[i].trim() != "##" {
                    i += 1;
                }
                i += 1;
            } else if !marker.is_empty() {
                i += 1;
            }
        }
        Ok(blocks)
    })
}
