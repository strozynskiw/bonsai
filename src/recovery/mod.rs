//! Workspace recovery facade.

#[cfg(unix)]
pub(crate) mod fork;
mod implementation;
#[cfg(unix)]
pub(crate) mod rewind;

#[cfg(test)]
pub(crate) use implementation::tests::recovery_fixture;
pub(crate) use implementation::*;
