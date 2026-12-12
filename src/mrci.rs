//! Writes a CI tool's verdict to the merge request its pipeline runs for: one
//! note, one label of a scope, and a bot's approval. Everything goes through
//! GitLab's REST API with the token of the approver bot; the merge request
//! comes from GitLab's predefined CI variables.
//!
//! What differs between the tools that use it is passed in
//! ([`Client::from_env`]'s program name and token variable), never edited in.
//! Requests go through [`crate::gitlab`].
//!
//! A linter job in a merge request pipeline:
//!
//! ```no_run
//! use glkit::mrci::{self, Client, Regex};
//!
//! const LABELS: [&str; 3] = ["my-lint::passed", "my-lint::blocked", "my-lint::error"];
//!
//! fn report(passed: bool, label: &str, body: &str) {
//!     // Every note the tool writes ends with this marker. The key is a hash
//!     // of what the note says: same key, same verdict.
//!     let key = mrci::marker_key(&Regex::new(r"<!-- my-lint key=([0-9a-f]{16}) -->$").unwrap());
//!     let c = match Client::from_env("my-lint", "MY_LINT_APPROVER_TOKEN") {
//!         Ok(c) => c,
//!         // Not a merge request pipeline, or no token.
//!         Err(e) => return eprintln!("my-lint: MR not updated: {e}"),
//!     };
//!     // Approve the commit the author pushed, or withdraw the approval.
//!     if let Err(e) = c.set_approval(passed, &mrci::head()) {
//!         eprintln!("my-lint: approval: {e}");
//!     }
//!     // The label is set even when the note fails: it is what MR lists filter by.
//!     let note = c.keep_note(body, key);
//!     let labelled = c.set_label(label, &LABELS);
//!     for e in [note.err(), labelled.err()].into_iter().flatten() {
//!         eprintln!("my-lint: MR note: {e}");
//!     }
//! }
//! ```

use crate::gitlab;
pub use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub use crate::gitlab::{Answer, ApiError, Error, MergeRequest, Note};

/// The default pauses before each retry of a request GitLab did not answer
/// or answered with 429 or 5xx; [`Client::retry_delays`] overrides them for
/// one client. A `Retry-After` header wins, up to [`MAX_RETRY_AFTER`].
pub const RETRY_DELAYS: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10)];

/// Caps the pause GitLab's `Retry-After` asks for.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// The merge request the pipeline runs for and the token the tool writes with.
#[derive(Clone)]
pub struct Client {
    /// The root of the REST API (`CI_API_V4_URL`).
    pub api: String,
    /// The approver bot's token.
    pub token: String,
    /// The project's id or full path (`CI_PROJECT_ID`).
    pub project: String,
    /// The merge request's iid (`CI_MERGE_REQUEST_IID`).
    pub iid: String,
    /// Names the tool in the lines it writes to stderr.
    pub prog: String,
    /// The HTTP agent.
    pub agent: ureq::Agent,
    /// Waits between retries; `None` sleeps the thread. Tests replace it.
    pub sleep: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    /// This client's pauses before each retry; `None` means
    /// [`RETRY_DELAYS`]. An empty vector means no retries.
    pub retry_delays: Option<Vec<Duration>>,
    me: OnceLock<u64>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("api", &self.api)
            .field("project", &self.project)
            .field("iid", &self.iid)
            .field("prog", &self.prog)
            .field("retry_delays", &self.retry_delays)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// A client for merge request `iid` of `project` at the REST API `api`,
    /// with a 30-second timeout and the default retries.
    pub fn new(
        api: impl Into<String>,
        token: impl Into<String>,
        project: impl Into<String>,
        iid: impl Into<String>,
        prog: impl Into<String>,
    ) -> Self {
        Client {
            api: api.into().trim_end_matches('/').to_string(),
            token: token.into(),
            project: project.into(),
            iid: iid.into(),
            prog: prog.into(),
            agent: gitlab::agent(Some(Duration::from_secs(30))),
            sleep: None,
            retry_delays: None,
            me: OnceLock::new(),
        }
    }

    /// The merge request to write to, or why there is none. `token_var` is
    /// the CI/CD variable holding the approver bot's token.
    pub fn from_env(prog: &str, token_var: &str) -> Result<Self, Error> {
        Self::from_env_with(prog, token_var, |k| std::env::var(k).ok())
    }

    /// [`Client::from_env`] with the variables `env` gives.
    pub fn from_env_with(prog: &str, token_var: &str, env: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let get = |k: &str| env(k).unwrap_or_default();
        let c =
            Client::new(get("CI_API_V4_URL"), get(token_var), get("CI_PROJECT_ID"), get("CI_MERGE_REQUEST_IID"), prog);
        if c.token.is_empty() {
            return Err(Error::Other(format!("{token_var} is not set")));
        }
        if c.api.is_empty() || c.project.is_empty() || c.iid.is_empty() {
            return Err(Error::Other(
                "not a merge request pipeline (CI_API_V4_URL, CI_PROJECT_ID, CI_MERGE_REQUEST_IID)".into(),
            ));
        }
        Ok(c)
    }

    fn mr_path(&self) -> String {
        format!(
            "/projects/{}/merge_requests/{}",
            crate::escape::segment(&self.project),
            crate::escape::segment(&self.iid)
        )
    }

    fn logf(&self, msg: &str) {
        eprintln!("{}: {msg}", self.prog);
    }

    /// The transport for one call, from the client's fields as they are now:
    /// writes are retried too, `Retry-After` is honoured, each retry is
    /// logged.
    fn transport(&self) -> gitlab::Client {
        let prog = self.prog.clone();
        let sleep = self.sleep.clone();
        gitlab::Client {
            api: self.api.clone(),
            token: gitlab::static_token(self.token.clone()),
            agent: self.agent.clone(),
            retry: gitlab::Retry {
                delays: self.retry_delays.clone().unwrap_or_else(|| RETRY_DELAYS.to_vec()),
                writes: true,
                max_retry_after: MAX_RETRY_AFTER,
            },
            logf: Some(Arc::new(move |m| eprintln!("{prog}: {m}"))),
            sleep: Some(Arc::new(move |d| {
                match &sleep {
                    Some(s) => s(d),
                    None => std::thread::sleep(d),
                }
                Ok(())
            })),
        }
    }

    /// Sends one request, retried while GitLab times out or answers 429 or
    /// 5xx. The token only ever goes into the header; errors carry the
    /// method, path and status. A retried POST may land twice when GitLab
    /// wrote it but the answer was lost: callers that cannot take that check
    /// afterwards ([`Client::set_approval`], [`Client::keep_note`]).
    pub fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Answer, Error> {
        self.transport().send(method, path, &[], body)
    }

    /// Collects the pages of a list. `path` may carry a query already.
    pub fn all<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, Error> {
        self.transport().list(path, &[])
    }

    /// The token's user: the author of the notes and the approval. Asked
    /// once.
    pub fn user_id(&self) -> Result<u64, Error> {
        if let Some(id) = self.me.get() {
            return Ok(*id);
        }
        let me: gitlab::User = self.send("GET", "/user", None)?.json()?;
        Ok(*self.me.get_or_init(|| me.id))
    }

    /// Reads the merge request.
    pub fn merge_request(&self) -> Result<MergeRequest, Error> {
        self.send("GET", &self.mr_path(), None)?.json()
    }

    /// The notes the token's user wrote earlier that `own` says are the
    /// tool's, oldest first: anybody can paste the marker, nobody else can
    /// author as that user.
    pub fn own_notes(&self, own: impl Fn(&str) -> bool) -> Result<Vec<Note>, Error> {
        let me = self.user_id()?;
        let notes: Vec<Note> = self.all(&format!("{}/notes?sort=asc&order_by=created_at", self.mr_path()))?;
        Ok(notes.into_iter().filter(|n| !n.system && n.author.id == me && own(&n.body)).collect())
    }

    /// Posts a note at the bottom of the merge request.
    pub fn create_note(&self, body: &str) -> Result<Note, Error> {
        self.send("POST", &format!("{}/notes", self.mr_path()), Some(&json!({ "body": body })))?.json()
    }

    /// Replaces the body of a note, quietly: nobody is notified.
    pub fn update_note(&self, id: u64, body: &str) -> Result<(), Error> {
        self.send("PUT", &format!("{}/notes/{id}", self.mr_path()), Some(&json!({ "body": body }))).map(drop)
    }

    /// Deletes notes; one that is gone already is fine.
    pub fn delete_notes(&self, notes: &[Note]) -> Result<(), Error> {
        for n in notes {
            match self.send("DELETE", &format!("{}/notes/{}", self.mr_path(), n.id), None) {
                Err(e) if !e.is_not_found() => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Keeps one note on the merge request saying `body`; `key` gives a
    /// note's key, `None` for a note that is not the tool's. When the note
    /// would say the same as the latest one (same key) that one is edited in
    /// place, quietly, or left alone if nothing changed. When it says
    /// something new it is posted at the bottom, so the merge request's
    /// people are notified and see it where they look, and the earlier ones
    /// are deleted.
    pub fn keep_note(&self, body: &str, key: impl Fn(&str) -> Option<String>) -> Result<(), Error> {
        let own = self.own_notes(|b| key(b).is_some())?;
        let want = key(body).unwrap_or_default();
        let stale = match own.split_last() {
            Some((last, older)) if key(&last.body).unwrap_or_default() == want => {
                if last.body.trim() != body.trim() {
                    self.update_note(last.id, body)?;
                }
                older
            }
            _ => {
                self.create_note(body)?;
                &own[..]
            }
        };
        // Only after the new note is there: a failed post leaves the old one.
        self.delete_notes(stale)
    }

    /// Leaves the merge request with `want` (`""` for none) and none of the
    /// other labels in `set`: a scoped label makes them exclusive where
    /// GitLab enforces it, the explicit removal where it does not. Nothing is
    /// written when the labels are right already.
    pub fn set_label(&self, want: &str, set: &[&str]) -> Result<(), Error> {
        let mr = self.merge_request()?;
        let ours: HashSet<&str> = set.iter().copied().collect();
        let mut has = false;
        let mut stale = Vec::new();
        for l in &mr.labels {
            if l == want {
                has = true;
            } else if ours.contains(l.as_str()) {
                stale.push(l.as_str());
            }
        }
        let mut change = serde_json::Map::new();
        if !want.is_empty() && !has {
            change.insert("add_labels".into(), json!(want));
        }
        if !stale.is_empty() {
            change.insert("remove_labels".into(), json!(stale.join(",")));
        }
        if change.is_empty() {
            return Ok(());
        }
        self.send("PUT", &self.mr_path(), Some(&Value::Object(change))).map(drop)
    }

    /// Gives the bot's approval for `sha`, the head it checked, or withdraws
    /// it, and returns whether the bot's approval stands afterwards.
    pub fn set_approval(&self, want: bool, sha: &str) -> Result<bool, ApprovalFailed> {
        self.set_approval_outcome(want, sha).map(Outcome::stands)
    }

    /// [`Client::set_approval`] telling what it did. GitLab refuses an
    /// approval for a sha that is no longer the head, so a push during the
    /// job cannot ride on it.
    ///
    /// A job that checked an older commit changes nothing: the merge
    /// request's head is read before the write, and when it is not `sha` any
    /// more the outcome is [`Outcome::Stale`]. Without that, a job of an older
    /// pipeline that finishes late (one that is not cancelled, or one retried
    /// by hand) withdraws the approval the newer job gave, or withdraws it and
    /// fails to give it again for the old sha (409). If the head cannot be
    /// read, the job goes on as if it had not moved.
    pub fn set_approval_outcome(&self, want: bool, sha: &str) -> Result<Outcome, ApprovalFailed> {
        let has = self.approved_by_me().map_err(|error| ApprovalFailed { stands: false, error })?;
        if !want && !has {
            return Ok(Outcome::Nothing);
        }
        match self.head_moved(sha) {
            Ok(true) => {
                self.logf(&format!("approval: the merge request head is no longer {sha}, left as it is"));
                return Ok(Outcome::Stale { stands: has });
            }
            Ok(false) => {}
            Err(e) => self.logf(&format!("approval: reading the merge request head: {e} (going on)")),
        }
        if want { self.approve(sha, has) } else { self.retract() }
    }

    /// Says whether the merge request's head is a commit other than `sha`,
    /// that is, whether a job that checked `sha` is late. An empty `sha`, or
    /// a head GitLab does not report, is not taken as moved.
    pub fn head_moved(&self, sha: &str) -> Result<bool, Error> {
        if sha.is_empty() {
            return Ok(false);
        }
        let mr = self.merge_request()?;
        Ok(!mr.sha.is_empty() && mr.sha != sha)
    }

    /// Gives the approval for `sha`. One the bot already holds is withdrawn
    /// and given again rather than trusted: with "remove all approvals when
    /// commits are added" GitLab deletes the previous head's approvals in a
    /// background job that runs ten seconds or more after the push
    /// (gitlab-org/gitlab#373846), so a quick job can still see the old
    /// approval that is about to go; GitLab keeps an approval given for the
    /// current head.
    fn approve(&self, sha: &str, has: bool) -> Result<Outcome, ApprovalFailed> {
        if sha.is_empty() {
            return Err(ApprovalFailed {
                stands: has,
                error: Error::Other("no MR head commit to approve (CI_MERGE_REQUEST_SOURCE_BRANCH_SHA)".into()),
            });
        }
        let (withdrawn, withdraw_err) = if has {
            match self.withdraw() {
                Ok(()) => (true, None),
                Err((gone, e)) => (gone, Some(e)),
            }
        } else {
            (true, None)
        };
        let err = match self.send("POST", &format!("{}/approve", self.mr_path()), Some(&json!({ "sha": sha }))) {
            Ok(_) => return Ok(Outcome::Given),
            Err(e) => e,
        };
        // A retried request may have given it already, its answer lost (the
        // retry gets 401): with the earlier approval gone, the one there now
        // is this one.
        if withdrawn && matches!(self.approved_by_me(), Ok(true)) {
            self.logf(&format!("approval: {err} (the approval is there: an earlier attempt gave it)"));
            return Ok(Outcome::Already);
        }
        let error = match withdraw_err {
            Some(w) => {
                Error::Context { error: Box::new(err), context: format!("withdrawing the earlier approval first: {w}") }
            }
            None => err,
        };
        Err(ApprovalFailed { stands: false, error })
    }

    /// Withdraws the bot's approval.
    fn retract(&self) -> Result<Outcome, ApprovalFailed> {
        match self.withdraw() {
            Ok(()) | Err((true, _)) => Ok(Outcome::Removed),
            Err((false, error)) => Err(ApprovalFailed { stands: true, error }),
        }
    }

    /// Removes the bot's approval. A failure may mean it is gone already:
    /// GitLab's reset got there first, or a retried request whose first
    /// attempt removed it got 404. Then the approvals tell, and the error
    /// comes with whether it is gone. An approval still listed is not
    /// trusted as the checked head's: it can be the previous head's, which
    /// GitLab is about to remove (#373846).
    fn withdraw(&self) -> Result<(), (bool, Error)> {
        match self.send("POST", &format!("{}/unapprove", self.mr_path()), None) {
            Ok(_) => Ok(()),
            Err(e) => Err((matches!(self.approved_by_me(), Ok(false)), e)),
        }
    }

    /// Says whether the token's user approved the merge request.
    pub fn approved_by_me(&self) -> Result<bool, Error> {
        #[derive(Deserialize, Default)]
        struct By {
            #[serde(default)]
            user: gitlab::User,
        }
        #[derive(Deserialize, Default)]
        struct A {
            #[serde(default)]
            approved_by: Option<Vec<By>>,
        }
        let me = self.user_id()?;
        let a: A = self.send("GET", &format!("{}/approvals", self.mr_path()), None)?.json()?;
        Ok(a.approved_by.unwrap_or_default().iter().any(|b| b.user.id == me))
    }
}

/// The commit the author pushed: in a merged-results pipeline the checkout
/// is GitLab's merge commit, which the author has never seen and GitLab will
/// not take an approval for.
pub fn head() -> String {
    head_with(|k| std::env::var(k).ok())
}

/// [`head`] with the variables `env` gives.
pub fn head_with(env: impl Fn(&str) -> Option<String>) -> String {
    env("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA")
        .filter(|s| !s.is_empty())
        .or_else(|| env("CI_COMMIT_SHA"))
        .unwrap_or_default()
}

/// What [`Client::set_approval_outcome`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The approval was given for the checked head.
    Given,
    /// The approval was given by an earlier attempt of the same request,
    /// whose answer was lost.
    Already,
    /// The approval was withdrawn.
    Removed,
    /// There was none to withdraw.
    Nothing,
    /// The merge request's head is no longer the `sha` the job checked:
    /// nothing was changed. `stands` says whether the bot's approval is on
    /// the merge request.
    Stale {
        /// Whether the bot's approval is on the merge request.
        stands: bool,
    },
}

impl Outcome {
    /// Whether the bot's approval is on the merge request afterwards.
    pub fn stands(self) -> bool {
        matches!(self, Outcome::Given | Outcome::Already | Outcome::Stale { stands: true })
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Outcome::Given => "given",
            Outcome::Already => "already",
            Outcome::Removed => "removed",
            Outcome::Nothing => "nothing",
            Outcome::Stale { .. } => "stale",
        })
    }
}

/// Setting the approval did not work.
#[derive(Debug)]
pub struct ApprovalFailed {
    /// Whether the bot's approval is on the merge request all the same.
    pub stands: bool,
    /// What went wrong.
    pub error: Error,
}

impl fmt::Display for ApprovalFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for ApprovalFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

/// The key function [`Client::keep_note`] takes for a tool whose notes end
/// in a marker: `re` matches the end of the note, its first group is the key
/// (`""` when the group did not take part).
pub fn marker_key(re: &Regex) -> impl Fn(&str) -> Option<String> + Clone + Send + Sync + 'static {
    let re = re.clone();
    move |body| re.captures(body.trim()).map(|m| m.get(1).map_or("", |g| g.as_str()).to_string())
}
