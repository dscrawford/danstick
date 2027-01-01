//! The state event, round-tripped against what the Python emits.

use std::path::Path;

use danstick_core::state::{PlayerState, StateEvent};
use serde_json::{json, Value};

fn corpus(name: &str) -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/corpus/{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the corpus is JSON")
}

/// Every key on the left is present on the right with the same value; added keys break no client.
fn carries_everything_in(ours: &Value, want: &Value, path: &str) {
    match want {
        Value::Object(fields) => {
            let ours = ours
                .as_object()
                .unwrap_or_else(|| panic!("{path}: an object became {ours}"));
            for (key, value) in fields {
                let mine = ours
                    .get(key)
                    .unwrap_or_else(|| panic!("{path}.{key} is gone"));
                carries_everything_in(mine, value, &format!("{path}.{key}"));
            }
        }
        Value::Array(items) => {
            let ours = ours
                .as_array()
                .unwrap_or_else(|| panic!("{path}: an array became {ours}"));
            assert_eq!(ours.len(), items.len(), "{path}: length changed");
            for (at, value) in items.iter().enumerate() {
                carries_everything_in(&ours[at], value, &format!("{path}[{at}]"));
            }
        }
        _ => assert_eq!(ours, want, "{path}"),
    }
}

#[test]
fn every_recorded_state_event_round_trips() {
    for case in corpus("state_events") {
        let want = &case["event"];
        let parsed: StateEvent =
            serde_json::from_value(want.clone()).expect("the Python's event parses");
        let ours = serde_json::to_value(&parsed).expect("serialises");
        carries_everything_in(&ours, want, "state");
    }
}

#[test]
fn a_field_that_went_missing_is_still_caught() {
    let want = json!({"state": "idle", "slots": 4});
    let dropped = json!({"state": "idle"});
    assert!(std::panic::catch_unwind(|| carries_everything_in(&dropped, &want, "state")).is_err());
    let changed = json!({"state": "ready", "slots": 4});
    assert!(std::panic::catch_unwind(|| carries_everything_in(&changed, &want, "state")).is_err());
}

#[test]
fn the_event_is_named_state_whatever_the_state_is() {
    let event = StateEvent::new("idle", 4, Vec::new(), "x".to_owned(), 1, "mirror");
    assert_eq!(event.event, "state");
    let value = serde_json::to_value(&event).expect("serialises");
    assert_eq!(value["event"], "state");
    assert_eq!(value["state"], "idle");
    for field in ["slots", "players", "build", "pid", "identity"] {
        assert!(value.get(field).is_some(), "{field} is missing");
    }
}

#[test]
fn a_player_with_no_mappings_says_so_rather_than_omitting_them() {
    let player = PlayerState {
        player: 1,
        name: "Pad".to_owned(),
        node: "event9".to_owned(),
        icon: "xbox".to_owned(),
        configured: false,
        mappings: Vec::new(),
        thin: Vec::new(),
        own_controls: false,
        published: true,
        keyboard: false,
        mouse: false,
        keyboards: Vec::new(),
    };
    let value = serde_json::to_value(&player).expect("serialises");
    assert_eq!(value["mappings"], json!([]));
    assert_eq!(value["configured"], false);
    assert!(value.get("own_controls").is_none(), "{value}");
    let own = PlayerState {
        own_controls: true,
        ..player
    };
    let value = serde_json::to_value(&own).expect("serialises");
    assert_eq!(value["own_controls"], true, "{value}");
    assert_eq!(
        value["configured"], false,
        "own controls are not a recorded walk"
    );
}

#[test]
fn native_is_omitted_when_nobody_watches_and_said_when_somebody_does() {
    let mut event = StateEvent::new("idle", 4, Vec::new(), "x".to_owned(), 1, "mirror");
    let off = serde_json::to_value(&event).expect("serialises");
    assert!(off.get("native").is_none(), "{off}");
    assert!(off.get("focus").is_none(), "{off}");
    event.native = true;
    event.focus = Some(2);
    let on = serde_json::to_value(&event).expect("serialises");
    assert_eq!(on["native"], true, "{on}");
    assert_eq!(on["focus"], 2, "{on}");
}

#[test]
fn ports_off_is_omitted_when_every_seat_is_heard() {
    let mut event = StateEvent::new("idle", 4, Vec::new(), "x".to_owned(), 1, "mirror");
    assert!(serde_json::to_value(&event)
        .expect("serialises")
        .get("ports_off")
        .is_none());
    event.ports_off = vec![3];
    assert_eq!(
        serde_json::to_value(&event).expect("serialises")["ports_off"],
        serde_json::json!([3])
    );
}

#[test]
fn held_is_omitted_unless_every_seat_is_held_back() {
    let mut event = StateEvent::new("idle", 4, Vec::new(), "x".to_owned(), 1, "mirror");
    let off = serde_json::to_value(&event).expect("serialises");
    assert!(off.get("held").is_none(), "{off}");
    event.held = true;
    let on = serde_json::to_value(&event).expect("serialises");
    assert_eq!(on["held"], true, "{on}");
    assert!(
        on["hold"].is_number(),
        "seating's hold length is not the hold: {on}"
    );
}

#[test]
fn rumble_off_is_omitted_when_every_seat_rumbles() {
    let mut event = StateEvent::new("idle", 4, Vec::new(), "x".to_owned(), 1, "mirror");
    assert!(serde_json::to_value(&event)
        .expect("serialises")
        .get("rumble_off")
        .is_none());
    event.rumble_off = vec![1, 3];
    assert_eq!(
        serde_json::to_value(&event).expect("serialises")["rumble_off"],
        serde_json::json!([1, 3])
    );
}

#[test]
fn flood_is_omitted_until_a_seat_has_lost_something() {
    let mut event = StateEvent::new("idle", 4, Vec::new(), "x".to_owned(), 1, "mirror");
    assert!(serde_json::to_value(&event)
        .expect("serialises")
        .get("flood")
        .is_none());
    event.flood.insert(
        2,
        danstick_core::flood::Counters {
            positions_replaced: 7,
            ..Default::default()
        },
    );
    let value = serde_json::to_value(&event).expect("serialises");
    assert_eq!(value["flood"]["2"]["positions_replaced"], 7);
    assert_eq!(value["flood"]["2"]["output_replaced"], 0);
}
