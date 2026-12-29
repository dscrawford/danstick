//! A Steam Deck's built-in controls, checked against SDL's own answer for them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use danstick_core::sdl::{self, AxisSpan};
use danstick_input::fakepad::{Fixture, STEAM_DECK, XBOX_360};

fn spans(fixture: &Fixture) -> BTreeMap<u16, AxisSpan> {
    fixture
        .axes
        .iter()
        .map(|(_, axis)| {
            (
                axis.code,
                AxisSpan::new(axis.minimum, axis.maximum, axis.rest),
            )
        })
        .collect()
}

fn guessed(fixture: &Fixture) -> BTreeMap<String, String> {
    let spans = spans(fixture);
    danstick_core::guess::guessed_fields(
        &fixture.key_codes(),
        &fixture.abs_codes(),
        Some(&spans),
        danstick_core::standard::Faces::of_vendor(fixture.vid),
    )
    .iter()
    .map(|(name, value)| (name.clone(), value.clone()))
    .collect()
}

/// The version byte the Deck's USB descriptor carries; part of the GUID.
const DECK_VERSION: u16 = 0x0110;

/// SDL's own line for the Deck, fetched once: initialising SDL from several
/// test threads at a time does not work.
fn sdl_deck() -> &'static BTreeMap<String, String> {
    static FIELDS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    FIELDS.get_or_init(|| {
        let guid = sdl::guid(
            STEAM_DECK.bustype,
            STEAM_DECK.vid,
            STEAM_DECK.pid,
            DECK_VERSION,
            STEAM_DECK.name,
        );
        let line = danstick_input::sdlprobe::builtin_mapping(&guid)
            .expect("SDL initialises")
            .unwrap_or_else(|| panic!("SDL has no entry for a Steam Deck ({guid})"));
        let (_, _, fields) = sdl::parse_line(&line).expect("SDL's own line parses");
        fields
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    })
}

/// Not a control: SDL's trailing `platform:Linux`.
const NOT_A_CONTROL: &str = "platform";

/// SDL controls a Deck's guess leaves unbound: Quick Access, and a touchpad.
const BEYOND_DANSTICKS_VOCABULARY: [&str; 2] = ["misc1", "touchpad"];

#[test]
fn sdl_knows_this_exact_device_so_the_fixture_is_checkable() {
    let fields = sdl_deck();
    assert!(!fields.is_empty());
    assert_eq!(fields.get("a").map(String::as_str), Some("b3"));
    assert_eq!(fields.get("b").map(String::as_str), Some("b4"));
}

#[test]
fn danstick_and_sdl_agree_about_a_deck_except_where_this_test_says_they_do_not() {
    let ours = guessed(&STEAM_DECK);
    let theirs = sdl_deck();

    let disagree: BTreeSet<&str> = ours
        .iter()
        .filter(|(name, value)| theirs.get(*name).is_some_and(|other| other != *value))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        disagree,
        BTreeSet::from(["lefttrigger", "righttrigger"]),
        "danstick's guess drifted from SDL somewhere new"
    );

    let unbound: BTreeSet<&str> = theirs
        .keys()
        .filter(|name| !ours.contains_key(*name) && *name != NOT_A_CONTROL)
        .map(String::as_str)
        .collect();
    assert!(
        unbound
            .iter()
            .all(|name| BEYOND_DANSTICKS_VOCABULARY.contains(name)),
        "danstick left something bindable unbound: {unbound:?}"
    );
}

#[test]
fn a_decks_x_and_y_land_where_sdl_puts_them() {
    let ours = guessed(&STEAM_DECK);
    let theirs = sdl_deck();
    // hid-steam writes BTN_X for the west button, as xpad does (danstick#7).
    assert_eq!(theirs.get("x").map(String::as_str), Some("b5"));
    assert_eq!(theirs.get("y").map(String::as_str), Some("b6"));
    assert_eq!(ours["x"], theirs["x"]);
    assert_eq!(ours["y"], theirs["y"]);
    // An Xbox pad: BTN_X (0x133) is X, BTN_Y (0x134) is Y.
    let xbox = guessed(&XBOX_360);
    let index = |code: u16| {
        format!(
            "b{}",
            XBOX_360
                .key_codes()
                .iter()
                .position(|candidate| *candidate == code)
                .expect("a code the pad has")
        )
    };
    assert_eq!(xbox["x"], index(0x133), "xpad sends BTN_X for X");
    assert_eq!(xbox["y"], index(0x134), "and BTN_Y for Y");
}

#[test]
fn a_decks_dpad_comes_from_its_keys_and_never_from_the_trackpad_under_it() {
    let ours = guessed(&STEAM_DECK);
    let theirs = sdl_deck();
    for direction in ["dpup", "dpdown", "dpleft", "dpright"] {
        let bound = ours.get(direction).expect(direction);
        assert!(
            bound.starts_with('b'),
            "{direction} came from {bound}, which is not a key"
        );
        assert_eq!(bound, &theirs[direction], "{direction}");
    }
    // ABS_HAT0X/Y are declared, and are the left trackpad: -32767..32767.
    let codes = STEAM_DECK.abs_codes();
    assert!(codes.contains(&0x10) && codes.contains(&0x11));
    let hat = spans(&STEAM_DECK)[&0x10];
    assert!(!hat.is_hat_sized(), "a d-pad hat would be -1..1");

    // The same pipeline still reads a real hat as a d-pad.
    let xbox = guessed(&XBOX_360);
    assert_eq!(xbox["dpup"], "h0.1");
    assert!(
        !spans(&XBOX_360).contains_key(&0x10),
        "xpad declares no span for its hat; it is the d-pad"
    );
}

#[test]
fn a_decks_triggers_are_digital_because_sdls_analogue_answer_sits_on_hat_codes() {
    let ours = guessed(&STEAM_DECK);
    let theirs = sdl_deck();
    // SDL counts ABS_HAT2X/Y among the axes; danstick's numbering excludes 0x10..0x18 outright.
    assert_eq!(theirs.get("lefttrigger").map(String::as_str), Some("a9"));
    assert_eq!(theirs.get("righttrigger").map(String::as_str), Some("a8"));
    assert_eq!(ours.get("lefttrigger").map(String::as_str), Some("b9"));
    assert_eq!(ours.get("righttrigger").map(String::as_str), Some("b10"));
    assert_eq!(STEAM_DECK.button("lt_click"), Some(0x138));
    assert_eq!(STEAM_DECK.button("rt_click"), Some(0x139));
}

#[test]
fn the_grips_are_sdls_four_paddles_in_the_order_the_fixture_names_them() {
    let theirs = sdl_deck();
    let index = |name: &str| {
        theirs[name]
            .trim_start_matches('b')
            .parse::<usize>()
            .expect("a button index")
    };
    let code = |index: usize| STEAM_DECK.key_codes()[index];
    // SDL's paddles are right-upper, left-upper, right-lower, left-lower.
    assert_eq!(code(index("paddle2")), STEAM_DECK.button("l4").expect("l4"));
    assert_eq!(code(index("paddle1")), STEAM_DECK.button("r4").expect("r4"));
    assert_eq!(code(index("paddle4")), STEAM_DECK.button("l5").expect("l5"));
    assert_eq!(code(index("paddle3")), STEAM_DECK.button("r5").expect("r5"));
    assert_eq!(
        code(index("misc1")),
        STEAM_DECK.button("quickaccess").expect("qam")
    );
}

#[test]
fn a_decks_guess_names_its_back_buttons_as_sdl_does() {
    let ours = guessed(&STEAM_DECK);
    let theirs = sdl_deck();
    for paddle in ["paddle1", "paddle2", "paddle3", "paddle4"] {
        assert_eq!(ours.get(paddle), theirs.get(paddle), "{paddle}");
    }
}

/// SDL3 4cca338 `steam/controller_structs.h`, `#pragma pack(1)`: report number 0, then
/// `FeatureReportMsg { uint8 type; uint8 length; MsgSimpleRumbleCmd { uint8 unRumbleType;
/// uint16 unIntensity; uint16 unLeftMotorSpeed; uint16 unRightMotorSpeed; int8 nLeftGain;
/// int8 nRightGain; } }`, zero-padded to `HID_FEATURE_REPORT_BYTES + 1`, filled as
/// `HIDAPI_DriverSteamDeck_RumbleJoystick` fills it.
fn sdl_deck_rumble(low: u16, high: u16) -> Vec<u8> {
    let mut buffer = vec![0u8]; // report number
    buffer.push(0xEB); // header.type = ID_TRIGGER_RUMBLE_CMD
    buffer.push(0); // header.length, left zero
    buffer.push(0); // unRumbleType
    buffer.extend_from_slice(&0u16.to_le_bytes()); // unIntensity = HAPTIC_INTENSITY_SYSTEM
    buffer.extend_from_slice(&low.to_le_bytes()); // unLeftMotorSpeed
    buffer.extend_from_slice(&high.to_le_bytes()); // unRightMotorSpeed
    buffer.push(2); // nLeftGain
    buffer.push(0); // nRightGain
    buffer.resize(65, 0);
    buffer
}

#[test]
fn the_rumble_report_is_sdls_byte_for_byte() {
    for (low, high) in [(0, 0), (0xC000, 0x4000), (0xFFFF, 1), (0x1234, 0xABCD)] {
        assert_eq!(
            danstick_input::deck::rumble_report(low, high).to_vec(),
            sdl_deck_rumble(low, high),
            "{low:#x} {high:#x}"
        );
    }
    assert_eq!(
        danstick_input::deck::RUMBLE_RESEND_MS,
        2000,
        "SDL_RUMBLE_RESEND_MS"
    );
}
