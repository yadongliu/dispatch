//! Server settings of known providers.

use super::model::Server;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Gmail,
    Outlook,
    Yahoo,
    Custom,
}
pub struct Preset {
    pub imap: Server,
    pub smtp: Server,
    pub setup_instructions: &'static str,
}

impl Provider {
    pub fn detect(email: &str) -> Self {
        match email.split('@').nth(1).unwrap_or_default().to_lowercase().as_str() {
            "gmail.com" | "googlemail.com" => Provider::Gmail,
            "outlook.com" | "hotmail.com" | "live.com" => Provider::Outlook,
            "yahoo.com" | "ymail.com" => Provider::Yahoo,
            _ => Provider::Custom,
        }
    }
    pub fn preset(self) -> Option<Preset> {
        let (imap, smtp, setup_instructions) = match self {
            Provider::Gmail => (
                "imap.gmail.com",
                "smtp.gmail.com",
                "Gmail requires an App-Specific Password:
1. Go to https://myaccount.google.com/security
2. Enable 2-Step Verification if not already enabled
3. Go to https://myaccount.google.com/apppasswords
4. Create a new app password for \"Mail\"
5. Use this password instead of your regular password",
            ),
            Provider::Outlook => (
                "outlook.office365.com",
                "smtp.office365.com",
                "Outlook/Office 365:
- These are server settings only, not a supported password-authentication preset.
- Outlook.com and Microsoft 365 require modern authentication for IMAP.
- Dispatch does not yet implement OAuth; regular passwords and app passwords are not a workaround.",
            ),
            Provider::Yahoo => (
                "imap.mail.yahoo.com",
                "smtp.mail.yahoo.com",
                "Yahoo requires an App Password:
1. Go to https://login.yahoo.com/account/security
2. Enable 2-Step Verification if not already enabled
3. Generate an app password
4. Use this password instead of your regular password",
            ),
            Provider::Custom => return None,
        };
        Some(Preset {
            imap: Server { host: imap.into(), port: 993, secure: true },
            // Port 587 starts in plaintext and is upgraded with STARTTLS.
            smtp: Server { host: smtp.into(), port: 587, secure: false },
            setup_instructions,
        })
    }
}
