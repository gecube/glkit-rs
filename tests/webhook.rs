use glkit::webhook::{Event, MAX_BODY, Receiver, Rejected};
use http::HeaderMap;

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in pairs {
        h.insert(*k, v.parse().unwrap());
    }
    h
}

fn hook(token: &str, event: &str) -> HeaderMap {
    headers(&[("X-Gitlab-Token", token), ("X-Gitlab-Event", event)])
}

// Trimmed from the examples in GitLab's webhook events documentation.
const MERGE_REQUEST: &str = r##"{
  "object_kind": "merge_request", "event_type": "merge_request",
  "user": {"id": 1, "name": "Administrator", "username": "root", "avatar_url": null, "email": "[REDACTED]"},
  "project": {"id": 1, "name": "Gitlab Test", "description": null, "web_url": "http://example.com/gitlabhq/gitlab-test",
    "path_with_namespace": "gitlabhq/gitlab-test", "default_branch": "master", "ci_config_path": null},
  "object_attributes": {
    "id": 99, "iid": 1, "target_branch": "master", "source_branch": "ms-viewport", "source_project_id": 14,
    "author_id": 51, "assignee_ids": [6], "title": "MS-Viewport", "created_at": "2013-12-03T17:23:34Z",
    "updated_at": "2013-12-03T17:23:34Z", "milestone_id": null, "state": "opened", "draft": false,
    "detailed_merge_status": "not_open", "target_project_id": 14, "description": null,
    "url": "http://example.com/diaspora/merge_requests/1",
    "last_commit": {"id": "da1560886d4f094c3e6c9ef40349f7d38b5d27d7", "message": "fixed readme",
      "title": "Update file README.md", "timestamp": "2012-01-03T23:36:29+02:00",
      "url": "http://example.com/awesome_space/awesome_project/commits/da15608", "author": {"name": "GitLab dev user"}},
    "labels": [{"id": 206, "title": "API", "color": "#ffffff", "project_id": 14}],
    "action": "update", "oldrev": "95790bf891e76fee5e1747ab589903a6a1f80f22"
  },
  "labels": [{"id": 206, "title": "API"}],
  "changes": {
    "updated_by_id": {"previous": null, "current": 1},
    "labels": {"previous": [{"id": 206, "title": "API"}], "current": [{"id": 205, "title": "Platform"}]}
  },
  "reviewers": [{"id": 6, "name": "User1", "username": "user1"}]
}"##;

const NOTE: &str = r#"{
  "object_kind": "note", "event_type": "note",
  "user": {"id": 1, "name": "Administrator", "username": "root"},
  "project_id": 5,
  "project": {"id": 5, "path_with_namespace": "gitlab-org/gitlab-test", "default_branch": "master"},
  "object_attributes": {"id": 1244, "note": "/recheck", "noteable_type": "MergeRequest", "author_id": 1,
    "project_id": 5, "attachment": null, "line_code": null, "commit_id": "", "noteable_id": 7, "system": false,
    "st_diff": null, "type": null, "action": "create", "discussion_id": "abc123",
    "url": "http://example.com/gitlab-org/gitlab-test/merge_requests/1#note_1244"},
  "merge_request": {"id": 7, "target_branch": "markdown", "source_branch": "master", "source_project_id": 5,
    "author_id": 8, "title": "Tempora et eos debitis quae laborum et.", "state": "opened", "iid": 1,
    "description": "Et voluptas corrupti assumenda temporibus.", "detailed_merge_status": "not_open",
    "last_commit": {"id": "562e173be03b8ff2efb05345d12df18815438a4b", "title": "Merge branch 'another-branch'"},
    "draft": false, "labels": []}
}"#;

const PIPELINE: &str = r#"{
  "object_kind": "pipeline",
  "object_attributes": {"id": 31, "iid": 3, "name": "Pipeline for branch: master", "ref": "master", "tag": false,
    "sha": "bcbb5ec396a2c0f828686f14fac9b80b780504f2", "before_sha": "bcbb5ec396a2c0f828686f14fac9b80b780504f2",
    "source": "merge_request_event", "status": "success", "detailed_status": "passed",
    "stages": ["build", "test", "deploy"], "created_at": "2016-08-12 15:23:28 UTC",
    "finished_at": "2016-08-12 15:26:29 UTC", "duration": 63, "queued_duration": null, "variables": [],
    "url": "http://example.com/gitlab-org/gitlab-test/-/pipelines/31"},
  "merge_request": {"id": 1, "iid": 1, "title": "Test", "source_branch": "test", "source_project_id": 1,
    "target_branch": "master", "target_project_id": 1, "state": "opened", "merge_status": "can_be_merged",
    "detailed_merge_status": "mergeable", "url": "http://192.168.64.1:3005/gitlab-org/gitlab-test/merge_requests/1"},
  "user": {"id": 1, "name": "Administrator", "username": "root"},
  "project": {"id": 1, "path_with_namespace": "gitlab-org/gitlab-test", "default_branch": "master"},
  "commit": {"id": "bcbb5ec396a2c0f828686f14fac9b80b780504f2", "message": "test\n", "title": "test"},
  "builds": []
}"#;

const PUSH: &str = r#"{
  "object_kind": "push", "event_name": "push",
  "before": "95790bf891e76fee5e1747ab589903a6a1f80f22", "after": "da1560886d4f094c3e6c9ef40349f7d38b5d27d7",
  "ref": "refs/heads/master", "ref_protected": true, "checkout_sha": "da1560886d4f094c3e6c9ef40349f7d38b5d27d7",
  "user_id": 4, "user_name": "John Smith", "user_username": "jsmith", "user_email": "john@example.com",
  "project_id": 15, "project": {"id": 15, "path_with_namespace": "mike/diaspora", "default_branch": "master"},
  "commits": [{"id": "b6568db1bc1dcd7f8b4d5a946b0b91f9dacd7327", "message": "Update Catalan translation to e38cb41.\n\nSee https://gitlab.com/gitlab-org/gitlab for more information",
    "title": "Update Catalan translation to e38cb41.", "timestamp": "2011-12-12T14:27:31+02:00",
    "url": "http://example.com/mike/diaspora/commit/b6568db1bc1dcd7f8b4d5a946b0b91f9dacd7327",
    "author": {"name": "Jordi Mallach"}, "added": ["CHANGELOG"], "modified": ["app/controller/application.rb"], "removed": []}],
  "total_commits_count": 4
}"#;

#[test]
fn token() {
    let rx = Receiver::new("s3cret");
    let body = br#"{"object_kind": "push"}"#;
    assert!(rx.receive(&hook("s3cret", "Push Hook"), body).is_ok());
    for (h, want) in [
        (headers(&[("X-Gitlab-Event", "Push Hook")]), Rejected::NoToken),
        (hook("s3cres", "Push Hook"), Rejected::BadToken),
        (hook("s3cret ", "Push Hook"), Rejected::BadToken),
        (hook("s3cre", "Push Hook"), Rejected::BadToken),
        (hook("", "Push Hook"), Rejected::BadToken),
    ] {
        let err = rx.receive(&h, body).unwrap_err();
        assert_eq!(err, want);
        assert_eq!(err.status(), 401);
        assert!(!err.to_string().contains("s3cre"), "{err}");
    }
    // The token comes first: nothing else of a stranger's request is read.
    let err = rx.receive(&headers(&[("X-Gitlab-Token", "x")]), b"junk").unwrap_err();
    assert_eq!(err, Rejected::BadToken);
}

#[test]
fn no_secret_takes_nothing() {
    for rx in [Receiver::new(""), Receiver::with_secrets(Vec::<String>::new()), Receiver::with_secrets(["", ""])] {
        for h in [hook("", "Push Hook"), headers(&[("X-Gitlab-Event", "Push Hook")])] {
            let err = rx.receive(&h, b"{}").unwrap_err();
            assert!(matches!(err, Rejected::NoSecret(_)) && err.status() == 500, "{err}");
        }
    }
}

#[test]
fn rotation() {
    let rx = Receiver::with_secrets(["old", "new"]);
    for t in ["old", "new"] {
        assert!(rx.check_token(Some(t.as_bytes())).is_ok(), "{t}");
    }
    assert_eq!(rx.check_token(Some(b"older")), Err(Rejected::BadToken));
}

#[test]
fn secrets_from_a_file_are_read_on_every_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret");
    let rx = Receiver::from_file(&path);
    let err = rx.check_token(Some(b"one")).unwrap_err();
    assert!(matches!(&err, Rejected::NoSecret(s) if s.contains("reading the secret tokens")), "{err}");
    std::fs::write(&path, "\n  \n").unwrap();
    assert!(matches!(rx.check_token(Some(b"")), Err(Rejected::NoSecret(_))), "blank file");
    std::fs::write(&path, "one\n").unwrap();
    assert!(rx.check_token(Some(b"one")).is_ok());
    std::fs::write(&path, " one \ntwo\n").unwrap();
    assert!(rx.check_token(Some(b"one")).is_ok() && rx.check_token(Some(b"two")).is_ok(), "while rotating");
    std::fs::write(&path, "two\n").unwrap();
    assert_eq!(rx.check_token(Some(b"one")), Err(Rejected::BadToken), "after rotating");
}

#[test]
fn what_is_not_a_gitlab_hook() {
    let rx = Receiver::new("t").max_body(64);
    assert_eq!(rx.body_limit(), 64);
    assert_eq!(Receiver::new("t").body_limit(), MAX_BODY);
    let big = vec![b' '; 65];
    let err = rx.receive(&hook("t", "Push Hook"), &big).unwrap_err();
    assert!(matches!(err, Rejected::TooLarge { size: 65, max: 64 }) && err.status() == 413, "{err}");
    let err = rx.receive(&headers(&[("X-Gitlab-Token", "t")]), b"{}").unwrap_err();
    assert!(err == Rejected::NoEvent && err.status() == 400);
    for body in [&b"not json"[..], b"[1]", b""] {
        let err = rx.receive(&hook("t", "Push Hook"), body).unwrap_err();
        assert!(matches!(err, Rejected::BadPayload(_)) && err.status() == 400, "{err}");
    }
}

#[test]
fn headers_of_the_delivery() {
    let rx = Receiver::new("t");
    let h = headers(&[
        ("X-Gitlab-Token", "t"),
        ("X-Gitlab-Event", "System Hook"),
        ("X-Gitlab-Event-UUID", "13792a34-cac6-4fda-95a8-c58e00a3954e"),
        ("X-Gitlab-Webhook-UUID", "4c4b0d73-5e8b-4fb6-9b61-1b5d9a0b6e6b"),
        ("Idempotency-Key", "f5e5f430-f57b-4e6e-9fac-d9128cd7232f"),
        ("X-Gitlab-Instance", "https://gitlab.example.com"),
    ]);
    let hk = rx.receive(&h, br#"{"event_name": "project_create"}"#).unwrap();
    assert_eq!(hk.event, "System Hook");
    assert_eq!(hk.kind, "project_create", "a system hook without object_kind");
    assert_eq!(hk.event_uuid.as_deref(), Some("13792a34-cac6-4fda-95a8-c58e00a3954e"));
    assert_eq!(hk.webhook_uuid.as_deref(), Some("4c4b0d73-5e8b-4fb6-9b61-1b5d9a0b6e6b"));
    assert_eq!(hk.idempotency_key.as_deref(), Some("f5e5f430-f57b-4e6e-9fac-d9128cd7232f"));
    assert_eq!(hk.instance.as_deref(), Some("https://gitlab.example.com"));
    assert_eq!(hk.event().unwrap(), Event::Other);
    assert_eq!(hk.payload["event_name"], "project_create");
}

#[test]
fn merge_request_event() {
    let hk = Receiver::new("t").receive(&hook("t", "Merge Request Hook"), MERGE_REQUEST.as_bytes()).unwrap();
    assert_eq!(hk.kind, "merge_request");
    let Event::MergeRequest(mr) = hk.event().unwrap() else { panic!("{:?}", hk.event()) };
    let a = &mr.object_attributes;
    assert!(a.iid == 1 && a.action == "update" && a.state == "opened" && !a.draft, "{a:?}");
    assert_eq!(a.head_sha(), Some("da1560886d4f094c3e6c9ef40349f7d38b5d27d7"));
    assert_eq!((a.source_branch.as_str(), a.target_branch.as_str()), ("ms-viewport", "master"));
    assert_eq!(mr.project.path_with_namespace, "gitlabhq/gitlab-test");
    assert_eq!(mr.user.username, "root");
    assert_eq!(mr.reviewers[0].username, "user1");
    assert_eq!(a.labels[0].title, "API");
    assert!(mr.has_new_commits(), "an update with oldrev");
    assert!(mr.changed("labels") && !mr.changed("draft"));
    assert_eq!(mr.changes["labels"].current[0]["title"], "Platform");

    for (action, oldrev, want) in [
        ("open", None, true),
        ("reopen", None, true),
        ("update", None, false),
        ("update", Some(""), false),
        ("approved", None, false),
        ("merge", None, false),
    ] {
        let mut mr = (*mr).clone();
        mr.object_attributes.action = action.into();
        mr.object_attributes.oldrev = oldrev.map(Into::into);
        assert_eq!(mr.has_new_commits(), want, "{action} {oldrev:?}");
    }
}

#[test]
fn note_event() {
    let hk = Receiver::new("t").receive(&hook("t", "Note Hook"), NOTE.as_bytes()).unwrap();
    let Event::Note(n) = hk.event().unwrap() else { panic!() };
    assert!(n.object_attributes.note == "/recheck" && n.object_attributes.note_type.is_empty(), "type: null");
    assert_eq!(n.object_attributes.discussion_id, "abc123");
    let mr = n.on_merge_request().expect("a note on a merge request");
    assert_eq!(mr.iid, 1);
    assert_eq!(mr.head_sha(), Some("562e173be03b8ff2efb05345d12df18815438a4b"));
    assert_eq!(n.project.id, 5);

    let mut on_commit = (*n).clone();
    on_commit.object_attributes.noteable_type = "Commit".into();
    assert!(on_commit.on_merge_request().is_none());
}

#[test]
fn pipeline_event() {
    let hk = Receiver::new("t").receive(&hook("t", "Pipeline Hook"), PIPELINE.as_bytes()).unwrap();
    let Event::Pipeline(p) = hk.event().unwrap() else { panic!() };
    let a = &p.object_attributes;
    assert!(a.id == 31 && a.git_ref == "master" && a.status == "success" && a.source == "merge_request_event");
    assert_eq!(p.merge_request.as_ref().unwrap().detailed_merge_status, "mergeable");
    assert_eq!(p.commit.as_ref().unwrap().title, "test");
}

#[test]
fn push_event() {
    let hk = Receiver::new("t").receive(&hook("t", "Push Hook"), PUSH.as_bytes()).unwrap();
    let Event::Push(p) = hk.event().unwrap() else { panic!() };
    assert!(p.branch() == Some("master") && p.tag().is_none() && !p.created() && !p.deleted());
    assert!(p.user_username == "jsmith" && p.total_commits_count == 4 && p.commits[0].added == ["CHANGELOG"]);

    let tag = r#"{"object_kind": "tag_push", "before": "0000000000000000000000000000000000000000",
        "after": "82b3d5ae55f7080f1e6022629cdb57bfae7cccc7", "ref": "refs/tags/v1.0.0", "checkout_sha": null, "commits": []}"#;
    let hk = Receiver::new("t").receive(&hook("t", "Tag Push Hook"), tag.as_bytes()).unwrap();
    let Event::Push(p) = hk.event().unwrap() else { panic!() };
    assert!(p.tag() == Some("v1.0.0") && p.created() && !p.deleted());

    let gone = r#"{"object_kind": "push", "before": "da1560886d4f094c3e6c9ef40349f7d38b5d27d7",
        "after": "0000000000000000000000000000000000000000", "ref": "refs/heads/feature", "commits": null}"#;
    let hk = Receiver::new("t").receive(&hook("t", "Push Hook"), gone.as_bytes()).unwrap();
    let Event::Push(p) = hk.event().unwrap() else { panic!() };
    assert!(p.deleted() && p.commits.is_empty());
}

/// A field of another type than expected fails the event, not the request:
/// the hook was GitLab's, and the payload is still there.
#[test]
fn an_event_that_does_not_read() {
    let hk = Receiver::new("t")
        .receive(
            &hook("t", "Merge Request Hook"),
            br#"{"object_kind": "merge_request", "object_attributes": {"iid": "seven"}}"#,
        )
        .unwrap();
    assert!(hk.event().is_err());
    assert_eq!(hk.payload["object_attributes"]["iid"], "seven");
}

#[test]
fn receivers_are_send_and_sync() {
    fn check<T: Send + Sync + Clone>() {}
    check::<Receiver>();
}
