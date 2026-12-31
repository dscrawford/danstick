//! The machine's input event nodes, each looked up in udev once rather than at every rescan.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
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

/// Where a class entry points: sysfs links straight to the device, so one readlink says it.
fn target_of(entry: &Path) -> std::io::Result<PathBuf> {
    let Ok(link) = std::fs::read_link(entry) else {
        return std::fs::canonicalize(entry);
    };
    let mut target = entry.parent().unwrap_or(Path::new("/")).to_path_buf();
    for part in link.components() {
        match part {
            Component::ParentDir => {
                target.pop();
            }
            Component::Normal(name) => target.push(name),
            // An absolute or odd link is not sysfs's own: let the kernel resolve it.
            _ => return std::fs::canonicalize(entry),
        }
    }
    Ok(target)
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
        if let Ok(target) = target_of(&entry.path()) {
            present.push((target, written(&name)));
        }
    }
    let udevd = Path::new("/run/udev/control").exists();
    KNOWN.with(|known| {
        let mut known = known.borrow_mut();
        let stamps: BTreeMap<&Path, Option<SystemTime>> = present
            .iter()
            .map(|(target, stamp)| (target.as_path(), *stamp))
            .collect();
        known.retain(|target, (stamp, _)| stamps.get(target.as_path()) == Some(stamp));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_link_is_followed_to_the_device_it_names() {
        let root = std::env::temp_dir().join(format!("danstick-inventory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let root = std::fs::canonicalize({
            std::fs::create_dir_all(&root).expect("a root");
            &root
        })
        .expect("the root");
        let device = root.join("devices/virtual/input/input7/event7");
        std::fs::create_dir_all(&device).expect("a device");
        std::fs::create_dir_all(root.join("class/input")).expect("a class");
        let link = root.join("class/input/event7");
        std::os::unix::fs::symlink("../../devices/virtual/input/input7/event7", &link)
            .expect("a link");
        assert_eq!(target_of(&link).expect("a target"), device);
        assert_eq!(
            target_of(&link).ok(),
            std::fs::canonicalize(&link).ok(),
            "one readlink and the kernel's own walk disagree"
        );
        // A class entry that is the directory itself, or an absolute link, is left to the kernel.
        assert_eq!(target_of(&device).expect("itself"), device);
        let absolute = root.join("class/input/event8");
        std::os::unix::fs::symlink(&device, &absolute).expect("a link");
        assert_eq!(target_of(&absolute).expect("a target"), device);
        assert!(target_of(&root.join("class/input/event9")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
