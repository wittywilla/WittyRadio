// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The settings an administrator leaves (settings.json), and who is asking.

use serde_json::Value;
use std::collections::BTreeMap;
use witty::module::Person;

/// What an administrator set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// The station directory may be searched and asked about stations (default on).
    pub directory: bool,
    /// Stations are tried now and then in the background (default off).
    pub checks: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { directory: true, checks: false }
    }
}

/// A switch, however it was written: true, 1, "1", "on".
fn flag(values: &BTreeMap<String, Value>, key: &str, def: bool) -> bool {
    match values.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|n| n != 0),
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"),
        _ => def,
    }
}

impl Settings {
    /// The settings from the host's `values`.
    pub fn from_values(values: &BTreeMap<String, Value>) -> Self {
        Self { directory: flag(values, "radioDirectory", true), checks: flag(values, "radioChecks", false) }
    }
}

/// Who is asking.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Who {
    /// The person's id, any text the server gives them; empty is nobody.
    pub id: String,
    /// An administrator.
    pub admin: bool,
}

impl Who {
    /// Who a host call says is asking.
    pub fn of(p: &Person) -> Self {
        Self { id: p.id.clone(), admin: p.admin }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_directory_is_on_and_checks_are_off_until_said_otherwise() {
        let none = Settings::from_values(&BTreeMap::new());
        assert_eq!(none, Settings { directory: true, checks: false });
        let set: BTreeMap<String, Value> = [("radioDirectory".to_owned(), json!(false)), ("radioChecks".to_owned(), json!("1"))].into();
        assert_eq!(Settings::from_values(&set), Settings { directory: false, checks: true });
        let nums: BTreeMap<String, Value> = [("radioDirectory".to_owned(), json!(0)), ("radioChecks".to_owned(), json!(1))].into();
        assert_eq!(Settings::from_values(&nums), Settings { directory: false, checks: true });
    }
}
