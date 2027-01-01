//! A seat on its own controls: an unwalked full gamepad, played as itself where the console is one.

use std::collections::BTreeMap;

use crate::binding::Binding;
use crate::profile::{Mapping, Profile};
use crate::{layout, scope, Control};

/// Every control a standard gamepad has, as SDL maps one.
pub const COMPLETE: [Control; 22] = [
    Control::A,
    Control::B,
    Control::X,
    Control::Y,
    Control::LeftShoulder,
    Control::RightShoulder,
    Control::LeftTrigger,
    Control::RightTrigger,
    Control::LeftStickUp,
    Control::LeftStickDown,
    Control::LeftStickLeft,
    Control::LeftStickRight,
    Control::RightStickUp,
    Control::RightStickDown,
    Control::RightStickLeft,
    Control::RightStickRight,
    Control::DpadUp,
    Control::DpadDown,
    Control::DpadLeft,
    Control::DpadRight,
    Control::Back,
    Control::Start,
];

/// Consoles laid out like the standard gamepad: the Xbox Series, and the generic pad.
pub fn standard_console(console: &str) -> bool {
    console == "xboxseries" || console == layout::default_id()
}

/// Whether a pad's own controls are a whole standard gamepad.
pub fn complete(own: &BTreeMap<Control, Binding>) -> bool {
    COMPLETE.iter().all(|control| own.contains_key(control))
}

/// Whether any scope the clone reads for this game holds a walk, thin or not.
pub fn stored(profile: Option<&Profile>, console: &str, game: &str) -> bool {
    profile.is_some_and(|profile| {
        scope::order(console, game).iter().any(|key| {
            profile
                .mappings
                .get(key)
                .is_some_and(|mapping| !mapping.buttons.is_empty())
        })
    })
}

/// The pad's own controls as the walk in play, or None where a walk or the console decides.
pub fn in_play(
    profile: Option<&Profile>,
    console: &str,
    game: &str,
    own: &BTreeMap<Control, Binding>,
) -> Option<Mapping> {
    if !standard_console(console) || stored(profile, console, game) || !complete(own) {
        return None;
    }
    Some(Mapping {
        buttons: own
            .iter()
            .map(|(control, binding)| (control.to_string(), *binding))
            .collect(),
        layout: layout::default_id().to_owned(),
        ..Mapping::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An xpad pad's own controls: xpad's buttons, both sticks, the triggers on Z and RZ, the hat.
    fn xpad() -> BTreeMap<Control, Binding> {
        use Control::*;
        let mut own = BTreeMap::from([
            (A, Binding::button(0)),
            (B, Binding::button(1)),
            (X, Binding::button(2)),
            (Y, Binding::button(3)),
            (LeftShoulder, Binding::button(4)),
            (RightShoulder, Binding::button(5)),
            (Back, Binding::button(6)),
            (Start, Binding::button(7)),
            (Guide, Binding::button(8)),
            (LeftTrigger, Binding::axis(2, 1)),
            (RightTrigger, Binding::axis(5, 1)),
            (DpadUp, Binding::hat(0, 1)),
            (DpadRight, Binding::hat(0, 2)),
            (DpadDown, Binding::hat(0, 4)),
            (DpadLeft, Binding::hat(0, 8)),
        ]);
        for (index, [up, down, left, right]) in [
            (
                0,
                [LeftStickUp, LeftStickDown, LeftStickLeft, LeftStickRight],
            ),
            (
                3,
                [
                    RightStickUp,
                    RightStickDown,
                    RightStickLeft,
                    RightStickRight,
                ],
            ),
        ] {
            own.insert(left, Binding::axis(index, -1));
            own.insert(right, Binding::axis(index, 1));
            own.insert(up, Binding::axis(index + 1, -1));
            own.insert(down, Binding::axis(index + 1, 1));
        }
        own
    }

    fn walked(scope_key: &str, buttons: &[(&str, i32)]) -> Profile {
        let mut profile = Profile::default();
        let mut mapping = Mapping {
            layout: "generic".into(),
            ..Mapping::default()
        };
        for (control, index) in buttons {
            mapping.add(control, Binding::button(*index));
        }
        profile.mappings.insert(scope_key.to_owned(), mapping);
        profile
    }

    #[test]
    fn an_unwalked_full_pad_on_the_xbox_series_plays_as_itself() {
        let own = xpad();
        let mapping = in_play(None, "xboxseries", "xboxseries/gta6", &own).expect("own controls");
        assert_eq!(mapping.resolved(), own);
        assert_eq!(mapping.layout, "generic");
        assert!(mapping.steers_a_menu());
        assert!(in_play(Some(&Profile::default()), "generic", "", &own).is_some());
    }

    #[test]
    fn a_stored_walk_thin_or_not_keeps_the_seat_on_its_walk() {
        let own = xpad();
        let thin = walked("console:xboxseries", &[("a", 0)]);
        assert!(in_play(Some(&thin), "xboxseries", "", &own).is_none());
        let universal = walked(scope::UNIVERSAL, &[("a", 0), ("b", 1)]);
        assert!(in_play(Some(&universal), "xboxseries", "", &own).is_none());
        let game = walked("game:xboxseries/gta6", &[("a", 0)]);
        assert!(in_play(Some(&game), "xboxseries", "xboxseries/gta6", &own).is_none());
    }

    #[test]
    fn a_walk_for_another_console_does_not_count_as_one_here() {
        let snes = walked("console:snes", &[("a", 0)]);
        assert!(in_play(Some(&snes), "xboxseries", "", &xpad()).is_some());
    }

    #[test]
    fn a_console_laid_out_otherwise_is_silent_until_walked() {
        for console in ["n64", "gamecube", "snes", "ps2", "switch", ""] {
            assert!(in_play(None, console, "", &xpad()).is_none(), "{console}");
        }
    }

    #[test]
    fn a_pad_missing_any_standard_control_is_not_a_standard_gamepad() {
        for missing in COMPLETE {
            let mut own = xpad();
            own.remove(&missing);
            assert!(
                in_play(None, "xboxseries", "", &own).is_none(),
                "{missing:?}"
            );
        }
    }
}
