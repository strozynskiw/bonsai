//! Explicit Git snapshots. No process runs from paint, key handling, or
//! ordinary Work navigation. Never turn a failed inspection into a clean tree.
use super::{AppState, DetailModal, Document, Inspection, Kind, ModalKind, View};
use crate::util::git::async_inspection_command;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot::{self, error::TryRecvError};

const MAX_STATUS_BYTES: u64 = 512 * 1024;
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

enum Record {
    Git(Box<Document>),
    Comparison(String),
}

pub(crate) struct Scan {
    id: u64,
    result: oneshot::Receiver<Result<Record, &'static str>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn snapshot(body: &str, summary: &str) -> Document {
    Document::text(Kind::Workspace, "Workspace changes", body, summary)
}

impl Inspection {
    pub(super) fn open_workspace(&mut self) {
        let data = Arc::make_mut(&mut self.data);
        let id = *data.workspace.get_or_insert(data.docs.len());
        let loading = snapshot("Reading Git status…", "Checking");
        if id == data.docs.len() {
            data.docs.push(loading);
        } else {
            data.docs[id] = loading;
        }
        if self.page.view != View::Read(id) {
            self.push(View::Read(id), 0);
        }
        self.page.cursor = 0;
        self.page.column = 0;
        self.request_scan(id);
    }

    pub(super) fn request_scan(&mut self, doc: usize) {
        self.pending = Some((NEXT_REQUEST.fetch_add(1, Ordering::Relaxed), doc));
    }
}

pub(crate) fn poll(app: &mut AppState) -> bool {
    let generation = app.command_generation();
    let slot = &mut app.modal_ui.workspace_scan;
    let Some(ModalKind::Detail(DetailModal::Inspect(state))) = &mut app.modal else {
        *slot = None;
        return false;
    };
    if generation != state.generation || app.session.id != state.session {
        *slot = None;
        app.dismiss_modal();
        return true;
    }
    let Some((id, doc)) = state.pending else {
        *slot = None;
        return false;
    };
    let value = if !app.workspace.trusted {
        Err("Restricted workspace.\nInspection requires a trusted project.")
    } else if let Some(scan) = slot.as_mut().filter(|s| s.id == id) {
        match scan.result.try_recv() {
            Ok(document) => document,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Closed) => Err("Inspection stopped."),
        }
    } else {
        let root = app.workspace.project_root.clone();
        let comparison = state.data.comparisons.get(&doc).cloned();
        let (send, result) = oneshot::channel();
        let task = tokio::spawn(async move {
            let read_record = async {
                if let Some(scope) = comparison {
                    preflight(&root, true).await?;
                    scope.compare(&root).await.map(Record::Comparison)
                } else {
                    read(&root)
                        .await
                        .map(|document| Record::Git(Box::new(document)))
                }
            };
            let value = tokio::time::timeout(std::time::Duration::from_secs(8), read_record)
                .await
                .unwrap_or(Err("Inspection timed out."));
            let _ = send.send(value);
        });
        *slot = Some(Scan { id, result, task });
        return false;
    };
    state.pending = None;
    *slot = None;
    let data = Arc::make_mut(&mut state.data);
    if data.workspace == Some(doc) {
        data.docs[doc] = match value {
            Ok(Record::Git(value)) => *value,
            Err(reason) => snapshot(reason, "Unavailable"),
            _ => return false,
        };
        state.page.cursor = 0;
        state.page.column = 0;
    } else if data.comparisons.contains_key(&doc) {
        let message = match value {
            Ok(Record::Comparison(message)) => message,
            Err(reason) => format!(
                "Unverified · {}",
                reason.lines().next().unwrap_or("Unavailable")
            ),
            _ => return false,
        };
        data.docs[doc].rows[super::checks::CURRENT_INPUTS].text = message;
    }
    true
}

async fn preflight(root: &Path, comparing: bool) -> Result<(), &'static str> {
    if root.as_os_str().is_empty() {
        return Err("Project root unavailable.");
    }
    // Git status may spawn clean/process filters even for a read. Fail
    // closed rather than running them or reporting transformed files dirty.
    // Query the actual configuration. The status wrapper injects
    // core.fsmonitor=false, but the verifier uses its own Git commands.
    let filters = tokio::process::Command::new("git")
        .current_dir(root)
        .kill_on_drop(true)
        .arg("--no-pager")
        .args([
            "config",
            "--name-only",
            "--get-regexp",
            if comparing {
                r"^(core\.fsmonitor|filter\..*\.(clean|process))$"
            } else {
                r"^filter\..*\.(clean|process)$"
            },
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map_err(|_| "Git unavailable.")?;
    match filters.code() {
        Some(1) => {}
        Some(0) => {
            return Err(
                "Git helpers or filters configured.\nSkipped to avoid running external helpers.",
            );
        }
        _ => return Err("Could not check Git configuration."),
    }
    Ok(())
}

async fn read(root: &Path) -> Result<Document, &'static str> {
    preflight(root, false).await?;
    let mut child = async_inspection_command(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--renames",
            "--ignore-submodules=all",
            "--",
            ".",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "Could not start Git.")?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or("Git output unavailable.")?
        .take(MAX_STATUS_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "Could not read Git status.")?;
    if bytes.len() as u64 > MAX_STATUS_BYTES {
        return Err("Status exceeds 512 KiB. No partial result shown.");
    }
    if !child.wait().await.is_ok_and(|s| s.success()) {
        return Err("No readable Git worktree for this project.");
    }
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> Result<Document, &'static str> {
    if !bytes.is_empty() && !bytes.ends_with(&[0]) {
        return Err("Incomplete Git status.");
    }
    let mut records = bytes.split(|&b| b == 0).filter(|r| !r.is_empty());
    let mut lines = Vec::new();
    let mut count = 0;
    let invalid = "Incomplete Git status.";
    while let Some(record) = records.next() {
        let [x, y, b' ', path @ ..] = record else {
            return Err(invalid);
        };
        if path.is_empty() {
            return Err(invalid);
        }
        let mut path = path_label(path);
        if matches!(*x, b'R' | b'C') || matches!(*y, b'R' | b'C') {
            let old = records.next().filter(|p| !p.is_empty()).ok_or(invalid)?;
            path = format!("{} → {path}", path_label(old));
        }
        let status = match (*x, *y) {
            (b'?', b'?') => "untracked",
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => "conflict",
            (b' ', _) => "unstaged",
            (_, b' ') => "staged",
            _ => "both",
        };
        lines.push(format!("{status:<10} {}{}  {path}", *x as char, *y as char));
        count += 1;
    }
    if lines.is_empty() {
        lines.push("No changes reported for this project.".into());
    }
    lines.push("Git snapshot · authorship unknown".into());
    lines.push("Repository paths · submodules excluded".into());
    Ok(snapshot(
        &lines.join("\n"),
        &format!("{count} paths · Git snapshot"),
    ))
}

fn path_label(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .flat_map(|ch| ch.escape_debug())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::test_env::with_git_config;

    #[test]
    fn parses_status_columns_without_executing_or_splitting_names() {
        let doc=parse(b"M  x\0 M y\0MM z\0?? new file\0UU conflict\0R  destination\0original\0?? two\nlines\0").unwrap();
        assert_eq!(doc.summary, "7 paths · Git snapshot");
        for (row, status) in
            doc.rows
                .iter()
                .zip(["staged", "unstaged", "both", "untracked", "conflict"])
        {
            assert!(row.text.starts_with(status), "{}", row.text);
        }
        assert!(doc.rows[5].text.contains("original → destination"));
        assert!(doc.rows[6].text.contains("two\\nlines"));
        assert!(parse(b"R  orphan\0").is_err());
        assert!(parse(b"?? incomplete").is_err());
    }

    #[tokio::test]
    async fn git_snapshot_distinguishes_unavailable_clean_and_dirty_without_refreshing_index() {
        with_git_config("", check_git_snapshot()).await;
    }

    async fn check_git_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(read(root).await.is_err());
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init", "-q"]);
        assert!(
            read(root).await.unwrap().rows[0]
                .text
                .contains("No changes reported")
        );
        std::fs::write(root.join("tracked.txt"), "new").unwrap();
        git(&["add", "tracked.txt"]);
        std::fs::write(root.join("tracked.txt"), "changed").unwrap();
        std::fs::write(root.join("other.txt"), "new").unwrap();
        let before = std::fs::read(root.join(".git/index")).unwrap();
        let doc = read(root).await.unwrap();
        assert!(
            doc.rows
                .iter()
                .any(|r| r.text.starts_with("both") && r.text.contains("tracked.txt"))
        );
        assert!(
            doc.rows
                .iter()
                .any(|r| r.text.starts_with("untracked") && r.text.contains("other.txt"))
        );
        assert_eq!(before, std::fs::read(root.join(".git/index")).unwrap());
    }

    #[tokio::test]
    async fn global_process_filter_still_blocks_status_and_comparison() {
        with_git_config(
            "[filter \"lfs\"]\nprocess = git-lfs filter-process\n",
            async {
                let dir = tempfile::tempdir().unwrap();
                for comparing in [false, true] {
                    assert!(
                        preflight(dir.path(), comparing)
                            .await
                            .unwrap_err()
                            .contains("filters")
                    );
                }
            },
        )
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn comparison_blocks_configured_monitors_while_status_disables_them() {
        with_git_config("", async {
            let dir = tempfile::tempdir().unwrap();
            crate::util::git::setup_test_fsmonitor(dir.path());
            assert!(
                preflight(dir.path(), true)
                    .await
                    .unwrap_err()
                    .contains("helpers")
            );
            read(dir.path()).await.unwrap();
            assert!(!dir.path().join("fsmonitor-ran").exists());
        })
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn configured_clean_filter_is_never_run() {
        with_git_config("", async {
            let dir = tempfile::tempdir().unwrap();
            crate::util::git::setup_test_clean_filter(dir.path());
            assert!(read(dir.path()).await.unwrap_err().contains("filters"));
            assert!(!dir.path().join("clean-filter-ran").exists());
        })
        .await;
    }
}
