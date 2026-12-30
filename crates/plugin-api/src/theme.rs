//! Colours for Phoenix. Its program holds all its themes as one JSON text, which it reads once when it
//! starts. Each colour is written as `#rrggbbaa`, so another one always fits in the same place.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Deserializer, de};

use crate::css::Scheme;

/// The part of the config file that both the launcher and the payload read.
pub const CONFIG_FILE: &str = "config.toml";

/// Stands in the JSON's fourth line, and nowhere else in the program.
pub const MARKER: &[u8] = b"mana-gpui/tools/gen_tokens.py";

/// Discord's own colour for buttons and the like, which `accent` takes the place of.
const BRAND_HUE: f32 = 235.0;
const BRAND_LIGHTNESS: f32 = 0.647;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour(pub [u8; 4]);

impl Colour {
    /// From `#rrggbb` or `#rrggbbaa`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if !digits.is_ascii() || !matches!(digits.len(), 6 | 8) {
            return None;
        }
        let mut bytes = [0xff; 4];
        for (byte, pair) in bytes.iter_mut().zip(digits.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self(bytes))
    }

    fn digits(self) -> [u8; 8] {
        let mut out = [0; 8];
        for (pair, byte) in out.chunks_mut(2).zip(self.0) {
            pair.copy_from_slice(format!("{byte:02x}").as_bytes());
        }
        out
    }

    /// Hue in degrees, saturation and lightness from 0 to 1.
    fn hsl(self) -> (f32, f32, f32) {
        let [r, g, b, _] = self.0.map(|byte| f32::from(byte) / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let (range, light) = (max - min, (max + min) / 2.0);
        if range == 0.0 {
            return (0.0, 0.0, light);
        }
        let hue = if max == r {
            ((g - b) / range).rem_euclid(6.0)
        } else if max == g {
            (b - r) / range + 2.0
        } else {
            (r - g) / range + 4.0
        };
        let saturation = range / (1.0 - (2.0 * light - 1.0).abs());
        (hue * 60.0, saturation, light)
    }

    pub(crate) fn from_hsl(hue: f32, saturation: f32, light: f32, alpha: u8) -> Self {
        let (saturation, light) = (saturation.clamp(0.0, 1.0), light.clamp(0.0, 1.0));
        let part = |n: f32| {
            let k = (n + hue / 30.0).rem_euclid(12.0);
            let reach = saturation * light.min(1.0 - light);
            let value = light - reach * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
            (value * 255.0).round() as u8
        };
        Self([part(0.0), part(8.0), part(4.0), alpha])
    }
}

impl<'de> Deserialize<'de> for Colour {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text)
            .ok_or_else(|| de::Error::custom(format!("{text:?} is not a colour like \"#5865f2\"")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    Black,
    Moss,
    Plum,
    Abyss,
    Ember,
}

impl Preset {
    /// Each with its name in the settings file, its name on the page and what it looks like.
    pub const ALL: [(Self, &'static str, &'static str, &'static str); 5] = [
        (
            Self::Black,
            "black",
            "Black",
            "Close to black, with Discord's own accent.",
        ),
        (Self::Moss, "moss", "Moss", "Dark green."),
        (Self::Plum, "plum", "Plum", "Dark purple with pink buttons."),
        (Self::Abyss, "abyss", "Abyss", "Deep blue."),
        (Self::Ember, "ember", "Ember", "Warm, dark reddish brown."),
    ];
}

/// Changes Phoenix's dark themes. Without any setting it changes nothing.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    /// A ready-made set. The settings below go over it.
    pub preset: Option<Preset>,
    /// Gives backgrounds, lines and texts this hue.
    pub tint: Option<Colour>,
    /// In the place of Discord's blue-violet.
    pub accent: Option<Colour>,
    /// For backgrounds: 1 leaves them, 0 is black.
    pub brightness: Option<f32>,
    /// Single colours, by Phoenix's names. They go over everything else.
    pub colors: BTreeMap<String, Colour>,
    /// The name of a file in the folder `themes`, whose colours go over all this. Like `quick_css`, it works while
    /// Phoenix runs.
    pub css: Option<String>,
    /// Whether `quick.css` goes over all this. Not for [`Theme::recolour`]: it works while Phoenix runs.
    pub quick_css: bool,
}

/// One of Phoenix's themes, with its colours in the order of their names, which is also their order in
/// Phoenix's memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub scheme: Scheme,
    pub colours: Vec<(String, Colour)>,
}

/// What to write over the JSON, and how that went.
#[derive(Debug, Default, PartialEq)]
pub struct Recolouring {
    /// Where in the text, and the eight digits to put there.
    pub changes: Vec<(usize, [u8; 8])>,
    /// Names from the settings that this Phoenix doesn't have.
    pub unknown: Vec<String>,
}

#[derive(Deserialize)]
struct File<'a> {
    #[serde(borrow)]
    themes: Vec<PhoenixTheme<'a>>,
}

#[derive(Deserialize)]
struct PhoenixTheme<'a> {
    mode: &'a str,
    /// Borrowed, so that a value also says where in the text it stands.
    #[serde(borrow)]
    colors: BTreeMap<&'a str, &'a str>,
}

impl Theme {
    /// From the whole config file, of which this is the table `theme`.
    pub fn from_config(text: &str) -> Result<Self, toml::de::Error> {
        #[derive(Deserialize)]
        struct Config {
            #[serde(default)]
            theme: Theme,
        }
        toml::from_str::<Config>(text).map(|config| config.theme)
    }

    fn with_preset(&self) -> Self {
        let Some(preset) = self.preset else {
            return self.clone();
        };
        let (tint, accent, brightness) = match preset {
            Preset::Black => ([0x12, 0x12, 0x14], None, 0.3),
            Preset::Moss => ([0x2f, 0x5d, 0x45], Some([0x3f, 0x9a, 0x6b]), 0.8),
            Preset::Plum => ([0x6b, 0x3a, 0x62], Some([0xc4, 0x5c, 0xa4]), 0.85),
            Preset::Abyss => ([0x22, 0x4f, 0x75], Some([0x2f, 0x8f, 0xc9]), 0.75),
            Preset::Ember => ([0x6e, 0x42, 0x2f], Some([0xd0, 0x6a, 0x3c]), 0.8),
        };
        let colour = |[r, g, b]: [u8; 3]| Colour([r, g, b, 0xff]);
        Self {
            preset: None,
            tint: self.tint.or(Some(colour(tint))),
            accent: self.accent.or(accent.map(colour)),
            brightness: self.brightness.or(Some(brightness)),
            colors: self.colors.clone(),
            css: None,
            quick_css: false,
        }
    }

    /// Without the parts that Phoenix needs no restart for.
    pub fn before_start(&self) -> Self {
        Self {
            css: None,
            quick_css: false,
            ..self.clone()
        }
    }

    /// `text` may go on after the end of the JSON.
    pub fn recolour(&self, text: &str) -> Result<Recolouring, serde_json::Error> {
        let theme = self.before_start().with_preset();
        let mut result = Recolouring::default();
        if theme == Self::default() {
            return Ok(result);
        }
        let file = File::deserialize(&mut serde_json::Deserializer::from_str(text))?;
        for phoenix in file.themes.iter().filter(|theme| theme.mode == "dark") {
            for (name, value) in &phoenix.colors {
                let Some(old) = Colour::parse(value).filter(|_| value.len() == 9) else {
                    continue;
                };
                let new = theme.colour(name, old);
                if new != old {
                    // Both are parts of one text. The first character is the `#`.
                    let at = value.as_ptr() as usize - text.as_ptr() as usize + 1;
                    result.changes.push((at, new.digits()));
                }
            }
        }
        result.unknown = theme
            .colors
            .into_keys()
            .filter(|name| {
                !file
                    .themes
                    .iter()
                    .any(|theme| theme.colors.contains_key(name.as_str()))
            })
            .collect();
        Ok(result)
    }

    fn colour(&self, name: &str, old: Colour) -> Colour {
        if let Some(own) = self.colors.get(name) {
            return *own;
        }
        // These say which colour they are, and a terminal's output relies on that.
        if name.starts_with("ansi-") || matches!(name, "white" | "black") {
            return old;
        }
        let (hue, saturation, light) = old.hsl();
        let alpha = old.0[3];
        if saturation > 0.5 && (hue - BRAND_HUE).abs() < 15.0 {
            let Some((hue, strength, own_light)) = self.accent.map(Colour::hsl) else {
                return old;
            };
            // Lighter and darker variants keep their distance.
            return Colour::from_hsl(hue, strength, light + own_light - BRAND_LIGHTNESS, alpha);
        }
        if saturation >= 0.25 {
            return old;
        }
        let mut new = (hue, saturation, light);
        if light < 0.35 {
            new.2 *= self.brightness.unwrap_or(1.0).clamp(0.0, 2.0);
        }
        if let Some((hue, strength, _)) = self.tint.map(Colour::hsl) {
            // Texts would be hard to read in a strong colour.
            new.0 = hue;
            new.1 = if light < 0.35 {
                strength
            } else {
                strength * 0.4
            };
        }
        if new == (hue, saturation, light) {
            return old;
        }
        Colour::from_hsl(new.0, new.1, new.2, alpha)
    }
}

/// All themes in the JSON. `text` may go on after its end.
pub fn palettes(text: &str) -> Result<Vec<Palette>, serde_json::Error> {
    let file = File::deserialize(&mut serde_json::Deserializer::from_str(text))?;
    let palette = |theme: PhoenixTheme| {
        let colour = |(name, value): (&str, &str)| match Colour::parse(value) {
            Some(colour) => Ok((name.to_owned(), colour)),
            None => Err(de::Error::custom(format!("{name} is {value:?}, no colour"))),
        };
        Ok(Palette {
            scheme: if theme.mode == "light" {
                Scheme::Light
            } else {
                Scheme::Dark
            },
            colours: theme
                .colors
                .into_iter()
                .map(colour)
                .collect::<Result<_, _>>()?,
        })
    };
    file.themes.into_iter().map(palette).collect()
}

/// The text from its first brace on. `around` is a part of the program with [`MARKER`] in it.
pub fn json_range(around: &[u8], marker: usize) -> Option<Range<usize>> {
    // The three lines before it are short.
    let from = marker.saturating_sub(400);
    let start = from
        + around
            .get(from..marker)?
            .iter()
            .rposition(|byte| *byte == b'{')?;
    // Whatever comes after the JSON may not be text at all.
    let rest = &around[start..];
    let len = match std::str::from_utf8(&rest[..rest.len().min(4 << 20)]) {
        Ok(text) => text.len(),
        Err(error) => error.valid_up_to(),
    };
    Some(start..start + len)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r##"{
  "name": "Mana",
  "generated": "mana-gpui/tools/gen_tokens.py; do not edit",
  "themes": [
    { "id": "dark", "mode": "dark", "colors": {
        "ansi-black": "#000000ff",
        "background-base-lower": "#323339ff",
        "background-brand": "#5865f2ff",
        "status-danger": "#d22d39ff",
        "text-default": "#f3f3f480" } },
    { "id": "light", "mode": "light", "colors": { "background-base-lower": "#fbfbfbff" } }
  ]
}"##;

    fn recoloured(config: &str) -> (String, Vec<String>) {
        let mut program = [b"\xff\x00{ }", JSON.as_bytes(), b"next text \xff{"].concat();
        let marker = program
            .windows(MARKER.len())
            .position(|part| part == MARKER)
            .unwrap();
        let range = json_range(&program, marker).unwrap();
        let text = std::str::from_utf8(&program[range.clone()]).unwrap();
        let theme = Theme::from_config(config).unwrap();
        let Recolouring { changes, unknown } = theme.recolour(text).unwrap();
        for (at, digits) in changes {
            program[range.start + at..][..8].copy_from_slice(&digits);
        }
        let end = range.start + JSON.len();
        assert_eq!(&program[end..], b"next text \xff{");
        (
            String::from_utf8(program[range.start..end].to_vec()).unwrap(),
            unknown,
        )
    }

    #[test]
    fn nothing_changes_without_settings() {
        assert_eq!(recoloured("port = 0"), (JSON.to_owned(), vec![]));
    }

    #[test]
    fn single_colours() {
        let (text, unknown) = recoloured(
            "[theme.colors]\nbackground-base-lower = '#010203'\ntext-default = '#11223344'\nnope = '#000000'",
        );
        let expected = JSON
            .replace("#323339ff", "#010203ff")
            .replace("#f3f3f480", "#11223344");
        assert_eq!((text, unknown), (expected, vec!["nope".to_owned()]));
    }

    #[test]
    fn accent_and_tint_touch_only_what_they_mean() {
        let (text, _) = recoloured("[theme]\naccent = '#5865f2'");
        assert_eq!(text, JSON);
        let (text, _) = recoloured("[theme]\naccent = '#c45ca4'");
        assert!(
            !text.contains("#5865f2ff") && text.contains("#323339ff"),
            "{text}"
        );
        let (text, _) = recoloured("[theme]\ntint = '#2f5d45'");
        for same in ["#000000ff", "#5865f2ff", "#d22d39ff", "#fbfbfbff"] {
            assert!(text.contains(same), "{same} in {text}");
        }
        assert!(
            !text.contains("#323339ff") && text.contains("80\""),
            "{text}"
        );
        let (text, _) = recoloured("[theme]\nbrightness = 0");
        assert!(
            text.contains(r##""background-base-lower": "#000000ff""##),
            "{text}"
        );
    }

    #[test]
    fn quick_css_is_nothing_for_the_start() {
        assert_eq!(
            recoloured("[theme]\ncss = 'a.css'\nquick_css = true").0,
            JSON
        );
        let theme = Theme::from_config("[theme]\ncss = 'a.css'\nquick_css = true").unwrap();
        assert!(theme.quick_css && theme.before_start() == Theme::default());
    }

    #[test]
    fn palettes_are_sorted() {
        let palettes = palettes(&format!("{JSON} and more")).unwrap();
        let schemes: Vec<_> = palettes.iter().map(|palette| palette.scheme).collect();
        assert_eq!(schemes, [Scheme::Dark, Scheme::Light]);
        assert!(palettes[0].colours.is_sorted_by_key(|(name, _)| name));
        assert_eq!(
            palettes[1].colours,
            [(
                "background-base-lower".to_owned(),
                Colour([0xfb, 0xfb, 0xfb, 0xff])
            )]
        );
        assert!(super::palettes(&JSON.replace("#000000ff", "red")).is_err());
    }

    #[test]
    fn every_preset_works() {
        for name in ["black", "moss", "plum", "abyss", "ember"] {
            let (text, _) = recoloured(&format!("[theme]\npreset = '{name}'"));
            assert_ne!(text, JSON, "{name}");
            assert_eq!(text.len(), JSON.len());
        }
    }

    #[test]
    fn mistakes_are_told() {
        for bad in [
            "tint = 'red'",
            "tint = '#12'",
            "preset = 'x'",
            "tnit = '#000000'",
            "tint = '#ąbc'",
        ] {
            assert!(
                Theme::from_config(&format!("[theme]\n{bad}")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn colours_survive_the_conversion() {
        for text in [
            "#5865f2", "#323339", "#000000", "#ffffff", "#c45ca4", "#d06a3c", "#3f9a6b",
        ] {
            let colour = Colour::parse(text).unwrap();
            let (h, s, l) = colour.hsl();
            assert_eq!(Colour::from_hsl(h, s, l, 0xff), colour, "{text}");
        }
    }
}
