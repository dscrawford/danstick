//! What a seat's walk binds, control by control, for a client that lists it (danstick#39).

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::binding::{hat_direction, Binding, BindingKind};
use crate::profile::Mapping;
use crate::Control;

/// A binding's plain name when no own control of the pad has it.
pub fn plain_name(binding: &Binding) -> String {
    match binding.kind {
        BindingKind::Button => format!("Button {}", binding.index),
        BindingKind::Hat => match hat_direction(binding.value) {
            Some(word) => {
                let mut word = word.to_owned();
                word[..1].make_ascii_uppercase();
                format!("Hat {} {word}", binding.index)
            }
            None => format!("Hat {} ({})", binding.index, binding.value),
        },
        BindingKind::Axis => {
            let sign = if binding.value >= 0 { '+' } else { '-' };
            format!("Axis {}{sign}", binding.index)
        }
    }
}

/// One input as the client sees it: the pad's own control that is wired there, if any.
fn input(binding: &Binding, own: &BTreeMap<Control, Binding>) -> Value {
    let mine = own
        .iter()
        .find(|(_, theirs)| {
            theirs.kind == binding.kind
                && theirs.index == binding.index
                && theirs.value == binding.value
        })
        .map(|(control, _)| control.to_string());
    json!({
        "kind": binding.kind.as_str(),
        "own": mine,
        "name": plain_name(binding),
        "sdl": binding.sdl().ok(),
    })
}

/// The scopes a clone falls back through from `asked`, as `resolve` would with it in play.
pub fn fallback(asked: &str, console_in_play: &str) -> Vec<String> {
    let console = crate::scope::console_of(asked);
    if !console.is_empty() {
        return crate::scope::order(console, "");
    }
    let game = crate::scope::game_of(asked);
    if !game.is_empty() {
        return crate::scope::order(console_in_play, game);
    }
    vec![crate::scope::UNIVERSAL.to_owned()]
}

/// The `bindings` event: every control's inputs, primary first; an unwalked scope is the pad's own.
///
/// `own_controls`: the game hears this unwalked seat on those own controls (`own::in_play`).
pub fn bindings(
    player: u32,
    asked: &str,
    scope: &str,
    mapping: &Mapping,
    own: &BTreeMap<Control, Binding>,
    own_controls: bool,
) -> Value {
    let walked = !mapping.buttons.is_empty();
    let mut controls = serde_json::Map::new();
    if walked {
        for control in mapping.buttons.keys() {
            let inputs = mapping.all(control).iter().map(|b| input(b, own)).collect();
            controls.insert(control.clone(), Value::Array(inputs));
        }
    } else {
        for (control, binding) in own {
            controls.insert(control.to_string(), Value::Array(vec![input(binding, own)]));
        }
    }
    json!({
        "event": "bindings",
        "player": player,
        "asked": asked,
        "scope": scope,
        "layout": mapping.layout,
        "walked": walked,
        "own_controls": own_controls && !walked,
        "controls": controls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> BTreeMap<Control, Binding> {
        BTreeMap::from([
            (Control::A, Binding::button(0)),
            (Control::B, Binding::button(1)),
            (Control::LeftShoulder, Binding::button(4)),
            (Control::DpadUp, Binding::hat(0, 1)),
            (Control::LeftStickLeft, Binding::axis(0, -1)),
        ])
    }

    #[test]
    fn a_walk_names_each_input_by_the_own_control_wired_there() {
        let mut mapping = Mapping {
            layout: "gamecube".into(),
            ..Mapping::default()
        };
        mapping.add("a", Binding::button(1));
        mapping.add("z", Binding::button(4));
        mapping.add("z", Binding::button(9));
        let event = bindings(2, "game:x", "console:gamecube", &mapping, &own(), false);
        assert_eq!(event["walked"], true);
        assert_eq!(event["layout"], "gamecube");
        assert_eq!(
            (event["asked"].as_str(), event["scope"].as_str()),
            (Some("game:x"), Some("console:gamecube"))
        );
        assert_eq!(event["controls"]["a"][0]["own"], "b");
        assert_eq!(event["controls"]["z"][0]["own"], "leftshoulder");
        assert_eq!(
            event["controls"]["z"][1]["own"],
            Value::Null,
            "no own control on button 9"
        );
        assert_eq!(event["controls"]["z"][1]["name"], "Button 9");
        assert_eq!(event["controls"]["z"][1]["sdl"], "b9");
    }

    #[test]
    fn a_scope_falls_back_the_way_the_clone_does() {
        assert_eq!(
            fallback("game:dk64", "n64"),
            ["game:dk64", "console:n64", ""]
        );
        assert_eq!(fallback("game:dk64", ""), ["game:dk64", ""]);
        assert_eq!(
            fallback("console:gamecube", "n64"),
            ["console:gamecube", ""]
        );
        assert_eq!(fallback("", "n64"), [""]);
    }

    #[test]
    fn an_unwalked_scope_reports_the_pads_own_controls() {
        let event = bindings(1, "", "", &Mapping::default(), &own(), false);
        assert_eq!(event["walked"], false);
        assert_eq!(event["own_controls"], false);
        assert_eq!(event["controls"]["a"][0]["own"], "a");
        assert_eq!(event["controls"]["dpup"][0]["name"], "Hat 0 Up");
        assert_eq!(event["controls"]["leftstick_left"][0]["name"], "Axis 0-");
    }

    #[test]
    fn a_seat_on_its_own_controls_says_so_and_a_walked_one_never_does() {
        let event = bindings(
            1,
            "",
            "console:xboxseries",
            &Mapping::default(),
            &own(),
            true,
        );
        assert_eq!(
            (event["walked"].as_bool(), event["own_controls"].as_bool()),
            (Some(false), Some(true))
        );
        assert_eq!(event["controls"]["a"][0]["own"], "a");
        let mut walk = Mapping::default();
        walk.add("a", Binding::button(1));
        let event = bindings(1, "", "console:xboxseries", &walk, &own(), true);
        assert_eq!(event["own_controls"], false);
    }
}
