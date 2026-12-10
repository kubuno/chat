//! Starting the app: what every OS entry point does, in one place.
//!
//! An entry point (`desktop/linux/...`, `desktop/macos/...`) is a few lines: it builds its
//! [`Platform`](crate::platform::Platform) and its [`UiHost`](crate::platform::UiHost) and calls [`run`].
//!
//! `kubuno-chat-desktop [--sample] [--dark] [--culture fr|en] [--text] [--filter <text>] [--open <n|id|name>] [--limit N]`
//!
//! On Linux and macOS the app opens the chat window (`kubuno-chat-desktop-ui`) unless `--text` is given or no display
//! server is reachable. The portable text interface|en] [--filter <text>] [--open <n|id|name>] [--limit N]`
//!
//! The portable text interface lists the conversations (and, with `--open`, the last messages of one). With
//! `--sample` it shows the offline sample; otherwise it reads the account's conversations from the server through
//! the Kubuno desktop shell's token broker and says so when that is not possible. It is read-only.

use crate::api;
use crate::labels;
use crate::model::{ChatState, Conversation, Message, Status};
use crate::platform::{self, Platform, UiHost};

/// The program's name, as the shell's token broker and the logs know it.
pub const PROGRAM: &str = "kubuno-chat";

/// How the app starts (its command line).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options {
    /// Show the offline sample instead of the account's conversations.
    pub sample: bool,
    /// `--culture fr|en`: the UI language (else French).
    pub culture: Option<String>,
    /// `--dark`: the dark theme.
    pub dark: bool,
    /// `--text`: the plain-text UI instead of the window (Linux and macOS entry points).
    pub text: bool,
    /// `--filter <text>`: only the conversations whose name contains this text.
    pub filter: Option<String>,
    /// `--open <n|id|name>`: also print the messages of this conversation (its 1-based number in the list, its id,
    /// or a part of its name).
    pub open: Option<String>,
    /// `--limit N`: how many of the latest messages `--open` prints (else 20).
    pub limit: Option<usize>,
}

impl Options {
    /// The options of this process, read with the registered platform's rules.
    pub fn from_args() -> Self {
        let args: Vec<String> = std::env::args().collect();
        Self { sample: platform::current().launch.sample_requested(&args), ..Self::parse(args.into_iter().skip(1)) }
    }

    /// Parses the arguments, program name excluded. Unknown `--options` are ignored.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut options = Options::default();
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "--sample" => options.sample = true,
                "--culture" => options.culture = args.next(),
                "--dark" => options.dark = true,
                "--text" => options.text = true,
                "--filter" => options.filter = args.next(),
                "--open" => options.open = args.next(),
                "--limit" => options.limit = args.next().and_then(|n| n.parse().ok()),
                _ => {}
            }
        }
        options
    }

    /// How many messages `--open` prints (20 by default, 1 to 500).
    pub fn message_limit(&self) -> usize {
        self.limit.unwrap_or(20).clamp(1, 500)
    }
}

/// Registers `platform`, reads the command line, and runs `ui` until it closes; returns the exit code.
pub fn run(platform: Platform, ui: &dyn UiHost) -> i32 {
    let name = platform.name;
    if !platform::install(platform) {
        tracing::warn!("[chat] a platform was already registered; `{name}` is ignored");
    }
    let options = Options::from_args();
    if let Some(culture) = options.culture.as_deref() {
        labels::set_culture(culture);
    }
    ui.run(&options)
}

/// The user interface of the Linux and macOS entry points: the chat window `W`, or the text UI with `--text` and
/// when no display server is reachable (a headless shell), so the app always shows something.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowOrText<W>(pub W);

impl<W: UiHost> UiHost for WindowOrText<W> {
    fn run(&self, options: &Options) -> i32 {
        if options.text {
            return TextUi.run(options);
        }
        if !display_available() {
            eprintln!("{PROGRAM}: no display server found (DISPLAY / WAYLAND_DISPLAY): showing the text UI (--text)");
            return TextUi.run(options);
        }
        self.0.run(options)
    }
}

/// Whether a window can be opened: always on macOS and Windows (the window server is the system); on the other
/// Unix systems an X11 or Wayland display must be named in the environment.
fn display_available() -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        return true;
    }
    ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()))
}

/// The portable user interface: the conversations and one thread as text. What the app shows on a system without
/// a native window yet, and what tests run.
#[derive(Debug, Default, Clone, Copy)]
pub struct TextUi;

impl TextUi {
    /// The conversation list, one line each: its number, an unread marker, `#` for a group, the name, the time
    /// and the last-message preview. `filter` keeps only the names that contain it (case-insensitive).
    pub fn render_list(conversations: &[Conversation], filter: Option<&str>) -> Vec<String> {
        let needle = filter.map(str::to_lowercase).filter(|f| !f.is_empty());
        let mut lines = Vec::new();
        for (i, c) in conversations.iter().enumerate() {
            if needle.as_ref().is_some_and(|n| !c.name.to_lowercase().contains(n)) {
                continue;
            }
            let unread = if c.unread > 0 { format!("({})", c.unread) } else { String::new() };
            let kind = if c.meeting { "@" } else if c.group { "#" } else { " " };
            lines.push(format!("{:>3}. {kind}{:<24} {:>5} {:<6} {}", i + 1, c.name, unread, c.time, c.snippet));
        }
        if lines.is_empty() {
            lines.push("  (no conversations)".to_string());
        }
        lines
    }

    /// The latest `limit` messages of a conversation, with a separator line at each change of day.
    pub fn render_thread(c: &Conversation, limit: usize) -> Vec<String> {
        let skip = c.messages.len().saturating_sub(limit);
        let mut lines = vec![format!("--- {} ---", c.name)];
        let mut day = None::<&str>;
        for m in c.messages.iter().skip(skip) {
            if day != Some(m.day.as_str()) && !m.day.is_empty() {
                lines.push(format!("  [{}]", m.day));
            }
            day = Some(m.day.as_str());
            lines.push(format!("  {} {}{}", m.time, if m.mine { "> " } else { "< " }, message_line(m)));
        }
        if c.messages.is_empty() {
            lines.push("  (no messages)".to_string());
        }
        lines
    }
}

/// The text of a message, with the delivery state of our own.
fn message_line(m: &Message) -> String {
    let status = match m.status {
        Status::None => "",
        Status::Sent => " (sent)",
        Status::Delivered => " (delivered)",
        Status::Read => " (read)",
    };
    format!("{}{status}", m.text)
}

/// The conversation `selector` designates: its 1-based number in the list, else its id, else the first whose name
/// contains it.
fn find(conversations: &[Conversation], selector: &str) -> Option<usize> {
    if let Some(n) = selector.parse::<usize>().ok().filter(|n| (1..=conversations.len()).contains(n)) {
        return Some(n - 1);
    }
    let lower = selector.to_lowercase();
    conversations
        .iter()
        .position(|c| !c.id.is_empty() && c.id == selector)
        .or_else(|| conversations.iter().position(|c| c.name.to_lowercase().contains(&lower)))
}

/// The state the text interface shows: the sample, or the account's conversations from the server.
fn load(options: &Options) -> Result<ChatState, String> {
    if options.sample {
        println!("(offline sample data - drop --sample to read the conversations of your account)");
        return Ok(ChatState::new());
    }
    match kubuno_desktop_sync::tokens::BrokerProvider::for_app(PROGRAM) {
        Ok(p) => kubuno_desktop_sync::tokens::install(std::sync::Arc::new(p)),
        Err(e) => return Err(format!("no token broker (is the Kubuno desktop shell installed and running?): {e}")),
    }
    let instance = api::active_instance().map_err(|e| format!("account: {e}"))?.ok_or("no signed-in account in the Kubuno desktop shell")?;
    let me = api::me(&instance);
    let conversations = api::fetch_conversations(&instance, me.as_deref()).map_err(|e| format!("conversations: {e}"))?;
    let mut state = ChatState::with(Vec::new());
    state.instance = Some(instance);
    state.me = me;
    state.apply_conversations(conversations);
    state.selected = None;
    Ok(state)
}

impl UiHost for TextUi {
    fn run(&self, options: &Options) -> i32 {
        let mut state = match load(options) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{PROGRAM}: {e}");
                return 1;
            }
        };
        for line in TextUi::render_list(&state.conversations, options.filter.as_deref()) {
            println!("{line}");
        }
        if let Some(selector) = options.open.as_deref() {
            let Some(index) = find(&state.conversations, selector) else {
                eprintln!("{PROGRAM}: no conversation matches `{selector}`");
                return 1;
            };
            if let (false, Some(instance)) = (state.conversations[index].loaded, state.instance.clone()) {
                let id = state.conversations[index].id.clone();
                match api::fetch_messages(&instance, &id, state.me.as_deref()) {
                    Ok(messages) => state.apply_messages(&id, messages),
                    Err(e) => {
                        eprintln!("{PROGRAM}: messages: {e}");
                        return 1;
                    }
                }
            }
            println!();
            for line in TextUi::render_thread(&state.conversations[index], options.message_limit()) {
                println!("{line}");
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::sample;

    #[test]
    fn command_line() {
        let o = Options::parse(["--sample", "--culture", "en", "--filter", "ka", "--open", "2", "--limit", "5"].map(String::from));
        assert!(o.sample);
        assert_eq!(o.culture.as_deref(), Some("en"));
        assert_eq!(o.filter.as_deref(), Some("ka"));
        assert_eq!(o.open.as_deref(), Some("2"));
        assert_eq!(o.message_limit(), 5);
        assert_eq!(Options::default().message_limit(), 20);
        assert_eq!(Options::parse(["--limit", "0"].map(String::from)).message_limit(), 1);
    }

    #[test]
    fn the_list_shows_unread_groups_and_previews() {
        let lines = TextUi::render_list(&sample(), None);
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("1.") && lines[0].contains("Amélie Rousseau") && lines[0].contains("(2)"));
        assert!(lines[1].contains('#') && lines[1].contains("Équipe Produit"));
        assert!(lines[2].contains("Vous : merci beaucoup !"));
    }

    #[test]
    fn the_filter_keeps_matching_names_and_says_when_none_do() {
        let lines = TextUi::render_list(&sample(), Some("KARIM"));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("Karim Benali"));
        assert_eq!(TextUi::render_list(&sample(), Some("zzz")), vec!["  (no conversations)".to_string()]);
    }

    #[test]
    fn the_thread_shows_the_latest_messages_with_days_and_delivery() {
        let c = &sample()[2];
        let lines = TextUi::render_thread(c, 20);
        assert_eq!(lines[0], "--- Karim Benali ---");
        assert!(lines.iter().any(|l| l == "  [Hier]"));
        assert!(lines.iter().any(|l| l.contains("17:42 < Voilà le document")));
        assert!(lines.iter().any(|l| l.contains("18:05 > Reçu, merci beaucoup ! (read)")));
        // Only the latest message when the limit is 1.
        let last = TextUi::render_thread(c, 1);
        assert_eq!(last.len(), 3);
        assert!(last[2].contains("18:05"));
        assert!(TextUi::render_thread(&Conversation::default(), 5).iter().any(|l| l.contains("(no messages)")));
    }

    #[test]
    fn a_conversation_is_found_by_number_id_or_name() {
        let mut convs = sample();
        convs[1].id = "c-42".into();
        assert_eq!(find(&convs, "3"), Some(2));
        assert_eq!(find(&convs, "c-42"), Some(1));
        assert_eq!(find(&convs, "support"), Some(3));
        assert_eq!(find(&convs, "9"), None);
        assert_eq!(find(&convs, "nobody"), None);
    }

    #[test]
    fn the_sample_runs_through_the_text_host() {
        let o = Options { sample: true, open: Some("1".into()), ..Options::default() };
        assert_eq!(TextUi.run(&o), 0);
        let missing = Options { sample: true, open: Some("nobody".into()), ..Options::default() };
        assert_eq!(TextUi.run(&missing), 1);
    }
}
