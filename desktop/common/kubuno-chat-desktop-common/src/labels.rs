//! The few words the data layer itself writes into its results (the "You: " prefix of our own last message, the
//! "Today" / "Yesterday" date labels). The portable default knows French and English; a front end that has its
//! own localisation (the Windows resources) registers a provider with [`install`], read at every call so a
//! change of UI culture is followed.

use std::sync::{Mutex, OnceLock, PoisonError};

/// The localised words of the data layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labels {
    /// Prefixes our own last message in the conversation list, separator included.
    pub you_prefix: String,
    pub today: String,
    pub yesterday: String,
}

impl Labels {
    pub fn fr() -> Labels {
        Labels { you_prefix: "Vous : ".into(), today: "Aujourd'hui".into(), yesterday: "Hier".into() }
    }

    pub fn en() -> Labels {
        Labels { you_prefix: "You: ".into(), today: "Today".into(), yesterday: "Yesterday".into() }
    }

    /// The labels of a culture tag (`fr`, `fr-FR`, `en`...); anything but French reads as English.
    pub fn for_culture(tag: &str) -> Labels {
        if tag.to_ascii_lowercase().starts_with("fr") {
            Labels::fr()
        } else {
            Labels::en()
        }
    }
}

type Provider = Box<dyn Fn() -> Labels + Send + Sync>;

static PROVIDER: OnceLock<Provider> = OnceLock::new();
static CULTURE: Mutex<Option<String>> = Mutex::new(None);

/// Registers a front end's own source of labels (once; a second call is ignored and returns `false`). It then
/// replaces the portable culture lookup.
pub fn install(provider: impl Fn() -> Labels + Send + Sync + 'static) -> bool {
    PROVIDER.set(Box::new(provider)).is_ok()
}

/// Sets the culture of the portable labels (`fr` by default, like the offline sample).
pub fn set_culture(tag: &str) {
    *CULTURE.lock().unwrap_or_else(PoisonError::into_inner) = Some(tag.to_string());
}

/// The labels to use now: the registered provider's, else those of the portable culture.
pub fn current() -> Labels {
    if let Some(p) = PROVIDER.get() {
        return p();
    }
    let culture = CULTURE.lock().unwrap_or_else(PoisonError::into_inner).clone();
    Labels::for_culture(culture.as_deref().unwrap_or("fr"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cultures_pick_their_words() {
        assert_eq!(Labels::for_culture("fr-FR").today, "Aujourd'hui");
        assert_eq!(Labels::for_culture("en-GB").you_prefix, "You: ");
        assert_eq!(Labels::for_culture("de").yesterday, "Yesterday");
    }
}
