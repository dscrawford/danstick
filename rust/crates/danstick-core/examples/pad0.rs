use danstick_core::binding::Binding;
use danstick_core::control::Control;
use danstick_core::standard::Faces;
use danstick_core::xbox::{self, Translator};
use std::collections::BTreeMap;
fn main() {
    // pad_0's console:gamecube walk, as stored on the Deck.
    let mut b = BTreeMap::new();
    for (c, x) in [
        (Control::A, Binding::button(0)),
        (Control::B, Binding::button(1)),
        (Control::X, Binding::button(2)),
        (Control::Y, Binding::button(3)),
        (Control::LeftShoulder, Binding::button(4)),
        (Control::RightShoulder, Binding::button(5)),
        (Control::Start, Binding::button(7)),
        (Control::DpadUp, Binding::hat(0, 1)),
        (Control::DpadDown, Binding::hat(0, 4)),
        (Control::DpadLeft, Binding::hat(0, 8)),
        (Control::DpadRight, Binding::hat(0, 2)),
        (Control::RightStickLeft, Binding::axis(3, -1)),
        (Control::RightStickRight, Binding::axis(3, 1)),
        (Control::RightStickUp, Binding::axis(4, -1)),
        (Control::RightStickDown, Binding::axis(4, 1)),
        (Control::RightTrigger, Binding::axis(5, 1)),
        (Control::LeftStickLeft, Binding::axis(0, -1)),
        (Control::LeftStickRight, Binding::axis(0, 1)),
        (Control::LeftStickUp, Binding::axis(1, -1)),
        (Control::LeftStickDown, Binding::axis(1, 1)),
        (Control::LeftTrigger, Binding::axis(2, 1)),
        (Control::Back, Binding::button(6)),
    ] {
        b.insert(c, x);
    }
    // The source: a 360 pad as xpad / Steam Input present it.
    let keys = xbox::KEYS.to_vec();
    let spans = xbox::spans();
    let mut t = Translator::new(&keys, &spans, &b, &BTreeMap::new(), Faces::Xpad);
    println!("ABS_X 30000 -> {:?}", t.translate(3, 0, 30000));
    println!("ABS_Y -30000 -> {:?}", t.translate(3, 1, -30000));
    println!("HAT0X 1 -> {:?}", t.translate(3, 0x10, 1));
    println!("ABS_RX 30000 -> {:?}", t.translate(3, 3, 30000));
}
