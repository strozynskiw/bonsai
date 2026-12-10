//! A tiny case-insensitive `KEY=VALUE` config loader.

pub mod layers;
pub mod parse;

pub use layers::{lookup, overlay};
pub use parse::{parse, Config};
