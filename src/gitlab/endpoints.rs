use super::{
    ApprovalState, Client, CommitStatus, Diff, Discussion, Error, MergeRequest, Note, Pipeline, Position, User,
};
use crate::escape;
use serde::Deserialize;
use serde_json::{Value, json};

fn project_path(project: &str) -> String {
    format!("/projects/{}", escape::segment(project))
}

/// The API path of merge request `iid` of `project`.
pub fn merge_request_path(project: &str, iid: u64) -> String {
    format!("{}/merge_requests/{iid}", project_path(project))
}

/// The endpoints, written once for [`Client`] and once more, awaited, for
/// `AsyncClient`: `endpoints!(;)` and `endpoints!(async; await)`.
macro_rules! endpoints {
    ($($async:ident)?; $($await:ident)?) => {
        /// The account of the token.
        pub $($async)? fn current_user(&self) -> Result<User, Error> {
            self.call("GET", "/user", &[], None)$(.$await)?
        }

        /// The default branch of `project`.
        pub $($async)? fn default_branch(&self, project: &str) -> Result<String, Error> {
            #[derive(Deserialize, Default)]
            struct P {
                #[serde(default)]
                default_branch: Option<String>,
            }
            let p: P = self.call("GET", &project_path(project), &[], None)$(.$await)??;
            Ok(p.default_branch.unwrap_or_default())
        }

        /// Says whether `project` removes the approvals of a merge request when
        /// commits are added to it.
        pub $($async)? fn reset_approvals_on_push(&self, project: &str) -> Result<bool, Error> {
            #[derive(Deserialize, Default)]
            struct A {
                #[serde(default)]
                reset_approvals_on_push: Option<bool>,
            }
            let a: A = self.call("GET", &format!("{}/approvals", project_path(project)), &[], None)$(.$await)??;
            Ok(a.reset_approvals_on_push.unwrap_or_default())
        }

        /// The commit `branch` of `project` points at.
        pub $($async)? fn branch_head(&self, project: &str, branch: &str) -> Result<String, Error> {
            #[derive(Deserialize, Default)]
            struct C {
                #[serde(default)]
                id: Option<String>,
            }
            #[derive(Deserialize, Default)]
            struct B {
                #[serde(default)]
                commit: Option<C>,
            }
            let path = format!("{}/repository/branches/{}", project_path(project), escape::segment(branch));
            let b: B = self.call("GET", &path, &[], None)$(.$await)??;
            Ok(b.commit.and_then(|c| c.id).unwrap_or_default())
        }

        /// Merge request `iid` of `project`.
        pub $($async)? fn merge_request(&self, project: &str, iid: u64) -> Result<MergeRequest, Error> {
            self.call("GET", &merge_request_path(project, iid), &[], None)$(.$await)?
        }

        /// The open merge requests of `project`, all pages.
        pub $($async)? fn open_merge_requests(&self, project: &str) -> Result<Vec<MergeRequest>, Error> {
            self.merge_requests(project, &[("state", "opened")])$(.$await)?
        }

        /// The merge requests of `project` the query selects (state, wip,
        /// order_by...), all pages.
        pub $($async)? fn merge_requests(&self, project: &str, query: &[(&str, &str)]) -> Result<Vec<MergeRequest>, Error> {
            self.list(&format!("{}/merge_requests", project_path(project)), query)$(.$await)?
        }

        /// Changes the fields of merge request `iid` (add_labels,
        /// remove_labels...).
        pub $($async)? fn update_merge_request(&self, project: &str, iid: u64, fields: &Value) -> Result<(), Error> {
            self.send("PUT", &merge_request_path(project, iid), &[], Some(fields))$(.$await)?.map(drop)
        }

        /// Adds a label to merge request `iid`; GitLab creates a missing project
        /// label, and a scoped one (`scope::value`) replaces its siblings.
        pub $($async)? fn add_label(&self, project: &str, iid: u64, label: &str) -> Result<(), Error> {
            self.update_merge_request(project, iid, &json!({ "add_labels": label }))$(.$await)?
        }

        /// The notes of merge request `iid`, oldest first, all pages.
        pub $($async)? fn notes(&self, project: &str, iid: u64) -> Result<Vec<Note>, Error> {
            self.list(
                &format!("{}/notes", merge_request_path(project, iid)),
                &[("sort", "asc"), ("order_by", "created_at")],
            )$(.$await)?
        }

        /// Posts a comment at the bottom of merge request `iid`.
        pub $($async)? fn create_note(&self, project: &str, iid: u64, body: &str) -> Result<(), Error> {
            let path = format!("{}/notes", merge_request_path(project, iid));
            self.send("POST", &path, &[], Some(&json!({ "body": body })))$(.$await)?.map(drop)
        }

        /// Replaces the body of a note, quietly: nobody is notified.
        pub $($async)? fn update_note(&self, project: &str, iid: u64, note: u64, body: &str) -> Result<(), Error> {
            let path = format!("{}/notes/{note}", merge_request_path(project, iid));
            self.send("PUT", &path, &[], Some(&json!({ "body": body })))$(.$await)?.map(drop)
        }

        /// Deletes a note of merge request `iid`.
        pub $($async)? fn delete_note(&self, project: &str, iid: u64, note: u64) -> Result<(), Error> {
            let path = format!("{}/notes/{note}", merge_request_path(project, iid));
            self.send("DELETE", &path, &[], None)$(.$await)?.map(drop)
        }

        /// The users who approved merge request `iid`.
        pub $($async)? fn approved_by(&self, project: &str, iid: u64) -> Result<Vec<User>, Error> {
            #[derive(Deserialize, Default)]
            struct By {
                #[serde(default)]
                user: User,
            }
            #[derive(Deserialize, Default)]
            struct A {
                #[serde(default)]
                approved_by: Option<Vec<By>>,
            }
            let a: A = self.call("GET", &format!("{}/approvals", merge_request_path(project, iid)), &[], None)$(.$await)??;
            Ok(a.approved_by.unwrap_or_default().into_iter().map(|b| b.user).collect())
        }

        /// The approval rules of merge request `iid` and who approved each.
        pub $($async)? fn approval_state(&self, project: &str, iid: u64) -> Result<ApprovalState, Error> {
            self.call("GET", &format!("{}/approval_state", merge_request_path(project, iid)), &[], None)$(.$await)?
        }

        /// Approves merge request `iid` as the token's user, only while its head
        /// is `sha`: GitLab refuses with 409 when a push moved it.
        pub $($async)? fn approve(&self, project: &str, iid: u64, sha: &str) -> Result<(), Error> {
            let path = format!("{}/approve", merge_request_path(project, iid));
            self.send("POST", &path, &[], Some(&json!({ "sha": sha })))$(.$await)?.map(drop)
        }

        /// Withdraws the token user's approval of merge request `iid`. A merge
        /// request it has not approved (GitLab already removed the approval on
        /// push) is not an error: GitLab answers that with 404, some versions
        /// 401.
        pub $($async)? fn unapprove(&self, project: &str, iid: u64) -> Result<(), Error> {
            match self.send("POST", &format!("{}/unapprove", merge_request_path(project, iid)), &[], None)$(.$await)? {
                Err(e) if e.has_status(&[404, 401]) => Ok(()),
                r => r.map(drop),
            }
        }

        /// The changed files of merge request `iid`, all pages.
        pub $($async)? fn diffs(&self, project: &str, iid: u64) -> Result<Vec<Diff>, Error> {
            self.list(&format!("{}/diffs", merge_request_path(project, iid)), &[])$(.$await)?
        }

        /// The threads of merge request `iid`, all pages.
        pub $($async)? fn discussions(&self, project: &str, iid: u64) -> Result<Vec<Discussion>, Error> {
            self.list(&format!("{}/discussions", merge_request_path(project, iid)), &[])$(.$await)?
        }

        /// Opens a thread on one line of the diff of merge request `iid` and
        /// returns it.
        pub $($async)? fn create_discussion(&self, project: &str, iid: u64, body: &str, pos: &Position) -> Result<Discussion, Error> {
            let path = format!("{}/discussions", merge_request_path(project, iid));
            self.call("POST", &path, &[], Some(&json!({ "body": body, "position": pos })))$(.$await)?
        }

        /// Adds a note to a thread of merge request `iid`.
        pub $($async)? fn reply_discussion(&self, project: &str, iid: u64, discussion: &str, body: &str) -> Result<(), Error> {
            let path = format!("{}/discussions/{}/notes", merge_request_path(project, iid), escape::segment(discussion));
            self.send("POST", &path, &[], Some(&json!({ "body": body })))$(.$await)?.map(drop)
        }

        /// Resolves a thread of merge request `iid`.
        pub $($async)? fn resolve_discussion(&self, project: &str, iid: u64, discussion: &str) -> Result<(), Error> {
            let path = format!("{}/discussions/{}", merge_request_path(project, iid), escape::segment(discussion));
            self.send("PUT", &path, &[("resolved", "true")], None)$(.$await)?.map(drop)
        }

        /// The latest status of each name on commit `sha` of `project`, all pages.
        pub $($async)? fn commit_statuses(&self, project: &str, sha: &str) -> Result<Vec<CommitStatus>, Error> {
            self.list(&statuses_path(project, sha), &[])$(.$await)?
        }

        /// Every status on commit `sha` of `project`, older ones of a name
        /// included, all pages.
        pub $($async)? fn all_commit_statuses(&self, project: &str, sha: &str) -> Result<Vec<CommitStatus>, Error> {
            self.list(&statuses_path(project, sha), &[("all", "true")])$(.$await)?
        }

        /// Sets an external status on commit `sha` of `project`: `st`'s state,
        /// name, description, target URL and, when set, pipeline id.
        pub $($async)? fn set_commit_status(&self, project: &str, sha: &str, st: &CommitStatus) -> Result<(), Error> {
            let mut body = json!({
                "state": st.state, "name": st.name, "description": st.description, "target_url": st.target_url,
            });
            if st.pipeline_id != 0 {
                body["pipeline_id"] = json!(st.pipeline_id);
            }
            let path = format!("{}/statuses/{}", project_path(project), escape::segment(sha));
            self.send("POST", &path, &[], Some(&body))$(.$await)?.map(drop)
        }

        /// Reads one file of the artifacts of the latest successful job of that
        /// name on `git_ref`.
        pub $($async)? fn job_artifact(&self, project: &str, git_ref: &str, job: &str, path: &str) -> Result<Vec<u8>, Error> {
            let p =
                format!("{}/jobs/artifacts/{}/raw/{}", project_path(project), escape::segment(git_ref), escape::path(path));
            Ok(self.send("GET", &p, &[("job", job)], None)$(.$await)??.body)
        }

        /// One page of the pipelines of `project` the query selects (ref,
        /// order_by, sort, per_page...): a project has many, and a caller rarely
        /// wants more than the newest.
        pub $($async)? fn pipelines(&self, project: &str, query: &[(&str, &str)]) -> Result<Vec<Pipeline>, Error> {
            self.call("GET", &format!("{}/pipelines", project_path(project)), query, None)$(.$await)?
        }
    };
}

impl Client {
    endpoints!(;);
}

#[cfg(feature = "async")]
impl super::AsyncClient {
    endpoints!(async; await);
}

fn statuses_path(project: &str, sha: &str) -> String {
    format!("{}/repository/commits/{}/statuses", project_path(project), escape::segment(sha))
}
