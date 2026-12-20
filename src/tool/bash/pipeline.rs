//! A literal source followed by bounded stdin → stdout transformations.
//! Validate the entire pipeline before fetching anything. Neither the command
//! string nor the returned data is ever interpreted as shell input.
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::command::tokenize_shell;
use super::planning::trusted_executable;
use crate::sandbox::CommandSandbox;
use crate::tool::ToolExecutionContext;
use crate::tool::risk::{RiskTier, StreamArguments, segment_tier, stream_arguments};

const MAX_FILTERS: usize = 6;
const MAX_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Pipeline<'a> {
    pub source: &'a str,
    filters: Vec<Filter>,
}

#[derive(Debug, PartialEq, Eq)]
struct Filter {
    executable: PathBuf,
    words: Vec<String>,
}

// trusted_executable has already checked the canonical file's owner and mode.
// Ubuntu 26.04 links system coreutils into a separate directory. Only accept
// the exact applet requested by the filter grammar there.
fn system_filter_path(path: &Path, program: &str) -> bool {
    path.starts_with("/usr/bin")
        || path.starts_with("/bin")
        || (cfg!(target_os = "linux")
            && path.parent() == Some(Path::new("/usr/lib/cargo/bin/coreutils"))
            && path.file_name() == Some(program.as_ref()))
}

impl<'a> Pipeline<'a> {
    pub fn parse(command: &'a str) -> Option<Self> {
        if command.len() > 4096 || command.contains(['\n', '\r', '\0']) {
            return None;
        }
        let mut parts = command.split('|');
        let source = parts.next()?.trim_matches([' ', '\t']);
        if source.is_empty() || tokenize_shell(source).is_none() {
            return None;
        }
        let mut filters = Vec::new();
        for part in parts {
            // Each part must balance its own quotes. A quoted pipe, ||,
            // |&, empty stage or redirection is not a literal data pipeline.
            if filters.len() == MAX_FILTERS || crate::redact::first_secret(part).is_some() {
                return None;
            }
            let words = filter_words(part)?;
            let executable = trusted_executable(&words[0])?;
            if !system_filter_path(&executable, &words[0]) {
                return None;
            }
            filters.push(Filter { executable, words });
        }
        Some(Self { source, filters })
    }

    pub fn filtered(&self) -> bool {
        !self.filters.is_empty()
    }

    pub async fn apply(
        &self,
        text: String,
        sandbox: &CommandSandbox,
        context: Option<&ToolExecutionContext>,
        validate: &impl Fn() -> Result<()>,
    ) -> Result<String> {
        if !self.filtered() {
            return Ok(text);
        }
        ensure!(text.len() <= MAX_BYTES, "Pipeline input exceeds 5 MiB");
        let mut bytes = text.into_bytes();
        for filter in &self.filters {
            validate()?;
            bytes = filter.run(&bytes, sandbox, context).await?;
        }
        validate()?;
        String::from_utf8(bytes).context("Expected text from the offline pipeline")
    }
}

// Quoted stars are useful in search filters. Never let the shell expand
// them into additional paths or options. No escapes or substitutions.
pub(super) fn literal_syntax(command: &str) -> bool {
    let mut quote = None;
    for byte in command.bytes() {
        match byte {
            b'\'' | b'"' if quote.is_none() => quote = Some(byte),
            ch if quote == Some(ch) => quote = None,
            b'*' if quote.is_some() => {}
            b if b.is_ascii_alphanumeric() || b" \t-_.:/=,+@|".contains(&b) => {}
            _ => return false,
        }
    }
    quote.is_none()
}

pub(super) fn number(s: &str) -> bool {
    (1..=6).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn cluster(s: &str, allowed: &str) -> bool {
    s.strip_prefix('-')
        .is_some_and(|f| !f.is_empty() && f.chars().all(|c| allowed.contains(c)))
}

pub(super) fn window(args: &[&str]) -> bool {
    match args {
        [] => true,
        [n] => n
            .strip_prefix("-n")
            .or_else(|| n.strip_prefix('-'))
            .is_some_and(number),
        ["-n", n] => number(n),
        _ => false,
    }
}

// These are argument shapes, independent of the source and of adjacent
// stages. No file operands, output switches, scripts, helpers or config.
// ReadOnly alone is insufficient (for example sort can also write a file).
pub(super) fn filter_words(stage: &str) -> Option<Vec<String>> {
    if !literal_syntax(stage) || segment_tier(stage) != RiskTier::ReadOnly {
        return None;
    }
    let tokens = tokenize_shell(stage)?;
    let (program, args) = tokens.split_first()?;
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let flags = |args: &[&str], allowed| args.iter().all(|arg| cluster(arg, allowed));
    let safe = match (stream_arguments(program)?, args.as_slice()) {
        (StreamArguments::LineWindow, args) => window(args),
        (StreamArguments::Search, [options @ .., pattern]) => {
            flags(options, "Finvwxc")
                && !pattern.is_empty()
                && !pattern.starts_with('-')
                && pattern.len() <= 256
                && !pattern.contains('*')
        }
        (StreamArguments::JsonField, [options @ .., field]) => {
            flags(options, "rcMS")
                && (*field == "."
                    || field.strip_prefix('.').is_some_and(|path| {
                        path.split('.').all(|key| {
                            !key.is_empty()
                                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        })
                    }))
        }
        (StreamArguments::Columns, ["-f" | "-c" | "-b", columns]) => columns.split(',').all(number),
        (StreamArguments::Flags(allowed), args) => flags(args, allowed),
        (StreamArguments::None, []) => true,
        _ => false,
    };
    safe.then_some(tokens)
}

impl Filter {
    async fn run(
        &self,
        input: &[u8],
        sandbox: &CommandSandbox,
        context: Option<&ToolExecutionContext>,
    ) -> Result<Vec<u8>> {
        let mut cmd = sandbox
            .offline_filter()
            .context("Offline filter sandbox unavailable")?;
        cmd.arg(&self.executable)
            .args(&self.words[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        crate::process_group::configure(&mut cmd);
        let mut child = cmd.spawn()?;
        let mut group = crate::process_group::ProcessGroupGuard::new(child.id());
        if let Some(context) = context {
            context.sink().command_spawned(context.tool_call_id());
        }
        let mut stdin = child.stdin.take().context("Missing filter stdin")?;
        let mut stdout = child
            .stdout
            .take()
            .context("Missing filter stdout")?
            .take(MAX_BYTES as u64 + 1);
        // Drain output while feeding input. head may close its pipe early.
        let write = async move {
            if let Err(error) = stdin.write_all(input).await
                && error.kind() != ErrorKind::BrokenPipe
            {
                return Err(error);
            }
            Ok(())
        };
        let mut output = Vec::new();
        let read = async {
            stdout.read_to_end(&mut output).await?;
            if output.len() > MAX_BYTES {
                return Err(std::io::Error::other("Pipeline output exceeds 5 MiB"));
            }
            Ok(())
        };
        tokio::try_join!(write, read)?;
        let status = child.wait().await?;
        group.disarm();
        let name = self.words[0].as_str();
        let no_match =
            stream_arguments(name) == Some(StreamArguments::Search) && status.code() == Some(1);
        ensure!(
            status.success() || no_match,
            "Offline {name} exited with {status}"
        );
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ubuntu_coreutils_links_must_match_the_requested_filter() {
        let head = Path::new("/usr/lib/cargo/bin/coreutils/head");
        assert_eq!(system_filter_path(head, "head"), cfg!(target_os = "linux"));
        assert!(!system_filter_path(head, "sort"));
        assert!(!system_filter_path(
            Path::new("/usr/lib/cargo/bin/head"),
            "head"
        ));
        assert!(!system_filter_path(
            Path::new("/tmp/coreutils/head"),
            "head"
        ));
    }

    #[test]
    fn filter_grammar_is_independent_of_the_producer() {
        for filter in [
            "head",
            "tail -n 25",
            "head -20",
            "grep -iF 'error code'",
            "rg -n foo",
            "sort -ru",
            "uniq -c",
            "wc -l",
            "jq -r '.author.login'",
            "cut -f 2,3",
            "sha256sum",
        ] {
            assert!(filter_words(filter).is_some(), "{filter}");
        }
        for filter in [
            "head .env",
            "tail -f",
            "grep -f secrets",
            "grep x file",
            "rg --pre=cmd x",
            "sort -o report",
            "uniq in out",
            "wc -l secrets",
            "cat /etc/passwd",
            "jq -f script",
            "jq env",
            "jq -r '.data | keys'",
            "cut -f 1 file",
            "sha256sum -c",
            "tee file",
            "xargs echo",
            "sh",
            "python3",
            "node -",
            "env head",
            "PATH=tmp head",
            "./head",
            "/usr/bin/head",
            "unknown",
            "grep $TOKEN",
            "head > file",
            "head && pwd",
            "head; pwd",
            "grep $(pwd)",
            "head `pwd`",
            "head <(pwd)",
            "",
        ] {
            assert!(filter_words(filter).is_none(), "{filter}");
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn filters_run_offline_with_bounded_pipes_and_revalidation() {
        use crate::sandbox::{NetworkMode, SandboxBackend};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let sandbox = CommandSandbox::new(SandboxBackend::test_seatbelt(), root.path());
        sandbox.set_enabled(true);
        sandbox.set_network_mode(NetworkMode::Auto);
        let pipeline = Pipeline::parse("source|grep -F item | sort -u | head -n 2").unwrap();
        let input = "item b\nother\nitem a\nitem b\nitem c\n".repeat(4096);
        let result = pipeline
            .apply(input, &sandbox, None, &|| Ok(()))
            .await
            .unwrap();
        assert_eq!(result, "item a\nitem b\n");
        let preview = Pipeline::parse("source | head -1").unwrap();
        let result = preview
            .apply("$(printf hello)\n".repeat(100_000), &sandbox, None, &|| {
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(result, "$(printf hello)\n");
        assert!(
            preview
                .apply("x".repeat(MAX_BYTES + 1), &sandbox, None, &|| Ok(()))
                .await
                .is_err()
        );
        let expand = Pipeline::parse("source | base64").unwrap();
        let overflow = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            expand.apply("x".repeat(MAX_BYTES), &sandbox, None, &|| Ok(())),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(overflow.to_string().contains("exceeds"), "{overflow}");
        let checks = AtomicUsize::new(0);
        let revoked = || {
            ensure!(checks.fetch_add(1, Ordering::SeqCst) == 0, "revoked");
            Ok(())
        };
        assert_eq!(
            pipeline
                .apply("item".into(), &sandbox, None, &revoked)
                .await
                .unwrap_err()
                .to_string(),
            "revoked"
        );
        assert_eq!(checks.load(Ordering::SeqCst), 2);
        // Probe the OS policy itself independently of the filter grammar.
        let destination = root.path().join("must-not-exist");
        let status = sandbox
            .offline_filter()
            .unwrap()
            .args(["/usr/bin/touch"])
            .arg(&destination)
            .stderr(Stdio::null())
            .status()
            .await
            .unwrap();
        assert!(!status.success());
        assert!(!destination.exists());
        assert!(sandbox.process_network_denied());
        sandbox.set_network_mode(NetworkMode::Allow);
        assert!(sandbox.offline_filter().is_none());
    }
}
