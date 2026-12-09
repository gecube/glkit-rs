//! Building blocks for linters and bots that review GitLab merge requests:
//! post a verdict as one note without flooding the merge request, mark it
//! with a label people filter by, approve when the check passes and take the
//! approval back when it does not, and survive GitLab answering 502 in the
//! middle of all that.
//!
//! The Rust port of [glkit](https://github.com/gecube/glkit), module for
//! package, with the same behaviour.
//!
//! | Module | What it does |
//! |---|---|
//! | [`gitlab`] | The REST API v4 client: one transport with the retries the caller picks, a token read from a file on every request, and the endpoints reviewing tools use. |
//! | [`mrci`] | The merge request the CI pipeline runs for: one note kept up to date, one label of a scope, the bot's approval for the checked commit. |
//! | [`approvals`] | The approval rules of a merge request as a gate bot sees them. |
//! | [`cigit`] | The git side of a merge request pipeline: the base commit, a worktree of it, the changed files. |
//! | [`mdnote`] | Markdown table rows and links to a file at a commit, for notes. |
//! | [`webhook`] | Receives GitLab's webhooks: the `X-Gitlab-Token` check in constant time, the events. |
//! | [`gitlabtest`] | A fake GitLab for tests, on a local port: merge requests, notes, labels, approvals, faults. |
//!
//! Each module is a cargo feature of the same name. The first five are on by
//! default; `webhook`, `gitlabtest` and `async` ([`gitlab::AsyncClient`]) are
//! not.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "approvals")]
pub mod approvals;
#[cfg(feature = "cigit")]
pub mod cigit;
#[cfg(feature = "gitlab")]
pub mod gitlab;
#[cfg(feature = "gitlabtest")]
pub mod gitlabtest;
#[cfg(feature = "mdnote")]
pub mod mdnote;
#[cfg(feature = "mrci")]
pub mod mrci;
#[cfg(feature = "webhook")]
pub mod webhook;

#[cfg(any(feature = "gitlab", feature = "mdnote"))]
mod escape;
