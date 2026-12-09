//! The events of GitLab's webhooks that tools on merge requests read, with
//! the fields they use. Everything else is in [`Hook::payload`](super::Hook).
//! A field GitLab leaves out or sends as `null` reads as the type's default.

use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;

fn null<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// The event of a webhook request, by its `object_kind`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A merge request was opened, changed, approved, merged... (`Merge
    /// Request Hook`).
    MergeRequest(Box<MergeRequestEvent>),
    /// A comment (`Note Hook`).
    Note(Box<NoteEvent>),
    /// A pipeline changed status (`Pipeline Hook`).
    Pipeline(Box<PipelineEvent>),
    /// A push of a branch or a tag (`Push Hook`, `Tag Push Hook`).
    Push(Box<PushEvent>),
    /// Another kind: read [`Hook::payload`](super::Hook).
    Other,
}

/// Who did it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct User {
    /// The user's id.
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    /// The login.
    #[serde(default, deserialize_with = "null")]
    pub username: String,
    /// The display name.
    #[serde(default, deserialize_with = "null")]
    pub name: String,
}

/// The project of the event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Project {
    /// The project's id.
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    /// The full path, such as `group/project`.
    #[serde(default, deserialize_with = "null")]
    pub path_with_namespace: String,
    /// The project's page.
    #[serde(default, deserialize_with = "null")]
    pub web_url: String,
    /// The default branch.
    #[serde(default, deserialize_with = "null")]
    pub default_branch: String,
}

/// A label on a merge request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Label {
    /// The label's id.
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    /// The label, such as `lint::passed`.
    #[serde(default, deserialize_with = "null")]
    pub title: String,
}

/// A commit as hooks quote it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Commit {
    /// The sha.
    #[serde(default, deserialize_with = "null")]
    pub id: String,
    /// The first line of the message.
    #[serde(default, deserialize_with = "null")]
    pub title: String,
    /// The message.
    #[serde(default, deserialize_with = "null")]
    pub message: String,
    /// The commit's page.
    #[serde(default, deserialize_with = "null")]
    pub url: String,
}

/// A merge request as hooks describe it: `object_attributes` of a merge
/// request event, `merge_request` of a note or pipeline event (with fewer
/// fields).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct MergeRequestAttributes {
    /// The id across the instance.
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    /// The number in the project, as in `!7`.
    #[serde(default, deserialize_with = "null")]
    pub iid: u64,
    /// The title.
    #[serde(default, deserialize_with = "null")]
    pub title: String,
    /// `opened`, `closed`, `merged`, `locked`.
    #[serde(default, deserialize_with = "null")]
    pub state: String,
    /// What happened, in a merge request event: `open`, `close`, `reopen`,
    /// `update`, `approval`, `approved`, `unapproval`, `unapproved`,
    /// `merge`.
    #[serde(default, deserialize_with = "null")]
    pub action: String,
    /// The branch with the changes.
    #[serde(default, deserialize_with = "null")]
    pub source_branch: String,
    /// The branch it merges into.
    #[serde(default, deserialize_with = "null")]
    pub target_branch: String,
    /// The project of the source branch: another one for a fork.
    #[serde(default, deserialize_with = "null")]
    pub source_project_id: u64,
    /// The project it merges into.
    #[serde(default, deserialize_with = "null")]
    pub target_project_id: u64,
    /// The author's id.
    #[serde(default, deserialize_with = "null")]
    pub author_id: u64,
    /// A draft.
    #[serde(default, deserialize_with = "null")]
    pub draft: bool,
    /// Why it cannot be merged, or `mergeable`.
    #[serde(default, deserialize_with = "null")]
    pub detailed_merge_status: String,
    /// The merge request's page.
    #[serde(default, deserialize_with = "null")]
    pub url: String,
    /// The head before the push, in an `update` that added commits; `None`
    /// in any other.
    #[serde(default)]
    pub oldrev: Option<String>,
    /// The head commit.
    #[serde(default)]
    pub last_commit: Option<Commit>,
    /// The labels.
    #[serde(default, deserialize_with = "null")]
    pub labels: Vec<Label>,
    /// When it last changed, as GitLab writes it.
    #[serde(default, deserialize_with = "null")]
    pub updated_at: String,
}

impl MergeRequestAttributes {
    /// The head commit's sha, if the hook says it.
    pub fn head_sha(&self) -> Option<&str> {
        self.last_commit.as_ref().map(|c| c.id.as_str()).filter(|s| !s.is_empty())
    }
}

/// A field's value before and after, in [`MergeRequestEvent::changes`].
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Change {
    /// Before.
    #[serde(default)]
    pub previous: serde_json::Value,
    /// After.
    #[serde(default)]
    pub current: serde_json::Value,
}

/// A merge request event.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MergeRequestEvent {
    /// Who did it.
    #[serde(default, deserialize_with = "null")]
    pub user: User,
    /// The target project.
    #[serde(default, deserialize_with = "null")]
    pub project: Project,
    /// The merge request and what happened to it.
    #[serde(default, deserialize_with = "null")]
    pub object_attributes: MergeRequestAttributes,
    /// The labels.
    #[serde(default, deserialize_with = "null")]
    pub labels: Vec<Label>,
    /// The fields an `update` changed, by name: `labels`, `draft`,
    /// `title`...
    #[serde(default, deserialize_with = "null")]
    pub changes: BTreeMap<String, Change>,
    /// The reviewers.
    #[serde(default, deserialize_with = "null")]
    pub reviewers: Vec<User>,
}

impl MergeRequestEvent {
    /// The head may be a commit the tool has not checked: the merge request
    /// was opened, reopened, or commits were pushed to it.
    pub fn has_new_commits(&self) -> bool {
        let a = &self.object_attributes;
        match a.action.as_str() {
            "open" | "reopen" => true,
            "update" => a.oldrev.as_deref().is_some_and(|s| !s.is_empty()),
            _ => false,
        }
    }

    /// The `update` changed `field`.
    pub fn changed(&self, field: &str) -> bool {
        self.changes.contains_key(field)
    }
}

/// The note of a note event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct NoteAttributes {
    /// The note's id.
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    /// What it says.
    #[serde(default, deserialize_with = "null")]
    pub note: String,
    /// What it is on: `MergeRequest`, `Commit`, `Issue`, `Snippet`.
    #[serde(default, deserialize_with = "null")]
    pub noteable_type: String,
    /// The author's id.
    #[serde(default, deserialize_with = "null")]
    pub author_id: u64,
    /// GitLab wrote it.
    #[serde(default, deserialize_with = "null")]
    pub system: bool,
    /// `create` or `update`.
    #[serde(default, deserialize_with = "null")]
    pub action: String,
    /// The thread it is in.
    #[serde(default, deserialize_with = "null")]
    pub discussion_id: String,
    /// `DiffNote` on a line of the diff, `DiscussionNote` in a thread,
    /// empty for a plain comment.
    #[serde(default, rename = "type", deserialize_with = "null")]
    pub note_type: String,
    /// The note's link.
    #[serde(default, deserialize_with = "null")]
    pub url: String,
}

/// A note event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct NoteEvent {
    /// Who wrote it.
    #[serde(default, deserialize_with = "null")]
    pub user: User,
    /// The project.
    #[serde(default, deserialize_with = "null")]
    pub project: Project,
    /// The note.
    #[serde(default, deserialize_with = "null")]
    pub object_attributes: NoteAttributes,
    /// The merge request, for a note on one.
    #[serde(default)]
    pub merge_request: Option<MergeRequestAttributes>,
}

impl NoteEvent {
    /// The merge request the note is on, if it is on one.
    pub fn on_merge_request(&self) -> Option<&MergeRequestAttributes> {
        self.merge_request.as_ref().filter(|_| self.object_attributes.noteable_type == "MergeRequest")
    }
}

/// The pipeline of a pipeline event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PipelineAttributes {
    /// The pipeline's id.
    #[serde(default, deserialize_with = "null")]
    pub id: u64,
    /// The number in the project.
    #[serde(default, deserialize_with = "null")]
    pub iid: u64,
    /// The branch or tag; `refs/merge-requests/7/head` and the like for a
    /// merge request pipeline.
    #[serde(default, rename = "ref", deserialize_with = "null")]
    pub git_ref: String,
    /// `git_ref` is a tag.
    #[serde(default, deserialize_with = "null")]
    pub tag: bool,
    /// The commit.
    #[serde(default, deserialize_with = "null")]
    pub sha: String,
    /// `push`, `merge_request_event`, `schedule`, `web`...
    #[serde(default, deserialize_with = "null")]
    pub source: String,
    /// `created`, `pending`, `running`, `success`, `failed`, `canceled`,
    /// `skipped`, `manual`...
    #[serde(default, deserialize_with = "null")]
    pub status: String,
    /// The pipeline's page.
    #[serde(default, deserialize_with = "null")]
    pub url: String,
}

/// A pipeline event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PipelineEvent {
    /// Who ran it.
    #[serde(default, deserialize_with = "null")]
    pub user: User,
    /// The project.
    #[serde(default, deserialize_with = "null")]
    pub project: Project,
    /// The pipeline.
    #[serde(default, deserialize_with = "null")]
    pub object_attributes: PipelineAttributes,
    /// The merge request, for a merge request pipeline.
    #[serde(default)]
    pub merge_request: Option<MergeRequestAttributes>,
    /// The commit.
    #[serde(default)]
    pub commit: Option<Commit>,
}

/// A commit of a push.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PushCommit {
    /// The sha.
    #[serde(default, deserialize_with = "null")]
    pub id: String,
    /// The first line of the message.
    #[serde(default, deserialize_with = "null")]
    pub title: String,
    /// The message.
    #[serde(default, deserialize_with = "null")]
    pub message: String,
    /// The commit's page.
    #[serde(default, deserialize_with = "null")]
    pub url: String,
    /// Files added.
    #[serde(default, deserialize_with = "null")]
    pub added: Vec<String>,
    /// Files changed.
    #[serde(default, deserialize_with = "null")]
    pub modified: Vec<String>,
    /// Files removed.
    #[serde(default, deserialize_with = "null")]
    pub removed: Vec<String>,
}

/// A push of a branch or a tag.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PushEvent {
    /// `push` or `tag_push`.
    #[serde(default, deserialize_with = "null")]
    pub object_kind: String,
    /// The ref before; zeros for a new one.
    #[serde(default, deserialize_with = "null")]
    pub before: String,
    /// The ref after; zeros for a deleted one.
    #[serde(default, deserialize_with = "null")]
    pub after: String,
    /// `refs/heads/...` or `refs/tags/...`.
    #[serde(default, rename = "ref", deserialize_with = "null")]
    pub git_ref: String,
    /// The pusher's id.
    #[serde(default, deserialize_with = "null")]
    pub user_id: u64,
    /// The pusher's login.
    #[serde(default, deserialize_with = "null")]
    pub user_username: String,
    /// The project's id.
    #[serde(default, deserialize_with = "null")]
    pub project_id: u64,
    /// The project.
    #[serde(default, deserialize_with = "null")]
    pub project: Project,
    /// The newest commits, up to 20.
    #[serde(default, deserialize_with = "null")]
    pub commits: Vec<PushCommit>,
    /// How many commits the push brought, all of them.
    #[serde(default, deserialize_with = "null")]
    pub total_commits_count: u64,
}

fn zeros(sha: &str) -> bool {
    !sha.is_empty() && sha.bytes().all(|b| b == b'0')
}

impl PushEvent {
    /// The branch pushed, if it is a branch.
    pub fn branch(&self) -> Option<&str> {
        self.git_ref.strip_prefix("refs/heads/")
    }

    /// The tag pushed, if it is a tag.
    pub fn tag(&self) -> Option<&str> {
        self.git_ref.strip_prefix("refs/tags/")
    }

    /// The push created the ref.
    pub fn created(&self) -> bool {
        zeros(&self.before)
    }

    /// The push deleted the ref.
    pub fn deleted(&self) -> bool {
        zeros(&self.after)
    }
}
