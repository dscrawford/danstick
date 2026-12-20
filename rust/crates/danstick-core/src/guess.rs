//! Guess a mapping for unknown pads: SDL's default button order, but measured axes/hat.

use std::collections::BTreeMap;

use crate::binding::sdl_button_index;
use crate::fields::Fields;
use crate::sdl::{self, AxisSpan};

/// The order SDL assumes for a pad it has never seen.
pub const GUESS_BUTTON_ORDER: [&str; 12] = [
    "a",
    "b",
    "x",
    "y",
    "leftshoulder",
    "rightshoulder",
    "lefttrigger",
    "righttrigger",
    "back",
    "start",
    "leftstick",
    "rightstick",
];

/// BTN_DPAD_UP..BTN_DPAD_RIGHT, for pads that report directions as keys.
pub const DPAD_KEYS: [(u16, &str); 4] = [
    (0x220, "dpup"),
    (0x221, "dpdown"),
    (0x222, "dpleft"),
    (0x223, "dpright"),
];

pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

/// Is hat 0 a d-pad, or a trackpad parked on the codes one usually uses?
fn hat_zero_is_a_dpad(axis_codes: &[u16], axes: Option<&BTreeMap<u16, AxisSpan>>) -> bool {
    if !(axis_codes.contains(&ABS_HAT0X) && axis_codes.contains(&ABS_HAT0Y)) {
        return false;
    }
    axes.and_then(|spans| spans.get(&ABS_HAT0X))
        .is_none_or(AxisSpan::is_hat_sized)
}

/// Directions and sticks, from what the pad actually reports.
pub fn stick_and_dpad_fields(
    axis_codes: &[u16],
    keys: &[u16],
    axes: Option<&BTreeMap<u16, AxisSpan>>,
) -> Fields {
    let mut fields = Fields::new();
    if hat_zero_is_a_dpad(axis_codes, axes) {
        fields.insert("dpup", "h0.1");
        fields.insert("dpright", "h0.2");
        fields.insert("dpdown", "h0.4");
        fields.insert("dpleft", "h0.8");
    } else {
        for (code, field) in DPAD_KEYS {
            if let Some(index) = sdl_button_index(keys, code) {
                fields.insert(field, format!("b{index}"));
            }
        }
    }
    fields.extend(&sdl::stick_fields(axis_codes, &BTreeMap::new(), axes));
    fields
}

/// Full mapping for a pad: uses standard detection if available, else guesses buttons.
pub fn guessed_fields(
    keys: &[u16],
    axis_codes: &[u16],
    axes: Option<&BTreeMap<u16, AxisSpan>>,
    faces: crate::standard::Faces,
) -> Fields {
    if let Some(mut known) = crate::standard::standard_fields(keys, axis_codes, axes, faces) {
        known.extend(&stick_and_dpad_fields(axis_codes, keys, axes));
        known.extend(&crate::standard::paddle_fields(keys));
        return known;
    }
    let mut sorted: Vec<u16> = keys.to_vec();
    sorted.sort_unstable();
    let ordered = sorted.len();
    let mut fields = Fields::new();
    for (index, field) in GUESS_BUTTON_ORDER.iter().enumerate() {
        if index < ordered {
            fields.insert(*field, format!("b{index}"));
        }
    }
    fields.extend(&stick_and_dpad_fields(axis_codes, keys, axes));
    fields.extend(&crate::standard::paddle_fields(keys));
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(fields: &Fields) -> Vec<(String, String)> {
        fields.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    #[test]
    fn a_pad_with_a_hat_gets_the_hat_and_not_four_buttons() {
        let fields = stick_and_dpad_fields(&[0x00, 0x01, ABS_HAT0X, ABS_HAT0Y], &[], None);
        assert_eq!(fields.get("dpup"), Some("h0.1"));
        assert_eq!(fields.get("dpright"), Some("h0.2"));
        assert_eq!(fields.get("dpdown"), Some("h0.4"));
        assert_eq!(fields.get("dpleft"), Some("h0.8"));
    }

    #[test]
    fn a_pad_reporting_directions_as_keys_gets_them_as_buttons() {
        let keys: Vec<u16> = vec![0x130, 0x220, 0x221, 0x222, 0x223];
        let fields = stick_and_dpad_fields(&[0x00, 0x01], &keys, None);
        assert_eq!(fields.get("dpup"), Some("b1"));
        assert_eq!(fields.get("dpdown"), Some("b2"));
        assert_eq!(fields.get("dpleft"), Some("b3"));
        assert_eq!(fields.get("dpright"), Some("b4"));
    }

    #[test]
    fn the_hat_wins_when_a_pad_somehow_reports_both() {
        let keys: Vec<u16> = vec![0x220, 0x221, 0x222, 0x223];
        let fields = stick_and_dpad_fields(&[ABS_HAT0X, ABS_HAT0Y], &keys, None);
        assert_eq!(fields.get("dpup"), Some("h0.1"), "the hat is the real one");
    }

    #[test]
    fn a_pad_with_half_a_hat_falls_back_to_keys() {
        let keys: Vec<u16> = vec![0x220];
        let fields = stick_and_dpad_fields(&[ABS_HAT0X], &keys, None);
        assert_eq!(fields.get("dpup"), Some("b0"));
    }

    #[test]
    fn sticks_come_from_the_axes_the_pad_reports() {
        let fields = stick_and_dpad_fields(&[0x00, 0x01, 0x03, 0x04], &[], None);
        assert_eq!(fields.get("leftx"), Some("a0"));
        assert_eq!(fields.get("lefty"), Some("a1"));
        assert_eq!(fields.get("rightx"), Some("a2"));
        assert_eq!(fields.get("righty"), Some("a3"));
    }

    #[test]
    fn a_trigger_masquerading_as_a_stick_axis_is_refused() {
        let axes: BTreeMap<u16, AxisSpan> = [
            (0x00, AxisSpan::new(0, 255, 128)),
            (0x01, AxisSpan::new(0, 255, 128)),
            (0x03, AxisSpan::new(0, 255, 20)),
            (0x04, AxisSpan::new(0, 255, 235)),
        ]
        .into_iter()
        .collect();
        let fields = stick_and_dpad_fields(&[0x00, 0x01, 0x03, 0x04], &[], Some(&axes));
        assert_eq!(fields.get("leftx"), Some("a0"));
        assert_eq!(fields.get("rightx"), None);
        assert_eq!(fields.get("righty"), None);
    }

    /// Helper: arcade stick buttons (0x120..0x120+count).
    fn arcade(count: u16) -> Vec<u16> {
        assert!(count <= 0x10, "0x120 + {count:#x} reaches BTN_SOUTH");
        (0x120..0x120 + count).collect()
    }

    #[test]
    fn a_pad_with_fewer_buttons_than_the_order_gets_only_what_it_has() {
        let fields = guessed_fields(&arcade(3), &[], None, crate::standard::Faces::Positional);
        assert_eq!(fields.get("a"), Some("b0"));
        assert_eq!(fields.get("x"), Some("b2"));
        assert_eq!(fields.get("y"), None);
        assert_eq!(fields.get("start"), None);
    }

    #[test]
    fn a_pad_with_more_buttons_than_the_order_stops_at_the_order() {
        let fields = guessed_fields(&arcade(0x10), &[], None, crate::standard::Faces::Positional);
        assert_eq!(fields.get("rightstick"), Some("b11"));
        assert_eq!(fields.len(), GUESS_BUTTON_ORDER.len());
    }

    #[test]
    fn the_guess_is_face_buttons_in_order_then_everything_measured() {
        let fields = guessed_fields(
            &arcade(12),
            &[0x00, 0x01, ABS_HAT0X, ABS_HAT0Y],
            None,
            crate::standard::Faces::Positional,
        );
        let names: Vec<String> = pairs(&fields).into_iter().map(|(k, _)| k).collect();
        assert_eq!(&names[..GUESS_BUTTON_ORDER.len()], &GUESS_BUTTON_ORDER[..]);
        assert!(names.contains(&"dpup".to_owned()));
        assert!(names.contains(&"leftx".to_owned()));
    }

    #[test]
    fn a_pad_that_speaks_the_convention_is_read_rather_than_guessed() {
        let keys = vec![0x130, 0x131, 0x133, 0x134, 0x13A, 0x13B, 0x13C];
        let fields = guessed_fields(
            &keys,
            &[0x00, 0x01, ABS_HAT0X, ABS_HAT0Y],
            None,
            crate::standard::Faces::Positional,
        );
        assert_eq!(fields.get("y"), Some("b2"), "BTN_NORTH");
        assert_eq!(fields.get("x"), Some("b3"), "BTN_WEST");
        assert_eq!(fields.get("back"), Some("b4"), "BTN_SELECT");
        assert_eq!(fields.get("guide"), Some("b6"), "BTN_MODE");
        assert_eq!(fields.get("dpup"), Some("h0.1"));
        assert_eq!(fields.get("leftx"), Some("a0"));
    }

    #[test]
    fn a_decks_grips_are_its_paddles_and_nobody_elses_keys_are() {
        let mut keys: Vec<u16> = vec![0x130, 0x131, 0x133, 0x134, 0x13A, 0x13B];
        keys.extend(0x224..0x228);
        let fields = guessed_fields(&keys, &[], None, crate::standard::Faces::Xpad);
        // Buttons 0..5 are the faces, back and start; the grips follow in code order.
        assert_eq!(fields.get("paddle2"), Some("b6"), "L4, BTN_GRIPL");
        assert_eq!(fields.get("paddle1"), Some("b7"), "R4, BTN_GRIPR");
        assert_eq!(fields.get("paddle4"), Some("b8"), "L5, BTN_GRIPL2");
        assert_eq!(fields.get("paddle3"), Some("b9"), "R5, BTN_GRIPR2");
        let plain = guessed_fields(&keys[..6], &[], None, crate::standard::Faces::Xpad);
        assert!(plain.get("paddle1").is_none());
    }

    #[test]
    fn a_pad_with_nothing_at_all_guesses_nothing() {
        assert!(guessed_fields(&[], &[], None, crate::standard::Faces::Positional).is_empty());
    }
}
