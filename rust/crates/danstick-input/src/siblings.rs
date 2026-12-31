//! A controller's keyboard and mouse are danstick's to hold while it is seated.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use evdev::{KeyCode, RelativeAxisCode};
use log::{debug, info, warn};

use danstick_core::capability::Mask;

use crate::pad::Pad;

pub const VALVE_VID: u16 = 0x28de;

/// A keyboard or mouse node, with what ties it to a controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub path: PathBuf,
    pub name: String,
    pub uniq: String,
    pub vid: u16,
    /// Types letters, or moves a pointer; nothing else is worth holding.
    pub keyboard: bool,
    pub mouse: bool,
    /// The USB device the node hangs off, if any.
    pub usb: Option<PathBuf>,
}

/// The nodes a seated `pad` should hold beside its joystick.
pub fn of(pad: &Pad, nodes: &[Node]) -> Vec<PathBuf> {
    let usb = usb_of(pad);
    nodes
        .iter()
        .filter(|node| node.path != pad.path && (node.keyboard || node.mouse))
        .filter(|node| {
            ties(
                pad,
                usb.as_deref(),
                &node.uniq,
                node.vid,
                node.usb.as_deref(),
            )
        })
        .map(|node| node.path.clone())
        .collect()
}

/// Whether a node with this `uniq`, vendor and USB device could belong to one of `pads`.
pub fn could_be_sibling(pads: &[&Pad], uniq: &str, vid: u16, usb: Option<&Path>) -> bool {
    pads.iter()
        .any(|pad| ties(pad, usb_of(pad).as_deref(), uniq, vid, usb))
}

fn ties(pad: &Pad, pad_usb: Option<&Path>, uniq: &str, vid: u16, usb: Option<&Path>) -> bool {
    // Never by phys: Bluetooth pads share it.
    (!pad.uniq.is_empty() && uniq == pad.uniq)
        || (pad.vid == VALVE_VID && vid == VALVE_VID)
        || pad_usb.is_some_and(|mine| usb == Some(mine))
}

/// A hidraw pad's USB device; not an evdev pad's, whose receiver a desk keyboard may share.
pub fn usb_of(pad: &Pad) -> Option<PathBuf> {
    if !pad.path.to_string_lossy().starts_with("/dev/hidraw") {
        return None;
    }
    usb_device(&pad.syspath)
}

/// The nearest ancestor of `syspath` that is a USB device (has `idVendor` and `busnum`).
pub fn usb_device(syspath: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(syspath).ok()?;
    real.ancestors()
        .find(|dir| dir.join("idVendor").is_file() && dir.join("busnum").is_file())
        .map(Path::to_path_buf)
}

/// What a node does, from its sysfs bitmaps: (keyboard, mouse), or None if unreadable.
fn sysfs_kind(path: &Path) -> Option<(bool, bool)> {
    let caps = Path::new("/sys/class/input")
        .join(path.file_name()?)
        .join("device/capabilities");
    let read = |leaf: &str| Mask::parse(&std::fs::read_to_string(caps.join(leaf)).ok()?);
    let keys = read("key")?;
    let rel = read("rel")?;
    let keyboard = keys.bit(KeyCode::KEY_A.0.into()) && keys.bit(KeyCode::KEY_ENTER.0.into());
    let mouse = rel.bit(RelativeAxisCode::REL_X.0.into()) || keys.bit(KeyCode::BTN_LEFT.0.into());
    Some((keyboard, mouse))
}

fn opened_kind(path: &Path) -> Option<(bool, bool)> {
    let opened = evdev::Device::open(path).ok()?;
    let keys = opened.supported_keys();
    let keyboard =
        keys.is_some_and(|keys| keys.contains(KeyCode::KEY_A) && keys.contains(KeyCode::KEY_ENTER));
    let mouse = opened
        .supported_relative_axes()
        .is_some_and(|axes| axes.contains(RelativeAxisCode::REL_X))
        || keys.is_some_and(|keys| keys.contains(KeyCode::BTN_LEFT));
    Some((keyboard, mouse))
}

/// The keyboard and mouse nodes that could be `pads`' own, opening none of the rest.
pub fn scan(pads: &[&Pad]) -> Vec<Node> {
    if pads.is_empty() {
        return Vec::new();
    }
    let Ok(devices) = crate::inventory::events() else {
        return Vec::new();
    };
    let only = std::env::var(crate::pad::ENV_ONLY).unwrap_or_default();
    let hidraw_pads = pads.iter().any(|pad| usb_of(pad).is_some());
    let mut out = Vec::new();
    for device in devices {
        let Some(path) = device.devnode().map(Path::to_path_buf) else {
            continue;
        };
        if !path.to_string_lossy().starts_with("/dev/input/event") {
            continue;
        }
        let parent = device.parent();
        let owner = parent.as_ref().unwrap_or(&device);
        let name = crate::pad::attribute(owner, "name").unwrap_or_default();
        if !only.is_empty() && !name.contains(&only) {
            continue;
        }
        let uniq = crate::pad::attribute(owner, "uniq").unwrap_or_default();
        let vid = crate::pad::hex_attribute(owner, "id/vendor");
        let usb = if hidraw_pads {
            usb_device(device.syspath())
        } else {
            None
        };
        // Opening a USB device wakes it, on the loop that forwards every seated pad.
        if !could_be_sibling(pads, &uniq, vid, usb.as_deref()) {
            continue;
        }
        let Some((keyboard, mouse)) = sysfs_kind(&path).or_else(|| opened_kind(&path)) else {
            continue;
        };
        if !keyboard && !mouse {
            continue;
        }
        out.push(Node {
            path,
            name,
            uniq,
            vid,
            keyboard,
            mouse,
            usb,
        });
    }
    out
}

/// The nodes currently held, open and grabbed; dropping one releases it.
#[derive(Debug, Default)]
pub struct Held {
    open: BTreeMap<PathBuf, evdev::Device>,
}

impl Held {
    pub fn paths(&self) -> Vec<&Path> {
        self.open.keys().map(PathBuf::as_path).collect()
    }

    /// Hold exactly `wanted`: grab what is new, let go of what is not wanted.
    pub fn sync(&mut self, wanted: &BTreeSet<PathBuf>) {
        let stale: Vec<PathBuf> = self
            .open
            .keys()
            .filter(|path| !wanted.contains(*path))
            .cloned()
            .collect();
        for path in stale {
            self.open.remove(&path);
            info!("released {}", path.display());
        }
        for path in wanted {
            if self.open.contains_key(path) {
                continue;
            }
            match evdev::Device::open(path) {
                Ok(mut device) => match device.grab() {
                    Ok(()) => {
                        info!(
                            "holding {} ({})",
                            path.display(),
                            device.name().unwrap_or("?")
                        );
                        self.open.insert(path.clone(), device);
                    }
                    Err(error) => warn!("could not hold {}: {error}", path.display()),
                },
                Err(error) => debug!("could not open {} to hold it: {error}", path.display()),
            }
        }
    }

    pub fn release_all(&mut self) {
        self.sync(&BTreeSet::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(path: &str, name: &str, uniq: &str, vid: u16) -> Pad {
        Pad {
            path: PathBuf::from(path),
            name: name.to_owned(),
            phys: "b8:27:eb:00:00:01".to_owned(),
            uniq: uniq.to_owned(),
            vid,
            pid: 0x028e,
            syspath: PathBuf::new(),
            visible: true,
            motion: None,
        }
    }

    fn node(path: &str, name: &str, uniq: &str, vid: u16, keyboard: bool, mouse: bool) -> Node {
        Node {
            path: PathBuf::from(path),
            name: name.to_owned(),
            uniq: uniq.to_owned(),
            vid,
            keyboard,
            mouse,
            usb: None,
        }
    }

    #[test]
    fn an_xbox_pads_keyboard_and_mouse_share_its_uniq_and_are_held() {
        let xbox = pad(
            "/dev/input/event258",
            "Xbox Wireless Controller",
            "0c:35:26:75:f6:2b",
            0x045e,
        );
        let nodes = [
            node(
                "/dev/input/event259",
                "Xbox Wireless Controller Keyboard",
                "0c:35:26:75:f6:2b",
                0x045e,
                true,
                false,
            ),
            node(
                "/dev/input/event260",
                "Xbox Wireless Controller Mouse",
                "0c:35:26:75:f6:2b",
                0x045e,
                false,
                true,
            ),
            node(
                "/dev/input/event261",
                "Xbox Wireless Controller Consumer Control",
                "0c:35:26:75:f6:2b",
                0x045e,
                false,
                false,
            ),
        ];
        assert_eq!(
            of(&xbox, &nodes),
            [
                PathBuf::from("/dev/input/event259"),
                PathBuf::from("/dev/input/event260")
            ],
            "consumer control types nothing and moves nothing"
        );
    }

    #[test]
    fn bluez_media_keys_share_the_adapters_phys_and_are_somebody_elses() {
        let xbox = pad(
            "/dev/input/event258",
            "Xbox Wireless Controller",
            "0c:35:26:75:f6:2b",
            0x045e,
        );
        let phone = node(
            "/dev/input/event3",
            "nixos #1 (MCS)",
            "a4:c3:f0:11:22:33",
            0x0000,
            true,
            false,
        );
        assert!(of(&xbox, &[phone]).is_empty());
    }

    #[test]
    fn the_pucks_lizard_keyboards_carry_no_uniq_and_are_known_by_vendor() {
        let puck = pad(
            "/dev/input/event9",
            "Valve Software Steam Controller",
            "",
            VALVE_VID,
        );
        let nodes = [
            node(
                "/dev/input/event1",
                "Valve Software Steam Controller Puck Keyboard",
                "",
                VALVE_VID,
                true,
                false,
            ),
            node(
                "/dev/input/event2",
                "Valve Software Steam Controller Puck Mouse",
                "",
                VALVE_VID,
                false,
                true,
            ),
            node(
                "/dev/input/event0",
                "AT Translated Set 2 keyboard",
                "",
                0x0001,
                true,
                false,
            ),
        ];
        assert_eq!(
            of(&puck, &nodes).len(),
            2,
            "the laptop's own keyboard stays"
        );
    }

    #[test]
    fn a_pad_with_no_uniq_and_no_vendor_rule_holds_nothing() {
        let usb = pad("/dev/input/event5", "Generic USB Joystick", "", 0x0079);
        let nodes = [node(
            "/dev/input/event6",
            "Generic USB Keyboard",
            "",
            0x0079,
            true,
            false,
        )];
        assert!(of(&usb, &nodes).is_empty(), "an empty uniq matches nothing");
    }

    #[test]
    fn a_desks_keyboard_is_no_pads_and_is_never_looked_at() {
        let xbox = pad(
            "/dev/input/event258",
            "Xbox Wireless Controller",
            "0c:35:26:75:f6:2b",
            0x045e,
        );
        let deck = pad("/dev/input/event259", "Steam Deck", "", VALVE_VID);
        assert!(could_be_sibling(
            &[&xbox],
            "0c:35:26:75:f6:2b",
            0x045e,
            None
        ));
        assert!(could_be_sibling(&[&deck], "", VALVE_VID, None));
        assert!(
            !could_be_sibling(&[&xbox, &deck], "", 0x046d, None),
            "a USB keyboard with no uniq"
        );
        assert!(
            !could_be_sibling(&[], "0c:35:26:75:f6:2b", VALVE_VID, None),
            "nobody seated"
        );
    }

    #[test]
    fn the_pads_own_node_is_never_a_sibling() {
        let xbox = pad(
            "/dev/input/event258",
            "Xbox Wireless Controller",
            "u",
            0x045e,
        );
        let itself = node(
            "/dev/input/event258",
            "Xbox Wireless Controller",
            "u",
            0x045e,
            true,
            true,
        );
        assert!(of(&xbox, &[itself]).is_empty());
    }

    #[test]
    fn a_hidraw_pads_keyboard_on_the_same_usb_device_is_its_own() {
        let root = std::env::temp_dir().join(format!("danstick-usb-{}", std::process::id()));
        let device = root.join("usb1/1-2");
        let interface = device.join("1-2:1.2/0003:1234:5678.0007");
        std::fs::create_dir_all(&interface).expect("mkdir");
        std::fs::write(device.join("idVendor"), "1234\n").expect("idVendor");
        std::fs::write(device.join("busnum"), "1\n").expect("busnum");
        let mut raw = pad(
            "/dev/hidraw2",
            "Some Raw Pad",
            "abc/0003:1234:5678.0007",
            0x1234,
        );
        raw.syspath = interface;
        let usb = usb_device(&raw.syspath);
        assert_eq!(
            usb.as_deref(),
            std::fs::canonicalize(&device).ok().as_deref()
        );

        let mut lizard = node(
            "/dev/input/event1",
            "Some Raw Pad Keyboard",
            "abc",
            0x1234,
            true,
            false,
        );
        lizard.usb = usb.clone();
        let mut desk = node(
            "/dev/input/event7",
            "Desk Keyboard",
            "",
            0x046d,
            true,
            false,
        );
        desk.usb = Some(root.join("usb1/1-3"));
        assert_eq!(
            of(&raw, &[lizard, desk.clone()]),
            [PathBuf::from("/dev/input/event1")]
        );

        // An evdev pad on the same USB device does not claim it: a receiver can be shared.
        let mut evdev = raw.clone();
        evdev.path = PathBuf::from("/dev/input/event5");
        desk.usb = usb;
        assert!(of(&evdev, &[desk]).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
