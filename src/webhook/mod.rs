//! Receives GitLab's webhooks: checks `X-Gitlab-Token` in constant time and
//! reads the event.
//!
//! The receiver works with any HTTP server: it takes the request's headers
//! as an [`http::HeaderMap`] (axum, hyper, reqwest and tonic use it) and the
//! body as bytes, and says what to answer when it refuses one.
//!
//! ```
//! use glkit::webhook::{Event, Receiver};
//!
//! let rx = Receiver::new("s3cret");
//! # let mut headers = http::HeaderMap::new();
//! # headers.insert("X-Gitlab-Token", "s3cret".parse().unwrap());
//! # headers.insert("X-Gitlab-Event", "Merge Request Hook".parse().unwrap());
//! # let body = br#"{"object_kind": "merge_request", "project": {"id": 42},
//! #   "object_attributes": {"iid": 7, "action": "update", "oldrev": "a1"}}"#;
//! // In the handler of POST /webhook:
//! let (status, text) = match rx.receive(&headers, body) {
//!     Err(rejected) => (rejected.status(), rejected.to_string()),
//!     Ok(hook) => {
//!         if let Ok(Event::MergeRequest(mr)) = hook.event() {
//!             if mr.has_new_commits() {
//!                 // Queue the check of project mr.project.id, MR mr.object_attributes.iid.
//!             }
//!         }
//!         // Answer every event the token is right for with 2xx, and fast.
//!         (204, String::new())
//!     }
//! };
//! # assert_eq!(status, 204, "{text}");
//! ```
//!
//! GitLab waits 10 seconds for the answer, and disables a webhook that keeps
//! failing: answer quickly and do the work after, and answer events the tool
//! does not want with 2xx too. Only a wrong token, or a request that is not
//! GitLab's, is refused.

mod events;

pub use events::*;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use subtle::ConstantTimeEq;

/// The secret tokens the receiver takes: any one of them, so a token can be
/// rotated without dropping hooks: add the new one, change it in GitLab,
/// then remove the old.
#[derive(Clone)]
enum Secrets {
    Given(Arc<[Vec<u8>]>),
    /// Read on every request, one token a line.
    File(PathBuf),
}

/// Checks and reads GitLab's webhook requests.
#[derive(Clone)]
pub struct Receiver {
    secrets: Secrets,
    max_body: usize,
}

impl fmt::Debug for Receiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secrets = match &self.secrets {
            Secrets::Given(s) => format!("{} given", s.len()),
            Secrets::File(p) => format!("from {}", p.display()),
        };
        f.debug_struct("Receiver").field("secrets", &secrets).field("max_body", &self.max_body).finish()
    }
}

/// GitLab sends at most 25 MiB in one webhook request.
pub const MAX_BODY: usize = 25 << 20;

impl Receiver {
    /// A receiver for the webhook's secret token. An empty token is refused
    /// on every request: a webhook without a secret is anybody's.
    pub fn new(secret: impl Into<String>) -> Self {
        Receiver::with_secrets([secret.into()])
    }

    /// A receiver that takes any of `secrets`, for rotating the token. Empty
    /// ones do not count.
    pub fn with_secrets<S: Into<String>>(secrets: impl IntoIterator<Item = S>) -> Self {
        let s: Vec<Vec<u8>> =
            secrets.into_iter().map(|s| s.into().into_bytes()).filter(|s: &Vec<u8>| !s.is_empty()).collect();
        Receiver { secrets: Secrets::Given(s.into()), max_body: MAX_BODY }
    }

    /// A receiver that reads the tokens from a file on every request, one a
    /// line, as from a mounted secret: one that is rotated takes effect
    /// without a restart. Blank lines and surrounding spaces do not count.
    pub fn from_file(path: impl Into<PathBuf>) -> Self {
        Receiver { secrets: Secrets::File(path.into()), max_body: MAX_BODY }
    }

    /// Refuses bodies over `n` bytes; [`MAX_BODY`] by default. The receiver
    /// sees the body once the server has read it: give the server the same
    /// limit.
    pub fn max_body(mut self, n: usize) -> Self {
        self.max_body = n;
        self
    }

    /// The largest body taken.
    pub fn body_limit(&self) -> usize {
        self.max_body
    }

    /// Checks `got`, the `X-Gitlab-Token` of a request, against the secret
    /// tokens. The time it takes does not depend on how much of a token is
    /// right, nor on whether its length is.
    pub fn check_token(&self, got: Option<&[u8]>) -> Result<(), Rejected> {
        let secrets: Arc<[Vec<u8>]> = match &self.secrets {
            Secrets::Given(s) => s.clone(),
            Secrets::File(p) => read_secrets(p)?,
        };
        if secrets.is_empty() {
            return Err(Rejected::NoSecret("no secret token is set".into()));
        }
        let Some(got) = got else { return Err(Rejected::NoToken) };
        // Every secret is compared, the same work whichever matches.
        let mut ok = subtle::Choice::from(0);
        for s in secrets.iter() {
            ok |= equal(got, s);
        }
        if bool::from(ok) { Ok(()) } else { Err(Rejected::BadToken) }
    }

    /// Checks a webhook request and reads it: the token first, then the
    /// size, the event header, and the body, a JSON object.
    pub fn receive(&self, headers: &http::HeaderMap, body: &[u8]) -> Result<Hook, Rejected> {
        self.check_token(headers.get("X-Gitlab-Token").map(|v| v.as_bytes()))?;
        if body.len() > self.max_body {
            return Err(Rejected::TooLarge { size: body.len(), max: self.max_body });
        }
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let event = header("X-Gitlab-Event").filter(|e| !e.is_empty()).ok_or(Rejected::NoEvent)?;
        let payload: serde_json::Value =
            serde_json::from_slice(body).map_err(|e| Rejected::BadPayload(format!("not JSON: {e}")))?;
        let Some(obj) = payload.as_object() else {
            return Err(Rejected::BadPayload("not a JSON object".into()));
        };
        let kind = obj.get("object_kind").or_else(|| obj.get("event_name")).and_then(|k| k.as_str());
        Ok(Hook {
            kind: kind.unwrap_or_default().to_string(),
            event,
            event_uuid: header("X-Gitlab-Event-UUID"),
            webhook_uuid: header("X-Gitlab-Webhook-UUID"),
            idempotency_key: header("Idempotency-Key"),
            instance: header("X-Gitlab-Instance"),
            payload,
        })
    }
}

/// `got == want` in time that depends only on the lengths: a token of
/// another length is compared with the secret itself, the same work, and
/// fails.
fn equal(got: &[u8], want: &[u8]) -> subtle::Choice {
    let same_len = subtle::Choice::from((got.len() == want.len()) as u8);
    let against = if got.len() == want.len() { got } else { want };
    same_len & against.ct_eq(want)
}

fn read_secrets(path: &std::path::Path) -> Result<Arc<[Vec<u8>]>, Rejected> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Rejected::NoSecret(format!("reading the secret tokens: {}: {e}", path.display())))?;
    Ok(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| l.as_bytes().to_vec()).collect())
}

/// A webhook request that passed the token check.
#[derive(Debug, Clone)]
pub struct Hook {
    /// `X-Gitlab-Event`, such as `Merge Request Hook` or `System Hook`.
    pub event: String,
    /// The body's `object_kind` (`event_name` in system hooks without one),
    /// such as `merge_request`; empty when it has neither.
    pub kind: String,
    /// `X-Gitlab-Event-UUID`: one event, the same in the hooks it sets off.
    pub event_uuid: Option<String>,
    /// `X-Gitlab-Webhook-UUID`: the webhook that sent it.
    pub webhook_uuid: Option<String>,
    /// `Idempotency-Key`: the same in every retry of one delivery (GitLab
    /// 17.4 and later): a tool that may get a hook twice skips the repeat.
    pub idempotency_key: Option<String>,
    /// `X-Gitlab-Instance`: the URL of the instance.
    pub instance: Option<String>,
    /// The body.
    pub payload: serde_json::Value,
}

impl Hook {
    /// The event, read from the body by its kind. One of a kind the crate
    /// does not read is [`Event::Other`]; the payload is all there is.
    pub fn event(&self) -> Result<Event, serde_json::Error> {
        let p = &self.payload;
        Ok(match self.kind.as_str() {
            "merge_request" => Event::MergeRequest(Box::new(serde_json::from_value(p.clone())?)),
            "note" => Event::Note(Box::new(serde_json::from_value(p.clone())?)),
            "pipeline" => Event::Pipeline(Box::new(serde_json::from_value(p.clone())?)),
            "push" | "tag_push" => Event::Push(Box::new(serde_json::from_value(p.clone())?)),
            _ => Event::Other,
        })
    }
}

/// A request the receiver refused. [`Rejected::status`] is the answer;
/// the text never quotes the token.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rejected {
    /// No `X-Gitlab-Token`.
    NoToken,
    /// An `X-Gitlab-Token` that is none of the secrets.
    BadToken,
    /// The receiver has no secret token to check against.
    NoSecret(String),
    /// The body is over the limit.
    TooLarge {
        /// The body's size.
        size: usize,
        /// The limit.
        max: usize,
    },
    /// No `X-Gitlab-Event`: not a GitLab webhook.
    NoEvent,
    /// The body is not a JSON object.
    BadPayload(String),
}

impl Rejected {
    /// The HTTP status to answer with: 401 for the token, 413 for the size,
    /// 400 for a request that is not GitLab's, 500 when the receiver has no
    /// secret.
    pub fn status(&self) -> u16 {
        match self {
            Rejected::NoToken | Rejected::BadToken => 401,
            Rejected::NoSecret(_) => 500,
            Rejected::TooLarge { .. } => 413,
            Rejected::NoEvent | Rejected::BadPayload(_) => 400,
        }
    }
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rejected::NoToken => f.write_str("webhook: no X-Gitlab-Token"),
            Rejected::BadToken => f.write_str("webhook: wrong X-Gitlab-Token"),
            Rejected::NoSecret(s) => write!(f, "webhook: {s}"),
            Rejected::TooLarge { size, max } => write!(f, "webhook: the body is {size} bytes, over {max}"),
            Rejected::NoEvent => f.write_str("webhook: no X-Gitlab-Event"),
            Rejected::BadPayload(s) => write!(f, "webhook: the body is {s}"),
        }
    }
}

impl std::error::Error for Rejected {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_by_bytes_and_length() {
        for (got, want, ok) in [
            ("s3cret", "s3cret", true),
            ("s3cres", "s3cret", false),
            ("s3cre", "s3cret", false),
            ("s3cret!", "s3cret", false),
            ("", "s3cret", false),
        ] {
            assert_eq!(bool::from(equal(got.as_bytes(), want.as_bytes())), ok, "{got:?} vs {want:?}");
        }
    }
}
