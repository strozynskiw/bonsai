//! Foreground tool settlement and recovery of interrupted delegations.

use super::tools::is_delegation_call;
use super::*;
use futures::future::join_all;

/// A foreground child pauses between billed turns until the parent has
/// checkpointed the new usage. Detached work runs in its own task and never
/// inherits this channel.
struct ChildProgress {
    call_id: String,
    lane_id: String,
    totals: UsageTotals,
    turns: Vec<UsageTurn>,
    resume: tokio::sync::oneshot::Sender<()>,
}

enum BatchEvent {
    Progress(ChildProgress),
    Finished(usize, Box<ToolCallResult>, Option<u64>),
}

tokio::task_local! {
    static CHILD_PROGRESS: mpsc::UnboundedSender<BatchEvent>;
}

pub(super) async fn checkpoint_child_progress(child: &Agent) {
    if child.execution_lane.kind != ExecutionLaneKind::Subagent {
        return;
    }
    let Ok(sender) = CHILD_PROGRESS.try_with(Clone::clone) else {
        return;
    };
    let Some(call_id) = crate::tool::current_tool_call_id() else {
        return;
    };
    let (resume, checkpointed) = tokio::sync::oneshot::channel();
    if sender
        .send(BatchEvent::Progress(ChildProgress {
            call_id,
            lane_id: child.execution_lane.id.clone(),
            totals: child.usage_totals(),
            turns: child.usage_turns().to_vec(),
            resume,
        }))
        .is_ok()
    {
        let _ = checkpointed.await;
    }
}

/// How much of each child's ledger the parent has already absorbed. A batch
/// runs several children in one call, so a call can have more than one lane.
type ChildLanes = HashMap<String, (usize, UsageTotals)>;

#[derive(Default)]
struct DelegationProgress {
    // The append-only ledger keeps its original sequence numbers across
    // sibling completions. Totals remain provisional until each call settles.
    active: HashMap<String, ChildLanes>,
    checkpointed: bool,
}

impl DelegationProgress {
    fn totals(&self, parent: UsageTotals) -> UsageTotals {
        let children = self.active.values().flat_map(HashMap::values);
        combined_usage(std::iter::once(parent).chain(children.map(|(_, usage)| *usage)))
    }
}

impl Agent {
    /// Settle each call independently so cancellation only interrupts unfinished
    /// work. The conversation still receives replies in declaration order.
    pub(super) async fn run_tool_batch(
        &mut self,
        batch: Vec<ToolCall>,
        env: &ToolCallEnv<'_>,
        interrupted_mid_tools: &mut bool,
        queued_messages: &mut QueuedMessageState<'_, '_>,
        launch_group_id: Option<&str>,
    ) -> Vec<ToolCallResult> {
        let ToolCallEnv {
            sink,
            cancellation_token,
            ..
        } = env;
        let started_calls = batch
            .iter()
            .map(|tool_call| {
                ToolCallStart::new(
                    tool_call.id.clone(),
                    tool_call.name.clone(),
                    tool_call.arguments.clone(),
                )
            })
            .collect::<Vec<_>>();
        sink.tool_calls_started(&started_calls);

        let parallel = batch.len() > 1;
        let durable = launch_group_id.is_some()
            && self.session_storage.is_some()
            && self.parent_session_id().is_some();
        let (sender, mut events) = mpsc::unbounded_channel();
        let count = batch
            .iter()
            .filter(|call| is_delegation_call(&env.tool_registry, call))
            .count();
        let delegation_cancellation = (count > 0
            && (queued_messages.receiver.is_some() || self.goal_run_lease.is_some()))
        .then(|| cancellation_token.child_token());
        let mut ordinal = 0;
        let calls = join_all(batch.into_iter().enumerate().map(|(index, call)| {
            let sender = sender.clone();
            let mut task_env = env.clone();
            #[cfg(test)]
            if !std::ptr::eq(task_env.tool_decisions, env.tool_decisions) {
                crate::agent::work_counts::read(0, 0, env.tool_decisions.reads.len());
            }
            let delegate = is_delegation_call(&env.tool_registry, &call);
            if delegate {
                task_env.delegation_cancellation = delegation_cancellation.clone();
                task_env.child_budget = env.child_budget.share(ordinal, count);
                ordinal += 1;
            }
            async move {
                let checkpoint = durable && delegate;
                let context =
                    crate::tool::AuthorizationCallContext::new(call.id.clone(), sink.clone());
                // A foreground child polls its tools on the parent's stack.
                // Keep the large execution future out of both nested scopes.
                let tool = Box::pin(Self::execute_single_tool_call(task_env, call, parallel));
                let execution = crate::tool::with_authorization_call_context(context, tool);
                let (result, denial) = if checkpoint {
                    CHILD_PROGRESS.scope(sender.clone(), execution).await
                } else {
                    execution.await
                };
                let _ = sender.send(BatchEvent::Finished(index, Box::new(result), denial));
            }
        }));
        drop(sender);
        let calls = crate::agent::delegation_budget::run_wave(env.child_budget, count, calls);

        let invalidation = self
            .goal_run_lease
            .as_ref()
            .map(crate::goal::GoalRunLease::invalidation);
        let calls = async move {
            tokio::pin!(calls);
            if let Some(token) = delegation_cancellation {
                tokio::select! {
                    biased;
                    _ = async {
                        match invalidation {
                            Some(goal) => goal.cancelled().await,
                            None => std::future::pending().await,
                        }
                    } => token.cancel(),
                    _ = queued_messages.wait_for_replacement() => token.cancel(),
                    _ = &mut calls => return,
                }
            }
            // Keep polling the same futures: their terminal events carry all
            // usage and completed siblings must not be reported a second time.
            calls.await;
        };

        // Drive the tools even while SQLite is busy. A sibling may need to
        // finish an authorization write before the checkpoint can take the lock.
        let settle = async {
            let mut settled = Vec::with_capacity(started_calls.len());
            let mut ledger = DelegationProgress::default();
            while let Some(event) = events.recv().await {
                let (index, completed, denial) = match event {
                    BatchEvent::Progress(update) => {
                        let ChildProgress {
                            call_id,
                            lane_id,
                            totals,
                            turns,
                            resume,
                        } = update;
                        let lanes = ledger.active.entry(call_id.clone()).or_default();
                        self.absorb_child_turns(&call_id, &turns, lanes, launch_group_id);
                        lanes.insert(lane_id, (turns.len(), totals));
                        self.checkpoint_delegations(&settled, &mut ledger, sink, false)
                            .await;
                        let _ = resume.send(());
                        continue;
                    }
                    BatchEvent::Finished(index, result, denial) => (index, *result, denial),
                };
                let ToolCallResult {
                    call,
                    output: result,
                    ..
                } = &completed;
                let lanes = ledger.active.remove(&call.id).unwrap_or_default();
                if let Some(totals) = result.usage_totals().or_else(|| {
                    (!lanes.is_empty())
                        .then(|| combined_usage(lanes.values().map(|(_, usage)| *usage)))
                }) {
                    self.absorb_usage_totals(totals);
                }
                if let Some(turns) = result.usage_turns() {
                    self.absorb_child_turns(&call.id, turns, &lanes, launch_group_id);
                }
                let checkpoint = durable
                    && is_delegation_call(&env.tool_registry, call)
                    && !matches!(result, ToolOutput::SubagentStarted { .. });
                settled.push((index, completed));
                if checkpoint {
                    self.checkpoint_delegations(&settled, &mut ledger, sink, true)
                        .await;
                }
                if let Some((_, completed)) = settled.last() {
                    completed.report(sink, denial);
                }
            }
            settled.sort_unstable_by_key(|(index, _)| *index);
            settled.into_iter().map(|(_, outcome)| outcome).collect()
        };
        let batch = crate::interaction::observe_permission_denials(async {
            // Keep the nested agent future small on the parent run-loop stack.
            let (_, results) = tokio::join!(Box::pin(calls), Box::pin(settle));
            results
        });
        let ((results, denials), reviews) = crate::approval_review::collect_usage(batch).await;
        for review in &reviews {
            self.usage.absorb_side_call(review);
        }
        *interrupted_mid_tools |= cancellation_token.is_cancelled();
        self.note_completion_permission_denials(denials);
        results
    }

    /// Write only at effect boundaries. Placeholders live exclusively in the
    /// snapshot and are replaced atomically by the applied results.
    pub(super) async fn checkpoint_effects(&self, pending: &[&str]) -> Result<()> {
        let transcript = self
            .mutation_transcript
            .as_ref()
            .context("missing checkpoint recorder")?;
        let storage = self
            .session_storage
            .as_ref()
            .context("missing checkpoint storage")?;
        let session = self
            .parent_session_id()
            .context("missing checkpoint session")?;
        let ticket = crate::persistence::SnapshotTicket::new(storage, session);
        let mut state = crate::persistence::AgentStateSnapshot::capture(self);
        self.balance_checkpoint_calls(state.context_mut(), &[], pending)?;
        if !pending.is_empty() {
            state.mark_effects_uncertain();
        }
        let rows = transcript();
        let writer = ticket
            .lock()
            .await
            .context("mutation checkpoint was superseded")?;
        writer.persist_agent_checkpoint(&state, Some(&rows)).await
    }

    async fn checkpoint_delegations(
        &self,
        settled: &[(usize, ToolCallResult)],
        ledger: &mut DelegationProgress,
        sink: &SharedSink,
        result_changed: bool,
    ) {
        let Some(storage) = &self.session_storage else {
            return;
        };
        let Some(session) = self.parent_session_id() else {
            return;
        };
        let ticket = crate::persistence::SnapshotTicket::new(storage, session);
        let totals = ledger.totals(self.usage_totals());
        let result = async {
            let writer = ticket
                .lock()
                .await
                .context("delegation checkpoint was superseded")?;
            if ledger.checkpointed && !result_changed {
                // The parent context has not changed since the preceding
                // checkpoint. Avoid rewriting the conversation on every read.
                return writer.persist_child_usage(totals, self.usage_turns()).await;
            }
            let mut state = crate::persistence::AgentStateSnapshot::capture(self);
            state.set_usage_totals(totals);
            self.balance_checkpoint_calls(state.context_mut(), settled, &[])?;
            writer.persist_agent_checkpoint(&state, None).await
        }
        .await;
        ledger.checkpointed = result.is_ok();
        if let Err(error) = result {
            sink.status(&format!("Could not checkpoint delegated result: {error:#}"));
        }
    }

    /// Keep a complete provider turn on disk without exposing provisional
    /// replies to the running agent. Each completion replaces its placeholder.
    fn balance_checkpoint_calls(
        &self,
        context: &mut ContextMessageSnapshot,
        settled: &[(usize, ToolCallResult)],
        pending: &[&str],
    ) -> Result<()> {
        let Some(index) = context
            .messages
            .iter()
            .rposition(|message| matches!(message, ChatCompletionRequestMessage::Assistant(_)))
        else {
            return Ok(());
        };
        let Some(calls) = assistant_tool_calls(&context.messages[index]) else {
            return Ok(());
        };
        let answered = context.messages[index + 1..]
            .iter()
            .filter_map(tool_message_call_id)
            .collect::<HashSet<_>>();
        let mut next = self.next_message_id;
        for call in calls {
            if answered.contains(&call.call_id) {
                continue;
            }
            let interrupted = if pending.contains(&call.call_id.as_str()) {
                "Error: interrupted during tool execution, outcome unknown. Do not replay this action. Re-read affected files, preserve human edits and report any conflict. Verify the current workspace before claiming success."
            } else {
                INTERRUPTED_TOOL_MESSAGE
            };
            let content = settled
                .iter()
                .find(|(_, completed)| completed.call.id == call.call_id)
                .map_or(interrupted, |(_, completed)| {
                    completed.output.rendered_summary()
                });
            let reply = ChatCompletionRequestToolMessageArgs::default()
                .content(content)
                .tool_call_id(call.call_id)
                .build()?;
            context
                .messages
                .push(ChatCompletionRequestMessage::Tool(reply));
            context.ids.push(format_context_message_id(next));
            next = next.saturating_add(1);
        }
        Ok(())
    }

    fn absorb_child_turns(
        &mut self,
        call_id: &str,
        turns: &[UsageTurn],
        lanes: &ChildLanes,
        launch_group_id: Option<&str>,
    ) {
        // Every update carries the complete child ledger again.
        let mut seen = HashMap::<&str, usize>::new();
        let mut attributed = turns
            .iter()
            .filter(|turn| {
                let count = seen.entry(&turn.lane_id).or_default();
                *count += 1;
                lanes
                    .get(&turn.lane_id)
                    .is_none_or(|(absorbed, _)| *count > *absorbed)
            })
            .cloned()
            .collect::<Vec<_>>();
        for turn in &mut attributed {
            turn.attach_parent_context(call_id, launch_group_id);
        }
        self.absorb_usage_turns(&attributed);
    }
}
