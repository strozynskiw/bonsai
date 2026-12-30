//! OS-level confinement for the child shells the agent spawns.
//!
//! The sandbox is an enforcement **floor**: independent of the permission rules
//! and risk classifier, which remain policy *on top*. It confines the child
//! process only — never bonsai itself, which must keep writing to `~/.bonsai`,
//! the model catalog, and `.bonsai/tool-output`. It limits **writes** to a set of
//! allowed roots and can optionally **deny network**. Reads stay broad because
//! toolchains need them — secret-read redaction is a separate concern.
//!
//! Both shell spawn sites — foreground [`crate::tool`]`::BashTool::run_command`
//! and [`crate::background`]`::BackgroundTaskRegistry::start` — route through the
//! single entry point [`CommandSandbox::command`]. The holder mirrors
//! [`crate::yolo::YoloMode`]: one `Arc`-shared, atomically-toggled instance cloned
//! into both spawn sites plus the agent, so `/sandbox on|off` is visible
//! everywhere immediately.
//!
//! macOS uses Seatbelt via `sandbox-exec`; Linux uses Bubblewrap, or Landlock
//! where Bubblewrap is missing or cannot run.
//! The default posture is on-when-available with network denied; users may
//! explicitly relax either setting through `/sandbox` or environment/config.

mod policy;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub(crate) mod landlock;
#[cfg(target_os = "linux")]
mod linux;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use tokio::process::Command;

pub(crate) use policy::{SandboxPolicy, home_dir};

/// Which OS mechanism confines child commands on this host, decided once at
/// startup by [`detect_backend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SandboxBackend {
    /// macOS `sandbox-exec` wrapper resolved from `PATH`. Constructed only on
    /// macOS.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SeatbeltExec { executable: PathBuf },
    /// Linux Bubblewrap wrapper resolved from `PATH`. Constructed only on Linux.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Bubblewrap {
        executable: PathBuf,
        network_deny_supported: bool,
    },
    /// Linux Landlock, applied by bonsai itself. Constructed only on Linux.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Landlock { tcp_deny_supported: bool },
    /// No OS sandbox available (unsupported OS, or the backend tool is missing).
    Unavailable,
}

impl SandboxBackend {
    #[cfg(test)]
    pub(crate) fn test_seatbelt() -> Self {
        Self::SeatbeltExec {
            executable: PathBuf::from("/usr/bin/sandbox-exec"),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_bubblewrap(network_deny_supported: bool) -> Self {
        Self::Bubblewrap {
            executable: PathBuf::from("/usr/bin/bwrap"),
            network_deny_supported,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_landlock(tcp_deny_supported: bool) -> Self {
        Self::Landlock { tcp_deny_supported }
    }

    /// Whether this backend can actually confine a command.
    pub(crate) fn is_available(&self) -> bool {
        !matches!(self, Self::Unavailable)
    }

    /// Whether this backend leaves no known way around it, so that it can stand
    /// in for a prompt. Landlock cannot block every network protocol or changes
    /// to the mode and owner of files.
    pub(crate) fn confines_fully(&self) -> bool {
        matches!(self, Self::SeatbeltExec { .. } | Self::Bubblewrap { .. })
    }

    /// Whether at least TCP connections can be blocked.
    pub(crate) fn blocks_tcp(&self) -> bool {
        self.supports_network_deny()
            || matches!(
                self,
                Self::Landlock {
                    tcp_deny_supported: true
                }
            )
    }

    /// What a requested network block misses on this backend, for display.
    /// `None` when it blocks everything.
    pub(crate) fn network_gap(&self) -> Option<&'static str> {
        if self.supports_network_deny() {
            None
        } else if self.blocks_tcp() {
            Some("partial block")
        } else {
            Some("unenforced")
        }
    }

    /// Whether this backend can block all network access of a command.
    pub(crate) fn supports_network_deny(&self) -> bool {
        matches!(
            self,
            Self::SeatbeltExec { .. }
                | Self::Bubblewrap {
                    network_deny_supported: true,
                    ..
                }
        )
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::SeatbeltExec { .. } => "seatbelt",
            Self::Bubblewrap { .. } => "bubblewrap",
            Self::Landlock { .. } => "landlock",
            Self::Unavailable => "none",
        }
    }
}

/// Detect the best sandbox backend for this host. Returns
/// [`SandboxBackend::Unavailable`] on platforms without a working backend.
pub(crate) fn detect_backend() -> SandboxBackend {
    #[cfg(target_os = "macos")]
    {
        if let Some(executable) = resolve_executable("sandbox-exec") {
            return SandboxBackend::SeatbeltExec { executable };
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(backend) = linux::detect_backend().or_else(landlock::detect_backend) {
            return backend;
        }
    }
    SandboxBackend::Unavailable
}

/// Auto and Deny enforce the same OS network block. Only Auto permits
/// a validated anonymous operation to receive a first exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum NetworkMode {
    Allow,
    Deny,
    Auto,
}

impl NetworkMode {
    pub(crate) const LABELS: &'static [&'static str] = &["allow", "deny", "auto"];

    pub(crate) fn label(self) -> &'static str {
        Self::LABELS[self as usize]
    }

    pub(crate) fn parse(label: &str) -> Option<Self> {
        match label {
            "allow" | "off" => Some(Self::Allow),
            "deny" | "on" => Some(Self::Deny),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Allow => Self::Deny,
            Self::Deny => Self::Auto,
            Self::Auto => Self::Allow,
        }
    }
}

/// Exact documentation hosts only. No wildcard or user-hosted subdomains.
const DOCUMENTATION_HOSTS: &[&str] = &[
    "doc.rust-lang.org",
    "docs.rs",
    "docs.python.org",
    "docs.npmjs.com",
    "nodejs.org",
    "developer.mozilla.org",
    "go.dev",
    "pkg.go.dev",
    "git-scm.com",
    "docs.github.com",
    "docs.gitlab.com",
    "docs.docker.com",
    "kubernetes.io",
    "react.dev",
    "www.typescriptlang.org",
    "docs.oracle.com",
    "learn.microsoft.com",
    "docs.gradle.org",
    "maven.apache.org",
    "www.postgresql.org",
    "sqlite.org",
];

/// The live sandbox state, cheaply cloneable and shared across the spawn sites
/// and the agent (mirrors [`crate::yolo::YoloMode`]). Toggling `enabled` /
/// `deny_network` is visible to every holder immediately.
#[derive(Clone, Debug)]
pub(crate) struct CommandSandbox {
    /// The switches, shared with every checkout of the session.
    live: Arc<Live>,
    /// What this handle covers.
    place: Arc<Place>,
}

#[derive(Debug)]
struct Live {
    backend: SandboxBackend,
    revision: AtomicU64,
    enabled: AtomicBool,
    network: AtomicU8,
    auto_https_hosts: Option<Vec<String>>,
}

#[derive(Debug)]
struct Place {
    root: PathBuf,
    /// Owned for the sandbox lifetime so concurrent sessions never share temp
    /// scratch space. Dropping the last sandbox handle removes the directory.
    private_temp: Option<tempfile::TempDir>,
    /// Resolved once at construction (project root + private temp + configured extras);
    /// stable for the session, so per-spawn policy lookups don't re-hit the FS.
    writable_roots: Vec<PathBuf>,
    /// The `[sandbox] writable_roots` among them, which hold for any checkout.
    configured_roots: Vec<PathBuf>,
    /// Set for every command, on top of the inherited environment.
    environment: BTreeMap<String, String>,
    /// The project denies network use, whatever the session allows.
    deny_network: bool,
}

fn private_temp() -> Option<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("bonsai-session-")
        .tempdir()
        .map_err(|err| {
            tracing::warn!(error = %err, "failed to create private sandbox temp directory");
            err
        })
        .ok()
}

fn canonical_roots(config: &crate::config::SandboxConfig) -> Vec<PathBuf> {
    config
        .writable_roots
        .iter()
        .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
        .collect()
}

impl Place {
    fn new(root: &Path, configured_roots: Vec<PathBuf>) -> Self {
        let private_temp = private_temp();
        let temp_root = private_temp
            .as_ref()
            .map(tempfile::TempDir::path)
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let mut writable_roots = policy::writable_roots(root, &temp_root);
        for root in &configured_roots {
            if !writable_roots.contains(root) {
                writable_roots.push(root.clone());
            }
        }
        Self {
            root: root.canonicalize().unwrap_or_else(|_| root.to_owned()),
            private_temp,
            writable_roots,
            configured_roots,
            environment: BTreeMap::new(),
            deny_network: false,
        }
    }

    /// The place of a sandbox that never confines, so no roots are resolved.
    fn unconfined() -> Self {
        Self {
            root: PathBuf::new(),
            private_temp: None,
            writable_roots: Vec::new(),
            configured_roots: Vec::new(),
            environment: BTreeMap::new(),
            deny_network: false,
        }
    }
}

impl CommandSandbox {
    /// Construct from a detected backend and the project root, with no `[sandbox]`
    /// config folded in — a test convenience; real callers (`bootstrap`,
    /// `headless`) always have a loaded [`Config`](crate::config::Config) and use
    /// [`Self::from_config`] instead. See [`Self::from_config`] for what the
    /// initial state is read from.
    #[cfg(test)]
    pub(crate) fn new(backend: SandboxBackend, project_root: &Path) -> Self {
        Self::from_config(
            backend,
            project_root,
            &crate::config::SandboxConfig::default(),
        )
    }

    /// Construct from a detected backend and the project root. Reads the initial
    /// enabled state from `BONSAI_SANDBOX` (default **on** when the backend is
    /// available) and the network posture from `BONSAI_SANDBOX_NETWORK`
    /// (default **denied**). Writable roots are the
    /// resolved project/temp/toolchain-cache set plus `BONSAI_SANDBOX_WRITABLE_ROOTS`
    /// (`policy::writable_roots`) further extended by the project's `[sandbox]`
    /// config: `config.writable_roots` unions in (like the env var), and
    /// `config.deny_network` seeds the initial posture when
    /// `BONSAI_SANDBOX_NETWORK` isn't set — env still wins either way.
    pub(crate) fn from_config(
        backend: SandboxBackend,
        project_root: &Path,
        config: &crate::config::SandboxConfig,
    ) -> Self {
        let backend_available = backend.is_available();
        let want_enabled = env_flag("BONSAI_SANDBOX").unwrap_or(backend_available);
        let network = match env_deny_network().or(config.deny_network) {
            Some(true) => NetworkMode::Deny,
            Some(false) => NetworkMode::Allow,
            None => NetworkMode::Auto,
        };
        let configured_roots = canonical_roots(config);
        Self {
            live: Arc::new(Live {
                backend,
                revision: AtomicU64::new(0),
                enabled: AtomicBool::new(want_enabled && backend_available),
                network: AtomicU8::new(network as u8),
                auto_https_hosts: config.auto_https_hosts.clone(),
            }),
            place: Arc::new(Place::new(project_root, configured_roots)),
        }
    }

    /// The same sandbox for commands that work in `root`, another checkout of
    /// the project. It follows every change to the session's switches, but
    /// commands may write to `root` and `extra` instead of the project, get a
    /// temp directory of their own and see `environment`.
    pub(crate) fn for_checkout(
        &self,
        root: &Path,
        extra: Option<&Path>,
        environment: BTreeMap<String, String>,
    ) -> Self {
        let mut place = if self.live.backend.is_available() {
            let mut place = Place::new(root, self.apart(&self.place.configured_roots));
            if let Some(extra) = extra {
                let extra = extra.canonicalize().unwrap_or_else(|_| extra.to_owned());
                place.writable_roots.push(extra);
            }
            place
        } else {
            Place::unconfined()
        };
        place.environment = environment;
        place.deny_network = self.place.deny_network;
        Self {
            live: self.live.clone(),
            place: Arc::new(place),
        }
    }

    /// The same sandbox for another project at `root`, with the writable
    /// folders and the network limit of that project's own `config`. It follows
    /// every change to the session's switches.
    pub(crate) fn for_project(&self, root: &Path, config: &crate::config::SandboxConfig) -> Self {
        let mut place = if self.live.backend.is_available() {
            Place::new(root, self.apart(&canonical_roots(config)))
        } else {
            Place::unconfined()
        };
        place.deny_network = config.deny_network == Some(true);
        Self {
            live: self.live.clone(),
            place: Arc::new(place),
        }
    }

    /// The `roots` that do not overlap this project, which would open it again.
    fn apart(&self, roots: &[PathBuf]) -> Vec<PathBuf> {
        let project = &self.place.root;
        roots
            .iter()
            .filter(|root| !root.starts_with(project) && !project.starts_with(root))
            .cloned()
            .collect()
    }

    /// A disabled, no-op sandbox — the default for tests and any path with no real
    /// policy (the agent's placeholder background registry, the eval runner).
    ///
    /// Invariant: a disabled sandbox is the `Unavailable` backend with no enabled
    /// state and no writable roots, so [`is_active`](Self::is_active) is always
    /// `false` and it never confines. This is deliberately a distinct constructor
    /// rather than `new(Unavailable, "")` so it reads no env and resolves no roots.
    pub(crate) fn disabled() -> Self {
        Self {
            live: Arc::new(Live {
                backend: SandboxBackend::Unavailable,
                revision: AtomicU64::new(0),
                enabled: AtomicBool::new(false),
                network: AtomicU8::new(NetworkMode::Allow as u8),
                auto_https_hosts: None,
            }),
            place: Arc::new(Place::unconfined()),
        }
    }

    pub(crate) fn backend(&self) -> SandboxBackend {
        self.live.backend.clone()
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.live.enabled.load(Ordering::Relaxed)
    }

    pub(crate) fn set_enabled(&self, on: bool) {
        if self.live.enabled.swap(on, Ordering::AcqRel) != on {
            self.live.revision.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn network_mode(&self) -> NetworkMode {
        if self.place.deny_network {
            return NetworkMode::Deny;
        }
        match self.live.network.load(Ordering::Acquire) {
            n if n == NetworkMode::Allow as u8 => NetworkMode::Allow,
            n if n == NetworkMode::Auto as u8 => NetworkMode::Auto,
            _ => NetworkMode::Deny,
        }
    }

    pub(crate) fn deny_network(&self) -> bool {
        self.network_mode() != NetworkMode::Allow
    }

    #[cfg(test)]
    pub(crate) fn set_deny_network(&self, on: bool) {
        self.set_network_mode(if on {
            NetworkMode::Deny
        } else {
            NetworkMode::Allow
        });
    }

    pub(crate) fn set_network_mode(&self, mode: NetworkMode) {
        if self.live.network.swap(mode as u8, Ordering::AcqRel) != mode as u8 {
            self.live.revision.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn auto_https_enabled(&self) -> bool {
        self.network_mode() == NetworkMode::Auto && self.auto_https_available()
    }

    pub(crate) fn auto_https_available(&self) -> bool {
        self.process_network_denied()
            && self
                .live
                .auto_https_hosts
                .as_ref()
                .is_none_or(|hosts| !hosts.is_empty())
    }

    /// Check only the destination. The command gate must also validate the
    /// request shape, caller, autonomy and both sets of permission rules.
    pub(crate) fn auto_https_host(&self, host: &str) -> bool {
        self.auto_https_enabled()
            && match &self.live.auto_https_hosts {
                None => DOCUMENTATION_HOSTS.contains(&host),
                Some(hosts) => hosts.iter().any(|entry| entry.eq_ignore_ascii_case(host)),
            }
    }

    /// Fixed public service endpoints are separate from the free-form URL
    /// list. An operator replacement, including an empty list, restricts both.
    pub(crate) fn auto_service_host(&self, host: &str) -> bool {
        self.auto_https_enabled()
            && matches!(
                host,
                "api.github.com"
                    | "registry.npmjs.org"
                    | "static.crates.io"
                    | "github.com"
                    | "gitlab.com"
            )
            && (self.live.auto_https_hosts.is_none() || self.auto_https_host(host))
    }

    /// Invalidate temporary exceptions even when a toggle is switched back.
    pub(crate) fn revision(&self) -> u64 {
        self.live.revision.load(Ordering::Acquire)
    }

    pub(crate) fn process_network_denied(&self) -> bool {
        self.is_active() && self.deny_network() && self.live.backend.supports_network_deny()
    }

    /// Effective limits on direct commands and web tools. With a full
    /// command block, also name the requests Bonsai can handle separately.
    pub(crate) fn network_summary(&self) -> &'static str {
        let backend = &self.live.backend;
        let landlock = matches!(backend, SandboxBackend::Landlock { .. });
        if !backend.is_available() {
            "no sandbox · network allowed for commands and web tools"
        } else if !self.is_enabled() {
            "sandbox off · network allowed for commands and web tools"
        } else if !self.deny_network() {
            if landlock {
                "landlock network allowed · web tools follow domain rules"
            } else {
                "network allowed · web tools follow domain rules"
            }
        } else if self.process_network_denied() {
            if self.auto_https_enabled() {
                "commands offline · web tools blocked · Bonsai can handle eligible localhost and selected HTTPS reads"
            } else {
                "commands offline · web tools blocked · Bonsai can handle eligible localhost reads"
            }
        } else if backend.blocks_tcp() {
            "landlock TCP blocked · web tools blocked"
        } else if landlock {
            "landlock net unenforced · web tools blocked"
        } else {
            "sandbox net unenforced · web tools blocked"
        }
    }

    /// The lead clause is short enough for the composer status line.
    pub(crate) fn network_label(&self) -> &'static str {
        let summary = self.network_summary();
        summary
            .split_once(" · ")
            .map_or(summary, |(label, _)| label)
    }

    /// Whether confinement will be applied for the next spawn — purely a function
    /// of the toggle and backend availability. **Independent of the autonomy
    /// level**: the sandbox is an enforcement *floor*, so it stays on even at
    /// `yolo` once enabled. Leaving it is explicit (`/sandbox off`) rather than an
    /// implicit side-effect of how much the agent auto-approves.
    pub(crate) fn is_active(&self) -> bool {
        self.is_enabled() && self.live.backend.is_available()
    }

    /// The setting that is missing for commands to run confined and without a
    /// network, or `None` when no setting achieves that.
    pub(crate) fn missing_setting(&self) -> Option<&'static str> {
        if self.is_active() || !self.live.backend.supports_network_deny() {
            None
        } else if self.deny_network() {
            Some("would not ask with /sandbox on")
        } else {
            Some("would not ask with /sandbox on and /sandbox net auto")
        }
    }

    /// The level that applies to bash. High-risk commands run unasked only
    /// behind a boundary that fully confines them.
    pub(crate) fn bash_level(
        &self,
        level: crate::tool::ApprovalLevel,
    ) -> crate::tool::ApprovalLevel {
        level.for_bash(self.is_active() && self.live.backend.confines_fully())
    }

    /// The policy that would be enforced right now: writes confined to the
    /// resolved writable roots (project root + temp + configured extras) plus the
    /// live network posture.
    pub(crate) fn policy(&self) -> SandboxPolicy {
        SandboxPolicy {
            writable_roots: self.place.writable_roots.clone(),
            deny_network: self.deny_network(),
        }
    }

    /// Whether commands could change files under `path`. A path without a
    /// canonical form counts as reachable.
    pub(crate) fn may_write(&self, path: &Path) -> bool {
        !self.is_active()
            || path.canonicalize().map_or(true, |path| {
                let roots = &self.place.writable_roots;
                roots.iter().any(|root| path.starts_with(root))
            })
    }

    /// Private scratch directory exported to child commands. Disabled test/eval
    /// sandboxes return `None` and inherit the caller's environment unchanged.
    pub(crate) fn temp_dir(&self) -> Option<&Path> {
        self.place
            .private_temp
            .as_ref()
            .map(tempfile::TempDir::path)
    }

    /// Build the [`Command`] to run `shell -c <script>` in `cwd`, confined per the
    /// live policy when the sandbox [`is_active`](Self::is_active). The caller
    /// still wires stdio / `kill_on_drop` / process group and spawns.
    pub(crate) fn command(
        &self,
        shell: &str,
        script: &str,
        cwd: &Path,
    ) -> (Command, SpawnDecision) {
        self.command_with_network(shell, script, cwd, false)
    }

    /// Build a confined child command with a per-spawn network allowance.
    ///
    /// Unlike [`set_deny_network`](Self::set_deny_network), this never mutates
    /// the session-wide sandbox state, so a collaboration command cannot race
    /// another command into network access.
    pub(crate) fn command_with_network(
        &self,
        shell: &str,
        script: &str,
        cwd: &Path,
        allow_network: bool,
    ) -> (Command, SpawnDecision) {
        let mut policy = self.policy();
        if allow_network {
            policy.deny_network = false;
        }
        let (mut command, decision) = if self.is_active()
            && let Some(confined) = self.wrap_active(shell, script, cwd, &policy)
        {
            confined
        } else {
            (
                plain_command(shell, script, cwd),
                SpawnDecision::unconfined(self.live.backend.clone()),
            )
        };
        self.configure_environment(&mut command);
        (command, decision)
    }

    /// Run a system filter on stdin. The request supplies argv separately.
    /// No writable project/cache roots, shell startup environment or network.
    pub(crate) fn offline_filter(&self) -> Option<Command> {
        if !self.auto_https_enabled() {
            return None;
        }
        let policy = SandboxPolicy {
            writable_roots: Vec::new(),
            deny_network: true,
        };
        let (mut cmd, decision) =
            self.wrap_active("/bin/sh", r#"exec "$@""#, Path::new("/"), &policy)?;
        if !decision.confined || !decision.network_denied {
            return None;
        }
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .arg("--");
        Some(cmd)
    }

    /// Run a fixed downloader in a private staging directory. Never fall
    /// back to the session's broader writable roots or a plain command.
    pub(crate) fn staged_download(
        &self,
        script: &str,
        scratch: &Path,
    ) -> Option<(Command, SpawnDecision)> {
        if !self.auto_https_enabled()
            || scratch.parent()? != self.temp_dir()?.canonicalize().ok()?
        {
            return None;
        }
        let policy = SandboxPolicy {
            writable_roots: vec![scratch.to_owned()],
            deny_network: false,
        };
        self.wrap_active("/bin/sh", script, scratch, &policy)
    }

    /// Build the same `shell -c <script>` command WITHOUT the sandbox wrapper,
    /// for a single user-approved, audited escape. Does NOT touch the shared
    /// `enabled` flag — confinement still applies to every other command. The
    /// returned [`SpawnDecision`] is flagged `escaped` so `log()` warns.
    pub(crate) fn command_unconfined(
        &self,
        shell: &str,
        script: &str,
        cwd: &Path,
    ) -> (Command, SpawnDecision) {
        let mut command = plain_command(shell, script, cwd);
        self.configure_environment(&mut command);
        (command, SpawnDecision::escaped(self.live.backend.clone()))
    }

    /// Whether a checkout gives child commands a nonempty value for this
    /// variable. Verification needs to know its presence, never the value.
    pub(crate) fn sets_checkout_variable(&self, name: &str) -> bool {
        self.place.environment.iter().any(|(key, value)| {
            !value.is_empty() && (key == name || cfg!(windows) && key.eq_ignore_ascii_case(name))
        })
    }

    /// Steer temp/cache writes into the per-session private root. Advisory,
    /// not sufficient on its own: macOS BSD tools (mktemp(1) and friends)
    /// resolve temp via confstr and ignore these variables, which is why the
    /// policy also allowlists the OS temp directories (`policy::writable_roots`).
    ///
    /// What the checkout sets for itself comes last and wins.
    fn configure_environment(&self, command: &mut Command) {
        if let Some(temp_dir) = self.temp_dir() {
            command
                .env("TMPDIR", temp_dir)
                .env("TMP", temp_dir)
                .env("TEMP", temp_dir)
                .env("npm_config_cache", temp_dir.join("cache/npm"))
                .env("XDG_CACHE_HOME", temp_dir.join("cache/xdg"))
                .env("PIP_CACHE_DIR", temp_dir.join("cache/pip"))
                .env("GOCACHE", temp_dir.join("cache/go-build"));
        }
        command.envs(&self.place.environment);
    }

    #[cfg(target_os = "macos")]
    fn wrap_active(
        &self,
        shell: &str,
        script: &str,
        cwd: &Path,
        policy: &SandboxPolicy,
    ) -> Option<(Command, SpawnDecision)> {
        match self.live.backend {
            SandboxBackend::SeatbeltExec { .. } => Some(macos::wrap(
                shell,
                script,
                cwd,
                self.live.backend.clone(),
                policy,
            )),
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    fn wrap_active(
        &self,
        shell: &str,
        script: &str,
        cwd: &Path,
        policy: &SandboxPolicy,
    ) -> Option<(Command, SpawnDecision)> {
        match self.live.backend {
            SandboxBackend::Bubblewrap { .. } => Some(linux::wrap(
                shell,
                script,
                cwd,
                self.live.backend.clone(),
                policy,
            )),
            SandboxBackend::Landlock { .. } => Some(landlock::wrap(
                shell,
                script,
                cwd,
                self.live.backend.clone(),
                policy,
            )),
            _ => None,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn wrap_active(
        &self,
        _shell: &str,
        _script: &str,
        _cwd: &Path,
        _policy: &SandboxPolicy,
    ) -> Option<(Command, SpawnDecision)> {
        None
    }
}

/// Return the first executable regular file named `name` in `paths`.
///
/// This preserves `OsString` path components end-to-end, including non-UTF-8
/// `PATH` entries, and intentionally considers no locations outside `PATH`.
fn resolve_executable_in_paths(
    name: &str,
    paths: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    paths
        .into_iter()
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable_file(candidate))
}

fn resolve_executable(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .unwrap_or_default();
    resolve_executable_in_paths(name, paths)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.metadata()
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.metadata()
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

/// The unconfined `shell -c <script>` command, used when the sandbox is inactive.
fn plain_command(shell: &str, script: &str, cwd: &Path) -> Command {
    let mut cmd = Command::new(shell);
    cmd.arg("-c").arg(script).current_dir(cwd);
    cmd
}

/// What [`CommandSandbox::command`] decided for one spawn — for tracing and, in a
/// later increment, `/doctor` / status reporting.
#[derive(Clone, Debug)]
pub(crate) struct SpawnDecision {
    pub confined: bool,
    pub backend: SandboxBackend,
    /// Networking was blocked, with Landlock only in part.
    pub network_denied: bool,
    /// Set when requested confinement couldn't be fully honored (e.g. network
    /// deny on a backend that can't enforce it). Filesystem confinement still
    /// applies; the reason is surfaced via [`log`](Self::log).
    pub degraded: Option<String>,
    /// This command was deliberately spawned OUTSIDE the sandbox via an approved,
    /// audited escape (see [`CommandSandbox::command_unconfined`]). Distinct from
    /// `confined == false` because the sandbox was *active* and was stepped past.
    pub escaped: bool,
}

impl SpawnDecision {
    fn unconfined(backend: SandboxBackend) -> Self {
        Self {
            confined: false,
            backend,
            network_denied: false,
            degraded: None,
            escaped: false,
        }
    }

    /// A command spawned outside an *active* sandbox by an approved escape.
    fn escaped(backend: SandboxBackend) -> Self {
        Self {
            confined: false,
            backend,
            network_denied: false,
            degraded: None,
            escaped: true,
        }
    }

    /// Emit a trace line for this spawn; warn loudly on degradation. An approved
    /// escape is audited at the bash-tool level (with the command + grant scope),
    /// so this layer only debug-traces it to avoid a duplicate warn line.
    pub(crate) fn log(&self) {
        if let Some(reason) = &self.degraded {
            tracing::warn!(reason = %reason, backend = self.backend.label(), "sandbox degraded");
        }
        if self.escaped {
            tracing::debug!(
                backend = self.backend.label(),
                "spawned outside the sandbox"
            );
        }
        if self.confined {
            tracing::debug!(
                backend = self.backend.label(),
                network_denied = self.network_denied,
                "command sandboxed",
            );
        }
    }
}

/// Parse a boolean-ish env var (`1/on/true/yes` → true, `0/off/false/no` → false).
fn env_flag(var: &str) -> Option<bool> {
    let value = std::env::var(var).ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" | "enabled" => Some(true),
        "0" | "off" | "false" | "no" | "disabled" => Some(false),
        _ => None,
    }
}

/// Parse `BONSAI_SANDBOX_NETWORK` into a deny-network flag (`deny`/`block` → true,
/// `allow` → false).
fn env_deny_network() -> Option<bool> {
    let value = std::env::var("BONSAI_SANDBOX_NETWORK").ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "deny" | "denied" | "block" | "off" => Some(true),
        "allow" | "allowed" | "on" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod resolver_tests {
    use super::*;
    #[cfg(not(target_os = "macos"))]
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    #[cfg(not(target_os = "macos"))]
    use std::os::unix::prelude::OsStringExt;

    #[test]
    fn executable_resolver_uses_first_valid_path_entry() {
        let root = tempfile::tempdir().unwrap();
        let invalid = root.path().join("invalid");
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir_all(invalid.join("bwrap")).unwrap();
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let selected = first.join("bwrap");
        std::fs::write(&selected, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&selected, std::fs::Permissions::from_mode(0o755)).unwrap();
        let later = second.join("bwrap");
        std::fs::write(&later, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&later, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            resolve_executable_in_paths("bwrap", [invalid, first.clone(), second].into_iter(),),
            Some(selected),
        );
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn executable_resolver_preserves_non_utf8_path_components() {
        let root = tempfile::tempdir().unwrap();
        let mut name = b"invalid-".to_vec();
        name.push(0xFF);
        let directory = root.path().join(OsString::from_vec(name));
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("bwrap");
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();

        let resolved = resolve_executable_in_paths("bwrap", [directory]);

        assert_eq!(resolved, Some(executable));
    }
}
