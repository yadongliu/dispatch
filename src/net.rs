//! TCP and TLS. Certificates are always verified: a caller can add trust roots but cannot turn this off.

use crate::accounts::model::Server;
use crate::retrieval::errors::{ErrorCode, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{verify_server_name, WebPkiServerVerifier};
use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme,
};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::{client::TlsStream, TlsConnector};

/// webpki refuses a server certificate that is also a CA, which is what most self-signed servers use.
/// Accept one only when it was itself added as a root, after the same name, date, and usage checks.
#[derive(Debug)]
struct Verifier {
    webpki: Arc<WebPkiServerVerifier>,
    added: Vec<CertificateDer<'static>>,
}
fn check_added(certificate: &CertificateDer<'_>, name: &ServerName<'_>, now: UnixTime) -> Result<(), TlsError> {
    verify_server_name(&ParsedCertificate::try_from(certificate)?, name)?;
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate).map_err(|_| CertificateError::BadEncoding)?;
    let now = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
    if now < parsed.validity().not_before.timestamp() {
        return Err(CertificateError::NotValidYet.into());
    }
    if now > parsed.validity().not_after.timestamp() {
        return Err(CertificateError::Expired.into());
    }
    let usage = parsed.extended_key_usage().map_err(|_| CertificateError::BadEncoding)?;
    if usage.is_some_and(|usage| !usage.value.server_auth && !usage.value.any) {
        return Err(CertificateError::InvalidPurpose.into());
    }
    Ok(())
}
impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        match self.webpki.verify_server_cert(end_entity, intermediates, name, ocsp, now) {
            Err(_) if self.added.iter().any(|root| root == end_entity) => {
                check_added(end_entity, name, now).map(|()| ServerCertVerified::assertion())
            }
            result => result,
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

/// The certificate authorities that a connection accepts.
#[derive(Clone)]
pub struct Trust(TlsConnector);
static DEFAULT: LazyLock<Trust> = LazyLock::new(|| {
    // The same file that Node reads, so existing setups with a private CA keep working.
    let extra = std::env::var_os("NODE_EXTRA_CA_CERTS").and_then(|path| std::fs::read(path).ok()).unwrap_or_default();
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    Trust::build(roots, &extra).expect("built-in trust roots")
});
impl Default for Trust {
    fn default() -> Self {
        DEFAULT.clone()
    }
}
impl Trust {
    /// Replaces the default roots with the certificates in a PEM file.
    pub fn only(pem: &[u8]) -> Result<Self> {
        Self::build(RootCertStore::empty(), pem)
    }
    fn build(mut roots: RootCertStore, pem: &[u8]) -> Result<Self> {
        let added: Vec<_> = CertificateDer::pem_slice_iter(pem).filter_map(std::result::Result::ok).collect();
        roots.add_parsable_certificates(added.iter().cloned());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|_| ErrorCode::InvalidConfig)?;
        // TLS 1.2 and 1.3 only.
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| ErrorCode::InternalError)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Verifier { webpki, added }))
            .with_no_client_auth();
        Ok(Self(TlsConnector::from(Arc::new(config))))
    }
}

pub fn network_error(error: io::Error) -> ErrorCode {
    if error.kind() == io::ErrorKind::TimedOut {
        ErrorCode::Timeout
    } else {
        ErrorCode::NetworkError
    }
}

/// One owned connection. Dropping it closes the socket at once.
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}
impl Stream {
    pub async fn connect(server: &Server, trust: &Trust) -> Result<Self> {
        let socket = dial(&server.host, server.port).await.map_err(network_error)?;
        let _ = socket.set_nodelay(true);
        let plain = Stream::Plain(socket);
        if server.secure {
            plain.secure(&server.host, trust).await
        } else {
            Ok(plain)
        }
    }
    /// Starts TLS on a connection that is still in plaintext.
    pub async fn secure(self, host: &str, trust: &Trust) -> Result<Self> {
        let Stream::Plain(socket) = self else { return Err(ErrorCode::InternalError) };
        let name = host.strip_suffix('.').unwrap_or(host).to_owned();
        let name = ServerName::try_from(name).map_err(|_| ErrorCode::NetworkError)?;
        Ok(Stream::Tls(Box::new(trust.0.connect(name, socket).await.map_err(network_error)?)))
    }
    pub fn is_secure(&self) -> bool {
        matches!(self, Stream::Tls(_))
    }
    pub async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.write_all(bytes).await.map_err(network_error)?;
        self.flush().await.map_err(network_error)
    }
    /// Appends whatever has arrived and returns its size. A closed connection is an error.
    pub async fn receive(&mut self, buffer: &mut Vec<u8>) -> Result<usize> {
        match self.read_buf(buffer).await.map_err(network_error)? {
            0 => Err(ErrorCode::NetworkError),
            size => Ok(size),
        }
    }
}

/// Moves on quickly from an address that does not answer, such as IPv6 on a network without it.
async fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return TcpStream::connect(SocketAddr::new(address, port)).await;
    }
    let mut addresses = tokio::net::lookup_host((host, port)).await?.peekable();
    let mut failure = io::Error::from(io::ErrorKind::NotFound);
    while let Some(address) = addresses.next() {
        let attempt = TcpStream::connect(address);
        let result = if addresses.peek().is_none() {
            attempt.await
        } else {
            let limit = tokio::time::timeout(Duration::from_millis(500), attempt).await;
            limit.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        };
        match result {
            Ok(socket) => return Ok(socket),
            Err(error) => failure = error,
        }
    }
    Err(failure)
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(socket) => Pin::new(socket).poll_read(cx, buf),
            Stream::Tls(socket) => Pin::new(socket).poll_read(cx, buf),
        }
    }
}
impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Stream::Plain(socket) => Pin::new(socket).poll_write(cx, buf),
            Stream::Tls(socket) => Pin::new(socket).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(socket) => Pin::new(socket).poll_flush(cx),
            Stream::Tls(socket) => Pin::new(socket).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(socket) => Pin::new(socket).poll_shutdown(cx),
            Stream::Tls(socket) => Pin::new(socket).poll_shutdown(cx),
        }
    }
}
