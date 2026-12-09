//! A test HTTP server: every request goes to a handler on its own thread.
#![allow(dead_code)]

use std::sync::Arc;
use std::thread::JoinHandle;

/// A request as the server got it.
#[derive(Debug, Clone)]
pub struct Req {
    pub method: String,
    /// The path as sent, escapes kept.
    pub path: String,
    /// The query as sent.
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Req {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The decoded value of a query parameter.
    pub fn query_get(&self, name: &str) -> Option<String> {
        form_urlencoded::parse(self.query.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }

    pub fn route(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// An answer to write.
#[derive(Debug, Clone, Default)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Resp {
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        Resp { status, headers: Vec::new(), body: body.into() }
    }

    pub fn ok(body: impl Into<String>) -> Self {
        Resp::new(200, body)
    }

    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

pub struct Server {
    pub url: String,
    server: Arc<tiny_http::Server>,
    accept: Option<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(h) = self.accept.take() {
            let _ = h.join();
        }
    }
}

pub fn serve(handler: impl Fn(&Req) -> Resp + Send + Sync + 'static) -> Server {
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    let handler = Arc::new(handler);
    let s = server.clone();
    let accept = std::thread::spawn(move || {
        for mut rq in s.incoming_requests() {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let (path, query) = match rq.url().split_once('?') {
                    Some((p, q)) => (p.to_string(), q.to_string()),
                    None => (rq.url().to_string(), String::new()),
                };
                let mut body = Vec::new();
                let _ = rq.as_reader().read_to_end(&mut body);
                let req = Req {
                    method: rq.method().as_str().to_string(),
                    path,
                    query,
                    headers: rq.headers().iter().map(|h| (h.field.to_string(), h.value.to_string())).collect(),
                    body,
                };
                let resp = handler(&req);
                let mut out = tiny_http::Response::from_string(resp.body).with_status_code(resp.status);
                for (k, v) in resp.headers {
                    out.add_header(tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap());
                }
                let _ = rq.respond(out);
            });
        }
    });
    Server { url, server, accept: Some(accept) }
}

/// The address of a server that is gone: nothing listens there.
pub fn dead_url() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    format!("http://{addr}")
}
