//! Workspace recovery facade.

#[cfg(unix)]
pub(crate) mod fork;
mod implementation;
#[cfg(unix)]
pub(crate) mod rewind;

pub(crate) use implementation::*;
