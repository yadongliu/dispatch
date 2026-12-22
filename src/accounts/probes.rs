//! Password checks. They authenticate and disconnect, without opening a mailbox or sending mail.

use super::model::Server;
use crate::net::{Stream, Trust};
use crate::operation::Context;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::secrets::SecretValue;
use crate::submission::smtp::SmtpConnection;
use async_trait::async_trait;

#[async_trait(?Send)]
pub trait PasswordProbe {
    async fn test(&self, email: &str, server: &Server, password: &SecretValue, context: &Context) -> Result<()>;
}

#[derive(Default)]
pub struct ImapProbe(pub Trust);
#[derive(Default)]
pub struct SmtpProbe(pub Trust);

struct Lines {
    stream: Stream,
    buffer: Vec<u8>,
    allowance: usize,
}
fn is_reply(line: &str, tag: &str, status: &str) -> bool {
    let rest = line.strip_prefix(tag).and_then(|rest| rest.strip_prefix(' ')).unwrap_or_default();
    let word = rest.split(' ').next().unwrap_or_default();
    word.eq_ignore_ascii_case(status)
}
impl Lines {
    async fn next(&mut self) -> Result<String> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|pair| pair == b"\r\n") {
                let line = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
                self.buffer.drain(..end + 2);
                return if is_reply(&line, "*", "BYE") { Err(ErrorCode::NetworkError) } else { Ok(line) };
            }
            let size = self.stream.receive(&mut self.buffer).await?;
            self.allowance = self.allowance.checked_sub(size).ok_or(ErrorCode::BudgetExceeded)?;
        }
    }
    /// The next line that is not an untagged announcement.
    async fn answer(&mut self) -> Result<String> {
        loop {
            let line = self.next().await?;
            if is_reply(&line, "D2", "NO") || is_reply(&line, "D2", "BAD") {
                return Err(ErrorCode::AuthFailed);
            }
            if !line.starts_with("* ") {
                return Ok(line);
            }
        }
    }
    async fn continuation(&mut self) -> Result<()> {
        let line = self.answer().await?;
        (line == "+" || line.starts_with("+ ")).then_some(()).ok_or(ErrorCode::NetworkError)
    }
}

#[async_trait(?Send)]
impl PasswordProbe for ImapProbe {
    async fn test(&self, email: &str, server: &Server, password: &SecretValue, context: &Context) -> Result<()> {
        context
            .run(async {
                let stream = Stream::connect(server, &self.0).await?;
                let mut lines = Lines { stream, buffer: vec![], allowance: 65536 };
                if !is_reply(&lines.next().await?, "*", "OK") {
                    return Err(ErrorCode::NetworkError);
                }
                if !server.secure {
                    lines.stream.send(b"D1 STARTTLS\r\n").await?;
                    let answer = lines.answer().await?;
                    // Plaintext that follows the answer could have been injected.
                    if !is_reply(&answer, "D1", "OK") || !lines.buffer.is_empty() {
                        return Err(ErrorCode::NetworkError);
                    }
                    lines.stream = lines.stream.secure(&server.host, &self.0).await?;
                }
                let secret = password.reveal();
                // IMAP literals exclude NUL; CR/LF and UTF-8 remain intact.
                if email.contains('\0') || secret.contains('\0') {
                    return Err(ErrorCode::AuthFailed);
                }
                lines.stream.send(format!("D2 LOGIN {{{}}}\r\n", email.len()).as_bytes()).await?;
                lines.continuation().await?;
                lines.stream.send(format!("{email} {{{}}}\r\n", secret.len()).as_bytes()).await?;
                lines.continuation().await?;
                lines.stream.send(format!("{secret}\r\n").as_bytes()).await?;
                is_reply(&lines.answer().await?, "D2", "OK").then_some(()).ok_or(ErrorCode::NetworkError)
            })
            .await
    }
}

#[async_trait(?Send)]
impl PasswordProbe for SmtpProbe {
    async fn test(&self, email: &str, server: &Server, password: &SecretValue, context: &Context) -> Result<()> {
        context.run(async { SmtpConnection::connect(server, &self.0).await?.login(email, password).await }).await
    }
}
