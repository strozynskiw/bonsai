//! Foreground tool settlement and recovery of interrupted delegations.

use super::tools::is_delegation_call;
use super::*;
use crate::agent::usage_ledger::SessionUsage;
use futures::future::join_all;

/// A foreground child pauses between billed turns until the parent has
/// checkpointed the new usage. Detached work runs in its own task and never
/// inherits this channel.
struct ChildProgress {
    call_id: String,
    lane_id: String,
    totals: UsageTotals,
    turns: Vec<UsageTurn>,
    resume: tokio::sync::oneshot::Sender<Result<(), ()>>,
}

enum BatchEvent {
    Progress(ChildProgress),
    Finished(usize, Box<ToolCallResult>),
}

tokio::task_local! {
    static CHILD_PROGRESS: mpsc::UnboundedSender<BatchEvent>;
}

pub(super) async fn checkpoint_child_progress(child: &mut Agent) -> Result<()> {
    if child.execution_lane.kind != ExecutionLaneKind::Subagent {
        return Ok(());
    }
    let Ok(sender) = CHILD_PROGRESS.try_with(Clone::clone) else {
        return Ok(());
    };
    let call_id =
        crate::tool::current_tool_call_id().context("Missing parent for worker checkpoint")?;
    let (resume, checkpointed) = tokio::sync::oneshot::channel();
    sender
        .send(BatchEvent::Progress(ChildProgress {
            call_id,
            lane_id: child.execution_lane.id.clone(),
            totals: child.usage_totals(),
            turns: child.usage_turns().to_vec(),
            resume,
        }))
        .map_err(|_| anyhow::anyhow!("Parent stopped before saving worker progress"))?;
    // Only a committed transaction releases the worker. A dropped reply
    // also stops this turn before permissions, hooks or tools can run.
    // A worker timeout can drop this future before the reply arrives.
    child.worker_checkpoint = WorkerCheckpoint::AwaitingParent;
    checkpointed
        .await
        .context("Parent stopped before confirming worker progress")?
        .map_err(|()| {
            anyhow::anyhow!("Could not save worker progress. Stopped before running the next tool.")
        })?;
    child.worker_checkpoint = WorkerCheckpoint::Ready;
    Ok(())
}

/// A provider response is billed before the worker executes its tools.
/// Its next checkpoint fills in inspection evidence for that same row.
/// Track slots by worker, not by session-wide lane number. Siblings can
/// interleave and a resumed session may reuse a worker id.
#[derive(Default)]
struct ChildLedger {
    slots: Vec<usize>,
    totals: UsageTotals,
}

type ChildLanes = HashMap<String, ChildLedger>;

impl ChildLedger {
    fn record(
        &mut self,
        usage: &mut SessionUsage,
        call_id: &str,
        turns: &[UsageTurn],
        launch_group_id: Option<&str>,
    ) {
        for (&slot, update) in self.slots.iter().zip(turns) {
            let saved = &mut usage.turns_mut()[slot];
            saved.inspection_executed = update.inspection_executed;
            saved.inspection_reused = update.inspection_reused;
            saved.inspection_rejected = update.inspection_rejected;
            saved.inspection_returned_chars = update.inspection_returned_chars;
            saved.inspection_avoided_chars = update.inspection_avoided_chars;
            saved.delegated_parent_overlap = update.delegated_parent_overlap;
            saved.inspection_batch = update.inspection_batch.clone();
            saved.remove_child_inspection_text();
        }
        let Some(fresh) = turns.get(self.slots.len()..) else {
            return;
        };
        if fresh.is_empty() {
            return;
        }
        let mut attributed = fresh.to_vec();
        for row in &mut attributed {
            row.attach_parent_context(call_id, launch_group_id);
        }
        let first = usage.usage_turns.len();
        usage.absorb_turns(&attributed);
        self.slots.extend(first..usage.usage_turns.len());
    }

    fn settle(
        mut lanes: ChildLanes,
        usage: &mut SessionUsage,
        call_id: &str,
        turns: &[UsageTurn],
        launch_group_id: Option<&str>,
    ) {
        // A batch concatenates each worker's complete ledger in finish order.
        // Each starts at seq 1. Keep nested review and compaction rows with
        // their owner even if the same reviewer lane appears in both.
        for child in turns.chunk_by(|_, next| next.seq != 1) {
            let mut ledger = lanes.remove(&child[0].lane_id).unwrap_or_default();
            ledger.record(usage, call_id, child, launch_group_id);
        }
    }
}

struct DelegationProgress {
    // Totals remain provisional until each call settles.
    active: HashMap<String, ChildLanes>,
    batch_start: usize,
    saved: Option<UsageBaseline>,
}

impl DelegationProgress {
    fn new(agent: &Agent) -> Self {
        Self {
            active: HashMap::new(),
            batch_start: agent.usage_turns().len(),
            saved: None,
        }
    }

    fn totals(&self, parent: UsageTotals) -> UsageTotals {
        let children = self.active.values().flat_map(HashMap::values);
        combined_usage(std::iter::once(parent).chain(children.map(|child| child.totals)))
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
                let (mut result, denial) = if checkpoint {
                    CHILD_PROGRESS.scope(sender.clone(), execution).await
                } else {
                    execution.await
                };
                result.denial = denial;
                let _ = sender.send(BatchEvent::Finished(index, Box::new(result)));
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
            let mut ledger = DelegationProgress::new(self);
            while let Some(event) = events.recv().await {
                let (index, completed) = match event {
                    BatchEvent::Progress(update) => {
                        let ChildProgress {
                            call_id,
                            lane_id,
                            totals,
                            turns,
                            resume,
                        } = update;
                        let child = ledger
                            .active
                            .entry(call_id.clone())
                            .or_default()
                            .entry(lane_id)
                            .or_default();
                        child.record(&mut self.usage, &call_id, &turns, launch_group_id);
                        child.totals = totals;
                        let saved = self
                            .checkpoint_delegations(&settled, &mut ledger, false)
                            .await;
                        let _ = resume.send(saved.map_err(|_| ()));
                        continue;
                    }
                    BatchEvent::Finished(index, result) => (index, *result),
                };
                let ToolCallResult {
                    call,
                    output: result,
                    ..
                } = &completed;
                let lanes = ledger.active.remove(&call.id).unwrap_or_default();
                if let Some(totals) = result.usage_totals().or_else(|| {
                    (!lanes.is_empty())
                        .then(|| combined_usage(lanes.values().map(|child| child.totals)))
                }) {
                    self.absorb_usage_totals(totals);
                }
                if let Some(turns) = result.usage_turns() {
                    ChildLedger::settle(lanes, &mut self.usage, &call.id, turns, launch_group_id);
                }
                let checkpoint = durable
                    && is_delegation_call(&env.tool_registry, call)
                    && !matches!(result, ToolOutput::SubagentStarted { .. });
                settled.push((index, completed));
                if checkpoint
                    && self
                        .checkpoint_delegations(&settled, &mut ledger, true)
                        .await
                        .is_err()
                {
                    sink.status("Could not save the delegated result. Check available storage before retrying.");
                }
                if let Some((_, completed)) = settled.last() {
                    completed.report(sink);
                }
            }
            settled.sort_unstable_by_key(|(index, _)| *index);
            settled
                .into_iter()
                .map(|(_, outcome)| outcome)
                .collect::<Vec<_>>()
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
        self.note_completion_permission_denials(denials.user, denials.redirected);
        for result in &results {
            if result.status == crate::output::ToolExecutionStatus::Failed
                && denials.unavailable.contains(&result.call.id)
            {
                self.completion
                    .unavailable_approvals
                    .insert(approval_fingerprint(&result.call));
            }
        }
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
        result_changed: bool,
    ) -> Result<()> {
        let storage = self
            .session_storage
            .as_ref()
            .context("Missing delegation storage")?;
        let session = self.parent_session_id().context("Missing parent session")?;
        let ticket = crate::persistence::SnapshotTicket::new(storage, session);
        let totals = ledger.totals(self.usage_totals());
        let result = async {
            let writer = ticket.lock_required().await;
            if !result_changed && let Some(previous) = ledger.saved {
                // A worker can still fill in inspections anywhere in this batch.
                // Revisit earlier turns if a resumed lane backfilled cache usage.
                let stable_prefix = ledger.batch_start.min(previous.start(self));
                return writer
                    .persist_usage_checkpoint(totals, self.usage_turns(), stable_prefix)
                    .await;
            }
            let mut state = crate::persistence::AgentStateSnapshot::capture(self);
            state.set_usage_totals(totals);
            self.balance_checkpoint_calls(state.context_mut(), settled, &[])?;
            writer.persist_agent_checkpoint(&state, None).await
        }
        .await;
        // After a rollback the next save must reconcile the full snapshot.
        ledger.saved = result.is_ok().then(|| UsageBaseline::capture(self));
        result.inspect_err(|error| {
            tracing::warn!(error = %crate::redact::redact(&format!("{error:#}")), "worker checkpoint failed");
        })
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
        let mut at = Self::tool_reply_position(&context.messages);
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
                .insert(at, ChatCompletionRequestMessage::Tool(reply));
            context.ids.insert(at, format_context_message_id(next));
            at += 1;
            next = next.saturating_add(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{ContextRewriteKind, UsageTurnStatus};
    use crate::storage::test_utils::usage_turn;

    struct UnusedProvider;

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for UnusedProvider {
        async fn stream(
            &self,
            _: &[ChatCompletionRequestMessage],
            _: &[ChatCompletionTool],
            _: CancellationToken,
            _: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            panic!("no model call expected during checkpoint")
        }
    }

    fn checkpoint_agent(fixture: &crate::tool::test_utils::TestFixture) -> Agent {
        let tools = Arc::new(ToolRegistry::new());
        Agent::builder(
            Box::new(UnusedProvider),
            tools.clone(),
            tools,
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .build()
        .unwrap()
    }

    #[tokio::test]
    async fn foreground_worker_requires_a_positive_checkpoint_reply() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut child = checkpoint_agent(&fixture);
        child.set_execution_lane(ExecutionLane::subagent("sub-1"));
        child.record_usage(
            Some(TokenUsage {
                prompt_tokens: 11,
                completion_tokens: 7,
                ..Default::default()
            }),
            false,
        );

        // Non-durable/detached workers have no channel.
        checkpoint_child_progress(&mut child).await.unwrap();
        let (sender, mut events) = mpsc::unbounded_channel();
        // A worker enrolled in the protocol cannot silently skip a missing call id.
        assert!(
            CHILD_PROGRESS
                .scope(sender.clone(), checkpoint_child_progress(&mut child))
                .await
                .is_err()
        );
        async fn request(child: &mut Agent) -> Result<()> {
            let context = crate::tool::AuthorizationCallContext::new(
                "group".to_owned(),
                Arc::new(crate::output::StdoutSink),
            );
            crate::tool::with_authorization_call_context(context, checkpoint_child_progress(child))
                .await
                .0
        }
        let mut pending = Box::pin(CHILD_PROGRESS.scope(sender.clone(), request(&mut child)));
        assert!(futures::poll!(pending.as_mut()).is_pending());
        let BatchEvent::Progress(update) = events.try_recv().unwrap() else {
            panic!("expected a progress event");
        };
        assert_eq!(update.call_id, "group");
        assert_eq!(update.lane_id, "sub-1");
        assert_eq!(update.totals.prompt_tokens, 11);
        assert_eq!(update.turns.len(), 1);
        // The parent received the update but disappeared without confirming it.
        drop(update.resume);
        assert!(pending.await.is_err());

        // A send to a closed receiver must fail just as safely.
        drop(events);
        assert!(
            CHILD_PROGRESS
                .scope(sender, request(&mut child))
                .await
                .is_err()
        );
        assert_eq!(child.usage_totals().completion_tokens, 7);
    }

    #[tokio::test]
    async fn newer_periodic_intent_does_not_skip_foreground_checkpoint() {
        use crate::persistence::SnapshotTicket;
        let fixture = crate::tool::test_utils::TestFixture::new();
        let db = crate::storage::test_utils::TestStorage::new().await;
        let session = db.start_session().await;
        let mut parent = checkpoint_agent(&fixture);
        parent.set_execution_lane(ExecutionLane::parent(session.to_string()));
        parent.enable_session_checkpoints(db.storage.clone());
        let mut ledger = DelegationProgress::new(&parent);
        for seq in 1..=2 {
            // First the full snapshot, then the usage-only fast path.
            parent.record_usage(
                Some(TokenUsage {
                    prompt_tokens: 11,
                    completion_tokens: 7,
                    ..Default::default()
                }),
                false,
            );
            let lock = crate::persistence::flush::write_lock_for_tests().await;
            let before = SnapshotTicket::new(&db.storage, session).stamp();
            let mut checkpoint = Box::pin(parent.checkpoint_delegations(&[], &mut ledger, false));
            assert!(futures::poll!(checkpoint.as_mut()).is_pending());
            assert!(
                !before.is_current(),
                "checkpoint must already have a ticket"
            );
            let _frame = SnapshotTicket::new(&db.storage, session);
            drop(lock);
            checkpoint.await.unwrap();
            let saved = db
                .storage
                .load_runtime_session_snapshot(session)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.usage_turns.len(), seq);
        }
    }

    fn row(owner: &str, seq: usize, chars: usize) -> UsageTurn {
        let mut row = usage_turn(seq, UsageTurnStatus::Reported, ContextRewriteKind::None);
        row.lane_kind = ExecutionLaneKind::Subagent;
        row.lane_id = owner.to_owned();
        row.inspection_returned_chars = chars;
        row
    }

    fn report(
        progress: &mut DelegationProgress,
        agent: &mut Agent,
        call: &str,
        turns: &[UsageTurn],
    ) {
        let child = progress
            .active
            .entry(call.into())
            .or_default()
            .entry(turns[0].lane_id.clone())
            .or_default();
        child.totals.prompt_tokens = turns.iter().filter_map(|row| row.prompt_tokens).sum();
        child.totals.completion_tokens = turns.iter().filter_map(|row| row.completion_tokens).sum();
        child.record(&mut agent.usage, call, turns, Some("group"));
    }

    #[tokio::test]
    async fn delegation_progress_revisits_only_mutable_rows_and_recovers_failed_saves() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let db = crate::storage::test_utils::TestStorage::new().await;
        let session = db.start_session().await;
        let mut agent = checkpoint_agent(&fixture);
        agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
        agent.enable_session_checkpoints(db.storage.clone());
        let mut older = row("resumed", 1, 123);
        older.cache_read_input_tokens = None;
        older.cache_creation_input_tokens = None;
        older.cache_measured_input_tokens = None;
        older.actual_cache_read_percent = None;
        agent.restore_usage_totals(2_000, 400, None, None, None);
        agent.usage.absorb_turns(&[older, row("other", 1, 456)]);
        let mut progress = DelegationProgress::new(&agent);
        let db = &db.storage;
        let mut worker = [row("worker", 1, 0), row("worker", 2, 0)];
        report(&mut progress, &mut agent, "a", &worker[..1]);
        agent
            .checkpoint_delegations(&[], &mut progress, false)
            .await
            .unwrap();
        assert_eq!(db.usage_statements.take(), (0, 3));

        report(&mut progress, &mut agent, "b", &[row("worker-b", 1, 7)]);
        worker[0].inspection_returned_chars = 99;
        report(&mut progress, &mut agent, "a", &worker);
        agent
            .checkpoint_delegations(&[], &mut progress, false)
            .await
            .unwrap();
        // Revisit the first worker, then append its sibling and second turn.
        // Neither historical row should cost a SQLite UPDATE.
        assert_eq!(db.usage_statements.take(), (1, 2));

        // A resumed worker now reports cache usage. Force a failed transaction
        // after changing the original row, before inserting the new response.
        let before = db.load_session_snapshot(session).await.unwrap().unwrap();
        assert_eq!(before.summary.prompt_token_count, 5_000);
        report(&mut progress, &mut agent, "c", &[row("resumed", 1, 1)]);
        let mut tx = db.begin_write().await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_resume BEFORE INSERT ON usage_turns
            WHEN NEW.seq = 6 BEGIN SELECT RAISE(ABORT, 'no room'); END",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        agent
            .checkpoint_delegations(&[], &mut progress, false)
            .await
            .unwrap_err();
        assert_eq!(db.usage_statements.take(), (5, 1));
        let saved = db.load_session_snapshot(session).await.unwrap().unwrap();
        assert_eq!(saved.summary.prompt_token_count, 5_000);
        assert_eq!(saved.usage_turns, before.usage_turns);
        assert_eq!(saved.usage_turns.len(), 5);
        assert_eq!(saved.usage_turns[0].cache_read_input_tokens, None);
        assert_eq!(saved.usage_turns[2].inspection_returned_chars, 99);
        assert_eq!(
            saved.usage_turns[3].parent_tool_call_id.as_deref(),
            Some("b")
        );

        let mut tx = db.begin_write().await.unwrap();
        sqlx::query("DROP TRIGGER reject_resume")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        agent
            .checkpoint_delegations(&[], &mut progress, false)
            .await
            .unwrap();
        assert_eq!(db.usage_statements.take(), (5, 1));
        let saved = db.load_session_snapshot(session).await.unwrap().unwrap();
        assert_eq!(saved.summary.prompt_token_count, 6_000);
        assert_eq!(saved.usage_turns.len(), 6);
        assert_eq!(saved.usage_turns[0].cache_read_input_tokens, Some(0));
        assert_eq!(saved.usage_turns[0].inspection_returned_chars, 123);
        assert_eq!(saved.usage_turns[5].lane_seq, 2);
        assert_eq!(
            saved.usage_turns[5].parent_tool_call_id.as_deref(),
            Some("c")
        );
        assert_eq!(
            saved.usage_turns[5].launch_group_id.as_deref(),
            Some("group")
        );
        assert!(saved.usage_turns.iter().map(|t| t.seq).eq(1..=6));

        // Once the backfill has committed the fast path is available again.
        // Result checkpoints still reconcile the full ledger.
        agent
            .checkpoint_delegations(&[], &mut progress, false)
            .await
            .unwrap();
        assert_eq!(db.usage_statements.take(), (4, 0));
        agent
            .checkpoint_delegations(&[], &mut progress, true)
            .await
            .unwrap();
        assert_eq!(db.usage_statements.take(), (6, 0));
    }

    #[test]
    fn child_inspections_follow_the_owner_through_interleaved_checkpoints() {
        let mut usage = SessionUsage::default();
        usage.absorb_turns(&[row("a", 1, 123)]);
        let mut lanes = ChildLanes::default();
        let mut a = [
            row("a", 1, 0),
            row("approval-reviewer", 2, 0),
            row("a", 3, 0),
        ];
        a[2].lane_kind = ExecutionLaneKind::Compaction;
        let mut b = [row("b", 1, 0), row("approval-reviewer", 2, 0)];
        lanes
            .entry("a".into())
            .or_default()
            .record(&mut usage, "call", &a[..1], Some("group"));
        lanes
            .entry("b".into())
            .or_default()
            .record(&mut usage, "call", &b, Some("group"));
        let early = usage.usage_turns.clone();
        a[0].inspection_returned_chars = 101;
        let first = lanes.get_mut("a").unwrap();
        for _ in 0..2 {
            first.record(&mut usage, "call", &a, Some("group"));
        }
        assert_eq!(early[1].inspection_returned_chars, 0);
        assert_eq!(usage.usage_turns[1].inspection_returned_chars, 101);
        assert_eq!(usage.usage_turns[1].lane_seq, 2);
        // B finishes first. Its side request shares A's reviewer id.
        b[0].inspection_returned_chars = 102;
        b[1].inspection_returned_chars = 202;
        a[1].inspection_returned_chars = 201;
        a[2].inspection_returned_chars = 301;
        a[0].inspection_rejected = 2;
        a[0].delegated_parent_overlap = 3;
        let last: Vec<_> = b.into_iter().chain(a).collect();
        ChildLedger::settle(lanes, &mut usage, "call", &last, Some("group"));
        let rows = &usage.usage_turns;
        assert_eq!(
            rows.iter()
                .map(|r| r.inspection_returned_chars)
                .collect::<Vec<_>>(),
            [123, 101, 102, 202, 201, 301]
        );
        assert_eq!(rows[1].inspection_rejected, 2);
        assert_eq!(rows[1].delegated_parent_overlap, 3);
        assert_eq!(rows[4].lane_seq, 2);
        for (i, t) in rows.iter().enumerate().skip(1) {
            assert_eq!(t.seq, i + 1);
            assert_eq!(t.launch_group_id.as_deref(), Some("group"));
            assert_eq!(t.parent_tool_call_id.as_deref(), Some("call"));
            assert!(
                t.inspection_batch
                    .as_ref()
                    .unwrap()
                    .dependency_reason
                    .is_none()
            );
            assert_eq!(t.turn_cost_micros, early[1].turn_cost_micros);
        }
    }
}
