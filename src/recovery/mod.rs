//! Workspace recovery facade.

mod implementation;
#[cfg(unix)]
pub(crate) mod rewind;

pub(crate) use implementation::*;
