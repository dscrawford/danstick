//! A clone that looks like a wired Xbox 360 pad, translating a source's inputs onto it.

use std::collections::{BTreeMap, BTreeSet};

use crate::binding::{Binding, BindingKind, HAT_CODES};
use crate::capture::{ABS_HAT0X, ABS_HAT0Y, EV_ABS, EV_KEY};
use crate::control::Control;
use crate::sdl::AxisSpan;
use crate::standard::Faces;

pub const VENDOR: u16 = 0x045e;
pub const PRODUCT: u16 = 0x028e;
pub const VERSION: u16 = 0x0110;
pub const BUS_USB: u16 = 0x03;

/// What `xpad` advertises for a wired 360 pad, in code order.
pub const KEYS: [u16; 11] = [
    0x130, // BTN_A     (south)
    0x131, // BTN_B     (east)
    0x133, // BTN_X (west); xpad sends it for X, though the kernel also calls it BTN_NORTH
    0x134, // BTN_Y (north); xpad sends it, BTN_WEST, for Y
    0x136, // BTN_TL
    0x137, // BTN_TR
    0x13A, // BTN_SELECT (back)
    0x13B, // BTN_START
    0x13C, // BTN_MODE  (guide)
    0x13D, // BTN_THUMBL
    0x13E, // BTN_THUMBR
];

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_GAS: u16 = 0x09;
pub const ABS_BRAKE: u16 = 0x0a;

pub const STICK_MIN: i32 = -32768;
pub const STICK_MAX: i32 = 32767;
pub const TRIGGER_MAX: i32 = 255;

/// One declared axis: code, minimum, maximum, fuzz, flat.
pub const AXES: [(u16, i32, i32, i32, i32); 8] = [
    (ABS_X, STICK_MIN, STICK_MAX, 16, 128),
    (ABS_Y, STICK_MIN, STICK_MAX, 16, 128),
    (ABS_Z, 0, TRIGGER_MAX, 0, 0),
    (ABS_RX, STICK_MIN, STICK_MAX, 16, 128),
    (ABS_RY, STICK_MIN, STICK_MAX, 16, 128),
    (ABS_RZ, 0, TRIGGER_MAX, 0, 0),
    (ABS_HAT0X, -1, 1, 0, 0),
    (ABS_HAT0Y, -1, 1, 0, 0),
];

/// The axis spans as a consumer sees them, keyed by code.
pub fn spans() -> BTreeMap<u16, AxisSpan> {
    AXES.iter()
        .map(|&(code, minimum, maximum, _, _)| {
            let rest = if minimum < 0 { 0 } else { minimum };
            (code, AxisSpan::new(minimum, maximum, rest))
        })
        .collect()
}

/// The axis codes, for callers that want them as a list.
pub fn axis_codes() -> Vec<u16> {
    AXES.iter().map(|&(code, ..)| code).collect()
}

/// Where each control lives on the layout, in danstick's own binding terms.
pub fn bindings() -> BTreeMap<Control, Binding> {
    let mut out = BTreeMap::new();
    let button =
        |control: Control, index: i32| (control, Binding::button(index).with_ra_index(Some(index)));
    for (control, binding) in [
        button(Control::A, 0),
        button(Control::B, 1),
        button(Control::X, 2),
        button(Control::Y, 3),
        button(Control::LeftShoulder, 4),
        button(Control::RightShoulder, 5),
        button(Control::Back, 6),
        button(Control::Start, 7),
        button(Control::Guide, 8),
        button(Control::LeftStick, 9),
        button(Control::RightStick, 10),
        (Control::LeftTrigger, Binding::axis(2, 1)),
        (Control::RightTrigger, Binding::axis(5, 1)),
        (Control::DpadUp, Binding::hat(0, 1)),
        (Control::DpadRight, Binding::hat(0, 2)),
        (Control::DpadDown, Binding::hat(0, 4)),
        (Control::DpadLeft, Binding::hat(0, 8)),
        (Control::RightStickLeft, Binding::axis(3, -1)),
        (Control::RightStickRight, Binding::axis(3, 1)),
        (Control::RightStickUp, Binding::axis(4, -1)),
        (Control::RightStickDown, Binding::axis(4, 1)),
    ] {
        out.insert(control, binding);
    }
    out
}

/// An event for the clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// The controls on the 360 layout, in [`KEYS`] order, by SDL's names.
pub const KEY_NAMES: [&str; 11] = [
    "a",
    "b",
    "x",
    "y",
    "leftshoulder",
    "rightshoulder",
    "back",
    "start",
    "guide",
    "leftstick",
    "rightstick",
];

/// The controls a watcher of every pad is told about: enough for a chord.
pub const WATCHED: [&str; 8] = [
    "a",
    "b",
    "start",
    "back",
    "leftshoulder",
    "rightshoulder",
    "lefttrigger",
    "righttrigger",
];

/// The controls behind [`WATCHED`], for a translator to say what can move one.
const WATCHED_CONTROLS: [Control; 8] = [
    Control::A,
    Control::B,
    Control::Start,
    Control::Back,
    Control::LeftShoulder,
    Control::RightShoulder,
    Control::LeftTrigger,
    Control::RightTrigger,
];

/// What an event for the clone says, in a control's own name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Heard {
    Control {
        name: &'static str,
        down: bool,
    },
    /// One axis of a stick, -1..1, `vertical` for its Y.
    Stick {
        side: &'static str,
        vertical: bool,
        position: f64,
    },
}

/// A trigger past half its travel is down.
fn pulled(value: i32) -> bool {
    i64::from(value) * 2 >= i64::from(TRIGGER_MAX)
}

/// What `out` says: a button or trigger down or up, a d-pad direction, or a stick's axis.
pub fn heard(out: Out) -> Vec<Heard> {
    let control = |name: &'static str, down: bool| Heard::Control { name, down };
    match (out.kind, out.code) {
        (EV_KEY, code) => KEYS
            .iter()
            .position(|key| *key == code)
            .map(|at| vec![control(KEY_NAMES[at], out.value != 0)])
            .unwrap_or_default(),
        (EV_ABS, ABS_HAT0X) => match out.value {
            v if v < 0 => vec![control("dpleft", true), control("dpright", false)],
            v if v > 0 => vec![control("dpright", true), control("dpleft", false)],
            _ => vec![control("dpleft", false), control("dpright", false)],
        },
        (EV_ABS, ABS_HAT0Y) => match out.value {
            v if v < 0 => vec![control("dpup", true), control("dpdown", false)],
            v if v > 0 => vec![control("dpdown", true), control("dpup", false)],
            _ => vec![control("dpup", false), control("dpdown", false)],
        },
        (EV_ABS, ABS_Z) => vec![control("lefttrigger", pulled(out.value))],
        (EV_ABS, ABS_RZ) => vec![control("righttrigger", pulled(out.value))],
        (EV_ABS, code @ (ABS_X | ABS_Y | ABS_RX | ABS_RY)) => vec![Heard::Stick {
            side: if code == ABS_X || code == ABS_Y {
                "left"
            } else {
                "right"
            },
            vertical: code == ABS_Y || code == ABS_RY,
            position: (f64::from(out.value) / f64::from(STICK_MAX)).clamp(-1.0, 1.0),
        }],
        _ => Vec::new(),
    }
}

/// Where a source axis sits, as a fraction: -1..1 about its rest for a stick, 0..1 for a trigger.
fn position(span: AxisSpan, value: i32) -> f64 {
    if span.maximum <= span.minimum {
        return 0.0;
    }
    if span.rests_centred() {
        // Each side scaled on its own, so an even range still reaches both ends.
        let travel = f64::from(value - span.rest);
        let reach = if travel >= 0.0 {
            f64::from(span.maximum - span.rest)
        } else {
            f64::from(span.rest - span.minimum)
        };
        if reach <= 0.0 {
            return 0.0;
        }
        (travel / reach).clamp(-1.0, 1.0)
    } else {
        (f64::from(value - span.minimum) / f64::from(span.maximum - span.minimum)).clamp(0.0, 1.0)
    }
}

/// A key's control by the kernel's convention, the 360's code for code; X and Y by the pad's family.
fn by_convention(code: u16, faces: Faces) -> Option<Control> {
    match (code, faces.control_for(code)) {
        (_, Some("x")) => Some(Control::X),
        (_, Some(_)) => Some(Control::Y),
        (0x130, _) => Some(Control::A),
        (0x131, _) => Some(Control::B),
        (0x136, _) => Some(Control::LeftShoulder),
        (0x137, _) => Some(Control::RightShoulder),
        (0x138, _) => Some(Control::LeftTrigger),
        (0x139, _) => Some(Control::RightTrigger),
        (0x13A, _) => Some(Control::Back),
        (0x13B, _) => Some(Control::Start),
        (0x13C, _) => Some(Control::Guide),
        (0x13D, _) => Some(Control::LeftStick),
        (0x13E, _) => Some(Control::RightStick),
        // BTN_DPAD_*: a Deck's d-pad, which hid-steam and the hidraw source report as keys.
        (0x220, _) => Some(Control::DpadUp),
        (0x221, _) => Some(Control::DpadDown),
        (0x222, _) => Some(Control::DpadLeft),
        (0x223, _) => Some(Control::DpadRight),
        _ => None,
    }
}

/// The pad's own controls written out as a capture, so one more input can join them.
pub fn own_bindings(
    keys: &[u16],
    spans: &BTreeMap<u16, AxisSpan>,
    faces: Faces,
) -> BTreeMap<Control, Binding> {
    let mut out = BTreeMap::new();
    for (index, &code) in sdl_ordered(keys).iter().enumerate() {
        if let Some(control) = by_convention(code, faces) {
            out.entry(control).or_insert(Binding::button(index as i32));
        }
    }
    let axis_codes = spans.keys().copied().filter(|c| !HAT_CODES.contains(c));
    for (index, code) in axis_codes.enumerate() {
        for &(control, sign) in axis_by_convention(code, spans) {
            out.insert(control, Binding::axis(index as i32, i32::from(sign)));
        }
    }
    if spans.contains_key(&ABS_HAT0Y) {
        out.entry(Control::DpadUp).or_insert(Binding::hat(0, 1));
        out.entry(Control::DpadDown).or_insert(Binding::hat(0, 4));
    }
    if spans.contains_key(&ABS_HAT0X) {
        out.entry(Control::DpadRight).or_insert(Binding::hat(0, 2));
        out.entry(Control::DpadLeft).or_insert(Binding::hat(0, 8));
    }
    out
}

/// The controls an axis drives on the kernel's convention, each with its direction.
fn axis_by_convention(code: u16, spans: &BTreeMap<u16, AxisSpan>) -> &'static [(Control, i8)] {
    let centred = spans.get(&code).is_some_and(|span| span.rests_centred());
    // Bluetooth Xbox-style pads put the triggers on GAS/BRAKE and the right stick on Z/RZ.
    let z_is_the_right_stick = !spans.contains_key(&ABS_RX) && !spans.contains_key(&ABS_RY);
    match code {
        ABS_X => &[(Control::LeftStickLeft, -1), (Control::LeftStickRight, 1)],
        ABS_Y => &[(Control::LeftStickUp, -1), (Control::LeftStickDown, 1)],
        ABS_RX => &[(Control::RightStickLeft, -1), (Control::RightStickRight, 1)],
        ABS_RY => &[(Control::RightStickUp, -1), (Control::RightStickDown, 1)],
        ABS_Z if !centred => &[(Control::LeftTrigger, 1)],
        ABS_RZ if !centred => &[(Control::RightTrigger, 1)],
        ABS_Z if z_is_the_right_stick => {
            &[(Control::RightStickLeft, -1), (Control::RightStickRight, 1)]
        }
        ABS_RZ if z_is_the_right_stick => {
            &[(Control::RightStickUp, -1), (Control::RightStickDown, 1)]
        }
        ABS_BRAKE if !centred => &[(Control::LeftTrigger, 1)],
        ABS_GAS if !centred => &[(Control::RightTrigger, 1)],
        ABS_HAT0X => &[(Control::DpadLeft, -1), (Control::DpadRight, 1)],
        ABS_HAT0Y => &[(Control::DpadUp, -1), (Control::DpadDown, 1)],
        _ => &[],
    }
}

/// Source key codes in SDL's button order, the order a button binding's index counts in.
fn sdl_ordered(keys: &[u16]) -> Vec<u16> {
    let mut sorted: Vec<u16> = keys.to_vec();
    sorted.sort_unstable();
    sorted
        .iter()
        .copied()
        .filter(|c| *c >= crate::binding::BTN_JOYSTICK)
        .chain(
            sorted
                .iter()
                .copied()
                .filter(|c| *c < crate::binding::BTN_JOYSTICK),
        )
        .collect()
}

/// Translates one source's events onto the 360 layout.
#[derive(Debug, Clone)]
pub struct Translator {
    /// A source key and the controls it presses.
    keys: BTreeMap<u16, Vec<Control>>,
    /// A source axis and the controls each direction presses (+1 or -1).
    axes: BTreeMap<u16, Vec<(Control, i8)>>,
    spans: BTreeMap<u16, AxisSpan>,
    /// Source keys carried across by code: guide and the stick clicks, which no capture covers.
    carried_keys: BTreeSet<u16>,
    /// Source axes carried across by code with rescaling: a stick no capture covers.
    carried_axes: BTreeSet<u16>,
    /// Per control, how far each of its sources (code, sign) is pressed; the control is the most.
    pressed: BTreeMap<Control, BTreeMap<(u16, i8), f64>>,
    last: BTreeMap<(u16, u16), i32>,
}

impl Translator {
    /// `keys` and `spans` describe the source; `bindings` is its stored capture, or empty
    /// for a pad on the kernel's own convention, carried across by code.
    pub fn new(
        keys: &[u16],
        spans: &BTreeMap<u16, AxisSpan>,
        bindings: &BTreeMap<Control, Binding>,
        extras: &BTreeMap<Control, Vec<Binding>>,
        faces: Faces,
    ) -> Self {
        let ordered = sdl_ordered(keys);
        let mut axis_codes: Vec<u16> = spans
            .keys()
            .copied()
            .filter(|c| !HAT_CODES.contains(c))
            .collect();
        axis_codes.sort_unstable();
        let mut out = Translator {
            keys: BTreeMap::new(),
            axes: BTreeMap::new(),
            spans: spans.clone(),
            carried_keys: BTreeSet::new(),
            carried_axes: BTreeSet::new(),
            pressed: BTreeMap::new(),
            last: BTreeMap::new(),
        };
        if bindings.is_empty() {
            // The kernel's convention is the 360's, code for code; X and Y by the pad's family.
            for &code in keys {
                if let Some(control) = by_convention(code, faces) {
                    out.keys.entry(code).or_default().push(control);
                }
            }
            for &code in spans.keys() {
                if code == ABS_X || code == ABS_Y {
                    out.carried_axes.insert(code);
                    continue;
                }
                let halves = axis_by_convention(code, spans);
                if !halves.is_empty() {
                    out.axes.entry(code).or_default().extend_from_slice(halves);
                }
            }
            return out;
        }
        let every = bindings.iter().map(|(c, b)| (*c, *b)).chain(
            extras
                .iter()
                .flat_map(|(c, twins)| twins.iter().map(move |b| (*c, *b))),
        );
        for (control, binding) in every {
            match binding.kind {
                BindingKind::Button => {
                    if let Some(&code) = usize::try_from(binding.index)
                        .ok()
                        .and_then(|i| ordered.get(i))
                    {
                        out.keys.entry(code).or_default().push(control);
                    }
                }
                BindingKind::Axis => {
                    if let Some(&code) = usize::try_from(binding.index)
                        .ok()
                        .and_then(|i| axis_codes.get(i))
                    {
                        let sign: i8 = if binding.value < 0 { -1 } else { 1 };
                        out.axes.entry(code).or_default().push((control, sign));
                    }
                }
                BindingKind::Hat => {
                    let (code, sign): (u16, i8) = match binding.value {
                        1 => (ABS_HAT0Y, -1),
                        2 => (ABS_HAT0X, 1),
                        4 => (ABS_HAT0Y, 1),
                        8 => (ABS_HAT0X, -1),
                        _ => continue,
                    };
                    out.axes.entry(code).or_default().push((control, sign));
                }
            }
        }
        // What no capture covers rides across by code where the source has it.
        let named: BTreeSet<Control> = out.keys.values().flatten().copied().collect();
        for (code, control) in [
            (0x13C, Control::Guide),
            (0x13D, Control::LeftStick),
            (0x13E, Control::RightStick),
        ] {
            if keys.contains(&code) && !out.keys.contains_key(&code) && !named.contains(&control) {
                out.carried_keys.insert(code);
            }
        }
        // An axis whose control the capture named is driven by the capture alone.
        let captured = |halves: [Control; 2]| {
            out.axes
                .values()
                .flatten()
                .any(|(control, _)| halves.contains(control))
                || out
                    .keys
                    .values()
                    .flatten()
                    .any(|control| halves.contains(control))
        };
        let left_x = captured([Control::LeftStickLeft, Control::LeftStickRight]);
        let left_y = captured([Control::LeftStickUp, Control::LeftStickDown]);
        let right_x = captured([Control::RightStickLeft, Control::RightStickRight]);
        let right_y = captured([Control::RightStickUp, Control::RightStickDown]);
        for (&code, span) in spans {
            let spoken_for = match code {
                ABS_X => left_x,
                ABS_Y => left_y,
                // Only resting centred: an adapter's ABS_RX resting at an end is its trigger.
                ABS_RX if span.rests_centred() => right_x,
                ABS_RY if span.rests_centred() => right_y,
                _ => continue,
            };
            if !spoken_for && !out.axes.contains_key(&code) {
                out.carried_axes.insert(code);
            }
        }
        out
    }

    /// The clone's events for one source event, only those whose value changed.
    pub fn translate(&mut self, kind: u16, code: u16, value: i32) -> Vec<Out> {
        let mut out = Vec::new();
        self.translate_each(kind, code, value, |event| out.push(event));
        out
    }

    /// [`translate`](Self::translate), handing each event to `emit` as it is decided.
    pub fn translate_each(&mut self, kind: u16, code: u16, value: i32, mut emit: impl FnMut(Out)) {
        let mut send = |last: &mut BTreeMap<(u16, u16), i32>, kind, code, value| {
            if last.insert((kind, code), value) != Some(value) {
                emit(Out { kind, code, value });
            }
        };
        match kind {
            EV_KEY => {
                if self.carried_keys.contains(&code) {
                    send(&mut self.last, EV_KEY, code, i32::from(value != 0));
                }
                let Some(controls) = self.keys.get(&code) else {
                    return;
                };
                let pressed = if value != 0 { 1.0 } else { 0.0 };
                for &control in controls {
                    self.pressed
                        .entry(control)
                        .or_default()
                        .insert((code, 0), pressed);
                }
                for &control in controls {
                    if let Some((kind, code, value)) = self.output_for(control) {
                        send(&mut self.last, kind, code, value);
                    }
                }
            }
            EV_ABS => {
                if self.carried_axes.contains(&code) {
                    if let Some(span) = self.spans.get(&code) {
                        let scaled = (position(*span, value) * f64::from(STICK_MAX)).round() as i32;
                        let scaled = scaled.clamp(STICK_MIN, STICK_MAX);
                        send(&mut self.last, EV_ABS, code, scaled);
                    }
                }
                let Some(controls) = self.axes.get(&code) else {
                    return;
                };
                let fraction = if HAT_CODES.contains(&code) {
                    f64::from(value.signum())
                } else {
                    self.spans
                        .get(&code)
                        .map(|span| position(*span, value))
                        .unwrap_or(0.0)
                };
                for &(control, sign) in controls {
                    let along = (fraction * f64::from(sign)).clamp(0.0, 1.0);
                    self.pressed
                        .entry(control)
                        .or_default()
                        .insert((code, sign), along);
                }
                for &(control, _) in controls {
                    if let Some((kind, code, value)) = self.output_for(control) {
                        send(&mut self.last, kind, code, value);
                    }
                }
            }
            _ => {}
        }
    }

    fn at(&self, control: Control) -> f64 {
        self.pressed
            .get(&control)
            .map(|sources| sources.values().copied().fold(0.0, f64::max))
            .unwrap_or(0.0)
    }

    /// What the clone's element for `control` reads now, from every control that feeds it;
    /// None for a control a 360 pad does not have.
    fn output_for(&self, control: Control) -> Option<(u16, u16, i32)> {
        let digital = |c: Control| i32::from(self.at(c) > 0.5);
        let stick = |neg: Control, pos: Control| {
            ((self.at(pos) - self.at(neg)) * f64::from(STICK_MAX)).round() as i32
        };
        Some(match control {
            Control::A => (EV_KEY, 0x130, digital(control)),
            Control::B => (EV_KEY, 0x131, digital(control)),
            Control::X => (EV_KEY, 0x133, digital(control)),
            Control::Y => (EV_KEY, 0x134, digital(control)),
            Control::LeftShoulder => (EV_KEY, 0x136, digital(control)),
            Control::RightShoulder => (EV_KEY, 0x137, digital(control)),
            Control::Back => (EV_KEY, 0x13A, digital(control)),
            Control::Start => (EV_KEY, 0x13B, digital(control)),
            Control::LeftTrigger => (
                EV_ABS,
                ABS_Z,
                (self.at(control) * f64::from(TRIGGER_MAX)).round() as i32,
            ),
            Control::RightTrigger => (
                EV_ABS,
                ABS_RZ,
                (self.at(control) * f64::from(TRIGGER_MAX)).round() as i32,
            ),
            Control::DpadUp | Control::DpadDown => (
                EV_ABS,
                ABS_HAT0Y,
                digital(Control::DpadDown) - digital(Control::DpadUp),
            ),
            Control::DpadLeft | Control::DpadRight => (
                EV_ABS,
                ABS_HAT0X,
                digital(Control::DpadRight) - digital(Control::DpadLeft),
            ),
            Control::RightStickLeft | Control::RightStickRight => (
                EV_ABS,
                ABS_RX,
                stick(Control::RightStickLeft, Control::RightStickRight),
            ),
            Control::RightStickUp | Control::RightStickDown => (
                EV_ABS,
                ABS_RY,
                stick(Control::RightStickUp, Control::RightStickDown),
            ),
            Control::LeftStickLeft | Control::LeftStickRight => (
                EV_ABS,
                ABS_X,
                stick(Control::LeftStickLeft, Control::LeftStickRight),
            ),
            Control::LeftStickUp | Control::LeftStickDown => (
                EV_ABS,
                ABS_Y,
                stick(Control::LeftStickUp, Control::LeftStickDown),
            ),
            Control::Guide => (EV_KEY, 0x13C, digital(control)),
            Control::LeftStick => (EV_KEY, 0x13D, digital(control)),
            Control::RightStick => (EV_KEY, 0x13E, digital(control)),
            Control::Misc1
            | Control::Touchpad
            | Control::Paddle1
            | Control::Paddle2
            | Control::Paddle3
            | Control::Paddle4 => return None,
        })
    }

    fn push(&mut self, out: &mut Vec<Out>, kind: u16, code: u16, value: i32) {
        if self.last.insert((kind, code), value) == Some(value) {
            return;
        }
        out.push(Out { kind, code, value });
    }

    /// Whether a source event on `code` can move a [`WATCHED`] control at all.
    pub fn may_watch(&self, kind: u16, code: u16) -> bool {
        match kind {
            EV_KEY => self
                .keys
                .get(&code)
                .is_some_and(|controls| controls.iter().any(|c| WATCHED_CONTROLS.contains(c))),
            EV_ABS => self
                .axes
                .get(&code)
                .is_some_and(|axes| axes.iter().any(|(c, _)| WATCHED_CONTROLS.contains(c))),
            _ => false,
        }
    }

    /// Press, for every control in `faces`, the control it names instead.
    pub fn relabel(&mut self, faces: &BTreeMap<Control, Control>) {
        let moved = |control: &mut Control| {
            if let Some(to) = faces.get(control) {
                *control = *to;
            }
        };
        for controls in self.keys.values_mut() {
            controls.iter_mut().for_each(moved);
        }
        for controls in self.axes.values_mut() {
            controls.iter_mut().for_each(|(control, _)| moved(control));
        }
    }

    /// Everything released: what the clone should read when the source lets go of it all.
    pub fn release_all(&mut self) -> Vec<Out> {
        let held: Vec<Control> = self
            .pressed
            .iter()
            .filter(|(_, sources)| sources.values().any(|v| *v > 0.0))
            .map(|(c, _)| *c)
            .collect();
        let mut out = Vec::new();
        for control in held {
            self.pressed.remove(&control);
            if let Some((kind, code, value)) = self.output_for(control) {
                self.push(&mut out, kind, code, value);
            }
        }
        let carried: Vec<u16> = self.carried_keys.iter().copied().collect();
        for code in carried {
            if self.last.get(&(EV_KEY, code)).copied().unwrap_or(0) != 0 {
                self.push(&mut out, EV_KEY, code, 0);
            }
        }
        // A stick carried by code is let go of too, or it reads deflected until moved.
        let axes: Vec<u16> = self.carried_axes.iter().copied().collect();
        for code in axes {
            if self.last.get(&(EV_ABS, code)).copied().unwrap_or(0) != 0 {
                self.push(&mut out, EV_ABS, code, 0);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stick() -> AxisSpan {
        AxisSpan::new(0, 255, 128)
    }

    fn trigger() -> AxisSpan {
        AxisSpan::new(0, 255, 0)
    }

    /// An N64-ish pad: no standard codes, a capture that says where things are.
    fn captured() -> Translator {
        let keys = [0x120, 0x121, 0x122, 0x123];
        let mut spans = BTreeMap::new();
        spans.insert(ABS_X, stick());
        spans.insert(ABS_Y, stick());
        spans.insert(ABS_Z, trigger());
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::A, Binding::button(0));
        bindings.insert(Control::B, Binding::button(1));
        bindings.insert(Control::RightStickUp, Binding::button(2));
        bindings.insert(Control::RightStickDown, Binding::button(3));
        bindings.insert(Control::LeftTrigger, Binding::axis(2, 1));
        Translator::new(
            &keys,
            &spans,
            &bindings,
            &BTreeMap::new(),
            Faces::Positional,
        )
    }

    /// A Deck as hid-steam declares it: face buttons, bumpers, d-pad keys, grips, two sticks.
    fn deck() -> (Vec<u16>, BTreeMap<u16, AxisSpan>) {
        let mut keys: Vec<u16> = (0x130..0x13f).collect();
        keys.extend(0x220..0x228);
        let centred = AxisSpan::new(-32767, 32767, 0);
        let spans = [ABS_X, ABS_Y, ABS_RX, ABS_RY]
            .into_iter()
            .map(|code| (code, centred))
            .collect();
        (keys, spans)
    }

    fn heard_names(t: &mut Translator, code: u16) -> Vec<&'static str> {
        t.translate(EV_KEY, code, 1)
            .into_iter()
            .flat_map(heard)
            .filter_map(|h| match h {
                Heard::Control { name, down: true } => Some(name),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_decks_d_pad_keys_steer_with_no_walk() {
        let (keys, spans) = deck();
        let none = BTreeMap::new();
        let mut t = Translator::new(&keys, &spans, &none, &BTreeMap::new(), Faces::Positional);
        for (code, name) in [
            (0x220, "dpup"),
            (0x221, "dpdown"),
            (0x222, "dpleft"),
            (0x223, "dpright"),
        ] {
            assert_eq!(heard_names(&mut t, code), [name], "{code:#x}");
            t.translate(EV_KEY, code, 0);
        }
    }

    #[test]
    fn the_pads_own_controls_written_out_drive_the_clone_as_no_walk_does() {
        let (keys, spans) = deck();
        let none = BTreeMap::new();
        let own = own_bindings(&keys, &spans, Faces::Positional);
        let mut bare = Translator::new(&keys, &spans, &none, &BTreeMap::new(), Faces::Positional);
        let mut written = Translator::new(&keys, &spans, &own, &BTreeMap::new(), Faces::Positional);
        for code in [
            0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13A, 0x13B, 0x220, 0x221, 0x222, 0x223,
        ] {
            assert_eq!(
                heard_names(&mut written, code),
                heard_names(&mut bare, code),
                "{code:#x}"
            );
            written.translate(EV_KEY, code, 0);
            bare.translate(EV_KEY, code, 0);
        }
        let pushed = |t: &mut Translator| {
            t.translate(EV_ABS, ABS_X, -32767)
                .into_iter()
                .flat_map(heard)
                .any(|h| matches!(h, Heard::Stick { side: "left", vertical: false, position } if position < -0.9))
        };
        assert!(
            pushed(&mut written) && pushed(&mut bare),
            "the left stick moves either way"
        );
    }

    #[test]
    fn an_uncaptured_xbox_pad_presses_x_for_x() {
        // Sunshine's X-Box Series pad, as xpad: X on BTN_X (0x133), Y on BTN_Y (0x134).
        let keys = [
            0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13A, 0x13B, 0x13C,
        ];
        let none = BTreeMap::new();
        let mut t = Translator::new(
            &keys,
            &none,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Faces::Xpad,
        );
        let pressed =
            |t: &mut Translator, code| t.translate(EV_KEY, code, 1).first().map(|o| o.code);
        assert_eq!(pressed(&mut t, 0x133), Some(0x133), "X came out as Y");
        assert_eq!(pressed(&mut t, 0x134), Some(0x134), "Y came out as X");
        let mut sony = Translator::new(
            &keys,
            &none,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert_eq!(
            pressed(&mut sony, 0x133),
            Some(0x134),
            "triangle, on top, is the 360's Y"
        );
    }

    #[test]
    fn a_pad_kept_by_label_presses_the_button_its_label_names() {
        let keys = [0x130, 0x131, 0x133, 0x134];
        let mut t = Translator::new(
            &keys,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        let bottom = t.translate(EV_KEY, 0x130, 1);
        t.translate(EV_KEY, 0x130, 0);
        t.relabel(&crate::layout::label_faces("switch"));
        let right = t.translate(EV_KEY, 0x131, 1);
        assert_eq!(
            right, bottom,
            "the button labelled A did not press the 360's A"
        );
        assert_eq!(
            t.translate(EV_KEY, 0x130, 1).first().map(|out| out.code),
            Some(0x131),
            "the button labelled B did not press the 360's B"
        );
    }

    #[test]
    fn a_left_stick_bound_to_buttons_is_not_fought_by_the_carried_axis() {
        let keys = [0x120, 0x121, 0x122, 0x123];
        let mut spans = BTreeMap::new();
        spans.insert(ABS_X, stick());
        spans.insert(ABS_Y, stick());
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::LeftStickUp, Binding::button(0));
        bindings.insert(Control::LeftStickDown, Binding::button(1));
        bindings.insert(Control::LeftStickLeft, Binding::button(2));
        bindings.insert(Control::LeftStickRight, Binding::button(3));
        let mut t = Translator::new(
            &keys,
            &spans,
            &bindings,
            &BTreeMap::new(),
            Faces::Positional,
        );

        assert_eq!(
            t.translate(EV_KEY, 0x120, 1),
            vec![Out {
                kind: EV_ABS,
                code: ABS_Y,
                value: -STICK_MAX
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_Y, 128),
            Vec::new(),
            "the raw axis centred the stick a held button is pushing"
        );
    }

    #[test]
    fn a_stick_captured_onto_other_axes_is_the_only_thing_driving_the_clones() {
        let mut spans = BTreeMap::new();
        spans.insert(ABS_X, stick());
        spans.insert(ABS_Y, stick());
        spans.insert(ABS_RX, stick());
        spans.insert(ABS_RY, stick());
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::LeftStickLeft, Binding::axis(2, -1));
        bindings.insert(Control::LeftStickRight, Binding::axis(2, 1));
        let mut t = Translator::new(&[], &spans, &bindings, &BTreeMap::new(), Faces::Positional);

        assert_eq!(
            t.translate(EV_ABS, ABS_RX, 255),
            vec![Out {
                kind: EV_ABS,
                code: ABS_X,
                value: STICK_MAX
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_X, 0),
            Vec::new(),
            "a second axis was driving the clone's left stick"
        );
    }

    #[test]
    fn a_walked_touchpad_presses_nothing_on_the_clone() {
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::Touchpad, Binding::button(0));
        let mut t = Translator::new(
            &[0x120],
            &BTreeMap::new(),
            &bindings,
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert!(t.translate(EV_KEY, 0x120, 1).is_empty());
    }

    /// A Deck's A and B, then its upper grips L4 (0x224) and R4 (0x225): buttons 0..3.
    const DECK_KEYS: [u16; 4] = [0x130, 0x131, 0x224, 0x225];

    #[test]
    fn a_walked_paddle_presses_nothing_on_the_clone() {
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::A, Binding::button(0));
        bindings.insert(Control::Paddle1, Binding::button(3));
        let mut t = Translator::new(
            &DECK_KEYS,
            &BTreeMap::new(),
            &bindings,
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert!(t.translate(EV_KEY, 0x225, 1).is_empty());
    }

    #[test]
    fn a_paddle_added_to_a_presses_a_on_the_clone() {
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::A, Binding::button(0));
        bindings.insert(Control::Paddle1, Binding::button(3));
        let mut extras = BTreeMap::new();
        extras.insert(Control::A, vec![Binding::button(3)]);
        let mut t = Translator::new(
            &DECK_KEYS,
            &BTreeMap::new(),
            &bindings,
            &extras,
            Faces::Positional,
        );
        let pressed = |out: Vec<Out>| out.iter().map(|o| (o.code, o.value)).collect::<Vec<_>>();
        assert_eq!(pressed(t.translate(EV_KEY, 0x225, 1)), [(0x130, 1)]);
        assert_eq!(pressed(t.translate(EV_KEY, 0x225, 0)), [(0x130, 0)]);
        assert!(
            t.translate(EV_KEY, 0x224, 1).is_empty(),
            "L4 was never added to anything"
        );
    }

    /// Both sticks as a generic walk captures them: each direction a half of one axis.
    fn walked_sticks() -> BTreeMap<Control, Binding> {
        [
            (Control::LeftStickUp, Binding::axis(1, -1)),
            (Control::LeftStickDown, Binding::axis(1, 1)),
            (Control::LeftStickLeft, Binding::axis(0, -1)),
            (Control::LeftStickRight, Binding::axis(0, 1)),
            (Control::RightStickUp, Binding::axis(4, -1)),
            (Control::RightStickDown, Binding::axis(4, 1)),
            (Control::RightStickLeft, Binding::axis(3, -1)),
            (Control::RightStickRight, Binding::axis(3, 1)),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn a_stick_walked_in_halves_keeps_its_analogue_range_on_the_clone() {
        let spans: BTreeMap<u16, AxisSpan> = [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY]
            .into_iter()
            .map(|code| (code, if code == ABS_Z { trigger() } else { stick() }))
            .collect();
        let mut t = Translator::new(
            &[],
            &spans,
            &walked_sticks(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        for code in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            let part = t.translate(EV_ABS, code, 192);
            assert_eq!(part.len(), 1, "{code:#x}: {part:?}");
            assert_eq!(part[0].code, code, "{code:#x} landed elsewhere");
            assert!(
                part[0].value > STICK_MAX / 4 && part[0].value < STICK_MAX * 3 / 4,
                "{code:#x} part-way read {} rather than part-way",
                part[0].value
            );
            let back = t.translate(EV_ABS, code, 64);
            assert!(back[0].value < -STICK_MAX / 4, "{code:#x}: {back:?}");
            assert_eq!(
                t.translate(EV_ABS, code, 255)[0].value,
                STICK_MAX,
                "{code:#x}"
            );
            assert_eq!(
                t.translate(EV_ABS, code, 0)[0].value,
                -STICK_MAX,
                "{code:#x}"
            );
        }
    }

    #[test]
    fn a_trigger_sharing_the_left_sticks_axis_leaves_the_walked_stick_whole() {
        let spans: BTreeMap<u16, AxisSpan> =
            [(ABS_X, stick()), (ABS_Y, stick())].into_iter().collect();
        let mut bindings = walked_sticks();
        bindings.insert(Control::LeftTrigger, Binding::axis(1, 1));
        let mut t = Translator::new(&[], &spans, &bindings, &BTreeMap::new(), Faces::Positional);
        let up = t.translate(EV_ABS, ABS_Y, 0);
        assert!(
            up.contains(&Out {
                kind: EV_ABS,
                code: ABS_Y,
                value: -STICK_MAX
            }),
            "{up:?}"
        );
        let down = t.translate(EV_ABS, ABS_Y, 255);
        assert!(
            down.contains(&Out {
                kind: EV_ABS,
                code: ABS_Y,
                value: STICK_MAX
            }),
            "{down:?}"
        );
    }

    /// A generic walk from before the layout had sticks: buttons and triggers only.
    fn fourteen_control_walk() -> BTreeMap<Control, Binding> {
        [
            (Control::A, Binding::button(0)),
            (Control::B, Binding::button(1)),
            (Control::LeftTrigger, Binding::axis(2, 1)),
            (Control::RightTrigger, Binding::axis(5, 1)),
        ]
        .into_iter()
        .collect()
    }

    fn buttons_only_walk() -> BTreeMap<Control, Binding> {
        [
            (Control::A, Binding::button(0)),
            (Control::B, Binding::button(1)),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn a_right_stick_nobody_captured_rides_across_where_it_rests_centred() {
        let keys = [0x130, 0x131];
        let spans: BTreeMap<u16, AxisSpan> = [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ]
            .into_iter()
            .map(|code| {
                let span = if code == ABS_Z || code == ABS_RZ {
                    trigger()
                } else {
                    AxisSpan::new(-32768, 32767, 0)
                };
                (code, span)
            })
            .collect();
        let mut t = Translator::new(
            &keys,
            &spans,
            &fourteen_control_walk(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        let out = t.translate(EV_ABS, ABS_RX, 32767);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].code, out[0].value), (ABS_RX, STICK_MAX));
        assert_eq!(
            heard(out[0]),
            vec![Heard::Stick {
                side: "right",
                vertical: false,
                position: 1.0
            }]
        );
        let out = t.translate(EV_ABS, ABS_RY, -32768);
        assert_eq!((out[0].code, out[0].value), (ABS_RY, -STICK_MAX), "{out:?}");
        let out = t.translate(EV_ABS, ABS_RZ, 255);
        assert_eq!(
            out[0].code, ABS_RZ,
            "the walked trigger still lands as itself: {out:?}"
        );
    }

    #[test]
    fn a_right_axis_resting_at_an_end_is_an_adapters_trigger_and_is_not_carried() {
        let mut spans = BTreeMap::new();
        spans.insert(ABS_X, stick());
        spans.insert(ABS_Y, stick());
        spans.insert(ABS_RX, AxisSpan::new(0, 255, 24));
        spans.insert(ABS_RY, AxisSpan::new(0, 255, 24));
        let mut t = Translator::new(
            &[0x130],
            &spans,
            &buttons_only_walk(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert_eq!(t.translate(EV_ABS, ABS_RX, 255), Vec::new());
        assert_eq!(t.translate(EV_ABS, ABS_RY, 255), Vec::new());
    }

    #[test]
    fn a_right_stick_the_walk_put_elsewhere_is_not_also_carried_by_code() {
        let spans: BTreeMap<u16, AxisSpan> = [ABS_X, ABS_Y, ABS_RX, ABS_RY]
            .into_iter()
            .map(|code| (code, stick()))
            .collect();
        let mut bindings = buttons_only_walk();
        bindings.insert(Control::RightStickLeft, Binding::axis(0, -1));
        bindings.insert(Control::RightStickRight, Binding::axis(0, 1));
        let mut t = Translator::new(
            &[0x130],
            &spans,
            &bindings,
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_RX, 255),
            Vec::new(),
            "a second axis was driving the right stick"
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_RY, 255).first().map(|out| out.code),
            Some(ABS_RY),
            "the half nobody captured still rides"
        );
    }

    #[test]
    fn a_stick_nobody_captured_still_rides_across_untouched() {
        let keys = [0x120];
        let mut spans = BTreeMap::new();
        spans.insert(ABS_X, stick());
        spans.insert(ABS_Y, stick());
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::A, Binding::button(0));
        let mut t = Translator::new(
            &keys,
            &spans,
            &bindings,
            &BTreeMap::new(),
            Faces::Positional,
        );
        let out = t.translate(EV_ABS, ABS_X, 255);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].code, ABS_X);
    }

    #[test]
    fn a_captured_button_lands_on_its_360_button() {
        let mut t = captured();
        assert_eq!(
            t.translate(EV_KEY, 0x120, 1),
            vec![Out {
                kind: EV_KEY,
                code: 0x130,
                value: 1
            }]
        );
        assert_eq!(
            t.translate(EV_KEY, 0x120, 0),
            vec![Out {
                kind: EV_KEY,
                code: 0x130,
                value: 0
            }]
        );
        assert_eq!(
            t.translate(EV_KEY, 0x121, 1),
            vec![Out {
                kind: EV_KEY,
                code: 0x131,
                value: 1
            }]
        );
    }

    #[test]
    fn c_buttons_become_the_right_stick_and_let_go_returns_it_to_centre() {
        let mut t = captured();
        assert_eq!(
            t.translate(EV_KEY, 0x122, 1),
            vec![Out {
                kind: EV_ABS,
                code: ABS_RY,
                value: STICK_MIN + 1
            }]
        );
        assert_eq!(
            t.translate(EV_KEY, 0x123, 1),
            vec![Out {
                kind: EV_ABS,
                code: ABS_RY,
                value: 0
            }],
            "up and down cancel"
        );
        assert_eq!(
            t.translate(EV_KEY, 0x122, 0),
            vec![Out {
                kind: EV_ABS,
                code: ABS_RY,
                value: STICK_MAX
            }]
        );
        assert_eq!(
            t.translate(EV_KEY, 0x123, 0),
            vec![Out {
                kind: EV_ABS,
                code: ABS_RY,
                value: 0
            }]
        );
    }

    #[test]
    fn a_trigger_axis_is_rescaled_to_xpads_range_and_the_left_stick_rides_across() {
        let mut t = captured();
        assert_eq!(
            t.translate(EV_ABS, ABS_Z, 255),
            vec![Out {
                kind: EV_ABS,
                code: ABS_Z,
                value: 255
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_Z, 128),
            vec![Out {
                kind: EV_ABS,
                code: ABS_Z,
                value: 128
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_X, 255),
            vec![Out {
                kind: EV_ABS,
                code: ABS_X,
                value: STICK_MAX
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_X, 128),
            vec![Out {
                kind: EV_ABS,
                code: ABS_X,
                value: 0
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_X, 0),
            vec![Out {
                kind: EV_ABS,
                code: ABS_X,
                value: -32767
            }]
        );
    }

    #[test]
    fn a_control_the_source_lacks_is_never_pressed_and_an_unknown_key_does_nothing() {
        let mut t = captured();
        assert!(t.translate(EV_KEY, 0x1ff, 1).is_empty());
        assert!(
            t.translate(EV_KEY, 0x13C, 1).is_empty(),
            "no guide on this pad"
        );
    }

    #[test]
    fn the_same_value_twice_is_sent_once() {
        let mut t = captured();
        assert_eq!(t.translate(EV_KEY, 0x120, 1).len(), 1);
        assert!(
            t.translate(EV_KEY, 0x120, 1).is_empty(),
            "autorepeat is not a new press"
        );
    }

    /// The Deck's report of an Xbox Wireless Controller and an 8BitDo Ultimate 2 over
    /// Bluetooth (abs bits 30627): the triggers on BRAKE and GAS, the right stick on Z and RZ.
    fn bluetooth_xbox() -> (Vec<u16>, BTreeMap<u16, AxisSpan>) {
        let keys = vec![
            0x130, 0x131, 0x132, 0x133, 0x134, 0x135, 0x136, 0x137, 0x13A, 0x13B, 0x13C, 0x13D,
            0x13E,
        ];
        let mut spans = BTreeMap::new();
        for code in [ABS_X, ABS_Y, ABS_Z, ABS_RZ] {
            spans.insert(code, AxisSpan::new(0, 65535, 32768));
        }
        spans.insert(ABS_GAS, AxisSpan::new(0, 1023, 0));
        spans.insert(ABS_BRAKE, AxisSpan::new(0, 1023, 0));
        spans.insert(ABS_HAT0X, AxisSpan::new(-1, 1, 0));
        spans.insert(ABS_HAT0Y, AxisSpan::new(-1, 1, 0));
        (keys, spans)
    }

    #[test]
    fn a_bluetooth_xbox_pads_triggers_and_right_stick_reach_the_clone_with_no_walk() {
        let (keys, spans) = bluetooth_xbox();
        let own = own_bindings(&keys, &spans, Faces::Positional);
        for walk in [BTreeMap::new(), own] {
            let mut t = Translator::new(&keys, &spans, &walk, &BTreeMap::new(), Faces::Positional);
            let out = |code| Out {
                kind: EV_ABS,
                code,
                value: 0,
            };
            let at = |code, value| Out { value, ..out(code) };
            assert_eq!(t.translate(EV_ABS, ABS_BRAKE, 1023), [at(ABS_Z, 255)], "LT");
            assert_eq!(t.translate(EV_ABS, ABS_GAS, 1023), [at(ABS_RZ, 255)], "RT");
            assert_eq!(t.translate(EV_ABS, ABS_Z, 65535), [at(ABS_RX, STICK_MAX)]);
            assert_eq!(t.translate(EV_ABS, ABS_RZ, 0), [at(ABS_RY, -STICK_MAX)]);
            assert_eq!(t.translate(EV_ABS, ABS_X, 65535), [at(ABS_X, STICK_MAX)]);
        }
    }

    #[test]
    fn a_centred_z_beside_a_right_stick_on_rx_ry_drives_nothing() {
        let mut spans = BTreeMap::new();
        for code in [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY] {
            spans.insert(code, stick());
        }
        let mut t = Translator::new(
            &[],
            &spans,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert!(t.translate(EV_ABS, ABS_Z, 255).is_empty());
    }

    #[test]
    fn a_standard_pad_is_carried_across_code_for_code_with_xpads_x_and_y() {
        let keys = [
            0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13A, 0x13B, 0x13C, 0x13D, 0x13E,
        ];
        let mut spans = BTreeMap::new();
        for code in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            spans.insert(code, AxisSpan::new(-32768, 32767, 0));
        }
        spans.insert(ABS_Z, AxisSpan::new(0, 1023, 0));
        spans.insert(ABS_HAT0X, AxisSpan::new(-1, 1, 0));
        spans.insert(ABS_HAT0Y, AxisSpan::new(-1, 1, 0));
        let mut t = Translator::new(
            &keys,
            &spans,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        // xpad sends 0x133 for X, so danstick's Y (kernel BTN_NORTH) comes out as 0x134.
        assert_eq!(
            t.translate(EV_KEY, 0x133, 1),
            vec![Out {
                kind: EV_KEY,
                code: 0x134,
                value: 1
            }]
        );
        assert_eq!(
            t.translate(EV_KEY, 0x134, 1),
            vec![Out {
                kind: EV_KEY,
                code: 0x133,
                value: 1
            }]
        );
        assert_eq!(
            t.translate(EV_KEY, 0x13C, 1),
            vec![Out {
                kind: EV_KEY,
                code: 0x13C,
                value: 1
            }],
            "guide rides across"
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_Z, 1023),
            vec![Out {
                kind: EV_ABS,
                code: ABS_Z,
                value: 255
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_HAT0X, -1),
            vec![Out {
                kind: EV_ABS,
                code: ABS_HAT0X,
                value: -1
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_RX, 32767),
            vec![Out {
                kind: EV_ABS,
                code: ABS_RX,
                value: STICK_MAX
            }]
        );
        assert_eq!(
            t.translate(EV_ABS, ABS_RX, -32768),
            vec![Out {
                kind: EV_ABS,
                code: ABS_RX,
                value: -32767
            }]
        );
    }

    #[test]
    fn a_second_input_on_a_control_is_a_union_with_the_first() {
        let keys = [0x120, 0x121];
        let spans = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        bindings.insert(Control::RightShoulder, Binding::button(0));
        let mut extras = BTreeMap::new();
        extras.insert(Control::RightShoulder, vec![Binding::button(1)]);
        let mut t = Translator::new(&keys, &spans, &bindings, &extras, Faces::Positional);
        assert_eq!(
            t.translate(EV_KEY, 0x121, 1),
            vec![Out {
                kind: EV_KEY,
                code: 0x137,
                value: 1
            }],
            "the twin presses R"
        );
        t.translate(EV_KEY, 0x120, 1);
        assert!(
            t.translate(EV_KEY, 0x121, 0).is_empty(),
            "R is still down on the first"
        );
        assert_eq!(
            t.translate(EV_KEY, 0x120, 0),
            vec![Out {
                kind: EV_KEY,
                code: 0x137,
                value: 0
            }]
        );
    }

    #[test]
    fn release_all_lets_go_of_everything_held() {
        let mut t = captured();
        t.translate(EV_KEY, 0x120, 1);
        t.translate(EV_KEY, 0x122, 1);
        let released = t.release_all();
        assert!(released.contains(&Out {
            kind: EV_KEY,
            code: 0x130,
            value: 0
        }));
        assert!(released.contains(&Out {
            kind: EV_ABS,
            code: ABS_RY,
            value: 0
        }));
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn what_the_clone_reads_is_heard_by_a_controls_name() {
        let key = |code: u16, value: i32| Out {
            kind: EV_KEY,
            code,
            value,
        };
        let abs = |code: u16, value: i32| Out {
            kind: EV_ABS,
            code,
            value,
        };
        let down = |name: &'static str, down: bool| Heard::Control { name, down };
        assert_eq!(heard(key(0x130, 1)), [down("a", true)]);
        assert_eq!(heard(key(0x13B, 0)), [down("start", false)]);
        assert_eq!(heard(key(0x13C, 1)), [down("guide", true)]);
        assert!(heard(key(0x120, 1)).is_empty(), "no 360 button");
        assert_eq!(
            heard(abs(ABS_HAT0X, -1)),
            [down("dpleft", true), down("dpright", false)]
        );
        assert_eq!(
            heard(abs(ABS_HAT0Y, 0)),
            [down("dpup", false), down("dpdown", false)]
        );
        assert_eq!(heard(abs(ABS_Z, 127)), [down("lefttrigger", false)]);
        assert_eq!(heard(abs(ABS_RZ, 128)), [down("righttrigger", true)]);
        assert_eq!(heard(abs(ABS_RZ, i32::MAX)), [down("righttrigger", true)]);
        assert_eq!(
            heard(abs(ABS_RY, STICK_MIN)),
            [Heard::Stick {
                side: "right",
                vertical: true,
                position: -1.0
            }],
            "the stick's far end is one, whatever the range's odd edge"
        );
        assert_eq!(
            heard(abs(ABS_X, 0)),
            [Heard::Stick {
                side: "left",
                vertical: false,
                position: 0.0
            }]
        );
        assert!(heard(abs(0x20, 5)).is_empty(), "an axis the clone has not");
    }

    #[test]
    fn the_watched_names_and_controls_are_one_list() {
        let names: Vec<&str> = WATCHED_CONTROLS.iter().map(|c| c.as_str()).collect();
        assert_eq!(names, WATCHED);
    }

    #[test]
    fn only_an_event_that_can_move_a_watched_control_is_worth_translating() {
        let t = captured();
        assert!(t.may_watch(EV_KEY, 0x120), "bound to A");
        assert!(!t.may_watch(EV_KEY, 0x122), "bound to a C button");
        assert!(t.may_watch(EV_ABS, ABS_Z), "bound to the left trigger");
        assert!(!t.may_watch(EV_ABS, ABS_X), "a stick is never a chord");
        assert!(!t.may_watch(EV_KEY, 0x1ff), "not bound at all");
        let mut spans = BTreeMap::new();
        spans.insert(ABS_X, stick());
        spans.insert(ABS_Z, trigger());
        let bare = Translator::new(
            &[0x130, 0x133],
            &spans,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Faces::Positional,
        );
        assert!(bare.may_watch(EV_KEY, 0x130), "carried across by code as A");
        assert!(!bare.may_watch(EV_KEY, 0x133), "carried across as X");
        assert!(
            bare.may_watch(EV_ABS, ABS_Z),
            "a trigger by the kernel's convention"
        );
        assert!(
            !bare.may_watch(EV_ABS, ABS_X),
            "a stick by the kernel's convention"
        );
    }

    #[test]
    fn a_hat_is_heard_as_two_directions_whatever_its_value() {
        let abs = |code: u16, value: i32| Out {
            kind: EV_ABS,
            code,
            value,
        };
        let cases: [(u16, i32, &str, &str); 6] = [
            (ABS_HAT0X, -1, "dpleft", "dpright"),
            (ABS_HAT0X, -5, "dpleft", "dpright"),
            (ABS_HAT0X, 5, "dpright", "dpleft"),
            (ABS_HAT0Y, -1, "dpup", "dpdown"),
            (ABS_HAT0Y, 1, "dpdown", "dpup"),
            (ABS_HAT0Y, i32::MAX, "dpdown", "dpup"),
        ];
        for (code, value, active, other) in cases {
            assert_eq!(
                heard(abs(code, value)),
                [
                    Heard::Control {
                        name: active,
                        down: true
                    },
                    Heard::Control {
                        name: other,
                        down: false
                    },
                ],
                "code {code:#x} value {value}"
            );
        }
    }

    #[test]
    fn a_trigger_is_heard_down_from_half_its_travel_on() {
        let abs = |value: i32| Out {
            kind: EV_ABS,
            code: ABS_Z,
            value,
        };
        for (value, down) in [(0, false), (127, false), (128, true), (TRIGGER_MAX, true)] {
            assert_eq!(
                heard(abs(value)),
                [Heard::Control {
                    name: "lefttrigger",
                    down
                }],
                "value {value}"
            );
        }
    }

    #[test]
    fn release_all_centres_a_stick_carried_across_by_code() {
        let mut t = captured();
        t.translate(EV_ABS, ABS_X, 0);
        let released = t.release_all();
        assert!(
            released.contains(&Out {
                kind: EV_ABS,
                code: ABS_X,
                value: 0
            }),
            "{released:?}"
        );
        assert!(t.release_all().is_empty(), "centred once is centred");
    }

    #[test]
    fn the_layouts_own_bindings_name_every_button_by_its_ordinal() {
        let b = bindings();
        assert_eq!(b[&Control::A], Binding::button(0).with_ra_index(Some(0)));
        assert_eq!(
            b[&Control::X],
            Binding::button(2).with_ra_index(Some(2)),
            "SDL's x:b2 is 0x133"
        );
        assert_eq!(b[&Control::Y], Binding::button(3).with_ra_index(Some(3)));
        assert_eq!(b[&Control::DpadUp], Binding::hat(0, 1));
        assert_eq!(b[&Control::LeftTrigger], Binding::axis(2, 1));
        assert_eq!(b[&Control::RightStickUp], Binding::axis(4, -1));
        assert_eq!(spans()[&ABS_Z], AxisSpan::new(0, 255, 0));
        assert_eq!(spans()[&ABS_X], AxisSpan::new(STICK_MIN, STICK_MAX, 0));
    }
}
