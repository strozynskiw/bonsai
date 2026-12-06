//! Secret-free stage timings for startup profiling (`BONSAI_LOG=info`).
use std::sync::OnceLock;
use std::time::Instant;

static PROCESS_STARTED: OnceLock<Instant> = OnceLock::new();

pub(crate) fn process_started() {
    PROCESS_STARTED.get_or_init(Instant::now);
}

#[derive(Debug)]
pub(crate) struct StartupTimer {
    surface: &'static str,
    started: Instant,
    previous: Instant,
}

impl StartupTimer {
    pub(crate) fn new(surface: &'static str) -> Self {
        let started = Instant::now();
        Self {
            surface,
            started,
            previous: started,
        }
    }

    pub(crate) fn record(&mut self, stage: &'static str) {
        let now = Instant::now();
        tracing::info!(
            target: "bonsai::startup",
            surface = self.surface,
            stage,
            stage_ms = now.duration_since(self.previous).as_secs_f64() * 1_000.0,
            total_ms = now.duration_since(self.started).as_secs_f64() * 1_000.0,
            process_ms = now.duration_since(*PROCESS_STARTED.get().unwrap_or(&self.started)).as_secs_f64() * 1_000.0,
            "startup timing"
        );
        self.previous = now;
    }
}
