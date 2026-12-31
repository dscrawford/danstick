//! Noticing controllers arriving and leaving, cheaply.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

const INPUT: &str = "/dev/input";

pub fn event_nodes() -> BTreeSet<String> {
    event_nodes_in(Path::new(INPUT))
}

fn event_nodes_in(dir: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return BTreeSet::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| name.starts_with("event"))
        .collect()
}

/// [`event_nodes`] every tick: the set it was handed back when nothing came or went.
pub fn event_nodes_since(last: &Arc<BTreeSet<String>>) -> Arc<BTreeSet<String>> {
    event_nodes_in_since(Path::new(INPUT), last)
}

fn event_nodes_in_since(dir: &Path, last: &Arc<BTreeSet<String>>) -> Arc<BTreeSet<String>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Arc::new(BTreeSet::new());
    };
    let mut known = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| name.starts_with("event")) else {
            continue;
        };
        if !last.contains(name) {
            return Arc::new(event_nodes_in(dir));
        }
        known += 1;
    }
    if known == last.len() {
        Arc::clone(last)
    } else {
        Arc::new(event_nodes_in(dir))
    }
}

/// How long a rescan keeps following up after the input nodes change.
pub const SETTLE_SECONDS: f64 = 1.0;

/// Gates when a full device discovery is worth running.
#[derive(Debug, Default, Clone)]
pub struct ScanGate<K> {
    seen: Option<K>,
    settle_until: f64,
    last: f64,
}

impl<K: PartialEq> ScanGate<K> {
    /// Whether to discover now, given what discovery depends on and the clock.
    pub fn due(&mut self, key: K, clock: f64) -> bool {
        if self.seen.as_ref() != Some(&key) {
            self.seen = Some(key);
            self.settle_until = clock + SETTLE_SECONDS;
            self.last = clock;
            return true;
        }
        self.due_unchanged(clock)
    }

    /// What discovery was last gated on, so a caller can compare without building it again.
    pub fn seen(&self) -> Option<&K> {
        self.seen.as_ref()
    }

    /// [`due`] for a key the caller found equal to [`seen`].
    pub fn due_unchanged(&mut self, clock: f64) -> bool {
        if clock < self.settle_until && clock - self.last >= ATTACH_SCAN_SECONDS {
            self.last = clock;
            return true;
        }
        false
    }

    /// Forget what was seen, so the next call discovers.
    pub fn reset(&mut self) {
        self.seen = None;
    }
}

pub const ATTACH_ATTEMPTS: u32 = 20;
pub const ATTACH_SCAN_SECONDS: f64 = 0.25;

#[derive(Debug, Default, Clone)]
pub struct Attached {
    pub live: BTreeMap<String, u32>,
    pub attempts: BTreeMap<String, u32>,
    pub unbindable: BTreeSet<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    pub departed: Vec<String>,
    pub arrived: Vec<String>,
}

impl Attached {
    pub fn diff(&mut self, present: &BTreeSet<String>) -> Changes {
        let departed: Vec<String> = self
            .live
            .keys()
            .filter(|signature| !present.contains(*signature))
            .cloned()
            .collect();
        self.attempts
            .retain(|signature, _| present.contains(signature));
        self.unbindable
            .retain(|signature| present.contains(signature));
        let arrived: Vec<String> = present
            .iter()
            .filter(|signature| !self.live.contains_key(*signature))
            .filter(|signature| !self.unbindable.contains(*signature))
            .cloned()
            .collect();
        Changes { departed, arrived }
    }

    pub fn failed(&mut self, signature: &str) -> bool {
        let attempts = self.attempts.entry(signature.to_owned()).or_insert(0);
        *attempts += 1;
        if *attempts >= ATTACH_ATTEMPTS {
            self.unbindable.insert(signature.to_owned());
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nothing_changing_is_never_rediscovered() {
        let mut gate = ScanGate::default();
        assert!(gate.due(1, 0.0), "the first look discovers");
        let rescans = (1..=500)
            .filter(|tick| gate.due(1, SETTLE_SECONDS + *tick as f64 * 0.02))
            .count();
        assert_eq!(rescans, 0, "ten quiet seconds rediscovered {rescans} times");
    }

    #[test]
    fn a_change_rediscovers_at_once_and_follows_up_while_it_settles() {
        let mut gate = ScanGate::default();
        gate.due(1, 0.0);
        let at = 100.0;
        assert!(
            gate.due(2, at),
            "a new node is looked at on the tick it appears"
        );
        let follow_ups: Vec<f64> = (1..200)
            .map(|tick| at + tick as f64 * 0.02)
            .filter(|clock| gate.due(2, *clock))
            .collect();
        assert!(
            !follow_ups.is_empty(),
            "a node udev has not finished with is never looked at again"
        );
        assert!(
            follow_ups.iter().all(|clock| *clock <= at + SETTLE_SECONDS),
            "kept rediscovering after it settled: {follow_ups:?}"
        );
        assert!(
            follow_ups
                .windows(2)
                .all(|w| w[1] - w[0] >= ATTACH_SCAN_SECONDS - 1e-9),
            "followed up faster than the attach scan does: {follow_ups:?}"
        );
    }

    #[test]
    fn a_reset_discovers_on_the_next_look() {
        let mut gate = ScanGate::default();
        gate.due(1, 0.0);
        assert!(!gate.due(1, 5.0));
        gate.reset();
        assert!(gate.due(1, 5.02), "seating reopened and looked at nothing");
    }

    use super::*;

    #[test]
    fn a_listing_nothing_changed_in_is_the_same_set_handed_back() {
        let dir = std::env::temp_dir().join(format!("danstick-listing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        for name in ["event0", "event7", "js0", "mice"] {
            std::fs::write(dir.join(name), "").expect("a node");
        }
        let first = event_nodes_in_since(&dir, &Arc::new(BTreeSet::new()));
        assert_eq!(*first, set(&["event0", "event7"]));
        let again = event_nodes_in_since(&dir, &first);
        assert!(
            Arc::ptr_eq(&first, &again),
            "an unchanged listing was rebuilt"
        );
        std::fs::write(dir.join("event9"), "").expect("a node");
        let grown = event_nodes_in_since(&dir, &again);
        assert_eq!(*grown, set(&["event0", "event7", "event9"]));
        std::fs::remove_file(dir.join("event0")).expect("unplugged");
        std::fs::remove_file(dir.join("event9")).expect("unplugged");
        assert_eq!(*event_nodes_in_since(&dir, &grown), set(&["event7"]));
        // One went and one came: the count is the same and the set is not.
        std::fs::remove_file(dir.join("event7")).expect("unplugged");
        std::fs::write(dir.join("event8"), "").expect("a node");
        let swapped = event_nodes_in_since(&dir, &Arc::new(set(&["event7"])));
        assert_eq!(*swapped, set(&["event8"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_key_found_unchanged_is_gated_as_the_same_key_handed_in() {
        let (mut by_key, mut by_look) = (ScanGate::default(), ScanGate::default());
        by_key.due(1, 0.0);
        by_look.due(1, 0.0);
        for tick in 1..200 {
            let clock = tick as f64 * 0.02;
            assert_eq!(by_look.seen(), Some(&1));
            assert_eq!(
                by_key.due(1, clock),
                by_look.due_unchanged(clock),
                "{clock}"
            );
        }
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn arrivals_and_departures_are_the_difference_from_what_is_live() {
        let mut attached = Attached::default();
        attached.live.insert("a".into(), 1);
        attached.live.insert("b".into(), 2);
        let changes = attached.diff(&set(&["b", "c"]));
        assert_eq!(changes.departed, vec!["a"]);
        assert_eq!(changes.arrived, vec!["c"]);
    }

    #[test]
    fn a_controller_given_up_on_is_not_offered_again_until_replugged() {
        let mut attached = Attached::default();
        for _ in 0..ATTACH_ATTEMPTS - 1 {
            assert!(!attached.failed("x"));
        }
        assert!(attached.failed("x"), "the last attempt gives up");
        assert_eq!(attached.diff(&set(&["x"])).arrived, Vec::<String>::new());
        attached.diff(&set(&[]));
        assert!(attached.attempts.is_empty());
        assert!(attached.unbindable.is_empty());
        assert_eq!(attached.diff(&set(&["x"])).arrived, vec!["x"]);
    }
}
