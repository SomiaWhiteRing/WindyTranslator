//! Python binding for external consumers of the native project index.
use pyo3::exceptions::{PyKeyError, PyValueError};
use pyo3::prelude::*;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
};
use windy_project_index::{self as index, Pair, PictureRow};

fn error(e: io::Error) -> PyErr {
    if e.kind() == io::ErrorKind::InvalidData {
        PyValueError::new_err(e.to_string())
    } else {
        e.into()
    }
}

#[pyclass(frozen, module = "core._windy_core")]
pub struct Catalog(index::Catalog);
#[pyclass(frozen, module = "core._windy_core")]
pub struct Progress(index::Progress);

#[pymethods]
impl Catalog {
    #[new]
    fn new(py: Python<'_>, source: PathBuf, results: Option<PathBuf>) -> PyResult<Self> {
        py.detach(|| index::Catalog::new(source, results))
            .map(Self)
            .map_err(error)
    }
    fn with_results(&self, py: Python<'_>, path: PathBuf) -> PyResult<Self> {
        py.detach(|| self.0.with_results(path))
            .map(Self)
            .map_err(error)
    }
    fn names(&self, results: bool) -> Vec<&str> {
        self.0.names(results)
    }
    fn document(&self, results: bool, name: &str) -> PyResult<&str> {
        self.0
            .document(results, name)
            .map_err(|_| PyKeyError::new_err(name.to_owned()))
    }
    fn pictures(&self, py: Python<'_>) -> Vec<PictureRow<'_>> {
        py.detach(|| self.0.pictures())
    }
    fn references(&self, id: &str) -> PyResult<Vec<(&str, &str)>> {
        self.0
            .references(id)
            .map_err(|_| PyKeyError::new_err(id.to_owned()))
    }
    fn scripts(&self, py: Python<'_>, ids: Vec<String>) -> Vec<&str> {
        py.detach(|| self.0.scripts(ids))
    }
    fn progress(
        &self,
        py: Python<'_>,
        groups: HashMap<String, String>,
        labels: HashMap<String, String>,
        excluded: HashSet<String>,
        pictures: HashMap<String, String>,
        issues: HashMap<Pair, String>,
    ) -> PyResult<Progress> {
        py.detach(|| self.0.progress(groups, labels, excluded, pictures, issues))
            .map(Progress)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    PyKeyError::new_err(e.to_string())
                } else {
                    error(e)
                }
            })
    }
}

#[pymethods]
impl Progress {
    fn pairs(&self, group: &str) -> PyResult<Vec<(&str, &str)>> {
        self.0
            .pairs(group)
            .map_err(|_| PyKeyError::new_err(group.to_owned()))
    }
    fn new_pairs(&self, groups: Vec<String>) -> Vec<(&str, &str)> {
        self.0.new_pairs(groups)
    }
    fn summary(&self, drafts: HashSet<Pair>) -> Vec<(&str, usize, usize, usize, bool, bool)> {
        self.0.summary(drafts)
    }
    fn search(&self, py: Python<'_>, query: &str) -> Vec<String> {
        py.detach(|| self.0.search(query))
    }
}
