mod acp;
mod agent;
mod approval_review;
mod background;
mod background_wake;
mod bootstrap;
mod cli;
mod commands;
mod completion_report;
mod completions;
mod config;
mod context;
mod context_size;
mod context_view;
mod copy;
mod db_enum;
mod diff;
mod doctor;
mod episode;
mod eval;
mod extension;
mod finish;
mod forge;
mod goal;
mod headless;
mod hooks;
mod image_input;
mod interaction;
mod judge;
mod logging;
mod lsp;
#[cfg(target_os = "macos")]
mod macos_sigbus;
mod mcp;
mod memory;
mod mention;
mod model_catalog;
mod model_resolution;
mod model_role;
mod onboarding;
mod output;
mod packages;
mod pdf;
mod peer;
mod permissions;
mod persistence;
mod plan;
mod process_group;
mod protocol;
mod provider;
mod recheck;
mod recovery;
mod redact;
mod release;
mod resource;
mod review;
mod run_budget;
mod runtime;
mod sandbox;
mod self_review;
mod server;
mod session;
mod session_activity;
mod session_export;
mod startup;
mod storage;
mod subagent;
mod symbol;
mod task_intent;
mod terminal;
mod timing;
mod todo;
mod tool;
mod tui;
mod update;
mod util;
mod verification;
mod verification_scheduler;
mod whats_new;
mod work_mode;
mod workspace_trust;
mod yolo;

use crate::cli::CliMode;
use std::future::Future;
use std::time::{Duration, Instant};

const TOKIO_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
/// Stack for tokio worker threads, matching the main thread's 8 MiB. A turn
/// polled on a worker (`bonsai serve`, `bonsai acp`) nests the agent's async
/// state machines deeply; unoptimized builds keep each one's locals on the
/// stack and outgrew tokio's 2 MiB default.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() -> anyhow::Result<()> {
    // Before anything reads the environment or starts a thread.
    #[cfg(target_os = "linux")]
    if let Some(code) = sandbox::landlock::run_helper() {
        std::process::exit(code);
    }
    if let Some(code) = pdf::run_helper() {
        std::process::exit(code);
    }
    #[cfg(target_os = "macos")]
    macos_sigbus::guard_executable_faults()?;
    startup::process_started();
    let args: Vec<String> = std::env::args().collect();
    acp::external::pin_operator_paths();
    tui::run::editor::pin_operator_editor();
    // The local trust prompt must use the operator’s home, never a project override.
    // A long-lived desktop shell must not inherit the first folder's
    // .env (including its Bonsai home and provider URLs) for every window.
    if args
        .get(1)
        .is_none_or(|arg| !matches!(arg.as_str(), "ui" | "review" | "trust"))
        && dotenv_enabled(std::env::var("BONSAI_DOTENV").ok().as_deref())
        && let Ok(root) = std::env::current_dir()
        && let Ok(file) = root.join(".env").symlink_metadata()
        && file.is_file()
        && let Ok(paths) = storage::BonsaiPaths::discover()
        && trusted_dotenv(paths.db_path(), &root)
    {
        // Never climb to an unrelated parent's configuration.
        let _ = dotenvy::from_path(root.join(".env"));
    }
    let cli_mode = match cli::parse_cli_args(&args) {
        Ok(mode) => mode,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };

    match cli_mode {
        CliMode::ExternalReview(args) => block_on_with_shutdown(acp::external::run_cli(args))?,
        CliMode::ReviewPullRequest(review) => {
            logging::init_headless_tracing();
            if let Err(error) = block_on_with_shutdown(review.run())? {
                eprintln!("bonsai: {error:#}");
                std::process::exit(error.exit_code());
            }
            Ok(())
        }
        CliMode::CommandHelp(page) => write_stdout(&format!("{page}\n")),
        CliMode::Acp => {
            logging::init_headless_tracing();
            block_on_with_shutdown(acp::run())?
        }
        CliMode::Serve { command } => {
            logging::init_headless_tracing();
            block_on_with_shutdown(server::run(command))?
        }
        CliMode::Run {
            prompt,
            resume,
            isolation,
            accessibility,
            add_dirs,
        } => {
            logging::init_tui_tracing();
            match block_on_with_shutdown(recovery::run_tui(
                resume,
                isolation,
                accessibility,
                None,
                prompt,
                add_dirs.clone(),
            ))?? {
                Some(session) => tui::reopen::reopen(session, accessibility, &add_dirs),
                None => Ok(()),
            }
        }
        CliMode::WorkIssue {
            issue,
            isolation,
            accessibility,
            add_dirs,
        } => {
            logging::init_tui_tracing();
            match block_on_with_shutdown(recovery::run_tui(
                None,
                isolation,
                accessibility,
                Some(issue),
                None,
                add_dirs.clone(),
            ))?? {
                Some(session) => tui::reopen::reopen(session, accessibility, &add_dirs),
                None => Ok(()),
            }
        }
        CliMode::Print { config } => {
            logging::init_headless_tracing();
            match block_on_with_shutdown(headless::run(config))? {
                Ok(outcome) => {
                    let code = outcome.exit_code();
                    if code != 0 {
                        std::process::exit(code);
                    }
                    Ok(())
                }
                Err(err) => {
                    std::process::exit(err.exit_code());
                }
            }
        }
        CliMode::Eval { config } => {
            logging::init_tracing();
            match block_on_with_shutdown(eval::run(config))? {
                Ok(outcome) if outcome.should_fail_process() => std::process::exit(1),
                Ok(_) => {}
                Err(err) => {
                    eprintln!("{err:#}");
                    std::process::exit(1);
                }
            }
            Ok(())
        }
        CliMode::EvalAdapter { command } => {
            logging::init_tracing();
            match block_on_with_shutdown(eval::execute_adapter(command))? {
                Ok(outcome) if outcome.should_fail_process() => std::process::exit(1),
                Ok(_) => Ok(()),
                Err(err) => {
                    eprintln!("{err:#}");
                    std::process::exit(1);
                }
            }
        }
        CliMode::ModelCatalogCheck { path } => {
            logging::init_tracing();
            let catalog = model_catalog::load_models_dev_cache(&path)?;
            println!("Models.dev catalog ok: {} models", catalog.len());
            Ok(())
        }
        CliMode::ModelCatalogRefresh => {
            logging::init_headless_tracing();
            let report = block_on_with_shutdown(commands::providers::refresh_standalone())??;
            println!("{report}");
            Ok(())
        }
        CliMode::Bug {
            description,
            include_log,
        } => {
            logging::init_tracing();
            match block_on_with_shutdown(commands::bug::run_standalone(&description, include_log))?
            {
                Ok(message) => {
                    println!("{message}");
                    Ok(())
                }
                Err(err) => {
                    eprintln!("{err:#}");
                    std::process::exit(1);
                }
            }
        }
        CliMode::Doctor { request } => {
            logging::init_headless_tracing();
            let project_root = std::env::current_dir()?;
            if request.garbage_collect {
                let result = block_on_with_shutdown(storage::collect_garbage(&project_root))??;
                let output = match request.format {
                    doctor::DoctorOutputFormat::Json => serde_json::to_string_pretty(&result)?,
                    doctor::DoctorOutputFormat::Text => format!(
                        "Removed {} stale session locks, {} migration backups, {} invalid session backups, and {} tool outputs. Empty legacy database removed: {}.",
                        result.session_locks,
                        result.migration_backups,
                        result.invalid_session_backups,
                        result.tool_outputs,
                        result.empty_legacy_database,
                    ),
                };
                println!("{output}");
                return Ok(());
            }
            let report =
                block_on_with_shutdown(doctor::collect_standalone(&project_root, request.network))?;
            write_stdout(&format!("{}\n", report.render(request.format)?))?;
            if report.has_failures() {
                std::process::exit(1);
            }
            Ok(())
        }
        CliMode::Recovery { command } => {
            logging::init_tracing();
            match block_on_with_shutdown(recovery::execute(command))? {
                Ok(()) => Ok(()),
                Err(err) => {
                    eprintln!("{err:#}");
                    std::process::exit(1);
                }
            }
        }
        CliMode::Export { command } => {
            logging::init_headless_tracing();
            match block_on_with_shutdown(session_export::run_cli(command))? {
                Ok(written) => {
                    match written {
                        session_export::CliOutput::Stdout(text) => write_stdout(&text)?,
                        session_export::CliOutput::File(path) => {
                            println!("Exported session to {}", path.display());
                        }
                    }
                    Ok(())
                }
                Err(err) => {
                    eprintln!("{err:#}");
                    std::process::exit(1);
                }
            }
        }
        CliMode::Recheck(command) => {
            logging::init_headless_tracing();
            if let Err(error) = block_on_with_shutdown(command.run())? {
                eprintln!("bonsai: {error:#}");
                std::process::exit(1);
            }
            Ok(())
        }
        CliMode::Trust => block_on_with_shutdown(cli::trust::run())?,
        CliMode::Sessions { command } => {
            logging::init_headless_tracing();
            let project = std::env::current_dir()?;
            match block_on_with_shutdown(command.run(&project))? {
                Ok(text) => write_stdout(&text),
                Err(err) => {
                    eprintln!("{err:#}");
                    std::process::exit(1);
                }
            }
        }
        CliMode::Completions { shell } => write_stdout(&completions::render(shell)),
        CliMode::Update { check_only } => {
            logging::init_headless_tracing();
            let paths = storage::BonsaiPaths::discover()?;
            let project_root = std::env::current_dir()?;
            // Project config stays inert here: update policy is a user-machine
            // concern and `bonsai update` may run in an untrusted checkout.
            let config = config::load_without_project_config(&project_root, paths.home_dir());
            let outcome = block_on_with_shutdown(update::run_forced_update(
                paths.home_dir(),
                &config.update,
                check_only,
            ))?;
            report_update_outcome(&outcome);
            Ok(())
        }
        CliMode::Help => write_stdout(&format!("{}\n", cli::help::help_text())),
        CliMode::Version => {
            println!("bonsai {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    }
}

/// Print a whole result. A closed pipe (`| head`) is the reader's choice, not
/// an error.
fn write_stdout(text: &str) -> anyhow::Result<()> {
    write_stdout_bytes(text.as_bytes())
}

/// Git diffs may include bytes that are not UTF-8.
fn write_stdout_bytes(bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => Err(err.into()),
        _ => Ok(()),
    }
}

/// One plain line per outcome; failures exit non-zero so scripts can tell.
fn report_update_outcome(outcome: &update::UpdateOutcome) {
    use update::{NotifyReason, UpdateOutcome};
    match outcome {
        UpdateOutcome::Staged { version } => {
            println!("updated to v{version} — restart bonsai to apply");
        }
        UpdateOutcome::AlreadyStaged { version } => {
            println!("update v{version} is already staged — restart bonsai to apply");
        }
        UpdateOutcome::AlreadyCurrent => {
            println!("already up to date (v{})", env!("CARGO_PKG_VERSION"));
        }
        UpdateOutcome::AptManaged { .. } => {
            println!("{}", update::forced_outcome_message(outcome).0);
        }
        UpdateOutcome::DevBuild => {
            println!("development build — self-update is disabled");
        }
        // Forced runs bypass mode/interval, so these two are unreachable in
        // practice; keep the output self-explanatory if that ever changes.
        UpdateOutcome::Disabled => {
            println!("self-update is disabled by `[update] mode = \"off\"` in config.toml");
        }
        UpdateOutcome::TooSoon => {
            println!("update check skipped (checked recently)");
        }
        UpdateOutcome::Busy => {
            println!("another bonsai session is updating; try again shortly");
        }
        UpdateOutcome::NotifyOnly { version, reason } => {
            let mismatch = format!(
                "the installed binary does not match its signed manifest; reinstall via {}",
                update::INSTALLER
            );
            let hint = match reason {
                NotifyReason::Notify => "run `bonsai update` to install it",
                NotifyReason::Homebrew => "install it with `brew upgrade bonsai`",
                NotifyReason::NotWritable => {
                    "the install location is not writable; rerun the documented installer"
                }
                NotifyReason::SelfHashMismatch => &mismatch,
                NotifyReason::Pinned => "held back by `[update] pin` in config.toml",
            };
            println!("signed release v{version} is available — {hint}");
        }
        UpdateOutcome::CheckFailed => {
            eprintln!("update check failed: could not reach GitHub releases");
            std::process::exit(1);
        }
        UpdateOutcome::VerificationFailed => {
            eprintln!(
                "update verification failed: fetched release metadata did not match a valid signed manifest"
            );
            std::process::exit(1);
        }
    }
}

// Only pay for the read-only preflight when a local .env exists. Finish
// it before changing process environment or starting the application runtime.
fn trusted_dotenv(database: &std::path::Path, root: &std::path::Path) -> bool {
    database.is_file()
        && tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .is_ok_and(|runtime| {
                runtime
                    .block_on(storage::Storage::read_workspace_trust(database, root))
                    .unwrap_or(false)
            })
}

fn dotenv_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

fn block_on_with_shutdown<F>(future: F) -> anyhow::Result<F::Output>
where
    F: Future,
{
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK_BYTES)
        .build()?;
    let output = runtime.block_on(future);
    let started_at = Instant::now();
    runtime.shutdown_timeout(TOKIO_SHUTDOWN_TIMEOUT);
    let elapsed = started_at.elapsed();
    if elapsed >= TOKIO_SHUTDOWN_TIMEOUT.saturating_sub(Duration::from_millis(10)) {
        tracing::warn!(
            elapsed_ms = elapsed.as_millis() as u64,
            timeout_ms = TOKIO_SHUTDOWN_TIMEOUT.as_millis() as u64,
            "tokio runtime shutdown reached timeout"
        );
    } else {
        tracing::info!(
            elapsed_ms = elapsed.as_millis() as u64,
            timeout_ms = TOKIO_SHUTDOWN_TIMEOUT.as_millis() as u64,
            "tokio runtime shutdown completed"
        );
    }
    // The last line before `main` returns and libc runs process teardown. If the
    // shell prompt returns noticeably after this timestamp, the remaining delay
    // is OS-level (reaping child processes, atexit) and not our shutdown code —
    // which the earlier per-phase lines have already accounted for.
    tracing::info!("process exiting");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::dotenv_enabled;

    #[test]
    fn trust_command_dotenv_requires_a_grant_for_this_exact_folder() -> anyhow::Result<()> {
        use crate::workspace_trust::{WorkspaceTrust, WorkspaceTrustGate};
        let home = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let database = home.path().join("test.db");
        let root = project.path();
        let file = root.join(".env");
        std::fs::write(&file, "LOCAL_ONLY=true")?;
        assert!(!super::trusted_dotenv(&database, root));
        assert!(!database.exists());
        let set = |state| {
            super::block_on_with_shutdown(async {
                let storage = crate::storage::Storage::open_at(&database).await?;
                let id = storage.ensure_project(root).await?;
                WorkspaceTrustGate::load(storage.clone(), id)
                    .await?
                    .set_state(state)
                    .await?;
                storage.close().await;
                anyhow::Ok(())
            })?
        };
        set(WorkspaceTrust::Restricted)?;
        assert!(!super::trusted_dotenv(&database, root));
        set(WorkspaceTrust::Trusted)?;
        assert!(super::trusted_dotenv(&database, root));
        let other = root.join("child");
        std::fs::create_dir(&other)?;
        assert!(!super::trusted_dotenv(&database, &other));
        set(WorkspaceTrust::Restricted)?;
        assert!(!super::trusted_dotenv(&database, root));
        Ok(())
    }

    #[test]
    fn benchmark_can_disable_repository_dotenv_loading() {
        for value in ["0", "false", "off", "NO", " off "] {
            assert!(!dotenv_enabled(Some(value)), "{value}");
        }
        assert!(dotenv_enabled(None));
        assert!(dotenv_enabled(Some("on")));
    }
}
