//! Shell resolution for command execution.

use std::borrow::Cow;
use std::path::Path;

/// The shell used when `$SHELL` is unset — and by every test.
#[cfg(unix)]
fn posix_shell() -> String {
    "/bin/sh".to_string()
}

/// Commands are written for a POSIX shell. On Windows that is the Bash that
/// comes with Git, which bonsai needs anyway.
#[cfg(windows)]
fn posix_shell() -> String {
    static BASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BASH.get_or_init(|| {
        let folder = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let on_path: Vec<_> = std::env::split_paths(&path).collect();
        let installed = [
            folder("ProgramFiles"),
            folder("ProgramW6432"),
            folder("LOCALAPPDATA").map(|local| local.join("Programs")),
        ];
        let installed: Vec<_> = installed
            .into_iter()
            .flatten()
            .map(|programs| programs.join("Git"))
            .collect();
        // A missing file is still named in full. A bare `bash` could start the
        // one in System32, which runs in a Linux virtual machine.
        git_bash(&on_path, &installed)
            .unwrap_or_else(|| r"C:\Program Files\Git\bin\bash.exe".into())
            .to_string_lossy()
            .into_owned()
    })
    .clone()
}

/// Find Git's Bash next to a `git.exe` on `PATH`, else in the usual folders.
#[cfg(any(windows, test))]
fn git_bash(
    on_path: &[std::path::PathBuf],
    installed: &[std::path::PathBuf],
) -> Option<std::path::PathBuf> {
    let beside_git = on_path
        .iter()
        .filter(|folder| folder.is_absolute() && folder.join("git.exe").is_file())
        // Git\cmd and Git\bin, or Git\mingw64\bin.
        .flat_map(|folder| folder.ancestors().skip(1).take(2));
    beside_git
        .chain(installed.iter().map(std::path::PathBuf::as_path))
        .map(|git| git.join("bin").join("bash.exe"))
        .find(|bash| bash.is_file())
}

/// The shell named by `$SHELL`, or `None` when the variable is unset.
///
/// Split out of [`user_shell`] so the resolver production actually runs is still
/// reachable from a test: `user_shell` itself is pinned under `cfg(test)`.
fn configured_shell() -> Option<String> {
    std::env::var("SHELL").ok()
}

/// The shell that runs user commands: the `bash` tool, background tasks, and
/// eval graders.
///
/// Production hands commands to the operator's own interactive shell, so
/// aliases, functions, and shell-specific syntax behave exactly as they do in
/// their terminal.
#[cfg(not(test))]
pub(crate) fn user_shell() -> String {
    // Git Bash sets SHELL to a path that only exists inside Git Bash.
    configured_shell()
        .filter(|shell| cfg!(unix) || Path::new(shell).is_file())
        .unwrap_or_else(posix_shell)
}

/// The shell every test runs commands in: [`posix_shell`], never the
/// developer's own.
///
/// Test commands are POSIX — `i=0`, `$$`, `$!`, `for i in $(seq 1 5000)` — so on
/// a machine whose `$SHELL` is fish six tests failed for reasons unrelated to
/// the code under test (`background::tests::*` and `tool::bash::tests::*`). A
/// green suite then means the code is green rather than that the developer's
/// shell happened to accept the syntax.
#[cfg(test)]
pub(crate) fn user_shell() -> String {
    posix_shell()
}

/// Model-issued shell commands default to Bash. The operator can opt into
/// their own shell with BONSAI_TOOL_SHELL=user.
pub(crate) fn model_shell() -> String {
    #[cfg(not(test))]
    if std::env::var("BONSAI_TOOL_SHELL").as_deref() == Ok("user") {
        return user_shell();
    }

    const BASH: &str = "/bin/bash";
    if Path::new(BASH).is_file() {
        BASH.to_string()
    } else {
        posix_shell()
    }
}

/// Short interpreter name suitable for the model environment and diagnostics.
pub(crate) fn shell_name(shell: &str) -> &str {
    shell
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
        .unwrap_or("custom")
}

/// Compare tool names without changing the displayed or executed command.
/// Only a Windows .exe suffix opts into case-insensitive comparison.
pub(crate) fn executable_name(path: &str) -> Cow<'_, str> {
    let name = shell_name(path);
    match name.rsplit_once('.') {
        Some((stem, suffix)) if suffix.eq_ignore_ascii_case("exe") => {
            Cow::Owned(stem.to_ascii_lowercase())
        }
        _ => Cow::Borrowed(name),
    }
}

/// Configure the spawned shell without changing the displayed or authorized
/// command. A fallback sh may lack pipefail, depending on its implementation.
pub(crate) fn model_shell_script<'a>(shell: &str, command: &'a str) -> Cow<'a, str> {
    match executable_name(shell).as_ref() {
        "bash" | "zsh" | "ksh" => Cow::Owned(format!("set -o pipefail\n{command}")),
        "sh" => Cow::Owned(format!(
            "if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi\n{command}"
        )),
        _ => Cow::Borrowed(command),
    }
}

/// Look for diagnostics emitted by the shell itself, even if a later command
/// made the enclosing script exit successfully.
pub(crate) fn shell_error_line<'a>(shell: &str, stderr: &'a str) -> Option<&'a str> {
    let name = shell_name(shell);
    stderr.lines().map(str::trim).find(|line| {
        line.strip_prefix(shell)
            .or_else(|| line.strip_prefix(name))
            // Git's Bash calls itself by the path it has inside.
            .or_else(|| line.strip_prefix("/usr/bin/bash").filter(|_| cfg!(windows)))
            .and_then(|message| message.strip_prefix(':'))
            .is_some_and(|message| {
                [
                    "not found",
                    "No such file",
                    "no matches found",
                    "bad pattern",
                    "syntax error",
                ]
                .iter()
                .any(|diagnostic| message.contains(diagnostic))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_shell_names_choose_the_same_pipeline_policy_in_any_case() {
        let pipeline = "cat missing.txt | wc -l";
        for shell in [
            r"C:\Program Files\Git\bin\BASH.EXE",
            "Bash.Exe",
            "zsh.exe",
            "KSH.exe",
        ] {
            assert_eq!(
                model_shell_script(shell, pipeline),
                model_shell_script("/bin/bash", pipeline),
                "{shell}"
            );
        }
        assert_eq!(
            model_shell_script(r"C:\bin\Sh.Exe", pipeline),
            model_shell_script("/bin/sh", pipeline)
        );
        for custom in [
            "pwsh.exe",
            "custom-bash.EXE",
            "bash.exe.cmd",
            "BASH",
            "cmd.exe",
        ] {
            assert_eq!(model_shell_script(custom, pipeline), pipeline);
        }
    }

    #[test]
    fn git_bash_is_found_beside_git_and_never_in_a_relative_folder() {
        let home = tempfile::tempdir().unwrap();
        let file = |path: &str| {
            let path = home.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            path
        };
        let folder = |path: &str| home.path().join(path);
        file("System32/bash.exe");
        file("Git/cmd/git.exe");
        file("Git/mingw64/bin/git.exe");
        let bash = file("Git/bin/bash.exe");
        let other = file("Other/bin/bash.exe");
        for git in ["Git/cmd", "Git/mingw64/bin"] {
            assert_eq!(
                git_bash(&[folder("System32"), folder(git)], &[folder("Other")]),
                Some(bash.clone())
            );
        }
        assert_eq!(
            git_bash(&[folder("System32")], &[folder("Missing"), folder("Other")]),
            Some(other)
        );
        assert_eq!(git_bash(&["Git/cmd".into(), folder("System32")], &[]), None);
    }

    #[test]
    fn user_shell_ignores_the_developers_shell_under_test() {
        crate::util::test_env::with_var("SHELL", Some("/bin/fish"), || {
            assert_eq!(user_shell(), posix_shell());
        });
    }

    #[test]
    fn configured_shell_reads_the_shell_variable() {
        crate::util::test_env::with_var("SHELL", Some("/bin/fish"), || {
            assert_eq!(configured_shell().as_deref(), Some("/bin/fish"));
        });
        crate::util::test_env::with_var("SHELL", None::<&str>, || {
            assert_eq!(configured_shell(), None);
        });
    }
}
