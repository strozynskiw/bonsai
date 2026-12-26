//! Conflicts between an agent's worktree and the project its change goes to.
//!
//! They are settled in the worktree. The project's current files are brought
//! in, each conflict is decided there, and the run counts from that point on,
//! so landing it afterwards is an ordinary clean merge or commit. The project
//! itself is only read.

use std::collections::{BTreeMap, BTreeSet};

use super::finish::{restore_worktree, result_tree, tree_of};
use super::*;
use crate::finish::{FinishError, revision_of};

/// Marks a conflict in what `git merge-file` prints. Long enough that a line
/// of the file itself, such as an underlined heading, is not taken for one.
const MARKER_SIZE: usize = 43;
/// The names on the markers left in a file, for the agent or an editor.
const PROJECT: &str = "project";
const BASE: &str = "before";
const AGENT: &str = "agent";
/// Git's own markers name a commit: it writes them into files too large to
/// take apart here.
const OPEN_MARKER: &str = "^<<<<<<< (project|[0-9a-f]{40})$";

/// Every conflict between a worktree and its project right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConflictSet {
    /// Names what was compared. Decisions hold for exactly this.
    pub(crate) revision: String,
    pub(crate) conflicts: Vec<Conflict>,
    /// A session's agent works in this worktree, so it can settle the rest.
    pub(crate) agent_here: bool,
}

/// One file, or a few that conflict together, such as two new names for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Conflict {
    /// Names the conflict in its set.
    pub(crate) path: String,
    pub(crate) body: ConflictBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConflictBody {
    /// Both sides changed the same lines of a text file.
    Lines(Vec<Part>),
    /// Only one side's files can be taken as a whole: something was deleted,
    /// renamed, or is not text. No files means that side has none.
    Versions {
        project: Vec<Version>,
        agent: Vec<Version>,
    },
}

/// A stretch of a text file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Part {
    /// Settled already: one side changed it at most.
    Same(String),
    Both {
        project: String,
        base: String,
        agent: String,
    },
}

/// Agreed lines shown on each side of a conflict.
const CONTEXT_LINES: usize = 3;

/// What is worth showing of the agreed lines between two conflicts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Nearby<'a> {
    /// Right after the conflict above.
    pub(crate) start: &'a str,
    /// Lines left out in between.
    pub(crate) left_out: usize,
    /// Right before the conflict below.
    pub(crate) end: &'a str,
}

impl ConflictBody {
    /// The agreed lines around the conflicts of part `index`, if it is one of
    /// agreed lines.
    pub(crate) fn nearby(&self, index: usize) -> Option<Nearby<'_>> {
        let Self::Lines(parts) = self else {
            return None;
        };
        let Some(Part::Same(text)) = parts.get(index) else {
            return None;
        };
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let head = if index == 0 { 0 } else { CONTEXT_LINES };
        let tail = if index + 1 == parts.len() {
            0
        } else {
            CONTEXT_LINES
        };
        // One line is shown rather than counted.
        if lines.len() <= head + tail + 1 {
            return Some(Nearby {
                start: text,
                left_out: 0,
                end: "",
            });
        }
        let start: usize = lines[..head].iter().map(|line| line.len()).sum();
        let end: usize = lines[lines.len() - tail..]
            .iter()
            .map(|line| line.len())
            .sum();
        Some(Nearby {
            start: &text[..start],
            left_out: lines.len() - head - tail,
            end: &text[text.len() - end..],
        })
    }
}

/// A file as one side has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) path: String,
    pub(crate) bytes: usize,
    /// None when it is binary or too large to show.
    pub(crate) text: Option<String>,
}

/// What to do about one conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Choice {
    Project,
    Agent,
    /// The project's lines, then the agent's.
    Both,
    Text(String),
    /// Leave both in the file, between markers.
    Open,
}

/// The choices for a file's conflicts, in order, by [`Conflict::path`].
pub(crate) type Choices = BTreeMap<String, Vec<Choice>>;

/// What settling left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Settled {
    /// Conflicts that are still open in the worktree.
    pub(crate) open: Vec<String>,
    /// Asks the agent to settle those, if there are any.
    pub(crate) request: Option<String>,
}

impl Conflict {
    /// How many choices it takes.
    pub(crate) fn choices(&self) -> usize {
        match &self.body {
            ConflictBody::Lines(parts) => parts
                .iter()
                .filter(|part| matches!(part, Part::Both { .. }))
                .count(),
            ConflictBody::Versions { .. } => 1,
        }
    }

    /// What happened to it, for the agent that has to settle it.
    fn for_agent(&self) -> String {
        let path = &self.path;
        let ConflictBody::Versions { project, agent } = &self.body else {
            return format!("- `{path}`: both versions are in the file, between markers");
        };
        let names = |side: &[Version]| {
            side.iter()
                .map(|version| format!("`{}`", version.path))
                .collect::<Vec<_>>()
                .join(", ")
        };
        match (project.as_slice(), agent.as_slice()) {
            ([], _) => format!("- `{path}`: deleted in the project, changed by you"),
            (_, []) => format!("- `{path}`: changed in the project, deleted by you"),
            ([one], [other]) if one.path == other.path => {
                format!("- `{path}`: changed on both sides, and it can't be merged as text")
            }
            _ => format!(
                "- `{path}`: {} in the project, {} here",
                names(project),
                names(agent)
            ),
        }
    }
}

fn request_for(open: &[&Conflict]) -> Option<String> {
    if open.is_empty() {
        return None;
    }
    let list: Vec<String> = open.iter().map(|conflict| conflict.for_agent()).collect();
    Some(format!(
        "The project changed while you worked, and its changes are in this worktree now. Settle the conflicts that are left:\n\n{}\n\nBetween markers, `{PROJECT}` is the project's version, `{BASE}` is what both started from and `{AGENT}` is yours. Keep what both sides meant to do and remove every marker. Then run the checks that cover these files. If both can't be kept, say which one you kept and why.",
        list.join("\n")
    ))
}

/// One side's entry for a path, as Git's index would hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    mode: String,
    object: String,
}

impl Entry {
    fn is_file(&self) -> bool {
        self.mode.starts_with("100")
    }
}

/// The versions of one conflicting path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Stages {
    base: Option<Entry>,
    project: Option<Entry>,
    agent: Option<Entry>,
}

/// Paths that conflict together.
type Group = BTreeMap<String, Stages>;

/// What `git merge-tree -z` reports: the tree it could make, and every
/// conflict in it.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    tree: String,
    groups: Vec<Group>,
}

impl Report {
    fn parse(output: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(output).context("Git named a file that is not UTF-8")?;
        let mut fields = text.split('\0');
        let tree = fields.next().unwrap_or_default().trim().to_string();
        anyhow::ensure!(!tree.is_empty(), "git merge-tree returned no tree");
        let mut paths = Group::new();
        for entry in fields.by_ref().take_while(|entry| !entry.is_empty()) {
            let (meta, path) = entry
                .split_once('\t')
                .context("git merge-tree returned an incomplete entry")?;
            let mut meta = meta.split(' ');
            let (Some(mode), Some(object), Some(stage)) = (meta.next(), meta.next(), meta.next())
            else {
                anyhow::bail!("git merge-tree returned an incomplete entry");
            };
            let entry = Some(Entry {
                mode: mode.to_string(),
                object: object.to_string(),
            });
            let stages = paths.entry(path.to_string()).or_default();
            match stage {
                "1" => stages.base = entry,
                "2" => stages.project = entry,
                _ => stages.agent = entry,
            }
        }
        let mut groups: Vec<Group> = Vec::new();
        // Then messages: a count, that many paths, the kind and the text.
        while let Some(count) = fields.next().and_then(|count| count.trim().parse().ok()) {
            let named: Vec<&str> = fields.by_ref().take(count).collect();
            let kind = fields.next().unwrap_or_default();
            fields.next();
            if !kind.starts_with("CONFLICT") {
                continue;
            }
            let mut joined = Group::new();
            for path in named {
                if let Some(stages) = paths.remove(path) {
                    joined.insert(path.to_string(), stages);
                } else if let Some(at) = groups.iter().position(|group| group.contains_key(path)) {
                    joined.extend(groups.swap_remove(at));
                }
            }
            if !joined.is_empty() {
                groups.push(joined);
            }
        }
        // Nothing is dropped, whatever a later Git may call it.
        groups.extend(
            paths
                .into_iter()
                .map(|(path, stages)| Group::from([(path, stages)])),
        );
        groups.sort_by(|one, other| one.keys().next().cmp(&other.keys().next()));
        Ok(Self { tree, groups })
    }
}

/// Takes apart what `git merge-file` printed.
fn parts_of(merged: &str) -> Vec<Part> {
    enum Side {
        Outside,
        Project,
        Base,
        Agent,
    }
    let marker =
        |sign: char, label: &str| format!("{}{label}", sign.to_string().repeat(MARKER_SIZE));
    let start = marker('<', &format!(" {PROJECT}"));
    let base_start = marker('|', &format!(" {BASE}"));
    let agent_start = marker('=', "");
    let end = marker('>', &format!(" {AGENT}"));

    let mut parts = Vec::new();
    let mut same = String::new();
    let (mut project, mut base, mut agent) = (String::new(), String::new(), String::new());
    let mut side = Side::Outside;
    for line in merged.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        side = match side {
            Side::Outside if bare == start => {
                if !same.is_empty() {
                    parts.push(Part::Same(std::mem::take(&mut same)));
                }
                Side::Project
            }
            Side::Project if bare == base_start => Side::Base,
            Side::Base if bare == agent_start => Side::Agent,
            Side::Agent if bare == end => {
                parts.push(Part::Both {
                    project: std::mem::take(&mut project),
                    base: std::mem::take(&mut base),
                    agent: std::mem::take(&mut agent),
                });
                Side::Outside
            }
            inside => {
                match inside {
                    Side::Outside => &mut same,
                    Side::Project => &mut project,
                    Side::Base => &mut base,
                    Side::Agent => &mut agent,
                }
                .push_str(line);
                inside
            }
        };
    }
    if !same.is_empty() {
        parts.push(Part::Same(same));
    }
    parts
}

/// `text` ending a line, so what follows starts on its own.
fn push_lines(out: &mut String, text: &str) {
    out.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        out.push('\n');
    }
}

/// The file with every choice made. Open conflicts stay between markers.
fn compose(parts: &[Part], choices: &[Choice]) -> String {
    let mut out = String::new();
    let mut choices = choices.iter();
    for part in parts {
        let (project, base, agent) = match part {
            Part::Same(text) => {
                out.push_str(text);
                continue;
            }
            Part::Both {
                project,
                base,
                agent,
            } => (project, base, agent),
        };
        match choices.next().unwrap_or(&Choice::Open) {
            Choice::Project => out.push_str(project),
            Choice::Agent => out.push_str(agent),
            Choice::Both => {
                push_lines(&mut out, project);
                out.push_str(agent);
            }
            Choice::Text(text) => out.push_str(text),
            Choice::Open => {
                out.push_str(&format!("<<<<<<< {PROJECT}\n"));
                push_lines(&mut out, project);
                out.push_str(&format!("||||||| {BASE}\n"));
                push_lines(&mut out, base);
                out.push_str("=======\n");
                push_lines(&mut out, agent);
                out.push_str(&format!(">>>>>>> {AGENT}\n"));
            }
        }
    }
    out
}

/// The worktree and the project side by side.
struct Comparison {
    set: ConflictSet,
    groups: Vec<Group>,
    /// Git's merge, with whatever it left in the conflicting paths.
    merged: String,
    source: String,
    result: String,
}

impl Comparison {
    async fn read(storage: &Storage, point: &RecoveryPoint) -> Result<Self> {
        static COMPARISONS: AtomicU64 = AtomicU64::new(0);
        let call = COMPARISONS.fetch_add(1, Ordering::Relaxed);
        let index = |side: &str| {
            managed_index_path(storage.home_dir(), &point.id, &format!("{side}-{call}"))
        };
        let repository = &point.repository_path;
        let result = result_tree(point, &index("conflicts-result")).await?;
        let source = snapshot_tree(repository, &index("conflicts-source")).await?;
        let baseline = tree_of(repository, &point.baseline_ref).await?;
        let output = merge_tree_output(point, &source, &result, "-z").await?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            ensure_git_success(&output)?;
        }
        let Report { tree, groups } = Report::parse(&output.stdout)?;
        let mut conflicts = Vec::with_capacity(groups.len());
        for group in &groups {
            conflicts.push(read_conflict(storage, repository, group).await?);
        }
        Ok(Self {
            set: ConflictSet {
                revision: revision_of([Some(&source), Some(&result), Some(&baseline)]),
                conflicts,
                agent_here: point.session_id.is_some(),
            },
            groups,
            merged: tree,
            source,
            result,
        })
    }

    /// Git's merge with `choices` made, and the conflicts they leave open.
    async fn settle(
        &self,
        storage: &Storage,
        point: &RecoveryPoint,
        choices: &Choices,
    ) -> std::result::Result<(String, Vec<&Conflict>), FinishError> {
        let known: BTreeSet<&str> = self
            .set
            .conflicts
            .iter()
            .map(|conflict| conflict.path.as_str())
            .collect();
        if let Some(path) = choices.keys().find(|path| !known.contains(path.as_str())) {
            return Err(FinishError::Invalid(format!(
                "There is no conflict in {path}."
            )));
        }
        let repository = &point.repository_path;
        let mut open = Vec::new();
        let mut edits = TreeEdits::default();
        for (conflict, group) in self.set.conflicts.iter().zip(&self.groups) {
            let path = &conflict.path;
            let picked = choices.get(path).map(Vec::as_slice).unwrap_or_default();
            if !picked.is_empty() && picked.len() != conflict.choices() {
                return Err(FinishError::Invalid(format!(
                    "{path} has {} conflicts, not {}.",
                    conflict.choices(),
                    picked.len()
                )));
            }
            if picked.is_empty() || picked.contains(&Choice::Open) {
                open.push(conflict);
            }
            match &conflict.body {
                ConflictBody::Lines(parts) => {
                    let mode = file_mode(repository, &self.merged, path).await?;
                    let text = compose(parts, picked);
                    let object = write_blob(repository, text.as_bytes()).await?;
                    edits.put(path, &Entry { mode, object });
                }
                ConflictBody::Versions { .. } => {
                    let side = match picked.first() {
                        None | Some(Choice::Open) => continue,
                        Some(Choice::Project) => |stages: &Stages| stages.project.clone(),
                        Some(Choice::Agent) => |stages: &Stages| stages.agent.clone(),
                        Some(Choice::Both | Choice::Text(_)) => {
                            return Err(FinishError::Invalid(format!(
                                "{path} can only be taken from one side."
                            )));
                        }
                    };
                    for (path, stages) in group {
                        match side(stages) {
                            Some(entry) => edits.put(path, &entry),
                            None => edits.remove(path),
                        }
                    }
                }
            }
        }
        let index = managed_index_path(storage.home_dir(), &point.id, "settle");
        let tree = edits.apply(repository, &index, &self.merged).await?;
        Ok((tree, open))
    }
}

/// Changes to a tree, as `git update-index --index-info` reads them.
#[derive(Debug, Default)]
struct TreeEdits(String);

impl TreeEdits {
    fn put(&mut self, path: &str, entry: &Entry) {
        self.0
            .push_str(&format!("{} {}\t{path}\0", entry.mode, entry.object));
    }

    fn remove(&mut self, path: &str) {
        self.0.push_str(&format!("0 {}\t{path}\0", "0".repeat(40)));
    }

    async fn apply(&self, repository: &Path, index: &Path, tree: &str) -> Result<String> {
        if self.0.is_empty() {
            return Ok(tree.to_string());
        }
        if let Some(parent) = index.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        remove_file_if_present(index).await?;
        let env = [("GIT_INDEX_FILE", index.as_os_str().to_owned())];
        let written = async {
            run_git(repository, ["read-tree", tree].map(OsString::from), &env).await?;
            let output = git_output(
                repository,
                ["update-index", "-z", "--index-info"].map(OsString::from),
                &env,
                Some(self.0.as_bytes()),
            )
            .await?;
            ensure_git_success(&output)?;
            run_git_stdout_os(repository, [OsString::from("write-tree")], &env).await
        }
        .await;
        remove_file_if_present(index).await?;
        written
    }
}

async fn read_conflict(storage: &Storage, repository: &Path, group: &Group) -> Result<Conflict> {
    if let Some((path, stages)) = group.first_key_value()
        && group.len() == 1
        && let Some(parts) = read_lines(storage, repository, stages).await?
    {
        return Ok(Conflict {
            path: path.clone(),
            body: ConflictBody::Lines(parts),
        });
    }
    let (mut project, mut agent) = (Vec::new(), Vec::new());
    for (path, stages) in group {
        for (side, entry) in [(&mut project, &stages.project), (&mut agent, &stages.agent)] {
            if let Some(entry) = entry {
                side.push(read_version(repository, path, entry).await?);
            }
        }
    }
    // The name the user knows it by comes first.
    let path = project
        .first()
        .or(agent.first())
        .map(|version| version.path.clone())
        .or_else(|| group.keys().next().cloned())
        .context("git merge-tree reported a conflict without a file")?;
    Ok(Conflict {
        path,
        body: ConflictBody::Versions { project, agent },
    })
}

async fn read_version(repository: &Path, path: &str, entry: &Entry) -> Result<Version> {
    // A submodule's commit is not an object of this repository.
    let (bytes, text) = if entry.mode == "160000" {
        (0, None)
    } else {
        let bytes = object_size(repository, &entry.object).await?;
        (bytes, object_text(repository, &entry.object).await?)
    };
    Ok(Version {
        path: path.to_string(),
        bytes,
        text,
    })
}

/// Both sides line by line, or None when they can't be merged as text.
async fn read_lines(
    storage: &Storage,
    repository: &Path,
    stages: &Stages,
) -> Result<Option<Vec<Part>>> {
    let (Some(project), Some(agent)) = (&stages.project, &stages.agent) else {
        return Ok(None);
    };
    if !project.is_file() || !agent.is_file() {
        return Ok(None);
    }
    let base = match &stages.base {
        Some(entry) if entry.is_file() => object_text(repository, &entry.object).await?,
        Some(_) => None,
        None => Some(String::new()),
    };
    let project = object_text(repository, &project.object).await?;
    let agent = object_text(repository, &agent.object).await?;
    let (Some(project), Some(base), Some(agent)) = (project, base, agent) else {
        return Ok(None);
    };
    let merged = merge_file(storage, repository, [&project, &base, &agent]).await?;
    let mut parts = parts_of(&merged);
    if !parts.iter().any(|part| matches!(part, Part::Both { .. })) {
        // Git's two merges can disagree. The file as a whole is the question then.
        parts = vec![Part::Both {
            project,
            base,
            agent,
        }];
    } else if let Some(Part::Both {
        project: last_project,
        base: last_base,
        agent: last_agent,
    }) = parts.last_mut()
    {
        // Git ends every line before a marker, also one the file left open.
        for (part, whole) in [
            (last_project, &project),
            (last_base, &base),
            (last_agent, &agent),
        ] {
            if !whole.ends_with('\n') && part.ends_with('\n') {
                part.pop();
            }
        }
    }
    Ok(Some(parts))
}

/// `git merge-file` over the project's, the base and the agent's text.
async fn merge_file(storage: &Storage, repository: &Path, texts: [&str; 3]) -> Result<String> {
    let parent = storage.home_dir().join("recovery");
    tokio::fs::create_dir_all(&parent).await?;
    let folder = tempfile::tempdir_in(&parent).context("Failed to create a folder to merge in")?;
    let mut args: Vec<OsString> = ["merge-file", "-p", "--zdiff3"]
        .map(OsString::from)
        .to_vec();
    args.push(format!("--marker-size={MARKER_SIZE}").into());
    for label in [PROJECT, BASE, AGENT] {
        args.extend(["-L", label].map(OsString::from));
    }
    for (name, text) in [PROJECT, BASE, AGENT].into_iter().zip(texts) {
        let path = folder.path().join(name);
        tokio::fs::write(&path, text).await?;
        args.push(path.into_os_string());
    }
    let output = git_output(repository, args, &[], None).await?;
    // It exits with the number of conflicts, or 255 when it failed.
    if !matches!(output.status.code(), Some(0..=127)) {
        ensure_git_success(&output)?;
    }
    String::from_utf8(output.stdout).context("git merge-file returned text that is not UTF-8")
}

async fn file_mode(repository: &Path, tree: &str, path: &str) -> Result<String> {
    let entry = run_git_stdout(
        repository,
        &[
            "--literal-pathspecs",
            "ls-tree",
            "--full-tree",
            tree,
            "--",
            path,
        ],
    )
    .await?;
    let mode = entry.split(' ').next().unwrap_or_default();
    Ok(if mode.is_empty() { "100644" } else { mode }.to_string())
}

async fn write_blob(repository: &Path, bytes: &[u8]) -> Result<String> {
    let args = ["hash-object", "-w", "--stdin"].map(OsString::from);
    let output = git_output(repository, args, &[], Some(bytes)).await?;
    ensure_git_success(&output)?;
    crate::util::git::trimmed_stdout(&output)
}

/// Changed files that still hold conflict markers a settled merge left open.
pub(super) async fn open_conflicts(
    repository: &Path,
    baseline_tree: &str,
    result_tree: &str,
) -> Result<Vec<String>> {
    let pattern = format!("-G{OPEN_MARKER}");
    let names = run_git_bytes(
        repository,
        [
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=d",
            "-z",
            &pattern,
            baseline_tree,
            result_tree,
        ]
        .map(OsString::from),
        &[],
    )
    .await?;
    Ok(String::from_utf8_lossy(&names)
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect())
}

/// Why a change with open conflicts cannot land.
pub(super) fn open_reason(files: &[String]) -> String {
    format!(
        "{} still {} conflict markers. Finish {} or ask the agent to.",
        files.join(", "),
        if files.len() == 1 { "has" } else { "have" },
        if files.len() == 1 { "it" } else { "them" },
    )
}

/// Reads what conflicts between the worktree of recovery `id` and its
/// project. Changes nothing, so the agent may still be working.
///
/// # Errors
///
/// Fails when the point has no worktree or result, or Git fails.
pub(crate) async fn conflicts(storage: &Storage, id: &RecoveryId) -> Result<ConflictSet> {
    let point = storage.recovery_point(id).await?;
    Ok(Comparison::read(storage, &point).await?.set)
}

/// Brings the project's current files into the idle worktree of recovery `id`
/// and settles the conflicts as `choices` say. Conflicts without a choice stay
/// open there. From then on the run's change counts from these files.
///
/// # Errors
///
/// [`FinishError::Changed`] when either side is not what `revision` names,
/// [`FinishError::Invalid`] for choices that don't fit, or Git's own reason.
/// The worktree is as before in all of these cases.
pub(crate) async fn settle_conflicts(
    storage: &Storage,
    id: &RecoveryId,
    revision: &str,
    choices: &Choices,
) -> std::result::Result<Settled, FinishError> {
    let point = storage.recovery_point(id).await?;
    ensure_actionable(&point)?;
    let compared = Comparison::read(storage, &point).await?;
    if compared.set.revision != revision {
        return Err(FinishError::Changed);
    }
    let (tree, open) = compared.settle(storage, &point, choices).await?;
    let repository = &point.repository_path;
    let head = optional_git_stdout(repository, &["rev-parse", "--verify", "HEAD"]).await?;
    let baseline = commit_as(&point, "baseline", &compared.source, head.as_deref()).await?;
    let mut refs = format!("update {} {baseline}\n", point.baseline_ref);
    if let Some(result_ref) = &point.result_ref {
        let result = commit_as(&point, "result", &tree, Some(&baseline)).await?;
        refs.push_str(&format!("update {result_ref} {result}\n"));
    }

    let worktree = point.worktree_path.as_deref().filter(|path| path.is_dir());
    let moved = async {
        if let Some(worktree) = worktree {
            // Git updates files only from an index that describes them.
            run_git_stdout(worktree, &["read-tree", &compared.result]).await?;
            restore_worktree(worktree, &baseline, &tree).await?;
        }
        run_git_with_input(repository, &["update-ref", "--stdin"], refs.as_bytes()).await
    }
    .await;
    if let Err(error) = moved {
        if let Some(worktree) = worktree {
            restore_worktree(worktree, &point.baseline_ref, &compared.result)
                .await
                .with_context(|| {
                    format!(
                        "The agent's work is saved as tree {}, but its worktree could not be restored after: {error:#}",
                        compared.result
                    )
                })?;
        }
        return Err(FinishError::Git(error));
    }
    if let Err(error) = storage.outdate_checkout_checks(id).await {
        tracing::warn!(%error, %id, "the checks of a settled result still count as passed");
    }
    Ok(Settled {
        request: request_for(&open),
        open: open.iter().map(|conflict| conflict.path.clone()).collect(),
    })
}

/// A commit of `tree` for Bonsai's own records.
async fn commit_as(
    point: &RecoveryPoint,
    what: &str,
    tree: &str,
    parent: Option<&str>,
) -> Result<String> {
    let mut args = vec!["commit-tree", tree];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let message = format!("Bonsai recovery {}: {what}", point.id);
    args.extend(["-m", &message]);
    run_git_stdout_os(
        &point.repository_path,
        args.into_iter().map(OsString::from),
        &recovery_identity(),
    )
    .await
}

#[cfg(test)]
mod tests;
