use std::path::Path;

use tempfile::TempDir;

use crate::provider::ReasoningSelection;
use crate::storage::{SessionId, Storage};

pub(crate) struct TestStorage {
    pub temp_dir: TempDir,
    pub storage: Storage,
}

impl Storage {
    /// Why each refused action in the whole database was refused.
    pub(crate) async fn refused_authorizations_for_test(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT reason FROM authorization_decisions WHERE decision = 'deny'")
            .fetch_all(&self.pool)
            .await
            .expect("test storage should list decisions")
    }
}

impl TestStorage {
    /// Save one finished check run for each of `runs` in a new session: its
    /// command, how long it took, and whether it only passed when repeated.
    pub(crate) async fn save_past_checks(&self, runs: &[(&str, i64, bool)]) -> SessionId {
        use crate::verification::{
            UNSTABLE_CHECK, VerificationCheck, VerificationCheckStatus, VerificationKind,
            VerificationRunRecord, VerificationRunStatus,
        };

        let session = self.start_session().await;
        let mut records = Vec::new();
        for (index, (command, ms, unstable)) in runs.iter().enumerate() {
            let call = format!("past-{index}");
            let started = 1_700_000_000_000 + index as i64 * 3_600_000;
            let check = VerificationCheck {
                name: "Tests".to_owned(),
                command: (*command).to_owned(),
            };
            let mut run = VerificationRunRecord::running(VerificationKind::Test, &[check]);
            // A later edit made it stale, as it does for most runs.
            run.status = VerificationRunStatus::Stale;
            if *unstable {
                run.checks[0].failure_signatures = vec!["it failed".to_owned()];
                run.terminal_reason = Some(UNSTABLE_CHECK.to_owned());
            }
            run.checks[0].record_attempt(
                &call,
                VerificationCheckStatus::Passed,
                Some(0),
                started + ms,
            );
            records.push(run);
            sqlx::query(
                "INSERT INTO tool_calls (session_id, call_id, seq, name, status, started_at_ms) \
                 VALUES (?, ?, ?, 'bash', 'succeeded', ?)",
            )
            .bind(session.as_i64())
            .bind(&call)
            .bind(index as i64)
            .bind(started)
            .execute(&self.storage.pool)
            .await
            .expect("tool call should be saved");
        }
        self.storage
            .replace_verification_runs_snapshot(session, &records)
            .await
            .expect("check runs should be saved");
        session
    }

    pub(crate) async fn new() -> Self {
        use std::io::Write;

        // Only immutable bytes are shared. Each test still uses a private
        // directory, database, startup lock, WAL and connection pool.
        static BLANK: tokio::sync::OnceCell<Vec<u8>> = tokio::sync::OnceCell::const_new();
        let image = BLANK.get_or_init(Self::blank_image).await;
        let temp_dir = TempDir::new().expect("create test home");
        let mut options = std::fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            super::set_unix_mode(temp_dir.path(), 0o700).unwrap();
            options.mode(0o600);
        }
        options
            .open(temp_dir.path().join("bonsai.db"))
            .expect("create a separate test database")
            .write_all(image)
            .expect("copy the initial test database");
        Self::open(temp_dir).await
    }

    async fn blank_image() -> Vec<u8> {
        let seed = Self::fresh().await;
        let checkpoint: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&seed.storage.pool)
            .await
            .expect("checkpoint the initial test database");
        assert_eq!(checkpoint, (0, 0, 0), "unflushed test database");
        seed.storage.close().await;
        std::fs::read(seed.storage.db_path()).expect("read the initial test database")
    }

    /// Keep first-install and migration tests on a genuinely absent database.
    pub(super) async fn fresh() -> Self {
        Self::open(TempDir::new().expect("create test home")).await
    }

    async fn open(temp_dir: TempDir) -> Self {
        let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
            .await
            .expect("test storage should open");
        Self { temp_dir, storage }
    }

    /// Fail every later save of an authorization decision, as a full disk would.
    pub(crate) async fn refuse_authorization_records(&self) {
        for statement in [
            "CREATE TRIGGER simulate_full_disk BEFORE INSERT ON authorization_decisions \
             BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END",
            // Other connections of the pool can still hold the old schema.
            "PRAGMA wal_checkpoint(TRUNCATE)",
        ] {
            sqlx::query(statement)
                .execute(&self.storage.pool)
                .await
                .expect("test storage should accept the failure trigger");
        }
    }

    pub(crate) fn project_path(&self) -> &Path {
        self.temp_dir.path()
    }

    pub(crate) async fn start_session(&self) -> SessionId {
        self.start_session_with("anthropic", "claude-sonnet-4-5")
            .await
    }

    pub(crate) async fn start_session_with(&self, provider_id: &str, model: &str) -> SessionId {
        self.storage
            .start_session(
                self.project_path(),
                provider_id,
                model,
                ReasoningSelection::default(),
            )
            .await
            .expect("test session should start")
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};

/// Per-database counters shared by the server, HTTP handlers and test harness.
#[derive(Debug, Default)]
pub(crate) struct ReadCounts {
    pub(super) full: AtomicUsize,
    pub(super) reconciled: AtomicUsize,
    pub(crate) copied: AtomicUsize,
}

impl ReadCounts {
    pub(crate) fn take(&self) -> [usize; 3] {
        [&self.full, &self.reconciled, &self.copied].map(|count| count.swap(0, Ordering::Relaxed))
    }
}

/// Count statements issued, including updates whose WHERE matches no rows.
#[derive(Debug, Default)]
pub(crate) struct UsageStatementCounts {
    pub(super) updates: AtomicUsize,
    pub(super) inserts: AtomicUsize,
}

impl UsageStatementCounts {
    /// Return (mutable updates, inserts) since the previous observation.
    pub(crate) fn take(&self) -> (usize, usize) {
        (
            self.updates.swap(0, Ordering::Relaxed),
            self.inserts.swap(0, Ordering::Relaxed),
        )
    }
}

pub(crate) fn usage_turn(
    seq: usize,
    status: crate::agent::UsageTurnStatus,
    rewrite_kind: crate::agent::ContextRewriteKind,
) -> crate::agent::UsageTurn {
    crate::agent::UsageTurn {
        seq,
        lane_kind: crate::agent::ExecutionLaneKind::Parent,
        lane_id: "parent-42".to_string(),
        lane_seq: seq,
        parent_tool_call_id: Some(format!("call-{seq}")),
        launch_group_id: Some("group-1".to_string()),
        status,
        finish_reason: Some(crate::provider::FinishReason::Stop),
        reasoning_chars: seq * 100,
        provider_attempts: vec![crate::agent::ProviderAttemptReport {
            attempt: 1,
            outcome: crate::agent::ProviderAttemptOutcome::Completed,
            latency_ms: 250,
            assistant_chars: 80,
            reasoning_chars: 20,
            finish_reason: Some(crate::provider::FinishReason::Stop),
            error_class: None,
            backoff_ms: None,
            prompt_tokens: Some(1_000),
            completion_tokens: Some(200),
            cache_read_input_tokens: Some(800),
            cache_creation_input_tokens: Some(0),
            cache_measured_input_tokens: Some(1_000),
        }],
        // Real values so the roundtrip proves per-turn attribution survives
        // the DELETE+INSERT snapshot rewrite.
        provider_id: Some("anthropic".to_string()),
        model: Some(format!("model-{seq}")),
        effective_reasoning: Some(crate::provider::ReasoningSelection::BudgetTokens(
            8_192 + seq as u32,
        )),
        prompt_tokens: (status != crate::agent::UsageTurnStatus::Missing).then_some(1_000),
        completion_tokens: (status != crate::agent::UsageTurnStatus::Missing).then_some(200),
        cache_read_input_tokens: Some(400),
        cache_creation_input_tokens: Some(50),
        cache_measured_input_tokens: Some(1_000),
        turn_cost_micros: Some(123),
        no_cache_cost_micros: Some(456),
        estimated_prompt_tokens: Some(1_100),
        estimate_source: Some(crate::provider::TokenCounterKind::Heuristic),
        estimate_confidence: Some(crate::provider::EstimateConfidence::Low),
        tool_schema_tokens: Some(75),
        tool_schema_hash: Some(format!("schema{seq:0>10}")),
        tool_schema_names: vec!["read".to_string(), "bash".to_string()],
        request_body_bytes: Some(4_096 + seq),
        request_body_hash: Some(format!("request{seq:0>9}")),
        cache_mechanism: Some("prompt_cache_key".to_string()),
        cache_route_fingerprint: Some("route1234567890".to_string()),
        expected_cacheable_percent: Some(81),
        actual_cache_read_percent: Some(40),
        local_reusable_prefix_tokens: Some(850),
        local_reusable_prefix_percent: Some(77),
        cacheable_prefix_tokens: Some(900),
        volatile_tail_tokens: Some(200),
        context_window_tokens: Some(128_000),
        rewrite_kind,
        rewrite_saved_tokens: Some(8_500),
        episode_seq: None,
        // Distinct per-turn timestamps so the roundtrip proves they are not
        // collapsed to a shared flush time.
        created_at_ms: 1_700_000_000_000 + seq as i64 * 1_000,
        latency_ms: Some(3_000 + seq as u64),
        ttft_ms: Some(500 + seq as u64),
        prefix_hash: Some(format!("prefix{seq:0>10}")),
        inspection_executed: seq,
        inspection_reused: seq + 1,
        inspection_rejected: seq + 2,
        inspection_returned_chars: 1_000 + seq,
        inspection_avoided_chars: 2_000 + seq,
        delegated_parent_overlap: seq % 2,
        inspection_batch: Some(crate::agent::InspectionBatchDiagnostics {
            emitted_calls: 1,
            planned_widths: vec![1],
            actual_widths: vec![1],
            classification: crate::agent::InspectionBatchClass::Dependent,
            dependency_reason: Some("previous search identified the target".to_string()),
            singleton_streak: seq,
            advisory_emitted: seq == 3,
        }),
    }
}
