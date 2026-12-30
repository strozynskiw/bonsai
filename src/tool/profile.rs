//! Canonical built-in tool profile descriptors.

use super::{ParallelPolicy, ToolEffectPolicy};

const ABSENT: u8 = u8::MAX;

/// A registry surface assembled from the canonical descriptor table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolProfile {
    Coding,
    Planning,
    Smol,
    BuiltinSubagent,
    CustomSubagent,
}

impl ToolProfile {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 5] = [
        Self::Coding,
        Self::Planning,
        Self::Smol,
        Self::BuiltinSubagent,
        Self::CustomSubagent,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Coding => 0,
            Self::Planning => 1,
            Self::Smol => 2,
            Self::BuiltinSubagent => 3,
            Self::CustomSubagent => 4,
        }
    }
}

/// Construction key used by bootstrap to bind a descriptor to a live tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ToolFactoryKey {
    ProjectInfo,
    Read,
    Write,
    ApplyPatch,
    Edit,
    Bash,
    Terminal,
    Glob,
    Grep,
    SymbolSearch,
    Git,
    ReadRegion,
    ReadSymbol,
    Skill,
    Agent,
    TodoWrite,
    SetSessionTitle,
    Tasks,
    Peers,
    Question,
    StartNewPlan,
    MemoryWrite,
    WebFetch,
    WebSearch,
    PlanReplaceDraft,
    PlanPatchSection,
    PlanTasks,
    PlanFindings,
    #[cfg(unix)]
    ReadDocs,
    Recall,
}

/// Registration seam relative to dynamically discovered extension tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistrationStage {
    Standard,
    AfterExtensions,
}

/// Static capability and ordering contract for one built-in tool.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ToolDescriptor {
    /// Stable table identity; never reuse an ordinal for a different tool.
    pub(crate) ordinal: u16,
    pub(crate) factory: ToolFactoryKey,
    pub(crate) name: &'static str,
    /// Authorization/mutation boundary enforced by the tool implementation.
    pub(crate) effect: ToolEffectPolicy,
    /// Batching/access classification consumed by the agent coordinator.
    pub(crate) parallel: ParallelPolicy,
    orders: [u8; 5],
    optional: [bool; 5],
    pub(crate) stage: RegistrationStage,
}

impl ToolDescriptor {
    pub(crate) const fn order(self, profile: ToolProfile) -> Option<u8> {
        let order = self.orders[profile.index()];
        if order == ABSENT { None } else { Some(order) }
    }

    pub(crate) const fn optional(self, profile: ToolProfile) -> bool {
        self.optional[profile.index()]
    }
}

use ParallelPolicy::{AlwaysSafe, PathScoped, Serialized};
use RegistrationStage::{AfterExtensions, Standard};
use ToolEffectPolicy::{Delegated, LocalState, ReadOnly, SelfAuthorized};
use ToolFactoryKey::*;

/// Canonical built-in tool catalog. Profile-specific ordinals preserve the
/// existing provider-wire order even where historical profiles differ.
///
/// Retired ordinals (never reuse): 10–14 (`definition`, `references`,
/// `hover`, `workspace_symbol`, `rename_symbol`; removed in #243), 20
/// (`diagnostics`; retired with the full harness), 30, 31, 33–39 and 41–44
/// (granular `plan_*` tools folded into `plan_patch_section`, `plan_tasks` and
/// `plan_findings` in #244).
pub(crate) const TOOL_DESCRIPTORS: &[ToolDescriptor] = &[
    ToolDescriptor {
        ordinal: 0,
        factory: ProjectInfo,
        name: "project_info",
        effect: ReadOnly,
        parallel: AlwaysSafe,
        orders: [ABSENT, 0, ABSENT, 0, 0],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 1,
        factory: Read,
        name: "read",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [1, 1, 0, 1, 1],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 2,
        factory: Write,
        name: "write",
        effect: SelfAuthorized,
        parallel: PathScoped,
        orders: [12, ABSENT, 1, ABSENT, 12],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 3,
        factory: ApplyPatch,
        name: "apply_patch",
        effect: SelfAuthorized,
        parallel: Serialized,
        orders: [ABSENT, ABSENT, ABSENT, ABSENT, 13],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 4,
        factory: Edit,
        name: "edit",
        effect: SelfAuthorized,
        parallel: PathScoped,
        orders: [14, ABSENT, 2, ABSENT, 14],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 5,
        factory: Bash,
        name: "bash",
        effect: SelfAuthorized,
        parallel: Serialized,
        orders: [15, 12, 3, ABSENT, 15],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 6,
        factory: Terminal,
        name: "terminal",
        effect: LocalState,
        parallel: Serialized,
        orders: [16, ABSENT, 4, ABSENT, 16],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 7,
        factory: Glob,
        name: "glob",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [2, 2, ABSENT, 2, 2],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 8,
        factory: Grep,
        name: "grep",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [3, 3, ABSENT, 3, 3],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 9,
        factory: SymbolSearch,
        name: "symbol_search",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [ABSENT, 4, ABSENT, 4, 4],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 15,
        factory: Git,
        name: "git",
        effect: ReadOnly,
        parallel: AlwaysSafe,
        orders: [ABSENT, 9, ABSENT, 9, 9],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 16,
        factory: ReadRegion,
        name: "read_region",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [ABSENT, 10, ABSENT, 10, 10],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 17,
        factory: ReadSymbol,
        name: "read_symbol",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [ABSENT, 11, ABSENT, 11, 11],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 18,
        factory: Skill,
        name: "skill",
        effect: ReadOnly,
        parallel: AlwaysSafe,
        orders: [18, 14, 7, 18, 18],
        optional: [false, false, true, false, false],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 19,
        factory: Agent,
        name: "agent",
        effect: Delegated,
        parallel: Serialized,
        orders: [19, 15, ABSENT, ABSENT, ABSENT],
        optional: [true, true, false, false, false],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 21,
        factory: TodoWrite,
        name: "todowrite",
        effect: LocalState,
        parallel: Serialized,
        orders: [21, ABSENT, 5, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 22,
        factory: SetSessionTitle,
        name: "set_session_title",
        effect: LocalState,
        parallel: Serialized,
        orders: [22, ABSENT, 6, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 23,
        factory: Tasks,
        name: "tasks",
        effect: LocalState,
        parallel: Serialized,
        orders: [23, ABSENT, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 24,
        factory: Peers,
        name: "peers",
        effect: LocalState,
        parallel: Serialized,
        orders: [24, ABSENT, ABSENT, ABSENT, ABSENT],
        optional: [true, false, false, false, false],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 25,
        factory: Question,
        name: "question",
        effect: LocalState,
        parallel: Serialized,
        orders: [25, 13, ABSENT, 19, 19],
        optional: [false; 5],
        stage: Standard,
    },
    // Coding-only: the lever a coding turn uses to start fresh planning work on
    // the plan canvas. Absent from the planning profile and from subagents/smol.
    ToolDescriptor {
        ordinal: 46,
        factory: StartNewPlan,
        name: "start_new_plan",
        effect: LocalState,
        parallel: Serialized,
        orders: [30, ABSENT, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 26,
        factory: MemoryWrite,
        name: "memory_write",
        effect: LocalState,
        parallel: Serialized,
        orders: [26, 34, ABSENT, ABSENT, ABSENT],
        optional: [true, true, false, false, false],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 27,
        factory: WebFetch,
        name: "webfetch",
        effect: SelfAuthorized,
        parallel: AlwaysSafe,
        orders: [27, 32, ABSENT, ABSENT, 20],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 28,
        factory: WebSearch,
        name: "websearch",
        effect: SelfAuthorized,
        parallel: AlwaysSafe,
        orders: [28, 33, ABSENT, ABSENT, ABSENT],
        optional: [true, true, false, false, false],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 29,
        factory: PlanReplaceDraft,
        name: "plan_replace_draft",
        effect: LocalState,
        parallel: Serialized,
        orders: [ABSENT, 16, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 32,
        factory: PlanPatchSection,
        name: "plan_patch_section",
        effect: LocalState,
        parallel: Serialized,
        orders: [ABSENT, 17, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 47,
        factory: PlanTasks,
        name: "plan_tasks",
        effect: LocalState,
        parallel: Serialized,
        orders: [ABSENT, 18, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 48,
        factory: PlanFindings,
        name: "plan_findings",
        effect: LocalState,
        parallel: Serialized,
        orders: [ABSENT, 19, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    #[cfg(unix)]
    ToolDescriptor {
        ordinal: 49,
        factory: ReadDocs,
        name: "read_docs",
        effect: ReadOnly,
        parallel: PathScoped,
        orders: [ABSENT, 20, ABSENT, ABSENT, ABSENT],
        optional: [false; 5],
        stage: Standard,
    },
    ToolDescriptor {
        ordinal: 45,
        factory: Recall,
        name: "recall",
        effect: LocalState,
        parallel: Serialized,
        orders: [29, 35, ABSENT, ABSENT, ABSENT],
        optional: [true, true, false, false, false],
        stage: AfterExtensions,
    },
];

pub(crate) fn descriptors_for(
    profile: ToolProfile,
    stage: RegistrationStage,
) -> Vec<&'static ToolDescriptor> {
    let mut descriptors: Vec<_> = TOOL_DESCRIPTORS
        .iter()
        .filter(|descriptor| descriptor.stage == stage && descriptor.order(profile).is_some())
        .collect();
    descriptors.sort_by_key(|descriptor| (descriptor.order(profile), descriptor.ordinal));
    descriptors
}

pub(crate) fn descriptor_for(profile: ToolProfile, name: &str) -> Option<&'static ToolDescriptor> {
    TOOL_DESCRIPTORS
        .iter()
        .find(|descriptor| descriptor.name == name && descriptor.order(profile).is_some())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn descriptors_have_stable_unique_ordinals_and_profile_orders() {
        let mut ordinals = HashSet::new();
        let mut factories = HashSet::new();
        let mut names = HashSet::new();
        for descriptor in TOOL_DESCRIPTORS {
            assert!(ordinals.insert(descriptor.ordinal));
            assert!(factories.insert(descriptor.factory));
            assert!(names.insert(descriptor.name));
            assert!(
                ToolProfile::ALL
                    .into_iter()
                    .any(|profile| descriptor.order(profile).is_some())
            );
        }

        for profile in ToolProfile::ALL {
            let descriptors = descriptors_for(profile, Standard)
                .into_iter()
                .chain(descriptors_for(profile, AfterExtensions));
            let mut orders = HashSet::new();
            let mut profile_names = HashSet::new();
            for descriptor in descriptors {
                assert!(orders.insert(descriptor.order(profile).unwrap()));
                assert!(profile_names.insert(descriptor.name));
            }
        }
    }

    #[test]
    fn coding_and_sub_lanes_share_the_read_only_schema_prefix() {
        let names = |profile| {
            descriptors_for(profile, Standard)
                .into_iter()
                .map(|descriptor| descriptor.name)
                .collect::<Vec<_>>()
        };
        let coding = names(ToolProfile::Coding);
        let planning = names(ToolProfile::Planning);
        let builtin_subagent = names(ToolProfile::BuiltinSubagent);
        let custom_subagent = names(ToolProfile::CustomSubagent);

        assert_eq!(&coding[..3], ["read", "glob", "grep"]);
        assert_eq!(&planning[1..4], &coding[..3]);
        assert_eq!(&builtin_subagent[1..4], &coding[..3]);
        assert_eq!(&custom_subagent[1..4], &coding[..3]);
    }
}
