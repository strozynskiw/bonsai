//! Row model for the **skills manager** modal (`/skills`): a snapshot of every
//! skill the project knows about — user (project/global) skills plus the
//! built-ins with their per-project disposition — annotated with whether each
//! has been loaded into the conversation this session and whether it can be
//! toggled off. Pure data + the builder here; rendering lives in
//! `crate::tui::widgets::modal::skill_manager`, disk I/O and load-into-context
//! in `crate::tui::runtime_actions`.
//!
//! Mirrors [`crate::tui::agent_composer::browser_rows`]: the modal snapshots
//! owned rows at open time and never re-locks the agent per frame.

use std::collections::BTreeSet;

use crate::resource::builtin::builtin_skill_defs;
use crate::resource::skill::{BuiltinSkillState, SkillRegistry};

/// Where a row's skill comes from and, for built-ins, its current disposition.
/// Drives the status tag and whether the row is toggleable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillRowKind {
    /// A project-local skill (`.bonsai/skills/` etc.).
    Project,
    /// A skill from the global `~/.bonsai/skills` dir.
    Global,
    /// A built-in, with its per-project state.
    Builtin(BuiltinSkillState),
}
impl SkillRowKind {
    /// The lowercase status word shown in the list and detail pane.
    pub(crate) fn label(self) -> &'static str {
        match self {
            SkillRowKind::Project => "project",
            SkillRowKind::Global => "global",
            SkillRowKind::Builtin(state) => state.label(),
        }
    }

    /// Whether a row of this kind is advertised to the model right now (in the
    /// prompt index / loadable via the `skill` tool). Only user skills and
    /// active built-ins are.
    pub(crate) fn is_advertised(self) -> bool {
        !matches!(
            self,
            SkillRowKind::Builtin(
                BuiltinSkillState::Inactive
                    | BuiltinSkillState::Disabled
                    | BuiltinSkillState::Shadowed
            )
        )
    }
}

/// One row in the skills manager — an owned snapshot, safe to hold in modal
/// state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillRow {
    pub name: String,
    pub description: String,
    pub kind: SkillRowKind,
    /// Loaded into the conversation this session (via the `skill` tool or
    /// `/skill`).
    pub loaded: bool,
    /// True when Space can flip the skill's persistent on/off state. Every
    /// skill is toggleable: user skills through their scope's `.disabled` list
    /// (`<project>/.bonsai/skills/.disabled` or `<home>/skills/.disabled`) and
    /// built-ins through the project list.
    pub disablable: bool,
    /// Currently disabled for good by a `.disabled` list.
    pub disabled: bool,
    /// How to activate it, when the built-in is inactive; empty otherwise.
    pub activation_hint: String,
    /// A short human source label for the detail pane (`built-in`, or the path).
    pub source: String,
    /// The full SKILL.md body, for the review pane.
    pub body: String,
}

/// Snapshot the registry into manager rows: user (project/global) skills first,
/// then every built-in with its disposition. `loaded` names mark rows whose body
/// is already in the conversation. Built-in bodies are resolved from the
/// embedded set so an inactive/disabled built-in is still reviewable, and
/// `.disabled` user skills stay listed (flagged `disabled`) so Space can turn
/// them back on.
pub(crate) fn skill_rows(registry: &SkillRegistry, loaded: &BTreeSet<String>) -> Vec<SkillRow> {
    let builtin_bodies: std::collections::BTreeMap<String, String> = builtin_skill_defs()
        .into_iter()
        .map(|(def, _)| (def.name, def.body))
        .collect();

    let mut rows = Vec::new();
    let user_rows = registry
        .user_skills()
        .map(|skill| (skill, false))
        .chain(registry.disabled_user_skills().map(|skill| (skill, true)));
    for (skill, disabled) in user_rows {
        rows.push(SkillRow {
            name: skill.name.clone(),
            description: skill.description.clone(),
            kind: if skill.is_global() {
                SkillRowKind::Global
            } else {
                SkillRowKind::Project
            },
            loaded: loaded.contains(&skill.name),
            disablable: true,
            disabled,
            activation_hint: String::new(),
            source: skill.source_path.display().to_string(),
            body: skill.body.clone(),
        });
    }
    // Keep each user's row in place when Space toggles its status.
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    for status in registry.builtin_status() {
        rows.push(SkillRow {
            name: status.name.clone(),
            description: status.description.clone(),
            kind: SkillRowKind::Builtin(status.state),
            loaded: loaded.contains(&status.name),
            disablable: status.state != BuiltinSkillState::Shadowed,
            disabled: status.state == BuiltinSkillState::Disabled,
            activation_hint: status.activation_hint.clone(),
            source: "built-in".to_string(),
            body: builtin_bodies
                .get(&status.name)
                .cloned()
                .unwrap_or_default(),
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn find<'a>(rows: &'a [SkillRow], name: &str) -> &'a SkillRow {
        rows.iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("no row for '{name}'"))
    }

    #[test]
    fn rows_cover_user_skills_and_all_builtins() {
        let root = tempfile::TempDir::new().unwrap();
        let home = tempfile::TempDir::new().unwrap();
        write(
            &root.path().join(".bonsai/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Ship it\n---\nrun deploy",
        );
        let registry = SkillRegistry::load_from(root.path(), home.path());

        let loaded = BTreeSet::from(["deploy".to_string()]);
        let rows = skill_rows(&registry, &loaded);

        // The user skill: project, loaded, toggleable via `.disabled`, carries
        // its body.
        let deploy = find(&rows, "deploy");
        assert_eq!(deploy.kind, SkillRowKind::Project);
        assert!(deploy.loaded);
        assert!(deploy.disablable);
        assert!(!deploy.disabled);
        assert_eq!(deploy.body, "run deploy");

        // Every built-in is active without any project marker: toggleable,
        // advertised, and reviewable with its resolved body.
        for name in crate::resource::builtin::ALWAYS_ACTIVE_BUILTINS {
            let row = find(&rows, name);
            assert_eq!(row.kind, SkillRowKind::Builtin(BuiltinSkillState::Active));
            assert!(row.disablable);
            assert!(!row.disabled);
            assert!(row.kind.is_advertised());
            assert!(!row.loaded);
            assert!(!row.body.is_empty(), "built-in body resolved");
        }
    }

    #[test]
    fn disabled_builtin_row_reflects_state() {
        let root = tempfile::TempDir::new().unwrap();
        let home = tempfile::TempDir::new().unwrap();
        write(&root.path().join(".bonsai/skills/.disabled"), "customize\n");
        let registry = SkillRegistry::load_from(root.path(), home.path());

        let rows = skill_rows(&registry, &BTreeSet::new());
        let customize = find(&rows, "customize");
        assert_eq!(
            customize.kind,
            SkillRowKind::Builtin(BuiltinSkillState::Disabled)
        );
        assert!(customize.disabled);
        assert!(customize.disablable);
        // Reviewable even while disabled.
        assert!(!customize.body.is_empty());
    }
}
