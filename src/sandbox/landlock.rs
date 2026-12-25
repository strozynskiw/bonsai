//! Linux Landlock backend, used when Bubblewrap is missing or cannot run.
//!
//! Landlock restricts the calling thread and what it starts, so bonsai starts
//! itself again as a small helper. The helper gives up its own rights and then
//! becomes the shell, so the child PID is the shell, as with `sandbox-exec`.
//! Applying the rules between `fork` and `exec` would need `unsafe` code.
//!
//! Landlock leaves gaps that Bubblewrap closes: changing the mode, owner or
//! times of files outside the roots, and network traffic other than TCP (and
//! UDP on Linux 7.2 or newer). [`SandboxBackend::confines_fully`] is therefore
//! false, which keeps the prompts of an unconfined shell.

use std::ffi::{OsStr, OsString};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use anyhow::{Context as _, Result, bail};
use landlock::{
    ABI, Access as _, AccessFs, AccessNet, BitFlags, CompatLevel, Compatible as _, PathBeneath,
    PathFd, Ruleset, RulesetAttr as _, RulesetCreatedAttr as _, RulesetStatus, Scope,
};
use tokio::process::Command;

use super::policy::SandboxPolicy;
use super::{SandboxBackend, SpawnDecision};

/// First argument that turns bonsai into the helper. Not a user command.
const HELPER_ARG: &str = "__landlock-exec";
const DENY_NETWORK_ARG: &str = "--deny-network";
const WRITABLE_ARG: &str = "--write";
/// The running program, also after an update replaced its file.
const HELPER_PROGRAM: &str = "/proc/self/exe";
/// Only a shell started by the helper returns this. A program that does not
/// know [`HELPER_ARG`], such as the unit test binary, exits with another code.
const PROBE_EXIT_CODE: i32 = 113;
/// The helper could not apply the rules, so nothing ran.
const HELPER_FAILED: i32 = 126;

/// Newest version whose file rights are used. Version 9 can also block UNIX
/// sockets by path, which would cut off the SSH and GPG agents that commands
/// can use under Bubblewrap.
const FILE_RIGHTS: ABI = ABI::V8;
const NETWORK_RIGHTS: ABI = ABI::V10;

/// Devices that commands may write to, the ones Bubblewrap provides.
const WRITABLE_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/pts",
    "/dev/shm",
];

/// Check the whole path once: helper, rules and shell.
pub(super) fn detect_backend() -> Option<SandboxBackend> {
    if !handles_file(AccessFs::WriteFile) {
        return None;
    }
    let policy = SandboxPolicy {
        writable_roots: Vec::new(),
        deny_network: true,
    };
    let mut probe = StdCommand::new(HELPER_PROGRAM);
    probe
        .args(helper_args(&policy))
        .args(["/bin/sh", "-c"])
        .arg(format!("exit {PROBE_EXIT_CODE}"));
    let status = super::linux::probe(&mut probe)?;
    (status.code() == Some(PROBE_EXIT_CODE)).then(|| SandboxBackend::Landlock {
        tcp_deny_supported: handles_network(AccessNet::ConnectTcp),
    })
}

/// Build a command running `shell -c <script>` under `policy`.
pub(super) fn wrap(
    shell: &str,
    script: &str,
    cwd: &Path,
    backend: SandboxBackend,
    policy: &SandboxPolicy,
) -> (Command, SpawnDecision) {
    let mut cmd = Command::new(HELPER_PROGRAM);
    cmd.args(helper_args(policy))
        .arg(shell)
        .arg("-c")
        .arg(script)
        .current_dir(cwd);
    let network_denied = policy.deny_network && backend.blocks_tcp();
    let degraded = policy.deny_network.then(|| {
        if network_denied {
            "Landlock blocks TCP connections but not all other network traffic".to_string()
        } else {
            "network deny requested but Landlock needs Linux 6.7 to block connections".to_string()
        }
    });
    (
        cmd,
        SpawnDecision {
            confined: true,
            backend,
            network_denied,
            degraded,
            escaped: false,
        },
    )
}

fn helper_args(policy: &SandboxPolicy) -> Vec<OsString> {
    let mut args = vec![HELPER_ARG.into()];
    if policy.deny_network {
        args.push(DENY_NETWORK_ARG.into());
    }
    for root in &policy.writable_roots {
        args.push(WRITABLE_ARG.into());
        args.push(root.into());
    }
    args.push("--".into());
    args
}

/// Become the confined command when this process was started as the helper.
/// Returns only when it was not, or with the exit code of a failure. Must run
/// before other threads start, because they would keep their rights.
pub(crate) fn run_helper() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(HELPER_ARG)) {
        return None;
    }
    let Err(error) = confine_and_exec(args);
    eprintln!("bonsai: the command was not run, the Landlock sandbox failed: {error:#}");
    Some(HELPER_FAILED)
}

fn confine_and_exec(mut args: impl Iterator<Item = OsString>) -> Result<std::convert::Infallible> {
    let mut policy = SandboxPolicy {
        writable_roots: Vec::new(),
        deny_network: false,
    };
    loop {
        let arg = args.next().context("missing command")?;
        match arg.to_str() {
            Some("--") => break,
            Some(DENY_NETWORK_ARG) => policy.deny_network = true,
            Some(WRITABLE_ARG) => policy
                .writable_roots
                .push(PathBuf::from(args.next().context("missing writable path")?)),
            _ => bail!("unexpected argument {}", arg.to_string_lossy()),
        }
    }
    let program = args.next().context("missing command")?;
    confine(&policy)?;
    let error = StdCommand::new(&program).args(args).exec();
    Err(error).with_context(|| format!("cannot start {}", program.to_string_lossy()))
}

/// Give up every handled right except below the writable roots.
fn confine(policy: &SandboxPolicy) -> Result<()> {
    // Ask only for what this kernel has, and then insist on all of it.
    let files: BitFlags<AccessFs> = AccessFs::from_write(FILE_RIGHTS)
        .iter()
        .filter(|right| handles_file(*right))
        .collect();
    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(files)?;
    if policy.deny_network {
        let network: BitFlags<AccessNet> = AccessNet::from_all(NETWORK_RIGHTS)
            .iter()
            .filter(|right| handles_network(*right))
            .collect();
        if !network.is_empty() {
            ruleset = ruleset.handle_access(network)?;
        }
    }
    // Bubblewrap hides other processes. Here they stay visible, so at least
    // signals and abstract sockets must not reach them.
    let scopes: BitFlags<Scope> = Scope::from_all(FILE_RIGHTS)
        .iter()
        .filter(|scope| handles_scope(*scope))
        .collect();
    if !scopes.is_empty() {
        ruleset = ruleset.scope(scopes)?;
    }

    let mut ruleset = ruleset.create()?;
    let devices = WRITABLE_DEVICES.iter().map(Path::new);
    for path in policy
        .writable_roots
        .iter()
        .map(PathBuf::as_path)
        .chain(devices)
    {
        // A root that does not exist yet gets no rule, as with `--bind-try`.
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        let rights = if metadata.is_dir() {
            files
        } else {
            files & AccessFs::from_file(FILE_RIGHTS)
        };
        let beneath = PathFd::new(path)?;
        ruleset = ruleset.add_rule(PathBeneath::new(beneath, rights))?;
    }
    let status = ruleset.restrict_self()?;
    if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
        bail!("the kernel enforced only part of the rules");
    }
    Ok(())
}

fn strict() -> Ruleset {
    Ruleset::default().set_compatibility(CompatLevel::HardRequirement)
}

fn handles_file(right: AccessFs) -> bool {
    strict().handle_access(right).is_ok()
}

fn handles_network(right: AccessNet) -> bool {
    strict().handle_access(right).is_ok()
}

fn handles_scope(scope: Scope) -> bool {
    strict().scope(scope).is_ok()
}
