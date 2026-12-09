//! The platform extension points of Kubuno Chat.
//!
//! Everything the app does is written once, in `desktop/common`; what only an operating system can do goes
//! through the traits below, each with a portable default, so the app builds and runs on any system with nothing
//! registered. An OS folder overrides only what it does better, in the [`Platform`] its entry point hands to
//! [`crate::app::run`].
//!
//! | Extension point | Portable default | Windows (`desktop/windows`) |
//! |---|---|---|
//! | [`LaunchRules`] | `--sample` asks for the offline sample | also a Debug build under a debugger without `--live` (the window reads this through the framework's `sample_requested`) |
//! | [`UiHost`] | the conversations and a thread as text ([`crate::app::TextUi`]) | the Win32 window (its own entry point) |
//! | [`crate::labels`] | French or English words by culture | the `.kbres` resources, registered with [`crate::labels::install`] |

use std::sync::OnceLock;

/// How the command line is read where a system adds its own rules.
pub trait LaunchRules: Send + Sync {
    /// Whether the app shows the offline sample instead of the account's data. `args` includes the program name.
    fn sample_requested(&self, args: &[String]) -> bool {
        args.iter().skip(1).any(|a| a == "--sample")
    }
}

/// The user interface: runs the app for these options until it closes, and returns the exit code.
pub trait UiHost {
    fn run(&self, options: &crate::app::Options) -> i32;
}

/// The portable defaults of every extension point.
#[derive(Debug, Default, Clone, Copy)]
pub struct Portable;

impl LaunchRules for Portable {}

/// The extension points an entry point registers: the portable defaults, with what its OS overrides.
pub struct Platform {
    /// The system's name, for the logs (`windows`, `linux`, `macos`, `portable`).
    pub name: &'static str,
    pub launch: Box<dyn LaunchRules>,
}

impl Platform {
    /// Every extension point at its portable default.
    pub fn portable() -> Platform {
        Platform { name: "portable", launch: Box::new(Portable) }
    }
}

impl Default for Platform {
    fn default() -> Self {
        Platform::portable()
    }
}

static CURRENT: OnceLock<Platform> = OnceLock::new();

/// Registers the platform of this process (once; a second call is ignored and returns `false`).
pub fn install(platform: Platform) -> bool {
    CURRENT.set(platform).is_ok()
}

/// The registered platform, or the portable defaults when none was.
pub fn current() -> &'static Platform {
    CURRENT.get_or_init(Platform::portable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_rules() {
        let args: Vec<String> = ["kubuno-chat", "--sample"].iter().map(|s| s.to_string()).collect();
        assert!(Portable.sample_requested(&args));
        assert!(!Portable.sample_requested(&args[..1]));
        assert_eq!(Platform::default().name, "portable");
    }
}
