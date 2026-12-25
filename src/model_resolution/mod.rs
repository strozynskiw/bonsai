//! Provider and model resolution facade.

mod implementation;
mod selection;

pub(crate) use selection::{
    ProviderSelection, ProviderSelectionError, ResolvedModelSelection, leave_unconnected_default,
    resolve_model_selection, restore_model,
};

pub(crate) use implementation::*;
