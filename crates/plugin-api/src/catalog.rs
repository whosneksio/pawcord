//! The plugins as the user sees them, for the settings file and for the page in Phoenix.

use crate::page::Action;

pub struct PluginInfo {
    pub name: &'static str,
    pub about: &'static str,
    /// Whether it is on without a setting.
    pub on: bool,
    /// Whether a change of its switch needs a restart of Phoenix.
    pub restart: bool,
    /// For one that keeps something.
    pub clear: Option<Clear>,
}

/// A button that has a plugin forget what it has kept, see [`crate::Plugin::clear`].
pub struct Clear {
    pub name: &'static str,
    pub about: &'static str,
    pub action: Action,
}

/// They run in this order.
pub const PLUGINS: [PluginInfo; 4] = [
    PluginInfo {
        name: "NoTrack",
        about: "Drops Discord's tracking requests.",
        on: true,
        restart: false,
        clear: None,
    },
    PluginInfo {
        name: "SilentTyping",
        about: "Others don't see that you are typing.",
        on: true,
        restart: false,
        clear: None,
    },
    PluginInfo {
        name: "MessageLogger",
        about: "Keeps deleted messages, in red, and shows earlier versions of edited ones.",
        on: true,
        restart: false,
        clear: Some(Clear {
            name: "Message History",
            about: "Forgets all deleted messages and earlier texts, here and in the file.",
            action: Action::ClearMessages,
        }),
    },
    // Shows an account more than Discord gave it, so it is the user's own decision.
    PluginInfo {
        name: "PhoenixAccess",
        about: "Reports your account as one that may use Phoenix. Works after a restart.",
        on: false,
        restart: true,
        clear: None,
    },
];
