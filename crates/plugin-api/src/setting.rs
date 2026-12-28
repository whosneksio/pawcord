//! What a user plugin lets the user set. The launcher checks values with it, and so does the page, which
//! shows and changes them.

use serde::{Deserialize, Serialize};

use crate::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bool,
    String,
    Number,
    Select,
    Color,
    /// Of texts.
    List,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub default: Value,
    /// For `string`.
    #[serde(default)]
    pub multiline: bool,
    /// For `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// How far one click on the page goes. Other values are fine too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// For `select` all there are, for `color` those that the page offers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

impl Setting {
    /// Whether the setting itself makes sense.
    pub fn validate(&self) -> Result<(), String> {
        let default = self
            .check(&self.default)
            .map_err(|error| format!("the default {error}"))?;
        // Scripts get the default as it is.
        if default != self.default {
            return Err(format!("the default {NO_LIST}"));
        }
        if self
            .step
            .is_some_and(|step| !(step.is_finite() && step > 0.0))
        {
            return Err("step has to be more than 0".to_owned());
        }
        if self.kind == Kind::Color {
            for option in &self.options {
                colour(option).ok_or_else(|| format!("the option {option:?} {NO_COLOUR}"))?;
            }
        }
        Ok(())
    }

    /// The value as scripts get it. An error goes behind the setting's name.
    pub fn check(&self, value: &Value) -> Result<Value, String> {
        let text = || value.as_str().ok_or("has to be text");
        match self.kind {
            Kind::Bool => drop(value.as_bool().ok_or("has to be true or false")?),
            Kind::String => drop(text()?),
            Kind::Number => {
                let number = value.as_f64().ok_or("has to be a number")?;
                if let Some(min) = self.min.filter(|min| number < *min) {
                    return Err(format!("is less than {min}"));
                }
                if let Some(max) = self.max.filter(|max| number > *max) {
                    return Err(format!("is more than {max}"));
                }
            }
            Kind::Select => {
                let text = text()?;
                if !self.options.iter().any(|option| option == text) {
                    return Err(format!("has to be one of: {}", self.options.join(", ")));
                }
            }
            Kind::Color => drop(colour(text()?).ok_or(NO_COLOUR)?),
            Kind::List => {
                let items = value.as_array().ok_or(NO_LIST)?;
                return items.iter().map(item).collect();
            }
        }
        Ok(value.clone())
    }
}

const NO_LIST: &str = "has to be a list of texts, such as [\"a\", \"b\"]";

/// A whole number is fine too: ids are easily written without quotes.
fn item(value: &Value) -> Result<Value, String> {
    match value {
        Value::String(_) => Ok(value.clone()),
        Value::Number(number) if number.is_i64() || number.is_u64() => {
            Ok(number.to_string().into())
        }
        _ => Err(NO_LIST.to_owned()),
    }
}

const NO_COLOUR: &str = "has to be a colour such as #1b1420";

/// `#rrggbb` as a number.
pub fn colour(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    let valid = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then(|| u32::from_str_radix(digits, 16).ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_has_to_make_sense() {
        let setting = |json: &str| serde_json::from_str::<Setting>(json).unwrap().validate();
        assert!(setting(r#"{"type":"number","label":"x","default":1,"step":0.5}"#).is_ok());
        for (bad, says) in [
            (
                r#"{"type":"number","label":"x","default":1,"step":0}"#,
                "step",
            ),
            (r#"{"type":"bool","label":"x","default":1}"#, "the default"),
            (
                r##"{"type":"color","label":"x","default":"#aabbcc","options":["red"]}"##,
                "red",
            ),
        ] {
            assert!(setting(bad).unwrap_err().contains(says), "{bad}");
        }
        assert!(setting(r#"{"type":"list","label":"x","default":[1]}"#).is_err());
        let list: Setting =
            serde_json::from_str(r#"{"type":"list","label":"x","default":["a"]}"#).unwrap();
        assert!(list.validate().is_ok());
        let ids = serde_json::json!(["a", 1234567890123456789_i64]);
        assert_eq!(
            list.check(&ids).unwrap(),
            serde_json::json!(["a", "1234567890123456789"])
        );
        for bad in ["\"a\"", "[1.5]", "[[]]"] {
            assert!(list.check(&serde_json::from_str(bad).unwrap()).is_err());
        }
        assert_eq!(colour("#1b1420"), Some(0x1b1420));
        assert_eq!(colour("#+b1420"), None);
    }
}
