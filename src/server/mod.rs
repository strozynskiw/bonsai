//! Experimental authenticated server for a single operator-owned workspace.
pub(crate) mod artifacts;
pub(crate) mod auth;
pub(crate) mod config;
pub(crate) mod context;
pub(crate) mod contract;
pub(crate) mod controller;
pub(crate) mod desktop;
mod desktop_trust;
pub(crate) mod export;
pub(crate) mod http;
pub(crate) mod images;
pub(crate) mod inspection;
pub(crate) mod mentions;
pub(crate) mod models;
pub(crate) mod pool;
mod provider_setup;
pub(crate) mod queue;
pub(crate) mod sink;
mod startup;
pub(crate) mod ui;
pub(crate) use startup::{prepare_runtime, run};
#[cfg(test)]
mod tests;
