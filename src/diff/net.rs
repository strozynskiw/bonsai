//! Compose recorded edits, without consulting the current checkout. A line
//! omitted between hunks is unchanged. Keep those runs as lengths so a small
//! edit near the end of a large file does not allocate the rest of the file.
use super::{
    DIFF_LCS_MAX_CELLS, DIFF_MAX_LINES, DiffLineKind, DiffStats, DiffStatus, FileDiff,
    lcs_cell_count,
};
use std::collections::{VecDeque, hash_map::RandomState};
use std::hash::BuildHasher;

use DiffLineKind::{Added, Context, Removed};

#[derive(Debug, Clone, Copy)]
enum Row<T = u64> {
    Gap(usize),
    Line(DiffLineKind, T),
}

/// One path's chronological recorded history. Store only line fingerprints
/// in the completion collector, never a second copy of the user's source.
#[derive(Debug, Default)]
pub(crate) struct NetChange {
    hash: RandomState,
    last: Option<(DiffStatus, u64)>,
    created: bool,
    rows: Option<VecDeque<Row>>,
    stats: Option<DiffStats>,
}

impl NetChange {
    pub(crate) fn push(&mut self, file: &FileDiff) {
        let last = self.last.replace((file.status, file.new_size));
        if let Some((status, size)) = last {
            if self.stats.is_none()
                || if status == DiffStatus::Deleted {
                    file.status != DiffStatus::Created
                } else {
                    file.old_size != Some(size) || file.status == DiffStatus::Created
                }
            {
                self.rows = None;
                self.stats = None;
                return;
            }
        } else {
            self.created = file.status == DiffStatus::Created;
            self.stats = Some(file.own_stats());
            self.rows = Some(VecDeque::new());
        }

        // Even a truncated new file records its complete line count. Edits
        // change its length, never the number removed from the empty base.
        if self.created {
            if last.is_some() {
                self.stats = self.stats.and_then(|stats| {
                    Some(DiffStats {
                        added: stats
                            .added
                            .checked_sub(file.removed_lines)?
                            .checked_add(file.added_lines)?,
                        removed: 0,
                    })
                });
            }
            return;
        }
        self.rows = self
            .rows
            .take()
            .and_then(|rows| compose(rows, file, |line| self.hash.hash_one(line)));
        // A single edit has full counts even when its preview is incomplete.
        if last.is_some() {
            self.stats = self.rows.as_ref().and_then(count);
        }
    }

    pub(crate) fn stats(&self) -> Option<DiffStats> {
        self.stats
    }
}

// Rows represent the original -> current diff. Consume its current side
// against the next edit's old side. Deleting a prior addition cancels it.
// Context newly exposed by a later edit belongs to the original file.
fn compose<'a, T: Eq>(
    mut previous: VecDeque<Row<T>>,
    file: &'a FileDiff,
    key: impl Fn(&'a str) -> T,
) -> Option<VecDeque<Row<T>>> {
    if file.truncated {
        return None;
    }
    let mut out = VecDeque::new();
    let (mut old, mut new) = (0, 0);
    let (mut added, mut removed) = (0, 0);
    for line in file.hunks.iter().flat_map(|h| &h.lines) {
        if line.content.contains("[REDACTED") {
            return None;
        }
        let gap = if line.kind == Added {
            (line.new_line? as usize).checked_sub(new + 1)?
        } else {
            (line.old_line? as usize).checked_sub(old + 1)?
        };
        old += gap;
        new += gap;
        let mut skip = gap;
        while skip > 0 {
            let row = previous.pop_front().unwrap_or(Row::Gap(skip));
            match row {
                Row::Gap(n) if n > skip => {
                    previous.push_front(Row::Gap(n - skip));
                    out.push_back(Row::Gap(skip));
                    break;
                }
                Row::Gap(n) => skip -= n,
                Row::Line(Removed, _) => {}
                _ => skip -= 1,
            }
            out.push_back(row);
        }
        let text = key(&line.content);
        if line.kind == Added {
            added += 1;
            new += 1;
            out.push_back(Row::Line(Added, text));
            continue;
        }
        old += 1;
        if line.kind == Context {
            new += 1;
            if line.new_line? as usize != new {
                return None;
            }
        } else {
            removed += 1;
        }
        while let Some(Row::Line(Removed, _)) = previous.front() {
            out.push_back(previous.pop_front()?);
        }
        let prior = match previous.pop_front() {
            Some(Row::Line(kind, known)) if known == text => kind,
            Some(Row::Line(..)) => return None,
            Some(Row::Gap(n)) if n > 1 => {
                previous.push_front(Row::Gap(n - 1));
                Context
            }
            _ => Context,
        };
        if line.kind == Context {
            out.push_back(Row::Line(prior, text));
        } else if prior != Added {
            out.push_back(Row::Line(Removed, text));
        }
    }
    out.append(&mut previous);
    (added == file.added_lines && removed == file.removed_lines && out.len() <= 4 * DIFF_MAX_LINES)
        .then_some(out)
}

/// Reconstruct only the spans supported by retained text. The caller supplies
/// the verified net counts, which can survive even a truncated creation.
pub(crate) fn overall_hunks(files: &[&FileDiff], stats: DiffStats) -> Option<Vec<super::DiffHunk>> {
    let rows = files.iter().try_fold(VecDeque::new(), |rows, file| {
        compose(rows, file, |line| line)
    })?;
    let mut budget = DIFF_LCS_MAX_CELLS;
    let mut out = Vec::new();
    changed_spans(&rows, |old, new, before, after| {
        let mut hunks = super::HunkBuilder::default();
        super::emit_diff(old, new, before, after, &mut budget, &mut hunks);
        out.extend(hunks.finish());
        Some(())
    })?;
    (super::diff_stats(&out) == stats).then_some(out)
}

fn count(rows: &VecDeque<Row>) -> Option<DiffStats> {
    let mut stats = DiffStats::default();
    let mut budget = DIFF_LCS_MAX_CELLS;
    changed_spans(rows, |old, new, _, _| {
        let common = common_lines(old, new, &mut budget)?;
        stats.added += new.len() - common;
        stats.removed += old.len() - common;
        Some(())
    })?;
    Some(stats)
}

// A missing span separates hunks. Never manufacture context for it or
// match a line from one side with the other.
fn changed_spans<T: Eq + Copy>(
    rows: &VecDeque<Row<T>>,
    mut visit: impl FnMut(&[T], &[T], usize, usize) -> Option<()>,
) -> Option<()> {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let (mut before, mut after) = (0, 0);
    for row in rows.iter().copied().chain([Row::Gap(0)]) {
        match row {
            Row::Line(Added, text) => new.push(text),
            Row::Line(Removed, text) => old.push(text),
            Row::Line(Context, text) => {
                old.push(text);
                new.push(text);
            }
            Row::Gap(gap) => {
                if old != new {
                    visit(&old, &new, before, after)?;
                }
                before += old.len() + gap;
                after += new.len() + gap;
                old.clear();
                new.clear();
            }
        }
    }
    Some(())
}

// Only the length matters. Trim equal edges and retain one row of the
// dynamic program, even for a complete rewrite of a large file.
fn common_lines(old: &[u64], new: &[u64], budget: &mut usize) -> Option<usize> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[head..], &new[head..]);
    let tail = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    *budget = budget.checked_sub(lcs_cell_count(old.len(), new.len())?)?;
    let mut row = vec![0; new.len() + 1];
    for a in old {
        let mut diagonal = 0;
        for (i, b) in new.iter().enumerate() {
            let above = row[i + 1];
            row[i + 1] = if a == b {
                diagonal + 1
            } else {
                above.max(row[i])
            };
            diagonal = above;
        }
    }
    Some(head + tail + row[new.len()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{build_deleted_file_diff, build_file_diff};

    fn edit(old: &str, new: &str) -> FileDiff {
        build_file_diff("a".into(), Some(old), new)
    }

    #[test]
    fn net_changes_handle_separate_hunks_shifted_context_and_duplicates() {
        let old = (0..21).map(|i| format!("line {i}\n")).collect::<String>();
        let middle = old
            .replace("line 2\n", "same\nsame\n")
            .replace("line 19\n", "");
        let end = middle
            .replace("same\nsame\n", "line 2\n")
            .replace("line 11\n", "same\n");
        let mut change = NetChange::default();
        change.push(&edit(&old, &middle));
        change.push(&edit(&middle, &end));
        assert_eq!(change.stats(), Some(edit(&old, &end).own_stats()));
        change.push(&edit(&end, &old));
        assert_eq!(change.stats(), Some(DiffStats::default()));
        change.push(&build_deleted_file_diff("a".into(), &old));
        change.push(&build_file_diff("a".into(), None, &old));
        assert_eq!(change.stats(), Some(DiffStats::default()));
    }

    #[test]
    fn net_changes_distinguish_missing_hunks_from_known_lengths() {
        let text = "a\n".repeat(DIFF_MAX_LINES + 1);
        let mut change = NetChange::default();
        change.push(&build_file_diff("a".into(), None, &text));
        change.push(&edit(&text, "end\n"));
        assert_eq!(
            change.stats(),
            Some(DiffStats {
                added: 1,
                removed: 0
            })
        );
        let mut change = NetChange::default();
        let partial = edit("existing", &text);
        assert!(partial.truncated);
        change.push(&partial);
        assert_eq!(change.stats(), Some(partial.own_stats()));
        change.push(&edit(&text, "existing"));
        assert_eq!(change.stats(), None);
    }

    #[test]
    fn overall_uses_final_text_and_preserves_line_numbers_across_missing_context() {
        let old = (0..60).map(|i| format!("line {i}\n")).collect::<String>();
        let mid = old.replace("line 4\n", "first\nextra\n");
        let end = mid.replace("line 53\n", "last\n");
        let expected = edit(&old, &end);
        let files = [&edit(&old, &mid), &edit(&mid, &end)];
        let actual = overall_hunks(&files, expected.own_stats()).unwrap();
        assert_eq!(actual, expected.hunks);
        let undo = [&edit(&old, &mid), &edit(&mid, &old)];
        assert!(
            overall_hunks(&undo, DiffStats::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn overall_refuses_incomplete_redacted_or_contradictory_history() {
        let start = build_file_diff("a".into(), None, "one\ntwo\n");
        let end = edit("one\ntwo\n", "first\nsecond\n");
        let stats = start.own_stats();
        let actual = overall_hunks(&[&start, &end], stats).unwrap();
        assert_eq!(
            actual,
            build_file_diff("a".into(), None, "first\nsecond\n").hunks
        );
        assert!(overall_hunks(&[&start, &edit("x\ny\n", "a\nb\n")], stats).is_none());
        assert!(overall_hunks(&[&start, &edit("one\ntwo\n", "[REDACTED]\nb\n")], stats).is_none());
        let mut partial = start;
        partial.truncated = true;
        assert!(overall_hunks(&[&partial, &end], stats).is_none());
    }
}
