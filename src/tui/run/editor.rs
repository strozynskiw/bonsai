//! An operator-selected editor for a single unsent composer draft.
use std::env;
use std::ffi::OsString;
#[cfg(any(unix, test))]
use std::fs;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::process::Command;

use super::{AppState, TerminalSession, push_transient_notice};

const MAX_BYTES: usize = 4 * 1024 * 1024;
static EDITOR: OnceLock<OperatorEditor> = OnceLock::new();

struct OperatorEditor {
    command: String,
    path: OsString,
    directory: PathBuf,
    environment: Vec<(&'static str, OsString)>,
}

/// Pin both the command and its environment before loading a project's .env.
/// The editor gets terminal and desktop settings, never provider credentials.
pub(crate) fn pin_operator_editor() {
    let Some(command) = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.trim().is_empty())
    else {
        return;
    };
    let environment = [
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "COLORTERM",
        "TERM_PROGRAM",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "SystemRoot",
        "APPDATA",
        "LOCALAPPDATA",
    ]
    .into_iter()
    .filter_map(|key| env::var_os(key).map(|value| (key, value)))
    .collect();
    let _ = EDITOR.set(OperatorEditor {
        command,
        path: env::var_os("PATH").unwrap_or_default(),
        directory: env::temp_dir(),
        environment,
    });
}

// Split quoted executable paths and arguments. No shell, expansions or
// evaluation. The draft path always goes in a separate final argument.
fn arguments(command: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut word = None;
    let mut quote = None;
    for ch in command.chars() {
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            word.get_or_insert_with(String::new);
        } else if quote.is_none() && ch.is_whitespace() {
            args.extend(word.take());
        } else {
            word.get_or_insert_with(String::new).push(ch);
        }
    }
    ensure!(quote.is_none(), "Unclosed quote in the editor command.");
    args.extend(word);
    ensure!(
        args.first().is_some_and(|s| !s.is_empty()),
        "Missing editor name."
    );
    Ok(args)
}

impl OperatorEditor {
    fn command(&self, project: &Path) -> Result<Command> {
        let args = arguments(&self.command)?;
        let program = Path::new(&args[0]);
        // Keep relative PATH entries and project-local programs out of the
        // lookup, even when the editor starts another executable by name.
        let dirs: Vec<_> = env::split_paths(&self.path)
            .filter(|dir| dir.is_absolute())
            .filter_map(|dir| dir.canonicalize().ok())
            .filter(|dir| !dir.starts_with(project))
            .collect();
        let executable = if program.is_absolute() {
            program.to_owned()
        } else {
            ensure!(
                program.file_name() == Some(program.as_os_str()),
                "Use an absolute editor path or a program name."
            );
            dirs.iter()
                .map(|dir| dir.join(program))
                .find(|file| file.is_file())
                .context("Editor not found in PATH.")?
        };
        ensure!(
            !executable
                .canonicalize()
                .context("Editor not found.")?
                .starts_with(project),
            "Choose an editor outside the project."
        );
        let mut command = Command::new(executable);
        command
            .args(&args[1..])
            .env_clear()
            .envs(self.environment.iter().map(|(key, value)| (*key, value)))
            .env("PATH", env::join_paths(dirs)?)
            .kill_on_drop(true);
        Ok(command)
    }
}

struct Draft {
    folder: tempfile::TempDir,
    file: PathBuf,
    command: Command,
}

impl Draft {
    fn prepare(app: &AppState) -> Result<Self> {
        ensure!(
            !app.task_state.is_busy(),
            "Wait for the current task to finish."
        );
        let editor = EDITOR
            .get()
            .context("Set VISUAL or EDITOR before starting Bonsai.")?;
        let project = app.workspace.project_root.canonicalize()?;
        let mut command = editor.command(&project)?;
        let directory = editor.directory.canonicalize()?;
        ensure!(
            !directory.starts_with(&project),
            "Choose a temporary folder outside the project."
        );
        let draft = app.composer.external_draft()?;
        let (folder, file) = private_file(&directory, &draft)?;
        command
            .current_dir(folder.path())
            .env("TMPDIR", folder.path())
            .arg(&file);
        Ok(Self {
            folder,
            file,
            command,
        })
    }

    async fn run(mut self, stopping: &AtomicBool) -> Result<String> {
        #[cfg(unix)]
        let cooked = nix::sys::termios::tcgetattr(std::io::stdin())?;
        let result = wait_for_editor(&mut self.command, stopping).await;
        // An editor can crash with raw mode still active. Restore the cooked
        // settings before Crossterm snapshots them again for the next exit.
        #[cfg(unix)]
        nix::sys::termios::tcsetattr(
            std::io::stdin(),
            nix::sys::termios::SetArg::TCSAFLUSH,
            &cooked,
        )?;
        result?;
        let saved = read_saved(&self.file)?;
        self.folder
            .close()
            .context("Could not remove the editor's temporary folder.")?;
        Ok(saved)
    }
}

fn private_file(directory: &Path, draft: &str) -> Result<(tempfile::TempDir, PathBuf)> {
    ensure!(draft.len() <= MAX_BYTES, "The draft exceeds 4 MiB.");
    let mut builder = tempfile::Builder::new();
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        builder.permissions(fs::Permissions::from_mode(0o700));
        options.mode(0o600);
    }
    let folder = builder.prefix("bonsai-draft-").tempdir_in(directory)?;
    let file = folder.path().join("draft.md");
    options
        .write(true)
        .create_new(true)
        .open(&file)?
        .write_all(draft.as_bytes())?;
    Ok((folder, file))
}

// Atomic saves replace the original inode, so reopen by name. Never follow
// an editor-created symlink or block on a pipe in place of the draft.
fn read_saved(file: &Path) -> Result<String> {
    ensure!(
        file.symlink_metadata()?.is_file(),
        "The draft must be a regular file."
    );
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.read(true).open(file)?;
    ensure!(
        file.metadata()?.is_file(),
        "The draft must be a regular file."
    );
    let mut text = String::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .context("Could not read the draft as UTF-8.")?;
    ensure!(text.len() <= MAX_BYTES, "The saved draft exceeds 4 MiB.");
    Ok(text)
}

async fn wait_for_editor(command: &mut Command, stopping: &AtomicBool) -> Result<()> {
    let mut child = command.spawn().context("Could not start the editor.")?;
    let status = tokio::select! {
        status = child.wait() => status?,
        () = async {
            while !stopping.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => {
            child.kill().await?;
            bail!("Bonsai is shutting down.");
        }
    };
    ensure!(status.success(), "Editor failed ({status}).");
    Ok(())
}

pub(super) async fn edit_draft(
    terminal: &mut TerminalSession,
    app: &mut AppState,
    stopping: &AtomicBool,
) -> Result<()> {
    let result = match Draft::prepare(app) {
        Ok(draft) => {
            // In cooked mode Ctrl+C reaches the whole foreground process group.
            // Let the editor handle it without terminating Bonsai.
            #[cfg(unix)]
            let _interrupt =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
            terminal.restore()?;
            let saved = draft.run(stopping).await;
            *terminal = TerminalSession::enter(app.modes.screen_reader_mode)?;
            saved.and_then(|text| app.composer.apply_external_draft(&text))
        }
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        push_transient_notice(app, &format!("Draft unchanged. {error:#}"));
    } else {
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_arguments_are_literal_and_allow_quoted_paths() {
        assert_eq!(
            arguments(r#"'/path with spaces/editor' --wait "; $(touch x)" '$HOME'"#).unwrap(),
            [
                "/path with spaces/editor",
                "--wait",
                "; $(touch x)",
                "$HOME"
            ]
        );
        for invalid in ["", "  ", "'' --flag", "vim 'incomplete"] {
            assert!(arguments(invalid).is_err());
        }
    }

    #[test]
    fn editor_cannot_resolve_to_a_project_executable() -> Result<()> {
        let root = tempfile::tempdir()?;
        let project = root.path().canonicalize()?;
        let local = project.join("editor");
        fs::write(&local, "")?;
        for command in [
            "editor".to_string(),
            "./editor".into(),
            format!("'{}'", local.display()),
        ] {
            let editor = OperatorEditor {
                command,
                directory: project.clone(),
                path: env::join_paths([Path::new("."), &project])?,
                environment: Vec::new(),
            };
            assert!(editor.command(&project).is_err());
        }
        Ok(())
    }

    #[test]
    fn editor_private_file_handles_atomic_saves_and_rejects_bad_replacements() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (folder, file) = private_file(root.path(), "original")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                folder.path().metadata()?.permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(read_saved(&file)?, "original");
        let next = folder.path().join("save");
        fs::write(&next, "edited\n🌲")?;
        fs::rename(&next, &file)?;
        assert_eq!(read_saved(&file)?, "edited\n🌲");
        fs::write(&file, [0xff])?;
        assert!(read_saved(&file).is_err());
        fs::write(&file, vec![b'x'; MAX_BYTES + 1])?;
        assert!(read_saved(&file).is_err());
        fs::remove_file(&file)?;
        assert!(read_saved(&file).is_err());
        #[cfg(unix)]
        {
            fs::write(&next, "never follow this link")?;
            std::os::unix::fs::symlink(&next, &file)?;
            assert!(read_saved(&file).is_err());
        }
        drop(folder);
        assert!(!file.parent().unwrap().exists());
        Ok(())
    }
}
