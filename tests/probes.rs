//! Port of protocolProbes.test.ts, except SMTP submission, which is in submission.rs.

mod support;

use base64::{engine::general_purpose::STANDARD, Engine};
use dispatch::accounts::model::Server as Address;
use dispatch::accounts::probes::{ImapProbe, PasswordProbe, SmtpProbe};
use dispatch::operation::Context;
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::secrets::SecretValue;
use support::*;

const EMAIL: &str = "me@example.com";
const PASSWORD: &str = "test-秘密-\"\\\r\npassword";

async fn check(probe: &dyn PasswordProbe, server: &Address, context: &Context) -> Result<()> {
    probe.test(EMAIL, server, &SecretValue::new(PASSWORD).unwrap(), context).await
}

#[derive(Clone, Copy, Default)]
struct Options {
    reject_auth: bool,
    reject_tls: bool,
    long_greeting: bool,
    premature: bool,
}
struct Fixture {
    server: Server,
    commands: Log,
    credentials: Log,
}

fn imap_server(secure: bool, options: Options) -> Fixture {
    let (commands, credentials) = (Log::default(), Log::default());
    let (seen, received) = (commands.clone(), credentials.clone());
    let server = Server::start(secure, move |conn| {
        conn.send(if options.long_greeting { format!("* OK {}", "x".repeat(70000)) } else { "* OK test\r\n".into() });
        while let Some(line) = conn.line() {
            if line == "D1 STARTTLS" {
                seen.push("STARTTLS".into());
                if options.reject_tls {
                    conn.send("D1 BAD unavailable\r\n");
                    continue;
                }
                conn.send("D1 OK upgrade\r\n");
                conn.upgrade();
            } else if let Some(size) = line.strip_prefix("D2 LOGIN {").and_then(|rest| rest.strip_suffix('}')) {
                seen.push("LOGIN".into());
                if options.premature {
                    conn.send("D2 OK premature\r\n");
                    continue;
                }
                // Fragment continuations to exercise incremental parsing.
                conn.send("+");
                conn.send(" continue\r\n");
                let Some(user) = conn.exact(size.parse().unwrap()) else { return };
                received.push(String::from_utf8(user).unwrap());
                let Some(line) = conn.line() else { return };
                conn.send("+ continue\r\n");
                let size = line.strip_prefix(" {").and_then(|rest| rest.strip_suffix('}')).unwrap();
                let Some(secret) = conn.exact(size.parse().unwrap()) else { return };
                received.push(String::from_utf8(secret).unwrap());
                conn.send(if options.reject_auth { "D2 NO private diagnostic\r\n" } else { "D2 OK done\r\n" });
            } else if !line.is_empty() {
                seen.push(line);
            }
        }
    });
    Fixture { server, commands, credentials }
}
fn smtp_server(secure: bool, options: Options) -> Fixture {
    let (commands, credentials) = (Log::default(), Log::default());
    let (seen, received) = (commands.clone(), credentials.clone());
    let server = Server::start(secure, move |conn| {
        conn.send("220 localhost ESMTP\r\n");
        while let Some(line) = conn.line() {
            let command = line.split(' ').next().unwrap().to_owned();
            seen.push(command.clone());
            match &*command {
                "EHLO" => conn.send("250-localhost\r\n250-STARTTLS\r\n250 AUTH PLAIN\r\n"),
                "STARTTLS" if options.reject_tls => conn.send("454 unavailable\r\n"),
                "STARTTLS" => {
                    conn.send("220 upgrade\r\n");
                    conn.upgrade();
                }
                "AUTH" => {
                    let response = line.strip_prefix("AUTH PLAIN ").unwrap();
                    received.push(String::from_utf8(STANDARD.decode(response).unwrap()).unwrap());
                    let refused = options.reject_auth;
                    conn.send(if refused { "535 private diagnostic\r\n" } else { "235 authenticated\r\n" });
                }
                _ => conn.send("500 unexpected command\r\n"),
            }
        }
    });
    Fixture { server, commands, credentials }
}

mod imap_authentication_probe {
    use super::*;

    #[tokio::test]
    async fn verifies_exact_credentials_over_tls_without_selecting_a_mailbox() {
        for secure in [true, false] {
            let f = imap_server(secure, Options::default());
            check(&ImapProbe(trusted()), &f.server.address(), &within(3000)).await.unwrap();
            assert_eq!(f.credentials.all(), [EMAIL, PASSWORD]);
            assert_eq!(f.commands.all(), if secure { vec!["LOGIN"] } else { vec!["STARTTLS", "LOGIN"] });
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn rejects_invalid_credentials() {
        let f = imap_server(true, Options { reject_auth: true, ..Default::default() });
        let result = check(&ImapProbe(trusted()), &f.server.address(), &within(3000)).await;
        assert_eq!(result, Err(ErrorCode::AuthFailed));
        f.server.closed().await;
    }
    #[tokio::test]
    async fn never_sends_credentials_if_starttls_is_rejected() {
        let f = imap_server(false, Options { reject_tls: true, ..Default::default() });
        let result = check(&ImapProbe(trusted()), &f.server.address(), &within(3000)).await;
        assert_eq!(result, Err(ErrorCode::NetworkError));
        assert_eq!(f.commands.all(), ["STARTTLS"]);
        assert!(f.credentials.is_empty());
    }
    #[tokio::test]
    async fn rejects_untrusted_tls_certificates() {
        for secure in [true, false] {
            let f = imap_server(secure, Options::default());
            let result = check(&ImapProbe::default(), &f.server.address(), &within(3000)).await;
            assert_eq!(result, Err(ErrorCode::NetworkError));
            assert!(f.credentials.is_empty());
        }
    }
    #[tokio::test]
    async fn bounds_server_response_bytes() {
        let f = imap_server(false, Options { long_greeting: true, ..Default::default() });
        let result = check(&ImapProbe::default(), &f.server.address(), &within(3000)).await;
        assert_eq!(result, Err(ErrorCode::BudgetExceeded));
        assert!(f.credentials.is_empty());
    }
    #[tokio::test]
    async fn rejects_a_success_response_before_credentials_were_submitted() {
        let f = imap_server(true, Options { premature: true, ..Default::default() });
        let result = check(&ImapProbe(trusted()), &f.server.address(), &within(3000)).await;
        assert_eq!(result, Err(ErrorCode::NetworkError));
    }
}

mod smtp_authentication_probe {
    use super::*;

    #[tokio::test]
    async fn verifies_credentials_over_tls_without_a_mail_transaction() {
        for secure in [true, false] {
            let f = smtp_server(secure, Options::default());
            check(&SmtpProbe(trusted()), &f.server.address(), &within(3000)).await.unwrap();
            assert_eq!(f.credentials.all(), [format!("\0{EMAIL}\0{PASSWORD}")]);
            let expected = if secure { vec!["EHLO", "AUTH"] } else { vec!["EHLO", "STARTTLS", "EHLO", "AUTH"] };
            assert_eq!(f.commands.all(), expected);
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn maps_authentication_rejection_and_closes_the_socket() {
        let f = smtp_server(true, Options { reject_auth: true, ..Default::default() });
        let result = check(&SmtpProbe(trusted()), &f.server.address(), &within(3000)).await;
        assert_eq!(result, Err(ErrorCode::AuthFailed));
        f.server.closed().await;
    }
    #[tokio::test]
    async fn requires_starttls_and_never_authenticates_after_an_upgrade_failure() {
        let f = smtp_server(false, Options { reject_tls: true, ..Default::default() });
        let result = check(&SmtpProbe(trusted()), &f.server.address(), &within(3000)).await;
        assert_eq!(result, Err(ErrorCode::NetworkError));
        assert_eq!(f.commands.all(), ["EHLO", "STARTTLS"]);
        assert!(f.credentials.is_empty());
    }
    #[tokio::test]
    async fn rejects_untrusted_tls_certificates() {
        for secure in [true, false] {
            let f = smtp_server(secure, Options::default());
            let result = check(&SmtpProbe::default(), &f.server.address(), &within(3000)).await;
            assert_eq!(result, Err(ErrorCode::NetworkError));
            assert!(f.credentials.is_empty());
        }
    }
    /// Not in the TypeScript suite: these methods came with nodemailer there.
    #[tokio::test]
    async fn uses_login_or_cram_md5_when_plain_is_not_offered() {
        for method in ["LOGIN", "CRAM-MD5"] {
            let seen: Log = Log::default();
            let log = seen.clone();
            let server = Server::start(true, move |conn| {
                conn.send("220 ready\r\n");
                conn.line();
                conn.send(format!("250-localhost\r\n250-SIZE 1000\r\n250 AUTH {method}\r\n"));
                let steps = if method == "LOGIN" { 3 } else { 2 };
                for step in 1..=steps {
                    let Some(line) = conn.line() else { return };
                    log.push(line);
                    // The challenge from RFC 2195.
                    let challenge = "PDE4OTYuNjk3MTcwOTUyQHBvc3RvZmZpY2UucmVzdG9uLm1jaS5uZXQ+";
                    conn.send(if step == steps { "235 ok\r\n".into() } else { format!("334 {challenge}\r\n") });
                }
                conn.stall();
            });
            let secret = SecretValue::new("tanstaaftanstaaf").unwrap();
            SmtpProbe(trusted()).test("tim", &server.address(), &secret, &within(3000)).await.unwrap();
            let expected = if method == "LOGIN" {
                vec!["AUTH LOGIN", "dGlt", "dGFuc3RhYWZ0YW5zdGFhZg=="]
            } else {
                vec!["AUTH CRAM-MD5", "dGltIGI5MTNhNjAyYzdlZGE3YTQ5NWI0ZTZlNzMzNGQzODkw"]
            };
            assert_eq!(seen.all(), expected);
        }
    }
}

mod lifecycle {
    use super::*;

    fn probes() -> [Box<dyn PasswordProbe>; 2] {
        [Box::new(ImapProbe::default()), Box::new(SmtpProbe::default())]
    }
    #[tokio::test]
    async fn closes_stalled_connections_on_timeout_and_cancellation() {
        for probe in probes() {
            let server = Server::start(false, Conn::stall);
            assert_eq!(check(&*probe, &server.address(), &within(60)).await, Err(ErrorCode::Timeout));
            server.closed().await;
            let context = within(3000);
            let address = server.address();
            let (result, ()) = tokio::join!(check(&*probe, &address, &context), async {
                eventually(|| server.accepted() == 2).await;
                context.cancel.cancel();
            });
            assert_eq!(result, Err(ErrorCode::Cancelled));
            server.closed().await;
        }
    }
    #[tokio::test]
    async fn rejects_a_cancelled_operation_without_opening_a_connection() {
        for probe in probes() {
            let server = Server::start(false, Conn::stall);
            let context = within(3000);
            context.cancel.cancel();
            assert_eq!(check(&*probe, &server.address(), &context).await, Err(ErrorCode::Cancelled));
            assert_eq!(server.accepted(), 0);
        }
    }
}
