//! Workspace recovery facade.

pub(crate) mod fork;
mod implementation;
pub(crate) mod rewind;

#[cfg(test)]
pub(crate) use implementation::tests::recovery_fixture;
pub(crate) use implementation::*;
