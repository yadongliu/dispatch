use crate::accounts::model::{RetrievalProfile, Server, SubmissionProfile};
use crate::retrieval::errors::{ErrorCode, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Imap,
    Smtp,
    Gmail,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Imap => "imap",
            Protocol::Smtp => "smtp",
            Protocol::Gmail => "gmail",
        }
    }
}

/// The server that receives a credential. Keychain items list the ones they may be sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
}

/// Gmail grants only ever go to Google's token endpoint.
pub const GMAIL_TOKEN_HOST: &str = "oauth2.googleapis.com";

/// Hostnames ignore case and a trailing dot.
fn normalize_host(host: &str) -> String {
    let mut name = host.to_lowercase();
    if name.ends_with('.') {
        name.pop();
    }
    name
}
/// Gives a handwritten `protocol:host:port` the form of `Destination::encode`. Other text never matches a server.
pub(super) fn normalize_entry(entry: &str) -> String {
    let parts = entry.split_once(':').and_then(|(protocol, rest)| Some((protocol, rest.rsplit_once(':')?)));
    let Some((protocol, (host, port))) = parts else { return entry.to_owned() };
    format!("{protocol}:{}:{port}", normalize_host(host))
}

impl Destination {
    pub fn gmail() -> Self {
        Self { protocol: Protocol::Gmail, host: GMAIL_TOKEN_HOST.into(), port: 443 }
    }
    pub fn imap(server: &Server) -> Self {
        Self::server(Protocol::Imap, server)
    }
    fn server(protocol: Protocol, server: &Server) -> Self {
        Self { protocol, host: server.host.clone(), port: server.port }
    }

    /// The stored form, compared exactly by the helper.
    pub fn encode(&self) -> Result<String> {
        let name = normalize_host(&self.host);
        let valid = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b':' | b'-');
        if !(1..=253).contains(&name.len()) || !name.bytes().all(valid) || self.port == 0 {
            return Err(ErrorCode::InvalidConfig);
        }
        Ok(format!("{}:{name}:{}", self.protocol.name(), self.port))
    }
}
impl From<&RetrievalProfile> for Destination {
    fn from(profile: &RetrievalProfile) -> Self {
        match profile {
            RetrievalProfile::Imap(profile) => Self::imap(&profile.imap),
            RetrievalProfile::Gmail { .. } => Self::gmail(),
        }
    }
}
impl From<&SubmissionProfile> for Destination {
    fn from(profile: &SubmissionProfile) -> Self {
        match profile {
            SubmissionProfile::Smtp { smtp, .. } => Self::server(Protocol::Smtp, smtp),
            SubmissionProfile::Gmail { .. } => Self::gmail(),
        }
    }
}
