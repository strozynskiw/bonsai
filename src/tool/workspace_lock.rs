use std::path::PathBuf;
use std::sync::{Arc, Weak};

use anyhow::Result;
use tokio::sync::Mutex;

use crate::storage::{SessionId, Storage, WorkspaceLockGuard};
use crate::tool::SharedActiveSessionId;

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceLockContext {
    project_root: PathBuf,
    storage: Option<Storage>,
    active_session_id: Option<SharedActiveSessionId>,
    active_writer: Arc<Mutex<Option<ActiveWriter>>>,
}

#[derive(Debug)]
struct ActiveWriter {
    session_id: SessionId,
    lease: Weak<WorkspaceLockGuard>,
}

impl WorkspaceLockContext {
    pub(crate) fn disabled(project_root: PathBuf) -> Self {
        Self {
            project_root,
            storage: None,
            active_session_id: None,
            active_writer: Arc::default(),
        }
    }

    pub(crate) fn new(
        project_root: PathBuf,
        storage: Storage,
        active_session_id: SharedActiveSessionId,
    ) -> Self {
        Self {
            project_root,
            storage: Some(storage),
            active_session_id: Some(active_session_id),
            active_writer: Arc::default(),
        }
    }

    pub(crate) async fn acquire_write(&self) -> Result<Option<Arc<WorkspaceLockGuard>>> {
        let Some(storage) = &self.storage else {
            return Ok(None);
        };
        let Some(session_id) = self.active_session().await else {
            return Ok(None);
        };
        let mut active_writer = self.active_writer.lock().await;
        if let Some(writer) = active_writer.as_ref()
            && writer.session_id == session_id
            && let Some(lease) = writer.lease.upgrade()
        {
            return Ok(Some(lease));
        }

        // The runtime batches only disjoint mutations together. They share
        // one lease while in flight, with no strong reference between batches.
        let lease = storage
            .acquire_workspace_write_lock(&self.project_root, session_id)
            .await?;
        let lease = Arc::new(lease);
        *active_writer = Some(ActiveWriter {
            session_id,
            lease: Arc::downgrade(&lease),
        });
        Ok(Some(lease))
    }

    async fn active_session(&self) -> Option<SessionId> {
        let active_session_id = self.active_session_id.as_ref()?;
        *active_session_id.lock().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::HookEngine;
    use crate::tool::test_utils::TestFixture;
    use crate::tool::{ActionPolicy, EditTool, Tool, WriteTool};
    use crate::yolo::YoloMode;
    use serde_json::json;

    #[tokio::test]
    async fn concurrent_edit_and_write_share_the_active_workspace_lease() {
        let fixture = TestFixture::new();
        let database = crate::storage::test_utils::TestStorage::new().await;
        let storage = database.storage.clone();
        let root = &fixture.project_root;
        let id = storage
            .start_session(root, "anthropic", "claude-sonnet-4-5", Default::default())
            .await
            .unwrap();
        storage.record_session_heartbeat(id, true).await.unwrap();
        let locks =
            WorkspaceLockContext::new(root.clone(), storage, Arc::new(Mutex::new(Some(id))));
        let existing = fixture.create_file("calc.py", "result = 1\n");
        fixture
            .read_tracker
            .mark_read(&existing.canonicalize().unwrap())
            .await;
        let hooks = Arc::new(HookEngine::disabled());
        let edit = EditTool::with_hooks_and_locks(
            root.clone(),
            fixture.read_tracker.clone(),
            YoloMode::new(),
            hooks.clone(),
            locks.clone(),
            ActionPolicy::testing(),
        );
        let write = WriteTool::with_hooks_and_locks(
            root.clone(),
            fixture.read_tracker,
            YoloMode::new(),
            hooks,
            locks.clone(),
            ActionPolicy::testing(),
        );

        // Keep the row held throughout both calls to make contention
        // deterministic rather than depending on how quickly SQLite polls.
        let lease = locks.acquire_write().await.unwrap().unwrap();
        let (edit, write) = tokio::join!(
            edit.execute(json!({
                "path": "calc.py",
                "old_string": "result = 1",
                "new_string": "result = 2",
            })),
            write.execute(json!({
                "path": "test_calc.py",
                "content": "assert 1 + 1 == 2\n",
            })),
        );
        edit.unwrap();
        write.unwrap();
        assert_eq!(std::fs::read_to_string(existing).unwrap(), "result = 2\n");
        assert!(root.join("test_calc.py").is_file());
        assert_eq!(Arc::strong_count(&lease), 1);
    }
}
