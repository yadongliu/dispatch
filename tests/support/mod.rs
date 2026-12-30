//! Loopback servers for tests. All credentials and certificates are generated test data.
#![allow(dead_code)]

pub mod imap;

use dispatch::net::Trust;
use dispatch::operation::{CancellationToken, Context};
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

struct Identity {
    pem: String,
    config: Arc<ServerConfig>,
}
/// Self-signed and marked as a CA, like the certificate of a typical private mail server.
static IDENTITY: LazyLock<Identity> = LazyLock::new(|| {
    let mut params = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let certificate = params.self_signed(&key).unwrap();
    let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.der().clone()], private)
        .unwrap();
    Identity { pem: certificate.pem(), config: Arc::new(config) }
});
/// Trusts the test servers and nothing else.
pub fn trusted() -> Trust {
    Trust::only(IDENTITY.pem.as_bytes()).unwrap()
}
pub fn ca_pem() -> &'static str {
    &IDENTITY.pem
}

/// One accepted connection. Reads give `None` once the client has gone.
pub struct Conn {
    socket: TcpStream,
    tls: Option<StreamOwned<ServerConnection, TcpStream>>,
    pending: Vec<u8>,
}
impl Conn {
    pub fn upgrade(&mut self) {
        let session = ServerConnection::new(IDENTITY.config.clone()).unwrap();
        self.tls = Some(StreamOwned::new(session, self.socket.try_clone().unwrap()));
        self.pending.clear();
    }
    fn fill(&mut self) -> Option<()> {
        let mut chunk = [0; 16384];
        let read = match &mut self.tls {
            Some(tls) => tls.read(&mut chunk),
            None => self.socket.read(&mut chunk),
        };
        match read {
            Ok(size) if size > 0 => {
                self.pending.extend_from_slice(&chunk[..size]);
                Some(())
            }
            _ => None,
        }
    }
    pub fn line(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.pending.windows(2).position(|pair| pair == b"\r\n") {
                let line = String::from_utf8_lossy(&self.pending[..end]).into_owned();
                self.pending.drain(..end + 2);
                return Some(line);
            }
            self.fill()?;
        }
    }
    pub fn exact(&mut self, size: usize) -> Option<Vec<u8>> {
        while self.pending.len() < size {
            self.fill()?;
        }
        Some(self.pending.drain(..size).collect())
    }
    pub fn send(&mut self, data: impl AsRef<[u8]>) {
        let bytes = data.as_ref();
        // The client may already have left, which is often the point of the test.
        let _ = match &mut self.tls {
            Some(tls) => tls.write_all(bytes).and_then(|()| tls.flush()),
            None => self.socket.write_all(bytes),
        };
    }
    /// Waits without answering until the client leaves.
    pub fn stall(&mut self) {
        while self.fill().is_some() {}
    }
}

pub struct Server {
    pub port: u16,
    pub secure: bool,
    open: Arc<AtomicUsize>,
    accepted: Arc<AtomicUsize>,
}
impl Server {
    /// Handles each connection on its own thread. A handler returns to close the connection.
    pub fn start(secure: bool, handler: impl Fn(&mut Conn) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (open, accepted) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (opened, seen, handler) = (open.clone(), accepted.clone(), Arc::new(handler));
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                opened.fetch_add(1, SeqCst);
                seen.fetch_add(1, SeqCst);
                let (opened, handler) = (opened.clone(), handler.clone());
                // Otherwise Linux can hold back each small answer for 40 ms, and short deadlines expire.
                socket.set_nodelay(true).unwrap();
                std::thread::spawn(move || {
                    let mut conn = Conn { socket, tls: None, pending: vec![] };
                    if secure {
                        conn.upgrade();
                    }
                    handler(&mut conn);
                    let _ = conn.socket.shutdown(Shutdown::Both);
                    opened.fetch_sub(1, SeqCst);
                });
            }
        });
        Self { port, secure, open, accepted }
    }
    pub fn address(&self) -> dispatch::accounts::model::Server {
        dispatch::accounts::model::Server { host: "127.0.0.1".into(), port: self.port, secure: self.secure }
    }
    pub fn open(&self) -> usize {
        self.open.load(SeqCst)
    }
    pub fn accepted(&self) -> usize {
        self.accepted.load(SeqCst)
    }
    pub async fn closed(&self) {
        eventually(|| self.open() == 0).await;
    }
}

/// A list that server threads write and the test reads.
#[derive(Clone, Debug)]
pub struct Log<T = String>(Arc<Mutex<Vec<T>>>);
impl<T> Default for Log<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}
impl<T: Clone> Log<T> {
    pub fn push(&self, value: T) {
        self.0.lock().unwrap().push(value);
    }
    pub fn all(&self) -> Vec<T> {
        self.0.lock().unwrap().clone()
    }
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

pub async fn eventually(condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(5), "condition was not met in time");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub fn within(ms: u64) -> Context {
    Context { cancel: CancellationToken::new(), deadline: Instant::now() + Duration::from_millis(ms) }
}

/// Whether every field of `expected` is in `actual`. Arrays must have the same length.
pub fn contains(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            expected.iter().all(|(key, value)| actual.get(key).is_some_and(|actual| contains(actual, value)))
        }
        (Value::Array(actual), Value::Array(expected)) => {
            actual.len() == expected.len() && actual.iter().zip(expected).all(|(a, b)| contains(a, b))
        }
        _ => actual == expected,
    }
}
#[track_caller]
pub fn assert_contains(actual: &Value, expected: Value) {
    assert!(contains(actual, &expected), "expected {expected:#}\nin {actual:#}");
}
