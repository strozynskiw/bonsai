//! Decide how much of a requested window still needs filesystem I/O.
//! A write invalidates every pending shortcut before the next batch.
use super::*;
use crate::tool::read_evidence::{CoverageRange, ReadEvidenceRecord};

#[derive(Debug)]
pub(super) enum ReadPlan {
    Execute,
    Reuse {
        pointer: String,
        target_call_ids: Vec<String>,
        requested_chars: usize,
    },
    Delta {
        arguments: serde_json::Value,
        prefix: String,
        target_call_ids: Vec<String>,
        avoided_chars: usize,
    },
}

impl Agent {
    pub(super) fn plan_reads(
        &self,
        calls: &[ToolCall],
        registry: &ToolRegistry,
    ) -> HashMap<String, ReadPlan> {
        let mut reads = calls
            .iter()
            .filter(|call| matches!(call.name.as_str(), "read" | "read_region"))
            .filter_map(|call| {
                // A pointer bypasses execution. A delta changes the request a
                // hook sees. Both require a registered, non-rewritable tool.
                let tool = registry.get(&call.name)?;
                if self.hooks.tool_may_rewrite(tool.hook_match_name()) {
                    return None;
                }
                let args = parse_tool_arguments(tool.as_ref(), &call.name, &call.arguments).ok()?;
                Some((call, args))
            })
            .peekable();
        if reads.peek().is_none() {
            return HashMap::new();
        }
        let records = self.read_evidence_snapshot();
        reads
            .filter_map(|(call, args)| match self.plan_read(call, args, &records) {
                ReadPlan::Execute => None,
                plan => Some((call.id.clone(), plan)),
            })
            .collect()
    }

    fn plan_read(
        &self,
        tool_call: &ToolCall,
        args: serde_json::Value,
        records: &[ReadEvidenceRecord],
    ) -> ReadPlan {
        if self.read_follows_compact_reuse(tool_call) {
            return ReadPlan::Execute;
        }
        #[cfg(test)]
        crate::agent::work_counts::read(1, 0, 0);
        let Some(requested) =
            requested_read_interval(&tool_call.name, &args, &self.project_root, records)
        else {
            return ReadPlan::Execute;
        };
        if self.live_read_reuse_pointer_covers(&requested, records) {
            return ReadPlan::Execute;
        }
        #[cfg(test)]
        crate::agent::work_counts::read(0, 1, 0);
        let observations = visible_read_intervals(records, &requested.canonical_path);
        if observations.is_empty() {
            return ReadPlan::Execute;
        }
        if let Some((source_calls, fallback_chars)) =
            Self::covering_reads(&requested, &observations)
        {
            let source_list = source_calls.join(", ");
            let continuation = requested
                .total_lines
                .filter(|total| requested.end < *total)
                .map(|total| {
                    format!(
                        " To inspect unseen lines {}-{total}, continue with offset={} and a narrower limit; do not restart at offset=1 unless the stale-files notice requires it.",
                        requested.end.saturating_add(1),
                        requested.end.saturating_add(1),
                    )
                })
                .unwrap_or_else(|| {
                    " Do not re-read unless the stale-files notice requires it.".to_string()
                });
            let pointer = format!(
                "{REUSED_READ_MARKER} {} lines {}-{} — fresh unchanged coverage is already visible across tool(s) {source_list}.{continuation}\nsource_calls: {source_list}",
                requested.display_path, requested.start, requested.end,
            );
            let requested_chars = visible_chars_for_interval(
                &self.messages,
                &source_calls,
                requested.start,
                requested.end,
            )
            .unwrap_or(fallback_chars);

            return ReadPlan::Reuse {
                pointer,
                target_call_ids: source_calls,
                requested_chars,
            };
        }
        // Only deltas lose the canonical continuation offset of an identical
        // truncated request. A complete covering pointer is still safe.
        if self.has_identical_visible_read(records, tool_call) {
            return ReadPlan::Execute;
        }
        let merged = merged_visible_intervals(&observations);
        let uncovered = uncovered_intervals(requested.start, requested.end, &merged);
        let [uncovered] = uncovered.as_slice() else {
            return ReadPlan::Execute;
        };
        if uncovered.start == requested.start && uncovered.end == requested.end {
            return ReadPlan::Execute;
        }
        let source_calls = Self::overlapping_reads(&observations, &requested);
        if source_calls.is_empty() {
            return ReadPlan::Execute;
        }
        let Some(arguments) =
            delta_read_arguments(&tool_call.name, args, uncovered.start, uncovered.end)
        else {
            return ReadPlan::Execute;
        };
        let covered = merged
            .iter()
            .filter_map(|range| {
                let start = range.start.max(requested.start);
                let end = range.end.min(requested.end);
                (start <= end).then(|| format!("{start}-{end}"))
            })
            .collect::<Vec<_>>();
        let source_list = source_calls.join(", ");
        let prefix = format!(
            "{PARTIAL_READ_REUSE_MARKER} {}: kept lines {} from tool(s) {source_list}; newly read lines {}-{} follow.\nsource_calls: {source_list}",
            requested.display_path,
            covered.join(", "),
            uncovered.start,
            uncovered.end,
        );
        let avoided_chars = visible_chars_for_interval(
            &self.messages,
            &source_calls,
            requested.start,
            requested.end,
        )
        .unwrap_or(0);

        ReadPlan::Delta {
            arguments,
            prefix,
            target_call_ids: source_calls,
            avoided_chars,
        }
    }

    fn covering_reads(
        requested: &RequestedReadInterval,
        observations: &[VisibleReadInterval],
    ) -> Option<(Vec<String>, usize)> {
        let mut cursor = requested.start;
        let mut source_calls = Vec::new();
        let mut fallback_chars = 0usize;
        for observation in observations {
            if observation.end < cursor || observation.start > requested.end {
                continue;
            }
            if observation.start > cursor {
                break;
            }
            if !source_calls.contains(&observation.call_id) {
                source_calls.push(observation.call_id.clone());
                fallback_chars = fallback_chars.saturating_add(observation.visible_chars);
            }
            cursor = cursor.max(observation.end.saturating_add(1));
            if cursor > requested.end {
                break;
            }
        }
        if cursor <= requested.end || source_calls.is_empty() {
            return None;
        }

        Some((source_calls, fallback_chars))
    }

    fn overlapping_reads(
        observations: &[VisibleReadInterval],
        requested: &RequestedReadInterval,
    ) -> Vec<String> {
        let mut source_calls = observations
            .iter()
            .filter(|observation| {
                observation.start <= requested.end && observation.end >= requested.start
            })
            .map(|observation| observation.call_id.clone())
            .collect::<Vec<_>>();
        source_calls.dedup();
        source_calls
    }

    fn has_identical_visible_read(
        &self,
        records: &[ReadEvidenceRecord],
        tool_call: &ToolCall,
    ) -> bool {
        records.iter().any(|record| {
            record.is_visible_parent_read()
                && record
                    .target_tool_call_id
                    .as_deref()
                    .and_then(|call_id| self.tool_context_details.get(call_id))
                    .is_some_and(|detail| {
                        detail.name == tool_call.name
                            && crate::util::tool_args::normalize_tool_call_arguments_json(
                                &detail.arguments,
                            ) == crate::util::tool_args::normalize_tool_call_arguments_json(
                                &tool_call.arguments,
                            )
                    })
        })
    }

    fn live_read_reuse_pointer_covers(
        &self,
        requested: &RequestedReadInterval,
        records: &[ReadEvidenceRecord],
    ) -> bool {
        self.messages.iter().enumerate().any(|(index, message)| {
            if self.message_has_control(index, message, |state| {
                state.stubbed || state.drop_next_turn
            }) {
                return false;
            }
            let Some(call_id) = tool_message_call_id(message) else {
                return false;
            };
            let Some(detail) = self.tool_context_details.get(&call_id) else {
                return false;
            };
            if detail.reuse_target_call_id.is_none()
                || !matches!(detail.name.as_str(), "read" | "read_region")
            {
                return false;
            }
            let Ok(args) = serde_json::from_str(&detail.arguments) else {
                return false;
            };
            requested_read_interval(&detail.name, &args, &self.project_root, records).is_some_and(
                |pointer| {
                    pointer.canonical_path == requested.canonical_path
                        && pointer.range().covers(requested.range())
                },
            )
        })
    }
}
#[derive(Debug)]
struct RequestedReadInterval {
    canonical_path: PathBuf,
    display_path: String,
    start: usize,
    end: usize,
    total_lines: Option<usize>,
}

impl RequestedReadInterval {
    fn range(&self) -> CoverageRange {
        CoverageRange {
            start: self.start,
            end: self.end,
        }
    }
}

#[derive(Debug)]
struct VisibleReadInterval {
    call_id: String,
    start: usize,
    end: usize,
    visible_chars: usize,
}

fn merged_visible_intervals(observations: &[VisibleReadInterval]) -> Vec<CoverageRange> {
    let mut merged = Vec::<CoverageRange>::new();
    for observation in observations {
        let Some(range) = CoverageRange::new(observation.start, observation.end) else {
            continue;
        };
        if let Some(previous) = merged.last_mut()
            && range.start <= previous.end.saturating_add(1)
        {
            previous.end = previous.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn uncovered_intervals(start: usize, end: usize, covered: &[CoverageRange]) -> Vec<CoverageRange> {
    let mut uncovered = Vec::new();
    let mut cursor = start;
    for range in covered {
        if range.end < cursor || range.start > end {
            continue;
        }
        if range.start > cursor
            && let Some(gap) = CoverageRange::new(cursor, range.start.saturating_sub(1).min(end))
        {
            uncovered.push(gap);
        }
        cursor = cursor.max(range.end.saturating_add(1));
        if cursor > end {
            break;
        }
    }
    if cursor <= end
        && let Some(gap) = CoverageRange::new(cursor, end)
    {
        uncovered.push(gap);
    }
    uncovered
}

fn delta_read_arguments(
    name: &str,
    mut args: serde_json::Value,
    start: usize,
    end: usize,
) -> Option<serde_json::Value> {
    let object = args.as_object_mut()?;
    if name == "read_region" {
        object.insert("start_line".to_string(), serde_json::json!(start));
        object.insert("end_line".to_string(), serde_json::json!(end));
    } else if name == "read" {
        object.remove("start_line");
        object.remove("end_line");
        object.insert("offset".to_string(), serde_json::json!(start));
        object.insert(
            "limit".to_string(),
            serde_json::json!(end.saturating_sub(start).saturating_add(1)),
        );
    } else {
        return None;
    }
    Some(args)
}

fn requested_read_interval(
    name: &str,
    args: &serde_json::Value,
    project_root: &Path,
    records: &[ReadEvidenceRecord],
) -> Option<RequestedReadInterval> {
    if args.get("depth").is_some()
        || args
            .get("recheck")
            .is_some_and(|v| v.as_bool() != Some(false))
    {
        return None;
    }
    let display_path = args.get("path")?.as_str()?.to_string();
    let resolved = crate::tool::ProjectPathResolver::new(project_root)
        .resolve_existing(&display_path)
        .ok()?;
    if !resolved.canonical_path().is_file() {
        return None;
    }
    let canonical_path = resolved.canonical_path().to_path_buf();
    let (start, mut end) = if name == "read_region" {
        (
            value_as_usize(args.get("start_line")?)?,
            value_as_usize(args.get("end_line")?)?,
        )
    } else {
        // Historic pointers can still carry aliases. Never treat a malformed
        // or zero-length window as a default-sized read.
        let start = args
            .get("offset")
            .or_else(|| args.get("start_line"))
            .map_or(Some(1), value_as_usize)?;
        let end = if let Some(limit) = args.get("limit") {
            start.checked_add(value_as_usize(limit)?.checked_sub(1)?)?
        } else if let Some(end) = args.get("end_line") {
            value_as_usize(end)?
        } else {
            start.saturating_add(999)
        };
        (start, end)
    };
    if start == 0 || end < start {
        return None;
    }
    let total_lines = records
        .iter()
        .filter(|record| {
            record.evidence.observation().canonical_path() == canonical_path
                && record.evidence.observation_is_current()
        })
        .filter_map(|record| record.evidence.observation().window().total_lines)
        .next();
    if let Some(total_lines) = total_lines {
        end = end.min(total_lines);
    }
    (end >= start).then_some(RequestedReadInterval {
        canonical_path,
        display_path,
        start,
        end,
        total_lines,
    })
}

fn value_as_usize(value: &serde_json::Value) -> Option<usize> {
    value
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn visible_chars_for_interval(
    messages: &[ChatCompletionRequestMessage],
    source_calls: &[String],
    start: usize,
    end: usize,
) -> Option<usize> {
    let mut visible = BTreeMap::new();
    for message in messages {
        let Some(call_id) = tool_message_call_id(message) else {
            continue;
        };
        if !source_calls.contains(&call_id) {
            continue;
        }
        for line in message_content_string(message).lines() {
            let Some((number, _content)) = line.split_once(": ") else {
                continue;
            };
            let Ok(number) = number.trim().parse::<usize>() else {
                continue;
            };
            if (start..=end).contains(&number) {
                visible.entry(number).or_insert_with(|| line.to_string());
            }
        }
    }
    if visible.is_empty() {
        None
    } else {
        Some(
            visible
                .values()
                .map(|line| line.chars().count().saturating_add(1))
                .sum(),
        )
    }
}

fn visible_read_intervals(
    records: &[ReadEvidenceRecord],
    canonical_path: &Path,
) -> Vec<VisibleReadInterval> {
    let mut observations = records
        .iter()
        .filter(|record| {
            record.is_visible_parent_read()
                && record.evidence.observation().canonical_path() == canonical_path
        })
        .filter_map(|record| {
            let call_id = record.target_tool_call_id.as_ref()?;
            let window = record.evidence.observation().window();
            Some(VisibleReadInterval {
                call_id: call_id.clone(),
                start: window.start_line,
                end: window.end_line?,
                visible_chars: record.evidence.observation().visible_chars(),
            })
        })
        .collect::<Vec<_>>();
    observations.sort_unstable_by_key(|observation| observation.start);
    observations
}
