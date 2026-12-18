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
        windy_project_index::picture_blocks(&path, &multiline).map_err(|err| {
            if err.kind() == std::io::ErrorKind::InvalidData {
                PyValueError::new_err(err.to_string())
            } else {
                err.into()
            }
        })
    })
}
