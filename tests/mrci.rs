mod common;

use common::{Req, Resp, dead_url, serve};
use glkit::mrci::{self, ApprovalFailed, Client, Error, MAX_RETRY_AFTER, Note, Outcome};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const BOT_ID: u64 = 100;
const OTHER_ID: u64 = 7;
const HEAD_SHA: &str = "abc123";
const MR_PREFIX: &str = "/projects/7/merge_requests/3";

/// A scripted answer for the next request to a route. With `apply` the
/// request still does what it asks first, so the answer is the only thing
/// lost: GitLab wrote, the pipeline never heard.
#[derive(Clone, Default)]
struct Reply {
    status: u16,
    header: Option<(&'static str, String)>,
    body: String,
    apply: bool,
}

fn reply(status: u16) -> Reply {
    Reply { status, ..Default::default() }
}

fn lost(status: u16) -> Reply {
    Reply { status, apply: true, ..Default::default() }
}

#[derive(Default)]
struct State {
    approved_by: HashSet<u64>,
    notes: Vec<Note>,
    labels: Vec<String>,
    calls: Vec<String>,
    queries: Vec<String>,
    script: HashMap<String, Vec<Reply>>,
    next_id: u64,
    page_size: usize,
    /// The merge request's head commit, `HEAD_SHA` unless a test pushes.
    head: String,
}

/// The part of GitLab's API the client talks to, with the state of one merge
/// request and a script of failures per route ("POST /approve", the path
/// counted from the merge request's).
#[derive(Clone)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn on(&self, route: &str, replies: impl IntoIterator<Item = Reply>) {
        self.st().script.entry(route.into()).or_default().extend(replies);
    }

    fn called(&self) -> Vec<String> {
        self.st().calls.clone()
    }

    /// How many requests went to the route.
    fn count(&self, route: &str) -> usize {
        self.called().iter().filter(|c| *c == route).count()
    }

    fn add_note(&self, author: u64, system: bool, body: &str) -> Note {
        let mut st = self.st();
        let mut n = Note { id: st.next_id, body: body.into(), system, ..Default::default() };
        n.author.id = author;
        st.next_id += 1;
        st.notes.push(n.clone());
        n
    }

    fn note_bodies(&self) -> Vec<String> {
        self.st().notes.iter().map(|n| n.body.clone()).collect()
    }

    fn approve_as(&self, id: u64) {
        self.st().approved_by.insert(id);
    }

    fn approved(&self) -> bool {
        self.st().approved_by.contains(&BOT_ID)
    }

    fn serve(&self, r: &Req) -> Resp {
        let mut st = self.st();
        let path = r.path.strip_prefix(MR_PREFIX).unwrap_or(&r.path);
        let route = format!("{} {}", r.method, if path.is_empty() { "/" } else { path });
        st.calls.push(route.clone());
        st.queries.push(r.query.clone());
        if r.header("PRIVATE-TOKEN") != Some("s3cret") {
            return Resp::new(401, "unauthorized");
        }
        let next = st.script.get_mut(&route).filter(|q| !q.is_empty()).map(|q| q.remove(0));
        if let Some(next) = &next
            && !next.apply
        {
            return next.resp();
        }
        let natural = natural(&mut st, r, &route);
        match next {
            Some(next) => next.resp(),
            None => natural,
        }
    }
}

impl Reply {
    fn resp(&self) -> Resp {
        let mut r = Resp::new(self.status, self.body.clone());
        if let Some((k, v)) = &self.header {
            r = r.header(k, v);
        }
        r
    }
}

fn json_resp(status: u16, v: Value) -> Resp {
    Resp::new(status, v.to_string())
}

/// Does what the request asks and returns GitLab's answer to it.
fn natural(st: &mut State, r: &Req, route: &str) -> Resp {
    let input = r.json();
    let field = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match route {
        "GET /user" => json_resp(200, json!({ "id": BOT_ID })),
        "GET /approvals" => {
            let by: Vec<Value> = st.approved_by.iter().map(|id| json!({ "user": { "id": id } })).collect();
            json_resp(200, json!({ "approved_by": by }))
        }
        "POST /approve" => {
            if st.approved_by.contains(&BOT_ID) {
                return Resp::new(401, "");
            }
            if field("sha") != st.head {
                return Resp::new(409, "");
            }
            st.approved_by.insert(BOT_ID);
            json_resp(201, json!({}))
        }
        "POST /unapprove" => {
            if !st.approved_by.remove(&BOT_ID) {
                return Resp::new(404, "");
            }
            json_resp(201, json!({}))
        }
        "GET /notes" => {
            let page: usize = r.query_get("page").and_then(|p| p.parse().ok()).unwrap_or(1).max(1);
            let lo = ((page - 1) * st.page_size).min(st.notes.len());
            let hi = (lo + st.page_size).min(st.notes.len());
            let resp = json_resp(200, serde_json::to_value(&st.notes[lo..hi]).unwrap());
            if hi < st.notes.len() { resp.header("X-Next-Page", &(page + 1).to_string()) } else { resp }
        }
        "POST /notes" => {
            let mut n = Note { id: st.next_id, body: field("body"), ..Default::default() };
            n.author.id = BOT_ID;
            st.next_id += 1;
            st.notes.push(n.clone());
            json_resp(201, serde_json::to_value(n).unwrap())
        }
        _ if route.starts_with("PUT /notes/") || route.starts_with("DELETE /notes/") => {
            let id: u64 = route.rsplit('/').next().unwrap().parse().unwrap();
            let Some(at) = st.notes.iter().position(|n| n.id == id) else {
                return Resp::new(404, "");
            };
            if route.starts_with("PUT") {
                st.notes[at].body = field("body");
                return json_resp(200, serde_json::to_value(&st.notes[at]).unwrap());
            }
            st.notes.remove(at);
            Resp::new(204, "")
        }
        "GET /" => json_resp(200, json!({ "iid": 3, "labels": st.labels, "sha": st.head })),
        "PUT /" => {
            for l in field("remove_labels").split(',') {
                st.labels.retain(|x| x != l);
            }
            let add = field("add_labels");
            if !add.is_empty() {
                st.labels.push(add);
            }
            json_resp(200, json!({ "iid": 3 }))
        }
        _ => panic!("fake GitLab: no route {route}"),
    }
}

/// The fake, a client of it, and the pauses the client took.
fn new_fake() -> (Fake, Client, Arc<Mutex<Vec<Duration>>>, common::Server) {
    let fake =
        Fake(Arc::new(Mutex::new(State { next_id: 1, page_size: 100, head: HEAD_SHA.into(), ..Default::default() })));
    let f = fake.clone();
    let srv = serve(move |r| f.serve(r));
    let slept = Arc::new(Mutex::new(Vec::new()));
    let s = slept.clone();
    let mut c = Client::new(srv.url.clone(), "s3cret", "7", "3", "test");
    c.sleep = Some(Arc::new(move |d| s.lock().unwrap().push(d)));
    (fake, c, slept, srv)
}

fn secs(s: &[u64]) -> Vec<Duration> {
    s.iter().map(|&s| Duration::from_secs(s)).collect()
}

// --- retry -------------------------------------------------------------------

#[test]
fn send_retries_server_errors_then_succeeds() {
    let (f, c, slept, _srv) = new_fake();
    f.on("GET /user", [reply(503), reply(502)]);
    let me: glkit::gitlab::User = c.send("GET", "/user", None).unwrap().json().unwrap();
    assert_eq!(me.id, BOT_ID);
    assert_eq!(*slept.lock().unwrap(), secs(&[2, 5]));
    assert_eq!(f.count("GET /user"), 3);
}

/// A client's own delays replace the package's: five retries doubling, say,
/// or none at all.
#[test]
fn send_uses_the_clients_retry_delays() {
    let (f, mut c, slept, _srv) = new_fake();
    c.retry_delays = Some(secs(&[1, 2, 4, 8, 16]));
    f.on("GET /user", vec![reply(500); 10]);
    assert!(c.send("GET", "/user", None).is_err());
    assert_eq!(f.count("GET /user"), 6);
    assert_eq!(*slept.lock().unwrap(), secs(&[1, 2, 4, 8, 16]));

    c.retry_delays = Some(Vec::new());
    let before = f.count("GET /user");
    f.on("GET /user", [reply(503)]);
    assert!(c.send("GET", "/user", None).is_err());
    assert_eq!(f.count("GET /user") - before, 1, "an empty vector means no retries");
}

#[test]
fn user_id_is_asked_once() {
    let (f, c, _, _srv) = new_fake();
    for _ in 0..3 {
        assert_eq!(c.user_id().unwrap(), BOT_ID);
    }
    assert_eq!(f.count("GET /user"), 1);
}

#[test]
fn approved_by_me() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(OTHER_ID);
    assert!(!c.approved_by_me().unwrap());
    f.approve_as(BOT_ID);
    assert!(c.approved_by_me().unwrap());
}

#[test]
fn send_gives_up_after_the_last_delay() {
    let (f, c, slept, _srv) = new_fake();
    f.on("GET /user", vec![Reply { status: 500, body: "boom".into(), ..Default::default() }; 10]);
    let err = c.send("GET", "/user", None).unwrap_err();
    let api = err.api().unwrap();
    assert!(api.status == 500 && api.attempts == 4, "{err}");
    assert_eq!(slept.lock().unwrap().len(), 3);
    assert_eq!(f.count("GET /user"), 4);
    let msg = err.to_string();
    assert!(msg.contains("HTTP 500: boom") && msg.contains("after 4 attempts"), "{msg}");
}

#[test]
fn send_does_not_retry_client_errors() {
    let (f, c, slept, _srv) = new_fake();
    f.on("GET /user", [Reply { status: 403, body: "no".into(), ..Default::default() }]);
    let err = c.send("GET", "/user", None).unwrap_err();
    assert!(err.to_string().contains("HTTP 403"), "{err}");
    assert!(slept.lock().unwrap().is_empty());
    assert_eq!(f.count("GET /user"), 1);
}

#[test]
fn send_honours_retry_after_up_to_the_cap() {
    let (f, c, slept, _srv) = new_fake();
    let after = |v: &str| Reply { status: 429, header: Some(("Retry-After", v.into())), ..Default::default() };
    f.on("GET /user", [after("7"), after("3600"), after("soon")]);
    c.send("GET", "/user", None).unwrap();
    assert_eq!(*slept.lock().unwrap(), [Duration::from_secs(7), MAX_RETRY_AFTER, Duration::from_secs(10)]);
}

/// Retry-After may be a date: one in the past is no pause, one far ahead is
/// the cap.
#[test]
fn send_honours_retry_after_as_a_date() {
    let (f, c, slept, _srv) = new_fake();
    let hour = Duration::from_secs(3600);
    let past = httpdate::fmt_http_date(SystemTime::now() - hour);
    let ahead = httpdate::fmt_http_date(SystemTime::now() + hour);
    let after = |v: String| Reply { status: 503, header: Some(("Retry-After", v)), ..Default::default() };
    f.on("GET /user", [after(past), after(ahead)]);
    c.send("GET", "/user", None).unwrap();
    assert_eq!(*slept.lock().unwrap(), [Duration::ZERO, MAX_RETRY_AFTER]);
}

#[test]
fn send_retries_network_errors() {
    let (_, mut c, slept, _srv) = new_fake();
    c.api = dead_url();
    let err = c.send("GET", "/user", None).unwrap_err();
    let api = err.api().unwrap();
    assert!(api.status == 0 && api.attempts == 4, "{err}");
    assert_eq!(slept.lock().unwrap().len(), 3);
}

#[test]
fn errors_never_carry_the_token() {
    let (f, mut c, _, _srv) = new_fake();
    f.on("GET /user", [Reply { status: 400, body: "bad header PRIVATE-TOKEN: s3cret".into(), ..Default::default() }]);
    let err = c.send("GET", "/user", None).unwrap_err().to_string();
    assert!(!err.contains("s3cret") && err.contains("***"), "{err}");
    c.api = format!("{}/s3cret", dead_url());
    let err = c.send("GET", "/user", None).unwrap_err().to_string();
    assert!(!err.contains("s3cret"), "network error {err}");
    // A URL the request cannot even be built from.
    c.api = "http://bad host/s3cret".into();
    let err = c.send("GET", "/user", None).unwrap_err().to_string();
    assert!(!err.contains("s3cret"), "request error {err}");
}

#[test]
fn is_not_found() {
    let (_, c, _, _srv) = new_fake();
    let err = c.send("POST", &format!("{MR_PREFIX}/unapprove"), None).unwrap_err();
    assert!(err.is_not_found());
    assert!(!Error::Other("x".into()).is_not_found());
}

#[test]
fn all_follows_pages() {
    let (f, c, _, _srv) = new_fake();
    f.st().page_size = 2;
    for i in 0..5 {
        f.add_note(BOT_ID, false, &format!("n{i}"));
    }
    let got: Vec<Note> = c.all(&format!("{MR_PREFIX}/notes")).unwrap();
    assert!(got.len() == 5 && got[4].body == "n4");
    assert_eq!(f.count("GET /notes"), 3);
}

/// A path with a query of its own keeps it on every page.
#[test]
fn all_keeps_the_paths_query() {
    let (f, c, _, _srv) = new_fake();
    f.st().page_size = 2;
    for i in 0..3 {
        f.add_note(BOT_ID, false, &format!("n{i}"));
    }
    let got: Vec<Note> = c.all(&format!("{MR_PREFIX}/notes?sort=asc")).unwrap();
    assert_eq!(got.len(), 3);
    let queries = f.st().queries.clone();
    assert_eq!(queries.len(), 2);
    for (i, raw) in queries.iter().enumerate() {
        let q: HashMap<String, String> = form_urlencoded::parse(raw.as_bytes()).into_owned().collect();
        assert!(q["sort"] == "asc" && q["per_page"] == "100" && q["page"] == (i + 1).to_string(), "query {raw}");
    }
}

/// A retried write sends its body again, whole.
#[test]
fn send_resends_the_body_on_retry() {
    let (f, c, _, _srv) = new_fake();
    f.on("POST /notes", [reply(502)]);
    c.create_note("hello").unwrap();
    assert_eq!(f.note_bodies(), ["hello"]);
    assert_eq!(f.count("POST /notes"), 2);
}

/// An answer that is not JSON will not be any better next time.
#[test]
fn send_does_not_retry_an_answer_it_cannot_read() {
    let (f, c, slept, _srv) = new_fake();
    f.on("GET /user", [Reply { status: 200, body: "<html>".into(), ..Default::default() }]);
    let err = c.send("GET", "/user", None).unwrap().json::<glkit::gitlab::User>().unwrap_err();
    assert!(err.to_string().contains("GET /user"), "{err}");
    assert!(slept.lock().unwrap().is_empty());
    assert_eq!(f.count("GET /user"), 1);
}

/// An empty answer, as to a DELETE, is the default.
#[test]
fn send_takes_an_empty_answer() {
    let (f, c, _, _srv) = new_fake();
    f.on("GET /user", [reply(204)]);
    let me: glkit::gitlab::User = c.send("GET", "/user", None).unwrap().json().unwrap();
    assert_eq!(me.id, 0);
}

/// GitLab's answer goes into the error cut to 300 characters, not bytes.
#[test]
fn send_cuts_the_detail() {
    let (f, c, _, _srv) = new_fake();
    f.on("GET /user", [Reply { status: 400, body: "é".repeat(1000), ..Default::default() }]);
    let err = c.send("GET", "/user", None).unwrap_err();
    assert_eq!(err.api().unwrap().detail, "é".repeat(300));
}

/// A request that runs out of time says so.
#[test]
fn send_says_a_timeout_is_one() {
    let srv = serve(|_| {
        std::thread::sleep(Duration::from_secs(1));
        Resp::ok("{}")
    });
    let mut c = Client::new(srv.url.clone(), "s3cret", "7", "3", "test");
    c.agent = glkit::gitlab::agent(Some(Duration::from_millis(50)));
    c.retry_delays = Some(Vec::new());
    let err = c.send("GET", "/user", None).unwrap_err();
    let api = err.api().unwrap();
    assert!(api.status == 0 && api.timed_out(), "{err}");
}

// --- approval ----------------------------------------------------------------

#[test]
fn set_approval_gives_it_for_the_head() {
    let (f, c, _, _srv) = new_fake();
    assert!(c.set_approval(true, HEAD_SHA).unwrap());
    assert!(f.approved());
    assert_eq!(f.called(), ["GET /user", "GET /approvals", "GET /", "POST /approve"]);
}

/// An approval the bot holds may be the previous head's, still to be removed
/// by GitLab: it is withdrawn and given again, in that order.
#[test]
fn set_approval_renews_one_it_holds() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    assert!(c.set_approval(true, HEAD_SHA).unwrap());
    assert!(f.approved());
    assert_eq!(f.called(), ["GET /user", "GET /approvals", "GET /", "POST /unapprove", "POST /approve"]);
}

#[test]
fn set_approval_without_head() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    let ApprovalFailed { stands, error } = c.set_approval(true, "").unwrap_err();
    assert!(stands && error.to_string().contains("no MR head commit"), "{error}");
    assert_eq!(f.count("POST /unapprove") + f.count("POST /approve"), 0);
}

/// The head moves between the check and the approve: GitLab refuses an
/// approval for a sha that is not the head any more.
#[test]
fn set_approval_for_a_stale_head_fails() {
    let (f, c, _, _srv) = new_fake();
    f.on("GET /", [Reply { status: 200, body: r#"{"iid": 3, "sha": "old"}"#.into(), ..Default::default() }]);
    let e = c.set_approval(true, "old").unwrap_err();
    assert!(!e.stands && e.to_string().contains("HTTP 409") && !f.approved(), "{e}");
}

/// A job of an older commit that finishes after the newer one approved
/// leaves the newer approval alone: no withdraw, no approve for the old sha.
#[test]
fn set_approval_late_job_keeps_the_newer_approval() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    assert_eq!(c.set_approval_outcome(true, "old").unwrap(), Outcome::Stale { stands: true });
    assert!(f.approved());
    assert_eq!(f.called(), ["GET /user", "GET /approvals", "GET /"]);
}

/// A late job whose commit failed does not take back the approval the newer
/// commit got.
#[test]
fn set_approval_late_job_does_not_withdraw() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    assert_eq!(c.set_approval_outcome(false, "old").unwrap(), Outcome::Stale { stands: true });
    assert!(c.set_approval(false, "old").unwrap(), "set_approval: the approval stands");
    assert!(f.approved());
    assert_eq!(f.count("POST /unapprove"), 0, "{:?}", f.called());
}

/// A late job with nothing to withdraw does not even read the head.
#[test]
fn set_approval_late_job_nothing_to_withdraw() {
    let (f, c, _, _srv) = new_fake();
    assert_eq!(c.set_approval_outcome(false, "old").unwrap(), Outcome::Nothing);
    assert_eq!(f.count("GET /"), 0, "{:?}", f.called());
}

/// A late job that wants an approval the bot does not hold: nothing
/// written, and nothing stands.
#[test]
fn set_approval_late_job_without_approval() {
    let (f, c, _, _srv) = new_fake();
    assert_eq!(c.set_approval_outcome(true, "old").unwrap(), Outcome::Stale { stands: false });
    assert!(!c.set_approval(true, "old").unwrap());
    assert_eq!(f.count("POST /approve"), 0, "{:?}", f.called());
}

/// When the head cannot be read the job goes on as before; GitLab still
/// refuses an approval for a stale sha.
#[test]
fn set_approval_head_unreadable() {
    let (f, c, _, _srv) = new_fake();
    f.on("GET /", [Reply { status: 403, body: "nope".into(), ..Default::default() }]);
    assert!(c.set_approval(true, HEAD_SHA).unwrap());
    assert!(f.approved());
}

#[test]
fn head_moved() {
    let (f, c, _, _srv) = new_fake();
    for (sha, want) in [(HEAD_SHA, false), ("old", true), ("", false)] {
        assert_eq!(c.head_moved(sha).unwrap(), want, "head_moved({sha:?})");
    }
    assert_eq!(f.count("GET /"), 2, "{:?}", f.called());
    // A merge request GitLab reports without a head is not taken as moved.
    f.st().head.clear();
    assert!(!c.head_moved("old").unwrap());
}

#[test]
fn outcome_stands_and_says() {
    for (o, stands, says) in [
        (Outcome::Given, true, "given"),
        (Outcome::Already, true, "already"),
        (Outcome::Removed, false, "removed"),
        (Outcome::Nothing, false, "nothing"),
        (Outcome::Stale { stands: true }, true, "stale"),
        (Outcome::Stale { stands: false }, false, "stale"),
    ] {
        assert_eq!((o.stands(), o.to_string().as_str()), (stands, says), "{o:?}");
    }
}

/// Both answers are lost: the unapprove worked and its retry would get 404,
/// the approve worked and its retry gets 401. The approval there is this
/// head's.
#[test]
fn set_approval_answers_lost() {
    let (f, c, slept, _srv) = new_fake();
    f.approve_as(BOT_ID);
    f.on("POST /unapprove", [lost(503)]);
    f.on("POST /approve", [lost(502)]);
    assert!(c.set_approval(true, HEAD_SHA).unwrap());
    assert!(f.approved());
    assert_eq!(slept.lock().unwrap().len(), 2);
}

/// The approve worked but its answer is lost and the retries fail to the
/// end: the approvals say it stands.
#[test]
fn set_approval_answer_lost_every_time() {
    let (f, c, _, _srv) = new_fake();
    f.on("POST /approve", [lost(503), reply(503), reply(503), reply(503)]);
    assert!(c.set_approval(true, HEAD_SHA).unwrap());
}

/// Withdrawing the earlier approval failed and the approve fails as well:
/// the error says both, and the bot does not claim an approval.
#[test]
fn set_approval_withdraw_fails_then_approve_fails() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    f.on("POST /unapprove", [Reply { status: 403, body: "nope".into(), ..Default::default() }]);
    let e = c.set_approval(true, HEAD_SHA).unwrap_err();
    let msg = e.to_string();
    assert!(!e.stands && msg.contains("HTTP 401") && msg.contains("withdrawing the earlier approval first"), "{msg}");
    assert!(e.error.has_status(&[401]));
}

#[test]
fn set_approval_withdraws() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    assert!(!c.set_approval(false, HEAD_SHA).unwrap());
    assert!(!f.approved());
    assert_eq!(f.called(), ["GET /user", "GET /approvals", "GET /", "POST /unapprove"]);
}

/// Nothing to withdraw: no write at all.
#[test]
fn set_approval_nothing_to_withdraw() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(OTHER_ID);
    assert!(!c.set_approval(false, HEAD_SHA).unwrap());
    assert_eq!(f.count("POST /unapprove"), 0);
}

/// The unapprove worked and its answer is lost: the retry gets 404, the
/// approvals show it gone.
#[test]
fn set_approval_withdraw_answer_lost() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    f.on("POST /unapprove", [lost(503)]);
    assert!(!c.set_approval(false, HEAD_SHA).unwrap());
    assert!(!f.approved());
}

/// The unapprove fails and the approval is still there: the bot says so,
/// with the error.
#[test]
fn set_approval_withdraw_fails() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(BOT_ID);
    f.on("POST /unapprove", [Reply { status: 403, body: "nope".into(), ..Default::default() }]);
    let e = c.set_approval(false, HEAD_SHA).unwrap_err();
    assert!(e.stands && e.to_string().contains("HTTP 403"), "{e}");
}

#[test]
fn set_approval_only_counts_the_bots_own() {
    let (f, c, _, _srv) = new_fake();
    f.approve_as(OTHER_ID);
    assert!(c.set_approval(true, HEAD_SHA).unwrap());
    assert_eq!(f.count("POST /unapprove"), 0);
}

#[test]
fn set_approval_outcome() {
    type Script = fn(&Fake);
    // Name, approval held, approval wanted, failures, what comes of it (Err: whether it stands).
    type Case = (&'static str, bool, bool, Option<Script>, Result<Outcome, bool>);
    let cases: [Case; 7] = [
        ("given", false, true, None, Ok(Outcome::Given)),
        ("renewed", true, true, None, Ok(Outcome::Given)),
        ("answer lost", false, true, Some(|f| f.on("POST /approve", [lost(503)])), Ok(Outcome::Already)),
        ("approve refused", false, true, Some(|f| f.on("POST /approve", [reply(403)])), Err(false)),
        ("removed", true, false, None, Ok(Outcome::Removed)),
        ("nothing to remove", false, false, None, Ok(Outcome::Nothing)),
        ("removal fails", true, false, Some(|f| f.on("POST /unapprove", [reply(403)])), Err(true)),
    ];
    for (name, held, want, script, expect) in cases {
        let run = |outcome: bool| {
            let (f, c, _, _srv) = new_fake();
            if held {
                f.approve_as(BOT_ID);
            }
            if let Some(s) = script {
                s(&f);
            }
            if outcome {
                c.set_approval_outcome(want, HEAD_SHA).map_err(|e| e.stands)
            } else {
                // set_approval is the same call without the outcome.
                c.set_approval(want, HEAD_SHA)
                    .map(|stands| if stands { Outcome::Given } else { Outcome::Nothing })
                    .map_err(|e| e.stands)
            }
        };
        assert_eq!(run(true), expect, "{name}");
        let stands = |r: Result<Outcome, bool>| r.map_or_else(|s| s, Outcome::stands);
        assert_eq!(stands(run(false)), stands(expect), "{name}: set_approval");
    }
}

#[test]
fn set_approval_outcome_when_the_approvals_cannot_be_read() {
    let (f, c, _, _srv) = new_fake();
    f.on("GET /approvals", [reply(403)]);
    let e = c.set_approval_outcome(true, HEAD_SHA).unwrap_err();
    assert!(!e.stands && e.error.has_status(&[403]));
}

// --- notes -------------------------------------------------------------------

fn key(body: &str) -> Option<String> {
    let i = body.find("<!-- key=")?;
    let rest = body[i + "<!-- key=".len()..].trim();
    Some(rest.strip_suffix(" -->").unwrap_or(rest).to_string())
}

fn note(k: &str, text: &str) -> String {
    format!("{text}\n<!-- key={k} -->")
}

#[test]
fn keep_note_posts_the_first_one() {
    let (f, c, _, _srv) = new_fake();
    c.keep_note(&note("a", "one"), key).unwrap();
    assert_eq!(f.note_bodies(), [note("a", "one")]);
}

#[test]
fn keep_note_edits_the_same_key_in_place() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(BOT_ID, false, &note("a", "one"));
    c.keep_note(&note("a", "two"), key).unwrap();
    assert_eq!(f.note_bodies(), [note("a", "two")]);
    assert_eq!(f.count("POST /notes"), 0);
}

#[test]
fn keep_note_leaves_an_unchanged_one_alone() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(BOT_ID, false, &note("a", "one"));
    c.keep_note(&(note("a", "one") + "\n"), key).unwrap();
    assert_eq!(f.count("PUT /notes/1") + f.count("POST /notes"), 0, "{:?}", f.called());
}

/// A new verdict is a new note at the bottom, the old ones go after it.
#[test]
fn keep_note_posts_a_new_key_and_deletes_the_old() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(BOT_ID, false, &note("a", "one"));
    f.add_note(BOT_ID, false, &note("a", "one again"));
    c.keep_note(&note("b", "two"), key).unwrap();
    assert_eq!(f.note_bodies(), [note("b", "two")]);
    let calls = f.called();
    let post = calls.iter().position(|c| c == "POST /notes").unwrap();
    for del in ["DELETE /notes/1", "DELETE /notes/2"] {
        let i = calls.iter().position(|c| c == del);
        assert!(i.is_some_and(|i| i > post), "an old note went before the new one came: {calls:?}");
    }
}

/// The verdict is the latest note's: that one is edited, older ones of
/// other verdicts go, and nobody is notified.
#[test]
fn keep_note_edits_the_latest_and_deletes_the_older() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(BOT_ID, false, &note("a", "one"));
    f.add_note(BOT_ID, false, &note("b", "two"));
    c.keep_note(&note("b", "two, reworded"), key).unwrap();
    assert_eq!(f.note_bodies(), [note("b", "two, reworded")]);
    assert_eq!((f.count("POST /notes"), f.count("PUT /notes/2"), f.count("DELETE /notes/1")), (0, 1, 1));
}

/// A failed edit deletes nothing.
#[test]
fn keep_note_keeps_the_old_when_the_edit_fails() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(BOT_ID, false, &note("a", "one"));
    f.add_note(BOT_ID, false, &note("b", "two"));
    f.on("PUT /notes/2", [reply(403)]);
    assert!(c.keep_note(&note("b", "two, reworded"), key).is_err());
    assert_eq!(f.note_bodies(), [note("a", "one"), note("b", "two")]);
}

/// A failed post leaves the old note.
#[test]
fn keep_note_keeps_the_old_when_the_post_fails() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(BOT_ID, false, &note("a", "one"));
    f.on("POST /notes", [reply(403)]);
    assert!(c.keep_note(&note("b", "two"), key).is_err());
    assert_eq!(f.note_bodies(), [note("a", "one")]);
}

/// Only the bot's own, human-written, marked notes are the tool's.
#[test]
fn keep_note_ignores_other_peoples_notes() {
    let (f, c, _, _srv) = new_fake();
    f.add_note(OTHER_ID, false, &note("a", "pasted marker"));
    f.add_note(BOT_ID, true, &note("a", "system"));
    f.add_note(BOT_ID, false, "no marker");
    c.keep_note(&note("a", "one"), key).unwrap();
    let got = f.note_bodies();
    assert!(got.len() == 4 && got[3] == note("a", "one"), "{got:?}");
}

#[test]
fn delete_notes_ignores_one_that_is_gone() {
    let (f, c, _, _srv) = new_fake();
    let n = f.add_note(BOT_ID, false, "x");
    c.delete_notes(&[Note { id: 99, ..Default::default() }, n]).unwrap();
    assert!(f.note_bodies().is_empty());
    f.on("DELETE /notes/5", [reply(403)]);
    assert!(c.delete_notes(&[Note { id: 5, ..Default::default() }]).is_err(), "a 403 is an error");
}

// --- labels ------------------------------------------------------------------

fn labels(f: &Fake) -> Vec<String> {
    f.st().labels.clone()
}

fn set_labels(f: &Fake, l: &[&str]) {
    f.st().labels = l.iter().map(|s| s.to_string()).collect();
}

#[test]
fn set_label_swaps_within_the_scope() {
    let (f, c, _, _srv) = new_fake();
    set_labels(&f, &["bug", "x::blocked"]);
    c.set_label("x::passed", &["x::passed", "x::blocked", "x::error"]).unwrap();
    assert_eq!(labels(&f), ["bug", "x::passed"]);
}

#[test]
fn set_label_writes_nothing_when_right() {
    let (f, c, _, _srv) = new_fake();
    set_labels(&f, &["x::passed"]);
    c.set_label("x::passed", &["x::passed", "x::blocked"]).unwrap();
    assert_eq!(f.count("PUT /"), 0);
}

#[test]
fn set_label_only_adds() {
    let (f, c, _, _srv) = new_fake();
    set_labels(&f, &["bug"]);
    c.set_label("x::passed", &["x::passed", "x::blocked"]).unwrap();
    assert_eq!(labels(&f), ["bug", "x::passed"]);
}

/// The wanted label is there already, a sibling with it: only the sibling
/// goes.
#[test]
fn set_label_only_removes() {
    let (f, c, _, _srv) = new_fake();
    set_labels(&f, &["x::blocked", "x::passed"]);
    c.set_label("x::passed", &["x::passed", "x::blocked"]).unwrap();
    assert_eq!(labels(&f), ["x::passed"]);
}

#[test]
fn set_label_clears() {
    let (f, c, _, _srv) = new_fake();
    set_labels(&f, &["x::blocked", "bug"]);
    c.set_label("", &["x::passed", "x::blocked"]).unwrap();
    assert_eq!(labels(&f), ["bug"]);
}

// --- environment -------------------------------------------------------------

#[test]
fn from_env() {
    let mut vars: HashMap<&str, &str> = HashMap::new();
    let make =
        |vars: &HashMap<&str, &str>| Client::from_env_with("tool", "T_TOKEN", |k| vars.get(k).map(|v| v.to_string()));
    let err = make(&vars).unwrap_err().to_string();
    assert!(err.contains("T_TOKEN is not set"), "{err}");
    vars.insert("T_TOKEN", "s3cret");
    let err = make(&vars).unwrap_err().to_string();
    assert!(err.contains("not a merge request pipeline"), "{err}");
    vars.extend([
        ("CI_API_V4_URL", "https://gitlab.example/api/v4/"),
        ("CI_PROJECT_ID", "7"),
        ("CI_MERGE_REQUEST_IID", "3"),
    ]);
    let c = make(&vars).unwrap();
    assert!(c.api == "https://gitlab.example/api/v4" && c.token == "s3cret" && c.prog == "tool", "{c:?}");
}

#[test]
fn head_prefers_the_source_branch_sha() {
    let mut vars: HashMap<&str, &str> =
        HashMap::from([("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA", ""), ("CI_COMMIT_SHA", "merge")]);
    assert_eq!(mrci::head_with(|k| vars.get(k).map(|v| v.to_string())), "merge");
    vars.insert("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA", "source");
    assert_eq!(mrci::head_with(|k| vars.get(k).map(|v| v.to_string())), "source");
}

#[test]
fn marker_key() {
    let k = mrci::marker_key(&regex::Regex::new(r"<!-- tool(?: key=([0-9a-f]{4}))? -->$").unwrap());
    for (body, want) in [
        ("verdict\n<!-- tool key=beef -->\n", Some("beef")),
        ("old note\n<!-- tool -->", Some("")),
        ("<!-- tool key=beef --> and then", None),
        ("no marker", None),
    ] {
        assert_eq!(k(body).as_deref(), want, "{body:?}");
    }
}

/// The client goes to other threads: a bot serves several merge requests at once.
#[test]
fn client_is_send_and_sync() {
    fn check<T: Send + Sync + Clone>() {}
    check::<Client>();
}
