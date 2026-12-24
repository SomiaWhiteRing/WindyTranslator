#![allow(dead_code)]
//! Full picture backend migration, kept separate until complete acceptance.
pub(crate) mod types;
pub(crate) mod source;
pub(crate) mod roles;
pub(crate) mod glyph;
pub(crate) mod locator;
pub(crate) mod joining;
pub(crate) mod fields;
pub(crate) mod paper;
pub(crate) mod render;
pub(crate) mod pipeline;

#[cfg(test)]
mod pipeline_source_fixture;
