//! What a click on the settings of a plugin changes. Plain data, as [`crate::tabs`].

use pawcord_plugin_api::Value;
use pawcord_plugin_api::page::SettingInfo;
use pawcord_plugin_api::setting::{Kind, Setting};

use crate::tabs::Subject;

/// The values of one plugin in `config.toml`.
pub type Values = serde_json::Map<String, Value>;

/// A place where a value of the user's goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub plugin: Subject,
    pub key: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    Flip,
    Down,
    Up,
    Pick(&'static str),
}

/// Offered for a colour whose setting has no options.
const COLOURS: [&str; 10] = [
    "#f04747", "#f57731", "#faa61a", "#43b581", "#1abc9c", "#3498db", "#5865f2", "#9b59b6",
    "#eb459e", "#99aab5",
];

/// The value to show, and what is wrong with the one in `config.toml`. That file counts, since the launcher
/// takes a moment to say what the plugin has.
pub fn shown(info: &SettingInfo, values: Option<&Values>) -> (Value, Option<String>) {
    match values.and_then(|values| values.get(&info.key)) {
        None => (info.setting.default.clone(), None),
        Some(value) => match info.setting.check(value) {
            Ok(value) => (value, None),
            Err(problem) => (info.value.clone(), Some(problem)),
        },
    }
}

/// Whether the user types the value into a text field, where there are any.
pub fn is_typed(setting: &Setting) -> bool {
    match setting.kind {
        Kind::Number => true,
        Kind::String => !setting.multiline,
        _ => false,
    }
}

/// What the text field holds for the value in `config.toml`, also for a wrong one. A number is left out if it is the
/// default.
pub fn text_of(info: &SettingInfo, values: Option<&Values>) -> String {
    let default = &info.setting.default;
    let value = values.and_then(|values| values.get(&info.key));
    match value.unwrap_or(default) {
        Value::String(text) => text.clone(),
        value if info.setting.kind == Kind::Number && value == default => String::new(),
        value => value.to_string(),
    }
}

/// The value for the text in a text field, or what is wrong with it.
pub fn typed(setting: &Setting, text: &str) -> Result<Value, String> {
    if setting.kind != Kind::Number {
        return setting.check(&text.into());
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(setting.default.clone());
    }
    let value: Value = match (text.parse::<i64>(), text.parse::<f64>()) {
        (Ok(whole), _) => whole.into(),
        (_, Ok(number)) if number.is_finite() => number.into(),
        _ => return Err("has to be a number".to_owned()),
    };
    let steps_are_whole = setting.step.is_some_and(|step| step.fract() == 0.0);
    if steps_are_whole && !value.is_i64() {
        return Err("has to be a whole number".to_owned());
    }
    setting.check(&value)
}

/// Whether the window of [`crate::editor::value`] can change it.
pub fn is_edited(setting: &Setting) -> bool {
    matches!(setting.kind, Kind::String | Kind::List | Kind::Color)
}

/// As [`text_of`], for that window: a list has a line for each item.
pub fn lines_of(info: &SettingInfo, values: Option<&Values>) -> String {
    let value = values.and_then(|values| values.get(&info.key));
    let text = match value.unwrap_or(&info.setting.default) {
        Value::Array(items) => {
            let line = |item: &Value| {
                item.as_str()
                    .map_or_else(|| item.to_string(), str::to_owned)
            };
            items.iter().map(line).collect::<Vec<_>>().join("\n")
        }
        _ => text_of(info, values),
    };
    text.replace("\r\n", "\n")
}

/// The value for the text in that window, or what is wrong with it.
pub fn edited(setting: &Setting, text: &str) -> Result<Value, String> {
    let filled = |line: &&str| !line.trim().is_empty();
    let value: Value = match setting.kind {
        Kind::List => text.lines().filter(filled).collect(),
        Kind::Color => whole_colour(text.trim()).into(),
        Kind::String if !setting.multiline && text.contains('\n') => {
            let lines: Vec<_> = text.lines().filter(filled).collect();
            lines.join(" ").into()
        }
        _ => text.replace("\r\n", "\n").into(),
    };
    setting.check(&value)
}

/// `#rgb` as `#rrggbb`. All else stays as it is.
fn whole_colour(text: &str) -> String {
    match text.strip_prefix('#') {
        Some(digits) if digits.len() == 3 && digits.is_ascii() => {
            let twice = digits.chars().flat_map(|digit| [digit; 2]);
            std::iter::once('#').chain(twice).collect()
        }
        _ => text.to_owned(),
    }
}

/// The value after a click, or `None` if there is no other.
pub fn turned(setting: &Setting, now: &Value, turn: Turn) -> Option<Value> {
    let new = match (setting.kind, turn) {
        (Kind::Bool, Turn::Flip) => (!now.as_bool()?).into(),
        (Kind::Number, Turn::Up) => stepped(setting, now.as_f64()?, 1.0)?,
        (Kind::Number, Turn::Down) => stepped(setting, now.as_f64()?, -1.0)?,
        (Kind::Select, Turn::Pick(option)) => option.into(),
        (Kind::Select | Kind::Color, Turn::Up | Turn::Down) => {
            next(setting, now.as_str()?, turn == Turn::Up)?.into()
        }
        _ => return None,
    };
    (new != *now && setting.check(&new).is_ok()).then_some(new)
}

fn stepped(setting: &Setting, now: f64, direction: f64) -> Option<Value> {
    let decimals = |number: f64| {
        number
            .to_string()
            .split_once('.')
            .map_or(0, |(_, d)| d.len())
    };
    let step = setting.step.unwrap_or(1.0);
    let new = (now + direction * step)
        .min(setting.max.unwrap_or(f64::MAX))
        .max(setting.min.unwrap_or(f64::MIN));
    // Else 0.1 and 0.2 would make 0.30000000000000004.
    let mut most = decimals(now).max(decimals(step));
    for end in [setting.min, setting.max].into_iter().flatten() {
        if new == end {
            most = most.max(decimals(end));
        }
    }
    let new: f64 = format!("{new:.most$}").parse().ok()?;
    /// All whole numbers up to here are exact.
    const EXACT: f64 = (1_u64 << 53) as f64;
    Some(if new.fract() == 0.0 && new.abs() <= EXACT {
        (new as i64).into()
    } else {
        new.into()
    })
}

/// The option after or before this one, around the end too.
fn next(setting: &Setting, now: &str, up: bool) -> Option<String> {
    let options: Vec<&str> = if setting.kind == Kind::Color && setting.options.is_empty() {
        COLOURS.to_vec()
    } else {
        setting.options.iter().map(String::as_str).collect()
    };
    let last = options.len().checked_sub(1)?;
    let place = options.iter().position(|o| o.eq_ignore_ascii_case(now));
    let new = match (place, up) {
        (None, true) => 0,
        (None, false) => last,
        (Some(place), true) => (place + 1) % options.len(),
        (Some(place), false) => place.checked_sub(1).unwrap_or(last),
    };
    Some(options[new].to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn setting(json: Value) -> Setting {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn numbers_stay_in_their_range_and_exact() {
        let whole = setting(json!({"type":"number","label":"n","default":5,"min":1,"max":6}));
        assert_eq!(turned(&whole, &json!(5), Turn::Up), Some(json!(6)));
        assert_eq!(turned(&whole, &json!(6), Turn::Up), None);
        assert_eq!(turned(&whole, &json!(1.5), Turn::Down), Some(json!(1)));
        let part = setting(json!({"type":"number","label":"n","default":0,"step":0.1,"max":0.35}));
        assert_eq!(turned(&part, &json!(0.2), Turn::Up), Some(json!(0.3)));
        assert_eq!(turned(&part, &json!(0.3), Turn::Up), Some(json!(0.35)));
        assert_eq!(turned(&part, &json!(0.1), Turn::Down), Some(json!(0)));
        assert_eq!(turned(&part, &json!(0), Turn::Down), Some(json!(-0.1)));
        // One that nobody can meet is no reason to panic.
        let none = setting(json!({"type":"number","label":"n","default":0,"min":9,"max":1}));
        assert_eq!(turned(&none, &json!(0), Turn::Up), None);
    }

    #[test]
    fn a_typed_number_is_checked() {
        let size = setting(json!({"type":"number","label":"n","default":0,"min":0,"step":1}));
        assert_eq!(typed(&size, " 12 "), Ok(json!(12)));
        assert_eq!(typed(&size, ""), Ok(json!(0)));
        for wrong in ["-1", "1.5", "x", "inf", "1e30"] {
            assert!(typed(&size, wrong).is_err(), "{wrong}");
        }
        let any = setting(json!({"type":"number","label":"n","default":5}));
        assert_eq!(typed(&any, "1.5"), Ok(json!(1.5)));
        let text = setting(json!({"type":"string","label":"t","default":"a"}));
        assert_eq!(typed(&text, " b "), Ok(json!(" b ")));

        let info = SettingInfo {
            key: "n".into(),
            value: json!(5),
            setting: any,
        };
        let shows = |value: Value| text_of(&info, json!({ "n": value }).as_object());
        assert_eq!(text_of(&info, None), "");
        assert_eq!(shows(json!(5)), "");
        assert_eq!(shows(json!(7)), "7");
        // To be seen and put right.
        assert_eq!(shows(json!("seven")), "seven");
    }

    #[test]
    fn a_text_from_the_window_becomes_a_value() {
        let colour = setting(json!({"type":"color","label":"c","default":"#000000"}));
        assert_eq!(edited(&colour, " #1b1420\n"), Ok(json!("#1b1420")));
        assert_eq!(edited(&colour, "#aBc"), Ok(json!("#aaBBcc")));
        for wrong in [
            "", "red", "abc", "#ab", "#abcd", "#ggg", "#\u{e9}a", "#1b14200",
        ] {
            assert!(edited(&colour, wrong).is_err(), "{wrong}");
        }

        let list = setting(json!({"type":"list","label":"l","default":[]}));
        let items = edited(&list, "\n1\r\n  \n two words\n\n");
        assert_eq!(items, Ok(json!(["1", " two words"])));
        assert_eq!(edited(&list, "\n \n"), Ok(json!([])));

        let line = setting(json!({"type":"string","label":"s","default":""}));
        assert_eq!(edited(&line, " as typed "), Ok(json!(" as typed ")));
        assert_eq!(edited(&line, "a\r\n\nb\n"), Ok(json!("a b")));
        let lines = setting(json!({"type":"string","label":"s","default":"","multiline":true}));
        assert_eq!(edited(&lines, "a\r\n\nb\n"), Ok(json!("a\n\nb\n")));
    }

    #[test]
    fn the_window_shows_what_the_file_has() {
        let info = |setting: Value| SettingInfo {
            key: "k".into(),
            value: json!(null),
            setting: serde_json::from_value(setting).unwrap(),
        };
        let list = info(json!({"type":"list","label":"l","default":["a","b"]}));
        let of = |info, value: Value| lines_of(info, json!({ "k": value }).as_object());
        assert_eq!(lines_of(&list, None), "a\nb");
        assert_eq!(of(&list, json!(["x", 12])), "x\n12");
        // To be seen and put right.
        assert_eq!(of(&list, json!("x")), "x");
        let text = info(json!({"type":"string","label":"s","default":"","multiline":true}));
        assert_eq!(of(&text, json!("a\r\nb")), "a\nb");
    }

    #[test]
    fn options_go_round() {
        let select =
            setting(json!({"type":"select","label":"s","default":"a","options":["a","b","c"]}));
        assert_eq!(turned(&select, &json!("c"), Turn::Up), Some(json!("a")));
        assert_eq!(turned(&select, &json!("a"), Turn::Down), Some(json!("c")));
        assert_eq!(
            turned(&select, &json!("a"), Turn::Pick("b")),
            Some(json!("b"))
        );
        assert_eq!(turned(&select, &json!("a"), Turn::Pick("x")), None);
        let colour = setting(json!({"type":"color","label":"c","default":"#000000"}));
        assert_eq!(
            turned(&colour, &json!("#000000"), Turn::Up),
            Some(json!(COLOURS[0]))
        );
        assert!(COLOURS.iter().all(|c| colour.check(&json!(c)).is_ok()));
        let flag = setting(json!({"type":"bool","label":"b","default":true}));
        assert_eq!(turned(&flag, &json!(true), Turn::Flip), Some(json!(false)));
        assert_eq!(turned(&flag, &json!(true), Turn::Up), None);
    }
}
