//! Reads the approval rules of a merge request the way a gate bot sees them:
//! the bot's own CODEOWNERS section is the seal it gives last; every other
//! rule must be met before the bot acts.

use crate::gitlab::{ApprovalRule, ApprovalState, MergeRequest};

/// The approval rules of a merge request, read for one bot.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    /// The approval state of the merge request.
    pub state: ApprovalState,
    /// The user of the bot's token, whose approval is the seal.
    pub bot: String,
    /// The CODEOWNERS section of the seal. Empty: the section whose only
    /// eligible approver is the bot. By name, the section may have more
    /// approvers (a break-glass group) and still be the seal's.
    pub section: String,
}

/// Names compared as GitLab compares usernames: in any case.
fn same(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

impl Rules {
    /// The rule is the seal's.
    fn is_seal(&self, rule: &ApprovalRule) -> bool {
        if !self.section.is_empty() {
            return same(&rule.section, &self.section);
        }
        matches!(rule.eligible_approvers.as_slice(), [only] if same(&only.username, &self.bot))
    }

    /// The bot's own seal is on the merge request, the one it can withdraw.
    pub fn approved_by_bot(&self) -> bool {
        self.approved_by(&self.bot)
    }

    /// The bot approved. A rule of the seal's section met by another
    /// approver of the section is not the seal: the bot still judges.
    pub fn sealed(&self) -> bool {
        self.approved_by_bot()
    }

    /// The user approved a rule of the merge request.
    pub fn approved_by(&self, user: &str) -> bool {
        self.state.rules.iter().any(|r| r.approved_by.iter().any(|u| same(&u.username, user)))
    }

    /// Names an approval rule other than the seal's that is not met.
    pub fn waiting_for(&self) -> Option<String> {
        let rule = self.state.rules.iter().find(|r| !r.approved && r.approvals_required != 0 && !self.is_seal(r))?;
        let name = if !rule.section.is_empty() && rule.section != "codeowners" {
            format!("[{}] {}", rule.section, rule.name)
        } else {
            rule.name.clone()
        };
        Some(format!("waiting for the approval rule {name}"))
    }

    /// The people who approved a rule of any of the sections: approvers not
    /// in `bots` (the bot itself always counts as one).
    pub fn reviewers(&self, sections: &[&str], bots: &[&str]) -> Vec<String> {
        let is_bot = |u: &str| same(u, &self.bot) || bots.iter().any(|b| same(b, u));
        let mut people: Vec<String> = Vec::new();
        for rule in self.state.rules.iter().filter(|r| sections.contains(&r.section.as_str())) {
            for u in &rule.approved_by {
                if !is_bot(&u.username) && !people.contains(&u.username) {
                    people.push(u.username.clone());
                }
            }
        }
        people
    }
}

/// Says why a merge request is not to be acted on at `sha`.
pub fn not_actionable(mr: &MergeRequest, sha: &str) -> Option<String> {
    if mr.state != "opened" {
        Some(format!("state {}", mr.state))
    } else if mr.draft {
        Some("draft".into())
    } else if mr.sha != sha {
        Some(format!("head moved to {}", mr.sha))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitlab::User;

    const BOT: &str = "gate-bot"; // its approval is the seal
    const BREAK_GLASS: &str = "breakglass";

    fn user(name: &str) -> User {
        User { id: 0, username: name.into() }
    }

    fn rule(name: &str, rule_type: &str, section: &str) -> ApprovalRule {
        ApprovalRule {
            name: name.into(),
            rule_type: rule_type.into(),
            section: section.into(),
            approvals_required: 1,
            ..Default::default()
        }
    }

    fn state(default_by: &str, bot_approved: bool) -> ApprovalState {
        let mut s = ApprovalState {
            rules: vec![
                ApprovalRule {
                    approved: true,
                    approved_by: vec![user("lead")],
                    ..rule("All Members", "any_approver", "")
                },
                ApprovalRule { approved: !default_by.is_empty(), ..rule("*", "code_owner", "default") },
                ApprovalRule { eligible_approvers: vec![user(BOT)], ..rule("tst/topics/", "code_owner", "gate") },
            ],
        };
        if !default_by.is_empty() {
            s.rules[1].approved_by = vec![user(default_by)];
        }
        if bot_approved {
            s.rules[2].approved = true;
            s.rules[2].approved_by = vec![user(BOT)];
        }
        s
    }

    /// Gives the seal's section a second approver.
    fn with_break_glass(mut s: ApprovalState) -> ApprovalState {
        s.rules[2].eligible_approvers.push(user(BREAK_GLASS));
        s
    }

    fn rules(state: ApprovalState, section: &str) -> Rules {
        Rules { state, bot: BOT.into(), section: section.into() }
    }

    #[test]
    fn rules_as_the_bot_reads_them() {
        let r = rules(state("", false), "");
        assert_eq!(r.waiting_for().as_deref(), Some("waiting for the approval rule [default] *"));
        assert!(!r.approved_by_bot() && !r.sealed());

        let r = rules(state("linter-bot", false), "");
        assert_eq!(r.waiting_for(), None, "all but the bot");
        assert!(r.reviewers(&["default"], &["linter-bot"]).is_empty(), "the linter is no reviewer");

        let r = rules(state("alice", true), "");
        assert!(r.approved_by_bot() && r.sealed());
        assert_eq!(r.reviewers(&["default"], &[]), ["alice"]);
        assert!(r.approved_by("Alice") && !r.approved_by("bob"));
    }

    #[test]
    fn reviewers_of_several_sections() {
        let mut s = state("", false);
        s.rules.push(ApprovalRule {
            approved: true,
            approved_by: vec![user("alice")],
            ..rule("tst/topics/*.tf.yaml", "code_owner", "topics_bot")
        });
        s.rules.push(ApprovalRule {
            approved: true,
            approved_by: vec![user("lead")],
            ..rule("tst/topics/pg.tf.yaml", "code_owner", "topics_team")
        });
        // The approval in topics_bot, not the lead's in topics_team.
        assert_eq!(rules(s, "").reviewers(&["default", "topics_bot"], &[]), ["alice"]);
    }

    #[test]
    fn the_seal_by_section() {
        let r = rules(with_break_glass(state("linter-bot", false)), "gate");
        assert!(r.waiting_for().is_none() && !r.sealed(), "the seal's section with two approvers, by name");

        let r = rules(with_break_glass(state("linter-bot", false)), "");
        assert_eq!(
            r.waiting_for().as_deref(),
            Some("waiting for the approval rule [gate] tst/topics/"),
            "by its only approver, a second one hides the seal"
        );

        let mut s = with_break_glass(state("linter-bot", false));
        s.rules[2].approved = true;
        s.rules[2].approved_by = vec![user(BREAK_GLASS)];
        let r = rules(s, "Gate");
        assert!(
            !r.sealed() && r.waiting_for().is_none(),
            "another approver met the seal's section: the bot's to judge"
        );

        let r = rules(state("linter-bot", false), "default");
        assert!(r.waiting_for().is_some(), "another section named the seal's: the real seal is waited for");
    }

    /// A rule of the plain CODEOWNERS section is named without it.
    #[test]
    fn waiting_for_without_a_section() {
        let s = ApprovalState { rules: vec![rule("*", "code_owner", "codeowners")] };
        assert_eq!(rules(s, "").waiting_for().as_deref(), Some("waiting for the approval rule *"));
    }

    #[test]
    fn not_actionable_says_why() {
        let mr = |state: &str, draft: bool, sha: &str| MergeRequest {
            state: state.into(),
            draft,
            sha: sha.into(),
            ..Default::default()
        };
        assert_eq!(not_actionable(&mr("opened", false, "a"), "a"), None);
        assert_eq!(not_actionable(&mr("merged", false, "a"), "a").as_deref(), Some("state merged"));
        assert_eq!(not_actionable(&mr("opened", true, "a"), "a").as_deref(), Some("draft"));
        assert_eq!(not_actionable(&mr("opened", false, "b"), "a").as_deref(), Some("head moved to b"));
        // Conflicts are the caller's to weigh.
        let conflicted =
            MergeRequest { has_conflicts: true, detailed_merge_status: "conflict".into(), ..mr("opened", false, "a") };
        assert_eq!(not_actionable(&conflicted, "a"), None);
    }
}
