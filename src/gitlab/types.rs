use serde::{Deserialize, Deserializer, Serialize};

/// GitLab sends `null` for many fields it has no value for; they read as the
/// type's default, as an absent field does.
fn null<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A GitLab account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    #[serde(default, deserialize_with = "null")]
    pub username: String,
}

/// The commits a merge request diff is computed from; a diff thread's
/// position quotes them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRefs {
    #[serde(default, deserialize_with = "null")]
    pub base_sha: String,
    #[serde(default, deserialize_with = "null")]
    pub head_sha: String,
    #[serde(default, deserialize_with = "null")]
    pub start_sha: String,
}

/// A CI pipeline, as a merge request or a list names it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pipeline {
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    #[serde(default, deserialize_with = "null")]
    pub sha: String,
    #[serde(default, deserialize_with = "null")]
    pub status: String,
}

/// The fields of a merge request that reviewing tools check.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequest {
    /// The numeric id of the merge request's project.
    #[serde(default, deserialize_with = "null")]
    pub project_id: u64,
    #[serde(default, deserialize_with = "null")]
    pub iid: u64,
    #[serde(default, deserialize_with = "null")]
    pub state: String,
    #[serde(default, deserialize_with = "null")]
    pub draft: bool,
    #[serde(default, deserialize_with = "null")]
    pub sha: String,
    #[serde(default, deserialize_with = "null")]
    pub target_branch: String,
    /// When the merge request last changed, as GitLab writes it (RFC 3339).
    #[serde(default, deserialize_with = "null")]
    pub updated_at: String,
    #[serde(default, deserialize_with = "null")]
    pub web_url: String,
    #[serde(default, deserialize_with = "null")]
    pub diff_refs: DiffRefs,
    #[serde(default)]
    pub head_pipeline: Option<Pipeline>,
    #[serde(default, deserialize_with = "null")]
    pub labels: Vec<String>,
    /// `approvals_syncing` while GitLab is still resetting the approvals
    /// after a push.
    #[serde(default, deserialize_with = "null")]
    pub detailed_merge_status: String,
    /// The source branch conflicts with the target branch, as of GitLab's
    /// last check (see [`MergeRequest::conflicts`]).
    #[serde(default, deserialize_with = "null")]
    pub has_conflicts: bool,
}

impl MergeRequest {
    /// GitLab checked the head commit and found that it conflicts with the
    /// target branch. While GitLab is still checking (after a push),
    /// `has_conflicts` may be the previous commit's, and does not count. A
    /// `detailed_merge_status` of `conflict` counts even with `has_conflicts`
    /// false: the list of merge requests shows a merge request whose target
    /// branch moved on (`merge_status` `cannot_be_merged_recheck`) so until
    /// GitLab checks it again, and only a GET of that one merge request makes
    /// it check.
    pub fn conflicts(&self) -> bool {
        match self.detailed_merge_status.as_str() {
            "unchecked" | "checking" | "preparing" => false,
            "conflict" => true,
            _ => self.has_conflicts,
        }
    }
}

/// One rule of the approval state: a CODEOWNERS section rule (`rule_type`
/// `code_owner`, `section` = the section name), "All Members" or a project
/// rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRule {
    #[serde(default, deserialize_with = "null")]
    pub name: String,
    #[serde(default, deserialize_with = "null")]
    pub rule_type: String,
    #[serde(default, deserialize_with = "null")]
    pub section: String,
    #[serde(default, deserialize_with = "null")]
    pub approvals_required: u32,
    #[serde(default, deserialize_with = "null")]
    pub approved: bool,
    #[serde(default, deserialize_with = "null")]
    pub approved_by: Vec<User>,
    #[serde(default, deserialize_with = "null")]
    pub eligible_approvers: Vec<User>,
}

/// The approval state of a merge request, rule by rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalState {
    #[serde(default, deserialize_with = "null")]
    pub rules: Vec<ApprovalRule>,
}

/// One changed file of a merge request; `diff` is its unified diff without
/// the headers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diff {
    #[serde(default, deserialize_with = "null")]
    pub old_path: String,
    #[serde(default, deserialize_with = "null")]
    pub new_path: String,
    #[serde(default, deserialize_with = "null")]
    pub diff: String,
    #[serde(default, deserialize_with = "null")]
    pub new_file: bool,
    #[serde(default, deserialize_with = "null")]
    pub deleted_file: bool,
}

/// A status of a commit: a CI job or an external status. A read fills
/// `status` (pending, running, success, failed, canceled or skipped);
/// [`Client::set_commit_status`](super::Client::set_commit_status) sends
/// `state`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitStatus {
    #[serde(default, deserialize_with = "null", skip_serializing_if = "is_zero")]
    pub id: u64,
    #[serde(default, deserialize_with = "null")]
    pub name: String,
    #[serde(default, deserialize_with = "null", skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, deserialize_with = "null", skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(default, deserialize_with = "null", skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, deserialize_with = "null", skip_serializing_if = "String::is_empty")]
    pub target_url: String,
    #[serde(default, deserialize_with = "null", skip_serializing_if = "is_zero")]
    pub pipeline_id: u64,
    #[serde(default, deserialize_with = "null")]
    pub r#ref: String,
    #[serde(default, deserialize_with = "null")]
    pub allow_failure: bool,
    #[serde(default, deserialize_with = "null")]
    pub author: User,
}

/// A comment on a merge request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    #[serde(default, deserialize_with = "null")]
    pub body: String,
    #[serde(default, deserialize_with = "null")]
    pub system: bool,
    #[serde(default, deserialize_with = "null")]
    pub author: User,
}

/// Places a diff thread on one line of the new side of a merge request diff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    #[serde(default, deserialize_with = "null")]
    pub base_sha: String,
    #[serde(default, deserialize_with = "null")]
    pub start_sha: String,
    #[serde(default, deserialize_with = "null")]
    pub head_sha: String,
    #[serde(default, deserialize_with = "null")]
    pub position_type: String,
    #[serde(default, deserialize_with = "null")]
    pub old_path: String,
    #[serde(default, deserialize_with = "null")]
    pub new_path: String,
    #[serde(default, deserialize_with = "null")]
    pub new_line: u32,
}

/// A thread on a merge request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discussion {
    #[serde(default, deserialize_with = "null")]
    pub id: String,
    #[serde(default, deserialize_with = "null")]
    pub notes: Vec<DiscussionNote>,
}

/// One note of a thread; the first one of a diff thread has its position.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscussionNote {
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    #[serde(default, deserialize_with = "null")]
    pub body: String,
    #[serde(default, deserialize_with = "null")]
    pub system: bool,
    #[serde(default, deserialize_with = "null")]
    pub author: User,
    #[serde(default, deserialize_with = "null")]
    pub resolved: bool,
    #[serde(default)]
    pub position: Option<Position>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts() {
        for (body, want) in [
            (r#"{"has_conflicts": true, "detailed_merge_status": "conflict"}"#, true),
            (r#"{"has_conflicts": false, "detailed_merge_status": "not_approved"}"#, false),
            // After a push GitLab checks again: has_conflicts may be the old commit's.
            (r#"{"has_conflicts": true, "detailed_merge_status": "unchecked"}"#, false),
            (r#"{"has_conflicts": true, "detailed_merge_status": "checking"}"#, false),
            (r#"{"has_conflicts": true, "detailed_merge_status": "preparing"}"#, false),
            // Another check fails first (GitLab names one), the conflict stands.
            (r#"{"has_conflicts": true, "detailed_merge_status": "not_approved"}"#, true),
            // The list of merge requests, after the target branch moved on
            // (merge_status cannot_be_merged_recheck): has_conflicts false,
            // the status still conflict.
            (
                r#"{"has_conflicts": false, "detailed_merge_status": "conflict", "merge_status": "cannot_be_merged_recheck"}"#,
                true,
            ),
        ] {
            let mr: MergeRequest = serde_json::from_str(body).unwrap();
            assert_eq!(mr.conflicts(), want, "{body}");
        }
    }

    #[test]
    fn null_reads_as_the_default() {
        let rule: ApprovalRule = serde_json::from_str(
            r#"{"name": "All Members", "section": null, "approved_by": null, "approvals_required": null}"#,
        )
        .unwrap();
        assert_eq!(rule.section, "");
        assert!(rule.approved_by.is_empty());
        assert_eq!(rule.approvals_required, 0);
        let mr: MergeRequest = serde_json::from_str(r#"{"head_pipeline": null, "labels": null}"#).unwrap();
        assert!(mr.head_pipeline.is_none() && mr.labels.is_empty());
    }
}
