//! The machine's input event nodes, each looked up in udev once rather than at every rescan.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

type Known = BTreeMap<PathBuf, (Option<SystemTime>, udev::Device)>;

thread_local! {
    /// Keyed by the node's sysfs target, which names a fresh `inputN` when a number is reused.
    static KNOWN: RefCell<Known> = const { RefCell::new(BTreeMap::new()) };
}

const CLASS: &str = "/sys/class/input";

/// When udev last wrote this node's properties: a `change` (`danstick hide`) rewrites them.
fn written(event: &str) -> Option<SystemTime> {
    let dev = std::fs::read_to_string(Path::new(CLASS).join(event).join("dev")).ok()?;
    std::fs::metadata(format!("/run/udev/data/c{}", dev.trim()))
        .and_then(|meta| meta.modified())
        .ok()
}

/// Every `eventN` in the input class, in syspath order as libudev's enumeration gives.
pub fn events() -> std::io::Result<Vec<udev::Device>> {
    let mut present: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
    let entries = match std::fs::read_dir(CLASS) {
        Ok(entries) => entries,
        // No input class at all (a build sandbox) is a machine with no nodes, as udev said.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("event") {
            continue;
        }
        if let Ok(target) = std::fs::canonicalize(entry.path()) {
            present.push((target, written(&name)));
        }
    }
    let udevd = Path::new("/run/udev/control").exists();
    KNOWN.with(|known| {
        let mut known = known.borrow_mut();
        known.retain(|target, (stamp, _)| present.contains(&(target.clone(), *stamp)));
        let mut out: Vec<udev::Device> = Vec::new();
        for (target, stamp) in present {
            if let Some((_, device)) = known.get(&target) {
                out.push(device.clone());
                continue;
            }
            let Ok(device) = udev::Device::from_syspath(&target) else {
                continue;
            };
            // Until udev has written its properties they read as absent: ask again next time.
            if device.is_initialized() || !udevd {
                known.insert(target, (stamp, device.clone()));
            }
            out.push(device);
        }
        out.sort_by(|left, right| left.syspath().cmp(right.syspath()));
        Ok(out)
    })
}
