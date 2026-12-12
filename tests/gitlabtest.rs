//! The fake GitLab, through the clients that will talk to it.

use glkit::approvals::Rules;
use glkit::gitlab::{self, ApprovalRule, AsyncClient, Client, CommitStatus, Diff, Position, User, static_token};
use glkit::gitlabtest::{Account, Fault, GitLab, NewMergeRequest, Response};
use glkit::mrci::{self, Outcome, Regex};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const P: &str = "group/app";

struct World {
    gl: GitLab,
    bot: Account,
    alice: Account,
    iid: u64,
}

fn world() -> World {
    let gl = GitLab::start();
    let bot = gl.add_user("lint-bot");
    let alice = gl.add_user("alice");
    gl.add_project(P);
    let iid = gl.add_merge_request(
        P,
        NewMergeRequest {
            author: "alice".into(),
            title: "Add topics".into(),
            source_branch: "topics".into(),
            sha: "aaa1".into(),
            base_sha: "b45e".into(),
            labels: vec!["team::infra".into()],
            diffs: vec![
                Diff { old_path: "a.tf".into(), new_path: "a.tf".into(), ..Default::default() },
                Diff { old_path: "b.tf".into(), new_path: "b.tf".into(), new_file: true, ..Default::default() },
            ],
            ..Default::default()
        },
    );
    World { gl, bot, alice, iid }
}

fn client(gl: &GitLab, who: &Account) -> Client {
    let mut c = Client::new(gl.url(), static_token(&who.token));
    c.sleep = Some(Arc::new(|_| Ok(())));
    c
}

/// The mrci client of a pipeline of the merge request, retries without the
/// waits.
fn mrci_client(w: &World) -> mrci::Client {
    let env = w.gl.ci_env(P, w.iid);
    let token = w.bot.token.clone();
    let mut c = mrci::Client::from_env_with("my-lint", "MY_LINT_TOKEN", |k| match k {
        "MY_LINT_TOKEN" => Some(token.clone()),
        _ => env.get(k).cloned(),
    })
    .unwrap();
    c.sleep = Some(Arc::new(|_| {}));
    c
}

#[test]
fn reads_what_the_test_set_up() {
    let w = world();
    let c = client(&w.gl, &w.bot);
    assert_eq!(c.current_user().unwrap().username, "lint-bot");
    assert_eq!(c.default_branch(P).unwrap(), "main");
    assert!(c.reset_approvals_on_push(P).unwrap());
    assert_eq!(c.branch_head(P, "topics").unwrap(), "aaa1");
    let mr = c.merge_request(P, w.iid).unwrap();
    assert_eq!((mr.iid, mr.sha.as_str(), mr.state.as_str()), (1, "aaa1", "opened"));
    assert_eq!(mr.diff_refs.base_sha, "b45e");
    assert_eq!(mr.labels, ["team::infra"]);
    assert_eq!(mr.detailed_merge_status, "mergeable");
    assert!(mr.web_url.ends_with("/group/app/-/merge_requests/1"), "{}", mr.web_url);
    assert_eq!(mr, w.gl.merge_request(P, w.iid), "the API and the test see the same");

    // By id as well as by path.
    let id = mr.project_id.to_string();
    assert_eq!(c.merge_request(&id, w.iid).unwrap().sha, "aaa1");

    let diffs = c.diffs(P, w.iid).unwrap();
    assert!(diffs.len() == 2 && diffs[1].new_file);
    assert_eq!(c.open_merge_requests(P).unwrap().len(), 1);
    w.gl.update_merge_request(P, w.iid, |mr| mr.state = "merged".into());
    assert!(c.open_merge_requests(P).unwrap().is_empty());
    assert_eq!(c.merge_requests(P, &[("state", "merged")]).unwrap()[0].detailed_merge_status, "not_open");

    let err = c.merge_request(P, 99).unwrap_err();
    assert!(err.is_not_found(), "{err}");
    let err = c.merge_request("group/none", 1).unwrap_err();
    assert!(err.is_not_found() && err.to_string().contains("404 Project Not Found"), "{err}");
    let err = Client::new(w.gl.url(), static_token("glpat-nobody")).current_user().unwrap_err();
    assert!(err.has_status(&[401]), "{err}");
    assert!(w.gl.requests().last().unwrap().user.is_none());
}

#[test]
fn notes_belong_to_their_author() {
    let w = world();
    let bot = client(&w.gl, &w.bot);
    let alice = client(&w.gl, &w.alice);
    bot.create_note(P, w.iid, "from the bot").unwrap();
    let id = bot.notes(P, w.iid).unwrap()[0].id;
    let err = alice.update_note(P, w.iid, id, "hijacked").unwrap_err();
    assert!(err.has_status(&[403]), "{err}");
    assert!(alice.delete_note(P, w.iid, id).unwrap_err().has_status(&[403]));
    bot.update_note(P, w.iid, id, "edited").unwrap();
    assert_eq!(w.gl.notes(P, w.iid)[0].body, "edited");
    bot.delete_note(P, w.iid, id).unwrap();
    assert!(w.gl.notes(P, w.iid).is_empty());
    assert!(bot.delete_note(P, w.iid, id).unwrap_err().is_not_found());
    assert!(bot.create_note(P, w.iid, "").unwrap_err().has_status(&[400]), "a note says something");
}

#[test]
fn approvals_as_gitlab_gives_them() {
    let w = world();
    let c = client(&w.gl, &w.bot);
    let err = c.approve(P, w.iid, "old").unwrap_err();
    assert!(err.has_status(&[409]) && err.to_string().contains("SHA does not match HEAD"), "{err}");
    c.approve(P, w.iid, "aaa1").unwrap();
    assert!(c.approve(P, w.iid, "aaa1").unwrap_err().has_status(&[401]), "approved already");
    let by = c.approved_by(P, w.iid).unwrap();
    assert_eq!(by, [User { id: w.bot.id, username: "lint-bot".into() }]);
    let system: Vec<_> = w.gl.notes(P, w.iid).into_iter().filter(|n| n.system).map(|n| n.body).collect();
    assert_eq!(system, ["approved this merge request"]);

    c.unapprove(P, w.iid).unwrap();
    assert!(w.gl.approved_by(P, w.iid).is_empty());
    assert_eq!(w.gl.count("POST", "/unapprove"), 1);
    c.unapprove(P, w.iid).expect("none to withdraw: GitLab's 404 is fine");
    assert_eq!(w.gl.count("POST", "/unapprove"), 2);

    // An empty sha is a sha that does not match, as in GitLab.
    assert!(c.approve(P, w.iid, "").unwrap_err().has_status(&[409]));
    // Without one, whatever the head is.
    c.send("POST", &format!("{}/approve", gitlab::merge_request_path(P, w.iid)), &[], None).unwrap();
    w.gl.set_reset_approvals_on_push(P, false);
    w.gl.push(P, w.iid, "aaa2");
    assert_eq!(w.gl.approved_by(P, w.iid), ["lint-bot"], "approvals stay when the project says so");
}

#[test]
fn approval_rules() {
    let w = world();
    w.gl.add_user("owner");
    let rule = |name: &str, rule_type: &str, section: &str, eligible: &[&str]| ApprovalRule {
        name: name.into(),
        rule_type: rule_type.into(),
        section: section.into(),
        approvals_required: 1,
        eligible_approvers: eligible.iter().map(|u| User { username: u.to_string(), ..Default::default() }).collect(),
        ..Default::default()
    };
    w.gl.set_approval_rules(
        P,
        w.iid,
        vec![
            rule("All Members", "any_approver", "", &[]),
            rule("*.tf", "code_owner", "infra", &["owner"]),
            rule("topics/", "code_owner", "gate", &["lint-bot"]),
        ],
    );
    let c = client(&w.gl, &w.bot);
    let rules = || Rules { state: c.approval_state(P, w.iid).unwrap(), bot: "lint-bot".into(), section: String::new() };
    assert_eq!(rules().waiting_for().as_deref(), Some("waiting for the approval rule All Members"));
    assert_eq!(w.gl.merge_request(P, w.iid).detailed_merge_status, "not_approved");

    w.gl.approve(P, w.iid, "alice");
    assert_eq!(rules().waiting_for().as_deref(), Some("waiting for the approval rule [infra] *.tf"));
    w.gl.approve(P, w.iid, "owner");
    assert_eq!(rules().waiting_for(), None, "the seal is the bot's to give");
    assert!(!rules().sealed());
    c.approve(P, w.iid, "aaa1").unwrap();
    let r = rules();
    assert!(r.sealed() && r.state.rules.iter().all(|r| r.approved), "{:?}", r.state);
    assert_eq!(w.gl.merge_request(P, w.iid).detailed_merge_status, "mergeable");
    let a: serde_json::Value =
        c.call("GET", &format!("{}/approvals", gitlab::merge_request_path(P, w.iid)), &[], None).unwrap();
    assert!(a["approved"] == true && a["approved_by"].as_array().unwrap().len() == 3, "{a}");
}

#[test]
fn merge_status_follows_the_merge_request() {
    let w = world();
    let status = || w.gl.merge_request(P, w.iid).detailed_merge_status;
    w.gl.update_merge_request(P, w.iid, |mr| mr.draft = true);
    assert_eq!(status(), "draft_status");
    w.gl.update_merge_request(P, w.iid, |mr| {
        mr.draft = false;
        mr.has_conflicts = true;
    });
    assert_eq!(status(), "conflict");
    assert!(w.gl.merge_request(P, w.iid).conflicts());
    w.gl.update_merge_request(P, w.iid, |mr| mr.detailed_merge_status = "checking".into());
    assert_eq!(status(), "checking", "set by the test, it stays");
    assert!(!w.gl.merge_request(P, w.iid).conflicts(), "GitLab is still checking");
}

#[test]
fn threads() {
    let w = world();
    let c = client(&w.gl, &w.bot);
    c.create_note(P, w.iid, "plain").unwrap();
    let pos = Position {
        base_sha: "b45e".into(),
        start_sha: "b45e".into(),
        head_sha: "aaa1".into(),
        position_type: "text".into(),
        old_path: "a.tf".into(),
        new_path: "a.tf".into(),
        new_line: 4,
    };
    let d = c.create_discussion(P, w.iid, "line 4 is wrong", &pos).unwrap();
    assert!(!d.id.is_empty() && d.notes[0].position.as_ref().unwrap().new_line == 4, "{d:?}");
    assert_eq!(w.gl.merge_request(P, w.iid).detailed_merge_status, "discussions_not_resolved");
    c.reply_discussion(P, w.iid, &d.id, "fixed?").unwrap();
    c.resolve_discussion(P, w.iid, &d.id).unwrap();
    let ds = c.discussions(P, w.iid).unwrap();
    assert_eq!(ds.len(), 2, "the plain note is a thread of its own: {ds:?}");
    let t = ds.iter().find(|x| x.id == d.id).unwrap();
    assert!(t.notes.len() == 2 && t.notes.iter().all(|n| n.resolved), "{t:?}");
    assert_eq!(w.gl.discussions(P, w.iid), ds);
    assert_eq!(c.notes(P, w.iid).unwrap().len(), 3, "notes of threads are notes");
    assert_eq!(w.gl.merge_request(P, w.iid).detailed_merge_status, "mergeable");
    assert!(c.reply_discussion(P, w.iid, "nope", "x").unwrap_err().is_not_found());
}

#[test]
fn commit_statuses() {
    let w = world();
    let c = client(&w.gl, &w.bot);
    let st = |state: &str| CommitStatus { name: "lint".into(), state: state.into(), ..Default::default() };
    c.set_commit_status(P, "aaa1", &st("running")).unwrap();
    let err = c.set_commit_status(P, "aaa1", &st("running")).unwrap_err();
    assert!(
        err.has_status(&[400]) && err.to_string().contains("Cannot transition status via :run from :running"),
        "{err}"
    );
    c.set_commit_status(P, "aaa1", &st("success")).unwrap();
    assert_eq!(w.gl.commit_statuses(P, "aaa1").len(), 1, "running → success is the same job");
    c.set_commit_status(P, "aaa1", &st("running")).unwrap();
    let all = c.all_commit_statuses(P, "aaa1").unwrap();
    assert_eq!(all.iter().map(|s| s.status.as_str()).collect::<Vec<_>>(), ["success", "running"]);
    let latest = c.commit_statuses(P, "aaa1").unwrap();
    assert!(latest.len() == 1 && latest[0].status == "running" && latest[0].r#ref == "topics", "{latest:?}");
    assert_eq!(latest[0].author.username, "lint-bot");
    let err = c.set_commit_status(P, "aaa1", &st("done")).unwrap_err();
    assert!(err.has_status(&[400]), "{err}");
}

#[test]
fn pipelines_and_artifacts() {
    let w = world();
    let c = client(&w.gl, &w.bot);
    w.gl.add_pipeline(P, "main", "m1", "success");
    let newest = w.gl.add_pipeline(P, "main", "m2", "running");
    w.gl.add_pipeline(P, "topics", "aaa1", "failed");
    let ps = c.pipelines(P, &[("ref", "main"), ("per_page", "1")]).unwrap();
    assert!(ps.len() == 1 && ps[0].id == newest && ps[0].status == "running", "{ps:?}");

    w.gl.set_artifact(P, "main", "lint job", "out/state.json", r#"{"seen": 3}"#);
    assert_eq!(c.job_artifact(P, "main", "lint job", "out/state.json").unwrap(), br#"{"seen": 3}"#);
    assert!(c.job_artifact(P, "main", "other", "out/state.json").unwrap_err().is_not_found());
}

/// keep_note, set_label and set_approval of a linter job, against the fake.
#[test]
fn mrci_in_a_pipeline() {
    let w = world();
    let c = mrci_client(&w);
    let head = mrci::head_with(|k| w.gl.ci_env(P, w.iid).get(k).cloned());
    assert_eq!(head, "aaa1");
    let key = mrci::marker_key(&Regex::new(r"<!-- my-lint key=(\w+) -->$").unwrap());
    let note = |text: &str, k: &str| format!("{text}\n\n<!-- my-lint key={k} -->");

    // Somebody quoting the marker does not make it the tool's note.
    w.gl.add_note(P, w.iid, "alice", &note("pasted", "k1"));
    c.keep_note(&note("2 problems", "k1"), &key).unwrap();
    let mine = |gl: &GitLab| -> Vec<String> {
        gl.notes(P, w.iid).into_iter().filter(|n| n.author.username == "lint-bot").map(|n| n.body).collect()
    };
    assert_eq!(mine(&w.gl), [note("2 problems", "k1")]);
    let first = w.gl.notes(P, w.iid)[1].id;

    w.gl.clear_requests();
    c.keep_note(&note("2 problems", "k1"), &key).unwrap();
    assert_eq!(w.gl.count("POST", "/notes") + w.gl.count("PUT", "") + w.gl.count("DELETE", ""), 0, "the same: nothing");

    c.keep_note(&note("2 problems, line 4", "k1"), &key).unwrap();
    assert_eq!(w.gl.notes(P, w.iid)[1].id, first, "the same key: edited in place");
    assert_eq!(mine(&w.gl), [note("2 problems, line 4", "k1")]);

    c.keep_note(&note("all good", "k2"), &key).unwrap();
    assert_eq!(mine(&w.gl), [note("all good", "k2")], "a new verdict is posted, the old one goes");
    assert_ne!(w.gl.notes(P, w.iid).iter().find(|n| n.author.username == "lint-bot").unwrap().id, first);
    assert_eq!(w.gl.notes(P, w.iid)[0].body, note("pasted", "k1"), "alice's note stays");

    // Labels: a scoped label replaces its siblings where GitLab does that...
    let set = ["my-lint::passed", "my-lint::blocked"];
    c.set_label("my-lint::blocked", &set).unwrap();
    c.set_label("my-lint::passed", &set).unwrap();
    assert_eq!(w.gl.labels(P, w.iid), ["team::infra", "my-lint::passed"]);
    // ...and where it does not, the explicit removal does it.
    w.gl.set_scoped_labels(false);
    c.set_label("my-lint::blocked", &set).unwrap();
    assert_eq!(w.gl.labels(P, w.iid), ["team::infra", "my-lint::blocked"]);
    w.gl.clear_requests();
    c.set_label("my-lint::blocked", &set).unwrap();
    assert_eq!(w.gl.count("PUT", ""), 0, "right already: nothing written");
    c.set_label("", &set).unwrap();
    assert_eq!(w.gl.labels(P, w.iid), ["team::infra"]);

    // The approval.
    assert_eq!(c.set_approval_outcome(true, &head).unwrap(), Outcome::Given);
    assert_eq!(w.gl.approved_by(P, w.iid), ["lint-bot"]);
    assert_eq!(c.set_approval_outcome(false, &head).unwrap(), Outcome::Removed);
    assert_eq!(c.set_approval_outcome(false, &head).unwrap(), Outcome::Nothing);

    // GitLab approved and the answer got lost: the retry gets 401, the
    // approval is there.
    w.gl.fault(Fault::new("POST", "/approve").lose_answer());
    assert_eq!(c.set_approval_outcome(true, &head).unwrap(), Outcome::Already);
    assert_eq!(w.gl.count("POST", "/approve"), 3);

    // A push during the job: the approvals go, and the job that checked the
    // previous head leaves the merge request alone.
    w.gl.push(P, w.iid, "aaa2");
    assert!(w.gl.approved_by(P, w.iid).is_empty(), "approvals after a push");
    assert_eq!(c.set_approval_outcome(true, &head).unwrap(), Outcome::Stale { stands: false });
    assert_eq!(w.gl.count("POST", "/approve"), 3);

    // The approval of the previous head is still there until GitLab's reset
    // job runs: it is withdrawn and given again for the new head.
    c.set_approval(true, "aaa2").unwrap();
    w.gl.push_reset_later(P, w.iid, "aaa3");
    assert_eq!(w.gl.approved_by(P, w.iid), ["lint-bot"], "the stale approval");
    w.gl.clear_requests();
    assert_eq!(c.set_approval_outcome(true, "aaa3").unwrap(), Outcome::Given);
    assert_eq!(w.gl.count("POST", "/unapprove"), 1);
    w.gl.reset_approvals(P, w.iid);
    assert_eq!(w.gl.approved_by(P, w.iid), ["lint-bot"], "given for the head: the reset keeps it");
}

#[test]
fn pages() {
    let w = world();
    w.gl.set_max_per_page(2);
    for i in 0..5 {
        w.gl.add_note(P, w.iid, "alice", &format!("note {i}"));
    }
    let c = client(&w.gl, &w.bot);
    let notes = c.notes(P, w.iid).unwrap();
    assert_eq!(
        notes.iter().map(|n| n.body.as_str()).collect::<Vec<_>>(),
        ["note 0", "note 1", "note 2", "note 3", "note 4"]
    );
    assert_eq!(w.gl.count("GET", "/notes"), 3, "five notes, pages of two");
    let r = w.gl.requests().pop().unwrap();
    assert_eq!((r.query_get("page").as_deref(), r.query_get("per_page").as_deref()), (Some("3"), Some("100")));
}

#[test]
fn faults() {
    let w = world();
    let mut c = client(&w.gl, &w.bot);
    let slept = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s = slept.clone();
    c.sleep = Some(Arc::new(move |d| {
        s.lock().unwrap().push(d);
        Ok(())
    }));
    c.retry.max_retry_after = Duration::from_secs(60);

    w.gl.fault(Fault::new("GET", "/merge_requests/1").status(503).times(2).retry_after("9"));
    assert_eq!(c.merge_request(P, w.iid).unwrap().iid, 1);
    assert_eq!(*slept.lock().unwrap(), [Duration::from_secs(9), Duration::from_secs(9)]);
    assert_eq!(w.gl.count("GET", "/merge_requests/1"), 3);

    // A write is not retried; the fault did not do it.
    w.gl.fault(Fault::new("POST", "/notes"));
    assert!(c.create_note(P, w.iid, "x").unwrap_err().has_status(&[502]));
    assert!(w.gl.notes(P, w.iid).is_empty());

    // A lost answer: it is done all the same.
    w.gl.fault(Fault::new("POST", "/notes").lose_answer());
    assert!(c.create_note(P, w.iid, "x").is_err());
    assert_eq!(w.gl.notes(P, w.iid).len(), 1);

    // Slow: the client's timeout.
    w.gl.fault(Fault::slow("GET", "/user", Duration::from_millis(300)));
    c.agent = gitlab::agent(Some(Duration::from_millis(50)));
    c.retry = gitlab::Retry::NONE;
    let err = c.current_user().unwrap_err();
    assert!(err.api().is_some_and(|a| a.timed_out()), "{err}");
}

#[test]
fn handlers_come_first() {
    let w = world();
    w.gl.handle(|r| (r.path == "/api/v4/version").then(|| Response::json(200, &json!({"version": "18.6.0"}))));
    w.gl.handle(|r| {
        (r.method == "GET" && r.path.ends_with("/merge_requests/1") && r.user.as_deref() == Some("alice"))
            .then(|| Response::new(403, r#"{"message":"403 Forbidden"}"#))
    });
    let c = client(&w.gl, &w.bot);
    let v: serde_json::Value = c.call("GET", "/version", &[], None).unwrap();
    assert_eq!(v["version"], "18.6.0");
    assert!(c.merge_request(P, w.iid).is_ok());
    assert!(client(&w.gl, &w.alice).merge_request(P, w.iid).unwrap_err().has_status(&[403]));
}

#[tokio::test]
async fn async_client() {
    let w = world();
    let c = AsyncClient::new(w.gl.url(), static_token(&w.bot.token));
    assert_eq!(c.merge_request(P, w.iid).await.unwrap().sha, "aaa1");
    c.create_note(P, w.iid, "async").await.unwrap();
    c.add_label(P, w.iid, "my-lint::passed").await.unwrap();
    c.approve(P, w.iid, "aaa1").await.unwrap();
    assert_eq!(w.gl.notes(P, w.iid)[0].body, "async");
    assert_eq!(w.gl.labels(P, w.iid), ["team::infra", "my-lint::passed"]);
    assert_eq!(w.gl.approved_by(P, w.iid), ["lint-bot"]);

    let mut c = c;
    c.sleep = Some(Arc::new(|_| Box::pin(async { Ok(()) })));
    w.gl.fault(Fault::new("GET", "/diffs").times(2));
    assert_eq!(c.diffs(P, w.iid).await.unwrap().len(), 2);
}

#[test]
fn ci_env() {
    let w = world();
    let env = w.gl.ci_env(P, w.iid);
    assert_eq!(env["CI_API_V4_URL"], w.gl.api());
    assert_eq!(env["CI_PROJECT_PATH"], P);
    assert_eq!(env["CI_MERGE_REQUEST_IID"], "1");
    assert_eq!(env["CI_MERGE_REQUEST_SOURCE_BRANCH_NAME"], "topics");
    assert_eq!(env["CI_MERGE_REQUEST_TARGET_BRANCH_NAME"], "main");
    assert_eq!(env["CI_MERGE_REQUEST_DIFF_BASE_SHA"], "b45e");
    let err = mrci::Client::from_env_with("my-lint", "NOPE", |k| env.get(k).cloned()).unwrap_err();
    assert_eq!(err.to_string(), "NOPE is not set");
}
