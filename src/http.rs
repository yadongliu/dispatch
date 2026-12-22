//! A small HTTPS client: no redirects, no proxies, no decompression, and a byte budget on every response.

use crate::accounts::model::Server;
use crate::net::{Stream, Trust};
use crate::retrieval::errors::{ErrorCode, Result};
use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::{handshake, SendRequest};
use hyper::{Method, Uri};
use hyper_util::rt::TokioIo;
use std::cell::{Cell, RefCell};
use std::fmt::Write;
use tokio::task::JoinHandle;

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    /// A request with a body is a POST; any other is a GET.
    pub body: Option<String>,
}
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Response bytes that one operation may still read, shared by its concurrent requests.
pub struct Budget(Cell<usize>);
impl Budget {
    pub fn new(bytes: usize) -> Self {
        Self(Cell::new(bytes))
    }
    pub fn consume(&self, bytes: usize) -> Result<()> {
        self.0.set(self.0.get().checked_sub(bytes).ok_or(ErrorCode::BudgetExceeded)?);
        Ok(())
    }
}

#[async_trait(?Send)]
pub trait Http {
    /// Fails for transport problems only; the caller interprets every status.
    async fn send(&self, request: Request, budget: &Budget) -> Result<Response>;
}

struct Connection {
    authority: String,
    sender: SendRequest<Full<Bytes>>,
    driver: JoinHandle<()>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// Keeps finished connections for the next request to the same server.
#[derive(Default)]
pub struct HttpsClient {
    trust: Trust,
    idle: RefCell<Vec<Connection>>,
}
impl HttpsClient {
    pub fn new(trust: Trust) -> Self {
        Self { trust, idle: RefCell::default() }
    }
    async fn connection(&self, uri: &Uri) -> Result<Connection> {
        let authority = uri.authority().ok_or(ErrorCode::InternalError)?.to_string();
        loop {
            let reusable = {
                let mut idle = self.idle.borrow_mut();
                idle.iter()
                    .position(|connection| connection.authority == authority)
                    .map(|index| idle.swap_remove(index))
            };
            let Some(mut connection) = reusable else { break };
            if connection.sender.ready().await.is_ok() {
                return Ok(connection);
            }
        }
        let host = uri.host().unwrap_or_default().to_owned();
        let server = Server { host, port: uri.port_u16().unwrap_or(443), secure: true };
        let stream = Stream::connect(&server, &self.trust).await?;
        let (sender, driver) = handshake(TokioIo::new(stream)).await.map_err(|_| ErrorCode::NetworkError)?;
        let driver = tokio::spawn(async move {
            let _ = driver.await;
        });
        Ok(Connection { authority, sender, driver })
    }
}
#[async_trait(?Send)]
impl Http for HttpsClient {
    async fn send(&self, request: Request, budget: &Budget) -> Result<Response> {
        let failed = |_| ErrorCode::NetworkError;
        let uri: Uri = request.url.parse().map_err(|_| ErrorCode::InternalError)?;
        if uri.scheme_str() != Some("https") {
            return Err(ErrorCode::InternalError);
        }
        let mut connection = self.connection(&uri).await?;
        let mut builder = hyper::Request::builder()
            .method(if request.body.is_some() { Method::POST } else { Method::GET })
            .uri(uri.path_and_query().map_or("/", |path| path.as_str()))
            .header("host", &connection.authority)
            .header("accept", "*/*");
        for (name, value) in request.headers {
            builder = builder.header(name, value);
        }
        let body = Full::new(Bytes::from(request.body.unwrap_or_default()));
        let message = builder.body(body).map_err(|_| ErrorCode::NetworkError)?;
        let mut response = connection.sender.send_request(message).await.map_err(failed)?;
        let status = response.status().as_u16();
        let mut body = vec![];
        while let Some(frame) = response.frame().await {
            if let Ok(chunk) = frame.map_err(failed)?.into_data() {
                budget.consume(chunk.len())?;
                body.extend_from_slice(&chunk);
            }
        }
        self.idle.borrow_mut().push(connection);
        Ok(Response { status, body })
    }
}

fn escape(value: &str, keep: &[u8], plus: bool) -> String {
    value.bytes().fold(String::new(), |mut out, byte| {
        match byte {
            b' ' if plus => out.push('+'),
            _ if byte.is_ascii_alphanumeric() || keep.contains(&byte) => out.push(byte.into()),
            _ => write!(out, "%{byte:02X}").expect("strings accept writes"),
        }
        out
    })
}
/// Same as JavaScript's `encodeURIComponent`.
pub fn encode_component(value: &str) -> String {
    escape(value, b"-_.!~*'()", false)
}
/// Same as JavaScript's `URLSearchParams`, for query strings and form bodies.
pub fn encode_form<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let encode = |value| escape(value, b"-_.*", true);
    pairs.into_iter().map(|(key, value)| format!("{}={}", encode(key), encode(value))).collect::<Vec<_>>().join("&")
}
