//! Read-only project snapshots. No Tk, Python callbacks or file writes inside detached work.
mod catalog;
mod pictures;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use std::path::Path;

fn read(path: &Path) -> PyResult<String> {
    let mut text = std::fs::read_to_string(path)?;
    if text.starts_with('\u{feff}') {
        text.drain(..3);
    }
    Ok(text)
}

fn invalid(error: serde_json::Error) -> PyErr {
    PyValueError::new_err(error.to_string())
}

#[pymodule]
fn _windy_core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<catalog::Catalog>()?;
    m.add_class::<catalog::Progress>()?;
    m.add_class::<pictures::Layout>()?;
    m.add_function(wrap_pyfunction!(pictures::script_blocks, m)?)?;
    Ok(())
}
