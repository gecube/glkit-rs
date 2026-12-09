mod common;

use common::{Req, Resp, dead_url, serve};
use glkit::gitlab::{self, Client, CommitStatus, Error, Position, Retry, file_token, static_token};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A sleep that records the pauses instead of waiting.
fn recorder() -> (gitlab::Sleep, Arc<Mutex<Vec<Duration>>>) {
    let slept = Arc::new(Mutex::new(Vec::new()));
    let s = slept.clone();
    (
        Arc::new(move |d| {
            s.lock().unwrap().push(d);
            Ok(())
        }),
        slept,
    )
}

#[test]
fn client() {
    let note_body = Arc::new(Mutex::new(serde_json::Value::Null));
    let nb = note_body.clone();
    let srv = serve(move |r: &Req| {
        if r.header("PRIVATE-TOKEN") != Some("tok") {
            return Resp::new(401, r#"{"message":"401 Unauthorized"}"#);
        }
        match r.route().as_str() {
            "GET /api/v4/projects/42/merge_requests/7" => Resp::ok(
                r#"{"iid": 7, "state": "opened", "draft": false, "sha": "abc",
                "detailed_merge_status": "approvals_syncing",
                "diff_refs": {"base_sha": "b45e", "head_sha": "abc", "start_sha": "s7a7"}}"#,
            ),
            "GET /api/v4/projects/42/merge_requests/7/approval_state" => Resp::ok(
                r#"{"approval_rules_overwritten": false, "rules": [
                {"name": "All Members", "rule_type": "any_approver", "section": null, "approvals_required": 1,
                 "approved": true, "approved_by": [{"username": "alice"}], "eligible_approvers": []},
                {"name": "tst/topics/", "rule_type": "code_owner", "section": "gate",
                 "approvals_required": 1, "approved": false, "approved_by": [],
                 "eligible_approvers": [{"username": "gate-bot"}]}]}"#,
            ),
            "GET /api/v4/projects/42/merge_requests/7/diffs" => {
                assert_eq!(r.query_get("per_page").as_deref(), Some("100"));
                match r.query_get("page").as_deref() {
                    Some("1") => Resp::ok(r#"[{"old_path": "a.tf", "new_path": "a.tf"}]"#).header("X-Next-Page", "2"),
                    Some("2") => Resp::ok(
                        r#"[{"old_path": "t/x.tf.yaml", "new_path": "t/x.tf.yaml", "new_file": true, "diff": "@@ -0,0 +1 @@\n+x\n"}]"#,
                    )
                    .header("X-Next-Page", ""),
                    p => panic!("diffs: page {p:?}"),
                }
            }
            "GET /api/v4/projects/42/merge_requests" => {
                assert_eq!(r.query_get("state").as_deref(), Some("opened"), "{}", r.query);
                assert_eq!(r.query_get("per_page").as_deref(), Some("100"), "{}", r.query);
                Resp::ok(
                    r#"[{"project_id": 42, "iid": 7, "state": "opened", "draft": true, "sha": "abc"},
                    {"project_id": 42, "iid": 9, "state": "opened", "draft": false, "sha": "def"}]"#,
                )
            }
            "GET /api/v4/projects/42/repository/commits/abc/statuses" => {
                assert_eq!(r.query_get("all"), None, "want the latest of each name");
                Resp::ok(
                    r#"[{"name": "atlantis/plan", "status": "success", "description": "0/0 projects planned successfully."},
                    {"name": "atlantis/plan: topics-and-acl", "status": "failed", "description": "Plan failed.", "allow_failure": true}]"#,
                )
            }
            "POST /api/v4/projects/42/merge_requests/7/notes" => {
                assert_eq!(r.header("Content-Type"), Some("application/json"));
                *nb.lock().unwrap() = r.json();
                Resp::new(201, r#"{"id": 1}"#)
            }
            _ => Resp::new(404, r#"{"message":"404 Not Found"}"#),
        }
    });
    let c = Client::new(&format!("{}/", srv.url), static_token("tok"));

    let mr = c.merge_request("42", 7).unwrap();
    assert!(mr.sha == "abc" && mr.diff_refs.base_sha == "b45e" && mr.diff_refs.start_sha == "s7a7", "{mr:?}");
    assert_eq!(mr.detailed_merge_status, "approvals_syncing");

    let state = c.approval_state("42", 7).unwrap();
    assert_eq!(state.rules.len(), 2);
    assert_eq!(state.rules[0].section, "", "null section");
    assert_eq!(state.rules[1].section, "gate");
    assert_eq!(state.rules[1].eligible_approvers[0].username, "gate-bot");
    assert!(state.rules[0].approved);

    let diffs = c.diffs("42", 7).unwrap();
    assert!(
        diffs.len() == 2 && diffs[1].new_file && diffs[1].diff == "@@ -0,0 +1 @@\n+x\n",
        "diffs over two pages: {diffs:?}"
    );

    let open = c.open_merge_requests("42").unwrap();
    assert!(open.len() == 2 && open[0].project_id == 42 && open[0].draft && open[1].iid == 9 && open[1].sha == "def");

    let statuses = c.commit_statuses("42", "abc").unwrap();
    assert!(statuses.len() == 2 && statuses[1].name == "atlantis/plan: topics-and-acl");
    assert!(statuses[1].status == "failed" && statuses[1].allow_failure);

    c.create_note("42", 7, "atlantis plan -p topics-and-acl").unwrap();
    assert_eq!(*note_body.lock().unwrap(), json!({"body": "atlantis plan -p topics-and-acl"}));

    let err = c.merge_request("42", 8).unwrap_err();
    assert!(err.is_not_found() && err.api().unwrap().status == 404, "unknown merge request: {err}");
    let err = Client::new(&srv.url, static_token("wrong")).current_user().unwrap_err();
    assert!(err.has_status(&[401]), "wrong token: {err}");
}

/// The endpoints of a review bot: threads on the diff, statuses it sets,
/// labels, approvals, its state in a job artifact.
#[test]
fn review_bot_endpoints() {
    let calls: Arc<Mutex<Vec<Req>>> = Arc::new(Mutex::new(Vec::new()));
    let answers: HashMap<&str, &str> = HashMap::from([
        ("GET /api/v4/projects/g%2Fp", r#"{"default_branch": "main"}"#),
        ("GET /api/v4/projects/g%2Fp/approvals", r#"{"reset_approvals_on_push": true}"#),
        ("GET /api/v4/projects/g%2Fp/repository/branches/feature%2Fx", r#"{"commit": {"id": "c0ffee"}}"#),
        (
            "GET /api/v4/projects/g%2Fp/merge_requests",
            r#"[{"iid": 3, "labels": ["a"], "head_pipeline": {"id": 5, "sha": "abc"}, "web_url": "https://g/p/-/merge_requests/3", "updated_at": "2026-12-04T10:00:00Z"}]"#,
        ),
        (
            "GET /api/v4/projects/g%2Fp/merge_requests/3/notes",
            r#"[{"id": 1, "body": "hi", "author": {"id": 7, "username": "bob"}}]"#,
        ),
        (
            "GET /api/v4/projects/g%2Fp/merge_requests/3/approvals",
            r#"{"approved_by": [{"user": {"id": 7, "username": "bob"}}]}"#,
        ),
        (
            "GET /api/v4/projects/g%2Fp/merge_requests/3/discussions",
            r#"[{"id": "d1", "notes": [{"id": 9, "body": "x", "position": {"new_path": "a.yaml", "new_line": 4}}]}]"#,
        ),
        ("POST /api/v4/projects/g%2Fp/merge_requests/3/discussions", r#"{"id": "d2", "notes": [{"id": 10}]}"#),
        (
            "GET /api/v4/projects/g%2Fp/repository/commits/abc/statuses",
            r#"[{"id": 1, "name": "review", "status": "success", "author": {"id": 7}}]"#,
        ),
        ("GET /api/v4/projects/g%2Fp/jobs/artifacts/main/raw/out/state.json", r#"{"raw": true}"#),
        ("GET /api/v4/projects/g%2Fp/pipelines", r#"[{"id": 12, "status": "pending"}]"#),
    ]);
    let cl = calls.clone();
    let srv = serve(move |r: &Req| {
        cl.lock().unwrap().push(r.clone());
        match answers.get(r.route().as_str()) {
            Some(a) => Resp::ok(*a),
            None => Resp::new(201, ""),
        }
    });
    let c = Client::with_api(format!("{}/api/v4", srv.url), static_token("tok"));
    let last = || calls.lock().unwrap().last().unwrap().clone();

    assert_eq!(c.default_branch("g/p").unwrap(), "main");
    assert!(c.reset_approvals_on_push("g/p").unwrap());
    assert_eq!(c.branch_head("g/p", "feature/x").unwrap(), "c0ffee");

    let mrs = c.merge_requests("g/p", &[("state", "opened"), ("wip", "no")]).unwrap();
    assert!(mrs.len() == 1 && mrs[0].head_pipeline.as_ref().unwrap().id == 5, "{mrs:?}");
    assert!(!mrs[0].updated_at.is_empty() && mrs[0].labels == ["a"]);
    let q = last().query;
    assert!(q.contains("wip=no") && q.contains("state=opened"), "merge requests query {q}");

    let notes = c.notes("g/p", 3).unwrap();
    assert!(notes.len() == 1 && notes[0].author.username == "bob");
    let q = last().query;
    assert!(q.contains("sort=asc") && q.contains("order_by=created_at"), "notes query {q}");

    let by = c.approved_by("g/p", 3).unwrap();
    assert!(by.len() == 1 && by[0].id == 7, "{by:?}");

    let ds = c.discussions("g/p", 3).unwrap();
    assert_eq!(ds[0].notes[0].position.as_ref().unwrap().new_line, 4);

    let pos = Position {
        base_sha: "b".into(),
        start_sha: "s".into(),
        head_sha: "h".into(),
        position_type: "text".into(),
        old_path: "a.yaml".into(),
        new_path: "a.yaml".into(),
        new_line: 4,
    };
    let d = c.create_discussion("g/p", 3, "thread", &pos).unwrap();
    assert_eq!(d.id, "d2");
    let b = last().json();
    assert!(b["body"] == "thread" && b["position"]["new_line"] == 4, "{b}");

    c.reply_discussion("g/p", 3, "d1", "reply").unwrap();
    assert_eq!(last().path, "/api/v4/projects/g%2Fp/merge_requests/3/discussions/d1/notes");
    c.resolve_discussion("g/p", 3, "d1").unwrap();
    assert!(last().method == "PUT" && last().query == "resolved=true", "{:?}", last());

    let sts = c.all_commit_statuses("g/p", "abc").unwrap();
    assert!(sts.len() == 1 && sts[0].author.id == 7 && last().query.contains("all=true"));

    let st = CommitStatus {
        name: "review".into(),
        state: "success".into(),
        description: "ok".into(),
        pipeline_id: 5,
        ..Default::default()
    };
    c.set_commit_status("g/p", "abc", &st).unwrap();
    let l = last();
    assert_eq!(l.path, "/api/v4/projects/g%2Fp/statuses/abc");
    assert!(l.json()["state"] == "success" && l.json()["pipeline_id"] == 5, "{:?}", l.json());
    let st = CommitStatus { name: "review".into(), state: "running".into(), ..Default::default() };
    c.set_commit_status("g/p", "abc", &st).unwrap();
    assert!(last().json().get("pipeline_id").is_none(), "no pipeline, no pipeline_id");

    c.add_label("g/p", 3, "review::passed").unwrap();
    assert_eq!(last().json()["add_labels"], "review::passed");
    c.approve("g/p", 3, "abc").unwrap();
    assert_eq!(last().json()["sha"], "abc");
    c.update_note("g/p", 3, 1, "edited").unwrap();
    assert!(last().path == "/api/v4/projects/g%2Fp/merge_requests/3/notes/1" && last().method == "PUT");
    c.delete_note("g/p", 3, 1).unwrap();
    assert_eq!(last().method, "DELETE");

    let data = c.job_artifact("g/p", "main", "review bot", "out/state.json").unwrap();
    assert_eq!(data, br#"{"raw": true}"#);
    assert_eq!(last().query, "job=review+bot");

    let ps = c.pipelines("g/p", &[("ref", "main")]).unwrap();
    assert!(ps.len() == 1 && ps[0].status == "pending" && last().query == "ref=main");
}

#[test]
fn retries() {
    let gets = Arc::new(Mutex::new(0));
    let posts = Arc::new(Mutex::new(0));
    let (g, p) = (gets.clone(), posts.clone());
    let srv = serve(move |r: &Req| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/v4/projects/42/merge_requests/7/diffs") => {
            let mut g = g.lock().unwrap();
            *g += 1;
            if *g < 3 {
                return Resp::new(502, "bad gateway");
            }
            Resp::ok(r#"[{"old_path": "t/x.tf.yaml", "new_path": "t/x.tf.yaml"}]"#)
        }
        ("GET", _) => {
            *g.lock().unwrap() += 1;
            Resp::new(404, r#"{"message":"404 Not Found"}"#)
        }
        _ => {
            *p.lock().unwrap() += 1;
            Resp::new(503, "unavailable")
        }
    });
    let mut c = Client::new(&srv.url, static_token("tok"));
    let (sleep, slept) = recorder();
    c.sleep = Some(sleep);

    let diffs = c.diffs("42", 7).unwrap();
    assert!(*gets.lock().unwrap() == 3 && diffs.len() == 1 && diffs[0].new_path == "t/x.tf.yaml");
    assert_eq!(*slept.lock().unwrap(), Retry::default().delays);

    *gets.lock().unwrap() = 0;
    assert!(c.merge_request("42", 1).is_err());
    assert_eq!(*gets.lock().unwrap(), 1, "404: one try");

    assert!(c.create_note("42", 7, "x").is_err());
    assert_eq!(*posts.lock().unwrap(), 1, "POST on 503: one try");

    // Writes too, when the client says so.
    *posts.lock().unwrap() = 0;
    c.retry.writes = true;
    let err = c.create_note("42", 7, "x").unwrap_err();
    assert!(*posts.lock().unwrap() == 3 && err.to_string().contains("after 3 attempts"), "{err}");

    // No delays, no retries.
    *gets.lock().unwrap() = 0;
    c.retry = Retry::NONE;
    assert!(c.diffs("42", 7).is_err());
    assert_eq!(*gets.lock().unwrap(), 1);
}

/// Retry-After counts only when the client honours it, and up to its cap.
#[test]
fn retry_after() {
    let n = Arc::new(Mutex::new(0));
    let nn = n.clone();
    let srv = serve(move |_| {
        let mut n = nn.lock().unwrap();
        *n += 1;
        if *n % 2 == 1 {
            return Resp::new(429, "slow down").header("Retry-After", "7");
        }
        Resp::ok("{}")
    });
    let (sleep, slept) = recorder();
    let mut c = Client::with_api(srv.url.clone(), static_token("tok"));
    c.retry.delays = vec![Duration::from_secs(1)];
    c.sleep = Some(sleep);
    for limit in [Duration::ZERO, Duration::from_secs(60), Duration::from_secs(3)] {
        c.retry.max_retry_after = limit;
        c.current_user().unwrap();
    }
    assert_eq!(*slept.lock().unwrap(), [1, 7, 3].map(Duration::from_secs));
}

/// A sleep that fails stops the retries, and its error is the answer.
#[test]
fn retry_stops_when_the_sleep_says_so() {
    let n = Arc::new(Mutex::new(0));
    let nn = n.clone();
    let srv = serve(move |_| {
        *nn.lock().unwrap() += 1;
        Resp::new(502, "down")
    });
    let mut c = Client::with_api(srv.url.clone(), static_token("tok"));
    c.retry.delays = vec![Duration::from_secs(3600)];
    c.sleep = Some(Arc::new(|_| Err(Error::Other("shutting down".into()))));
    let err = c.current_user().unwrap_err();
    assert!(matches!(&err, Error::Other(s) if s == "shutting down"), "{err}");
    assert_eq!(*n.lock().unwrap(), 1);
}

/// A network error is an ApiError without a status.
#[test]
fn network_error() {
    let mut c = Client::with_api(format!("{}/tok3n", dead_url()), static_token("tok3n"));
    c.retry.delays = vec![Duration::ZERO];
    let err = c.current_user().unwrap_err();
    let api = err.api().expect("an ApiError");
    assert!(api.status == 0 && api.attempts == 2, "{err}");
    assert!(!err.to_string().contains("tok3n"), "{err}");
}

/// The token never shows in an error, whichever way it came.
#[test]
fn errors_never_carry_the_token() {
    let srv = serve(|r: &Req| {
        Resp::new(400, format!("bad header PRIVATE-TOKEN: {}", r.header("PRIVATE-TOKEN").unwrap_or("")))
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, "from-file\n").unwrap();
    for c in [
        Client::with_api(srv.url.clone(), static_token("s3cret")),
        Client::with_api(srv.url.clone(), file_token(&path)),
        Client::with_api("http://bad host/s3cret", static_token("s3cret")),
    ] {
        let err = c.current_user().unwrap_err().to_string();
        assert!(!err.contains("s3cret") && !err.contains("from-file"), "{err}");
    }
}

#[test]
fn file_token_is_read_on_every_request() {
    let srv = serve(|r: &Req| {
        if r.header("PRIVATE-TOKEN") != Some("rotated") {
            return Resp::new(401, r#"{"message":"401 Unauthorized"}"#);
        }
        Resp::ok(r#"{"username": "planner-bot"}"#)
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    let c = Client::new(&srv.url, file_token(&path));
    assert!(matches!(c.current_user(), Err(Error::Token(_))), "no token file yet");
    std::fs::write(&path, "  \n").unwrap();
    let err = c.current_user().unwrap_err();
    assert!(err.to_string().contains("is empty"), "empty token file: {err}");
    std::fs::write(&path, "rotated\n").unwrap();
    assert_eq!(c.current_user().unwrap().username, "planner-bot", "after the secret appeared");
}

#[test]
fn project_by_path() {
    let srv = serve(|r: &Req| {
        // The API takes the full path of a project, escaped, in place of its id.
        assert_eq!(r.path, "/api/v4/projects/group%2Fsub%2Frepo/merge_requests/7/notes");
        Resp::new(201, "{}")
    });
    Client::new(&srv.url, static_token("tok"))
        .create_note("group/sub/repo", 7, "atlantis plan -p topics-and-acl")
        .unwrap();
}

#[test]
fn unapprove_takes_an_approval_that_is_gone() {
    let n = Arc::new(Mutex::new(0));
    let nn = n.clone();
    let srv = serve(move |r: &Req| {
        assert_eq!(r.path, "/api/v4/projects/group%2Frepo/merge_requests/7/unapprove");
        let mut n = nn.lock().unwrap();
        *n += 1;
        match *n {
            // Not approved by this user any more (GitLab removed it on push).
            2 => Resp::new(404, r#"{"message":"404 Not Found"}"#),
            3 => Resp::new(401, r#"{"message":"401 Unauthorized"}"#),
            4 => Resp::new(403, r#"{"message":"403 Forbidden"}"#),
            _ => Resp::new(201, "{}"),
        }
    });
    let c = Client::new(&srv.url, static_token("tok"));
    for _ in 0..3 {
        c.unapprove("group/repo", 7).unwrap();
    }
    assert!(c.unapprove("group/repo", 7).unwrap_err().has_status(&[403]));
}

#[test]
fn list_rejects_a_bad_next_page() {
    let srv = serve(|_| Resp::ok("[]").header("X-Next-Page", "two"));
    let err = Client::with_api(srv.url.clone(), static_token("tok")).diffs("1", 1).unwrap_err();
    assert!(err.to_string().contains(r#"X-Next-Page "two""#), "{err}");
}

/// Clients go to other threads: a bot serves several merge requests at once.
#[test]
fn clients_are_send_and_sync() {
    fn check<T: Send + Sync + Clone>() {}
    check::<Client>();
    check::<glkit::mrci::Client>();
    check::<gitlab::Token>();
}
