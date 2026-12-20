//! A car command and its outcome in plain words, for the audit log: the same names and reasons as on the Controls tab
//! (`ui/shared/carcommands.js`; a test keeps the names the same). The wire's own code stands at the end in brackets.

use serde_json::{Map, Value};

/// What a verb is called.
const NAMES: &[(&str, &str)] = &[
    ("wake", "Wake the car"),
    ("lock", "Lock"),
    ("unlock", "Unlock"),
    ("auto-secure", "Close and lock"),
    ("remote-start", "Allow driving without a key"),
    ("frunk-open", "Open the frunk"),
    ("trunk-open", "Open the trunk"),
    ("trunk-close", "Close the trunk"),
    ("trunk-stop", "Stop the trunk"),
    ("door-open", "Open a door"),
    ("door-close", "Close a door"),
    ("windows-vent", "Open the windows a little"),
    ("windows-close", "Close the windows"),
    ("homelink", "Press the garage door button"),
    ("charge-port-open", "Open the charge port"),
    ("charge-port-close", "Close the charge port"),
    ("charge-cable-unlatch", "Release the charge cable"),
    ("charge-start", "Start charging"),
    ("charge-stop", "Stop charging"),
    ("set-charge-limit", "Set the charge limit"),
    ("set-charging-amps", "Set the charging current"),
    ("climate-on", "Turn climate on"),
    ("climate-off", "Turn climate off"),
    ("climate-set-temp", "Set the temperature"),
    ("sentry-on", "Turn Sentry Mode on"),
    ("sentry-off", "Turn Sentry Mode off"),
    ("honk", "Honk the horn"),
    ("flash", "Flash the lights"),
    ("media-toggle", "Play or pause"),
    ("media-next", "Next track"),
    ("media-prev", "Previous track"),
    ("media-fav-next", "Next favorite"),
    ("media-fav-prev", "Previous favorite"),
    ("volume", "Change the volume"),
    ("speed-limit-set", "Set the speed limit"),
    ("speed-limit-activate", "Turn speed limit mode on"),
    ("speed-limit-deactivate", "Turn speed limit mode off"),
    ("speed-limit-clear-pin", "Remove the speed limit PIN"),
    ("valet-reset-pin", "Remove the valet PIN"),
    ("pin-to-drive-reset", "Remove the PIN to drive"),
    ("sw-update-schedule", "Install the software update"),
    ("sw-update-cancel", "Cancel the software update"),
    ("set-vehicle-name", "Rename"),
    ("key-add", "Add a car key"),
    ("key-remove", "Remove a car key"),
    ("key-temporary", "Add a car key for a time"),
    ("sched-add", "Add a schedule"),
    ("sched-edit", "Change a schedule"),
    ("sched-delete", "Delete a schedule"),
    ("warmup-set", "Change automatic warm-up"),
    ("warmup-test-start", "Start heating the battery"),
    ("warmup-test-stop", "Stop heating the battery"),
    ("ping", "Check the link"),
    ("cancel", "Cancel commands"),
    ("rotate-key", "Change the command key"),
    ("seat-heater", "Change seat heating"),
    ("seat-cooler", "Change seat cooling"),
    ("auto-seat-climate", "Change automatic seat climate"),
    ("climate-keeper", "Change keeping climate on"),
    ("cabin-overheat", "Change cabin overheat protection"),
    ("cop-temp", "Change the cabin overheat temperature"),
];

/// What is turned on or off.
const ON_OFF: &[(&str, &str)] = &[
    ("defrost-max", "defrost"),
    ("battery-precondition", "battery preconditioning"),
    ("steering-heater", "steering wheel heating"),
    ("bioweapon-mode", "Bioweapon Defense Mode"),
    ("guest-mode", "guest mode"),
    ("keep-accessory", "accessory power"),
    ("low-power-mode", "low power mode"),
    ("valet-mode", "valet mode"),
    ("pin-to-drive", "PIN to drive"),
];

const SEATS: &[(&str, &str)] = &[
    ("fl", "front left"),
    ("fr", "front right"),
    ("rl", "rear left"),
    ("rc", "rear middle"),
    ("rr", "rear right"),
    ("3l", "third row left"),
    ("3r", "third row right"),
];

/// Why the Sentry USB, or this server, did not do a command (docs/car-control.md, D.6), as the end of a sentence.
const WHY: &[(&str, &str)] = &[
    ("car_refused", "the car refused it"),
    ("not_in_park", "the car was not in Park"),
    ("gear_unknown", "the Sentry USB could not tell whether the car was in Park"),
    ("precondition", "it was not possible then"),
    ("control_off", "control was off on the Sentry USB"),
    ("pi_control_off", "control was off on the Sentry USB"),
    ("group_off", "this kind of command was turned off on the Sentry USB"),
    ("ble_down", "the Sentry USB had no Bluetooth link to the car"),
    ("no_session", "the Sentry USB could not connect to the car, or has no key to it"),
    ("wake_failed", "the car did not wake up"),
    ("timeout", "the car did not answer the Sentry USB in time"),
    ("ble_error", "the Bluetooth link to the car failed"),
    ("internal", "the Sentry USB had a problem"),
    ("expired", "its time was over before it could run"),
    ("cancelled", "it was cancelled"),
    ("car_code_needed", "the Sentry USB asks for the car code"),
    ("car_code_wrong", "the car code was wrong"),
    ("car_code_locked", "there were too many wrong car codes"),
    ("rate_limited", "the limit of the Sentry USB was reached"),
    ("busy", "the Sentry USB was busy with another command"),
    ("clock_unsynced", "the clock of the Sentry USB was not set yet"),
    ("clock_skew", "the clocks of the server and the Sentry USB were too far apart"),
    ("changed_on_pi", "it had changed on the Sentry USB or in the car meanwhile"),
    ("tier_too_low", "Sentry Mate and the Sentry USB do not fit together: update both"),
    ("unknown_verb", "this version of the Sentry USB does not know it"),
    ("blocked_verb", "the Sentry USB never does this"),
    ("bad_args", "the Sentry USB could not read it: update Sentry Mate and the Sentry USB"),
    ("duplicate_of", "the same command had been taken a moment before"),
    ("waited_too_long", "another command took too long, so it was not sent"),
    ("server_restarted", "Sentry Mate was restarted before it could be sent"),
    ("bad_signature", "a message with a wrong signature has to be looked at first"),
    ("pending_unknown", "the same command before it got no answer"),
    ("server_clock", "the clock of the server was not set"),
    ("other", "the Sentry USB gave a reason Sentry Mate does not know"),
];

fn of<'a>(list: &[(&str, &'a str)], k: &str) -> Option<&'a str> {
    list.iter().find(|(x, _)| *x == k).map(|(_, w)| *w)
}

fn first_up(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// What a command does: "Set the charge limit to 80%". `args` as they are kept (no PIN, D.2).
pub fn name(verb: &str, args: &Map<String, Value>) -> String {
    let text = |k: &str| args.get(k).and_then(Value::as_str);
    let num = |k: &str| args.get(k).and_then(Value::as_f64);
    let on = || args.get("on").and_then(Value::as_bool);
    let plain = || of(NAMES, verb).map_or_else(|| first_up(&verb.replace('-', " ")), str::to_string);
    if let Some(what) = of(ON_OFF, verb) {
        return match on() {
            Some(on) => format!("Turn {what} {}", if on { "on" } else { "off" }),
            None => format!("Change {what}"),
        };
    }
    let seat = || text("seat").and_then(|s| of(SEATS, s));
    let level = || ["off", "low", "medium", "high"].get(num("level")? as usize).copied();
    let said = match verb {
        "set-charge-limit" => num("pct").map(|v| format!("Set the charge limit to {v}%")),
        "set-charging-amps" => num("amps").map(|v| format!("Set the charging current to {v} A")),
        "climate-set-temp" => num("driver_dc").map(|v| format!("Set the temperature to {:.1} \u{b0}C", v / 10.0)),
        "speed-limit-set" => num("mph").map(|v| format!("Set the speed limit to {v} mph")),
        "seat-heater" => seat().zip(level()).map(|(s, l)| first_up(&format!("{s} seat heating: {l}"))),
        "seat-cooler" => seat().zip(level()).map(|(s, l)| first_up(&format!("{s} seat cooling: {l}"))),
        "auto-seat-climate" => seat()
            .zip(on())
            .map(|(s, on)| first_up(&format!("{s} seat: automatic climate {}", if on { "on" } else { "off" }))),
        "climate-keeper" => match text("mode") {
            Some("off") => Some("Turn off keeping climate on".to_string()),
            Some("keep") => Some("Keep climate on".to_string()),
            Some("dog") => Some("Turn Dog Mode on".to_string()),
            Some("camp") => Some("Turn Camp Mode on".to_string()),
            _ => None,
        },
        "cabin-overheat" => on().map(|on| {
            let fan = args.get("fan_only") == Some(&Value::Bool(true));
            let how = if !on {
                "off"
            } else if fan {
                "on (fan only)"
            } else {
                "on"
            };
            format!("Turn cabin overheat protection {how}")
        }),
        "cop-temp" => text("level").map(|l| format!("Cabin overheat protection: {l}")),
        "door-open" | "door-close" => text("door").map(|d| {
            let how = if verb == "door-open" { "Open" } else { "Close" };
            format!("{how} the {} door", d.replace('_', " "))
        }),
        "tonneau" => Some(match text("action") {
            Some("open") => "Open the bed cover".to_string(),
            Some("close") => "Close the bed cover".to_string(),
            Some("stop") => "Stop the bed cover".to_string(),
            _ => "Move the bed cover".to_string(),
        }),
        "sunroof" => Some(match text("action") {
            Some("vent") => "Vent the sunroof".to_string(),
            Some("open") => "Open the sunroof".to_string(),
            Some("close") => "Close the sunroof".to_string(),
            _ => "Move the sunroof".to_string(),
        }),
        "volume" => match (num("delta"), num("abs_x10")) {
            (Some(d), _) => Some(format!("Turn the volume {}", if d > 0.0 { "up" } else { "down" })),
            (_, Some(v)) => Some(format!("Set the volume to {:.1}", v / 10.0)),
            _ => None,
        },
        "set-vehicle-name" => text("name").map(|n| format!("Rename to \"{n}\"")),
        _ => None,
    };
    said.unwrap_or_else(plain)
}

/// Whether the Sentry USB says of a command that did not end `done` that the car may have done it all the same: words of
/// the contract (docs/car-control.md, I.5), with every status.
pub fn may_have_happened(msg: &str) -> bool {
    msg.to_lowercase().contains("it may have happened")
}

/// Why a command was not done: "the car was not in Park (not_in_park)".
pub fn why(code: &str) -> String {
    match of(WHY, code.split(':').next().unwrap_or(code)) {
        Some(w) => format!("{w} ({code})"),
        None => format!("({code})"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use carlink::registry::VERBS;
    use serde_json::json;

    fn said(verb: &str, args: Value) -> String {
        name(verb, args.as_object().unwrap())
    }

    #[test]
    fn a_command_is_told_as_on_the_controls_tab() {
        let page = include_str!("../../../../ui/shared/carcommands.js");
        for (verb, what) in NAMES.iter().filter(|(v, _)| *v != "cancel") {
            assert!(page.contains(&format!("'{what}'")), "{verb}: the page has no '{what}'");
        }
        for (verb, what) in ON_OFF {
            assert!(page.contains(&format!("'{what}'")), "{verb}: the page has no '{what}'");
        }
        assert_eq!(said("set-charge-limit", json!({ "pct": 80 })), "Set the charge limit to 80%");
        assert_eq!(said("climate-set-temp", json!({ "driver_dc": 215 })), "Set the temperature to 21.5 \u{b0}C");
        assert_eq!(said("valet-mode", json!({ "on": false })), "Turn valet mode off");
        assert_eq!(said("seat-heater", json!({ "seat": "rc", "level": 2 })), "Rear middle seat heating: medium");
        assert_eq!(said("door-open", json!({ "door": "driver_front" })), "Open the driver front door");
        assert_eq!(said("volume", json!({ "delta": -1 })), "Turn the volume down");
        assert_eq!(said("a-later-verb", json!({})), "A later verb");
    }

    #[test]
    fn every_command_and_every_code_has_its_words() {
        for v in VERBS.iter().filter(|v| !v.internal && !["log-sync", "log-push-now"].contains(&v.name)) {
            let known = of(NAMES, v.name).or(of(ON_OFF, v.name)).is_some() || ["tonneau", "sunroof"].contains(&v.name);
            assert!(known, "{}", v.name);
        }
        for status in ["refused", "failed", "expired", "cancelled"] {
            for code in carlink::msg::codes_of(status) {
                assert!(of(WHY, code).is_some(), "{status} {code}");
            }
        }
        assert_eq!(why("not_in_park"), "the car was not in Park (not_in_park)");
        assert!(why("duplicate_of:01J").ends_with("a moment before (duplicate_of:01J)"));
        assert_eq!(why("a_later_code"), "(a_later_code)");
    }
}
