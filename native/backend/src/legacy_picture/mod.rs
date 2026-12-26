//! Direct transcription of the f788 picture-reading functions.
//!
//! Each stage has its own original oracle comparison. The production
//! runtime uses the original reading/rendering order and independently
//! certifies physical source/write authority. Old saved layouts are not input.
pub(crate) mod bitmap;
pub(crate) mod decode;
pub(crate) mod font;
pub(crate) mod locator;
pub(crate) mod style;
pub(crate) mod types;

pub(crate) mod background;
pub(crate) mod joining;
pub(crate) mod project;
pub(crate) mod project_scan;
pub(crate) mod roles;
pub(crate) mod system_tables;

pub(crate) mod recognition;
#[cfg(windows)]
mod panel_ocr;
pub(crate) mod region;

#[cfg(test)]
pub(crate) mod stage_oracle;

pub(crate) mod layout;

#[cfg(test)]
mod isolated_scan;
pub(crate) mod target_glyph;

pub(crate) mod native_source;
pub(crate) mod native_source_types;

pub(crate) mod indexed_canvas;
pub(crate) mod render_helpers;

pub(crate) mod paint_geometry;

pub(crate) mod paint_error;
pub(crate) mod paint_strokes;
pub(crate) mod palette_style;
pub(crate) mod renderer;

pub(crate) mod write_proof;

pub(crate) mod write_gate;

pub(crate) mod catalog_export;
pub(crate) mod runtime;
pub(crate) mod selection;

pub(crate) mod manual;

pub(crate) mod read_lease;

pub(crate) mod residual_truecolor;

pub(crate) mod residual_indexed;
