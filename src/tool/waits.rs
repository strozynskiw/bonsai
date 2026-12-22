//! Surface capabilities shared by task, terminal and peer tools.
use super::{ToolExecutionContext, ToolOutput};
use crate::background_wake::{BackgroundWakeCoordinator, TerminalWaitRegistration};
use crate::protocol::wait::WaitReason;
use crate::terminal::{TerminalRegistry, TerminalSnapshot};
use anyhow::Result;
use std::{sync::Arc, time::Duration};

#[derive(Debug, Clone)]
pub(crate) enum WaitCapability {
    Inline,
    Parkable(Arc<BackgroundWakeCoordinator>),
}

#[derive(Debug)]
pub(super) struct TerminalWait<'a> {
    pub id: &'a str,
    pub observed_version: Option<u64>,
    pub output_threshold: Option<usize>,
    pub seconds: Option<u64>,
    pub fallback_key: &'static str,
}

impl WaitCapability {
    pub(super) fn can_park(&self) -> bool {
        matches!(self, Self::Parkable(_))
    }

    pub(super) fn coordinator<'a>(
        &'a self,
        context: Option<&'a ToolExecutionContext>,
    ) -> Option<&'a Arc<BackgroundWakeCoordinator>> {
        match self {
            Self::Inline => None,
            Self::Parkable(default) => Some(
                context
                    .and_then(ToolExecutionContext::background_wakes)
                    .unwrap_or(default),
            ),
        }
    }

    pub(super) async fn terminal(
        &self,
        registry: &TerminalRegistry,
        context: Option<&ToolExecutionContext>,
        request: TerminalWait<'_>,
    ) -> Result<ToolOutput> {
        let TerminalWait {
            id,
            observed_version,
            output_threshold,
            seconds,
            fallback_key,
        } = request;
        let Some(coordinator) = self.coordinator(context) else {
            let snapshot = registry
                .wait_for_terminal(id, Duration::from_secs(seconds.unwrap_or(1)))
                .await?;
            return Ok(terminal_output(id, &snapshot));
        };
        let key = context.map_or(fallback_key, ToolExecutionContext::tool_call_id);
        match coordinator
            .register_terminal_current(id, key, observed_version, output_threshold, seconds)
            .await?
        {
            TerminalWaitRegistration::Ready(snapshot) => Ok(terminal_output(id, &snapshot)),
            TerminalWaitRegistration::Parked(wait) => Ok(ToolOutput::WaitStarted {
                message: format!(
                    "Waiting for {id} from semantic version {}.",
                    wait.observed_version
                ),
                reason: WaitReason::BackgroundWork(wait),
            }),
        }
    }
}

/// Frames a terminal's screen and scrollback as untrusted model input.
pub(super) fn terminal_output(id: &str, snapshot: &TerminalSnapshot) -> ToolOutput {
    let (output, _) = snapshot.model_output();
    ToolOutput::untrusted_context(format!("terminal:{id}"), &output)
}
