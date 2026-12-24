//! The current native picture-text entry points. Old single-band scanning and
//! old-layout reconstruction are intentionally not callable by production.
use super::*;
pub fn blocks(layout: &Value) -> Value {
    crate::picture_migration::pipeline::blocks(layout)
}
pub fn prepare(
    p: &Paths,
    modules: &Path,
    folder: &Path,
    frames: &Path,
    code: &str,
    out: &Events,
) -> Result<Value> {
    crate::picture_migration::pipeline::prepare(p, modules, folder, frames, code, out)
}
