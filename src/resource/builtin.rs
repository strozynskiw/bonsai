//! Skills compiled into the binary, mirroring the `models/builtin/`
//! pattern: each is a normal `SKILL.md` under `skills/builtin/<name>/` embedded
//! with `include_str!`, so it parses through the exact same frontmatter path as
//! on-disk skills and stays editable as plain markdown.
//!
//! Built-ins may carry an `activation:` rule (see
//! [`crate::resource::activation`]) scoping them to matching projects, but no
//! shipped built-in declares one: every built-in is a product skill about
//! configuring bonsai itself, which no project marker can predict, so each
//! rides every project's prompt prefix as one index line. They have the lowest
//! shadowing precedence: a project or global skill of the same name replaces
//! the built-in entirely.
//!
//! Adding a built-in = one new `skills/builtin/<name>/SKILL.md` + one entry in
//! [`BUILTIN_SKILL_SOURCES`]. The `all_builtins_parse_and_are_named_consistently`
//! test keeps the embedded set honest at CI time, and `resource::drift_tests`
//! holds the product skills' examples to the real config/catalog schemas.

use crate::resource::activation::ActivationRule;
use crate::resource::cap_body;
use crate::resource::discovery::Provenance;
use crate::resource::frontmatter::{Parsed, SkillFrontmatter, parse_frontmatter};
use crate::resource::skill::SkillDef;

/// An embedded skill source: its repo-relative path (used as the def's
/// `source_path` for display) and the raw `SKILL.md` content.
pub(crate) struct BuiltinSkillSource {
    pub path: &'static str,
    pub content: &'static str,
}

/// Every shipped built-in, which is also the always-active set: each omits an
/// `activation:` rule and rides every project's prompt prefix (one index line
/// each). They cover configuring bonsai itself — providers, themes, skills,
/// hooks — which can be asked from any project, so no file marker could gate
/// them. The invariant tests keep this list and the embedded set in sync
/// (test-only: no runtime code branches on this, the rule lives in each
/// skill's frontmatter).
#[cfg(test)]
pub(crate) const ALWAYS_ACTIVE_BUILTINS: &[&str] = &["customize", "provider-setup"];

/// Every skill shipped in the binary. Keep sorted by path.
pub(crate) const BUILTIN_SKILL_SOURCES: &[BuiltinSkillSource] = &[
    BuiltinSkillSource {
        path: "skills/builtin/customize/SKILL.md",
        content: include_str!("../../skills/builtin/customize/SKILL.md"),
    },
    BuiltinSkillSource {
        path: "skills/builtin/provider-setup/SKILL.md",
        content: include_str!("../../skills/builtin/provider-setup/SKILL.md"),
    },
];

/// Parse all embedded skills into defs plus their activation rules. A built-in
/// that fails to parse is a packaging bug: it is skipped with an error log
/// here and caught at CI time by the test below.
pub(crate) fn builtin_skill_defs() -> Vec<(SkillDef, Option<ActivationRule>)> {
    BUILTIN_SKILL_SOURCES
        .iter()
        .filter_map(|source| match parse_builtin(source) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                tracing::error!(path = source.path, error = %err, "malformed built-in skill");
                None
            }
        })
        .collect()
}

fn parse_builtin(
    source: &BuiltinSkillSource,
) -> anyhow::Result<(SkillDef, Option<ActivationRule>)> {
    let Parsed { frontmatter, body } = parse_frontmatter::<SkillFrontmatter>(source.content)?;
    frontmatter.validate_supported_capabilities()?;
    let (body, truncated) = cap_body(body);
    let def = SkillDef {
        name: frontmatter.name,
        description: frontmatter.description,
        body,
        source_path: source.path.into(),
        provenance: Provenance::Builtin,
        truncated,
    };
    Ok((def, frontmatter.activation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtins_parse_and_are_named_consistently() {
        let defs = builtin_skill_defs();
        assert_eq!(
            defs.len(),
            BUILTIN_SKILL_SOURCES.len(),
            "every embedded built-in must parse"
        );
        for (def, activation) in &defs {
            assert!(!def.description.is_empty());
            assert!(!def.body.trim().is_empty());
            assert!(
                !def.truncated,
                "built-in '{}' exceeds the body cap",
                def.name
            );
            // The frontmatter name must match the skills/builtin/<name>/ dir.
            let dir_name = def
                .source_path
                .parent()
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string();
            assert_eq!(def.name, dir_name, "name/path mismatch for a built-in");
            // Every built-in is unconditioned — a stray rule would quietly
            // hide "how do I configure bonsai" from most projects.
            assert!(
                activation.is_none(),
                "built-in '{}' must not declare activation",
                def.name
            );
            assert!(
                ALWAYS_ACTIVE_BUILTINS.contains(&def.name.as_str()),
                "a new built-in needs an ALWAYS_ACTIVE_BUILTINS entry"
            );
        }
    }

    #[test]
    fn every_builtin_is_always_active() {
        assert_eq!(builtin_skill_defs().len(), ALWAYS_ACTIVE_BUILTINS.len());
        assert!(
            builtin_skill_defs()
                .iter()
                .all(|(_, activation)| activation.is_none())
        );
    }
}
