//! SDL GUID and controller database format.

use std::collections::BTreeMap;

use crate::binding::{axis_index, Binding, HAT_CODES};
use crate::control::{Control, CANONICAL_ORDER};
use crate::fields::Fields;

/// CRC-16/ARC in GUID bytes 2-3; unmatched GUID never loads.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for byte in data {
        crc ^= u16::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// GUID as SDL computes it: 16 LE 16-bit fields, name checksum second.
pub fn guid(bus: u16, vendor: u16, product: u16, version: u16, name: &str) -> String {
    let words = [
        bus,
        crc16(name.as_bytes()),
        vendor,
        0,
        product,
        0,
        version,
        0,
    ];
    let mut out = String::with_capacity(32);
    for word in words {
        out.push_str(&format!("{:02x}{:02x}", word & 0xFF, (word >> 8) & 0xFF));
    }
    out
}

/// evdev ABS code to SDL stick field.
pub const STICK_AXES: [(u16, &str); 4] = [
    (0x00, "leftx"),  // ABS_X
    (0x01, "lefty"),  // ABS_Y
    (0x03, "rightx"), // ABS_RX
    (0x04, "righty"), // ABS_RY
];

/// One axis's declared travel plus where it sits untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxisSpan {
    pub minimum: i32,
    pub maximum: i32,
    pub rest: i32,
}

impl AxisSpan {
    pub const fn new(minimum: i32, maximum: i32, rest: i32) -> Self {
        AxisSpan {
            minimum,
            maximum,
            rest,
        }
    }

    /// A hat reports -1, 0 or 1; anything wider on a hat code is not a d-pad.
    pub const fn is_hat_sized(&self) -> bool {
        self.minimum >= -1 && self.maximum <= 1
    }

    /// Stick (centred) vs trigger (at end): codes cannot express this alone.
    pub fn rests_centred(&self) -> bool {
        if self.maximum <= self.minimum {
            return false;
        }
        let half = (f64::from(self.maximum) - f64::from(self.minimum)) / 2.0;
        let middle = (f64::from(self.minimum) + f64::from(self.maximum)) / 2.0;
        let offset = (f64::from(self.rest) - middle) / half;
        offset.abs() <= STICK_REST_TOLERANCE
    }
}

/// Stick tolerance from centre: 0.5 is wide berth around trigger threshold.
pub const STICK_REST_TOLERANCE: f64 = 0.5;

/// Stick fields: refuse triggers and captured axes.
pub fn stick_fields(
    axis_codes: &[u16],
    bindings: &BTreeMap<Control, Binding>,
    axes: Option<&BTreeMap<u16, AxisSpan>>,
) -> Fields {
    let taken: Vec<i32> = bindings
        .values()
        .filter(|binding| binding.kind == crate::binding::BindingKind::Axis)
        .map(|binding| binding.index)
        .collect();

    // A stick a capture named in halves is that stick, even if the halves aren't axes.
    let halved = |field: &str| {
        bindings
            .keys()
            .any(|control| control.sdl_field().strip_prefix(['+', '-']) == Some(field))
    };

    let mut fields = Fields::new();
    for (code, field) in STICK_AXES {
        if !axis_codes.contains(&code) {
            continue;
        }
        let Some(index) = axis_index(axis_codes, code) else {
            continue;
        };
        if taken.contains(&index) || halved(field) {
            continue;
        }
        if let Some(span) = axes.and_then(|axes| axes.get(&code)) {
            if !span.rests_centred() {
                continue;
            }
        }
        fields.insert(field, format!("a{index}"));
    }
    fields
}

/// Chars that break SDL database parsing or line framing.
const NAME_FORBIDDEN: [char; 11] = [
    ',', '\n', '\r', '\x0b', '\x0c', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];

/// A device name with everything that could break the framing removed.
pub fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !NAME_FORBIDDEN.contains(c))
        .collect()
}

/// Database line from plain field:target pairs; preserves unknown fields.
pub fn line(guid: &str, name: &str, fields: &Fields, platform: &str) -> String {
    let mut parts: Vec<String> = vec![guid.to_owned(), clean_name(name)];
    for (field, target) in fields.iter() {
        parts.push(format!("{field}:{target}"));
    }
    parts.push(format!("platform:{platform}"));
    parts.join(",") + ","
}

/// Parse database line, tolerating user comments and blank lines.
pub fn parse_line(raw: &str) -> Option<(String, String, Fields)> {
    let stripped = raw.trim();
    if stripped.is_empty() || stripped.starts_with('#') {
        return None;
    }
    let parts: Vec<&str> = stripped.split(',').collect();
    if parts.len() < 2 || parts[0].len() != 32 {
        return None;
    }
    let mut fields = Fields::new();
    for part in &parts[2..] {
        if let Some((field, target)) = part.split_once(':') {
            let (field, target) = (field.trim(), target.trim());
            if !field.is_empty() && !target.is_empty() {
                fields.insert(field, target);
            }
        }
    }
    Some((parts[0].to_lowercase(), parts[1].to_owned(), fields))
}

/// Database line from bindings; unexpressible bindings left out, not fatal.
pub fn mapping_line(
    guid: &str,
    name: &str,
    bindings: &BTreeMap<Control, Binding>,
    platform: &str,
    sticks: Option<&Fields>,
) -> String {
    mapping_line_over(guid, name, bindings, platform, sticks, None)
}

/// [`mapping_line`], with an axis that rests at an end spelled as the whole axis.
pub fn mapping_line_over(
    guid: &str,
    name: &str,
    bindings: &BTreeMap<Control, Binding>,
    platform: &str,
    sticks: Option<&Fields>,
    spans: Option<&BTreeMap<u16, AxisSpan>>,
) -> String {
    let mut fields = Fields::new();
    for control in CANONICAL_ORDER {
        if let Some(binding) = bindings.get(&control) {
            if let Ok(target) = spelled_over(binding, spans) {
                fields.insert(control.sdl_field(), target);
            }
        }
    }
    if let Some(sticks) = sticks {
        fields.extend(sticks);
    }
    line(guid, name, &fields, platform)
}

/// A binding's SDL target; an axis resting at an end is whole, as `+a2` is only its top half.
pub fn spelled_over(
    binding: &Binding,
    spans: Option<&BTreeMap<u16, AxisSpan>>,
) -> Result<String, crate::binding::Unspellable> {
    if binding.kind != crate::binding::BindingKind::Axis {
        return binding.sdl();
    }
    let mut codes: Vec<u16> = spans
        .map(|spans| {
            spans
                .keys()
                .copied()
                .filter(|c| !HAT_CODES.contains(c))
                .collect()
        })
        .unwrap_or_default();
    codes.sort_unstable();
    let span = usize::try_from(binding.index)
        .ok()
        .and_then(|i| codes.get(i))
        .and_then(|code| spans.and_then(|spans| spans.get(code)));
    match span {
        Some(span) if span.maximum > span.minimum && !span.rests_centred() => {
            let invert = if binding.value < 0 { "~" } else { "" };
            Ok(format!("a{}{invert}", binding.index))
        }
        _ => binding.sdl(),
    }
}

/// Whether `text` is an SDL GUID: thirty-two hex digits and nothing else.
pub fn is_guid(text: &str) -> bool {
    text.len() == 32 && text.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guid_is_thirty_two_hex_digits_and_nothing_else() {
        assert!(super::is_guid("030000005e0400008e02000010010000"));
        assert!(super::is_guid("030000005E0400008E02000010010000"), "case");
        assert!(!super::is_guid(""));
        assert!(!super::is_guid("030000005e0400008e0200001001000"), "31");
        assert!(!super::is_guid("030000005e0400008e020000100100000"), "33");
        assert!(!super::is_guid("030000005e0400008e02000010010g00"), "g");
        assert!(
            !super::is_guid("0x3/0/3/0;;\nVirtualMouse3\n  X: 0x2/0/0"),
            "a config line in a guid's clothing"
        );
    }
    use crate::binding::Binding;

    const REAL_GUID: &str = "0600c9a7790000007918000001000000";
    // The name SDL saw when it wrote REAL_GUID, before the project was renamed.
    const REAL_NAME: &str = "padmap Player 1";
    const BUS_VIRTUAL: u16 = 0x06;

    #[test]
    fn the_guid_matches_one_sdl_wrote_itself() {
        let computed = guid(BUS_VIRTUAL, 0x0079, 0x1879, 0x0001, REAL_NAME);
        assert_eq!(
            computed, REAL_GUID,
            "a mapping written under a wrong GUID is never matched, and SDL \
             does not complain"
        );
    }

    #[test]
    fn the_name_checksum_is_actually_doing_something() {
        let one = guid(BUS_VIRTUAL, 0x0079, 0x1879, 1, "danstick Player 1");
        let two = guid(BUS_VIRTUAL, 0x0079, 0x1879, 1, "danstick Player 2");
        assert_ne!(one, two);
        assert_eq!(&one[..4], &two[..4], "the bus moved");
        assert_eq!(
            &one[8..],
            &two[8..],
            "something other than the checksum moved"
        );
    }

    #[test]
    fn the_bus_is_the_first_field_and_changing_it_changes_the_guid() {
        let usb = guid(0x03, 0x0079, 0x1830, 0x0110, "Arcade Fightstick F300");
        let virt = guid(0x06, 0x0079, 0x1830, 0x0110, "Arcade Fightstick F300");
        assert_eq!(&usb[..4], "0300");
        assert_eq!(&virt[..4], "0600");
        assert_ne!(usb, virt);
    }

    #[test]
    fn a_guid_is_always_thirty_two_hex_characters() {
        for name in ["", "x", &"long".repeat(64)] {
            let computed = guid(0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, name);
            assert_eq!(computed.len(), 32);
            assert!(computed.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn crc16_is_the_arc_variant() {
        assert_eq!(crc16(b"123456789"), 0xBB3D);
        assert_eq!(crc16(b""), 0x0000);
    }

    #[test]
    fn a_comma_in_a_name_cannot_split_the_fields() {
        let built = line(REAL_GUID, "Evil, Pad", &Fields::new(), "Linux");
        assert_eq!(built.split(',').count() - 1, 3, "guid, name, platform");
        assert!(built.contains("Evil Pad"));
    }

    #[test]
    fn a_newline_in_a_name_cannot_produce_two_physical_lines() {
        for bad in ['\n', '\r', '\x0b', '\x0c', '\u{85}', '\u{2028}', '\u{2029}'] {
            let name = format!("Pad{bad}Two");
            let built = line(REAL_GUID, &name, &Fields::new(), "Linux");
            assert_eq!(built.lines().count(), 1, "{bad:?} split the line");
            assert!(!built.contains(bad), "{bad:?} survived into the line");
        }
    }

    #[test]
    fn a_line_round_trips_through_the_parser() {
        let fields: Fields = [("a", "b1"), ("b", "b2")].into_iter().collect();
        let built = line(REAL_GUID, REAL_NAME, &fields, "Linux");
        let (parsed_guid, parsed_name, parsed_fields) =
            parse_line(&built).expect("the line we just built must parse");
        assert_eq!(parsed_guid, REAL_GUID);
        assert_eq!(parsed_name, REAL_NAME);
        assert_eq!(parsed_fields.get("a"), Some("b1"));
        assert_eq!(parsed_fields.get("platform"), Some("Linux"));
    }

    #[test]
    fn the_parser_tolerates_what_a_real_file_contains() {
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("   "), None);
        assert_eq!(parse_line("# a comment"), None);
        assert_eq!(parse_line("  # indented comment"), None);
        assert_eq!(parse_line("not,a,guid"), None, "the guid must be 32 chars");
        assert_eq!(
            parse_line(REAL_GUID),
            None,
            "a guid with no name is not a line"
        );
    }

    #[test]
    fn the_parser_lowercases_the_guid_so_two_spellings_are_one_key() {
        let upper = REAL_GUID.to_uppercase();
        let (parsed, _, _) = parse_line(&format!("{upper},Pad,a:b0,")).expect("parse");
        assert_eq!(parsed, REAL_GUID);
    }

    #[test]
    fn a_field_with_no_target_is_dropped_rather_than_stored_empty() {
        let (_, _, fields) =
            parse_line(&format!("{REAL_GUID},Pad,a:b0,broken,b:,:c,")).expect("parse");
        assert_eq!(fields.get("a"), Some("b0"));
        assert_eq!(fields.get("b"), None);
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn a_mapping_line_writes_controls_in_canonical_order() {
        let bindings: BTreeMap<Control, Binding> = [
            (Control::Start, Binding::button(9)),
            (Control::A, Binding::button(1)),
            (Control::DpadUp, Binding::hat(0, 1)),
        ]
        .into_iter()
        .collect();
        let built = mapping_line(REAL_GUID, REAL_NAME, &bindings, "Linux", None);
        let a = built.find("a:b1").expect("a");
        let start = built.find("start:b9").expect("start");
        let dpup = built.find("dpup:h0.1").expect("dpup");
        assert!(
            a < start && start < dpup,
            "canonical order was not kept: {built}"
        );
    }

    #[test]
    fn a_binding_sdl_cannot_express_is_left_out_not_fatal() {
        let bindings: BTreeMap<Control, Binding> = [
            (Control::A, Binding::button(1)),
            (Control::DpadUp, Binding::hat(0, 3)),
        ]
        .into_iter()
        .collect();
        let built = mapping_line(REAL_GUID, REAL_NAME, &bindings, "Linux", None);
        assert!(built.contains("a:b1"));
        assert!(!built.contains("dpup"));
    }

    #[test]
    fn stick_fields_come_after_the_captured_controls() {
        let bindings: BTreeMap<Control, Binding> =
            [(Control::A, Binding::button(1))].into_iter().collect();
        let sticks: Fields = [("leftx", "a0"), ("lefty", "a1")].into_iter().collect();
        let built = mapping_line(REAL_GUID, REAL_NAME, &bindings, "Linux", Some(&sticks));
        assert!(built.find("a:b1") < built.find("leftx:a0"));
    }

    #[test]
    fn a_pad_with_four_centred_axes_gets_both_sticks() {
        let codes = [0x00_u16, 0x01, 0x03, 0x04];
        let fields = stick_fields(&codes, &BTreeMap::new(), None);
        let entries: Vec<(&str, &str)> = fields
            .iter()
            .map(|(name, target)| (name.as_str(), target.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("leftx", "a0"),
                ("lefty", "a1"),
                ("rightx", "a2"),
                ("righty", "a3")
            ]
        );
    }

    #[test]
    fn an_axis_that_rests_at_one_end_is_a_trigger_not_a_stick() {
        let codes = [0x00_u16, 0x01, 0x03, 0x04];
        let axes: BTreeMap<u16, AxisSpan> = [
            (0x00, AxisSpan::new(0, 255, 128)),
            (0x01, AxisSpan::new(0, 255, 127)),
            (0x03, AxisSpan::new(0, 255, 20)),
            (0x04, AxisSpan::new(0, 255, 235)),
        ]
        .into_iter()
        .collect();
        let fields = stick_fields(&codes, &BTreeMap::new(), Some(&axes));
        assert_eq!(fields.get("leftx"), Some("a0"));
        assert_eq!(fields.get("lefty"), Some("a1"));
        assert_eq!(fields.get("rightx"), None);
        assert_eq!(fields.get("righty"), None);
    }

    #[test]
    fn an_axis_a_capture_already_claims_is_not_also_a_stick() {
        let codes = [0x00_u16, 0x01, 0x03, 0x04];
        let bindings: BTreeMap<Control, Binding> = [(Control::LeftTrigger, Binding::axis(2, 1))]
            .into_iter()
            .collect();
        let fields = stick_fields(&codes, &bindings, None);
        assert_eq!(fields.get("rightx"), None, "an axis cannot be both");
        assert_eq!(fields.get("righty"), Some("a3"));
    }

    #[test]
    fn a_stick_a_capture_named_in_halves_is_not_also_offered_whole() {
        let codes = [0x00_u16, 0x01, 0x03, 0x04];
        for half in [
            Binding::button(12),
            Binding::hat(0, 8),
            Binding::axis(0, -1),
        ] {
            let bindings: BTreeMap<Control, Binding> =
                [(Control::LeftStickLeft, half)].into_iter().collect();
            let fields = stick_fields(&codes, &bindings, None);
            assert_eq!(
                fields.get("leftx"),
                None,
                "{half:?} already speaks for this stick under a signed name"
            );
            assert_eq!(fields.get("lefty"), Some("a1"), "the other axis stands");
            assert_eq!(fields.get("rightx"), Some("a2"));
        }
    }

    #[test]
    fn a_stick_walked_on_the_axis_a_trigger_took_is_written_in_halves() {
        let codes = [0x00_u16, 0x01, 0x03, 0x04];
        let bindings: BTreeMap<Control, Binding> = [
            (Control::LeftTrigger, Binding::axis(1, 1)),
            (Control::LeftStickUp, Binding::axis(1, -1)),
            (Control::LeftStickDown, Binding::axis(1, 1)),
        ]
        .into_iter()
        .collect();
        let sticks = stick_fields(&codes, &bindings, None);
        let line = mapping_line(&"0".repeat(32), "pad", &bindings, "Linux", Some(&sticks));
        for field in ["-lefty:-a1", "+lefty:+a1", "lefttrigger:+a1", "leftx:a0"] {
            assert!(
                line.contains(&format!(",{field},")),
                "{field} missing from {line}"
            );
        }
    }

    #[test]
    fn an_n64_c_cluster_does_not_also_claim_the_whole_right_stick() {
        let codes = [0x00_u16, 0x01, 0x03, 0x04];
        let bindings: BTreeMap<Control, Binding> = [
            (Control::RightStickUp, Binding::button(2)),
            (Control::RightStickDown, Binding::button(3)),
            (Control::RightStickLeft, Binding::button(4)),
            (Control::RightStickRight, Binding::button(5)),
        ]
        .into_iter()
        .collect();
        let fields = stick_fields(&codes, &bindings, None);
        assert_eq!(fields.get("rightx"), None);
        assert_eq!(fields.get("righty"), None);
        assert_eq!(
            fields.get("leftx"),
            Some("a0"),
            "the main stick is untouched"
        );
        assert_eq!(fields.get("lefty"), Some("a1"));
    }

    #[test]
    fn rests_centred_refuses_a_degenerate_range_rather_than_dividing_by_zero() {
        assert!(
            AxisSpan::new(i32::MIN, i32::MAX, 0).rests_centred(),
            "no overflow"
        );
        assert!(!AxisSpan::new(0, 0, 0).rests_centred());
        assert!(!AxisSpan::new(10, 5, 7).rests_centred());
    }

    #[test]
    fn the_stick_tolerance_is_a_wide_berth_around_the_distinction() {
        assert!(AxisSpan::new(0, 255, 174).rests_centred());
        assert!(
            AxisSpan::new(0, 200, 150).rests_centred(),
            "0.5 is inclusive"
        );
        assert!(!AxisSpan::new(0, 200, 151).rests_centred());
    }

    /// libvirtualhid's uinput Xbox Series pad: sticks centred, triggers resting at 0 of 255.
    fn series_spans() -> BTreeMap<u16, AxisSpan> {
        let mut spans = BTreeMap::new();
        for code in [0x00, 0x01, 0x03, 0x04] {
            spans.insert(code, AxisSpan::new(-32768, 32767, 0));
        }
        for code in [0x02, 0x05] {
            spans.insert(code, AxisSpan::new(0, 255, 0));
        }
        for code in [0x10, 0x11] {
            spans.insert(code, AxisSpan::new(-1, 1, 0));
        }
        spans
    }

    #[test]
    fn a_walked_trigger_is_the_whole_axis_and_a_walked_stick_stays_in_halves() {
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::LeftTrigger, Binding::axis(2, 1));
        bindings.insert(Control::RightTrigger, Binding::axis(5, 1));
        bindings.insert(Control::LeftStickLeft, Binding::axis(0, -1));
        bindings.insert(Control::LeftStickRight, Binding::axis(0, 1));
        let spans = series_spans();
        let line = mapping_line_over(REAL_GUID, REAL_NAME, &bindings, "Linux", None, Some(&spans));
        assert!(line.contains(",lefttrigger:a2,"), "{line}");
        assert!(line.contains(",righttrigger:a5,"), "{line}");
        assert!(line.contains(",-leftx:-a0,"), "{line}");
        assert!(line.contains(",+leftx:+a0,"), "{line}");
    }

    #[test]
    fn a_trigger_that_rests_at_its_top_is_the_whole_axis_inverted() {
        let mut spans = BTreeMap::new();
        spans.insert(0x02, AxisSpan::new(0, 255, 255));
        assert_eq!(
            spelled_over(&Binding::axis(0, -1), Some(&spans)).as_deref(),
            Ok("a0~")
        );
    }

    #[test]
    fn with_no_spans_an_axis_is_spelled_as_it_was_walked() {
        assert_eq!(
            spelled_over(&Binding::axis(2, 1), None).as_deref(),
            Ok("+a2")
        );
        assert_eq!(spelled_over(&Binding::button(3), None).as_deref(), Ok("b3"));
    }
}
