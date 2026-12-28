//! What a plugin must never see: whatever logs in as the user.
//!
//! In JSON a secret is replaced by a marker. The plugin may keep the marker where it is, or delete it, but
//! an edit that has a marker anywhere else is refused.
//!
//! A plugin with unsafe access goes past all of this. Whoever calls these functions decides that.

use http::HeaderMap;
use http::header::{self, HeaderName};
use pawcord_plugin_api::Value;
use serde_json::Map;

/// Requests about logging in, with all below them.
const PRIVATE: [&str; 9] = [
    "/auth",
    "/login",
    "/mfa",
    "/oauth2",
    "/users/@me/billing",
    "/users/@me/connections",
    "/users/@me/mfa",
    "/users/@me/remote-auth",
    "/users/@me/devices",
];

pub fn is_private_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    // Escapes could hide one of the names.
    let odd = path.contains("//") || path.contains("/.") || path.contains("%2f");
    odd || PRIVATE.iter().any(|private| {
        path.strip_prefix(private)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The token is in IDENTIFY and RESUME. A changed heartbeat would only end the connection.
pub fn is_session_op(op: u64) -> bool {
    matches!(op, 1 | 2 | 6)
}

pub fn is_session_event(name: &str) -> bool {
    matches!(name, "READY" | "READY_SUPPLEMENTAL" | "RESUMED")
}

/// Headers a plugin may see and set. Every other one could be, or become, a secret.
const OPEN_HEADERS: [HeaderName; 9] = [
    header::ACCEPT,
    header::ACCEPT_LANGUAGE,
    header::CONTENT_TYPE,
    header::USER_AGENT,
    HeaderName::from_static("x-audit-log-reason"),
    HeaderName::from_static("x-context-properties"),
    HeaderName::from_static("x-debug-options"),
    HeaderName::from_static("x-discord-locale"),
    HeaderName::from_static("x-discord-timezone"),
];

pub fn is_open_header(name: &HeaderName) -> bool {
    OPEN_HEADERS.contains(name)
}

pub fn open_headers(headers: &HeaderMap) -> Map<String, Value> {
    headers
        .iter()
        .filter(|(name, value)| is_open_header(name) && !value.is_sensitive())
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.into())))
        .collect()
}

/// All of them, for plugins with unsafe access. HTTP/2 may split a header over several lines.
pub fn all_headers(headers: &HeaderMap) -> Map<String, Value> {
    headers
        .keys()
        .filter_map(|name| {
            let lines: Vec<&str> = headers
                .get_all(name)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .collect();
            let between = if name == header::COOKIE { "; " } else { ", " };
            (!lines.is_empty()).then(|| (name.to_string(), lines.join(between).into()))
        })
        .collect()
}

/// The path without the tokens of webhooks and interactions.
pub fn open_path(path: &str) -> String {
    let mut parts: Vec<&str> = path.split('/').collect();
    let with_token = matches!(parts.get(1), Some(&"webhooks" | &"interactions"));
    for (index, part) in parts.iter_mut().enumerate() {
        if (with_token && index == 3) || part.len() > 60 {
            *part = "[redacted]";
        }
    }
    parts.join("/")
}

pub fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["token", "password", "secret", "captcha"]
        .iter()
        .any(|word| key.contains(word))
        || matches!(
            key.as_str(),
            "session_id" | "ticket" | "backup_codes" | "authorization" | "cookie" | "mfa_code"
        )
}

pub fn has_secret_query(query: &str) -> bool {
    query
        .split('&')
        .any(|pair| is_secret_key(pair.split('=').next().unwrap_or_default()))
}

const MARK: &str = "[redacted:";

/// What was taken out: where, and what.
#[derive(Debug, Default)]
pub struct Taken(Vec<(String, Value)>);

/// Takes the secrets out.
pub fn redact(value: &mut Value) -> Taken {
    let mut taken = Taken::default();
    walk(value, &mut String::new(), &mut |key, path, value| {
        if is_secret_key(key) && !value.is_null() && !value.is_boolean() {
            let mark = format!("{MARK}{}]", taken.0.len());
            taken
                .0
                .push((path.to_owned(), std::mem::replace(value, mark.into())));
        }
    });
    taken
}

/// Puts them back.
pub fn restore(value: &mut Value, taken: Taken) -> Result<(), String> {
    if taken.0.is_empty() {
        return Ok(());
    }
    let mut taken: Vec<_> = taken.0.into_iter().map(Some).collect();
    walk(value, &mut String::new(), &mut |_, path, value| {
        let number = value
            .as_str()
            .and_then(|text| text.strip_prefix(MARK)?.strip_suffix(']')?.parse().ok());
        if let Some(secret) = number.and_then(|number: usize| taken.get_mut(number))
            && let Some((_, secret)) = secret.take_if(|(place, _)| place == path)
        {
            *value = secret;
        }
    });
    let mut moved = false;
    texts(value, &mut |text| moved |= text.contains(MARK));
    if moved {
        return Err("a [redacted] value has to stay where it was".to_owned());
    }
    Ok(())
}

type Visit<'a> = dyn FnMut(&str, &str, &mut Value) + 'a;

/// Calls `visit` with the key and the path of each member. What it puts in is walked too, but holds
/// nothing to find.
fn walk(value: &mut Value, path: &mut String, visit: &mut Visit) {
    let length = path.len();
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                path.push('/');
                path.push_str(key);
                visit(key, path, member);
                walk(member, path, visit);
                path.truncate(length);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                path.push_str(&format!("/{index}"));
                walk(item, path, visit);
                path.truncate(length);
            }
        }
        _ => {}
    }
}

fn texts(value: &Value, visit: &mut dyn FnMut(&str)) {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => items.iter().for_each(|item| texts(item, visit)),
        Value::Object(members) => members.iter().for_each(|(key, member)| {
            visit(key);
            texts(member, visit);
        }),
        _ => {}
    }
}

/// JavaScript has only floating point numbers. Where the plugin left one alone, this puts back the exact
/// one.
pub fn keep_numbers(before: &Value, after: &mut Value) {
    match (before, after) {
        (Value::Number(before), Value::Number(after)) if before.as_f64() == after.as_f64() => {
            *after = before.clone();
        }
        (Value::Array(before), Value::Array(after)) => {
            for (before, after) in before.iter().zip(after) {
                keep_numbers(before, after);
            }
        }
        (Value::Object(before), Value::Object(after)) => {
            for (key, after) in after {
                if let Some(before) = before.get(key) {
                    keep_numbers(before, after);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;
    use serde_json::json;

    use super::*;

    #[test]
    fn paths() {
        for private in [
            "/auth/login",
            "/AUTH",
            "/users/@me/mfa/totp",
            "/x//auth",
            "/x%2Fauth",
        ] {
            assert!(is_private_path(private), "{private}");
        }
        for open in [
            "/authors",
            "/channels/1/messages",
            "/users/@me",
            "/channels/*/messages/**",
        ] {
            assert!(!is_private_path(open), "{open}");
        }
        assert_eq!(
            open_path("/webhooks/1/abc/messages"),
            "/webhooks/1/[redacted]/messages"
        );
        assert_eq!(open_path("/channels/1/messages"), "/channels/1/messages");
        assert!(has_secret_query("a=1&token=x"));
        assert!(!has_secret_query("limit=50&before=1"));
    }

    #[test]
    fn headers() {
        let mut headers = HeaderMap::new();
        for name in [
            "authorization",
            "cookie",
            "x-super-properties",
            "x-fingerprint",
            "x-new",
            "accept",
        ] {
            headers.insert(name, HeaderValue::from_static("v"));
        }
        assert_eq!(
            Value::Object(open_headers(&headers)),
            json!({ "accept": "v" })
        );
    }

    #[test]
    fn secrets_leave_and_come_back() {
        let original = json!({
            "content": "hi", "token": "T", "list": [{ "session_id": "S", "n": 1 }],
            "nested": { "password": { "deep": "P" }, "access_token": null }
        });
        let mut value = original.clone();
        let taken = redact(&mut value);
        let seen = value.to_string();
        for secret in ["\"T\"", "\"S\"", "\"P\""] {
            assert!(!seen.contains(secret), "{seen}");
        }
        restore(&mut value, taken).unwrap();
        assert_eq!(value, original);
    }

    #[test]
    fn secrets_can_be_deleted_but_not_moved() {
        let original = json!({ "token": "T", "content": "hi" });
        let edited = |edit: fn(&mut Value)| {
            let mut value = original.clone();
            let taken = redact(&mut value);
            edit(&mut value);
            restore(&mut value, taken).map(|()| value)
        };
        assert_eq!(
            edited(|value| *value = json!({ "content": "x" })).unwrap(),
            json!({ "content": "x" })
        );
        assert!(edited(|value| value["content"] = value["token"].clone()).is_err());
        assert!(edited(|value| *value = json!({ "a": { "token": value["token"] } })).is_err());
        assert!(edited(|value| value["content"] = format!("x{}", value["token"]).into()).is_err());
    }

    #[test]
    fn exact_numbers_survive() {
        let before: Value =
            serde_json::from_str(r#"{"a":9007199254740993,"b":1.0,"c":3}"#).unwrap();
        let mut after: Value =
            serde_json::from_str(r#"{"a":9007199254740992,"b":1,"c":4}"#).unwrap();
        keep_numbers(&before, &mut after);
        assert_eq!(after.to_string(), r#"{"a":9007199254740993,"b":1.0,"c":4}"#);
    }
}
