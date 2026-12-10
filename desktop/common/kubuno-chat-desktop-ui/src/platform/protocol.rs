//! The `kubuno://` URL protocol - the web-to-desktop hand-off, the way Zoom's
//! `zoommtg://` links open its app.
//!
//! When the web wants a meeting to run in the desktop app it navigates to a
//! `kubuno://meet/<conversation_id>` link. The system launches the app with the URL as its
//! first argument ([`from_args`] parses it) or, when the app already runs, hands it over:
//! the portable hand-off (`kubuno_desktop::handoff`: the single-instance lock and endpoint on
//! every OS, the system's `GetURL` Apple Event on a bundled macOS app) delivers the URLs to
//! the running window, which foregrounds and opens the conversation. Registering the scheme
//! with the system is [`register`] on Windows (the current user's registry); on Linux
//! (`x-scheme-handler/kubuno` in the `.desktop` file) and macOS (`CFBundleURLTypes` in
//! `Info.plist`) it is part of the package.

/// The scheme this app owns.
pub const SCHEME: &str = "kubuno";

/// A parsed hand-off target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLink {
    /// Join/open a meeting - a conversation flagged `is_meeting`.
    Meet(String),
    /// Open a conversation.
    Chat(String),
}

impl DeepLink {
    /// The conversation id the link points at (a meeting is a conversation too).
    pub fn conversation_id(&self) -> &str {
        match self {
            DeepLink::Meet(id) | DeepLink::Chat(id) => id,
        }
    }

    pub fn is_meeting(&self) -> bool {
        matches!(self, DeepLink::Meet(_))
    }

    /// The link back as a URL (what "Copy the conversation link" puts on the clipboard).
    pub fn to_url(&self) -> String {
        match self {
            DeepLink::Meet(id) => format!("{SCHEME}://meet/{id}"),
            DeepLink::Chat(id) => format!("{SCHEME}://chat/{id}"),
        }
    }
}

/// Parses `kubuno://meet/<id>` or `kubuno://chat/<id>`. Anything else is `None`,
/// so a stray argument can never be mistaken for a link.
pub fn parse(url: &str) -> Option<DeepLink> {
    let rest = url.strip_prefix("kubuno://").or_else(|| url.strip_prefix("kubuno:"))?;
    let rest = rest.trim_matches('/');
    if let Some(id) = rest.strip_prefix("meet/") {
        return Some(DeepLink::Meet(clean(id)));
    }
    if let Some(id) = rest.strip_prefix("chat/") {
        return Some(DeepLink::Chat(clean(id)));
    }
    None
}

/// The id, trimmed of any query string or trailing slash.
fn clean(id: &str) -> String {
    id.split(['?', '#', '/']).next().unwrap_or(id).to_string()
}

/// The raw `kubuno:` argument among `args`, if any.
pub fn raw_arg_in(args: impl IntoIterator<Item = String>) -> Option<String> {
    args.into_iter().skip(1).find(|a| a.starts_with("kubuno:"))
}

/// The raw `kubuno:` argument this process was launched with, if any.
pub fn raw_arg() -> Option<String> {
    raw_arg_in(std::env::args())
}

/// The parsed deep link this process was launched with, if any.
pub fn from_args() -> Option<DeepLink> {
    raw_arg().as_deref().and_then(parse)
}

/// The first link among the URLs a hand-off carried (a second launch's arguments, or the one URL the system
/// opened); anything that is not a chat or meeting link is ignored.
pub fn link_from_urls(urls: &[String]) -> Option<DeepLink> {
    urls.iter().find_map(|u| parse(u))
}

/// Registers `kubuno://` under the current user, pointing at this executable.
/// Idempotent - run at every startup so a moved binary re-points itself. Never
/// fatal: a machine where the registry write is refused simply cannot receive
/// hand-offs, which must not stop the app from opening.
#[cfg(windows)]
pub fn register() {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let Ok(exe) = std::env::current_exe() else { return };
    let command = format!("\"{}\" \"%1\"", exe.display());
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let result = (|| -> std::io::Result<()> {
        let (root, _) = hkcu.create_subkey(format!("Software\\Classes\\{SCHEME}"))?;
        root.set_value("", &"URL:Kubuno Protocol")?;
        // The marker Windows requires for a URL-protocol class.
        root.set_value("URL Protocol", &"")?;
        let (cmd, _) = hkcu.create_subkey(format!("Software\\Classes\\{SCHEME}\\shell\\open\\command"))?;
        cmd.set_value("", &command)?;
        Ok(())
    })();
    if let Err(e) = result {
        kubuno_desktop::tracing::warn!("[protocol] registering kubuno:// failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_parse() {
        assert_eq!(parse("kubuno://meet/abc"), Some(DeepLink::Meet("abc".into())));
        assert_eq!(parse("kubuno://chat/abc/"), Some(DeepLink::Chat("abc".into())));
        assert_eq!(parse("kubuno:chat/abc?x=1#y"), Some(DeepLink::Chat("abc".into())));
        assert_eq!(parse("kubuno://files/abc"), None);
        assert_eq!(parse("https://chat/abc"), None);
        let link = DeepLink::Meet("r1".into());
        assert!(link.is_meeting());
        assert_eq!(link.conversation_id(), "r1");
        assert_eq!(parse(&link.to_url()), Some(link));
    }

    #[test]
    fn arguments_and_hand_off_urls() {
        let args = ["kubuno-chat.exe", "--sample", "kubuno://chat/42"].map(String::from);
        assert_eq!(raw_arg_in(args), Some("kubuno://chat/42".into()));
        assert_eq!(raw_arg_in(["kubuno:x".to_string()]), None, "the program name is not an argument");
        let urls = ["kubuno://files/1".to_string(), "kubuno://chat/7".to_string()];
        assert_eq!(link_from_urls(&urls), Some(DeepLink::Chat("7".into())), "the first usable link wins");
        assert_eq!(link_from_urls(&[]), None);
    }
}
