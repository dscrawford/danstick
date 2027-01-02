//! Reading and writing the profile store.

use std::path::{Path, PathBuf};

use danstick_core::profile::{self, Profile};
use danstick_core::steampad;
use log::warn;

use crate::pad::Pad;
use crate::runtime::{env_path, home};

pub const ENV_DIR: &str = "DANSTICK_PROFILE_DIR";

pub fn dir() -> PathBuf {
    env_path(ENV_DIR).unwrap_or_else(|| {
        env_path("XDG_DATA_HOME")
            .unwrap_or_else(|| home().join(".local").join("share"))
            .join("danstick")
            .join("devices")
    })
}

fn base(directory: Option<&Path>) -> PathBuf {
    directory.map(Path::to_path_buf).unwrap_or_else(dir)
}

/// Where Steam says which controller is in each of its virtual pads' slots.
pub const STEAM_PAD_INFO_ENV: &str = "DANSTICK_STEAM_PAD_INFO";

fn steam_pad_info() -> Option<String> {
    let path = env_path(STEAM_PAD_INFO_ENV)
        .or_else(|| env_path("SteamVirtualGamepadInfo"))
        .unwrap_or_else(|| {
            home()
                .join(".local/share/Steam/config")
                .join("virtualgamepadinfo.txt")
        });
    std::fs::read_to_string(path).ok()
}

pub fn signature_of(pad: &Pad) -> String {
    if steampad::slot_of(pad.vid, pad.pid, &pad.name).is_none() {
        return profile::signature(pad.vid, pad.pid, &pad.name);
    }
    steampad::signature(pad.vid, pad.pid, &pad.name, steam_pad_info().as_deref())
}

pub fn path_for(pad: &Pad, directory: Option<&Path>) -> PathBuf {
    base(directory).join(profile::filename(&signature_of(pad)))
}

/// A Steam pad's file from before it was known by its controller: by Steam's slot.
fn slot_path_for(pad: &Pad, directory: Option<&Path>) -> PathBuf {
    base(directory).join(profile::filename(&profile::signature(
        pad.vid, pad.pid, &pad.name,
    )))
}

/// Never fails: a damaged file costs the pad its settings, not its existence.
pub fn load(pad: &Pad, directory: Option<&Path>) -> Option<Profile> {
    load_as(pad, directory, &signature_of(pad))
}

fn load_as(pad: &Pad, directory: Option<&Path>, signature: &str) -> Option<Profile> {
    let path = base(directory).join(profile::filename(signature));
    let text = std::fs::read_to_string(&path)
        .or_else(|_| std::fs::read_to_string(slot_path_for(pad, directory)))
        .ok()?;
    let value = serde_json::from_str(&text).ok()?;
    let (profile, rejected) = Profile::from_value(&value);
    for axis in rejected {
        warn!(
            "axis {} of {} has a calibration no evdev value can carry ({}); \
             ignoring it, so the axis is forwarded uncorrected -- re-run \
             calibration to restore it",
            axis.code,
            path.display(),
            axis.why
        );
    }
    Some(profile)
}

pub fn save(profile: &Profile, directory: Option<&Path>) -> std::io::Result<PathBuf> {
    let base = base(directory);
    std::fs::create_dir_all(&base)?;
    let path = base.join(profile::filename(&profile.signature));
    let text = serde_json::to_string_pretty(&profile.to_value())?;
    std::fs::write(&path, text + "\n")?;
    Ok(path)
}

/// True if there was anything to forget; a Steam pad's slot file goes too, or load would find it.
pub fn forget(pad: &Pad, directory: Option<&Path>) -> bool {
    let own = std::fs::remove_file(path_for(pad, directory)).is_ok();
    let by_slot = steampad::slot_of(pad.vid, pad.pid, &pad.name).is_some()
        && std::fs::remove_file(slot_path_for(pad, directory)).is_ok();
    own || by_slot
}

pub fn is_known(pad: &Pad, directory: Option<&Path>) -> bool {
    load(pad, directory).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use danstick_core::calibration::AxisCalibration;

    fn pad(name: &str) -> Pad {
        Pad {
            path: PathBuf::from("/dev/input/event0"),
            name: name.to_owned(),
            phys: String::new(),
            uniq: String::new(),
            vid: 0x0079,
            pid: 0x1879,
            syspath: PathBuf::from("/sys"),
            visible: true,
            motion: None,
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("danstick-profile-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_pad_maps_to_the_filename_the_python_would_have_used() {
        let path = path_for(&pad("N64 Adapter"), Some(Path::new("/tmp/x")));
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("0079_1879_N64_Adapter.json")
        );
    }

    fn steam_pad(slot: u32) -> Pad {
        Pad {
            vid: steampad::VID,
            pid: steampad::PID,
            ..pad(&format!("Microsoft X-Box 360 pad {slot}"))
        }
    }

    const DECK_IN_SLOT_1: &str =
        "[slot 1]\nname=#SettingsController_SteamController\nVID=0x28de\nPID=0x1205\n";

    #[test]
    fn a_steam_pad_finds_its_slot_file_until_it_has_one_of_its_own() {
        let dir = scratch("steam-slot");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pad = steam_pad(1);
        let by_controller = steampad::signature(pad.vid, pad.pid, &pad.name, Some(DECK_IN_SLOT_1));
        assert_eq!(by_controller, "28de:11ff:Steam pad of 28de:1205");
        let old = Profile {
            signature: profile::signature(pad.vid, pad.pid, &pad.name),
            name: "by slot".to_owned(),
            ..Profile::default()
        };
        save(&old, Some(&dir)).expect("save");
        assert_eq!(
            load_as(&pad, Some(&dir), &by_controller).map(|p| p.name),
            Some("by slot".to_owned()),
            "the slot's file stands in while there is no other"
        );

        let new = Profile {
            signature: by_controller.clone(),
            name: "by controller".to_owned(),
            ..Profile::default()
        };
        save(&new, Some(&dir)).expect("save");
        assert_eq!(
            load_as(&pad, Some(&dir), &by_controller).map(|p| p.name),
            Some("by controller".to_owned())
        );
        assert!(dir.join("28de_11ff_Steam_pad_of_28de_1205.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unconfigured_pad_has_no_profile_rather_than_an_error() {
        let dir = scratch("absent");
        assert!(load(&pad("Nothing"), Some(&dir)).is_none());
        assert!(!is_known(&pad("Nothing"), Some(&dir)));
    }

    #[test]
    fn a_saved_profile_reads_back_as_itself() {
        let dir = scratch("roundtrip");
        let mut profile = Profile {
            signature: signature_of(&pad("N64 Adapter")),
            name: "N64 Adapter".to_owned(),
            icon: "n64".to_owned(),
            ..Profile::default()
        };
        profile
            .axes
            .insert(0, AxisCalibration::new(174, 0, 255).with_reach(20, 250));
        save(&profile, Some(&dir)).expect("save");

        let back = load(&pad("N64 Adapter"), Some(&dir)).expect("a stored profile");
        assert_eq!(back, profile);
        assert!(is_known(&pad("N64 Adapter"), Some(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_costs_the_settings_and_not_the_controller() {
        let dir = scratch("damaged");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = path_for(&pad("N64 Adapter"), Some(&dir));
        std::fs::write(&path, "{ this is not json").expect("write");
        assert!(load(&pad("N64 Adapter"), Some(&dir)).is_none());

        std::fs::write(&path, "[1, 2, 3]").expect("write");
        let profile = load(&pad("N64 Adapter"), Some(&dir)).expect("an empty profile");
        assert!(!profile.has_bindings());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forgetting_a_pad_that_was_never_stored_is_not_an_error() {
        let dir = scratch("forget");
        assert!(!forget(&pad("Nothing"), Some(&dir)));
    }

    #[test]
    fn two_identical_controllers_share_one_profile() {
        let one = pad("MAYFLASH GameCube Adapter");
        let two = pad("MAYFLASH GameCube Adapter");
        assert_eq!(
            path_for(&one, Some(Path::new("/x"))),
            path_for(&two, Some(Path::new("/x")))
        );
    }

    #[test]
    fn the_override_wins_over_the_xdg_path() {
        let previous = std::env::var(ENV_DIR).ok();
        std::env::set_var(ENV_DIR, "/tmp/danstick-override");
        assert_eq!(dir(), PathBuf::from("/tmp/danstick-override"));
        match previous {
            Some(value) => std::env::set_var(ENV_DIR, value),
            None => std::env::remove_var(ENV_DIR),
        }
    }
}
