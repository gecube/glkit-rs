//! A small client of GitLab's REST API v4 for linters and bots that work on
//! merge requests: the transport, with retries the caller chooses, and the
//! endpoints such tools use.
//!
//! The token goes only into the `PRIVATE-TOKEN` header and is replaced by
//! `***` in every error. A project is named by its numeric id or its full
//! path, as the API takes both.
//!
//! [`Client`]'s requests block. [`AsyncClient`] (feature `async`) is the same
//! client on tokio: the same endpoints, retries and errors, awaited.

#[cfg(feature = "async")]
mod async_client;
mod endpoints;
// The fields are GitLab's, named as the API names them.
#[allow(missing_docs)]
mod types;

#[cfg(feature = "async")]
pub use async_client::{AsyncClient, AsyncSleep, http_client};
pub use endpoints::merge_request_path;
pub use types::*;

use serde::de::DeserializeOwned;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The access token for the next request.
#[derive(Clone)]
pub struct Token(Arc<dyn Fn() -> Result<String, Error> + Send + Sync>);

impl Token {
    /// A token that `f` gives anew for every request.
    pub fn from_fn(f: impl Fn() -> Result<String, Error> + Send + Sync + 'static) -> Self {
        Token(Arc::new(f))
    }

    /// The token for the next request.
    pub fn get(&self) -> Result<String, Error> {
        (self.0)()
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

/// A token given once.
pub fn static_token(t: impl Into<String>) -> Token {
    let t = t.into();
    Token::from_fn(move || Ok(t.clone()))
}

/// Reads the token from a file on every request: a mounted secret that
/// appears after the start or is rotated takes effect without a restart.
pub fn file_token(path: impl Into<PathBuf>) -> Token {
    let path = path.into();
    Token::from_fn(move || {
        let b = std::fs::read_to_string(&path)
            .map_err(|e| Error::Token(format!("reading the token: {}: {e}", path.display())))?;
        let t = b.trim();
        if t.is_empty() {
            return Err(Error::Token(format!("reading the token: {} is empty", path.display())));
        }
        Ok(t.to_string())
    })
}

/// Which requests are tried again, and when. A request is tried again when
/// GitLab did not answer, or answered with 429 or 5xx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    /// The pauses before each retry; none means no retries.
    pub delays: Vec<Duration>,
    /// Retries POST, PUT and DELETE as well as GET. A retried write may land
    /// twice when GitLab wrote it and the answer was lost: callers that
    /// cannot take that check afterwards.
    pub writes: bool,
    /// When not zero, lets GitLab's `Retry-After` (seconds or an HTTP date)
    /// replace the planned pause, up to this long.
    pub max_retry_after: Duration,
}

impl Retry {
    /// No retries at all.
    pub const NONE: Retry = Retry { delays: Vec::new(), writes: false, max_retry_after: Duration::ZERO };

    /// The pause before attempt `attempt + 1` of a request that failed with
    /// `error`, or `None` when it is not tried again. `again` says whether
    /// this kind of request is retried at all. Counts the attempt in
    /// `error`.
    fn next(&self, again: bool, attempt: usize, error: &mut Error, retry_after: Option<&str>) -> Option<Duration> {
        let Error::Api(api) = error else { return None };
        api.attempts = attempt as u32 + 1;
        if !again || !api.retryable() || attempt >= self.delays.len() {
            return None;
        }
        Some(self.delay(self.delays[attempt], retry_after))
    }

    /// The pause before the next attempt: GitLab's `Retry-After` when the
    /// client honours it and GitLab said one, else the planned delay.
    fn delay(&self, planned: Duration, retry_after: Option<&str>) -> Duration {
        let limit = self.max_retry_after;
        let v = retry_after.map(str::trim).unwrap_or("");
        if limit.is_zero() || v.is_empty() {
            return planned;
        }
        let d = if let Ok(n) = v.parse::<u64>() {
            Duration::from_secs(n)
        } else if let Ok(when) = httpdate::parse_http_date(v) {
            when.duration_since(SystemTime::now()).unwrap_or(Duration::ZERO)
        } else {
            planned
        };
        d.min(limit)
    }
}

impl Default for Retry {
    /// Tries a GET three times, after one and two seconds; never a write.
    fn default() -> Self {
        Retry {
            delays: vec![Duration::from_secs(1), Duration::from_secs(2)],
            writes: false,
            max_retry_after: Duration::ZERO,
        }
    }
}

/// Gets one line before each retry.
pub type Logf = Arc<dyn Fn(&str) + Send + Sync>;

/// Waits before a retry. An error stops the retries and is what the request
/// returns: a tool that is shutting down says so here.
pub type Sleep = Arc<dyn Fn(Duration) -> Result<(), Error> + Send + Sync>;

/// Calls the REST API of one GitLab instance.
#[derive(Clone)]
pub struct Client {
    /// The root of the REST API, such as `https://gitlab.com/api/v4`
    /// (`CI_API_V4_URL` in a pipeline).
    pub api: String,
    /// The token of every request.
    pub token: Token,
    /// The HTTP agent; [`agent`] makes the one the constructors use.
    pub agent: ureq::Agent,
    /// Which requests are tried again.
    pub retry: Retry,
    /// If set, gets one line before each retry.
    pub logf: Option<Logf>,
    /// Waits before a retry; `None` sleeps the thread.
    pub sleep: Option<Sleep>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("api", &self.api).field("retry", &self.retry).finish_non_exhaustive()
    }
}

/// An HTTP agent whose requests time out after `timeout`, connecting and
/// reading the answer included.
pub fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(timeout).build().into()
}

impl Client {
    /// A client for the GitLab instance at `instance_url`, such as
    /// `https://gitlab.com`, with [`Retry::default`] and a 30-second timeout.
    pub fn new(instance_url: &str, token: Token) -> Self {
        let mut c = Client::with_api(format!("{}/api/v4", instance_url.trim_end_matches('/')), token);
        c.retry = Retry::default();
        c
    }

    /// A client for the REST API at `api`, such as `https://gitlab.com/api/v4`,
    /// with no retries and a 30-second timeout.
    pub fn with_api(api: impl Into<String>, token: Token) -> Self {
        Client {
            api: api.into(),
            token,
            agent: agent(Some(Duration::from_secs(30))),
            retry: Retry::NONE,
            logf: None,
            sleep: None,
        }
    }
}

/// A request that failed: the status GitLab answered, or, with status 0, no
/// answer at all. The token is scrubbed from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// The HTTP method.
    pub method: String,
    /// The path, relative to the API root.
    pub path: String,
    /// GitLab's answer, or 0 when there was none.
    pub status: u16,
    /// The start of GitLab's answer, or what went wrong on the way.
    pub detail: String,
    /// How many times the request was sent.
    pub attempts: u32,
}

impl ApiError {
    /// No answer, 429 or 5xx may go differently next time.
    fn retryable(&self) -> bool {
        self.status == 0 || self.status == 429 || self.status / 100 == 5
    }

    /// The request ran out of time.
    pub fn timed_out(&self) -> bool {
        self.status == 0 && self.detail.starts_with("timed out: ")
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.status > 0 {
            write!(f, "{} {}: HTTP {}: {}", self.method, self.path, self.status, self.detail)?;
        } else {
            write!(f, "{} {}: {}", self.method, self.path, self.detail)?;
        }
        if self.attempts > 1 {
            write!(f, " (after {} attempts)", self.attempts)?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

/// What went wrong with a request, or with what the client made of it.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// GitLab answered with a failure, or did not answer.
    Api(ApiError),
    /// The token could not be had.
    Token(String),
    /// The request could not be built, as from a bad URL.
    Request(String),
    /// GitLab's answer is not the JSON expected.
    Decode {
        /// The HTTP method.
        method: String,
        /// The path, relative to the API root.
        path: String,
        /// What the decoder said.
        source: serde_json::Error,
    },
    /// An error and what was being done besides.
    Context {
        /// The error.
        error: Box<Error>,
        /// What else was going on, said after it in parentheses.
        context: String,
    },
    /// Anything else: a missing CI variable, no commit to approve.
    Other(String),
}

impl Error {
    /// The failed request, if that is what this is.
    pub fn api(&self) -> Option<&ApiError> {
        match self {
            Error::Api(e) => Some(e),
            Error::Context { error, .. } => error.api(),
            _ => None,
        }
    }

    /// Says whether this is GitLab's answer with one of the statuses.
    pub fn has_status(&self, statuses: &[u16]) -> bool {
        self.api().is_some_and(|e| e.status != 0 && statuses.contains(&e.status))
    }

    /// Says whether this is GitLab's 404.
    pub fn is_not_found(&self) -> bool {
        self.has_status(&[404])
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(e) => e.fmt(f),
            Error::Token(s) | Error::Request(s) | Error::Other(s) => f.write_str(s),
            Error::Decode { method, path, source } => write!(f, "{method} {path}: decoding the answer: {source}"),
            Error::Context { error, context } => write!(f, "{error} ({context})"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Decode { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<ApiError> for Error {
    fn from(e: ApiError) -> Self {
        Error::Api(e)
    }
}

/// GitLab's answer to a request that went through.
#[derive(Debug, Clone)]
pub struct Answer {
    /// The HTTP status, 2xx.
    pub status: u16,
    /// The headers, names in lower case.
    pub headers: Vec<(String, String)>,
    /// The body as it came.
    pub body: Vec<u8>,
    method: String,
    path: String,
}

impl Answer {
    /// The value of a header, by name in any case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Decodes the JSON body. An empty body, as to a DELETE, is the type's
    /// default.
    pub fn json<T: DeserializeOwned + Default>(&self) -> Result<T, Error> {
        if self.body.is_empty() {
            return Ok(T::default());
        }
        serde_json::from_slice(&self.body).map_err(|source| Error::Decode {
            method: self.method.clone(),
            path: self.path.clone(),
            source,
        })
    }
}

/// Caps what is read of one answer.
const MAX_ANSWER: u64 = 32 << 20;

/// One attempt that failed, with the `Retry-After` GitLab sent along.
struct Failed {
    error: Error,
    retry_after: Option<String>,
}

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        Failed { error, retry_after: None }
    }
}

/// The body of a request, as JSON.
fn encode_body(method: &str, path: &str, body: Option<&serde_json::Value>) -> Result<Option<Vec<u8>>, Error> {
    body.map(|b| serde_json::to_vec(b).map_err(|e| Error::Request(format!("{method} {path}: {e}")))).transpose()
}

/// The URL of `path` under `api`, with `query` added to the query `path`
/// may carry.
fn request_url(api: &str, path: &str, query: &[(&str, &str)]) -> String {
    let mut url = format!("{api}{path}");
    if !query.is_empty() {
        url.push(if path.contains('?') { '&' } else { '?' });
        url.push_str(&form_urlencoded::Serializer::new(String::new()).extend_pairs(query).finish());
    }
    url
}

/// Takes the token out of what a request says.
struct Scrub<'a> {
    method: &'a str,
    path: &'a str,
    token: &'a str,
}

impl Scrub<'_> {
    fn text(&self, s: &str) -> String {
        if self.token.is_empty() { s.to_string() } else { s.replace(self.token, "***") }
    }

    /// GitLab's failure, or with status 0 no answer.
    fn api_error(&self, status: u16, detail: &str) -> Error {
        Error::Api(ApiError {
            method: self.method.to_string(),
            path: self.path.to_string(),
            status,
            detail: cut(&self.text(detail)),
            attempts: 0,
        })
    }

    /// A request that could not be built.
    fn request_error(&self, e: impl fmt::Display) -> Error {
        Error::Request(self.text(&format!("{} {}: {e}", self.method, self.path)))
    }

    fn too_large(&self) -> Error {
        Error::Other(format!("{} {}: the answer is over {} MiB", self.method, self.path, MAX_ANSWER >> 20))
    }

    /// GitLab's answer: an [`Answer`] for 2xx, else the failure.
    fn answer(&self, status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Result<Answer, Failed> {
        if status / 100 != 2 {
            let retry_after = headers.iter().find(|(k, _)| k == "retry-after").map(|(_, v)| v.clone());
            return Err(Failed { error: self.api_error(status, String::from_utf8_lossy(&body).trim()), retry_after });
        }
        Ok(Answer { status, headers, body, method: self.method.to_string(), path: self.path.to_string() })
    }
}

/// The query of page `page` of a list: `query` without its own paging.
fn page_query<'a>(query: &[(&'a str, &'a str)], page: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut q: Vec<(&str, &str)> = query.iter().filter(|(k, _)| *k != "per_page" && *k != "page").copied().collect();
    q.extend([("per_page", "100"), ("page", page)]);
    q
}

/// The page after `answer`, from its `X-Next-Page`; `None` after the last.
fn next_page(answer: &Answer, path: &str) -> Result<Option<u64>, Error> {
    let next = answer.header("X-Next-Page").map(str::trim).unwrap_or("");
    if next.is_empty() {
        return Ok(None);
    }
    next.parse().map(Some).map_err(|e| Error::Other(format!("GET {path}: X-Next-Page {next:?}: {e}")))
}

impl Client {
    /// Sends one request with `body` as JSON and returns GitLab's answer.
    /// `path` is relative to [`Client::api`] and may carry a query; `query`
    /// is added to it. Requests are retried as [`Client::retry`] says.
    pub fn send(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<Answer, Error> {
        let data = encode_body(method, path, body)?;
        let url = request_url(&self.api, path, query);
        let again = method == "GET" || self.retry.writes;
        let mut attempt = 0;
        loop {
            let Failed { mut error, retry_after } = match self.try_once(method, path, &url, data.as_deref()) {
                Ok(answer) => return Ok(answer),
                Err(f) => f,
            };
            let Some(delay) = self.retry.next(again, attempt, &mut error, retry_after.as_deref()) else {
                return Err(error);
            };
            if let Some(logf) = &self.logf {
                logf(&format!("{error}; retrying in {delay:?}"));
            }
            match &self.sleep {
                Some(sleep) => sleep(delay)?,
                None => std::thread::sleep(delay),
            }
            attempt += 1;
        }
    }

    /// Sends one request and decodes GitLab's JSON answer.
    pub fn call<T: DeserializeOwned + Default>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<T, Error> {
        self.send(method, path, query, body)?.json()
    }

    /// One attempt of [`Client::send`]: an [`ApiError`] for a failure that
    /// another attempt might not have.
    fn try_once(&self, method: &str, path: &str, url: &str, data: Option<&[u8]>) -> Result<Answer, Failed> {
        let token = self.token.get()?;
        let scrub = Scrub { method, path, token: &token };
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(url)
            .header("PRIVATE-TOKEN", &token)
            .header("Accept", "application/json");
        let sent = match data {
            Some(d) => req
                .header("Content-Type", "application/json")
                .body(d.to_vec())
                .map(|r| self.agent.run(self.agent.configure_request(r).http_status_as_error(false).build())),
            None => req
                .body(())
                .map(|r| self.agent.run(self.agent.configure_request(r).http_status_as_error(false).build())),
        };
        let mut resp = match sent {
            Err(e) => return Err(scrub.request_error(e).into()),
            Ok(Err(e)) => return Err(scrub.api_error(0, &network_detail(&e)).into()),
            Ok(Ok(resp)) => resp,
        };
        let status = resp.status().as_u16();
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
            .collect();
        let raw = match resp.body_mut().with_config().limit(MAX_ANSWER).read_to_vec() {
            Ok(raw) => raw,
            Err(ureq::Error::BodyExceedsLimit(_)) => return Err(scrub.too_large().into()),
            Err(e) => {
                let retry_after = headers.iter().find(|(k, _)| k == "retry-after").map(|(_, v)| v.clone());
                return Err(Failed { error: scrub.api_error(0, &network_detail(&e)), retry_after });
            }
        };
        scrub.answer(status, headers, raw)
    }

    /// Collects every page of a list, following `X-Next-Page`. `path` may
    /// carry a query of its own; `query` is added to it.
    pub fn list<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<T>, Error> {
        let mut all = Vec::new();
        let mut page: u64 = 1;
        loop {
            let p = page.to_string();
            let answer = self.send("GET", path, &page_query(query, &p), None)?;
            all.extend(answer.json::<Vec<T>>()?);
            match next_page(&answer, path)? {
                Some(n) => page = n,
                None => return Ok(all),
            }
        }
    }
}

/// Shortens an error's detail to 300 characters.
fn cut(s: &str) -> String {
    match s.char_indices().nth(300) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// The text of a network error; a timeout says so first.
fn network_detail(e: &ureq::Error) -> String {
    let timeout = match e {
        ureq::Error::Timeout(_) => true,
        ureq::Error::Io(io) => io.kind() == std::io::ErrorKind::TimedOut,
        _ => false,
    };
    if timeout { format!("timed out: {e}") } else { e.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_counts_characters() {
        assert_eq!(cut(&"é".repeat(1000)), "é".repeat(300));
        assert_eq!(cut("short"), "short");
    }

    #[test]
    fn errors_say_what_failed() {
        let e = Error::Api(ApiError {
            method: "GET".into(),
            path: "/user".into(),
            status: 500,
            detail: "boom".into(),
            attempts: 4,
        });
        assert_eq!(e.to_string(), "GET /user: HTTP 500: boom (after 4 attempts)");
        let e = Error::Context { error: Box::new(e), context: "and more".into() };
        assert!(e.has_status(&[500]) && !e.is_not_found());
        assert_eq!(e.to_string(), "GET /user: HTTP 500: boom (after 4 attempts) (and more)");
        let net = ApiError {
            method: "GET".into(),
            path: "/user".into(),
            status: 0,
            detail: "timed out: x".into(),
            attempts: 1,
        };
        assert_eq!(net.to_string(), "GET /user: timed out: x");
        assert!(net.timed_out() && !Error::Api(net).has_status(&[0]));
    }
}
