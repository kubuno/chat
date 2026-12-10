//! The system integration: `protocol`, the `kubuno://` hand-off and the single instance.

pub mod protocol;

use crate::Resources;

/// Points the portable data layer (`desktop/common`) at this app's `.kbres` strings, so the "You: " prefix and the
/// "Today" / "Yesterday" labels it writes follow the UI culture exactly as the views do. Call once at start-up.
pub fn register_labels() {
    kubuno_chat_desktop_common::labels::install(|| kubuno_chat_desktop_common::labels::Labels {
        you_prefix: Resources::you_prefix().to_string(),
        today: Resources::today().to_string(),
        yesterday: Resources::yesterday().to_string(),
    });
}
