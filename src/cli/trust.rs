//! Grant workspace trust locally, including after an earlier restriction.
//! No runtime, project configuration or model is needed for this decision.

use std::io::{self, IsTerminal, Write};

use anyhow::{Result, ensure};

use crate::storage::Storage;
use crate::workspace_trust::{WorkspaceTrust, WorkspaceTrustGate};

/// Ask the operator about the current directory and no other workspace.
///
/// # Errors
///
/// Fails without a local terminal, if the directory moves during confirmation,
/// or if the trust record cannot be read or saved.
pub(crate) async fn run() -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "Run bonsai trust in an interactive terminal from the project folder."
    );
    let root = std::env::current_dir()?.canonicalize()?;
    let storage = Storage::open().await?;
    let decision = async {
        let project = storage.ensure_project(&root).await?;
        let gate = WorkspaceTrustGate::load(storage.clone(), project).await?;
        if gate.state() == WorkspaceTrust::Trusted {
            eprintln!("Already trusted {root:?}.");
            return Ok(());
        }
        // Debug formatting escapes terminal control characters in folder names.
        eprintln!("Trust {root:?}?");
        eprintln!("Project instructions, hooks and tool servers can run code on your computer.");
        eprint!("Type trust to allow this, or press Enter to stay restricted: ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        if line.trim_end_matches(['\r', '\n']) != "trust" {
            eprintln!("No change. This folder stays restricted.");
            return Ok(());
        }
        ensure!(
            std::env::current_dir()?.canonicalize()? == root,
            "The folder changed. Run bonsai trust again."
        );
        gate.set_state(WorkspaceTrust::Trusted).await?;
        eprintln!("Workspace trusted. Retry your action in Bonsai.");
        Ok(())
    }
    .await;
    storage.close().await;
    decision
}
