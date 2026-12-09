//! A fake GitLab for tests: the REST API v4 endpoints that [`gitlab`](crate::gitlab)
//! and [`mrci`](crate::mrci) call, served from memory on a local port, with
//! the state a test sets up and reads back.
//!
//! It keeps what GitLab keeps and answers as GitLab answers where tools trip:
//! an approval for a sha that is no longer the head is refused with 409, a
//! second approval with 401, withdrawing one that is gone with 404; only a
//! note's author may edit or delete it; a scoped label replaces its
//! siblings; lists come in pages with `X-Next-Page`; a commit status cannot
//! go from `running` to `running`. [`Fault`]s make it fail the way GitLab
//! does on a bad day, including the worst one: doing the write and losing
//! the answer.
//!
//! ```
//! use glkit::gitlab::{Client, static_token};
//! use glkit::gitlabtest::{Fault, GitLab, NewMergeRequest};
//!
//! let gl = GitLab::start();
//! let bot = gl.add_user("lint-bot");
//! gl.add_user("alice");
//! gl.add_project("group/app");
//! let iid = gl.add_merge_request(
//!     "group/app",
//!     NewMergeRequest { author: "alice".into(), sha: "c0ffee".into(), ..Default::default() },
//! );
//!
//! // The first approval is done, its answer lost: the retry gets 401.
//! gl.fault(Fault::new("POST", "/approve").lose_answer());
//! let c = Client::with_api(gl.api(), static_token(&bot.token));
//! assert!(c.approve("group/app", iid, "c0ffee").is_err());
//! assert_eq!(gl.approved_by("group/app", iid), ["lint-bot"]);
//! assert!(c.approve("group/app", iid, "c0ffee").unwrap_err().has_status(&[401]));
//!
//! // A push moves the head: the approval goes, an approval of the old head is refused.
//! gl.push("group/app", iid, "beef");
//! assert!(gl.approved_by("group/app", iid).is_empty());
//! assert!(c.approve("group/app", iid, "c0ffee").unwrap_err().has_status(&[409]));
//! ```
//!
//! The test-side methods panic on a project or merge request that does not
//! exist: that is a mistake in the test.

mod server;

use crate::gitlab::{ApprovalRule, CommitStatus, Diff, DiffRefs, Discussion, MergeRequest, Note, Pipeline, User};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// A user of the fake GitLab, with the token that authenticates as them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// The user's id.
    pub id: u64,
    /// The login.
    pub username: String,
    /// The token for `PRIVATE-TOKEN` (or `Authorization: Bearer`).
    pub token: String,
}

/// A merge request to add with [`GitLab::add_merge_request`]. Empty fields
/// get defaults: the first user as the author, `feature` into the project's
/// default branch, a head and a base made up from the iid.
#[derive(Debug, Clone, Default)]
pub struct NewMergeRequest {
    /// The author's username.
    pub author: String,
    /// The title.
    pub title: String,
    /// The branch with the changes.
    pub source_branch: String,
    /// The branch it merges into.
    pub target_branch: String,
    /// The head commit.
    pub sha: String,
    /// The commit the diff is taken from.
    pub base_sha: String,
    /// A draft.
    pub draft: bool,
    /// The labels.
    pub labels: Vec<String>,
    /// The changed files, for `/diffs`.
    pub diffs: Vec<Diff>,
}

/// A request the fake GitLab got.
#[derive(Debug, Clone)]
pub struct Request {
    /// The HTTP method.
    pub method: String,
    /// The path as sent, escapes kept, such as
    /// `/api/v4/projects/group%2Fapp/merge_requests/7/notes`.
    pub path: String,
    /// The query as sent.
    pub query: String,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    /// The user the token is, if it is one.
    pub user: Option<String>,
}

impl Request {
    /// The value of a header, by name in any case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The decoded value of a query parameter.
    pub fn query_get(&self, name: &str) -> Option<String> {
        form_urlencoded::parse(self.query.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
    }

    /// The body as JSON; `Null` when it is not.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// `METHOD /path`, as in `POST /api/v4/projects/1/merge_requests/7/notes`.
    pub fn route(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// An answer from a [`GitLab::handle`] handler.
#[derive(Debug, Clone, Default)]
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Response {
    /// An answer with a body as it is.
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Response { status, headers: Vec::new(), body: body.into() }
    }

    /// A JSON answer.
    pub fn json(status: u16, body: &Value) -> Self {
        Response::new(status, body.to_string()).header("Content-Type", "application/json")
    }

    /// Adds a header.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

/// Makes requests fail: those of `method` whose path ends with the given
/// suffix (an empty one matches all), the next [`Fault::times`] of them.
#[derive(Debug, Clone)]
pub struct Fault {
    method: String,
    suffix: String,
    status: Option<u16>,
    times: usize,
    lose_answer: bool,
    retry_after: Option<String>,
    delay: Duration,
}

impl Fault {
    /// The next such request is answered 502 and not done.
    pub fn new(method: &str, path_suffix: &str) -> Self {
        Fault {
            method: method.to_string(),
            suffix: path_suffix.to_string(),
            status: Some(502),
            times: 1,
            lose_answer: false,
            retry_after: None,
            delay: Duration::ZERO,
        }
    }

    /// The next such request is answered as usual, after `delay`: for
    /// timeouts.
    pub fn slow(method: &str, path_suffix: &str, delay: Duration) -> Self {
        Fault { status: None, delay, ..Fault::new(method, path_suffix) }
    }

    /// Answers with this status instead of 502.
    pub fn status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    /// Fails this many requests instead of one.
    pub fn times(mut self, n: usize) -> Self {
        self.times = n;
        self
    }

    /// Does the request, then answers with the failure: GitLab wrote it, the
    /// answer got lost on the way.
    pub fn lose_answer(mut self) -> Self {
        self.lose_answer = true;
        self.status.get_or_insert(502);
        self
    }

    /// Sends `Retry-After` with the failure.
    pub fn retry_after(mut self, value: &str) -> Self {
        self.retry_after = Some(value.to_string());
        self
    }

    /// Waits this long before answering.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn matches(&self, method: &str, path: &str) -> bool {
        self.times > 0 && self.method.eq_ignore_ascii_case(method) && path.ends_with(&self.suffix)
    }
}

type Handler = Arc<dyn Fn(&Request) -> Option<Response> + Send + Sync>;

/// A note as the fake keeps it: a plain one, or one of a thread.
#[derive(Debug, Clone)]
struct NoteRec {
    id: u64,
    author: u64,
    body: String,
    system: bool,
    created_at: String,
    updated_at: String,
    /// The thread it is in; `None` for a plain note.
    discussion: Option<String>,
    /// The line of the diff, for a note on one.
    position: Option<Value>,
    resolved: bool,
}

#[derive(Debug, Clone)]
struct MrRec {
    mr: MergeRequest,
    id: u64,
    author: u64,
    title: String,
    source_branch: String,
    /// `detailed_merge_status` a test set; otherwise it is worked out.
    merge_status: Option<String>,
    /// Every note, in threads or not, oldest first.
    notes: Vec<NoteRec>,
    /// Who approved, and the head they approved.
    approvals: Vec<(u64, String)>,
    rules: Vec<ApprovalRule>,
    diffs: Vec<Diff>,
}

#[derive(Debug, Clone)]
struct ProjectRec {
    id: u64,
    path: String,
    default_branch: String,
    branches: BTreeMap<String, String>,
    reset_approvals_on_push: bool,
    mrs: Vec<MrRec>,
    statuses: Vec<(String, CommitStatus)>,
    pipelines: Vec<(String, Pipeline)>,
    artifacts: HashMap<(String, String, String), Vec<u8>>,
}

struct State {
    url: String,
    users: Vec<Account>,
    projects: Vec<ProjectRec>,
    next_id: u64,
    clock: u64,
    scoped_labels: bool,
    max_per_page: usize,
    log: Vec<Request>,
    faults: Vec<Fault>,
    handlers: Vec<Handler>,
}

impl State {
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The fake's clock: one second further on every change.
    fn now(&mut self) -> String {
        self.clock += 1;
        let s = self.clock % 86_400;
        format!("2026-01-01T{:02}:{:02}:{:02}.000Z", s / 3600, s / 60 % 60, s % 60)
    }

    fn user(&self, id: u64) -> User {
        self.users
            .iter()
            .find(|u| u.id == id)
            .map(|u| User { id: u.id, username: u.username.clone() })
            .unwrap_or_default()
    }

    fn user_by_name(&self, username: &str) -> &Account {
        self.users.iter().find(|u| u.username == username).unwrap_or_else(|| panic!("gitlabtest: no user {username}"))
    }

    fn project_index(&self, project: &str) -> Option<usize> {
        self.projects.iter().position(|p| p.path == project || project.parse() == Ok(p.id))
    }

    fn project(&mut self, project: &str) -> &mut ProjectRec {
        let i = self.project_index(project).unwrap_or_else(|| panic!("gitlabtest: no project {project}"));
        &mut self.projects[i]
    }

    fn mr(&mut self, project: &str, iid: u64) -> &mut MrRec {
        self.project(project)
            .mrs
            .iter_mut()
            .find(|m| m.mr.iid == iid)
            .unwrap_or_else(|| panic!("gitlabtest: no merge request {project}!{iid}"))
    }
}

/// A fake GitLab on a local port. It stops when dropped.
pub struct GitLab {
    url: String,
    state: Arc<Mutex<State>>,
    server: Arc<tiny_http::Server>,
    accept: Option<JoinHandle<()>>,
}

impl fmt::Debug for GitLab {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitLab").field("url", &self.url).finish_non_exhaustive()
    }
}

impl Drop for GitLab {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(h) = self.accept.take() {
            let _ = h.join();
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

impl GitLab {
    /// Starts a fake GitLab on a free port of 127.0.0.1.
    ///
    /// # Panics
    ///
    /// When it cannot listen.
    pub fn start() -> GitLab {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("gitlabtest: listening"));
        let url = format!("http://{}", server.server_addr().to_ip().expect("gitlabtest: an IP address"));
        let state = Arc::new(Mutex::new(State {
            url: url.clone(),
            users: Vec::new(),
            projects: Vec::new(),
            next_id: 0,
            clock: 0,
            scoped_labels: true,
            max_per_page: 100,
            log: Vec::new(),
            faults: Vec::new(),
            handlers: Vec::new(),
        }));
        let accept = server::spawn(server.clone(), state.clone());
        GitLab { url, state, server, accept: Some(accept) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// The instance's URL, such as `http://127.0.0.1:41235`: for
    /// `gitlab::Client::new`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The root of the REST API, the URL and `/api/v4`: for
    /// `gitlab::Client::with_api` and `mrci::Client::new`.
    pub fn api(&self) -> String {
        format!("{}/api/v4", self.url)
    }

    /// Adds a user and returns it with its token.
    pub fn add_user(&self, username: &str) -> Account {
        let mut s = self.lock();
        let id = s.id();
        let a = Account { id, username: username.to_string(), token: format!("glpat-test-{id}-{username}") };
        s.users.push(a.clone());
        a
    }

    /// Adds a project at its full path, with the default branch `main`, and
    /// returns its id.
    pub fn add_project(&self, path: &str) -> u64 {
        let mut s = self.lock();
        let id = s.id();
        s.projects.push(ProjectRec {
            id,
            path: path.to_string(),
            default_branch: "main".into(),
            branches: BTreeMap::from([("main".to_string(), format!("{:040x}", id))]),
            reset_approvals_on_push: true,
            mrs: Vec::new(),
            statuses: Vec::new(),
            pipelines: Vec::new(),
            artifacts: HashMap::new(),
        });
        id
    }

    /// Sets the project's default branch.
    pub fn set_default_branch(&self, project: &str, branch: &str) {
        self.lock().project(project).default_branch = branch.to_string();
    }

    /// Points a branch at a commit, adding the branch if it is new.
    pub fn set_branch(&self, project: &str, branch: &str, sha: &str) {
        self.lock().project(project).branches.insert(branch.to_string(), sha.to_string());
    }

    /// Whether a push removes the approvals of a merge request; on, as
    /// GitLab's "Remove all approvals when commits are added", by default.
    pub fn set_reset_approvals_on_push(&self, project: &str, on: bool) {
        self.lock().project(project).reset_approvals_on_push = on;
    }

    /// Whether a scoped label (`scope::value`) replaces the others of its
    /// scope, as in GitLab Premium; on by default.
    pub fn set_scoped_labels(&self, on: bool) {
        self.lock().scoped_labels = on;
    }

    /// The largest page the fake serves, 100 by default: a small one makes
    /// a test go through the pages.
    pub fn set_max_per_page(&self, n: usize) {
        self.lock().max_per_page = n.max(1);
    }

    /// Opens a merge request and returns its iid.
    pub fn add_merge_request(&self, project: &str, new: NewMergeRequest) -> u64 {
        let mut s = self.lock();
        let author = if new.author.is_empty() {
            s.users.first().expect("gitlabtest: add a user first").id
        } else {
            s.user_by_name(&new.author).id
        };
        let now = s.now();
        let url = s.url.clone();
        let id = s.id();
        let p = s.project(project);
        let iid = p.mrs.iter().map(|m| m.mr.iid).max().unwrap_or(0) + 1;
        let sha = if new.sha.is_empty() { format!("{:040x}", 0xa0000 + iid) } else { new.sha };
        let base_sha = if new.base_sha.is_empty() { p.branches[&p.default_branch].clone() } else { new.base_sha };
        let source_branch = if new.source_branch.is_empty() { format!("feature-{iid}") } else { new.source_branch };
        let target_branch = if new.target_branch.is_empty() { p.default_branch.clone() } else { new.target_branch };
        p.branches.insert(source_branch.clone(), sha.clone());
        let mr = MergeRequest {
            project_id: p.id,
            iid,
            state: "opened".into(),
            draft: new.draft,
            sha: sha.clone(),
            target_branch,
            updated_at: now,
            web_url: format!("{url}/{}/-/merge_requests/{iid}", p.path),
            diff_refs: DiffRefs { base_sha: base_sha.clone(), head_sha: sha, start_sha: base_sha },
            labels: new.labels,
            ..Default::default()
        };
        p.mrs.push(MrRec {
            mr,
            id,
            author,
            title: if new.title.is_empty() { format!("Merge request {iid}") } else { new.title },
            source_branch,
            merge_status: None,
            notes: Vec::new(),
            approvals: Vec::new(),
            rules: Vec::new(),
            diffs: new.diffs,
        });
        iid
    }

    /// Changes the merge request as GitLab shows it: state, draft, labels,
    /// conflicts, `detailed_merge_status`, the head pipeline... Use
    /// [`GitLab::push`] for the head.
    pub fn update_merge_request(&self, project: &str, iid: u64, f: impl FnOnce(&mut MergeRequest)) {
        let mut s = self.lock();
        let now = s.now();
        let m = s.mr(project, iid).clone();
        let before = server::merge_status(&s, &m);
        let mut mr = m.mr.clone();
        mr.detailed_merge_status = before.clone();
        f(&mut mr);
        let m = s.mr(project, iid);
        if mr.detailed_merge_status != before {
            m.merge_status = Some(mr.detailed_merge_status.clone());
        }
        mr.updated_at = now;
        m.mr = mr;
    }

    /// Pushes `sha` to the merge request's source branch. With approvals
    /// reset on push (the default) the earlier approvals go at once.
    pub fn push(&self, project: &str, iid: u64, sha: &str) {
        self.push_reset_later(project, iid, sha);
        let reset = self.lock().project(project).reset_approvals_on_push;
        if reset {
            self.reset_approvals(project, iid);
        }
    }

    /// Pushes `sha` and leaves the earlier approvals for
    /// [`GitLab::reset_approvals`]: GitLab removes them in a background job
    /// some seconds after the push (gitlab-org/gitlab#373846), and a quick
    /// tool sees them meanwhile.
    pub fn push_reset_later(&self, project: &str, iid: u64, sha: &str) {
        let mut s = self.lock();
        let now = s.now();
        let m = s.mr(project, iid);
        m.mr.sha = sha.to_string();
        m.mr.diff_refs.head_sha = sha.to_string();
        m.mr.updated_at = now;
        let branch = m.source_branch.clone();
        s.project(project).branches.insert(branch, sha.to_string());
    }

    /// Removes the approvals given for an earlier head, as GitLab's reset
    /// job does.
    pub fn reset_approvals(&self, project: &str, iid: u64) {
        let mut s = self.lock();
        let m = s.mr(project, iid);
        let head = m.mr.sha.clone();
        m.approvals.retain(|(_, sha)| *sha == head);
    }

    /// Sets the approval rules of the merge request. The fake works out who
    /// approved each from the approvals: anybody for `any_approver`, else
    /// those of `eligible_approvers`.
    pub fn set_approval_rules(&self, project: &str, iid: u64, rules: Vec<ApprovalRule>) {
        self.lock().mr(project, iid).rules = rules;
    }

    /// Approves the merge request's head as `username`.
    pub fn approve(&self, project: &str, iid: u64, username: &str) {
        let mut s = self.lock();
        let uid = s.user_by_name(username).id;
        let m = s.mr(project, iid);
        let head = m.mr.sha.clone();
        m.approvals.retain(|(u, _)| *u != uid);
        m.approvals.push((uid, head));
    }

    /// Writes a note as `username`, such as a person pasting a tool's
    /// marker, and returns its id.
    pub fn add_note(&self, project: &str, iid: u64, username: &str, body: &str) -> u64 {
        let mut s = self.lock();
        let uid = s.user_by_name(username).id;
        server::add_note(&mut s, project, iid, uid, body, false)
    }

    /// The merge request as the API shows it.
    pub fn merge_request(&self, project: &str, iid: u64) -> MergeRequest {
        let mut s = self.lock();
        let m = s.mr(project, iid).clone();
        let mut mr = m.mr.clone();
        mr.detailed_merge_status = server::merge_status(&s, &m);
        mr
    }

    /// The labels of the merge request.
    pub fn labels(&self, project: &str, iid: u64) -> Vec<String> {
        self.lock().mr(project, iid).mr.labels.clone()
    }

    /// The notes of the merge request, oldest first, GitLab's own and those
    /// of threads included.
    pub fn notes(&self, project: &str, iid: u64) -> Vec<Note> {
        let mut s = self.lock();
        let notes = s.mr(project, iid).notes.clone();
        notes.into_iter().map(|n| Note { id: n.id, body: n.body, system: n.system, author: s.user(n.author) }).collect()
    }

    /// The users who approved the merge request, in the order they did.
    pub fn approved_by(&self, project: &str, iid: u64) -> Vec<String> {
        let mut s = self.lock();
        let ids: Vec<u64> = s.mr(project, iid).approvals.iter().map(|(u, _)| *u).collect();
        ids.into_iter().map(|id| s.user(id).username).collect()
    }

    /// The threads of the merge request as the API lists them: a thread of
    /// its own for each plain note.
    pub fn discussions(&self, project: &str, iid: u64) -> Vec<Discussion> {
        let mut s = self.lock();
        let m = s.mr(project, iid).clone();
        server::discussion_values(&s, &m).into_iter().map(|v| serde_json::from_value(v).unwrap()).collect()
    }

    /// Every status set on commit `sha`, oldest first.
    pub fn commit_statuses(&self, project: &str, sha: &str) -> Vec<CommitStatus> {
        self.lock().project(project).statuses.iter().filter(|(s, _)| s == sha).map(|(_, st)| st.clone()).collect()
    }

    /// Adds a pipeline on `git_ref` and returns its id.
    pub fn add_pipeline(&self, project: &str, git_ref: &str, sha: &str, status: &str) -> u64 {
        let mut s = self.lock();
        let id = s.id();
        let p = Pipeline { id, sha: sha.to_string(), status: status.to_string() };
        s.project(project).pipelines.push((git_ref.to_string(), p));
        id
    }

    /// Stores a file of the artifacts of the latest successful job `job` on
    /// `git_ref`.
    pub fn set_artifact(&self, project: &str, git_ref: &str, job: &str, path: &str, data: impl Into<Vec<u8>>) {
        self.lock()
            .project(project)
            .artifacts
            .insert((git_ref.to_string(), job.to_string(), path.to_string()), data.into());
    }

    /// The CI/CD variables of a merge request pipeline for the merge
    /// request: for `mrci::Client::from_env_with` and `mrci::head_with`.
    /// The token variable is the test's to add.
    pub fn ci_env(&self, project: &str, iid: u64) -> HashMap<String, String> {
        let mut s = self.lock();
        let url = s.url.clone();
        let p = s.project(project);
        let (id, path, default_branch) = (p.id, p.path.clone(), p.default_branch.clone());
        let m = s.mr(project, iid);
        HashMap::from(
            [
                ("CI_SERVER_URL", url.clone()),
                ("CI_API_V4_URL", format!("{url}/api/v4")),
                ("CI_PROJECT_ID", id.to_string()),
                ("CI_PROJECT_PATH", path),
                ("CI_DEFAULT_BRANCH", default_branch),
                ("CI_PIPELINE_SOURCE", "merge_request_event".into()),
                ("CI_MERGE_REQUEST_IID", iid.to_string()),
                ("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME", m.source_branch.clone()),
                ("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", m.mr.target_branch.clone()),
                ("CI_MERGE_REQUEST_DIFF_BASE_SHA", m.mr.diff_refs.base_sha.clone()),
                ("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA", m.mr.sha.clone()),
                ("CI_COMMIT_SHA", m.mr.sha.clone()),
            ]
            .map(|(k, v)| (k.to_string(), v)),
        )
    }

    /// The requests so far, oldest first.
    pub fn requests(&self) -> Vec<Request> {
        self.lock().log.clone()
    }

    /// Forgets the requests so far.
    pub fn clear_requests(&self) {
        self.lock().log.clear();
    }

    /// How many requests of `method` had a path ending with `path_suffix`.
    pub fn count(&self, method: &str, path_suffix: &str) -> usize {
        self.lock()
            .log
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case(method) && r.path.ends_with(path_suffix))
            .count()
    }

    /// Adds a fault; faults are tried in the order they were added.
    pub fn fault(&self, fault: Fault) {
        self.lock().faults.push(fault);
    }

    /// Answers requests the fake does not serve, or serves differently: the
    /// handler sees each request first, and its answer, if any, is the
    /// answer.
    pub fn handle(&self, f: impl Fn(&Request) -> Option<Response> + Send + Sync + 'static) {
        self.lock().handlers.push(Arc::new(f));
    }
}
