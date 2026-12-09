//! The HTTP side of the fake: requests in, GitLab's answers out.

use super::{Fault, MrRec, NoteRec, Request, Response, State, lock};
use crate::gitlab::{ApprovalRule, CommitStatus};
use serde_json::{Map, Value, json};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub(super) fn spawn(server: Arc<tiny_http::Server>, state: Arc<Mutex<State>>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        for rq in server.incoming_requests() {
            let state = state.clone();
            std::thread::spawn(move || serve(rq, &state));
        }
    })
}

fn serve(mut rq: tiny_http::Request, state: &Mutex<State>) {
    let (path, query) = match rq.url().split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (rq.url().to_string(), String::new()),
    };
    let mut body = Vec::new();
    let _ = rq.as_reader().read_to_end(&mut body);
    let req = Request {
        method: rq.method().as_str().to_uppercase(),
        path,
        query,
        headers: rq.headers().iter().map(|h| (h.field.to_string(), h.value.to_string())).collect(),
        body,
        user: None,
    };
    // A bug in the fake answers 500 with what went wrong, not a dropped
    // connection the client would retry.
    let resp = std::panic::catch_unwind(AssertUnwindSafe(|| answer(req, state))).unwrap_or_else(|p| {
        let what = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        Response::json(500, &json!({ "message": format!("gitlabtest: {what}") }))
    });
    let mut out = tiny_http::Response::from_data(resp.body).with_status_code(resp.status);
    for (k, v) in resp.headers {
        if let Ok(h) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            out.add_header(h);
        }
    }
    let _ = rq.respond(out);
}

fn answer(mut req: Request, state: &Mutex<State>) -> Response {
    let (fault, handlers) = {
        let mut s = lock(state);
        let token = req
            .header("PRIVATE-TOKEN")
            .or_else(|| req.header("Authorization").and_then(|a| a.strip_prefix("Bearer ")))
            .map(str::to_string);
        req.user = token.and_then(|t| s.users.iter().find(|u| u.token == t)).map(|u| u.username.clone());
        s.log.push(req.clone());
        let fault = s.faults.iter_mut().find(|f| f.matches(&req.method, &req.path)).map(|f| {
            f.times -= 1;
            f.clone()
        });
        (fault, s.handlers.clone())
    };
    if let Some(f) = &fault {
        if !f.delay.is_zero() {
            std::thread::sleep(f.delay);
        }
        if let (false, Some(status)) = (f.lose_answer, f.status) {
            return failure(status, f);
        }
    }
    let resp = match handlers.iter().find_map(|h| h(&req)) {
        Some(r) => r,
        None => route(&req, &mut lock(state)),
    };
    match fault {
        Some(f) if f.lose_answer => failure(f.status.unwrap_or(502), &f),
        _ => resp,
    }
}

fn failure(status: u16, f: &Fault) -> Response {
    let mut r = Response::new(status, format!("{status} (gitlabtest fault)"));
    if let Some(ra) = &f.retry_after {
        r = r.header("Retry-After", ra);
    }
    r
}

fn ok(v: Value) -> Response {
    Response::json(200, &v)
}

fn created(v: Value) -> Response {
    Response::json(201, &v)
}

fn message(status: u16, msg: &str) -> Response {
    Response::json(status, &json!({ "message": msg }))
}

fn not_found(what: &str) -> Response {
    message(404, &format!("404 {what} Not Found"))
}

fn missing(param: &str) -> Response {
    Response::json(400, &json!({ "error": format!("{param} is missing") }))
}

/// The parameters of a request: the JSON body, a form body, or the query,
/// as GitLab takes them all.
struct Params {
    json: Map<String, Value>,
    form: Vec<(String, String)>,
}

impl Params {
    fn new(req: &Request) -> Self {
        let json = match req.json() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut form: Vec<(String, String)> = Vec::new();
        if req.header("Content-Type").is_some_and(|c| c.starts_with("application/x-www-form-urlencoded")) {
            form.extend(form_urlencoded::parse(&req.body).into_owned());
        }
        form.extend(form_urlencoded::parse(req.query.as_bytes()).into_owned());
        Params { json, form }
    }

    fn get(&self, name: &str) -> Option<Value> {
        match self.json.get(name) {
            Some(Value::Null) | None => self.form.iter().find(|(k, _)| k == name).map(|(_, v)| json!(v)),
            Some(v) => Some(v.clone()),
        }
    }

    fn str(&self, name: &str) -> Option<String> {
        self.get(name).map(|v| match v {
            Value::String(s) => s,
            other => other.to_string(),
        })
    }

    /// A list given as `a,b` or as an array.
    fn list(&self, name: &str) -> Option<Vec<String>> {
        Some(match self.get(name)? {
            Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            Value::String(s) => s.split(',').map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect(),
            _ => Vec::new(),
        })
    }
}

/// One page of `items`, with GitLab's paging headers.
fn page(req: &Request, s: &State, items: Vec<Value>) -> Response {
    let max = s.max_per_page.min(100);
    let per_page = req.query_get("per_page").and_then(|p| p.parse().ok()).unwrap_or(20usize).clamp(1, max);
    let page = req.query_get("page").and_then(|p| p.parse().ok()).unwrap_or(1usize).max(1);
    let total = items.len();
    let pages = total.div_ceil(per_page).max(1);
    let body: Vec<Value> = items.into_iter().skip((page - 1) * per_page).take(per_page).collect();
    let next = if page < pages { (page + 1).to_string() } else { String::new() };
    let prev = if page > 1 { (page - 1).to_string() } else { String::new() };
    ok(Value::Array(body))
        .header("X-Page", &page.to_string())
        .header("X-Per-Page", &per_page.to_string())
        .header("X-Total", &total.to_string())
        .header("X-Total-Pages", &pages.to_string())
        .header("X-Next-Page", &next)
        .header("X-Prev-Page", &prev)
}

fn decode(seg: &str) -> String {
    percent_encoding::percent_decode_str(seg).decode_utf8_lossy().into_owned()
}

fn user_value(s: &State, id: u64) -> Value {
    let u = s.user(id);
    json!({ "id": u.id, "username": u.username, "name": u.username, "state": "active",
            "web_url": format!("{}/{}", s.url, u.username) })
}

fn route(req: &Request, s: &mut State) -> Response {
    let Some(rest) = req.path.strip_prefix("/api/v4/") else { return not_found("") };
    let Some(uid) = req.user.as_ref().map(|u| s.user_by_name(u).id) else {
        return message(401, "401 Unauthorized");
    };
    let segs: Vec<String> = rest.split('/').map(decode).collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let params = Params::new(req);
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", ["user"]) => ok(user_value(s, uid)),
        (_, ["projects", p, rest @ ..]) => match s.project_index(p) {
            Some(pi) => project(req, s, &params, uid, pi, rest),
            None => not_found("Project"),
        },
        _ => not_found(""),
    }
}

fn project(req: &Request, s: &mut State, params: &Params, uid: u64, pi: usize, rest: &[&str]) -> Response {
    match (req.method.as_str(), rest) {
        ("GET", []) => {
            let p = &s.projects[pi];
            ok(json!({ "id": p.id, "path_with_namespace": p.path, "name": p.path.rsplit('/').next(),
                       "default_branch": p.default_branch, "web_url": format!("{}/{}", s.url, p.path) }))
        }
        ("GET", ["approvals"]) => ok(
            json!({ "reset_approvals_on_push": s.projects[pi].reset_approvals_on_push, "approvals_before_merge": 0 }),
        ),
        ("GET", ["repository", "branches", b]) => {
            let p = &s.projects[pi];
            match p.branches.get(*b) {
                Some(sha) => ok(json!({ "name": b, "commit": { "id": sha }, "default": *b == p.default_branch })),
                None => not_found("Branch"),
            }
        }
        ("GET", ["repository", "commits", sha, "statuses"]) => {
            let all = req.query_get("all").as_deref() == Some("true");
            let (git_ref, name) = (params.str("ref"), params.str("name"));
            let mut sts: Vec<&(String, CommitStatus)> = s.projects[pi]
                .statuses
                .iter()
                .filter(|(c, st)| {
                    c == sha
                        && git_ref.as_ref().is_none_or(|x| *x == st.r#ref)
                        && name.as_ref().is_none_or(|x| *x == st.name)
                })
                .collect();
            if !all {
                let latest = |st: &CommitStatus| {
                    s.projects[pi]
                        .statuses
                        .iter()
                        .filter(|(c, o)| c == sha && o.name == st.name)
                        .map(|(_, o)| o.id)
                        .max()
                };
                sts.retain(|(_, st)| latest(st) == Some(st.id));
            }
            let items = sts.iter().map(|(c, st)| status_value(s, c, st)).collect();
            page(req, s, items)
        }
        ("POST", ["statuses", sha]) => set_status(s, params, uid, pi, sha),
        ("GET", ["pipelines"]) => {
            let (git_ref, sha, status) = (params.str("ref"), params.str("sha"), params.str("status"));
            let mut ps: Vec<Value> = s.projects[pi]
                .pipelines
                .iter()
                .filter(|(r, p)| {
                    git_ref.as_ref().is_none_or(|x| x == r)
                        && sha.as_ref().is_none_or(|x| *x == p.sha)
                        && status.as_ref().is_none_or(|x| *x == p.status)
                })
                .map(|(r, p)| json!({ "id": p.id, "sha": p.sha, "status": p.status, "ref": r }))
                .collect();
            if req.query_get("sort").as_deref() != Some("asc") {
                ps.reverse();
            }
            page(req, s, ps)
        }
        ("GET", ["jobs", "artifacts", git_ref, "raw", path @ ..]) => {
            let Some(job) = params.str("job") else { return missing("job") };
            let key = (git_ref.to_string(), job, path.join("/"));
            match s.projects[pi].artifacts.get(&key) {
                Some(data) => Response::new(200, data.clone()).header("Content-Type", "application/octet-stream"),
                None => not_found(""),
            }
        }
        ("GET", ["merge_requests"]) => {
            let state = params.str("state").unwrap_or_else(|| "all".into());
            let (source, target) = (params.str("source_branch"), params.str("target_branch"));
            let mut mis: Vec<usize> = (0..s.projects[pi].mrs.len())
                .filter(|&mi| {
                    let m = &s.projects[pi].mrs[mi];
                    (state == "all" || m.mr.state == state)
                        && source.as_ref().is_none_or(|b| *b == m.source_branch)
                        && target.as_ref().is_none_or(|b| *b == m.mr.target_branch)
                })
                .collect();
            if req.query_get("sort").as_deref() != Some("asc") {
                mis.reverse();
            }
            let items = mis.into_iter().map(|mi| mr_value(s, pi, mi)).collect();
            page(req, s, items)
        }
        (_, ["merge_requests", iid, rest @ ..]) => {
            match iid.parse::<u64>().ok().and_then(|iid| s.projects[pi].mrs.iter().position(|m| m.mr.iid == iid)) {
                Some(mi) => merge_request(req, s, params, uid, pi, mi, rest),
                None => not_found(""),
            }
        }
        _ => not_found(""),
    }
}

const STATES: [(&str, &str); 6] = [
    ("pending", "enqueue"),
    ("running", "run"),
    ("success", "success"),
    ("failed", "drop"),
    ("canceled", "cancel"),
    ("skipped", "skip"),
];

/// Sets an external status. A status of that name still pending or running
/// moves to the new state, and cannot "move" to the state it is in; a
/// finished one stays, and a new one is added.
fn set_status(s: &mut State, params: &Params, uid: u64, pi: usize, sha: &str) -> Response {
    let Some(state) = params.str("state") else { return missing("state") };
    let Some((_, event)) = STATES.iter().find(|(st, _)| *st == state) else {
        return Response::json(400, &json!({ "error": "state does not have a valid value" }));
    };
    let name = params.str("name").or_else(|| params.str("context")).unwrap_or_else(|| "default".into());
    let p = &s.projects[pi];
    let git_ref = params.str("ref").unwrap_or_else(|| {
        p.branches.iter().find(|(_, h)| *h == sha).map(|(b, _)| b.clone()).unwrap_or_else(|| p.default_branch.clone())
    });
    let open = p.statuses.iter().rposition(|(c, st)| {
        c == sha && st.r#ref == git_ref && st.name == name && (st.status == "pending" || st.status == "running")
    });
    if let Some(i) = open {
        let from = &p.statuses[i].1.status;
        if *from == state {
            return message(400, &format!("Cannot transition status via :{event} from :{from}"));
        }
    }
    let author = s.user(uid);
    let new = CommitStatus {
        id: 0,
        name,
        status: state.clone(),
        state,
        description: params.str("description").unwrap_or_default(),
        target_url: params.str("target_url").unwrap_or_default(),
        pipeline_id: params
            .get("pipeline_id")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .unwrap_or(0),
        r#ref: git_ref,
        allow_failure: false,
        author,
    };
    let st = match open {
        Some(i) => {
            let st = &mut s.projects[pi].statuses[i].1;
            *st = CommitStatus { id: st.id, ..new };
            st.clone()
        }
        None => {
            let st = CommitStatus { id: s.id(), ..new };
            s.projects[pi].statuses.push((sha.to_string(), st.clone()));
            st
        }
    };
    created(status_value(s, sha, &st))
}

fn status_value(s: &State, sha: &str, st: &CommitStatus) -> Value {
    let mut v = json!({
        "id": st.id, "sha": sha, "ref": st.r#ref, "status": st.status, "name": st.name,
        "description": st.description, "target_url": st.target_url, "allow_failure": st.allow_failure,
        "author": user_value(s, st.author.id),
    });
    if st.pipeline_id != 0 {
        v["pipeline_id"] = json!(st.pipeline_id);
    }
    v
}

/// Who approved by `rule`, and whether that is enough.
fn rule_state(s: &State, m: &MrRec, rule: &ApprovalRule) -> ApprovalRule {
    let by: Vec<_> = m
        .approvals
        .iter()
        .map(|(u, _)| s.user(*u))
        .filter(|u| {
            rule.rule_type == "any_approver"
                || rule.eligible_approvers.iter().any(|e| e.username == u.username || (e.id != 0 && e.id == u.id))
        })
        .collect();
    ApprovalRule { approved: by.len() as u32 >= rule.approvals_required, approved_by: by, ..rule.clone() }
}

fn rules_met(s: &State, m: &MrRec) -> bool {
    if m.rules.is_empty() {
        return true;
    }
    m.rules.iter().all(|r| rule_state(s, m, r).approved)
}

/// `detailed_merge_status`: what a test set, else worked out as GitLab
/// does, first reason first.
pub(super) fn merge_status(s: &State, m: &MrRec) -> String {
    if let Some(st) = &m.merge_status {
        return st.clone();
    }
    let unresolved = m.notes.iter().any(|n| n.discussion.is_some() && !n.system && !n.resolved);
    match () {
        _ if m.mr.state != "opened" => "not_open",
        _ if m.mr.draft => "draft_status",
        _ if m.mr.has_conflicts => "conflict",
        _ if !rules_met(s, m) => "not_approved",
        _ if unresolved => "discussions_not_resolved",
        _ => "mergeable",
    }
    .to_string()
}

fn mr_value(s: &State, pi: usize, mi: usize) -> Value {
    let p = &s.projects[pi];
    let m = &p.mrs[mi];
    let mut v = serde_json::to_value(&m.mr).unwrap_or_else(|_| json!({}));
    v["id"] = json!(m.id);
    v["project_id"] = json!(p.id);
    v["title"] = json!(m.title);
    v["source_branch"] = json!(m.source_branch);
    v["source_project_id"] = json!(p.id);
    v["target_project_id"] = json!(p.id);
    v["author"] = user_value(s, m.author);
    v["detailed_merge_status"] = json!(merge_status(s, m));
    v["references"] = json!({ "full": format!("{}!{}", p.path, m.mr.iid) });
    v
}

pub(super) fn add_note(s: &mut State, project: &str, iid: u64, uid: u64, body: &str, system: bool) -> u64 {
    let (now, id) = (s.now(), s.id());
    let m = s.mr(project, iid);
    m.notes.push(NoteRec {
        id,
        author: uid,
        body: body.to_string(),
        system,
        created_at: now.clone(),
        updated_at: now.clone(),
        discussion: None,
        position: None,
        resolved: false,
    });
    m.mr.updated_at = now;
    id
}

fn note_value(s: &State, iid: u64, n: &NoteRec) -> Value {
    let note_type = match (&n.discussion, &n.position) {
        (None, _) => Value::Null,
        (Some(_), Some(_)) => json!("DiffNote"),
        (Some(_), None) => json!("DiscussionNote"),
    };
    let resolvable = n.discussion.is_some() && !n.system;
    let mut v = json!({
        "id": n.id, "body": n.body, "author": user_value(s, n.author), "system": n.system,
        "created_at": n.created_at, "updated_at": n.updated_at, "noteable_type": "MergeRequest",
        "noteable_iid": iid, "type": note_type, "resolvable": resolvable, "resolved": resolvable && n.resolved,
    });
    if let Some(p) = &n.position {
        v["position"] = p.clone();
    }
    v
}

/// The threads: those opened as threads, and a thread of its own for each
/// plain note, as GitLab lists them.
fn discussions_of(s: &State, m: &MrRec) -> Vec<Value> {
    let mut out: Vec<(String, bool, Vec<&NoteRec>)> = Vec::new();
    for n in &m.notes {
        match &n.discussion {
            None => out.push((format!("{:040x}", n.id), true, vec![n])),
            Some(d) => match out.iter_mut().find(|(id, _, _)| id == d) {
                Some((_, _, notes)) => notes.push(n),
                None => out.push((d.clone(), false, vec![n])),
            },
        }
    }
    out.into_iter()
        .map(|(id, individual, notes)| {
            json!({ "id": id, "individual_note": individual,
                    "notes": notes.iter().map(|n| note_value(s, m.mr.iid, n)).collect::<Vec<_>>() })
        })
        .collect()
}

pub(super) fn discussion_values(s: &State, m: &MrRec) -> Vec<Value> {
    discussions_of(s, m)
}

fn approvals_value(s: &State, m: &MrRec) -> Value {
    let required: u32 = m.rules.iter().map(|r| r.approvals_required).sum();
    let approved = if m.rules.is_empty() { !m.approvals.is_empty() } else { rules_met(s, m) };
    json!({
        "id": m.id, "iid": m.mr.iid, "project_id": m.mr.project_id, "approved": approved,
        "approvals_required": required,
        "approvals_left": required.saturating_sub(m.approvals.len() as u32),
        "approved_by": m.approvals.iter().map(|(u, _)| json!({ "user": user_value(s, *u) })).collect::<Vec<_>>(),
    })
}

fn add_label(labels: &mut Vec<String>, l: &str, scoped: bool) {
    if labels.iter().any(|x| x == l) {
        return;
    }
    if let (true, Some((scope, _))) = (scoped, l.rsplit_once("::")) {
        labels.retain(|x| x.rsplit_once("::").is_none_or(|(sc, _)| sc != scope));
    }
    labels.push(l.to_string());
}

fn merge_request(
    req: &Request,
    s: &mut State,
    params: &Params,
    uid: u64,
    pi: usize,
    mi: usize,
    rest: &[&str],
) -> Response {
    let project = s.projects[pi].path.clone();
    let iid = s.projects[pi].mrs[mi].mr.iid;
    match (req.method.as_str(), rest) {
        ("GET", []) => ok(mr_value(s, pi, mi)),
        ("PUT", []) => {
            let now = s.now();
            let scoped = s.scoped_labels;
            let m = &mut s.projects[pi].mrs[mi];
            let mut labels = params.list("labels").unwrap_or_else(|| m.mr.labels.clone());
            for l in params.list("add_labels").unwrap_or_default() {
                add_label(&mut labels, &l, scoped);
            }
            let remove = params.list("remove_labels").unwrap_or_default();
            labels.retain(|l| !remove.contains(l));
            m.mr.labels = labels;
            if let Some(t) = params.str("title") {
                m.mr.draft = ["Draft:", "[Draft]", "(Draft)"].iter().any(|p| t.starts_with(p));
                m.title = t;
            }
            if let Some(b) = params.str("target_branch") {
                m.mr.target_branch = b;
            }
            match params.str("state_event").as_deref() {
                Some("close") if m.mr.state == "opened" => m.mr.state = "closed".into(),
                Some("reopen") if m.mr.state == "closed" => m.mr.state = "opened".into(),
                _ => {}
            }
            m.mr.updated_at = now;
            ok(mr_value(s, pi, mi))
        }
        ("GET", ["notes"]) => {
            let m = &s.projects[pi].mrs[mi];
            let mut notes: Vec<Value> = m.notes.iter().map(|n| note_value(s, iid, n)).collect();
            if req.query_get("sort").as_deref() != Some("asc") {
                notes.reverse();
            }
            page(req, s, notes)
        }
        ("POST", ["notes"]) => {
            let Some(body) = params.str("body").filter(|b| !b.is_empty()) else { return missing("body") };
            let id = add_note(s, &project, iid, uid, &body, false);
            let m = &s.projects[pi].mrs[mi];
            created(note_value(s, iid, m.notes.iter().find(|n| n.id == id).unwrap()))
        }
        (method, ["notes", n]) => {
            let m = &s.projects[pi].mrs[mi];
            let Some(ni) = n.parse::<u64>().ok().and_then(|n| m.notes.iter().position(|x| x.id == n)) else {
                return not_found("Note");
            };
            if method == "GET" {
                return ok(note_value(s, iid, &m.notes[ni]));
            }
            if m.notes[ni].author != uid || m.notes[ni].system {
                return message(403, "403 Forbidden");
            }
            match method {
                "PUT" => {
                    let Some(body) = params.str("body").filter(|b| !b.is_empty()) else { return missing("body") };
                    let now = s.now();
                    let n = &mut s.projects[pi].mrs[mi].notes[ni];
                    n.body = body;
                    n.updated_at = now;
                    let n = n.clone();
                    ok(note_value(s, iid, &n))
                }
                "DELETE" => {
                    s.projects[pi].mrs[mi].notes.remove(ni);
                    Response::new(204, "")
                }
                _ => not_found(""),
            }
        }
        ("GET", ["approvals"]) => ok(approvals_value(s, &s.projects[pi].mrs[mi])),
        ("GET", ["approval_state"]) => {
            let m = &s.projects[pi].mrs[mi];
            let rules: Vec<ApprovalRule> = m.rules.iter().map(|r| rule_state(s, m, r)).collect();
            ok(json!({ "approval_rules_overwritten": false, "rules": rules }))
        }
        ("POST", ["approve"]) => {
            let m = &s.projects[pi].mrs[mi];
            let head = m.mr.sha.clone();
            if params.str("sha").is_some_and(|sha| sha != head) {
                return message(409, &format!("SHA does not match HEAD of source branch: {head}"));
            }
            if m.mr.state != "opened" || m.approvals.iter().any(|(u, _)| *u == uid) {
                return message(401, "401 Unauthorized");
            }
            s.projects[pi].mrs[mi].approvals.push((uid, head));
            add_note(s, &project, iid, uid, "approved this merge request", true);
            created(approvals_value(s, &s.projects[pi].mrs[mi]))
        }
        ("POST", ["unapprove"]) => {
            let m = &mut s.projects[pi].mrs[mi];
            let Some(i) = m.approvals.iter().position(|(u, _)| *u == uid) else { return not_found("") };
            m.approvals.remove(i);
            add_note(s, &project, iid, uid, "unapproved this merge request", true);
            created(approvals_value(s, &s.projects[pi].mrs[mi]))
        }
        ("GET", ["diffs"]) => {
            let diffs = s.projects[pi].mrs[mi].diffs.iter().map(|d| serde_json::to_value(d).unwrap()).collect();
            page(req, s, diffs)
        }
        ("GET", ["discussions"]) => {
            let ds = discussions_of(s, &s.projects[pi].mrs[mi]);
            page(req, s, ds)
        }
        ("POST", ["discussions"]) => {
            let Some(body) = params.str("body").filter(|b| !b.is_empty()) else { return missing("body") };
            let (now, id, did) = (s.now(), s.id(), s.id());
            let d = format!("{did:040x}");
            let m = &mut s.projects[pi].mrs[mi];
            m.notes.push(NoteRec {
                id,
                author: uid,
                body,
                system: false,
                created_at: now.clone(),
                updated_at: now.clone(),
                discussion: Some(d.clone()),
                position: params.get("position").filter(Value::is_object),
                resolved: false,
            });
            m.mr.updated_at = now;
            discussion(s, pi, mi, &d, 201)
        }
        ("GET", ["discussions", d]) => discussion(s, pi, mi, d, 200),
        ("PUT", ["discussions", d]) => {
            let Some(resolved) = params.str("resolved") else { return missing("resolved") };
            let m = &mut s.projects[pi].mrs[mi];
            let mut found = false;
            for n in m.notes.iter_mut().filter(|n| n.discussion.as_deref() == Some(*d)) {
                n.resolved = resolved == "true";
                found = true;
            }
            if !found {
                return not_found("");
            }
            discussion(s, pi, mi, d, 200)
        }
        ("POST", ["discussions", d, "notes"]) => {
            let Some(body) = params.str("body").filter(|b| !b.is_empty()) else { return missing("body") };
            if !s.projects[pi].mrs[mi].notes.iter().any(|n| n.discussion.as_deref() == Some(*d)) {
                return not_found("");
            }
            let (now, id) = (s.now(), s.id());
            let m = &mut s.projects[pi].mrs[mi];
            let note = NoteRec {
                id,
                author: uid,
                body,
                system: false,
                created_at: now.clone(),
                updated_at: now.clone(),
                discussion: Some(d.to_string()),
                position: None,
                resolved: false,
            };
            m.notes.push(note.clone());
            m.mr.updated_at = now;
            created(note_value(s, iid, &note))
        }
        _ => not_found(""),
    }
}

fn discussion(s: &State, pi: usize, mi: usize, d: &str, status: u16) -> Response {
    match discussions_of(s, &s.projects[pi].mrs[mi]).into_iter().find(|v| v["id"] == d) {
        Some(v) => Response::json(status, &v),
        None => not_found(""),
    }
}
