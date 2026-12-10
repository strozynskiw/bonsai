//! Human-friendly duration formatting and parsing.

mod format;
mod parse;

pub use format::format_duration;
pub use parse::{parse_duration, DurationParseError};
