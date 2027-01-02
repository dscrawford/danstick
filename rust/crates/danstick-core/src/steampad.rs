//! Which controller is behind one of Steam's virtual pads, from the file Steam names in
//! `SteamVirtualGamepadInfo`, so a pad is known by its controller and not by Steam's slot.

use std::collections::BTreeMap;

use crate::profile;

/// Steam's virtual pad, whatever it mirrors.
pub const VID: u16 = 0x28de;
pub const PID: u16 = 0x11ff;

const NAME_PREFIX: &str = "Microsoft X-Box 360 pad ";

/// The controller Steam says is in one of its slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Behind {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
}

/// Steam's slot for a pad it made, from the number its name ends in.
pub fn slot_of(vid: u16, pid: u16, name: &str) -> Option<u32> {
    if (vid, pid) != (VID, PID) {
        return None;
    }
    name.strip_prefix(NAME_PREFIX)?.trim().parse().ok()
}

/// Steam's `[slot N]` sections, each with the controller's VID, PID and name; a section
/// missing either id is left out.
pub fn parse_info(text: &str) -> BTreeMap<u32, Behind> {
    let mut out = BTreeMap::new();
    let mut slot: Option<u32> = None;
    let (mut vid, mut pid, mut name) = (None, None, String::new());
    let mut flush = |slot: Option<u32>, vid: Option<u16>, pid: Option<u16>, name: &str| {
        if let (Some(slot), Some(vid), Some(pid)) = (slot, vid, pid) {
            out.insert(
                slot,
                Behind {
                    vid,
                    pid,
                    name: name.to_owned(),
                },
            );
        }
    };
    for line in text.lines().map(str::trim) {
        if let Some(number) = line
            .strip_prefix("[slot ")
            .and_then(|rest| rest.strip_suffix(']'))
        {
            flush(slot, vid, pid, &name);
            slot = number.trim().parse().ok();
            (vid, pid, name) = (None, None, String::new());
        } else if let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "VID" => vid = hex(value),
                "PID" => pid = hex(value),
                "name" => name = value.trim().to_owned(),
                _ => {}
            }
        }
    }
    flush(slot, vid, pid, &name);
    out
}

fn hex(value: &str) -> Option<u16> {
    let value = value.trim();
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    u16::from_str_radix(digits, 16).ok()
}

/// A pad's signature: Steam's pads by the controller behind them, when Steam says which;
/// every other pad, and a Steam pad Steam says nothing of, as `profile::signature`.
pub fn signature(vid: u16, pid: u16, name: &str, info: Option<&str>) -> String {
    let behind = slot_of(vid, pid, name)
        .and_then(|slot| parse_info(info?).remove(&slot))
        .filter(|behind| (behind.vid, behind.pid) != (VID, PID));
    match behind {
        // Still Steam's pad's numbering, so never the controller's own signature.
        Some(behind) => profile::signature(
            VID,
            PID,
            &format!("Steam pad of {:04x}:{:04x}", behind.vid, behind.pid),
        ),
        None => profile::signature(vid, pid, name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECK: &str = "[slot 0]\nname=#SettingsController_SteamController\nVID=0x28de\nPID=0x1205\nhandle=0x000000ff3430ee8e\ntype=steam\n";

    #[test]
    fn a_steam_pad_is_known_by_the_controller_in_its_slot() {
        assert_eq!(
            signature(VID, PID, "Microsoft X-Box 360 pad 0", Some(DECK)),
            "28de:11ff:Steam pad of 28de:1205"
        );
    }

    #[test]
    fn the_same_controller_in_another_slot_keeps_its_signature() {
        let moved = DECK.replace("[slot 0]", "[slot 1]");
        assert_eq!(
            signature(VID, PID, "Microsoft X-Box 360 pad 1", Some(&moved)),
            signature(VID, PID, "Microsoft X-Box 360 pad 0", Some(DECK)),
        );
    }

    #[test]
    fn a_steam_pad_steam_says_nothing_of_keeps_its_name() {
        for info in [None, Some(""), Some(DECK)] {
            assert_eq!(
                signature(VID, PID, "Microsoft X-Box 360 pad 3", info),
                "28de:11ff:Microsoft X-Box 360 pad 3"
            );
        }
    }

    #[test]
    fn a_pad_that_is_not_steams_is_never_renamed() {
        assert_eq!(
            signature(0x045e, 0x028e, "Microsoft X-Box 360 pad 0", Some(DECK)),
            "045e:028e:Microsoft X-Box 360 pad 0"
        );
    }

    #[test]
    fn several_slots_are_read_and_a_section_without_ids_is_left_out() {
        let text = "[slot 0]\nVID=0x28de\nPID=0x1205\nname=deck\n\n[slot 1]\nname=no ids\n[slot 2]\nVID=0x045e\nPID=0x0b13\n";
        let info = parse_info(text);
        assert_eq!(info.len(), 2);
        assert_eq!(info[&0].pid, 0x1205);
        assert_eq!(info[&0].name, "deck");
        assert_eq!(info[&2].vid, 0x045e);
    }

    #[test]
    fn a_slot_naming_steams_own_pad_is_not_a_controller() {
        let text = "[slot 0]\nVID=0x28de\nPID=0x11ff\n";
        assert_eq!(
            signature(VID, PID, "Microsoft X-Box 360 pad 0", Some(text)),
            "28de:11ff:Microsoft X-Box 360 pad 0"
        );
    }
}
