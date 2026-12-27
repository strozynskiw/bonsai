//! `/permissions` — inspect and prune permission rules. The approval prompt's
//! "always/never for project / session" options are the primary way to *add*
//! rules; this command manages them. Bare `/permissions` opens the interactive
//! manager modal (search + delete); `list` and `remove <id>` are the scriptable
//! text forms parsed here.

use crate::approval_review::Review;
use crate::permissions::RuleView;
use crate::storage::AuthorizationDecisionRecord;

/// How many requests the reviewer looked at, and how many others, are listed.
const REVIEWED_DECISIONS: usize = 50;
const RECENT_DECISIONS: usize = 10;

pub(crate) const PERMISSIONS_USAGE: &str = "Usage: /permissions [list|remove <id>]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionsCommandRequest {
    /// Bare `/permissions` — open the interactive manager modal.
    Manage,
    /// `/permissions list` — print the rules as text (scriptable fallback).
    List,
    /// `/permissions remove <id>` — delete a persisted rule by id.
    Remove(i64),
}

pub(crate) fn parse_permissions_command(
    input: &str,
) -> std::result::Result<PermissionsCommandRequest, String> {
    let args = super::command_args(input, "/permissions", PERMISSIONS_USAGE)?;
    match args.as_slice() {
        [] => Ok(PermissionsCommandRequest::Manage),
        ["list"] => Ok(PermissionsCommandRequest::List),
        ["remove", id] => id
            .parse::<i64>()
            .map(PermissionsCommandRequest::Remove)
            .map_err(|_| format!("Invalid rule id '{id}'. {PERMISSIONS_USAGE}")),
        _ => Err(PERMISSIONS_USAGE.to_string()),
    }
}

/// Render the active rules: a one-line built-in summary, the custom command
/// rules in the order `check` walks them (session, then persisted
/// project/global), and built-in web-tool domain rules as a separate section.
/// `decisions` are the session's, newest first.
pub(crate) fn format_permission_rules(
    user_rules: &[RuleView],
    deny_floor: usize,
    defaults: usize,
    domain_rules: &[RuleView],
    decisions: &[AuthorizationDecisionRecord],
) -> String {
    let mut out = format!("Built-in: {deny_floor} hard-deny, {defaults} default rules.");
    if user_rules.is_empty() {
        out.push_str(
            "\nNo custom rules yet. Approve a command with \"always for project\" to add one.",
        );
    } else {
        out.push_str("\nCustom rules (priority order):");
        for rule in user_rules {
            append_rule_line(&mut out, rule);
        }
    }
    if domain_rules.is_empty() {
        out.push_str(
            "\nNo web domain rules yet. WebSearch and WebFetch ask before accessing a new domain.",
        );
    } else {
        out.push_str("\nWeb domains (WebSearch/WebFetch):");
        for rule in domain_rules {
            append_rule_line(&mut out, rule);
        }
    }
    out.push_str("\nRemove a persisted rule with /permissions remove <id>.");
    if decisions.is_empty() {
        out.push_str("\nNo authorization decisions recorded for this session yet.");
    } else {
        // Someone who checks what the reviewer let through needs all of it, not
        // only what is among the newest decisions.
        let (reviewed, others): (Vec<_>, Vec<_>) = decisions
            .iter()
            .partition(|decision| Review::is_audit_reason(&decision.reason));
        let shown = match reviewed.len() {
            all if all > REVIEWED_DECISIONS => format!("newest {REVIEWED_DECISIONS} of {all}"),
            _ => "newest first".to_owned(),
        };
        append_decisions(
            &mut out,
            &format!("Approval reviewer ({shown}):"),
            &reviewed,
            REVIEWED_DECISIONS,
        );
        append_decisions(
            &mut out,
            "Recent authorization decisions (newest first):",
            &others,
            RECENT_DECISIONS,
        );
    }
    out
}

fn append_decisions(
    out: &mut String,
    title: &str,
    decisions: &[&AuthorizationDecisionRecord],
    limit: usize,
) {
    if decisions.is_empty() {
        return;
    }
    out.push('\n');
    out.push_str(title);
    for decision in decisions.iter().take(limit) {
        append_decision_line(out, decision);
    }
}

fn append_decision_line(out: &mut String, decision: &AuthorizationDecisionRecord) {
    out.push_str(&format!(
        "\n  #{} {} {} [{}; {}; {}; autonomy={}; {}] {} — {}",
        decision.id,
        decision.decision,
        decision.surface,
        decision.risk_tier,
        decision.effects.join(","),
        decision.rule_source,
        decision.autonomy_level,
        decision.sandbox_posture,
        decision.subject,
        decision.reason,
    ));
}

pub(crate) fn append_rule_line(out: &mut String, rule: &RuleView) {
    let id = rule
        .id
        .map(|id| format!("#{id} "))
        .unwrap_or_else(|| "   ".to_string());
    out.push_str(&format!(
        "\n  {id}[{}] {} → {}",
        rule.source.label(),
        crate::permissions::display_permission_pattern(&rule.pattern),
        rule.permission.as_db_str(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Permission, RuleSource};

    #[test]
    fn parses_list_and_remove() {
        assert_eq!(
            parse_permissions_command("/permissions"),
            Ok(PermissionsCommandRequest::Manage)
        );
        assert_eq!(
            parse_permissions_command("/permissions list"),
            Ok(PermissionsCommandRequest::List)
        );
        assert_eq!(
            parse_permissions_command("/permissions remove 7"),
            Ok(PermissionsCommandRequest::Remove(7))
        );
        assert!(parse_permissions_command("/permissions remove nope").is_err());
        assert!(parse_permissions_command("/permissions bogus").is_err());
    }

    #[test]
    fn formats_empty_and_populated() {
        let empty = format_permission_rules(&[], 9, 70, &[], &[]);
        assert!(empty.contains("No custom rules"));
        assert!(empty.contains("No web domain rules"));

        let rules = vec![
            RuleView {
                source: RuleSource::Session,
                pattern: "make *".to_string(),
                permission: Permission::Allow,
                id: None,
            },
            RuleView {
                source: RuleSource::Project,
                pattern: "git push *".to_string(),
                permission: Permission::Allow,
                id: Some(3),
            },
        ];
        let domains = vec![RuleView {
            source: RuleSource::Project,
            pattern: "example.com".to_string(),
            permission: Permission::Allow,
            id: Some(8),
        }];
        let text = format_permission_rules(&rules, 9, 70, &domains, &[]);
        assert!(text.contains("9 hard-deny, 70 default"));
        assert!(text.contains("[session] make * → allow"));
        assert!(text.contains("#3 [project] git push * → allow"));
        assert!(text.contains("Web domains (WebSearch/WebFetch):"));
        assert!(text.contains("#8 [project] example.com → allow"));
    }

    #[test]
    fn reviewed_requests_show_their_reason_and_model() {
        let decision = |id: i64, reason: String| AuthorizationDecisionRecord {
            id,
            tool_call_id: None,
            surface: "bash".to_owned(),
            subject: format!("command {id}"),
            effects: vec!["code-execution".to_owned()],
            risk_tier: "low".to_owned(),
            rule_source: "fallback".to_owned(),
            autonomy_level: "ask".to_owned(),
            sandbox_posture: "disabled".to_owned(),
            decision: "allow".to_owned(),
            reason,
            created_at_ms: 0,
        };
        let plain: Vec<_> = (0..30)
            .map(|id| decision(100 - id, "user allowed once".to_owned()))
            .collect();
        let text = format_permission_rules(&[], 9, 70, &[], &plain);
        assert_eq!(text.matches("user allowed once").count(), RECENT_DECISIONS);
        assert!(!text.contains("Approval reviewer"));

        let mut decisions = plain;
        let asked = Review::handed_over("openai:mini", "writes a lot of files");
        decisions.push(decision(7, asked.audit_reason("user denied").into_owned()));
        let text = format_permission_rules(&[], 9, 70, &[], &decisions);
        let (reviewed, others) = text
            .split_once("Approval reviewer (newest first):")
            .and_then(|(_, lists)| lists.split_once("Recent authorization decisions"))
            .unwrap();
        assert!(reviewed.contains(
            "command 7 — approval reviewer asked the user · openai:mini · writes a lot of files · user denied"
        ));
        assert!(!others.contains("command 7"), "listed once");
        assert_eq!(
            others.matches("user allowed once").count(),
            RECENT_DECISIONS
        );

        let many: Vec<_> = (0..REVIEWED_DECISIONS as i64 + 3)
            .map(|id| decision(id, asked.audit_reason("user denied").into_owned()))
            .collect();
        let text = format_permission_rules(&[], 9, 70, &[], &many);
        assert!(text.contains("Approval reviewer (newest 50 of 53):"));
        assert!(!text.contains("Recent authorization decisions"));
    }
}
