//! The desk's keyboards, read for a held space bar and never grabbed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use evdev::raw_stream::RawDevice;
use log::{debug, info, warn};

/// More keyboards than a desk has: past this, something is manufacturing them,
/// and an fd each would surface as the daemon failing somewhere unrelated.
const MAX_KEYBOARDS: usize = 32;

/// Whether a node has the seating key, from sysfs before opening it (which wakes a USB device).
fn has_seat_key(path: &Path) -> bool {
    let from_sysfs = path.file_name().and_then(|name| {
        let raw = std::fs::read_to_string(
            Path::new("/sys/class/input")
                .join(name)
                .join("device/capabilities/key"),
        )
        .ok()?;
        danstick_core::capability::Mask::parse(&raw)
    });
    match from_sysfs {
        Some(keys) => keys.bit(danstick_core::keyboard::SEAT_KEY.into()),
        None => evdev::Device::open(path).is_ok_and(|device| {
            device.supported_keys().is_some_and(|keys| {
                keys.contains(evdev::KeyCode::new(danstick_core::keyboard::SEAT_KEY))
            })
        }),
    }
}

/// Every keyboard with a space bar except the ones `excluded` already owns.
fn wanted(nodes: &[PathBuf], excluded: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    let all: BTreeSet<PathBuf> = nodes
        .iter()
        // A pad's own lizard-mode keyboards, or a trackpad click bound to space would seat this.
        .filter(|path| !excluded.contains(*path))
        .cloned()
        .collect();
    if all.len() > MAX_KEYBOARDS {
        warn!(
            "{} keyboards on the machine; reading the first {MAX_KEYBOARDS}",
            all.len()
        );
        return all.into_iter().take(MAX_KEYBOARDS).collect();
    }
    all
}

/// A keyboard's identity for a hold, stable while its node is.
fn device_id(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

/// Keyboards held open for reading.
#[derive(Debug, Default)]
pub struct Keyboards {
    // Raw, not evdev::Device: its SYN_DROPPED recovery would replay a held key as a fresh press.
    open: BTreeMap<PathBuf, RawDevice>,
    buffer: Vec<evdev::InputEvent>,
    /// Whether each node seen so far has a space bar, so a hotplug opens the
    /// one new node rather than all thirteen key-ish ones again.
    probed: BTreeMap<PathBuf, bool>,
}

impl Keyboards {
    pub fn paths(&self) -> Vec<&Path> {
        self.open.keys().map(PathBuf::as_path).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// The node read under `id`, as `drain` names it.
    pub fn path_of(&self, id: u64) -> Option<&Path> {
        self.open
            .keys()
            .find(|path| device_id(path) == id)
            .map(PathBuf::as_path)
    }

    /// Whether the keyboard `drain` names `id` is still read.
    pub fn reads(&self, id: u64) -> bool {
        self.path_of(id).is_some()
    }

    /// Find every keyboard with a space bar and read all of them but the ones
    /// `excluded` already owns.
    pub fn refresh(&mut self, excluded: &BTreeSet<PathBuf>) {
        let Ok(devices) = crate::inventory::events() else {
            return;
        };
        let only = std::env::var(crate::pad::ENV_ONLY).unwrap_or_default();
        let mut present: BTreeSet<PathBuf> = BTreeSet::new();
        let mut found: Vec<PathBuf> = Vec::new();
        for device in devices {
            let Some(path) = device.devnode().map(Path::to_path_buf) else {
                continue;
            };
            if !path.to_string_lossy().starts_with("/dev/input/event") {
                continue;
            }
            // ID_INPUT_KEYBOARD is narrower but wrong: a Bluetooth keyboard here has only KEY.
            // With no udev database (a container) there is no ID_INPUT at all; the sysfs probe decides.
            let keyish = match device.property_value("ID_INPUT_KEY") {
                Some(value) => value.to_string_lossy() == "1",
                None => device.property_value("ID_INPUT").is_none(),
            };
            if !keyish {
                continue;
            }
            if !only.is_empty() {
                let parent = device.parent();
                let owner = parent.as_ref().unwrap_or(&device);
                let name = crate::pad::attribute(owner, "name").unwrap_or_default();
                if !name.contains(&only) {
                    continue;
                }
            }
            present.insert(path.clone());
            let has_space = match self.probed.get(&path) {
                Some(known) => *known,
                None => {
                    let answer = has_seat_key(&path);
                    self.probed.insert(path.clone(), answer);
                    answer
                }
            };
            if has_space {
                found.push(path);
            }
        }
        self.probed.retain(|path, _| present.contains(path));
        self.sync(&wanted(&found, excluded));
    }

    /// Read exactly `wanted`: open what is new, drop what is not wanted.
    pub fn sync(&mut self, wanted: &BTreeSet<PathBuf>) {
        let stale: Vec<PathBuf> = self
            .open
            .keys()
            .filter(|path| !wanted.contains(*path))
            .cloned()
            .collect();
        for path in stale {
            self.open.remove(&path);
            debug!("stopped reading {}", path.display());
        }
        for path in wanted {
            if self.open.contains_key(path) {
                continue;
            }
            // Non-blocking at open, or the whole tick stalls here on a keystroke.
            let opened = rustix::fs::open(
                path,
                rustix::fs::OFlags::RDONLY
                    | rustix::fs::OFlags::NONBLOCK
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            );
            let fd = match opened {
                Ok(fd) => fd,
                Err(error) => {
                    debug!("could not open {} to read it: {error}", path.display());
                    continue;
                }
            };
            match RawDevice::from_fd(fd) {
                Ok(device) => {
                    info!(
                        "reading {} ({}) for a held space bar; not grabbed",
                        path.display(),
                        device.name().unwrap_or("?")
                    );
                    self.open.insert(path.clone(), device);
                }
                Err(error) => debug!("could not read {}: {error}", path.display()),
            }
        }
    }

    /// Offer every pending event to `feed`, told which keyboard it came from
    /// and how long ago; a keyboard that has gone is dropped.
    pub fn drain(&mut self, mut feed: impl FnMut(u64, u16, u16, i32, f64)) {
        let mut gone: Vec<PathBuf> = Vec::new();
        for (path, device) in self.open.iter_mut() {
            match device.fetch_events() {
                Ok(events) => {
                    self.buffer.clear();
                    self.buffer.extend(events);
                    for event in &self.buffer {
                        feed(
                            device_id(path),
                            event.event_type().0,
                            event.code(),
                            event.value(),
                            crate::clone::event_age(event),
                        );
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => {
                    debug!("{} stopped reading: {error}", path.display());
                    gone.push(path.clone());
                }
            }
        }
        for path in gone {
            self.open.remove(&path);
        }
    }

    pub fn close_all(&mut self) {
        self.sync(&BTreeSet::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn a_pads_own_keyboards_are_left_to_the_pad() {
        let nodes = [node("/dev/input/event1"), node("/dev/input/event3")];
        let held: BTreeSet<PathBuf> = [node("/dev/input/event3")].into_iter().collect();
        assert_eq!(
            wanted(&nodes, &held),
            [node("/dev/input/event1")].into_iter().collect(),
            "a node the pad already holds is not ours to read"
        );
    }

    #[test]
    fn nothing_is_wanted_when_there_are_no_keyboards() {
        assert!(wanted(&[], &BTreeSet::new()).is_empty());
    }
}
