//! Tells a stuck test from one on a busy computer, and says where it stopped.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

/// How often the guard looks. Only this much counts per look, so time in which
/// the test's thread could not run, for example because the system was slow to
/// start a process, is not held against it.
const TICK: Duration = Duration::from_millis(250);
/// Even a test that keeps moving has to end.
const LONGEST: Duration = Duration::from_secs(300);

/// The latest stage of each task. Stages name tools, never their arguments.
#[derive(Debug, Default)]
pub(crate) struct Progress(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    steps: usize,
    stages: BTreeMap<String, (String, Instant)>,
}

impl Progress {
    /// `task` moved on to `stage`.
    pub(crate) fn reached(&self, task: &str, stage: impl Into<String>) {
        let mut state = self.0.lock().unwrap();
        state.steps += 1;
        let entry = (stage.into(), Instant::now());
        state.stages.insert(task.to_owned(), entry);
    }

    /// Finish `work`, or say where it stopped once no task has moved for
    /// `patience`.
    pub(crate) async fn guard<T>(
        &self,
        what: &str,
        patience: Duration,
        work: impl Future<Output = T>,
    ) -> Result<T, String> {
        tokio::pin!(work);
        let start = Instant::now();
        let mut looks = 0;
        let mut quiet = Duration::ZERO;
        let mut seen = self.0.lock().unwrap().steps;
        loop {
            tokio::select! {
                biased;
                result = &mut work => return Ok(result),
                () = tokio::time::sleep(TICK) => {}
            }
            looks += 1;
            quiet += TICK;
            let steps = self.0.lock().unwrap().steps;
            if steps != seen {
                seen = steps;
                quiet = Duration::ZERO;
            }
            if quiet >= patience || start.elapsed() >= LONGEST {
                let lost = start.elapsed().saturating_sub(TICK * looks);
                return Err(format!(
                    "{what} must finish. No step for {quiet:.0?} of {:.0?}, with {lost:.0?} \
                     in which this thread could not run. {} {}",
                    start.elapsed(),
                    host(),
                    self.stages(),
                ));
            }
        }
    }

    fn stages(&self) -> String {
        let state = self.0.lock().unwrap();
        if state.stages.is_empty() {
            return "No task has started.".to_owned();
        }
        let stages = state
            .stages
            .iter()
            .map(|(task, (stage, at))| format!("{task}: {stage}, {:.0?} ago", at.elapsed()));
        format!("Last steps: {}.", stages.collect::<Vec<_>>().join("; "))
    }
}

/// How fast the computer does at this moment what these tests do most.
fn host() -> String {
    let start = std::time::Instant::now();
    let started = std::process::Command::new("git").arg("--version").output();
    let process = start.elapsed();
    let start = std::time::Instant::now();
    let stored = tempfile::tempfile().and_then(|mut file| {
        std::io::Write::write_all(&mut file, b"probe")?;
        file.sync_all()
    });
    let file = start.elapsed();
    if started.is_err() || stored.is_err() {
        return "This computer could not start git or store a file.".to_owned();
    }
    format!("Starting git took {process:.1?} and storing a small file {file:.1?}.")
}

#[tokio::test(start_paused = true)]
async fn a_moving_test_outlives_the_guard_and_a_stuck_one_says_where_it_stopped() {
    let patience = Duration::from_secs(60);
    let progress = Progress::default();
    let moving = async {
        for step in 0..5 {
            progress.reached("a", format!("runs step {step}"));
            tokio::time::sleep(Duration::from_secs(40)).await;
        }
    };
    let start = Instant::now();
    progress.guard("the batch", patience, moving).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(200));

    progress.reached("b", "waits for 'ready'");
    let start = Instant::now();
    let stuck = progress
        .guard("the batch", patience, std::future::pending::<()>())
        .await
        .unwrap_err();
    assert_eq!(start.elapsed(), patience);
    assert!(stuck.starts_with("the batch must finish. No step for 60s of 60s"));
    assert!(stuck.contains("a: runs step 4, 100s ago; b: waits for 'ready', 60s ago."));

    // Steps alone do not keep a test alive for ever.
    let endless = async {
        loop {
            progress.reached("a", "asks the model");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let start = Instant::now();
    let endless = progress.guard("the batch", patience, endless).await;
    assert!(endless.is_err() && start.elapsed() == LONGEST);
}
