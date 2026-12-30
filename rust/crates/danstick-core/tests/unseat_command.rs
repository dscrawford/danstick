//! `unseat` parses with or without a player; player 0 is everybody.

use danstick_core::command::{Command, Refused, COMMANDS};
use serde_json::json;

#[test]
fn unseat_is_a_command_and_parses_its_player() {
    assert!(COMMANDS.contains(&"unseat"));
    assert_eq!(
        Command::parse(&json!({"cmd": "unseat"})),
        Ok(Command::Unseat { player: 0 })
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "unseat", "player": 2})),
        Ok(Command::Unseat { player: 2 })
    );
    assert!(matches!(
        Command::parse(&json!({"cmd": "unseat", "player": "two"})),
        Err(Refused::NotANumber { .. })
    ));
}

#[test]
fn seat_keyboard_takes_no_arguments() {
    assert!(COMMANDS.contains(&"seat_keyboard"));
    assert_eq!(
        Command::parse(&json!({"cmd": "seat_keyboard"})),
        Ok(Command::SeatKeyboard)
    );
}

#[test]
fn bind_names_a_control_and_says_whether_it_replaces_or_adds() {
    assert!(COMMANDS.contains(&"bind"));
    assert_eq!(
        Command::parse(&json!({"cmd": "bind", "player": 1, "control": "righttrigger"})),
        Ok(Command::Bind {
            player: 1,
            control: "righttrigger".to_owned(),
            scope: String::new(),
            add: false,
            strict: false,
        })
    );
    assert_eq!(
        Command::parse(&json!({
            "cmd": "bind", "player": 2, "control": "a",
            "scope": "console:gamecube", "add": true
        })),
        Ok(Command::Bind {
            player: 2,
            control: "a".to_owned(),
            scope: "console:gamecube".to_owned(),
            add: true,
            strict: false,
        })
    );
    assert!(matches!(
        Command::parse(&json!({"cmd": "bind", "control": "a", "add": "yes"})),
        Err(Refused::NotANumber { .. })
    ));
}

#[test]
fn map_and_bind_share_an_input_unless_told_to_be_strict() {
    assert!(matches!(
        Command::parse(&json!({"cmd": "map", "player": 1})),
        Ok(Command::Map { strict: false, .. })
    ));
    assert!(matches!(
        Command::parse(&json!({"cmd": "map", "player": 1, "strict": true})),
        Ok(Command::Map { strict: true, .. })
    ));
    assert!(matches!(
        Command::parse(&json!({"cmd": "bind", "player": 1, "control": "a", "strict": true})),
        Ok(Command::Bind { strict: true, .. })
    ));
    assert!(matches!(
        Command::parse(&json!({"cmd": "map", "strict": "no"})),
        Err(Refused::NotANumber { field: "strict" })
    ));
}

#[test]
fn identity_names_the_mode_and_slots_was_appended_after_it() {
    let at = |name: &str| {
        COMMANDS
            .iter()
            .position(|c| *c == name)
            .unwrap_or(COMMANDS.len())
    };
    assert_eq!(
        COMMANDS[at("identity")..at("identity") + 9],
        ["identity", "slots", "scope", "focus", "move", "native", "port", "hold", "forget"],
        "commands are only appended"
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "identity", "mode": "xbox360"})),
        Ok(Command::Identity {
            mode: "xbox360".to_owned()
        })
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "identity"})),
        Ok(Command::Identity {
            mode: String::new()
        })
    );
}

#[test]
fn scope_names_what_is_being_played_and_empty_is_the_default() {
    let at = |name: &str| COMMANDS.iter().position(|c| *c == name);
    assert!(at("scope") > at("slots"), "appended, never reordered");
    assert_eq!(
        Command::parse(&json!({"cmd": "scope", "console": "n64", "game": "n64/dk64"})),
        Ok(Command::Scope {
            console: "n64".to_owned(),
            game: "n64/dk64".to_owned(),
            lease: false,
        })
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "scope", "lease": true})),
        Ok(Command::Scope {
            console: String::new(),
            game: String::new(),
            lease: true,
        })
    );
}

#[test]
fn a_scope_or_game_name_ends_no_line_of_a_file_it_is_written_into() {
    assert!(matches!(
        Command::parse(&json!({"cmd": "scope", "game": "n64/x\ninput_a_btn = \"9\""})),
        Err(Refused::NotAName { field: "game" })
    ));
    assert!(matches!(
        Command::parse(&json!({"cmd": "bind", "player": 1, "control": "a", "scope": "a\tb"})),
        Err(Refused::NotAName { field: "scope" })
    ));
    assert!(matches!(
        Command::parse(&json!({"cmd": "map", "player": 1, "scope": "x".repeat(300)})),
        Err(Refused::NotAName { field: "scope" })
    ));
    assert!(
        Command::parse(&json!({"cmd": "scope", "console": "n64", "game": "n64/dk 64"})).is_ok()
    );
}

#[test]
fn a_flag_refuses_a_number_and_an_explicit_null_alike() {
    assert!(matches!(
        Command::parse(&json!({"cmd": "bind", "player": 1, "control": "a", "strict": 1})),
        Err(Refused::NotANumber { field: "strict" })
    ));
    assert!(
        matches!(
            Command::parse(&json!({"cmd": "bind", "player": 1, "control": "a", "strict": null})),
            Err(Refused::NotANumber { field: "strict" })
        ),
        "an explicit null is not leaving it out"
    );
    assert!(matches!(
        Command::parse(&json!({"cmd": "scope", "lease": []})),
        Err(Refused::NotANumber { field: "lease" })
    ));
}

#[test]
fn a_console_or_game_that_is_not_a_string_is_the_default_not_a_refusal() {
    assert_eq!(
        Command::parse(&json!({"cmd": "scope", "console": 5, "game": null})),
        Ok(Command::Scope {
            console: String::new(),
            game: String::new(),
            lease: false,
        })
    );
}

#[test]
fn a_name_at_the_byte_limit_is_fine_and_one_byte_over_is_not() {
    assert!(Command::parse(&json!({"cmd": "map", "player": 1, "scope": "x".repeat(256)})).is_ok());
    assert!(matches!(
        Command::parse(&json!({"cmd": "map", "player": 1, "scope": "x".repeat(257)})),
        Err(Refused::NotAName { field: "scope" })
    ));
    assert!(Command::parse(&json!({"cmd": "scope", "console": "é".repeat(128)})).is_ok());
    assert!(matches!(
        Command::parse(&json!({"cmd": "scope", "console": "é".repeat(129)})),
        Err(Refused::NotAName { field: "console" })
    ));
}

#[test]
fn focus_opens_unless_told_to_close_and_move_names_both_seats() {
    assert_eq!(
        Command::parse(&json!({"cmd": "focus", "player": 2})),
        Ok(Command::Focus {
            player: 2,
            open: true,
            scope: String::new(),
        })
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "focus", "player": 2, "open": false})),
        Ok(Command::Focus {
            player: 2,
            open: false,
            scope: String::new(),
        })
    );
    assert!(matches!(
        Command::parse(&json!({"cmd": "focus", "player": 2, "open": "no"})),
        Err(Refused::NotANumber { field: "open" })
    ));
    assert_eq!(
        Command::parse(&json!({"cmd": "move", "player": 1, "to": 3})),
        Ok(Command::Move { player: 1, to: 3 })
    );
    assert!(matches!(
        Command::parse(&json!({"cmd": "move", "player": 1, "to": "three"})),
        Err(Refused::NotANumber { field: "to" })
    ));
}

#[test]
fn focus_and_move_default_a_missing_player_or_seat_to_zero() {
    assert_eq!(
        Command::parse(&json!({"cmd": "focus"})),
        Ok(Command::Focus {
            player: 0,
            open: true,
            scope: String::new(),
        }),
        "no player named is player 0, refused by the daemon and not the parser"
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "move", "player": 1})),
        Ok(Command::Move { player: 1, to: 0 })
    );
}

#[test]
fn native_opens_unless_told_to_close() {
    for (message, open) in [
        (json!({"cmd": "native"}), true),
        (json!({"cmd": "native", "open": true}), true),
        (json!({"cmd": "native", "open": false}), false),
        (json!({"cmd": "native", "extra": "ignored"}), true),
    ] {
        assert_eq!(
            Command::parse(&message),
            Ok(Command::Native {
                open,
                scope: String::new()
            }),
            "{message}"
        );
    }
    for open in [json!(1), json!("true"), json!(null), json!([]), json!({})] {
        assert!(
            matches!(
                Command::parse(&json!({"cmd": "native", "open": open})),
                Err(Refused::NotANumber { field: "open" })
            ),
            "{open} was taken for a bool"
        );
    }
}

#[test]
fn focus_and_native_may_name_the_level_a_pad_is_heard_through() {
    assert_eq!(
        Command::parse(&json!({"cmd": "native", "scope": "level:ui"})),
        Ok(Command::Native {
            open: true,
            scope: "level:ui".to_owned(),
        })
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "focus", "player": 1, "scope": "level:ui"})),
        Ok(Command::Focus {
            player: 1,
            open: true,
            scope: "level:ui".to_owned(),
        })
    );
    assert!(matches!(
        Command::parse(&json!({"cmd": "native", "scope": "a\nb"})),
        Err(Refused::NotAName { field: "scope" })
    ));
}

#[test]
fn port_names_a_seat_and_switches_it_on_unless_told_off() {
    for (message, player, open) in [
        (json!({"cmd": "port", "player": 3, "open": false}), 3, false),
        (json!({"cmd": "port", "player": 3, "open": true}), 3, true),
        (json!({"cmd": "port", "player": 3}), 3, true),
        (json!({"cmd": "port"}), 0, true),
        (
            json!({"cmd": "port", "player": "3", "open": false}),
            3,
            false,
        ),
        (json!({"cmd": "port", "player": 3.9, "extra": 1}), 3, true),
    ] {
        assert_eq!(
            Command::parse(&message),
            Ok(Command::Port { player, open }),
            "{message}"
        );
    }
    for open in [json!(1), json!("off"), json!(null), json!([])] {
        assert!(
            matches!(
                Command::parse(&json!({"cmd": "port", "player": 3, "open": open})),
                Err(Refused::NotANumber { field: "open" })
            ),
            "{open} was taken for a bool"
        );
    }
    assert!(matches!(
        Command::parse(&json!({"cmd": "port", "player": "three"})),
        Err(Refused::NotANumber { field: "player" })
    ));
}

#[test]
fn hold_opens_unless_told_to_close() {
    let at = |name: &str| {
        COMMANDS
            .iter()
            .position(|c| *c == name)
            .unwrap_or(COMMANDS.len())
    };
    assert_eq!(
        COMMANDS[at("hold")..at("hold") + 2],
        ["hold", "forget"],
        "a new command is appended"
    );
    for (message, open) in [
        (json!({"cmd": "hold"}), true),
        (json!({"cmd": "hold", "open": true}), true),
        (json!({"cmd": "hold", "open": false}), false),
        (json!({"cmd": "hold", "player": 2}), true),
    ] {
        assert_eq!(
            Command::parse(&message),
            Ok(Command::Hold { open }),
            "{message}"
        );
    }
    for open in [json!(1), json!("false"), json!(null)] {
        assert!(
            matches!(
                Command::parse(&json!({"cmd": "hold", "open": open})),
                Err(Refused::NotANumber { field: "open" })
            ),
            "{open} was taken for a bool"
        );
    }
}

#[test]
fn seat_pad_names_the_pad_by_its_node() {
    assert_eq!(
        Command::parse(&serde_json::json!({"cmd": "seat_pad", "node": "event9"})),
        Ok(Command::SeatPad {
            node: "event9".into()
        })
    );
}

#[test]
fn bindings_names_a_player_and_maybe_a_scope() {
    assert_eq!(COMMANDS[30], "bindings", "commands are only appended");
    assert_eq!(
        Command::parse(&json!({"cmd": "bindings", "player": 2})),
        Ok(Command::Bindings {
            player: 2,
            scope: None
        })
    );
    assert_eq!(
        Command::parse(&json!({"cmd": "bindings", "player": 1, "scope": "game:dk64"})),
        Ok(Command::Bindings {
            player: 1,
            scope: Some("game:dk64".to_owned())
        })
    );
}

#[test]
fn rumble_names_a_seat_and_switches_it_on_unless_told_off() {
    assert_eq!(COMMANDS.last(), Some(&"rumble"), "appended after bindings");
    for (message, player, on) in [
        (json!({"cmd": "rumble", "player": 2, "on": false}), 2, false),
        (json!({"cmd": "rumble", "player": 2, "on": true}), 2, true),
        (json!({"cmd": "rumble", "player": 2}), 2, true),
        (
            json!({"cmd": "rumble", "player": "4", "on": false}),
            4,
            false,
        ),
    ] {
        assert_eq!(
            Command::parse(&message),
            Ok(Command::Rumble { player, on }),
            "{message}"
        );
    }
    for on in [json!(0), json!("off"), json!(null)] {
        assert!(
            matches!(
                Command::parse(&json!({"cmd": "rumble", "player": 2, "on": on})),
                Err(Refused::NotANumber { field: "on" })
            ),
            "{on} was taken for a bool"
        );
    }
}
