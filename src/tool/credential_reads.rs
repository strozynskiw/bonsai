//! One rule for every built-in tool that shows file contents: a credential file
//! asks first, as `cat .env` does in bash.

use std::path::Path;

use anyhow::Result;

use crate::tool::action_policy::{ActionPlan, ActionPolicy};
use crate::tool::risk::names_credentials;

/// Asks before a credential file reaches the model. Without a policy nobody can
/// be asked, so such a file is refused.
#[derive(Clone, Default)]
pub(in crate::tool) struct CredentialGate(Option<ActionPolicy>);

impl CredentialGate {
    pub(in crate::tool) fn new(policy: ActionPolicy) -> Self {
        Self(Some(policy))
    }

    /// `requested` is what the model named and `targets` are the files behind it,
    /// so neither a link to a credential file nor a link named like one gets past.
    ///
    /// # Errors
    ///
    /// Returns an error when the read is refused or nobody can answer.
    pub(in crate::tool) async fn check(
        &self,
        root: &Path,
        requested: &str,
        targets: &[&Path],
    ) -> Result<()> {
        let named = is_credential_path(Path::new(requested), root)
            || requested
                .split_whitespace()
                .any(|word| is_credential_path(Path::new(word), root));
        if !named && !targets.iter().any(|path| is_credential_path(path, root)) {
            return Ok(());
        }
        let Some(policy) = &self.0 else {
            anyhow::bail!("Cannot read the credential file {requested}: nobody can be asked.");
        };
        policy
            .authorize(&ActionPlan::credential_read(requested, targets))
            .await
    }
}

/// Only the part inside the project counts: a project kept below a folder such
/// as `.aws` is not a credential store itself.
pub(in crate::tool) fn is_credential_path(path: &Path, root: &Path) -> bool {
    let inside = path.strip_prefix(root).unwrap_or(path);
    names_credentials(
        &inside
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_part_inside_the_project_counts() {
        let root = Path::new("/home/a/.aws/project");
        for (path, expected) in [
            ("/home/a/.aws/project/src/main.rs", false),
            ("/home/a/.aws/project/.env", true),
            ("/home/a/.aws/project/deploy/.ENV.production", true),
            ("/home/a/.aws/project/.env.example", false),
            ("/home/a/.aws/project/.ssh/config", true),
            ("src/environment.rs", false),
            ("certs/server.pem", true),
        ] {
            assert_eq!(
                is_credential_path(Path::new(path), root),
                expected,
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn a_credential_file_is_refused_when_nobody_can_be_asked() {
        let gate = CredentialGate::default();
        let root = Path::new("/project");
        assert!(gate.check(root, ".env", &[]).await.is_err());
        assert!(
            gate.check(root, "a.rs", &[Path::new("/project/a.rs")])
                .await
                .is_ok()
        );
    }
}
