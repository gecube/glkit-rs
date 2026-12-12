# glkit-rs

[![test](https://github.com/gecube/glkit-rs/actions/workflows/test.yml/badge.svg)](https://github.com/gecube/glkit-rs/actions/workflows/test.yml)

Rust building blocks for linters and bots that review GitLab merge requests.
The Rust port of the Go [glkit](https://github.com/gecube/glkit) (as of its
v0.4.1; the two are versioned apart): the same modules, the same behaviour,
the same tests; and, beyond the Go one, an async client.

A linter that runs in a merge request pipeline, or a bot that reviews merge
requests, usually ends up writing the same glue: post its verdict as a note
without flooding the MR, mark the MR with a label people can filter by,
approve when the check passes and take the approval back when it does not,
and survive GitLab answering 502 in the middle of all that. glkit is that
glue.

## Modules

| Module | What it does |
|---|---|
| `gitlab` | The REST API v4 client: one transport with the retries the caller picks, a token read from a file on every request, and the endpoints reviewing tools use: merge requests, notes, approvals and approval rules, diff threads, commit statuses, labels, job artifacts, pipelines. |
| `mrci` | The merge request the CI pipeline runs for: one note kept up to date, one label of a scope, the bot's approval for the checked commit. |
| `approvals` | The approval rules of a merge request as a gate bot sees them: its CODEOWNERS section is the seal it gives last, every other rule must be met first. |
| `cigit` | The git side of a merge request pipeline: the base commit, a worktree of it, the changed files. |
| `mdnote` | Markdown table rows and links to a file at a commit, for notes. |
| `webhook` | Receives GitLab's webhooks: the `X-Gitlab-Token` check in constant time, the events tools on merge requests read. |
| `gitlabtest` | A fake GitLab for tests, on a local port: merge requests, notes, labels, approvals, statuses, and faults on demand. |

Each module is a cargo feature of the same name. The first five are on by
default; `webhook` and `gitlabtest` are not, nor is `async`, which adds
`gitlab::AsyncClient`. `cigit` needs nothing but `git` on the PATH; `mdnote`
only `percent-encoding`. HTTP goes through [ureq](https://crates.io/crates/ureq),
blocking, or [reqwest](https://crates.io/crates/reqwest) on tokio for
`AsyncClient`, with rustls (feature `rustls`, default) or the platform's TLS
(`native-tls`).

## Install

```toml
[dependencies]
glkit = { git = "https://github.com/gecube/glkit-rs", tag = "v0.2.0" }
```

Only some modules:

```toml
glkit = { git = "https://github.com/gecube/glkit-rs", tag = "v0.2.0", default-features = false, features = ["cigit", "mdnote"] }
```

The async client, the webhook receiver and the fake GitLab for tests:

```toml
[dependencies]
glkit = { git = "https://github.com/gecube/glkit-rs", tag = "v0.2.0", features = ["async", "webhook"] }

[dev-dependencies]
glkit = { git = "https://github.com/gecube/glkit-rs", tag = "v0.2.0", features = ["gitlabtest"] }
```

Rust 1.88 or newer.

## Quick start

A linter job in a merge request pipeline:

```rust
use glkit::mrci::{self, Client, Regex};

const LABELS: [&str; 3] = ["my-lint::passed", "my-lint::blocked", "my-lint::error"];

fn report(passed: bool, label: &str, body: &str) {
    // Every note the tool writes ends with this marker. The key is a hash
    // of what the note says: same key, same verdict.
    let key = mrci::marker_key(&Regex::new(r"<!-- my-lint key=([0-9a-f]{16}) -->$").unwrap());
    let c = match Client::from_env("my-lint", "MY_LINT_APPROVER_TOKEN") {
        Ok(c) => c,
        // Not a merge request pipeline, or no token.
        Err(e) => return eprintln!("my-lint: MR not updated: {e}"),
    };
    // Approve the commit the author pushed, or withdraw the approval.
    if let Err(e) = c.set_approval(passed, &mrci::head()) {
        eprintln!("my-lint: approval: {e}");
    }
    // The label is set even when the note fails: it is what MR lists filter by.
    let note = c.keep_note(body, key);
    let labelled = c.set_label(label, &LABELS);
    for e in [note.err(), labelled.err()].into_iter().flatten() {
        eprintln!("my-lint: MR note: {e}");
    }
}
```

```yaml
# .gitlab-ci.yml
my-lint:
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
  script:
    - my-lint ci
```

`MY_LINT_APPROVER_TOKEN` is a masked CI/CD variable with the token of the
bot user (`api` scope). The bot must be allowed to approve the MR and to
comment on it. Its approval counts wherever an approval rule or a CODEOWNERS
section names the bot; files outside them still need their own owners.

## How `mrci` behaves

### The merge request

`Client::from_env(prog, token_var)` takes the MR from GitLab's predefined
variables `CI_API_V4_URL`, `CI_PROJECT_ID` and `CI_MERGE_REQUEST_IID`, and the
token from `token_var`. Outside a merge request pipeline, or without the
token, it returns an error saying which is missing, and the tool can carry on
without writing to the MR. `prog` prefixes the lines the client writes to
stderr.

`head()` is the commit the author pushed: `CI_MERGE_REQUEST_SOURCE_BRANCH_SHA`
in a merged results pipeline, where the checkout is GitLab's merge commit,
otherwise `CI_COMMIT_SHA`.

### One note per tool

`keep_note(body, key)` keeps a single note of the tool on the MR. `key` tells
the tool's notes apart and says what a note means; only notes written by the
token's user count, so pasting the marker into a comment does nothing.

| The latest note of the tool… | `keep_note` |
|---|---|
| does not exist | posts the note |
| has the same key and the same text | does nothing |
| has the same key, different text | edits it in place, quietly: nobody is notified |
| has another key | posts a new note at the bottom, so people are notified and see it where they look, then deletes the older ones |

The older notes are deleted only after the new one is posted: a failed post
leaves the previous verdict on the MR. `own_notes`, `create_note`,
`update_note` and `delete_notes` are there for anything else, such as
removing the note when the tool has nothing to say.

### One label of a scope

`set_label(want, set)` leaves the MR with `want` and none of the other labels
of `set`; `want == ""` removes them all. Scoped labels (`my-lint::passed`)
are exclusive where GitLab enforces it; the explicit removal covers the
editions where it does not. Nothing is written when the labels are already
right.

### The approval

`set_approval(want, sha)` gives the bot's approval for `sha` or withdraws it,
and says whether the bot's approval stands afterwards.
`set_approval_outcome` says what it did:

| Result | Meaning |
|---|---|
| `Ok(Outcome::Given)` | approved for `sha` |
| `Ok(Outcome::Already)` | an earlier attempt of the same request approved it and its answer was lost |
| `Ok(Outcome::Removed)` | the approval was withdrawn |
| `Ok(Outcome::Nothing)` | there was no approval to withdraw |
| `Ok(Outcome::Stale { stands })` | the merge request's head is no longer `sha`: nothing was changed |
| `Err(ApprovalFailed)` | see its `error`; `stands` says where it was left |

GitLab refuses an approval for a commit that is no longer the head, so a push
during the job cannot ride on it. An approval the bot already holds is
withdrawn and given again rather than trusted: with "remove all approvals
when commits are added" GitLab drops the previous head's approvals in a
background job some seconds after the push
([gitlab-org/gitlab#373846](https://gitlab.com/gitlab-org/gitlab/-/issues/373846)),
so a fast job can still see an approval that is about to disappear.

Before it writes, `set_approval` reads the merge request's head. A job that
checked an older commit (an older pipeline that finished late, or a job
retried by hand) changes nothing: it would otherwise take back the approval
the newer commit got. `head_moved(sha)` is the same check, for a tool that
wants to leave its note and label alone too. The check and the write are two
requests, so two jobs of one merge request can still cross; a
`resource_group` per merge request runs them one at a time.

### Requests and errors

- A request GitLab did not answer, or answered with 429 or 5xx, is retried
  after 2, 5 and 10 seconds. `Retry-After` wins, up to a minute.
  `Client::retry_delays` changes the pauses for one client; an empty vector
  turns retries off.
- The token goes only into the `PRIVATE-TOKEN` header. Errors carry the
  method, path, status and the start of GitLab's answer, with the token
  replaced by `***`.
- `Error::is_not_found()` tells GitLab's 404, `Error::has_status` any other.
  `Client::all` collects every page of a list. `Client::send` sends any other
  request through the same retries.

### `gitlab` and its retries

`gitlab::Client::new(instance_url, token)` retries a GET after one and two
seconds and never retries a write: a retried note may land twice.
`Client::retry` changes that per client: the pauses, whether writes are
retried too, and whether GitLab's `Retry-After` may replace a pause, up to a
cap. `mrci` uses the transport with writes retried and `Retry-After`
honoured, because it checks afterwards what a lost answer did.

`gitlab::file_token(path)` reads the token on every request: a mounted secret
that appears after the start or is rotated takes effect without a restart.

`unapprove` treats an approval that is gone already (404, some versions 401)
as withdrawn.

## The async client

`gitlab::AsyncClient` (feature `async`) is `gitlab::Client` on tokio: the same
endpoints, retries, `Retry-After`, token scrubbing and errors, awaited. The
endpoints are written once for both clients, so they cannot drift apart.

```rust
use glkit::gitlab::{AsyncClient, file_token};

let c = AsyncClient::new("https://gitlab.com", file_token("/var/run/secrets/gitlab/token"));
let mr = c.merge_request("group/project", 7).await?;
c.create_note("group/project", 7, &format!("checked {}", mr.sha)).await?;
```

Dropping the future stops the request and its retries; `AsyncClient::sleep`
replaces the pause between retries, and an error from it stops them too.
`mrci` stays blocking: it runs in a CI job.

## Receiving webhooks

`webhook::Receiver` (feature `webhook`) checks a webhook request and reads
it. It works with any HTTP server: it takes the headers as an
`http::HeaderMap` (axum, hyper, reqwest and tonic use it) and the body as
bytes.

```rust
use glkit::webhook::{Event, Receiver};

let rx = Receiver::from_file("/var/run/secrets/webhook/token");
// In the handler of POST /webhook:
match rx.receive(&headers, &body) {
    Err(rejected) => (rejected.status(), rejected.to_string()), // 401, 413, 400 or 500
    Ok(hook) => {
        if let Ok(Event::MergeRequest(mr)) = hook.event() {
            if mr.has_new_commits() {
                // queue the check of mr.project.id, mr.object_attributes.iid
            }
        }
        (204, String::new())
    }
}
```

- The `X-Gitlab-Token` is compared in constant time: how long it takes says
  nothing of how much of a token is right, nor whether its length is.
- `Receiver::with_secrets` takes several tokens, to rotate one without
  dropping hooks; `Receiver::from_file` reads them, one a line, on every
  request, as from a mounted secret.
- A receiver without a secret refuses every request (500): a webhook without
  a secret is anybody's.
- The token is checked first; then the size (GitLab sends up to 25 MiB),
  `X-Gitlab-Event`, and the body, a JSON object.
- `Hook` carries the delivery headers, `Idempotency-Key` among them, for
  telling a retried delivery from a new one, and the payload. `Hook::event`
  reads merge request, note, pipeline and push events; any other kind is
  `Event::Other`, with the payload all there.

GitLab waits 10 seconds for the answer and disables a webhook that keeps
failing: answer quickly, do the work afterwards, and answer the events the
tool does not want with 2xx too.

## A fake GitLab for tests

`gitlabtest::GitLab` (feature `gitlabtest`) serves, from memory on a local
port, the endpoints `gitlab` and `mrci` call. A test sets up users, projects
and merge requests, runs the tool against the fake, and reads back what the
tool left: notes, labels, approvals, statuses, the requests themselves.

```rust
use glkit::gitlabtest::{Fault, GitLab, NewMergeRequest};

let gl = GitLab::start();
let bot = gl.add_user("lint-bot");
gl.add_user("alice");
gl.add_project("group/app");
let iid = gl.add_merge_request("group/app", NewMergeRequest { author: "alice".into(), ..Default::default() });

// The tool under test, as in a merge request pipeline of that MR.
let env = gl.ci_env("group/app", iid);
let mut c = glkit::mrci::Client::from_env_with("my-lint", "TOKEN", |k| match k {
    "TOKEN" => Some(bot.token.clone()),
    _ => env.get(k).cloned(),
})?;
c.sleep = Some(std::sync::Arc::new(|_| {})); // retry without the pauses
// GitLab approves, the answer is lost on the way.
gl.fault(Fault::new("POST", "/approve").lose_answer());
c.set_approval(true, &env["CI_COMMIT_SHA"])?;
assert_eq!(gl.approved_by("group/app", iid), ["lint-bot"]);
```

It answers as GitLab does where tools trip:

| | The fake |
|---|---|
| approval for a sha that is not the head (an empty one included) | 409 |
| a second approval by the same user | 401 |
| withdrawing an approval that is not there | 404 |
| editing or deleting another user's note | 403 |
| a scoped label | replaces its siblings; `set_scoped_labels(false)` for editions that do not |
| lists | pages with `X-Next-Page`; `set_max_per_page` makes them small |
| a commit status `running` → `running` | 400 `Cannot transition status via :run from :running`; a finished status is followed by a new one |
| a push | moves the head; approvals go at once, or with `push_reset_later` when `reset_approvals` is called, as GitLab's delayed reset ([#373846](https://gitlab.com/gitlab-org/gitlab/-/issues/373846)) |
| `detailed_merge_status` | worked out: `not_open`, `draft_status`, `conflict`, `not_approved` (from the approval rules), `discussions_not_resolved`, `mergeable`; a test may set its own |

`Fault` fails requests by method and path suffix: a status other than 502,
several times in a row, with `Retry-After`, slowly, or after doing them
(`lose_answer`). `GitLab::handle` answers anything else, before the fake
does.

## Next to the Go glkit

The behaviour is the same; where Go says it with a zero value or a context,
Rust says it its own way:

- Requests block, and there is no context. The agent's timeout bounds a
  request; `gitlab::Client::sleep` may return an error to stop the retries,
  and that error is what the request returns. On an async runtime use
  `gitlab::AsyncClient`.
- What Go returns as `""` is an `Option`: `Rules::waiting_for`,
  `not_actionable`, `blob_url`, `head_sha`, `base`.
- `set_approval` returns `Result<bool, ApprovalFailed>`; the failure carries
  `stands`, as Go returns both.
- `base_worktree` returns a `Worktree` that removes itself when dropped.
- Everything that reads CI variables has a `_with` twin that takes them from a
  function, for tests: `std::env::set_var` is unsafe since Rust 2024.
- `MergeRequest::updated_at` is the string GitLab sent.

## Versioning

[Semantic versioning](https://semver.org). While the major version is 0, a
minor release may change the API; the changes are listed in the release
notes.

## License

[Apache License 2.0](LICENSE).
