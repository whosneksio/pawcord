//! What a click on the settings of a user plugin changes. Plain data, as [`crate::tabs`].

use pawcord_plugin_api::Value;
use pawcord_plugin_api::page::SettingInfo;
use pawcord_plugin_api::setting::{Kind, Setting};

/// The values of one plugin in `config.toml`.
pub type Values = serde_json::Map<String, Value>;

/// A place where a value of the user's goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub plugin: &'static str,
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
