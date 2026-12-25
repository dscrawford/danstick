//! Per-device profiles: measured and stored per-controller calibration, icons, and button mappings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::binding::Binding;
use crate::calibration::AxisCalibration;
use crate::scope;
use crate::tuning::Tuning;

/// One capture: where every control of one layout lives on this pad.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mapping {
    /// Canonical control name -> where it lives on this pad.
    pub buttons: BTreeMap<String, Binding>,
    /// Canonical control name -> its second (third, ...) inputs, if any.
    pub extra: BTreeMap<String, Vec<Binding>>,
    pub layout: String,
    /// Empty means describe it from the scope.
    pub name: String,
}

impl Mapping {
    /// Enough to drive a menu: confirm, back, and four directions on the d-pad or left stick.
    ///
    /// A walk ended a few presses in was saved as the Deck's whole profile once,
    /// and left it with A, B and X and nothing to move with.
    pub fn steers_a_menu(&self) -> bool {
        use crate::Control::*;
        let has = |control: crate::Control| self.buttons.contains_key(control.as_str());
        let all = |set: [crate::Control; 4]| set.into_iter().all(has);
        has(A)
            && has(B)
            && (all([DpadUp, DpadDown, DpadLeft, DpadRight])
                || all([LeftStickUp, LeftStickDown, LeftStickLeft, LeftStickRight]))
    }

    /// The bindings, as the enum the rest of the crate uses.
    pub fn resolved(&self) -> BTreeMap<crate::Control, Binding> {
        self.buttons
            .iter()
            .filter_map(|(name, binding)| name.parse().ok().map(|c| (c, *binding)))
            .collect()
    }

    /// The second inputs, as the enum the rest of the crate uses.
    pub fn resolved_extra(&self) -> BTreeMap<crate::Control, Vec<Binding>> {
        self.extra
            .iter()
            .filter(|(_, twins)| !twins.is_empty())
            .filter_map(|(name, twins)| name.parse().ok().map(|c| (c, twins.clone())))
            .collect()
    }

    /// Every input a control has, primary first.
    pub fn all(&self, control: &str) -> Vec<Binding> {
        let mut out: Vec<Binding> = self.buttons.get(control).copied().into_iter().collect();
        out.extend(self.extra.get(control).cloned().unwrap_or_default());
        out
    }

    /// Add an input to a control: the first becomes its binding, the rest its twins.
    pub fn add(&mut self, control: &str, binding: Binding) {
        match self.buttons.get(control) {
            None => {
                self.buttons.insert(control.to_owned(), binding);
            }
            Some(primary) if *primary == binding => {}
            Some(_) => {
                let twins = self.extra.entry(control.to_owned()).or_default();
                if !twins.contains(&binding) {
                    twins.push(binding);
                }
            }
        }
    }

    /// One more input for `control`, on a walk that starts from the pad's own controls if empty.
    ///
    /// Added to nothing, the one input became the whole walk and every other button went dead.
    pub fn add_beside(
        &mut self,
        own: &BTreeMap<crate::Control, Binding>,
        control: &str,
        binding: Binding,
    ) {
        if self.buttons.is_empty() {
            self.buttons = own
                .iter()
                .map(|(control, binding)| (control.to_string(), *binding))
                .collect();
        }
        self.add(control, binding);
    }

    /// The `buttons` object as it is written: one binding, or a list with the twins.
    pub fn buttons_value(&self) -> Value {
        let mut out = serde_json::Map::new();
        for (control, binding) in &self.buttons {
            let twins = self.extra.get(control).filter(|t| !t.is_empty());
            let value = match twins {
                None => serde_json::to_value(binding).unwrap_or(Value::Null),
                Some(twins) => Value::Array(
                    std::iter::once(binding)
                        .chain(twins.iter())
                        .map(|b| serde_json::to_value(b).unwrap_or(Value::Null))
                        .collect(),
                ),
            };
            out.insert(control.clone(), value);
        }
        Value::Object(out)
    }

    /// Never fails; junk in one binding slot costs that binding only.
    pub fn from_value(raw: &Value) -> Mapping {
        let Some(object) = raw.as_object() else {
            return Mapping::default();
        };
        let mut buttons = BTreeMap::new();
        let mut extra: BTreeMap<String, Vec<Binding>> = BTreeMap::new();
        if let Some(stored) = object.get("buttons").and_then(Value::as_object) {
            for (control, values) in stored {
                let listed: Vec<Binding> = match values {
                    Value::Array(items) => items
                        .iter()
                        .filter_map(|item| serde_json::from_value::<Binding>(item.clone()).ok())
                        .collect(),
                    other => serde_json::from_value::<Binding>(other.clone())
                        .ok()
                        .into_iter()
                        .collect(),
                };
                let mut listed = listed.into_iter();
                if let Some(first) = listed.next() {
                    buttons.insert(control.clone(), first);
                    let twins: Vec<Binding> = listed.filter(|b| *b != first).collect();
                    if !twins.is_empty() {
                        extra.insert(control.clone(), twins);
                    }
                }
            }
        }
        Mapping {
            buttons,
            extra,
            layout: string_at(object.get("layout")),
            name: string_at(object.get("name")),
        }
    }
}

impl Serialize for Mapping {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = serde_json::json!({
            "buttons": self.buttons_value(),
            "layout": self.layout,
            "name": self.name,
        });
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Mapping {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(Mapping::from_value(&value))
    }
}

/// Everything learned about one model of controller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Profile {
    pub signature: String,
    pub name: String,
    pub icon: String,
    /// evdev ABS code -> calibration.
    pub axes: BTreeMap<u16, AxisCalibration>,
    /// Scope -> capture.
    pub mappings: BTreeMap<String, Mapping>,
    /// User tuning: deadzones, debounce, ignored axes/buttons.
    pub tuning: Tuning,
}

/// What went wrong reading one axis, for a caller that wants to say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedAxis {
    pub code: String,
    pub why: String,
}

impl Profile {
    pub fn buttons(&self) -> BTreeMap<String, Binding> {
        self.mappings
            .get(scope::UNIVERSAL)
            .map(|m| m.buttons.clone())
            .unwrap_or_default()
    }

    pub fn layout(&self) -> &str {
        self.mappings
            .get(scope::UNIVERSAL)
            .map(|m| m.layout.as_str())
            .unwrap_or("")
    }

    /// Whether any scope holds a walk that can drive a menu; a thinner one counts as unwalked.
    pub fn has_bindings(&self) -> bool {
        self.mappings.values().any(Mapping::steers_a_menu)
    }

    /// Scopes holding a walk too thin to drive a menu, which every reader passes over.
    pub fn thin_scopes(&self) -> Vec<String> {
        self.mappings
            .iter()
            .filter(|(_, m)| !m.buttons.is_empty() && !m.steers_a_menu())
            .map(|(scope, _)| scope.clone())
            .collect()
    }

    /// The walk under `scope_key`, if it can drive a menu.
    pub fn usable(&self, scope_key: &str) -> Option<&Mapping> {
        self.mappings.get(scope_key).filter(|m| m.steers_a_menu())
    }

    /// Most specific scope wins; empty and thin scopes skipped.
    pub fn resolve(&self, console: &str, game: &str) -> (String, Mapping) {
        for candidate in scope::order(console, game) {
            if let Some(found) = self.usable(&candidate) {
                return (candidate, found.clone());
            }
        }
        (scope::UNIVERSAL.to_owned(), Mapping::default())
    }

    /// File a capture under a scope, seeding universal from the first generic-layout walk.
    pub fn record(&mut self, scope_key: &str, captured: Mapping) {
        self.mappings.insert(scope_key.to_owned(), captured.clone());
        let universal_is_empty = self
            .mappings
            .get(scope::UNIVERSAL)
            .map(|m| !m.steers_a_menu())
            .unwrap_or(true);
        if scope_key != scope::UNIVERSAL
            && universal_is_empty
            && means_generic(&captured)
            && captured.steers_a_menu()
        {
            self.mappings.insert(scope::UNIVERSAL.to_owned(), captured);
        }
    }

    /// Drop one control's inputs under a scope, or the scope's whole walk; false if none was stored.
    pub fn forget(&mut self, scope_key: &str, control: Option<&str>) -> bool {
        let Some(name) = control else {
            return self.mappings.remove(scope_key).is_some();
        };
        let Some(mapping) = self.mappings.get_mut(scope_key) else {
            return false;
        };
        let had = mapping.buttons.remove(name).is_some();
        let twins = mapping.extra.remove(name).is_some();
        if mapping.buttons.is_empty() {
            self.mappings.remove(scope_key);
        }
        had || twins
    }

    /// Drop a universal walked as a console's layout before `seeding` existed.
    fn unseed_console_copy(&mut self) {
        let copied = self
            .mappings
            .get(scope::UNIVERSAL)
            .is_some_and(|universal| !means_generic(universal));
        if copied {
            self.mappings.remove(scope::UNIVERSAL);
        }
    }

    /// Move GameCube walks from before L and R were filed as the triggers Dolphin reads.
    fn move_gamecube_shoulders(&mut self) {
        let moved = |name: &str| {
            GAMECUBE_MOVES
                .iter()
                .find(|(old, _)| *old == name)
                .map_or(name, |(_, new)| new)
                .to_owned()
        };
        for mapping in self.mappings.values_mut() {
            if mapping.layout != "gamecube" {
                continue;
            }
            mapping.buttons = std::mem::take(&mut mapping.buttons)
                .into_iter()
                .map(|(name, binding)| (moved(&name), binding))
                .collect();
            mapping.extra = std::mem::take(&mut mapping.extra)
                .into_iter()
                .map(|(name, twins)| (moved(&name), twins))
                .collect();
        }
    }

    pub fn to_value(&self) -> Value {
        let universal = self
            .mappings
            .get(scope::UNIVERSAL)
            .cloned()
            .unwrap_or_default();
        let axes: serde_json::Map<String, Value> = self
            .axes
            .iter()
            .map(|(code, cal)| {
                (
                    code.to_string(),
                    serde_json::to_value(cal).unwrap_or(Value::Null),
                )
            })
            .collect();
        let mappings: serde_json::Map<String, Value> = self
            .mappings
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    serde_json::to_value(value).unwrap_or(Value::Null),
                )
            })
            .collect();
        let mut out = serde_json::json!({
            "signature": self.signature,
            "name": self.name,
            "icon": self.icon,
            "axes": axes,
            "mappings": mappings,
            "layout": universal.layout,
            "buttons": universal.buttons_value(),
            "seeding": SEEDING,
            "gamecube": GAMECUBE,
        });
        if !self.tuning.is_default() {
            if let Ok(tuning) = serde_json::to_value(&self.tuning) {
                out["tuning"] = tuning;
            }
        }
        out
    }

    /// Never fails: damaged files cost settings, not existence.
    pub fn from_value(raw: &Value) -> (Profile, Vec<RejectedAxis>) {
        let empty = serde_json::Map::new();
        let object = raw.as_object().unwrap_or(&empty);

        let mut axes = BTreeMap::new();
        let mut rejected = Vec::new();
        if let Some(stored) = object.get("axes").and_then(Value::as_object) {
            for (code, values) in stored {
                let Ok(number) = code.parse::<u16>() else {
                    continue;
                };
                let Ok(cal) = serde_json::from_value::<AxisCalibration>(values.clone()) else {
                    continue;
                };
                if !cal.fits() {
                    rejected.push(RejectedAxis {
                        code: code.clone(),
                        why: format!(
                            "centre {}, range {}..{} is outside what an evdev value can carry",
                            cal.center, cal.minimum, cal.maximum
                        ),
                    });
                    continue;
                }
                axes.insert(number, cal);
            }
        }

        let mut mappings: BTreeMap<String, Mapping> = BTreeMap::new();
        if let Some(stored) = object.get("mappings").and_then(Value::as_object) {
            for (key, values) in stored {
                if values.is_object() {
                    mappings.insert(key.clone(), Mapping::from_value(values));
                }
            }
        }

        if !mappings.contains_key(scope::UNIVERSAL) {
            let legacy = Mapping::from_value(&serde_json::json!({
                "buttons": object.get("buttons").cloned().unwrap_or(Value::Null),
                "layout": object.get("layout").cloned().unwrap_or(Value::Null),
            }));
            if !legacy.buttons.is_empty() || !legacy.layout.is_empty() {
                // A walk from before scopes done as a console's layout was that console's.
                let key = if means_generic(&legacy) {
                    scope::UNIVERSAL.to_owned()
                } else {
                    scope::console(&legacy.layout)
                };
                mappings.entry(key).or_insert(legacy);
            }
        }

        // Junk costs tuning, not profile.
        let tuning = object
            .get("tuning")
            .and_then(|raw| serde_json::from_value(raw.clone()).ok())
            .unwrap_or_default();

        let mut profile = Profile {
            signature: string_at(object.get("signature")),
            name: string_at(object.get("name")),
            icon: string_at(object.get("icon")),
            axes,
            mappings,
            tuning,
        };
        // Only a file from before universal was seeded this way can hold such a copy.
        if object.get("seeding").and_then(Value::as_str) != Some(SEEDING) {
            profile.unseed_console_copy();
        }
        if object.get("gamecube").and_then(Value::as_str) != Some(GAMECUBE) {
            profile.move_gamecube_shoulders();
        }
        (profile, rejected)
    }
}

/// Written by every profile whose universal is only ever seeded from a generic walk.
const SEEDING: &str = "generic";

/// Written by every profile whose GameCube walks file L and R as the triggers.
const GAMECUBE: &str = "triggers";

/// Old GameCube control name -> the one layouts/gamecube.json files it as now.
const GAMECUBE_MOVES: [(&str, &str); 3] = [
    ("leftshoulder", "lefttrigger"),
    ("rightshoulder", "righttrigger"),
    ("righttrigger", "leftshoulder"),
];

/// Whether a walk's controls mean what universal's do: the generic layout, or none recorded.
fn means_generic(mapping: &Mapping) -> bool {
    mapping.layout.is_empty() || mapping.layout == crate::layout::default_id()
}

fn string_at(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// Python's `str.isprintable`; exact match since result is profile filename.
pub fn printable(character: char) -> bool {
    use unicode_general_category::{get_general_category, GeneralCategory::*};
    if character == ' ' {
        return true;
    }
    !matches!(
        get_general_category(character),
        Control
            | Format
            | Surrogate
            | PrivateUse
            | Unassigned
            | LineSeparator
            | ParagraphSeparator
            | SpaceSeparator
    )
}

/// Stable identity for a controller model, across replugs.
pub fn signature(vid: u16, pid: u16, name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| printable(*c)).collect();
    format!("{vid:04x}:{pid:04x}:{}", cleaned.trim())
}

/// Filename for a signature, truncated to 120 chars + .json suffix.
pub fn filename(signature: &str) -> String {
    let mut out = String::with_capacity(signature.len());
    let mut in_run = false;
    for character in signature.chars() {
        let keep = character.is_ascii_alphanumeric()
            || character == '.'
            || character == '_'
            || character == '-';
        if keep {
            out.push(character);
            in_run = false;
        } else if !in_run {
            out.push('_');
            in_run = true;
        }
    }
    let truncated: String = out.chars().take(120).collect();
    format!("{truncated}.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::Binding;

    /// Confirm, back and the d-pad, on buttons nothing else in these tests uses.
    fn steering() -> BTreeMap<String, Binding> {
        [
            ("a", 90),
            ("b", 91),
            ("dpup", 92),
            ("dpdown", 93),
            ("dpleft", 94),
            ("dpright", 95),
        ]
        .into_iter()
        .map(|(control, index)| (control.to_owned(), Binding::button(index)))
        .collect()
    }

    /// One control and nothing else: a walk too thin to drive anything.
    fn one(control: &str, index: i32) -> Mapping {
        Mapping {
            buttons: [(control.to_owned(), Binding::button(index))]
                .into_iter()
                .collect(),
            layout: "n64".to_owned(),
            ..Mapping::default()
        }
    }

    /// A walk that drives a menu, with `control` on button `index`.
    fn capture(control: &str, index: i32) -> Mapping {
        let mut buttons = steering();
        buttons.insert(control.to_owned(), Binding::button(index));
        Mapping {
            buttons,
            extra: BTreeMap::new(),
            layout: "n64".to_owned(),
            name: String::new(),
        }
    }

    #[test]
    fn a_control_with_one_input_is_written_as_it_always_was() {
        let mapping = capture("a", 3);
        let value = mapping.buttons_value();
        assert_eq!(value["a"]["kind"], "button");
        assert!(
            !value["a"].is_array(),
            "no list where there is nothing to list"
        );
        assert_eq!(
            Mapping::from_value(&serde_json::to_value(&mapping).expect("json")),
            mapping
        );
    }

    #[test]
    fn a_second_input_is_a_list_whose_first_entry_is_the_binding() {
        let mut mapping = capture("rightshoulder", 5);
        mapping.add("rightshoulder", Binding::axis(5, 1));
        assert_eq!(
            mapping.buttons["rightshoulder"],
            Binding::button(5),
            "the first is unmoved"
        );
        assert_eq!(mapping.extra["rightshoulder"], vec![Binding::axis(5, 1)]);
        let value = mapping.buttons_value();
        let listed = value["rightshoulder"].as_array().expect("a list");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["kind"], "button");
        assert_eq!(listed[1]["kind"], "axis");
        assert_eq!(
            Mapping::from_value(&serde_json::to_value(&mapping).expect("json")),
            mapping
        );
        assert_eq!(
            mapping.all("rightshoulder"),
            vec![Binding::button(5), Binding::axis(5, 1)]
        );
    }

    #[test]
    fn the_first_input_a_control_gets_is_its_binding_and_the_same_one_twice_is_once() {
        let mut mapping = Mapping::default();
        mapping.add("a", Binding::button(1));
        assert_eq!(mapping.buttons["a"], Binding::button(1));
        assert!(mapping.extra.is_empty(), "the first is not a twin");
        mapping.add("a", Binding::button(1));
        assert!(
            mapping.extra.is_empty(),
            "rebinding the same input changes nothing"
        );
        mapping.add("a", Binding::button(2));
        mapping.add("a", Binding::button(2));
        assert_eq!(
            mapping.extra["a"],
            vec![Binding::button(2)],
            "and neither does twice"
        );
    }

    #[test]
    fn a_list_read_back_keeps_only_what_a_binding_can_be() {
        let raw = serde_json::json!({
            "buttons": {"a": [{"kind": "button", "index": 1}, "nonsense", {"kind": "hat", "index": 0, "value": 2}]},
            "layout": "n64"
        });
        let mapping = Mapping::from_value(&raw);
        assert_eq!(mapping.buttons["a"], Binding::button(1));
        assert_eq!(mapping.extra["a"], vec![Binding::hat(0, 2)]);
    }

    #[test]
    fn an_empty_list_leaves_the_control_unbound_rather_than_half_bound() {
        let raw = serde_json::json!({"buttons": {"a": []}, "layout": "n64"});
        let mapping = Mapping::from_value(&raw);
        assert!(mapping.buttons.is_empty() && mapping.extra.is_empty());
    }

    #[test]
    fn a_signature_is_the_ids_and_the_printable_name() {
        assert_eq!(
            signature(0x0079, 0x1879, "N64 Adapter"),
            "0079:1879:N64 Adapter"
        );
    }

    #[test]
    fn a_control_character_in_a_name_is_stripped_before_the_name_is_trimmed() {
        assert_eq!(signature(1, 2, "\u{18} Pad"), "0001:0002:Pad");
        assert_eq!(signature(1, 2, "  Pad  "), "0001:0002:Pad");
    }

    #[test]
    fn a_space_inside_a_name_is_printable_and_kept() {
        assert!(printable(' '));
        assert_eq!(
            signature(1, 2, "Pro Controller"),
            "0001:0002:Pro Controller"
        );
    }

    #[test]
    fn the_unprintable_categories_are_the_ones_python_names() {
        for character in [
            '\u{0}', '\u{1b}', '\u{7f}', '\u{200b}', '\u{feff}', '\u{2028}', '\u{2029}', '\u{a0}',
            '\u{e000}',
        ] {
            assert!(!printable(character), "{character:?} must not be printable");
        }
        for character in ['a', 'Z', '0', '-', 'é', '日', '🎮'] {
            assert!(printable(character), "{character:?} must be printable");
        }
    }

    #[test]
    fn a_filename_keeps_only_what_a_filesystem_is_happy_with() {
        assert_eq!(
            filename("0079:1879:N64 Adapter"),
            "0079_1879_N64_Adapter.json"
        );
        assert_eq!(filename("a/b\\c"), "a_b_c.json");
    }

    #[test]
    fn runs_of_forbidden_characters_collapse_to_one_underscore() {
        assert_eq!(filename("a:::b"), "a_b.json");
        assert_eq!(filename("a   b"), "a_b.json");
    }

    #[test]
    fn an_absurd_name_cannot_produce_a_filename_the_filesystem_refuses() {
        let long = filename(&"x".repeat(500));
        assert_eq!(long.len(), 125, "120 characters plus .json");
        assert!(long.ends_with(".json"));
    }

    #[test]
    fn resolution_prefers_the_most_specific_scope_that_has_bindings() {
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, capture("a", 1));
        profile.record("console:n64", capture("a", 2));
        profile.record("game:n64/mario", capture("a", 3));

        assert_eq!(profile.resolve("n64", "n64/mario").0, "game:n64/mario");
        assert_eq!(profile.resolve("n64", "").0, "console:n64");
        assert_eq!(profile.resolve("", "").0, scope::UNIVERSAL);
        assert_eq!(profile.resolve("snes", "").0, scope::UNIVERSAL);
    }

    #[test]
    fn an_empty_capture_does_not_shadow_a_general_one_that_has_bindings() {
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, capture("a", 1));
        profile
            .mappings
            .insert("console:n64".to_owned(), Mapping::default());
        let (found, mapping) = profile.resolve("n64", "");
        assert_eq!(found, scope::UNIVERSAL);
        assert_eq!(mapping.buttons["a"], Binding::button(1));
    }

    #[test]
    fn nothing_captured_resolves_to_an_empty_universal_mapping() {
        let profile = Profile::default();
        let (found, mapping) = profile.resolve("n64", "n64/mario");
        assert_eq!(found, scope::UNIVERSAL);
        assert!(mapping.buttons.is_empty());
    }

    /// The Deck's file from 2026-12-20: a walk ended three presses in, under both scopes.
    fn three_presses() -> Mapping {
        Mapping {
            buttons: [("a", 0), ("b", 1), ("x", 2)]
                .into_iter()
                .map(|(control, index)| (control.to_owned(), Binding::button(index)))
                .collect(),
            layout: "generic".to_owned(),
            ..Mapping::default()
        }
    }

    #[test]
    fn a_walk_needs_confirm_back_and_four_directions_to_drive_a_menu() {
        assert!(!three_presses().steers_a_menu());
        assert!(capture("x", 2).steers_a_menu());
        let mut by_stick = three_presses();
        for half in [
            "leftstick_up",
            "leftstick_down",
            "leftstick_left",
            "leftstick_right",
        ] {
            by_stick.buttons.insert(half.to_owned(), Binding::button(7));
        }
        assert!(by_stick.steers_a_menu());
        by_stick.buttons.remove("b");
        assert!(!by_stick.steers_a_menu());
    }

    #[test]
    fn a_profile_holding_only_a_thin_walk_reads_as_unwalked() {
        let mut profile = Profile::default();
        profile
            .mappings
            .insert(scope::UNIVERSAL.to_owned(), three_presses());
        profile
            .mappings
            .insert("console:generic".to_owned(), three_presses());
        assert!(!profile.has_bindings());
        assert_eq!(profile.thin_scopes(), vec!["", "console:generic"]);
        let (found, mapping) = profile.resolve("generic", "");
        assert_eq!(found, scope::UNIVERSAL);
        assert!(
            mapping.buttons.is_empty(),
            "the pad's own controls drive it"
        );
    }

    #[test]
    fn a_thin_game_walk_falls_through_to_the_whole_one_beneath_it() {
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, capture("x", 2));
        profile
            .mappings
            .insert("console:n64".to_owned(), three_presses());
        assert_eq!(profile.resolve("n64", "").0, scope::UNIVERSAL);
    }

    #[test]
    fn a_thin_walk_never_becomes_the_default_and_a_whole_one_replaces_a_thin_default() {
        let mut profile = Profile::default();
        profile.record("console:snes", three_presses());
        assert!(!profile.mappings.contains_key(scope::UNIVERSAL));
        profile
            .mappings
            .insert(scope::UNIVERSAL.to_owned(), three_presses());
        profile.record("console:snes", walked("generic", "x", 2));
        assert!(profile.mappings[scope::UNIVERSAL].steers_a_menu());
    }

    #[test]
    fn one_more_input_on_an_unwalked_pad_keeps_every_other_control() {
        let own = crate::xbox::own_bindings(
            &[
                0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13A, 0x13B, 0x220, 0x221, 0x222, 0x223,
                0x225,
            ],
            &BTreeMap::new(),
            crate::standard::Faces::Positional,
        );
        let mut mapping = Mapping::default();
        let r4 = Binding::button(12);
        mapping.add_beside(&own, "a", r4);
        assert_eq!(mapping.all("a"), [own[&crate::Control::A], r4]);
        assert_eq!(mapping.buttons["b"], own[&crate::Control::B]);
        assert_eq!(mapping.buttons.len(), own.len());
        assert!(mapping.steers_a_menu());
    }

    #[test]
    fn one_more_input_on_a_walk_leaves_the_walk_as_it_was() {
        let mut mapping = capture("x", 2);
        let before = mapping.buttons.clone();
        mapping.add_beside(&BTreeMap::new(), "a", Binding::button(30));
        assert_eq!(mapping.buttons, before);
        assert_eq!(mapping.all("a"), [Binding::button(90), Binding::button(30)]);
    }

    fn walked(layout: &str, control: &str, index: i32) -> Mapping {
        Mapping {
            layout: layout.to_owned(),
            ..capture(control, index)
        }
    }

    #[test]
    fn the_first_generic_walk_becomes_the_default_whatever_scope_it_was_for() {
        let mut profile = Profile::default();
        profile.record("console:snes", walked("generic", "leftshoulder", 4));
        assert_eq!(profile.buttons()["leftshoulder"], Binding::button(4));
        assert_eq!(profile.resolve("n64", "").0, scope::UNIVERSAL);
    }

    #[test]
    fn a_generic_walk_with_both_sticks_still_seeds_the_default_and_keeps_them() {
        let mut walk = walked("generic", "a", 0);
        for (control, index, value) in [
            ("leftstick_up", 1, -1),
            ("leftstick_down", 1, 1),
            ("rightstick_left", 3, -1),
            ("rightstick_right", 3, 1),
        ] {
            walk.buttons
                .insert(control.to_owned(), Binding::axis(index, value));
        }
        let mut profile = Profile::default();
        profile.record("console:snes", walk.clone());
        let (read, _) = Profile::from_value(&profile.to_value());
        assert_eq!(read.resolve("n64", "").0, scope::UNIVERSAL);
        assert_eq!(
            read.buttons(),
            walk.buttons,
            "the sticks did not survive the file"
        );
    }

    #[test]
    fn a_consoles_walk_is_that_consoles_and_never_the_default() {
        let mut profile = Profile::default();
        profile.record("console:gamecube", walked("gamecube", "leftshoulder", 2));
        assert!(
            profile.buttons().is_empty(),
            "universal was seeded from GameCube"
        );
        let (scope, mapping) = profile.resolve("n64", "");
        assert_eq!(scope, scope::UNIVERSAL);
        assert!(
            mapping.buttons.is_empty(),
            "an empty universal is what falls through to the pad's own mapping"
        );
        assert_eq!(
            profile.resolve("gamecube", "").1.buttons["leftshoulder"],
            Binding::button(2)
        );
    }

    #[test]
    fn a_default_seeded_from_a_console_is_dropped_when_the_profile_is_read() {
        let mut seeded = Profile::default();
        let gamecube = walked("gamecube", "leftshoulder", 2);
        seeded
            .mappings
            .insert("console:gamecube".to_owned(), gamecube.clone());
        seeded
            .mappings
            .insert(scope::UNIVERSAL.to_owned(), gamecube);
        let mut old = seeded.to_value();
        old.as_object_mut().map(|file| file.remove("seeding"));
        let (read, _) = Profile::from_value(&old);
        assert!(!read.mappings.contains_key(scope::UNIVERSAL), "{read:?}");
        assert!(read.mappings.contains_key("console:gamecube"));
    }

    #[test]
    fn an_old_gamecube_walk_moves_l_and_r_onto_the_triggers_dolphin_reads() {
        let mut old = Profile::default();
        let mut gamecube = walked("gamecube", "leftshoulder", 4);
        gamecube.add("rightshoulder", Binding::button(5));
        gamecube.add("righttrigger", Binding::button(7));
        gamecube.add("righttrigger", Binding::button(8));
        old.mappings.insert("console:gamecube".to_owned(), gamecube);
        old.mappings
            .insert("console:snes".to_owned(), walked("snes", "leftshoulder", 4));
        let mut file = old.to_value();
        file.as_object_mut().map(|file| file.remove("gamecube"));
        let (read, _) = Profile::from_value(&file);
        let moved = &read.mappings["console:gamecube"];
        assert_eq!(moved.all("lefttrigger"), [Binding::button(4)]);
        assert_eq!(moved.all("righttrigger"), [Binding::button(5)]);
        assert_eq!(
            moved.all("leftshoulder"),
            [Binding::button(7), Binding::button(8)]
        );
        assert!(!moved.buttons.contains_key("rightshoulder"));
        assert_eq!(
            read.mappings["console:snes"].all("leftshoulder"),
            [Binding::button(4)]
        );
        let (again, _) = Profile::from_value(&read.to_value());
        assert_eq!(&again.mappings["console:gamecube"], moved, "moved twice");
    }

    #[test]
    fn an_old_seeded_default_is_dropped_whatever_its_console_binds_now() {
        let mut seeded = Profile::default();
        seeded.mappings.insert(
            scope::UNIVERSAL.to_owned(),
            walked("gamecube", "leftshoulder", 2),
        );
        seeded.mappings.insert(
            "console:gamecube".to_owned(),
            walked("gamecube", "leftstick_up", 7),
        );
        let mut old = seeded.to_value();
        old.as_object_mut().map(|file| file.remove("seeding"));
        let (read, _) = Profile::from_value(&old);
        assert!(!read.mappings.contains_key(scope::UNIVERSAL), "{read:?}");
        assert!(read.mappings.contains_key("console:gamecube"));
        let mut alone = Profile::default();
        alone.mappings.insert(
            scope::UNIVERSAL.to_owned(),
            walked("n64", "leftshoulder", 2),
        );
        let mut old = alone.to_value();
        old.as_object_mut().map(|file| file.remove("seeding"));
        assert!(Profile::from_value(&old).0.mappings.is_empty());
        let mut generic = Profile::default();
        generic.mappings.insert(
            scope::UNIVERSAL.to_owned(),
            walked("generic", "leftshoulder", 2),
        );
        let mut old = generic.to_value();
        old.as_object_mut().map(|file| file.remove("seeding"));
        assert_eq!(
            Profile::from_value(&old).0.buttons()["leftshoulder"],
            Binding::button(2)
        );
    }

    #[test]
    fn a_default_from_before_scopes_is_kept_only_as_a_generic_walk() {
        let leftshoulder = serde_json::json!({"leftshoulder": {"kind": "button", "index": 2}});
        let console = serde_json::json!({"buttons": leftshoulder, "layout": "gamecube"});
        let (profile, _) = Profile::from_value(&console);
        assert!(
            !profile.mappings.contains_key(scope::UNIVERSAL),
            "{profile:?}"
        );
        let generic = serde_json::json!({"buttons": leftshoulder, "layout": "generic"});
        let (profile, _) = Profile::from_value(&generic);
        assert_eq!(profile.buttons()["leftshoulder"], Binding::button(2));
        let unsaid = serde_json::json!({"buttons": leftshoulder});
        let (profile, _) = Profile::from_value(&unsaid);
        assert_eq!(profile.buttons()["leftshoulder"], Binding::button(2));
    }

    #[test]
    fn a_default_somebody_walked_for_itself_is_kept_whatever_its_layout() {
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, walked("gamecube", "leftshoulder", 2));
        profile.record("console:gamecube", walked("gamecube", "leftshoulder", 2));
        let (read, _) = Profile::from_value(&profile.to_value());
        assert_eq!(
            read.buttons()["leftshoulder"],
            Binding::button(2),
            "a default walked the same as a console's was taken for a seeded copy"
        );
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, walked("gamecube", "leftshoulder", 2));
        profile.record("console:gamecube", walked("gamecube", "leftshoulder", 3));
        let (read, _) = Profile::from_value(&profile.to_value());
        assert_eq!(read.buttons()["leftshoulder"], Binding::button(2));
        let mut profile = Profile::default();
        profile.record("console:ps2", walked("generic", "a", 0));
        let (read, _) = Profile::from_value(&profile.to_value());
        assert_eq!(read.buttons()["a"], Binding::button(0));
    }

    #[test]
    fn a_later_capture_does_not_disturb_an_existing_default() {
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, capture("a", 1));
        profile.record("console:n64", capture("a", 9));
        assert_eq!(
            profile.buttons()["a"],
            Binding::button(1),
            "the default moved"
        );
        assert_eq!(
            profile.resolve("n64", "").1.buttons["a"],
            Binding::button(9)
        );
    }

    #[test]
    fn a_pad_mapped_only_for_one_console_counts_as_configured() {
        let mut profile = Profile::default();
        assert!(!profile.has_bindings());
        profile.record("console:n64", capture("a", 1));
        assert!(profile.has_bindings());
    }

    #[test]
    fn a_profile_that_is_not_an_object_reads_as_an_empty_one() {
        for raw in [
            Value::Null,
            serde_json::json!([1, 2]),
            serde_json::json!("text"),
        ] {
            let (profile, rejected) = Profile::from_value(&raw);
            assert_eq!(profile, Profile::default());
            assert!(rejected.is_empty());
        }
    }

    #[test]
    fn junk_in_one_axis_slot_costs_that_axis_and_nothing_else() {
        let raw = serde_json::json!({
            "signature": "s",
            "axes": {
                "0": {"center": 128, "min": 0, "max": 255},
                "1": "not an object",
                "2": {"center": 1},
                "notanumber": {"center": 128, "min": 0, "max": 255},
            }
        });
        let (profile, _) = Profile::from_value(&raw);
        assert_eq!(profile.axes.len(), 1);
        assert!(profile.axes.contains_key(&0));
    }

    #[test]
    fn an_axis_no_evdev_value_can_carry_is_reported_and_dropped() {
        let raw = serde_json::json!({
            "axes": {"0": {"center": 0, "min": -2147483648, "max": 2147483647}}
        });
        let (profile, rejected) = Profile::from_value(&raw);
        assert_eq!(profile.axes.len(), 1, "the i32 extremes are carryable");
        assert!(rejected.is_empty());
    }

    #[test]
    fn a_profile_written_before_scopes_is_migrated_on_the_way_in() {
        let raw = serde_json::json!({
            "signature": "0079:1879:Pad",
            "layout": "n64",
            "buttons": {
                "a": {"kind": "button", "index": 1},
                "b": {"kind": "button", "index": 2},
                "dpup": {"kind": "button", "index": 3},
                "dpdown": {"kind": "button", "index": 4},
                "dpleft": {"kind": "button", "index": 5},
                "dpright": {"kind": "button", "index": 6},
            },
        });
        let (profile, _) = Profile::from_value(&raw);
        assert_eq!(profile.layout(), "");
        assert!(profile.buttons().is_empty());
        let (scope, mapping) = profile.resolve("n64", "");
        assert_eq!(scope, "console:n64");
        assert_eq!(mapping.buttons["a"], Binding::button(1));
        assert_eq!(profile.resolve("", "").0, scope::UNIVERSAL);
    }

    #[test]
    fn a_legacy_profile_with_nothing_in_it_gains_no_empty_universal_mapping() {
        let (profile, _) = Profile::from_value(&serde_json::json!({"signature": "s"}));
        assert!(profile.mappings.is_empty());
        assert!(!profile.has_bindings());
    }

    #[test]
    fn a_stored_profile_round_trips_through_its_json() {
        let mut profile = Profile {
            signature: "0079:1879:Pad".to_owned(),
            name: "Pad".to_owned(),
            icon: "n64".to_owned(),
            axes: [(0u16, AxisCalibration::new(174, 0, 255).with_reach(20, 250))]
                .into_iter()
                .collect(),
            mappings: BTreeMap::new(),
            tuning: Tuning {
                deadzone: BTreeMap::from([(0, 0.15)]),
                debounce_ms: 25,
                ..Tuning::default()
            },
        };
        profile.record(scope::UNIVERSAL, capture("a", 1));
        profile.record("console:n64", capture("b", 2));

        let value = profile.to_value();
        let (back, rejected) = Profile::from_value(&value);
        assert!(rejected.is_empty());
        assert_eq!(back, profile);
    }

    #[test]
    fn the_stored_axes_use_the_key_names_a_users_file_already_has() {
        let profile = Profile {
            axes: [(3u16, AxisCalibration::new(128, 0, 255))]
                .into_iter()
                .collect(),
            ..Profile::default()
        };
        let value = profile.to_value();
        let axis = &value["axes"]["3"];
        assert!(
            axis.get("min").is_some(),
            "renaming this orphans every stored axis"
        );
        assert!(axis.get("max").is_some());
        assert_eq!(axis["center"], 128);
    }

    #[test]
    fn the_rollback_keys_are_written_beside_the_scoped_ones() {
        let mut profile = Profile::default();
        profile.record(scope::UNIVERSAL, capture("a", 1));
        let value = profile.to_value();
        assert_eq!(value["layout"], "n64");
        assert_eq!(value["buttons"]["a"]["index"], 1);
        assert!(value["mappings"][""]["buttons"]["a"].is_object());
    }

    #[test]
    fn forgetting_a_control_drops_its_second_inputs_and_nothing_else() {
        let mut profile = Profile::default();
        let mut mapping = one("a", 1);
        mapping.add("b", Binding::button(2));
        mapping.add("a", Binding::button(19));
        profile.record("console:xboxseries", mapping);
        assert!(profile.forget("console:xboxseries", Some("a")));
        let left = &profile.mappings["console:xboxseries"];
        assert!(left.all("a").is_empty(), "R4 went with A");
        assert_eq!(left.all("b"), [Binding::button(2)]);
        assert!(
            !profile.forget("console:xboxseries", Some("a")),
            "nothing left to forget"
        );
    }

    #[test]
    fn forgetting_the_last_control_or_the_scope_drops_the_scope() {
        let mut profile = Profile::default();
        profile.record("console:n64", one("a", 1));
        profile.record("game:x", one("a", 1));
        assert!(profile.forget("console:n64", Some("a")));
        assert!(!profile.mappings.contains_key("console:n64"));
        assert!(profile.forget("game:x", None));
        assert!(!profile.mappings.contains_key("game:x"));
        assert!(!profile.forget("game:x", None));
    }

    #[test]
    fn a_control_name_danstick_no_longer_knows_costs_that_binding_only() {
        let mapping = Mapping::from_value(&serde_json::json!({
            "buttons": {
                "a": {"kind": "button", "index": 1},
                "misc2": {"kind": "button", "index": 2},
            }
        }));
        assert_eq!(mapping.buttons.len(), 2, "kept on disk");
        assert_eq!(mapping.resolved().len(), 1, "but only one is a control");
    }
}

#[cfg(test)]
mod divergences {
    //! Intentional differences from Python implementation.
    use super::*;

    #[test]
    fn a_field_that_is_not_a_string_reads_as_empty_rather_than_as_its_repr() {
        let raw = serde_json::json!({"signature": 5, "name": null, "icon": ["x"]});
        let (profile, _) = Profile::from_value(&raw);
        assert_eq!(profile.signature, "");
        assert_eq!(profile.name, "");
        assert_eq!(profile.icon, "");
    }

    #[test]
    fn an_untuned_profile_writes_no_tuning_key() {
        let value = Profile::default().to_value();
        assert!(value.get("tuning").is_none());
    }

    #[test]
    fn junk_under_tuning_costs_the_tuning_and_not_the_profile() {
        let (profile, _) = Profile::from_value(&serde_json::json!({
            "signature": "s",
            "icon": "n64",
            "tuning": {"deadzone": "lots", "debounce_ms": -3}
        }));
        assert_eq!(profile.icon, "n64");
        assert!(profile.tuning.is_default());
        let (profile, _) = Profile::from_value(&serde_json::json!({"tuning": 7}));
        assert!(profile.tuning.is_default());
    }
}
