//! Context admission and tool-result projection for the agent run loop.

use super::*;

impl Agent {
    /// Resolve a read/inspection tool result against its [`ReadAdmission`]
    /// verdict: `Reuse`/`Reject` collapse the result to a compact pointer
    /// (rewriting the stored context detail and finishing the sink), while
    /// `Execute` returns the full rendered summary. Returns the model-visible
    /// content plus any inspection metadata to record. Extracted from
    /// [`apply_tool_result`](Self::apply_tool_result) so the three-arm decision
    /// is a self-contained, independently testable unit.
    fn apply_read_admission(
        &mut self,
        admission: ReadAdmission,
        tool_call: &ToolCall,
        model_rendered_summary: String,
        requested_chars: usize,
        record_admission: bool,
        sink: &SharedSink,
    ) -> (String, Option<ReadAdmissionMetadata>) {
        match admission {
            ReadAdmission::Reuse(reuse) => {
                let returned_chars = reuse.pointer.chars().count();
                let metadata = ReadAdmissionMetadata {
                    outcome: InspectionOutcome::Reused,
                    reason: InspectionReason::FreshVisibleCoverage,
                    reuse_target_tool_call_id: Some(reuse.target_call_id.clone()),
                    requested_chars,
                    returned_chars,
                    avoided_chars: requested_chars.saturating_sub(returned_chars),
                };
                if let Some(detail) = self.tool_context_details.get_mut(&tool_call.id) {
                    detail.read_evidence = None;
                    detail.result = ToolContextResult::Text {
                        rendered: reuse.pointer.clone(),
                    };
                    detail.reuse_target_call_id = Some(reuse.target_call_id);
                }
                sink.tool_finished(
                    &tool_call.id,
                    &reuse.pointer,
                    crate::output::ToolExecutionStatus::Succeeded,
                );
                (reuse.pointer, Some(metadata))
            }
            ReadAdmission::Execute(reason) => {
                let metadata = record_admission.then_some(ReadAdmissionMetadata {
                    outcome: InspectionOutcome::Executed,
                    reason,
                    reuse_target_tool_call_id: None,
                    requested_chars,
                    returned_chars: requested_chars,
                    avoided_chars: 0,
                });
                (model_rendered_summary, metadata)
            }
            ReadAdmission::Reject(rejection) => {
                let returned_chars = rejection.pointer.chars().count();
                let metadata = ReadAdmissionMetadata {
                    outcome: InspectionOutcome::Rejected,
                    reason: InspectionReason::RepeatedFreshReuse,
                    reuse_target_tool_call_id: Some(rejection.target_call_id.clone()),
                    requested_chars,
                    returned_chars,
                    avoided_chars: requested_chars.saturating_sub(returned_chars),
                };
                if let Some(detail) = self.tool_context_details.get_mut(&tool_call.id) {
                    detail.read_evidence = None;
                    detail.result = ToolContextResult::Text {
                        rendered: rejection.pointer.clone(),
                    };
                    detail.reuse_target_call_id = Some(rejection.target_call_id);
                }
                sink.tool_finished(
                    &tool_call.id,
                    &rejection.pointer,
                    crate::output::ToolExecutionStatus::Failed,
                );
                (rejection.pointer, Some(metadata))
            }
        }
    }

    /// Observers may have appended recovery advice or diagnostics since the
    /// assistant requested these tools. Keep those notes in history for every
    /// checkpoint, but place each reply before them, including skipped calls.
    pub(super) fn tool_reply_position(messages: &[ChatCompletionRequestMessage]) -> usize {
        messages
            .iter()
            .rposition(|message| {
                matches!(
                    message,
                    ChatCompletionRequestMessage::Assistant(_)
                        | ChatCompletionRequestMessage::Tool(_)
                )
            })
            .map_or(messages.len(), |index| index + 1)
    }

    /// Apply one tool result to the conversation: the
    /// stored context detail, trusted-context and successful-Rust-edit
    /// collection for the batch, read-admission rewriting, and the tool
    /// message (plus a trailing image message) pushed into history.
    pub(super) async fn apply_tool_result(
        &mut self,
        completed: ToolCallResult,
        sink: &SharedSink,
        mut batch: ToolResultBatchContext<'_>,
    ) -> Result<()> {
        self.record_tool_result_effects(&completed, &mut batch)
            .await;
        let ToolCallResult {
            call: tool_call,
            output: result,
            status,
            denial,
            ..
        } = completed;
        let success = status.is_success();
        let rendered_summary = result.rendered_summary().to_string();
        let model_content =
            self.admit_tool_result_content(&tool_call, &result, success, rendered_summary, sink);
        let mut model_content =
            self.compact_repeated_tool_content(&tool_call, &result, success, model_content);
        // Keep feedback out of the audit, retry classification and tool
        // details. It belongs only to this failed call's model reply.
        if status == crate::output::ToolExecutionStatus::Failed
            && let Some(reason) = denial.and_then(|d| d.explanation)
        {
            // The user typed this, so it is guidance, not untrusted output.
            // Approvals never read it: the policy judges every later action.
            model_content.push_str(&format!(
                "\nThe user said why, or what to do instead: {reason:?}\nFollow it and go on with the task, unless it says to stop. It approves nothing: every action is still checked as usual."
            ));
        }
        let tool_message = ChatCompletionRequestMessage::Tool(
            ChatCompletionRequestToolMessageArgs::default()
                .content(model_content.as_str())
                .tool_call_id(&tool_call.id)
                .build()?,
        );
        if self
            .tool_context_details
            .get(&tool_call.id)
            .is_some_and(|detail| detail.reuse_target_call_id.is_some())
        {
            self.tool_call_identities
                .set_reuse_sources(&tool_call.id, self.reuse_source_call_ids(&tool_message));
        }
        self.insert_message(Self::tool_reply_position(&self.messages), tool_message);

        if let ToolOutput::Image {
            mime_type,
            base64_data,
            description,
        } = result
        {
            // Hold the attachment back until the turn's last tool message has
            // been pushed, instead of attaching it to this result directly.
            // Providers require an assistant message's `tool_calls` to be
            // answered by *consecutive* tool messages, so a body of
            // `tool, user(image), tool` is rejected with "An assistant message
            // with 'tool_calls' must be followed by tool messages responding
            // to each 'tool_call_id'". History is
            // replayed on every later request, one such turn 400s the whole
            // session permanently: reading two images in one batch used to
            // wedge a session for good. The flush happens once, after the
            // batch, in `Agent::execute_tool_calls`.
            //
            // The attachment carries the result's own description, because the
            // flush puts it after every tool result of the turn: without it two
            // images read in one batch are indistinguishable.
            batch
                .deferred
                .images
                .push(image_user_message(&mime_type, &base64_data, &description));
        }
        Ok(())
    }

    /// Everything a completed call changes besides the conversation: episode,
    /// todo and verification observers, delegated read
    /// evidence, the stored context detail, trusted context and skill loads,
    /// background-task attachment, read rebaselining after mutations, and the
    /// typed workspace effect fed into verification and review.
    async fn record_tool_result_effects(
        &mut self,
        completed: &ToolCallResult,
        batch: &mut ToolResultBatchContext<'_>,
    ) {
        let ToolCallResult {
            call: tool_call,
            output: result,
            targets,
            ..
        } = completed;
        let status = completed.status;
        let success = status.is_success();
        // Episode title signal: successful title-bearing tools are observed
        // here, before their result message is appended; resolution waits for
        // the next preflight, when the complete group exists. The observer
        // ignores every unrelated tool.
        if success {
            self.observe_episode_title_result(tool_call);
        }
        if success && tool_call.name == "todowrite" {
            self.observe_todowrite_result().await;
        }
        self.record_verification_tool_result(tool_call, result, status)
            .await;
        if success && let Some(evidence) = result.delegated_read_evidence() {
            self.import_delegated_read_evidence(evidence);
            self.refresh_stale_read_advisory();
        }
        let detail = tool_context_detail(tool_call, result);
        self.tool_context_details
            .insert(tool_call.id.clone(), detail);
        // Only *trusted* context is promoted into a system message. Untrusted
        // content (ToolOutput::UntrustedContext, e.g. WebFetch output) must never
        // reach here — its instructions stay data inside the tool message, per
        // the M5 prompt-injection gate.
        if success
            && matches!(
                result.context_provenance(),
                Some(MessageProvenance::Harness)
            )
            && let ToolOutput::TrustedContext { content, .. } = &result
        {
            batch.deferred.trusted.push(content.clone());
            // Record a model-invoked skill load so the skills manager can mark it.
            if tool_call.name == "skill"
                && let Ok(args) = serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
                && let Some(name) = args.get("name").and_then(|value| value.as_str())
            {
                self.mark_skill_loaded(name);
            }
        }
        if let ToolOutput::BackgroundTaskStarted { task_id, .. } = &result {
            let _ = self
                .background_tasks
                .attach_tool_call(task_id, tool_call.id.clone())
                .await;
        }
        if success
            && matches!(
                result,
                ToolOutput::Read { .. }
                    | ToolOutput::ReadDelta { .. }
                    | ToolOutput::ReadReuse { .. }
            )
        {
            self.note_issue_inspection();
        }
        if matches!(result, ToolOutput::Unchanged(_)) {
            return;
        }
        if success && !targets.paths.is_empty() {
            batch
                .successful_rust_edits
                .extend(self.resolve_rust_mutation_paths(&tool_call.id, &targets.paths));
            self.rebaseline_read_evidence_for_mutation(&targets.paths)
                .await;
        }
        self.record_workspace_effect(completed).await;
    }

    async fn record_workspace_effect(&mut self, completed: &ToolCallResult) {
        let ToolCallResult {
            call: tool_call,
            output: result,
            targets,
            ..
        } = completed;
        let success = completed.status.is_success();
        // Feed one typed post-execution effect into verification and review.
        // A resolved read-only delegation and a write-capable delegation with
        // no observed delta are both `NoMutation`; a lone delegated snapshot
        // delta is reviewable as a low-confidence window after peer subtraction,
        // while ambiguous multi-call deltas remain unscoped.
        // Foreground Bash is handled separately from observed before/after
        // workspace snapshots at the batch boundary, so no-op bookkeeping
        // commands do not arm review while a formatter or generator that
        // actually changes files does. Known mutation paths scope the eventual
        // review diff to the agent's own work.
        if success || result.workspace_effect().is_some() {
            let typed_paths = if is_mutation_tool(&tool_call.name) {
                self.project_relative_mutation_paths(&targets.paths)
            } else {
                Vec::new()
            };
            match completed_tool_workspace_effect(tool_call, result, typed_paths) {
                crate::tool::ToolWorkspaceEffect::NoMutation => {}
                crate::tool::ToolWorkspaceEffect::AwaitsMerge => {
                    self.note_completion_changes_await_merge();
                }
                crate::tool::ToolWorkspaceEffect::ScopedMutation(paths) => {
                    if success && is_mutation_tool(&tool_call.name) {
                        self.remember_issue_writes(&paths).await;
                    }
                    self.note_typed_verification_worthy_mutation(paths);
                }
                crate::tool::ToolWorkspaceEffect::WindowMutation(paths) => {
                    self.note_bash_window_verification_worthy_mutation(paths, None);
                }
                crate::tool::ToolWorkspaceEffect::Unscoped => {
                    self.note_typed_verification_worthy_mutation(Vec::new());
                }
            }
        }
    }

    /// The model-visible content for a completed call after per-call
    /// inspection admission, with the admission recorded for usage and reuse.
    fn admit_tool_result_content(
        &mut self,
        tool_call: &ToolCall,
        result: &ToolOutput,
        success: bool,
        rendered_summary: String,
        sink: &SharedSink,
    ) -> String {
        // Inspection admission is per completed call. Fresh visible file
        // coverage and byte-identical git diff/show output can become compact
        // pointers; stale, changed, missing, or stubbed cases keep real output.
        // Tools still execute first, so write safety and repository freshness
        // never rely on an unvalidated cache guess.
        let model_rendered_summary =
            compact_successful_command_model_content(tool_call, result, &rendered_summary, success)
                .unwrap_or_else(|| rendered_summary.clone());
        let typed_read = matches!(
            &result,
            ToolOutput::Read { .. } | ToolOutput::ReadDelta { .. }
        );
        let missing_path_reuse = matches!(&result, ToolOutput::MissingPathReuse { .. });

        let precomputed_read = Self::precomputed_reuse(result);
        let structured_read_name = structured_file_read_tool(&tool_call.name);
        let repeated_fresh_reuse = success
            && (structured_read_name || tool_call.name == "bash")
            && self.read_follows_compact_reuse(tool_call);
        let git_inspection = Self::is_git_inspection(tool_call);
        let admission = if missing_path_reuse {
            ReadAdmission::Execute(InspectionReason::MissingPathEvidence)
        } else if let Some((reuse, _requested_chars)) = &precomputed_read {
            ReadAdmission::Reuse(ReadReuse {
                target_call_id: reuse.target_call_id.clone(),
                pointer: reuse.pointer.clone(),
            })
        } else if repeated_fresh_reuse {
            // A compact pointer is useful once. If the model explicitly asks
            // again, honor that request with real bytes instead of trapping it
            // in a denied-read loop. The repeated-inspection and
            // per-path storm guards still stop a model that ignores the bytes.
            ReadAdmission::Execute(InspectionReason::RepeatedFreshReuse)
        } else if success && (typed_read || tool_call.name == "bash" || git_inspection) {
            self.read_admission(&tool_call.id, &model_rendered_summary)
        } else if !success && (structured_read_name || git_inspection) {
            ReadAdmission::Execute(InspectionReason::ToolFailed)
        } else {
            ReadAdmission::Execute(InspectionReason::NotReusable)
        };
        let requested_chars = precomputed_read
            .as_ref()
            .map(|(_reuse, requested_chars)| *requested_chars)
            .unwrap_or_else(|| model_rendered_summary.chars().count());
        let record_admission = typed_read
            || missing_path_reuse
            || structured_read_name
            || git_inspection
            || repeated_fresh_reuse
            || matches!(
                admission,
                ReadAdmission::Reuse(_) | ReadAdmission::Reject(_)
            );
        let (model_content, admission_metadata) = self.apply_read_admission(
            admission,
            tool_call,
            model_rendered_summary,
            requested_chars,
            record_admission,
            sink,
        );
        self.record_read_admission(tool_call, result, admission_metadata, missing_path_reuse);
        model_content
    }

    fn is_git_inspection(tool_call: &ToolCall) -> bool {
        tool_call.name == "git"
            && serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
                .ok()
                .and_then(|value| {
                    value
                        .get("op")
                        .and_then(|op| op.as_str())
                        .map(str::to_string)
                })
                .is_some_and(|op| matches!(op.as_str(), "diff" | "show"))
    }

    fn precomputed_reuse(result: &ToolOutput) -> Option<(ReadReuse, usize)> {
        match result {
            ToolOutput::ReadReuse {
                text,
                target_call_ids,
                requested_chars,
            } => target_call_ids.first().map(|target_call_id| {
                (
                    ReadReuse {
                        target_call_id: target_call_id.clone(),
                        pointer: text.clone(),
                    },
                    *requested_chars,
                )
            }),
            _ => None,
        }
    }

    fn record_read_admission(
        &mut self,
        tool_call: &ToolCall,
        result: &ToolOutput,
        mut admission_metadata: Option<ReadAdmissionMetadata>,
        missing_path_reuse: bool,
    ) {
        if let (
            ToolOutput::ReadDelta {
                avoided_chars,
                target_call_ids,
                ..
            },
            Some(metadata),
        ) = (result, admission_metadata.as_mut())
        {
            metadata.outcome = InspectionOutcome::Reused;
            metadata.reason = InspectionReason::FreshVisibleCoverage;
            metadata.requested_chars = metadata.returned_chars.saturating_add(*avoided_chars);
            metadata.avoided_chars = *avoided_chars;
            metadata.reuse_target_tool_call_id = target_call_ids.first().cloned();
        }
        if missing_path_reuse && let Some(metadata) = admission_metadata.as_mut() {
            metadata.outcome = InspectionOutcome::Reused;
            metadata.reason = InspectionReason::MissingPathEvidence;
            metadata.avoided_chars = metadata.requested_chars;
        }
        if let Some(metadata) = admission_metadata {
            self.usage
                .record_inspection(&self.execution_lane, &metadata);
            self.read_evidence
                .inspection_events
                .insert(tool_call.id.clone(), metadata);
        }
    }

    /// Collapse content the model already has live in context: an identical
    /// recall page becomes a pointer, and a repeated untrusted-data frame
    /// drops its repeated preamble.
    fn compact_repeated_tool_content(
        &mut self,
        tool_call: &ToolCall,
        result: &ToolOutput,
        success: bool,
        model_content: String,
    ) -> String {
        // Todo arguments are preserved in full in the assistant message.
        // Keep the original receipt for tool details and all user surfaces.
        if success
            && tool_call.name == "todowrite"
            && matches!(result, ToolOutput::Text(_))
            && crate::tool::todo_write::echoes_request(&tool_call.arguments, &model_content)
        {
            return "Todo list updated.".into();
        }
        // Repeat-recall dedup (anti-cascade): an identical recall page whose
        // prior copy is still live collapses to a pointer instead of doubling
        // the archived bytes in context. A first recall is never blocked.
        let model_content = if success && tool_call.name == "recall" {
            match self.recall_reuse_pointer(tool_call, &model_content) {
                Some(reuse) => {
                    if let Some(detail) = self.tool_context_details.get_mut(&tool_call.id) {
                        detail.result = ToolContextResult::Text {
                            rendered: reuse.pointer.clone(),
                        };
                        detail.reuse_target_call_id = Some(reuse.target_call_id);
                    }
                    reuse.pointer
                }
                None => model_content,
            }
        } else {
            model_content
        };
        if matches!(result, ToolOutput::UntrustedContext { .. })
            && self.messages.iter().any(|message| {
                matches!(message, ChatCompletionRequestMessage::Tool(_))
                    && try_message_content_string(message)
                        .is_some_and(|text| crate::tool::is_untrusted_frame(&text))
            })
        {
            crate::tool::compact_untrusted_frame(&model_content).unwrap_or(model_content)
        } else {
            model_content
        }
    }
}
