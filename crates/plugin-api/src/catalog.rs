//! The plugins as the user sees them, for the settings file and for the page in Phoenix.

use crate::Value;
use crate::page::{Action, SettingInfo};
use crate::setting::{Kind, Setting};

pub struct PluginInfo {
    pub name: &'static str,
    pub about: &'static str,
    /// Whether it is on without a setting.
    pub on: bool,
    /// Whether a change of its switch needs a restart of Phoenix.
    pub restart: bool,
    /// For one that keeps something.
    pub clear: Option<Clear>,
    /// What the page offers to set, in this order. The values are the defaults.
    pub settings: fn() -> Vec<SettingInfo>,
}

/// A button that has a plugin forget what it has kept, see [`crate::Plugin::clear`].
pub struct Clear {
    pub name: &'static str,
    pub about: &'static str,
    pub action: Action,
}

/// They run in this order.
pub const PLUGINS: [PluginInfo; 5] = [
    PluginInfo {
        name: "NoTrack",
        about: "Drops Discord's tracking requests.",
        on: true,
        restart: false,
        clear: None,
        settings: Vec::new,
    },
    PluginInfo {
        name: "SilentTyping",
        about: "Others don't see that you are typing.",
        on: true,
        restart: false,
        clear: None,
        settings: Vec::new,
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
        settings: Vec::new,
    },
    // Shows an account more than Discord gave it, so it is the user's own decision.
    PluginInfo {
        name: "PhoenixAccess",
        about: "Reports your account as one that may use Phoenix. Works after a restart.",
        on: false,
        restart: true,
        clear: None,
        settings: Vec::new,
    },
    PluginInfo {
        name: "CustomRPC",
        about: "Shows an activity of your own on your profile. Changes work at once.",
        on: false,
        restart: false,
        clear: None,
        settings: custom_rpc,
    },
];

fn setting(kind: Kind, key: &str, label: &str, about: &str, default: Value) -> SettingInfo {
    SettingInfo {
        key: key.to_owned(),
        value: default.clone(),
        setting: Setting {
            kind,
            label: label.to_owned(),
            description: about.to_owned(),
            default,
            multiline: false,
            min: None,
            max: None,
            step: None,
            options: Vec::new(),
        },
    }
}

fn custom_rpc() -> Vec<SettingInfo> {
    let text = |key, label, about| setting(Kind::String, key, label, about, "".into());
    let number = |key, label, about, step| {
        let mut info = setting(Kind::Number, key, label, about, 0.into());
        (info.setting.min, info.setting.step) = (Some(0.0), Some(step));
        info
    };
    // The first option is the default.
    let select = |key, label, about, options: &[&str]| {
        let mut info = setting(Kind::Select, key, label, about, options[0].into());
        info.setting.options = options.iter().map(|&option| option.to_owned()).collect();
        info
    };
    const TYPES: [&str; 5] = ["playing", "streaming", "listening", "watching", "competing"];
    const TIMERS: [&str; 4] = ["none", "now", "clock", "custom"];
    const MINUTE: f64 = 60_000.0;
    vec![
        select("type", "Activity Type", "", &TYPES),
        text("application_id", "Application ID", "Only pictures need it."),
        text("name", "Application Name", "Nothing is shown without it."),
        text("details", "Detail (line 1)", ""),
        text("details_url", "Detail Link", ""),
        text("state", "State (line 2)", ""),
        text("state_url", "State Link", ""),
        text(
            "stream_url",
            "Stream Link",
            "To Twitch or YouTube. Only for the type streaming.",
        ),
        number("party_size", "Party Size", "", 1.0),
        number("party_max", "Maximum Party Size", "", 1.0),
        select(
            "timer",
            "Timer",
            "now counts from when the plugin was turned on, clock shows the time of day.",
            &TIMERS,
        ),
        number(
            "start",
            "Start",
            "In milliseconds since 1970. Only for the timer custom, as the end.",
            MINUTE,
        ),
        number("end", "End", "", MINUTE),
        text("large_image", "Large Image", "Name of an asset, or a link."),
        text("large_text", "Large Image Text", ""),
        text("large_url", "Large Image Link", ""),
        text("small_image", "Small Image", "As the large one."),
        text("small_text", "Small Image Text", ""),
        text("small_url", "Small Image Link", ""),
        text(
            "button1_text",
            "Button 1 Text",
            "A button needs a link too.",
        ),
        text("button1_url", "Button 1 Link", ""),
        text("button2_text", "Button 2 Text", ""),
        text("button2_url", "Button 2 Link", ""),
    ]
}
