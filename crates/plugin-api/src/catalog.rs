//! The plugins as the user sees them, for the settings file and for the page in Phoenix.

pub struct PluginInfo {
    pub name: &'static str,
    pub about: &'static str,
    /// Whether it is on without a setting.
    pub on: bool,
    /// Whether a change of its switch needs a restart of Phoenix.
    pub restart: bool,
}

/// They run in this order.
pub const PLUGINS: [PluginInfo; 4] = [
    PluginInfo {
        name: "NoTrack",
        about: "Drops Discord's tracking requests.",
        on: true,
        restart: false,
    },
    PluginInfo {
        name: "SilentTyping",
        about: "Others don't see that you are typing.",
        on: true,
        restart: false,
    },
    PluginInfo {
        name: "MessageLogger",
        about: "Keeps deleted messages, in red, and shows earlier versions of edited ones.",
        on: true,
        restart: false,
    },
    // Shows an account more than Discord gave it, so it is the user's own decision.
    PluginInfo {
        name: "PhoenixAccess",
        about: "Reports your account as one that may use Phoenix. Works after a restart.",
        on: false,
        restart: true,
    },
];
