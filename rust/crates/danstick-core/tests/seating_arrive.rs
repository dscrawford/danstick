//! `seating` names the pads that take a seat as they appear (#16).

use danstick_core::command::{Command, Refused};
use serde_json::json;

fn arrive_of(message: serde_json::Value) -> Result<Option<Vec<String>>, Refused> {
    match Command::parse(&message)? {
        Command::Seating { arrive, .. } => Ok(arrive),
        other => panic!("not a seating command: {other:?}"),
    }
}

#[test]
fn prefixes_are_carried_as_given() {
    assert_eq!(
        arrive_of(json!({"cmd": "seating", "arrive": ["Sunshine ", "Wolf "]})),
        Ok(Some(vec!["Sunshine ".to_owned(), "Wolf ".to_owned()]))
    );
    assert_eq!(
        arrive_of(json!({"cmd": "seating", "arrive": []})),
        Ok(Some(Vec::new()))
    );
}

#[test]
fn omitted_leaves_them_as_they_were() {
    assert_eq!(arrive_of(json!({"cmd": "seating", "open": true})), Ok(None));
    assert_eq!(
        arrive_of(json!({"cmd": "seating", "arrive": null})),
        Ok(None)
    );
}

#[test]
fn anything_but_names_is_refused() {
    for bad in [json!("Sunshine"), json!([""]), json!([3]), json!(["a\nb"])] {
        assert_eq!(
            arrive_of(json!({"cmd": "seating", "arrive": bad})),
            Err(Refused::NotAName { field: "arrive" })
        );
    }
}
