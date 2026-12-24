#![allow(dead_code)]
//! Full picture backend migration, kept separate until complete acceptance.
pub(crate) mod fields;
pub(crate) mod glyph;
pub(crate) mod grid;
pub(crate) mod joining;
pub(crate) mod locator;
pub(crate) mod paper;
pub(crate) mod pipeline;
pub(crate) mod render;
pub(crate) mod roles;
pub(crate) mod source;
mod spool;
pub(crate) mod types;

#[cfg(test)]
mod pipeline_source_fixture;

pub(crate) mod manual;

#[cfg(test)]
mod grid_render_fixture;
