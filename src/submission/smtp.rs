//! One SMTP connection. It never reconnects, repeats a command, or continues without TLS.

use crate::accounts::model::Server;
use crate::net::{Stream, Trust};
use crate::retrieval::errors::{ErrorCode, Result};
use crate::secrets::SecretValue;
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use md5::Md5;

const MAX_REPLY_BYTES: usize = 1024 * 1024;

struct Reply {
    code: u16,
    text: String,
}
impl Reply {
    fn positive(&self) -> bool {
        self.text.starts_with('2')
    }
}

/// Why a message was not acknowledged.
#[derive(Debug, PartialEq)]
pub enum SendError {
    /// The server answered with this status, so it did not take the message.
    Refused(u16),
    /// No final answer arrived. The server may have taken the message.
    Lost,
}
impl From<ErrorCode> for SendError {
    fn from(_: ErrorCode) -> Self {
        SendError::Lost
    }
}

#[derive(Debug)]
pub struct Delivery {
    pub accepted: Vec<String>,
    pub response: String,
}

pub struct SmtpConnection {
    stream: Stream,
    buffer: Vec<u8>,
    ehlo: String,
}

/// The name sent with EHLO. A bare machine name is not a valid domain, so it is not disclosed.
fn local_name() -> String {
    let mut buffer = [0u8; 256];
    let ok = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) } == 0;
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(0);
    let name = String::from_utf8_lossy(&buffer[..end]).into_owned();
    if !ok || !name.contains('.') || name.contains(['\r', '\n']) {
        return "[127.0.0.1]".into();
    }
    if name.parse::<std::net::Ipv4Addr>().is_ok() {
        format!("[{name}]")
    } else {
        name
    }
}

fn is_partial(line: &str) -> bool {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && line.as_bytes().get(digits) == Some(&b'-')
}

impl SmtpConnection {
    /// Completes the greeting, EHLO, and mandatory STARTTLS before any credential is sent.
    pub async fn connect(server: &Server, trust: &Trust) -> Result<Self> {
        let stream = Stream::connect(server, trust).await?;
        let mut connection = Self { stream, buffer: vec![], ehlo: String::new() };
        if connection.reply().await?.code != 220 {
            return Err(ErrorCode::NetworkError);
        }
        connection.hello().await?;
        if !connection.stream.is_secure() {
            if !connection.command("STARTTLS").await?.positive() {
                return Err(ErrorCode::NetworkError);
            }
            // Anything the server sent early in plaintext could be injected, so it is dropped.
            connection.buffer.clear();
            connection.stream = connection.stream.secure(&server.host, trust).await?;
            connection.hello().await?;
        }
        Ok(connection)
    }
    async fn hello(&mut self) -> Result<()> {
        let reply = self.command(&format!("EHLO {}", local_name())).await?;
        if !reply.positive() {
            return Err(ErrorCode::NetworkError);
        }
        self.ehlo = reply.text;
        Ok(())
    }
    fn extensions(&self) -> impl Iterator<Item = &str> {
        self.ehlo
            .lines()
            .skip(1)
            .map(|line| line.trim_start_matches(|c: char| c.is_ascii_digit()).get(1..).unwrap_or("").trim())
    }
    fn auth_method(&self) -> &'static str {
        let offered: Vec<String> = self
            .extensions()
            .filter_map(|line| Some((line.get(..4)?, line.get(4..)?)))
            .filter(|(name, list)| name.eq_ignore_ascii_case("AUTH") && list.starts_with([' ', '\t', '=']))
            .flat_map(|(_, list)| list.split([' ', '\t', '=']).map(str::to_uppercase))
            .collect();
        let known = ["PLAIN", "LOGIN", "CRAM-MD5"].into_iter().find(|method| offered.iter().any(|name| name == method));
        known.unwrap_or("PLAIN")
    }

    async fn reply(&mut self) -> Result<Reply> {
        let mut text = String::new();
        loop {
            let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') else {
                if self.buffer.len() > MAX_REPLY_BYTES {
                    return Err(ErrorCode::NetworkError);
                }
                self.stream.receive(&mut self.buffer).await?;
                continue;
            };
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line).trim_end_matches('\n').trim_end_matches('\r').to_owned();
            if text.is_empty() && line.trim().is_empty() {
                continue;
            }
            text = if text.is_empty() { line.clone() } else { text + "\n" + &line };
            if text.len() > MAX_REPLY_BYTES {
                return Err(ErrorCode::NetworkError);
            }
            if !is_partial(&line) {
                let digits = text.bytes().take_while(u8::is_ascii_digit).count();
                return Ok(Reply { code: text[..digits].parse().unwrap_or(0), text });
            }
        }
    }
    async fn write(&mut self, line: &str) -> Result<()> {
        // A reply that no command asked for would be taken as the answer to this one.
        if !std::mem::take(&mut self.buffer).iter().all(u8::is_ascii_whitespace) {
            return Err(ErrorCode::NetworkError);
        }
        self.stream.send(format!("{line}\r\n").as_bytes()).await
    }
    async fn command(&mut self, line: &str) -> Result<Reply> {
        self.write(line).await?;
        self.reply().await
    }

    pub async fn login(&mut self, user: &str, password: &SecretValue) -> Result<()> {
        let secret = password.reveal();
        let challenged = |reply: &Reply| if reply.code == 334 { Ok(()) } else { Err(ErrorCode::AuthFailed) };
        let mut reply = match self.auth_method() {
            "LOGIN" => {
                challenged(&self.command("AUTH LOGIN").await?)?;
                challenged(&self.command(&STANDARD.encode(user)).await?)?;
                self.command(&STANDARD.encode(secret)).await?
            }
            "CRAM-MD5" => {
                let challenge = self.command("AUTH CRAM-MD5").await?;
                challenged(&challenge)?;
                let nonce = STANDARD.decode(challenge.text[3..].trim()).map_err(|_| ErrorCode::AuthFailed)?;
                let mut mac = Hmac::<Md5>::new_from_slice(secret.as_bytes()).map_err(|_| ErrorCode::AuthFailed)?;
                mac.update(&nonce);
                let digest: String = mac.finalize().into_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
                self.command(&STANDARD.encode(format!("{user} {digest}"))).await?
            }
            _ => self.command(&format!("AUTH PLAIN {}", STANDARD.encode(format!("\0{user}\0{secret}")))).await?,
        };
        while reply.code == 334 {
            reply = self.command("").await?;
        }
        reply.positive().then_some(()).ok_or(ErrorCode::AuthFailed)
    }

    async fn answer(&mut self) -> Result<Reply, SendError> {
        let reply = self.reply().await?;
        // The server is closing the connection and will accept nothing after this.
        if reply.code == 421 {
            Err(SendError::Refused(421))
        } else {
            Ok(reply)
        }
    }
    /// `rejected` is filled as the server answers, so that it is also known after a failure.
    pub async fn send(
        &mut self,
        from: &str,
        recipients: &[String],
        mime: &[u8],
        rejected: &mut Vec<String>,
    ) -> Result<Delivery, SendError> {
        let unsafe_address = |address: &str| address.is_empty() || address.contains(['\r', '\n', '<', '>']);
        if unsafe_address(from) || recipients.is_empty() || recipients.iter().any(|address| unsafe_address(address)) {
            return Err(SendError::Refused(0));
        }
        let sender = format!("MAIL FROM:<{from}>");
        let pipelined = self.extensions().any(|line| line.to_uppercase().starts_with("PIPELINING"));
        if pipelined {
            let targets: String = recipients.iter().map(|address| format!("RCPT TO:<{address}>\r\n")).collect();
            self.write(&format!("{sender}\r\n{targets}DATA")).await?;
        } else {
            self.write(&sender).await?;
        }
        let mail = self.answer().await?;
        if !mail.positive() {
            // Closing the connection cancels the rest of a pipelined group, including DATA.
            return Err(SendError::Refused(mail.code));
        }
        let mut accepted = vec![];
        let mut refusal = 0;
        for address in recipients {
            if !pipelined {
                self.write(&format!("RCPT TO:<{address}>")).await?;
            }
            let reply = self.answer().await?;
            if reply.positive() {
                accepted.push(address.clone());
            } else {
                refusal = reply.code;
                rejected.push(address.clone());
            }
        }
        if !pipelined {
            if accepted.is_empty() {
                return Err(SendError::Refused(refusal));
            }
            self.write("DATA").await?;
        }
        let data = self.answer().await?;
        if accepted.is_empty() {
            if data.code == 354 {
                // The server is waiting for content that nobody would receive. End it.
                let _ = self.command(".").await;
            }
            return Err(SendError::Refused(refusal));
        }
        if !data.text.starts_with(['2', '3']) {
            return Err(SendError::Refused(data.code));
        }
        self.stream.send(&stuff_dots(mime)).await?;
        let reply = self.answer().await?;
        if !reply.positive() {
            return Err(SendError::Refused(reply.code));
        }
        Ok(Delivery { accepted, response: reply.text })
    }
}

/// Escapes leading dots, turns every line break into CRLF, and adds the final dot. A lone CR counts as
/// a line break, because some servers treat it as one and would otherwise see an early end of data.
pub fn stuff_dots(mime: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(mime.len() + mime.len() / 64 + 5);
    let mut line_start = true;
    let mut bytes = mime.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\r' | b'\n' => {
                if byte == b'\r' {
                    bytes.next_if_eq(&b'\n');
                }
                out.extend(b"\r\n");
                line_start = true;
            }
            _ => {
                if line_start && byte == b'.' {
                    out.push(b'.');
                }
                out.push(byte);
                line_start = false;
            }
        }
    }
    if !mime.ends_with(b"\n") && !mime.ends_with(b"\r") {
        out.extend(b"\r\n");
    }
    out.extend(b".\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stuffs_dots_and_normalizes_line_breaks() {
        for (input, expected) in [
            ("", "\r\n.\r\n"),
            (".", "..\r\n.\r\n"),
            ("a\r\n.b\r\n", "a\r\n..b\r\n.\r\n"),
            ("a\n.\nb", "a\r\n..\r\nb\r\n.\r\n"),
            ("a\r.\rb\r", "a\r\n..\r\nb\r\n.\r\n"),
            ("a\r\r\nb.c", "a\r\n\r\nb.c\r\n.\r\n"),
        ] {
            assert_eq!(String::from_utf8(stuff_dots(input.as_bytes())).unwrap(), expected);
        }
    }
}
