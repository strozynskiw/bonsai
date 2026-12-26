//! Self-review diff and prompt facade.

pub(crate) mod checkout;
mod implementation;
pub(crate) mod pull_request;

pub use implementation::*;
