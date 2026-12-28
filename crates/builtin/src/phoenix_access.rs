use std::time::{SystemTime, UNIX_EPOCH};

use http::Method;
use pawcord_plugin_api::{
    ApiRequest, DispatchEvent, GatewayAction, HttpAction, Interests, Plugin, Route, Value,
    async_trait,
};
use serde::Deserialize;
use serde_json::json;

/// Tells Phoenix that this account may use it, when Discord's rollout has not reached the account yet.
/// Only the local answer changes, and an account Discord let in is left alone.
///
/// Phoenix asks two experiments, app access and rollout, and either opens it with variant 1. Discord
/// sends them as `{"assignments": {"1": {user: {"assignments": [[hash, variant, flags, ..], ..]}}}}`,
/// where the hash is murmur3 of a name that starts with the month the experiment began in.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PhoenixAccess {}

/// The experiments of users, not of installations or servers.
const USER_UNIT: &str = "1";
const OPEN: u64 = 1;
/// The assignment only says that the account could be in the experiment.
const ELIGIBLE_ONLY: u64 = 8;
/// November 2026, when the first of these experiments began, counted in months.
const FIRST_MONTH: i64 = 2026 * 12 + 10;

#[async_trait]
impl Plugin for PhoenixAccess {
    fn name(&self) -> &'static str {
        "PhoenixAccess"
    }

    fn interests(&self) -> Interests {
        Interests {
            responses: vec![Route::new(Method::GET, "/apex/experiments")],
            events: vec!["READY"],
            ..Interests::default()
        }
    }

    async fn on_response(&self, _: &ApiRequest, body: &mut Value) -> HttpAction {
        if open(body, this_month()) {
            HttpAction::Modify
        } else {
            HttpAction::Allow
        }
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        let answer = event.data.get_mut("apex_experiments");
        let changed = answer.is_some_and(|answer| open(answer, this_month()));
        if changed {
            GatewayAction::Modify
        } else {
            GatewayAction::Allow
        }
    }
}

/// True if it changed anything.
fn open(answer: &mut Value, month: i64) -> bool {
    let users = answer
        .get_mut("assignments")
        .and_then(|units| units.get_mut(USER_UNIT));
    let Some(users) = users.and_then(Value::as_object_mut) else {
        return false;
    };
    let mut changed = false;
    for user in users.values_mut() {
        if let Some(Value::Array(assignments)) = user.get_mut("assignments") {
            changed |= open_for(assignments, month);
        }
    }
    changed
}

fn open_for(assignments: &mut Vec<Value>, month: i64) -> bool {
    let names = |kind: &str, suffixes: &[&str]| -> Vec<u64> {
        // Phoenix ignores hashes it doesn't know, so every month up to now can be named.
        (FIRST_MONTH..=month)
            .flat_map(|m| {
                suffixes.iter().map(move |suffix| {
                    let name = format!("{}-{:02}-phoenix-{kind}{suffix}", m / 12, m % 12 + 1);
                    u64::from(murmur3(name.as_bytes()))
                })
            })
            .collect()
    };
    let variant = |hash: u64| {
        let entry = assignments
            .iter()
            .find(|entry| entry[0].as_u64() == Some(hash))?;
        let eligible_only = entry[2].as_u64().unwrap_or(0) & ELIGIBLE_ONLY != 0;
        entry[1].as_u64().filter(|_| !eligible_only)
    };
    // The newest month Discord has decided counts.
    let access = names("app-access", &["-desktop"]);
    let rollout = names("rollout", &["-desktop"]);
    let decided = access
        .iter()
        .zip(&rollout)
        .rev()
        .map(|(access, rollout)| [variant(*access), variant(*rollout)])
        .find(|both| both.iter().any(Option::is_some));
    if decided.is_some_and(|both| both.contains(&Some(OPEN))) {
        tracing::info!("this account has Phoenix from Discord, nothing changed");
        return false;
    }
    let hashes = names("app-access", &["", "-desktop"]);
    for &hash in &hashes {
        match assignments
            .iter_mut()
            .find(|entry| entry[0].as_u64() == Some(hash))
        {
            Some(Value::Array(entry)) if entry.len() >= 3 => {
                entry[1] = json!(OPEN);
                entry[2] = json!(0);
            }
            Some(entry) => *entry = json!([hash, OPEN, 0, 0]),
            None => assignments.push(json!([hash, OPEN, 0, 0])),
        }
    }
    tracing::info!("this account has no Phoenix from Discord yet, opened it locally");
    !hashes.is_empty()
}

/// The current month, counted from year 0.
fn this_month() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    month_of_day((seconds / 86_400) as i64)
}

/// Days since 1970 to months, by Howard Hinnant's civil_from_days.
fn month_of_day(days: i64) -> i64 {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day = shifted.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let of_year = day - (365 * year + year / 4 - year / 100);
    // Counted from March, so that the leap day comes last.
    let from_march = (5 * of_year + 2) / 153;
    (era * 400 + year) * 12 + from_march + 2
}

/// The 32-bit version with seed 0.
fn murmur3(data: &[u8]) -> u32 {
    fn scramble(block: u32) -> u32 {
        block
            .wrapping_mul(0xcc9e_2d51)
            .rotate_left(15)
            .wrapping_mul(0x1b87_3593)
    }
    let mut hash = 0u32;
    let (blocks, rest) = data.as_chunks();
    for block in blocks {
        hash ^= scramble(u32::from_le_bytes(*block));
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    let tail = rest
        .iter()
        .rev()
        .fold(0, |tail, &byte| tail << 8 | u32::from(byte));
    hash ^= scramble(tail) ^ data.len() as u32;
    hash = (hash ^ hash >> 16).wrapping_mul(0x85eb_ca6b);
    hash = (hash ^ hash >> 13).wrapping_mul(0xc2b2_ae35);
    hash ^ hash >> 16
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECEMBER_2026: i64 = 2026 * 12 + 11;

    fn answer(assignments: Value) -> Value {
        json!({ "assignments": { "1": { "42": { "assignments": assignments } } } })
    }

    fn hash(name: &str) -> u64 {
        u64::from(murmur3(name.as_bytes()))
    }

    #[test]
    fn murmur3_reference_values() {
        assert_eq!(murmur3(b""), 0);
        assert_eq!(murmur3(b"test"), 0xba6b_d213);
        assert_eq!(murmur3(b"Hello, world!"), 0xc036_3e43);
        assert_eq!(
            murmur3(b"The quick brown fox jumps over the lazy dog"),
            0x2e4f_f723
        );
    }

    #[test]
    fn months() {
        assert_eq!(month_of_day(0), 1970 * 12);
        assert_eq!(month_of_day(31), 1970 * 12 + 1);
        assert_eq!(month_of_day(19_782), 2024 * 12 + 1); // 29 February 2024
        assert_eq!(month_of_day(19_783), 2024 * 12 + 2);
        assert_eq!(month_of_day(20_788), DECEMBER_2026);
        assert_eq!(month_of_day(20_787), DECEMBER_2026 - 1);
    }

    #[test]
    fn opens_only_accounts_without_access() {
        let access = hash("2026-12-phoenix-app-access-desktop");
        for before in [
            json!([]),
            json!([[access, 0, 0, 0]]),
            json!([[access, 1, 8, 0]]),
        ] {
            let mut body = answer(before);
            assert!(open(&mut body, DECEMBER_2026));
            let list = body["assignments"]["1"]["42"]["assignments"]
                .as_array()
                .unwrap();
            let entry = list.iter().find(|entry| entry[0] == access).unwrap();
            assert_eq!((&entry[1], &entry[2]), (&json!(1), &json!(0)));
        }
        for name in [
            "2026-12-phoenix-app-access-desktop",
            "2026-11-phoenix-rollout-desktop",
        ] {
            let mut body = answer(json!([[hash(name), 1, 0, 0]]));
            let before = body.clone();
            assert!(!open(&mut body, DECEMBER_2026));
            assert_eq!(body, before);
        }
    }

    #[test]
    fn other_shapes_are_left_alone() {
        for mut body in [
            json!(null),
            json!([]),
            json!({"assignments": 5}),
            answer(json!("x")),
        ] {
            let before = body.clone();
            assert!(!open(&mut body, DECEMBER_2026));
            assert_eq!(body, before);
        }
    }
}
