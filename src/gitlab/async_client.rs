//! [`AsyncClient`]: [`Client`](super::Client) on tokio.

use super::{
    Answer, Error, Failed, Logf, MAX_ANSWER, Retry, Scrub, Token, encode_body, next_page, page_query, request_url,
};
use serde::de::DeserializeOwned;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// Waits before a retry. An error stops the retries and is what the request
/// returns. Dropping the request's future stops it too.
pub type AsyncSleep = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send>> + Send + Sync>;

/// Calls the REST API of one GitLab instance from async code: the endpoints,
/// retries and errors of [`Client`](super::Client), awaited. Runs on tokio,
/// as [reqwest](https://crates.io/crates/reqwest) does.
///
/// ```no_run
/// # async fn f() -> Result<(), glkit::gitlab::Error> {
/// use glkit::gitlab::{AsyncClient, file_token};
///
/// let c = AsyncClient::new("https://gitlab.com", file_token("/var/run/secrets/gitlab/token"));
/// let mr = c.merge_request("group/project", 7).await?;
/// c.create_note("group/project", 7, &format!("checked {}", mr.sha)).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct AsyncClient {
    /// The root of the REST API, such as `https://gitlab.com/api/v4`.
    pub api: String,
    /// The token of every request. It is got on the calling task: a
    /// [`file_token`](super::file_token) reads a small file there.
    pub token: Token,
    /// The HTTP client; [`http_client`] makes the one the constructors use.
    pub http: reqwest::Client,
    /// Which requests are tried again.
    pub retry: Retry,
    /// If set, gets one line before each retry.
    pub logf: Option<Logf>,
    /// Waits before a retry; `None` is `tokio::time::sleep`.
    pub sleep: Option<AsyncSleep>,
}

impl fmt::Debug for AsyncClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsyncClient").field("api", &self.api).field("retry", &self.retry).finish_non_exhaustive()
    }
}

/// An HTTP client whose requests time out after `timeout`, connecting and
/// reading the answer included.
///
/// # Panics
///
/// When the TLS backend cannot be set up, as `reqwest::Client::new` does.
pub fn http_client(timeout: Option<Duration>) -> reqwest::Client {
    let mut b = reqwest::Client::builder();
    if let Some(t) = timeout {
        b = b.timeout(t);
    }
    b.build().expect("glkit: setting up the HTTP client")
}

impl AsyncClient {
    /// A client for the GitLab instance at `instance_url`, such as
    /// `https://gitlab.com`, with [`Retry::default`] and a 30-second timeout.
    pub fn new(instance_url: &str, token: Token) -> Self {
        let mut c = AsyncClient::with_api(format!("{}/api/v4", instance_url.trim_end_matches('/')), token);
        c.retry = Retry::default();
        c
    }

    /// A client for the REST API at `api`, such as `https://gitlab.com/api/v4`,
    /// with no retries and a 30-second timeout.
    pub fn with_api(api: impl Into<String>, token: Token) -> Self {
        AsyncClient {
            api: api.into(),
            token,
            http: http_client(Some(Duration::from_secs(30))),
            retry: Retry::NONE,
            logf: None,
            sleep: None,
        }
    }

    /// Sends one request with `body` as JSON and returns GitLab's answer.
    /// `path` is relative to [`AsyncClient::api`] and may carry a query;
    /// `query` is added to it. Requests are retried as
    /// [`AsyncClient::retry`] says.
    pub async fn send(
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
            let Failed { mut error, retry_after } = match self.try_once(method, path, &url, data.as_deref()).await {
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
                Some(sleep) => sleep(delay).await?,
                None => tokio::time::sleep(delay).await,
            }
            attempt += 1;
        }
    }

    /// Sends one request and decodes GitLab's JSON answer.
    pub async fn call<T: DeserializeOwned + Default>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<T, Error> {
        self.send(method, path, query, body).await?.json()
    }

    /// Collects every page of a list, following `X-Next-Page`. `path` may
    /// carry a query of its own; `query` is added to it.
    pub async fn list<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<T>, Error> {
        let mut all = Vec::new();
        let mut page: u64 = 1;
        loop {
            let p = page.to_string();
            let answer = self.send("GET", path, &page_query(query, &p), None).await?;
            all.extend(answer.json::<Vec<T>>()?);
            match next_page(&answer, path)? {
                Some(n) => page = n,
                None => return Ok(all),
            }
        }
    }

    /// One attempt of [`AsyncClient::send`].
    async fn try_once(&self, method: &str, path: &str, url: &str, data: Option<&[u8]>) -> Result<Answer, Failed> {
        let token = self.token.get()?;
        let scrub = Scrub { method, path, token: &token };
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| scrub.request_error(e))?;
        let mut req = self.http.request(m, url).header("PRIVATE-TOKEN", &token).header("Accept", "application/json");
        if let Some(d) = data {
            req = req.header("Content-Type", "application/json").body(d.to_vec());
        }
        let req = req.build().map_err(|e| scrub.request_error(chain(&e)))?;
        let mut resp = match self.http.execute(req).await {
            Ok(resp) => resp,
            Err(e) if e.is_builder() => return Err(scrub.request_error(chain(&e)).into()),
            Err(e) => return Err(scrub.api_error(0, &network_detail(&e)).into()),
        };
        let status = resp.status().as_u16();
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
            .collect();
        let mut raw = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(c)) if (raw.len() + c.len()) as u64 > MAX_ANSWER => return Err(scrub.too_large().into()),
                Ok(Some(c)) => raw.extend_from_slice(&c),
                Ok(None) => break,
                Err(e) => {
                    let retry_after = headers.iter().find(|(k, _)| k == "retry-after").map(|(_, v)| v.clone());
                    return Err(Failed { error: scrub.api_error(0, &network_detail(&e)), retry_after });
                }
            }
        }
        scrub.answer(status, headers, raw)
    }
}

/// An error and its causes, one after another: reqwest's own text only
/// says which request failed.
fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(c) = src {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        src = c.source();
    }
    s
}

/// The text of a network error; a timeout says so first.
fn network_detail(e: &reqwest::Error) -> String {
    let s = chain(e);
    if e.is_timeout() { format!("timed out: {s}") } else { s }
}
