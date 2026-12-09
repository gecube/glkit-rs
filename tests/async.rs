//! AsyncClient: the transport tests of the blocking client, awaited.
mod common;

use common::{Req, Resp, dead_url, serve};
use glkit::gitlab::{AsyncClient, AsyncSleep, Error, Position, Retry, file_token, static_token};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A sleep that records the pauses instead of waiting.
fn recorder() -> (AsyncSleep, Arc<Mutex<Vec<Duration>>>) {
    let slept = Arc::new(Mutex::new(Vec::new()));
    let s = slept.clone();
    (
        Arc::new(move |d| {
            s.lock().unwrap().push(d);
            Box::pin(async { Ok(()) })
        }),
        slept,
    )
}

#[tokio::test]
async fn endpoints() {
    let last: Arc<Mutex<Option<Req>>> = Arc::new(Mutex::new(None));
    let l = last.clone();
    let srv = serve(move |r: &Req| {
        *l.lock().unwrap() = Some(r.clone());
        if r.header("PRIVATE-TOKEN") != Some("tok") {
            return Resp::new(401, r#"{"message":"401 Unauthorized"}"#);
        }
        match r.route().as_str() {
            "GET /api/v4/user" => Resp::ok(r#"{"id": 5, "username": "lint-bot"}"#),
            "GET /api/v4/projects/g%2Fp/merge_requests/7" => {
                Resp::ok(r#"{"iid": 7, "sha": "abc", "labels": null, "diff_refs": {"base_sha": "b"}}"#)
            }
            "GET /api/v4/projects/g%2Fp/merge_requests/7/diffs" => match r.query_get("page").as_deref() {
                Some("1") => Resp::ok(r#"[{"new_path": "a"}]"#).header("X-Next-Page", "2"),
                _ => Resp::ok(r#"[{"new_path": "b"}]"#),
            },
            "POST /api/v4/projects/g%2Fp/merge_requests/7/discussions" => Resp::new(201, r#"{"id": "d1"}"#),
            "POST /api/v4/projects/g%2Fp/merge_requests/7/unapprove" => Resp::new(404, r#"{"message":"404"}"#),
            "GET /api/v4/projects/g%2Fp/jobs/artifacts/main/raw/out/s.json" => Resp::ok("raw bytes"),
            _ => Resp::new(201, "{}"),
        }
    });
    let c = AsyncClient::new(&format!("{}/", srv.url), static_token("tok"));
    let last = || last.lock().unwrap().clone().unwrap();

    assert_eq!(c.current_user().await.unwrap().username, "lint-bot");
    let mr = c.merge_request("g/p", 7).await.unwrap();
    assert!(mr.sha == "abc" && mr.labels.is_empty() && mr.diff_refs.base_sha == "b", "{mr:?}");
    let diffs = c.diffs("g/p", 7).await.unwrap();
    assert_eq!(diffs.iter().map(|d| d.new_path.as_str()).collect::<Vec<_>>(), ["a", "b"]);

    c.create_note("g/p", 7, "hello").await.unwrap();
    let r = last();
    assert!(r.route() == "POST /api/v4/projects/g%2Fp/merge_requests/7/notes" && r.json() == json!({"body": "hello"}));
    assert_eq!(r.header("Content-Type"), Some("application/json"));

    let d = c.create_discussion("g/p", 7, "x", &Position { new_line: 3, ..Default::default() }).await.unwrap();
    assert_eq!(d.id, "d1");
    assert_eq!(last().json()["position"]["new_line"], 3);
    c.resolve_discussion("g/p", 7, "d1").await.unwrap();
    assert!(last().method == "PUT" && last().query == "resolved=true");
    c.unapprove("g/p", 7).await.expect("an approval that is gone is withdrawn");
    c.add_label("g/p", 7, "lint::passed").await.unwrap();
    assert_eq!(last().json()["add_labels"], "lint::passed");
    assert_eq!(c.job_artifact("g/p", "main", "lint job", "out/s.json").await.unwrap(), b"raw bytes");
    assert_eq!(last().query, "job=lint+job");

    let err = AsyncClient::new(&srv.url, static_token("wrong")).current_user().await.unwrap_err();
    assert!(err.has_status(&[401]), "wrong token: {err}");
}

#[tokio::test]
async fn retries() {
    let gets = Arc::new(Mutex::new(0));
    let posts = Arc::new(Mutex::new(0));
    let (g, p) = (gets.clone(), posts.clone());
    let srv = serve(move |r: &Req| match r.method.as_str() {
        "GET" => {
            let mut g = g.lock().unwrap();
            *g += 1;
            if *g < 3 {
                return Resp::new(502, "bad gateway");
            }
            Resp::ok("[]")
        }
        _ => {
            *p.lock().unwrap() += 1;
            Resp::new(503, "unavailable")
        }
    });
    let mut c = AsyncClient::new(&srv.url, static_token("tok"));
    let (sleep, slept) = recorder();
    c.sleep = Some(sleep);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let ll = lines.clone();
    c.logf = Some(Arc::new(move |m: &str| ll.lock().unwrap().push(m.to_string())));

    c.diffs("1", 7).await.unwrap();
    assert_eq!(*gets.lock().unwrap(), 3);
    assert_eq!(*slept.lock().unwrap(), Retry::default().delays);
    assert!(lines.lock().unwrap()[0].contains("HTTP 502: bad gateway; retrying in 1s"), "{:?}", lines.lock().unwrap());

    assert!(c.create_note("1", 7, "x").await.is_err());
    assert_eq!(*posts.lock().unwrap(), 1, "POST on 503: one try");
    *posts.lock().unwrap() = 0;
    c.retry.writes = true;
    let err = c.create_note("1", 7, "x").await.unwrap_err();
    assert!(*posts.lock().unwrap() == 3 && err.to_string().contains("after 3 attempts"), "{err}");
}

#[tokio::test]
async fn retry_after() {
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
    let mut c = AsyncClient::with_api(srv.url.clone(), static_token("tok"));
    c.retry.delays = vec![Duration::from_secs(1)];
    c.sleep = Some(sleep);
    for limit in [Duration::ZERO, Duration::from_secs(60), Duration::from_secs(3)] {
        c.retry.max_retry_after = limit;
        c.current_user().await.unwrap();
    }
    assert_eq!(*slept.lock().unwrap(), [1, 7, 3].map(Duration::from_secs));
}

/// Without a sleep of its own the client waits on tokio's timer.
#[tokio::test]
async fn sleeps_on_tokio() {
    let n = Arc::new(Mutex::new(0));
    let nn = n.clone();
    let srv = serve(move |_| {
        let mut n = nn.lock().unwrap();
        *n += 1;
        if *n == 1 { Resp::new(502, "down") } else { Resp::ok(r#"{"id": 1}"#) }
    });
    let mut c = AsyncClient::with_api(srv.url.clone(), static_token("tok"));
    c.retry.delays = vec![Duration::from_millis(20)];
    let t = std::time::Instant::now();
    assert_eq!(c.current_user().await.unwrap().id, 1);
    assert!(t.elapsed() >= Duration::from_millis(20));
}

#[tokio::test]
async fn retry_stops_when_the_sleep_says_so() {
    let n = Arc::new(Mutex::new(0));
    let nn = n.clone();
    let srv = serve(move |_| {
        *nn.lock().unwrap() += 1;
        Resp::new(502, "down")
    });
    let mut c = AsyncClient::with_api(srv.url.clone(), static_token("tok"));
    c.retry.delays = vec![Duration::from_secs(3600)];
    c.sleep = Some(Arc::new(|_| Box::pin(async { Err(Error::Other("shutting down".into())) })));
    let err = c.current_user().await.unwrap_err();
    assert!(matches!(&err, Error::Other(s) if s == "shutting down"), "{err}");
    assert_eq!(*n.lock().unwrap(), 1);
}

#[tokio::test]
async fn network_error_and_timeout() {
    let mut c = AsyncClient::with_api(format!("{}/tok3n", dead_url()), static_token("tok3n"));
    c.retry.delays = vec![Duration::ZERO];
    let err = c.current_user().await.unwrap_err();
    let api = err.api().expect("an ApiError");
    assert!(api.status == 0 && api.attempts == 2 && !api.timed_out(), "{err}");
    assert!(!err.to_string().contains("tok3n"), "{err}");

    let srv = serve(|_| {
        std::thread::sleep(Duration::from_millis(500));
        Resp::ok("{}")
    });
    let mut c = AsyncClient::with_api(srv.url.clone(), static_token("tok"));
    c.http = glkit::gitlab::http_client(Some(Duration::from_millis(50)));
    let err = c.current_user().await.unwrap_err();
    assert!(err.api().is_some_and(|a| a.timed_out()), "{err}");
}

#[tokio::test]
async fn errors_never_carry_the_token() {
    let srv = serve(|r: &Req| {
        Resp::new(400, format!("bad header PRIVATE-TOKEN: {}", r.header("PRIVATE-TOKEN").unwrap_or("")))
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, "from-file\n").unwrap();
    for c in [
        AsyncClient::with_api(srv.url.clone(), static_token("s3cret")),
        AsyncClient::with_api(srv.url.clone(), file_token(&path)),
        AsyncClient::with_api("http://bad host/s3cret", static_token("s3cret")),
        // A token no header can carry.
        AsyncClient::with_api(srv.url.clone(), static_token("s3cret\n")),
    ] {
        let err = c.current_user().await.unwrap_err().to_string();
        assert!(!err.contains("s3cret") && !err.contains("from-file"), "{err}");
    }
}

#[tokio::test]
async fn decode_error_and_bad_next_page() {
    let srv = serve(|r: &Req| match r.path.as_str() {
        "/user" => Resp::ok("not json"),
        _ => Resp::ok("[]").header("X-Next-Page", "two"),
    });
    let c = AsyncClient::with_api(srv.url.clone(), static_token("tok"));
    let err = c.current_user().await.unwrap_err();
    assert!(matches!(err, Error::Decode { .. }) && err.to_string().starts_with("GET /user: decoding"), "{err}");
    let err = c.diffs("1", 1).await.unwrap_err();
    assert!(err.to_string().contains(r#"X-Next-Page "two""#), "{err}");
}

/// A bot serves several merge requests at once: its futures go to other
/// threads.
#[test]
fn futures_are_send() {
    fn check<T: Send>(_: &T) {}
    fn sync<T: Send + Sync + Clone>() {}
    sync::<AsyncClient>();
    let c = AsyncClient::with_api("http://127.0.0.1:1", static_token("tok"));
    check(&c.merge_request("1", 1));
    check(&c.diffs("1", 1));
    check(&c.send("GET", "/user", &[], None));
}
