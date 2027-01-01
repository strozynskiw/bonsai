//! Tests of the event loop, one file per workflow.

use super::*;
use crate::background::{BackgroundTaskEvent, BackgroundTaskRegistry};
use crate::interaction::QuestionOption;
use crate::output::OutputSink;
use crate::plan::SharedPlanStore;
use crate::provider::{
    AuthInput, AuthorizeOutcome, Provider, ProviderFactory, ProviderMetadata, ReasoningSelection,
    StreamedResponse,
};
use crate::tool::test_utils::TestFixture;
use crate::tool::{Tool, ToolOutput, ToolRegistry};
use crate::tui::app::{
    DeferredCommand, DeferredCommandPayload, ModelPickerPane, QueuedInput, ToolActivity, ToolStatus,
};
use crate::tui::event::{CommandEvent, PeerEvent, RunEvent};
use crate::tui::event::{
    CoreAction, EffectAction, InputAction, ModalAction, ModalControlAction, PickerAction,
    ScrollAction,
};
use async_openai::types::chat::{ChatCompletionRequestMessage, ChatCompletionTool};
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};

mod background_tasks;
mod busy_commands;
mod first_run;
mod fixtures;
mod follow_ups;
mod interrupts;
mod layout;
mod memory;
mod models;
mod peers;
mod personas;
mod plan_execution;
mod plans;
mod questions;
mod reviews;
mod saved_plans;
mod session_rotation;
mod sessions;
mod settings;
mod terminal;
mod usage;
mod workflows;

use fixtures::*;
use plan_execution::{drain_tasks, two_phase_plan};
