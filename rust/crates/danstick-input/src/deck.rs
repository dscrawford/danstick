//! A Steam Deck's controls, read from the hidraw node Steam holds (docs/STEAM-DECK.md).
//! Decoded as hid-steam does, onto the `Steam Deck` node's codes, so profiles are shared.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use danstick_core::rumble;
use evdev::{AbsInfo, EventType, InputEvent};

use crate::lizard;
use crate::pad::Pad;

pub const VENDOR: u16 = 0x28DE;
pub const PRODUCT: u16 = 0x1205;
/// The kernel's name for the node this stands in for, so both share one profile.
pub const NAME: &str = "Steam Deck";

const BUS_USB: u16 = 0x03;
/// The version the Deck's USB descriptor carries; part of its GUID.
const VERSION: u16 = 0x0110;
const REPORT_BYTES: usize = 64;
const ID_CONTROLLER_DECK_STATE: u8 = 9;

/// hid-steam's `steam_deck_button_mappings`: byte, bit, and the code SteamOS's node writes.
const BUTTONS: [(usize, u8, u16); 24] = [
    (8, 0, 0x139),  // R2 pulled through, BTN_TR2
    (8, 1, 0x138),  // L2, BTN_TL2
    (8, 2, 0x137),  // R1, BTN_TR
    (8, 3, 0x136),  // L1, BTN_TL
    (8, 4, 0x134),  // Y, BTN_Y
    (8, 5, 0x131),  // B, BTN_B
    (8, 6, 0x133),  // X, BTN_X
    (8, 7, 0x130),  // A, BTN_A
    (9, 0, 0x220),  // d-pad up
    (9, 1, 0x223),  // d-pad right
    (9, 2, 0x222),  // d-pad left
    (9, 3, 0x221),  // d-pad down
    (9, 4, 0x13A),  // View, BTN_SELECT
    (9, 5, 0x13C),  // Steam, BTN_MODE
    (9, 6, 0x13B),  // Menu, BTN_START
    (9, 7, 0x226),  // L5, BTN_GRIPL2
    (10, 0, 0x227), // R5, BTN_GRIPR2
    (10, 1, 0x121), // left trackpad pressed, BTN_THUMB
    (10, 2, 0x122), // right trackpad pressed, BTN_THUMB2
    (10, 6, 0x13D), // L3, BTN_THUMBL
    (11, 2, 0x13E), // R3, BTN_THUMBR
    (13, 1, 0x224), // L4, BTN_GRIPL
    (13, 2, 0x225), // R4, BTN_GRIPR
    (14, 2, 0x126), // Quick Access, BTN_BASE
];

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_HAT1X: u16 = 0x12;
const ABS_HAT1Y: u16 = 0x13;
const ABS_HAT2X: u16 = 0x14;
const ABS_HAT2Y: u16 = 0x15;

/// hid-steam's `steam_deck_axis_mappings`: code, sign, offset. Y grows downwards on the node.
const AXES: [(u16, i32, usize); 6] = [
    (ABS_X, 1, 48),
    (ABS_Y, -1, 50),
    (ABS_RX, 1, 52),
    (ABS_RY, -1, 54),
    (ABS_HAT2Y, 1, 44),
    (ABS_HAT2X, 1, 46),
];

/// A trackpad's axes, its offset, and the bit that says a finger is on it.
const PADS: [(u16, u16, usize, u8); 2] =
    [(ABS_HAT0X, ABS_HAT0Y, 16, 3), (ABS_HAT1X, ABS_HAT1Y, 20, 4)];
/// Byte 10 holds the trackpads' touch bits.
const TOUCH_BYTE: usize = 10;

const AXIS_MAX: i32 = 32767;

/// `BUTTONS` lowest code first, the order the node's events for one report come out in.
const BUTTONS_BY_CODE: [(usize, u8, u16); BUTTONS.len()] = {
    let mut sorted = BUTTONS;
    let mut end = 1;
    while end < sorted.len() {
        let mut at = end;
        while at > 0 && sorted[at - 1].2 > sorted[at].2 {
            sorted.swap(at, at - 1);
            at -= 1;
        }
        end += 1;
    }
    sorted
};

/// Every axis lowest code first: the sticks, the two trackpads, the triggers.
const AXIS_CODES: [u16; 10] = [
    ABS_X, ABS_Y, ABS_RX, ABS_RY, ABS_HAT0X, ABS_HAT0Y, ABS_HAT1X, ABS_HAT1Y, ABS_HAT2X, ABS_HAT2Y,
];
/// An axis no report has given a value yet: outside what a reading clamps to.
const NOT_REPORTED: i32 = i32::MIN;

/// Whether these bytes are a state report.
fn is_state(report: &[u8]) -> bool {
    report.len() == REPORT_BYTES
        && report[0] == 1
        && report[1] == 0
        && report[2] == ID_CONTROLLER_DECK_STATE
}

/// A state report's axes in `AXIS_CODES`' order.
fn axes_of(report: &[u8]) -> [i32; AXIS_CODES.len()] {
    let at = |sign: i32, offset: usize| (sign * le16(report, offset)).clamp(-AXIS_MAX, AXIS_MAX);
    let pad = |offset: usize, bit: u8| {
        if report[TOUCH_BYTE] & (1 << bit) != 0 {
            le16(report, offset).clamp(-AXIS_MAX, AXIS_MAX)
        } else {
            0
        }
    };
    [
        at(1, 48),
        at(-1, 50),
        at(1, 52),
        at(-1, 54),
        pad(16, 3),
        pad(18, 3),
        pad(20, 4),
        pad(22, 4),
        at(1, 46),
        at(1, 44),
    ]
}

const FEATURE_REPORT_BYTES: usize = 64;
const ID_TRIGGER_RUMBLE_CMD: u8 = 0xEB;
/// A feature report with its report number, 0, in front.
const HIDIOCSFEATURE_65: rustix::ioctl::Opcode =
    crate::triton::hidiocsfeature(FEATURE_REPORT_BYTES as u32 + 1);
/// SDL's `SDL_RUMBLE_RESEND_MS`, for every pad whose driver does not say otherwise.
pub const RUMBLE_RESEND_MS: u64 = 2000;
/// The least time between two rumble writes (danstick#62).
pub const RUMBLE_GAP: std::time::Duration = std::time::Duration::from_millis(20);

/// SDL3 `SDL_hidapi_steamdeck.c` `HIDAPI_DriverSteamDeck_RumbleJoystick`'s feature report.
pub fn rumble_report(low: u16, high: u16) -> [u8; FEATURE_REPORT_BYTES + 1] {
    let mut report = [0u8; FEATURE_REPORT_BYTES + 1];
    report[1] = ID_TRIGGER_RUMBLE_CMD;
    // header.length 0, unRumbleType 0, unIntensity HAPTIC_INTENSITY_SYSTEM (0), as SDL sends.
    report[6..8].copy_from_slice(&low.to_le_bytes());
    report[8..10].copy_from_slice(&high.to_le_bytes());
    // nLeftGain 2, nRightGain 0.
    report[10] = 2;
    report
}

#[allow(unsafe_code)]
fn send_feature(fd: impl AsFd, report: [u8; FEATURE_REPORT_BYTES + 1]) -> io::Result<()> {
    // SAFETY: the opcode's length is the report's size.
    let setter = unsafe { rustix::ioctl::Setter::<HIDIOCSFEATURE_65, _>::new(report) };
    // SAFETY: the opcode matches the payload, and fd is a hidraw node open for writing.
    unsafe { rustix::ioctl::ioctl(fd, setter) }.map_err(io::Error::from)
}

fn le16(report: &[u8], at: usize) -> i32 {
    i32::from(i16::from_le_bytes([report[at], report[at + 1]]))
}

/// One state report as the node's events would have it, or None for any other report.
pub fn decode(report: &[u8]) -> Option<(BTreeMap<u16, i32>, BTreeMap<u16, i32>)> {
    if report.len() != REPORT_BYTES
        || report[0] != 1
        || report[1] != 0
        || report[2] != ID_CONTROLLER_DECK_STATE
    {
        return None;
    }
    let keys = BUTTONS
        .iter()
        .map(|&(byte, bit, code)| (code, i32::from(report[byte] & (1 << bit) != 0)))
        .collect();
    let mut axes: BTreeMap<u16, i32> = AXES
        .iter()
        .map(|&(code, sign, at)| (code, (sign * le16(report, at)).clamp(-AXIS_MAX, AXIS_MAX)))
        .collect();
    for (x, y, at, bit) in PADS {
        let touched = report[TOUCH_BYTE] & (1 << bit) != 0;
        let read = |offset: usize| if touched { le16(report, offset) } else { 0 };
        axes.insert(x, read(at).clamp(-AXIS_MAX, AXIS_MAX));
        axes.insert(y, read(at + 2).clamp(-AXIS_MAX, AXIS_MAX));
    }
    Some((keys, axes))
}

/// Opts in to reading the Deck from hidraw; off by default since a Deck read this way
/// was seen with its buttons back in lizard mode (GOTG, 2026-12-21).
pub const ENV_ENABLE: &str = "DANSTICK_DECK_HIDRAW";

pub fn enabled() -> bool {
    enabled_by(std::env::var(ENV_ENABLE).ok().as_deref())
}

pub fn enabled_by(value: Option<&str>) -> bool {
    value == Some("1")
}

/// The interface that carries the controls: a vendor collection, not the lizard mouse or keyboard.
pub fn carries_controls(descriptor: &[u8]) -> bool {
    lizard::application_collections(descriptor)
        .first()
        .is_some_and(|usage| usage >> 16 >= 0xFF00)
}

/// The Deck's controls as a pad, when Steam holds them: `evdev` is what discovery
/// already found, and a `Steam Deck` node among it is read as it is instead.
pub fn slots(evdev: &[Pad]) -> Vec<Pad> {
    slots_if(enabled(), evdev)
}

fn slots_if(enabled: bool, evdev: &[Pad]) -> Vec<Pad> {
    if !enabled
        || evdev
            .iter()
            .any(|pad| (pad.vid, pad.pid) == (VENDOR, PRODUCT))
        || !crate::pad::wanted_by_name(NAME)
    {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir("/sys/bus/hid/devices") else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    dirs.sort();
    for dir in dirs {
        let uevent = read_uevent(&dir);
        let ids = uevent
            .get("HID_ID")
            .and_then(|raw| lizard::ids_from_hid_id(raw));
        if ids != Some((VENDOR, PRODUCT)) {
            continue;
        }
        let Ok(descriptor) = std::fs::read(dir.join("report_descriptor")) else {
            continue;
        };
        if !carries_controls(&descriptor) {
            continue;
        }
        let Some(node) = first_hidraw(&dir) else {
            continue;
        };
        return vec![Pad {
            path: node,
            name: NAME.to_owned(),
            phys: uevent.get("HID_PHYS").cloned().unwrap_or_default(),
            uniq: uevent.get("HID_UNIQ").cloned().unwrap_or_default(),
            vid: VENDOR,
            pid: PRODUCT,
            syspath: dir,
            visible: false,
            motion: None,
        }];
    }
    Vec::new()
}

/// SDL's GUID for the `Steam Deck` node, version and all, so SDL knows it as itself.
pub fn guid() -> String {
    danstick_core::sdl::guid(BUS_USB, VENDOR, PRODUCT, VERSION, NAME)
}

pub fn owns(pad: &Pad) -> bool {
    (pad.vid, pad.pid) == (VENDOR, PRODUCT) && pad.path.to_string_lossy().starts_with("/dev/hidraw")
}

fn read_uevent(dir: &Path) -> BTreeMap<String, String> {
    let Ok(bytes) = std::fs::read(dir.join("uevent")) else {
        return BTreeMap::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn first_hidraw(dir: &Path) -> Option<PathBuf> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("hidraw"))
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("hidraw"))
        .collect();
    names.sort();
    names.first().map(|name| PathBuf::from("/dev").join(name))
}

#[derive(Debug)]
pub struct Source {
    fd: OwnedFd,
    path: PathBuf,
    /// What is down, a bit for each of `BUTTONS_BY_CODE`.
    keys: u32,
    /// Each of `AXIS_CODES` as last reported; `NOT_REPORTED` until the first report.
    axes: [i32; AXIS_CODES.len()],
    /// Opened at the first rumble: a game that never rumbles writes Steam's device nothing.
    writer: Option<crate::rumble_out::Writer>,
    pub rumble: rumble::Player,
}

impl Drop for Source {
    fn drop(&mut self) {
        log::info!("deck: closed {}", self.path.display());
    }
}

impl Source {
    pub fn open(path: &Path) -> io::Result<Self> {
        use rustix::fs::{FileType, Mode, OFlags};
        // Read only: nothing is sent to a device Steam is configuring.
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        let stat = rustix::fs::fstat(&fd).map_err(io::Error::from)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        // Each open and close, so an incident can be laid beside hid-steam's connected lines.
        log::info!("deck: opened {}", path.display());
        Ok(Self {
            fd,
            path: path.to_path_buf(),
            keys: 0,
            axes: [NOT_REPORTED; AXIS_CODES.len()],
            writer: None,
            rumble: rumble::Player::new(RUMBLE_RESEND_MS),
        })
    }

    /// Tell the motors what the rumble player wants at `now_ms`, if anything changed or is due.
    pub fn send_rumble(&mut self, now_ms: u64) -> io::Result<()> {
        let Some((low, high)) = self.rumble.due(now_ms) else {
            return Ok(());
        };
        if self.writer.is_none() {
            use rustix::fs::{Mode, OFlags};
            let fd = rustix::fs::open(
                &self.path,
                OFlags::WRONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .map_err(io::Error::from)?;
            let writer = crate::rumble_out::Writer::spawn(
                &self.path.display().to_string(),
                RUMBLE_GAP,
                move |low, high| send_feature(&fd, rumble_report(low, high)),
            )?;
            self.writer = Some(writer);
        }
        if let Some(writer) = &self.writer {
            writer.post(low, high);
        }
        Ok(())
    }

    /// Rumble levels a newer one replaced before the pad was written.
    pub fn output_replaced(&self) -> u64 {
        self.writer
            .as_ref()
            .map_or(0, crate::rumble_out::Writer::replaced)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn fetch_events(&mut self, out: &mut Vec<InputEvent>) -> io::Result<()> {
        let before = out.len();
        let mut buffer = [0u8; REPORT_BYTES];
        let mut read_any = false;
        const MAX_REPORTS_PER_WAKE: usize = 128;
        for _ in 0..MAX_REPORTS_PER_WAKE {
            match rustix::io::read(&self.fd, &mut buffer) {
                Ok(0) => break,
                Ok(size) => {
                    read_any = true;
                    self.consume(&buffer[..size], out);
                }
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => return Err(io::Error::from(error)),
            }
        }
        if !read_any && out.len() == before {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        if out.len() > before {
            out.push(InputEvent::new_now(EventType::SYNCHRONIZATION.0, 0, 0));
        }
        Ok(())
    }

    /// The node's events for one report: only what changed.
    pub fn consume(&mut self, report: &[u8], out: &mut Vec<InputEvent>) {
        if !is_state(report) {
            return;
        }
        let mut keys = 0u32;
        for (index, &(byte, bit, _)) in BUTTONS_BY_CODE.iter().enumerate() {
            keys |= u32::from(report[byte] >> bit & 1) << index;
        }
        let changed = keys ^ self.keys;
        if changed != 0 {
            for (index, &(_, _, code)) in BUTTONS_BY_CODE.iter().enumerate() {
                if changed >> index & 1 != 0 {
                    let value = (keys >> index & 1) as i32;
                    out.push(InputEvent::new_now(EventType::KEY.0, code, value));
                }
            }
            self.keys = keys;
        }
        let axes = axes_of(report);
        for ((code, value), last) in AXIS_CODES.into_iter().zip(axes).zip(self.axes.iter_mut()) {
            if *last != value {
                *last = value;
                out.push(InputEvent::new_now(EventType::ABSOLUTE.0, code, value));
            }
        }
    }

    /// What the `Steam Deck` node declares, code for code.
    pub fn capabilities(&self) -> (Vec<u16>, Vec<(u16, AbsInfo)>) {
        capabilities()
    }

    pub fn held_keys(&self) -> Vec<u16> {
        BUTTONS_BY_CODE
            .iter()
            .enumerate()
            .filter(|(index, _)| self.keys >> index & 1 != 0)
            .map(|(_, &(_, _, code))| code)
            .collect()
    }
}

/// What the `Steam Deck` node declares, code for code.
pub fn capabilities() -> (Vec<u16>, Vec<(u16, AbsInfo)>) {
    let mut keys: Vec<u16> = BUTTONS.iter().map(|&(_, _, code)| code).collect();
    keys.sort_unstable();
    let stick = AbsInfo::new(0, -AXIS_MAX, AXIS_MAX, 0, 0, 0);
    let trackpad = AbsInfo::new(0, -AXIS_MAX, AXIS_MAX, 256, 0, 0);
    let trigger = AbsInfo::new(0, 0, AXIS_MAX, 0, 0, 0);
    let axes = vec![
        (ABS_X, stick),
        (ABS_Y, stick),
        (ABS_RX, stick),
        (ABS_RY, stick),
        (ABS_HAT0X, trackpad),
        (ABS_HAT0Y, trackpad),
        (ABS_HAT1X, trackpad),
        (ABS_HAT1Y, trackpad),
        (ABS_HAT2X, trigger),
        (ABS_HAT2Y, trigger),
    ];
    (keys, axes)
}

impl AsRawFd for Source {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl AsFd for Source {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakepad::STEAM_DECK;

    /// A state report with `pressed` (byte, bit) set and every axis at rest.
    fn report(pressed: &[(usize, u8)]) -> [u8; REPORT_BYTES] {
        let mut report = [0u8; REPORT_BYTES];
        report[0] = 1;
        report[2] = ID_CONTROLLER_DECK_STATE;
        report[3] = 64;
        for &(byte, bit) in pressed {
            report[byte] |= 1 << bit;
        }
        report
    }

    fn opened() -> Source {
        let devnull = rustix::fs::open(
            "/dev/null",
            rustix::fs::OFlags::RDONLY,
            rustix::fs::Mode::empty(),
        )
        .expect("/dev/null");
        Source {
            fd: devnull,
            path: PathBuf::from("/dev/hidraw-test"),
            keys: 0,
            axes: [NOT_REPORTED; AXIS_CODES.len()],
            writer: None,
            rumble: rumble::Player::new(RUMBLE_RESEND_MS),
        }
    }

    fn keys_pressed(events: &[InputEvent]) -> Vec<(u16, i32)> {
        events
            .iter()
            .filter(|event| event.event_type() == EventType::KEY)
            .map(|event| (event.code(), event.value()))
            .collect()
    }

    #[test]
    fn the_source_declares_exactly_what_the_steam_deck_node_does() {
        let (keys, axes) = capabilities();
        let mut node_keys = STEAM_DECK.key_codes();
        node_keys.sort_unstable();
        assert_eq!(keys, node_keys, "the same buttons, so profiles index alike");
        let mut ours: Vec<(u16, i32, i32, i32)> = axes
            .iter()
            .map(|(code, info)| (*code, info.minimum(), info.maximum(), info.fuzz()))
            .collect();
        ours.sort_unstable();
        let mut theirs: Vec<(u16, i32, i32, i32)> = STEAM_DECK
            .axes
            .iter()
            .map(|(_, axis)| (axis.code, axis.minimum, axis.maximum, axis.fuzz))
            .collect();
        theirs.sort_unstable();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn every_button_lands_on_the_code_the_fixture_names_it() {
        for (name, at) in [
            ("a", (8, 7)),
            ("b", (8, 5)),
            ("x", (8, 6)),
            ("y", (8, 4)),
            ("l", (8, 3)),
            ("r", (8, 2)),
            ("select", (9, 4)),
            ("start", (9, 6)),
            ("home", (9, 5)),
            ("up", (9, 0)),
            ("right", (9, 1)),
            ("left", (9, 2)),
            ("down", (9, 3)),
            ("l3", (10, 6)),
            ("r3", (11, 2)),
            ("quickaccess", (14, 2)),
            ("l4", (13, 1)),
            ("r4", (13, 2)),
            ("l5", (9, 7)),
            ("r5", (10, 0)),
        ] {
            let mut source = opened();
            let mut out = Vec::new();
            source.consume(&report(&[at]), &mut out);
            let code = STEAM_DECK.button(name).expect(name);
            assert_eq!(keys_pressed(&out), [(code, 1)], "{name}");
        }
    }

    #[test]
    fn r4_is_reported_down_then_up_and_nothing_repeats() {
        let mut source = opened();
        let mut out = Vec::new();
        source.consume(&report(&[]), &mut out);
        let rest = out.len();
        out.clear();
        source.consume(&report(&[(13, 2)]), &mut out);
        assert_eq!(keys_pressed(&out), [(0x225, 1)]);
        out.clear();
        source.consume(&report(&[(13, 2)]), &mut out);
        assert!(out.is_empty(), "a held R4 is one event");
        source.consume(&report(&[]), &mut out);
        assert_eq!(keys_pressed(&out), [(0x225, 0)]);
        assert!(rest > 0, "the first report says where every axis rests");
    }

    #[test]
    fn sticks_point_up_as_the_node_does_and_triggers_are_their_own_axes() {
        let mut raw = report(&[]);
        raw[50..52].copy_from_slice(&20000i16.to_le_bytes());
        raw[44..46].copy_from_slice(&32767i16.to_le_bytes());
        raw[54..56].copy_from_slice(&i16::MIN.to_le_bytes());
        let (_, axes) = decode(&raw).expect("a state report");
        assert_eq!(axes[&ABS_Y], -20000, "hid-steam flips Y");
        assert_eq!(axes[&ABS_HAT2Y], 32767, "the left trigger");
        assert_eq!(axes[&ABS_RY], AXIS_MAX, "-(-32768) is clamped");
    }

    #[test]
    fn a_trackpad_reads_only_while_a_finger_is_on_it() {
        let mut raw = report(&[]);
        raw[16..18].copy_from_slice(&1234i16.to_le_bytes());
        assert_eq!(decode(&raw).expect("state").1[&ABS_HAT0X], 0);
        raw[TOUCH_BYTE] |= 1 << 3;
        assert_eq!(decode(&raw).expect("state").1[&ABS_HAT0X], 1234);
    }

    #[test]
    fn anything_but_a_deck_state_report_is_ignored() {
        let mut battery = report(&[(8, 7)]);
        battery[2] = 4;
        assert!(decode(&battery).is_none());
        assert!(decode(&report(&[])[..63]).is_none(), "a short read");
    }

    #[test]
    fn the_controls_are_the_vendor_interface_not_the_lizard_mouse_or_keyboard() {
        // Usage Page (Vendor 0xFFFF), Usage 1, Collection (Application).
        assert!(carries_controls(&[
            0x06, 0xFF, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0
        ]));
        // Usage Page (Generic Desktop), Usage (Mouse) and (Keyboard).
        assert!(!carries_controls(&[
            0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0xC0
        ]));
        assert!(!carries_controls(&[
            0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0
        ]));
    }

    #[test]
    fn a_deck_node_already_found_is_read_as_it_is() {
        let node = STEAM_DECK.pad("event9");
        assert!(slots_if(true, &[node]).is_empty());
    }

    #[test]
    fn the_hidraw_source_is_off_unless_asked_for() {
        assert!(!enabled_by(None));
        assert!(!enabled_by(Some("")));
        assert!(!enabled_by(Some("0")));
        assert!(enabled_by(Some("1")));
        // Off, discovery adds no Deck whatever the machine has.
        assert!(slots_if(false, &[]).is_empty());
    }

    /// `consume` as it was before: two maps built for every report, and a map insert a control.
    #[derive(Default)]
    struct OldConsume {
        keys: BTreeMap<u16, i32>,
        axes: BTreeMap<u16, i32>,
    }

    impl OldConsume {
        fn consume(&mut self, report: &[u8], out: &mut Vec<(u16, u16, i32)>) {
            let Some((keys, axes)) = decode(report) else {
                return;
            };
            for (code, value) in keys {
                if self.keys.insert(code, value).unwrap_or(0) != value {
                    out.push((EventType::KEY.0, code, value));
                }
            }
            for (code, value) in axes {
                if self.axes.insert(code, value) != Some(value) {
                    out.push((EventType::ABSOLUTE.0, code, value));
                }
            }
        }

        fn held_keys(&self) -> Vec<u16> {
            self.keys
                .iter()
                .filter(|(_, &value)| value != 0)
                .map(|(&code, _)| code)
                .collect()
        }
    }

    /// The next report of a random stream: mostly a state report a little off the last one.
    fn random_report(seed: &mut u64, raw: &mut [u8; REPORT_BYTES]) -> Vec<u8> {
        let mut draw = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        match draw() % 12 {
            0 => {
                for byte in raw[8..15].iter_mut() {
                    *byte = draw() as u8;
                }
            }
            1 => raw[8..15].fill(0),
            2..=6 => raw[8 + (draw() % 7) as usize] ^= 1 << (draw() % 8),
            _ => {}
        }
        for at in [16, 18, 20, 22, 44, 46, 48, 50, 52, 54] {
            let value: i16 = match draw() % 10 {
                0 => i16::MIN,
                1 => i16::MAX,
                2 => 0,
                3..=5 => draw() as i16,
                _ => continue,
            };
            raw[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        let mut report = raw.to_vec();
        match draw() % 30 {
            0 => report[2] = 4,
            1 => report[0] = 2,
            2 => report[1] = 1,
            3 => report.truncate((draw() % 64) as usize),
            _ => {}
        }
        report
    }

    #[test]
    fn random_report_streams_give_the_events_the_map_decode_gave() {
        for start in 1..=8u64 {
            let mut seed = 0x9E37_79B9_7F4A_7C15 ^ start;
            let mut raw = report(&[]);
            let mut source = opened();
            let mut old = OldConsume::default();
            for step in 0..3000 {
                let report = random_report(&mut seed, &mut raw);
                let mut expected = Vec::new();
                old.consume(&report, &mut expected);
                let mut events = Vec::new();
                source.consume(&report, &mut events);
                let got: Vec<(u16, u16, i32)> = events
                    .iter()
                    .map(|event| (event.event_type().0, event.code(), event.value()))
                    .collect();
                assert_eq!(got, expected, "seed {start}, report {step}: {report:02x?}");
                assert_eq!(
                    source.held_keys(),
                    old.held_keys(),
                    "seed {start}, report {step}"
                );
            }
        }
    }
}
