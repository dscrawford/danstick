//! Taking a seat without a session.

use std::path::PathBuf;

use danstick_core::assign::{is_press, press_at, Assigner, Gate, Tick};
use danstick_core::echo::{Echoes, Origin, Verdict};
use danstick_input::clone::{self, Source};
use danstick_input::pad::{self, Pad};
use log::{debug, warn};

#[derive(Debug, Default)]
pub struct Seating {
    seats: u32,
    open: bool,
    pads: Vec<Pad>,
    sources: Vec<Source>,
    /// When each source began being watched; no press is dated before it.
    watched: Vec<f64>,
    /// The pads last asked for, opened or not.
    wanted: Vec<PathBuf>,
    /// Wanted pads that would not open: when they first and last failed.
    unopened: Vec<(PathBuf, f64, f64)>,
    assigner: Assigner,
    buffer: Vec<evdev::InputEvent>,
    /// Every press that could be a Steam pad's, or one a Steam pad repeats.
    echoes: Echoes,
    /// Name prefixes of pads seated as they appear, with no hold (#16).
    arrive: Vec<String>,
    /// The client that set `arrive`; its going clears it.
    arrive_by: Option<i32>,
    /// Arriving pads refused a seat (every seat taken), not offered one again until they go.
    turned_away: Vec<PathBuf>,
    /// Seated pads that have pressed something since they took their seat.
    heard: Vec<PathBuf>,
    /// Turned-away arriving pads that pressed since the last tick.
    knocking: Vec<PathBuf>,
    /// Watched pads asked for by name (`seat_pad`), seated on the next tick.
    summoned: Vec<PathBuf>,
}

/// How long a pad that would not open waits to be tried again. udev grants
/// access to a new node a moment after the kernel makes it, so a first open
/// can be refused for a pad that is readable soon after.
pub const REOPEN_AFTER: f64 = 0.5;
/// How long such a pad is tried for; one never readable is left alone after.
pub const REOPEN_FOR: f64 = 5.0;

/// What makes a watched pad the same pad across a rebuild.
type Identity = (PathBuf, u16, u16, String, String, String);

/// A pad's identity, stable across node number reuse.
fn identity(pad: &Pad) -> Identity {
    (
        pad.path.clone(),
        pad.vid,
        pad.pid,
        pad.name.clone(),
        pad.phys.clone(),
        pad.uniq.clone(),
    )
}

#[derive(Debug, Default)]
pub struct Claimed {
    pub pads: Vec<usize>,
    /// Pads filling and how far, earliest press first.
    pub progress: Vec<(usize, f64)>,
    /// Pads that stopped filling without claiming.
    pub released: Vec<usize>,
    /// Each claiming pad Steam surely repeats, and the Steam pad repeating it.
    pub twins: Vec<(PathBuf, Pad)>,
    /// Turned-away arriving pads somebody is pressing, for a silent one's seat.
    pub knocking: Vec<Pad>,
}

impl Seating {
    /// A seating not yet open, whose holds run for `hold_seconds`.
    pub fn with_hold(hold_seconds: f64) -> Seating {
        let mut seating = Seating::default();
        seating.assigner.set_hold_seconds(hold_seconds);
        seating
    }

    /// How long a hold has to run here to claim a seat.
    pub fn hold_seconds(&self) -> f64 {
        self.assigner.hold_seconds()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn seats(&self) -> u32 {
        self.seats
    }

    /// Opens for `seats` players; `hold` or `arrive` omitted leaves it unchanged.
    pub fn open(
        &mut self,
        seats: u32,
        hold: Option<f64>,
        arrive: Option<Vec<String>>,
        by: Option<i32>,
    ) {
        self.open = true;
        self.seats = seats.max(1);
        if let Some(seconds) = hold {
            self.assigner.set_hold_seconds(seconds);
        }
        if let Some(prefixes) = arrive {
            self.arrive_by = by.filter(|_| !prefixes.is_empty());
            self.arrive = prefixes;
        }
    }

    /// The client that asked for arrivals has gone: they end with its session.
    pub fn client_gone(&mut self, fd: i32) {
        if self.arrive_by == Some(fd) {
            self.arrive.clear();
            self.arrive_by = None;
        }
    }

    /// Whether `pad` is one seated on arrival: its controls are already somebody else's mapping.
    ///
    /// Only a device made in software (uinput, as Sunshine's and Wolf's pads are):
    /// a Bluetooth or USB pad that happens to be called "Sunshine x" still holds.
    pub fn arrives(&self, pad: &Pad) -> bool {
        pad.syspath.to_string_lossy().contains("/devices/virtual/")
            && self
                .arrive
                .iter()
                .any(|prefix| pad.name.starts_with(prefix.as_str()))
    }

    /// An arriving pad unseated on purpose: not seated again until it goes and comes back.
    pub fn turn_away(&mut self, pad: &Pad) {
        if self.arrives(pad) && !self.turned_away.contains(&pad.path) {
            self.turned_away.push(pad.path.clone());
        }
    }

    /// A seated pad pressed something.
    pub fn heard(&mut self, path: &std::path::Path) {
        if !self.heard.iter().any(|heard| heard == path) {
            self.heard.push(path.to_owned());
        }
    }

    /// A pad took a seat: nothing it pressed before counts.
    pub fn seated(&mut self, path: &std::path::Path) {
        self.heard.retain(|heard| heard != path);
    }

    /// A seated arriving pad that has never pressed: a client's pad nobody holds.
    pub fn silent(&self, pad: &Pad) -> bool {
        self.arrives(pad) && !self.heard.contains(&pad.path)
    }

    /// Seat the watched pad at `node` on the next tick; false when no unseated pad is there.
    pub fn summon(&mut self, node: &str) -> bool {
        let Some(pad) = self.pads.iter().find(|pad| pad.event() == node) else {
            return false;
        };
        self.turned_away.retain(|away| *away != pad.path);
        if !self.summoned.contains(&pad.path) {
            self.summoned.push(pad.path.clone());
        }
        true
    }

    /// A turned-away arriving pad, seated again on the next tick.
    pub fn readmit(&mut self, path: &std::path::Path) {
        self.turned_away.retain(|away| away != path);
    }

    /// Watched pads that take a seat now, in the order their nodes were made.
    fn arrivals(&self, claimed: &[usize]) -> Vec<usize> {
        let mut found: Vec<usize> = (0..self.pads.len())
            .filter(|index| !claimed.contains(index))
            .filter(|&index| {
                let pad = &self.pads[index];
                self.arrives(pad) && !self.turned_away.contains(&pad.path)
            })
            .collect();
        found.sort_by_key(|&index| node_number(&self.pads[index]));
        found
    }

    pub fn close(&mut self) {
        self.open = false;
        self.pads.clear();
        self.sources.clear();
        self.watched.clear();
        self.wanted.clear();
        self.unopened.clear();
        self.assigner.reset();
        self.echoes.clear();
        self.turned_away.clear();
        self.knocking.clear();
        self.summoned.clear();
    }

    pub fn pads(&self) -> &[Pad] {
        &self.pads
    }

    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    pub fn wanted(&self, present: &[Pad], seated: &[PathBuf]) -> Vec<Pad> {
        present
            .iter()
            .filter(|pad| !seated.contains(&pad.path))
            .cloned()
            .collect()
    }

    /// Whether a pad that would not open is due another try.
    pub fn reopen_due(&self, now: f64) -> bool {
        self.unopened
            .iter()
            .any(|(_, first, last)| now - last >= REOPEN_AFTER && now - first < REOPEN_FOR)
    }

    /// Whether [`refresh`] would change the watched set, or retry a pad.
    pub fn would_change(&self, wanted: &[Pad], now: f64) -> bool {
        self.reopen_due(now)
            || self.wanted.len() != wanted.len()
            || self
                .wanted
                .iter()
                .zip(wanted)
                .any(|(current, next)| *current != next.path)
    }

    pub fn refresh(&mut self, wanted: Vec<Pad>, now: f64) -> bool {
        if !self.would_change(&wanted, now) {
            return false;
        }
        self.wanted = wanted.iter().map(|pad| pad.path.clone()).collect();
        let wanted_paths = &self.wanted;
        self.turned_away.retain(|path| wanted_paths.contains(path));
        let tried_before = std::mem::take(&mut self.unopened);
        // Pads as watched before the rebuild, so holds can follow to their new index.
        let before: Vec<Identity> = self.pads.iter().map(identity).collect();
        // A pad that stays watched keeps its source, so queued input is not lost.
        let mut kept: Vec<Option<(Source, f64)>> = std::mem::take(&mut self.sources)
            .into_iter()
            .zip(std::mem::take(&mut self.watched))
            .map(Some)
            .collect();
        self.pads.clear();
        for pad in wanted {
            let reused = before
                .iter()
                .position(|was| *was == identity(&pad))
                .and_then(|at| kept[at].take());
            let (source, since) = match reused {
                Some(kept) => kept,
                None => match clone::open_source(&pad, false) {
                    Ok(source) => {
                        // Ask SDL about it now, off the loop, so the answer is ready by claim time.
                        if let Some(guid) = source.physical_guid() {
                            danstick_input::sdlprobe::shared().prefetch(&guid);
                        }
                        (source, now)
                    }
                    Err(error) => {
                        let first = tried_before
                            .iter()
                            .find(|(path, ..)| *path == pad.path)
                            .map(|(_, first, _)| *first);
                        match first {
                            Some(_) => {
                                debug!("seating: {} still cannot be watched ({error})", pad.name)
                            }
                            None => warn!(
                                "seating: {} cannot be watched ({error}); trying again",
                                pad.name
                            ),
                        }
                        self.unopened
                            .push((pad.path.clone(), first.unwrap_or(now), now));
                        continue;
                    }
                },
            };
            self.pads.push(pad);
            self.sources.push(source);
            self.watched.push(since);
        }
        // Whatever is left in `kept` has stopped being watched and closes here.
        let after: Vec<Identity> = self.pads.iter().map(identity).collect();
        let moved = danstick_core::assign::moved_indices(&before, &after);
        self.assigner.remap(|pad| moved.get(pad).copied().flatten());
        self.echoes.remap(|pad| moved.get(pad).copied().flatten());
        true
    }

    /// A button a seated player's pad pressed at `at`, or danstick wrote to its clone.
    pub fn note(&mut self, origin: Origin, at: f64) {
        if self.open {
            self.echoes.press(origin, at);
        }
    }

    /// Reads one watched pad; false once its device is gone, which no further read will change.
    pub fn read(&mut self, index: usize, now: f64) -> bool {
        let Some(source) = self.sources.get_mut(index) else {
            return true;
        };
        self.buffer.clear();
        if let Err(error) = source.fetch_events(&mut self.buffer) {
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return true;
            }
            warn!("seating: reading pad {index}: {error}");
            return error.raw_os_error() != Some(rustix::io::Errno::NODEV.raw_os_error());
        }
        let steam = self.pads.get(index).is_some_and(pad::is_steam_virtual);
        let knocks = self
            .pads
            .get(index)
            .filter(|pad| self.arrives(pad) && self.turned_away.contains(&pad.path))
            .map(|pad| pad.path.clone());
        let watched = self.watched.get(index).copied().unwrap_or(now);
        for event in &self.buffer {
            // When it happened, not when this got read: a claim can hold the loop a while.
            let at = press_at(now, clone::event_age(event), watched);
            let (kind, code, value) = (event.event_type().0, event.code(), event.value());
            if is_press(kind, code, value) {
                self.echoes.press(Origin::Watched { pad: index, steam }, at);
                if let Some(path) = knocks.as_ref().filter(|path| !self.knocking.contains(path)) {
                    self.knocking.push(path.clone());
                }
            }
            self.assigner.feed(index, kind, code, value, at);
        }
        true
    }

    pub fn tick(&mut self, now: f64) -> Claimed {
        let holds = self.assigner.holds();
        let verdicts = self.echoes.judge(&holds, now);
        let pads = &self.pads;
        let verdict_of = |index: usize, since: f64| {
            holds
                .iter()
                .position(|hold| *hold == (index, since))
                .map(|at| verdicts[at])
        };
        let Tick {
            progress,
            claimed,
            released,
        } = self
            .assigner
            .tick_gated(now, |index, since| match verdict_of(index, since) {
                Some(verdict) if !verdict.may_claim() => {
                    if let Some(pad) = pads.get(index) {
                        debug!("seating: {} ({}) is {verdict:?}", pad.name, pad.event());
                    }
                    Gate::Drop
                }
                _ => Gate::Go,
            });
        let mut twins = Vec::new();
        // Only while it claims: once seated, telling its press from its clone's is no longer clear.
        for (&(index, _), verdict) in holds.iter().zip(&verdicts) {
            if let Verdict::Mirrored { steam, sure: true } = *verdict {
                if claimed.iter().any(|claim| claim.pad == index) {
                    if let (Some(pad), Some(steam)) = (pads.get(index), pads.get(steam)) {
                        twins.push((pad.path.clone(), steam.clone()));
                    }
                }
            }
        }
        let mut pads: Vec<usize> = claimed.into_iter().map(|claim| claim.pad).collect();
        pads.extend(self.arrivals(&pads));
        for path in std::mem::take(&mut self.summoned) {
            match self.pads.iter().position(|pad| pad.path == path) {
                Some(index) if !pads.contains(&index) => pads.push(index),
                _ => {}
            }
        }
        let knocking = std::mem::take(&mut self.knocking)
            .into_iter()
            .filter_map(|path| self.pads.iter().find(|pad| pad.path == path).cloned())
            .collect();
        Claimed {
            pads,
            progress,
            released,
            twins,
            knocking,
        }
    }

    /// Drop one pad's hold by path, since a refresh this tick may have renumbered.
    pub fn forget(&mut self, path: &std::path::Path) {
        if self
            .pads
            .iter()
            .any(|pad| pad.path == path && self.arrives(pad))
        {
            self.turned_away.push(path.to_owned());
        }
        match self.pads.iter().position(|pad| pad.path == path) {
            Some(index) => self.assigner.forget(index),
            // Not reachable today; silent it would be a pad stuck holding a refused seat.
            None => warn!("seating: no pad at {} to forget", path.display()),
        }
    }

    pub fn reset(&mut self) {
        self.assigner.reset();
    }
}

/// `eventN`'s N, so pads made one after another keep that order.
fn node_number(pad: &Pad) -> u32 {
    pad.event()
        .strip_prefix("event")
        .and_then(|n| n.parse().ok())
        .unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(event: &str) -> Pad {
        Pad {
            path: PathBuf::from(format!("/dev/input/{event}")),
            name: "Pad".to_owned(),
            phys: String::new(),
            uniq: String::new(),
            vid: 1,
            pid: 2,
            syspath: PathBuf::from("/sys"),
            visible: true,
            motion: None,
        }
    }

    #[test]
    fn a_pad_that_holds_a_seat_is_not_watched() {
        let seating = Seating::default();
        let present = [pad("event1"), pad("event2")];
        let seated = [PathBuf::from("/dev/input/event1")];
        let wanted = seating.wanted(&present, &seated);
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted[0].path, PathBuf::from("/dev/input/event2"));
    }

    #[test]
    fn nothing_is_watched_when_every_pad_is_seated() {
        let seating = Seating::default();
        let present = [pad("event1")];
        let seated = [PathBuf::from("/dev/input/event1")];
        assert!(seating.wanted(&present, &seated).is_empty());
    }

    #[test]
    fn opening_without_a_length_leaves_the_one_already_set() {
        let mut seating = Seating::with_hold(1.5);
        assert_eq!(seating.hold_seconds(), 1.5);
        seating.open(4, None, None, None);
        assert_eq!(
            seating.hold_seconds(),
            1.5,
            "a caller who did not ask reset it"
        );
        seating.open(4, Some(0.5), None, None);
        assert_eq!(seating.hold_seconds(), 0.5);
        // Closing frees the pads; the length is a setting, not a claim.
        seating.close();
        assert_eq!(seating.hold_seconds(), 0.5);
    }

    #[test]
    fn closing_lets_go_of_everything() {
        let mut seating = Seating::default();
        seating.open(4, None, None, None);
        assert!(seating.is_open());
        assert_eq!(seating.seats(), 4);
        seating.close();
        assert!(!seating.is_open());
        assert!(seating.pads().is_empty());
        assert!(seating.sources().is_empty());
    }

    #[test]
    fn opening_with_no_seats_still_has_one() {
        let mut seating = Seating::default();
        seating.open(0, None, None, None);
        assert_eq!(seating.seats(), 1);
    }

    #[test]
    fn the_same_set_of_pads_is_not_a_change() {
        let mut seating = Seating::default();
        seating.open(4, None, None, None);
        // Nodes no machine has, so nothing opens here or on a build machine.
        let present = [pad("event90001"), pad("event90002")];
        assert!(
            seating.would_change(&present, 0.0),
            "an empty seating must open the present pads"
        );
        seating.refresh(present.to_vec(), 0.0);
        assert!(
            !seating.would_change(&present, 0.0),
            "the same set must not churn the watch list every tick"
        );
        assert!(
            seating.would_change(&present[..1], 0.0),
            "a pad leaving is a change"
        );
        assert!(
            seating.pads().is_empty(),
            "these nodes do not exist, so none of them opened"
        );
        assert!(
            !seating.refresh(present.to_vec(), 0.0),
            "a pad that cannot be opened must not be reopened every tick"
        );
    }

    #[test]
    fn a_pad_that_would_not_open_is_tried_again_for_a_while() {
        let mut seating = Seating::default();
        seating.open(4, None, None, None);
        let present = [pad("event90003")];
        seating.refresh(present.to_vec(), 100.0);
        assert!(
            !seating.would_change(&present, 100.0 + REOPEN_AFTER / 2.0),
            "tried again before its wait"
        );
        assert!(
            seating.refresh(present.to_vec(), 100.0 + REOPEN_AFTER),
            "a pad udev has not let us read yet must be tried again"
        );
        assert!(
            !seating.would_change(&present, 100.0 + REOPEN_FOR + REOPEN_AFTER),
            "a pad that never opens must not be tried for ever"
        );
    }

    /// A uinput pad, as Sunshine makes them.
    fn named(event: &str, name: &str) -> Pad {
        Pad {
            name: name.to_owned(),
            syspath: PathBuf::from("/sys/devices/virtual/input/input40"),
            ..pad(event)
        }
    }

    fn arriving(pads: Vec<Pad>) -> Seating {
        let mut seating = Seating::default();
        seating.open(4, None, Some(vec!["Sunshine ".to_owned()]), Some(7));
        seating.pads = pads;
        seating
    }

    #[test]
    fn named_pads_take_seats_in_the_order_their_nodes_were_made() {
        let seating = arriving(vec![
            named("event12", "Sunshine X-Box Series pad"),
            named("event3", "Xbox Wireless Controller"),
            named("event9", "Sunshine X-Box Series pad"),
        ]);
        assert_eq!(seating.arrivals(&[]), vec![2, 0], "event9 before event12");
        assert_eq!(
            seating.arrivals(&[2]),
            vec![0],
            "a pad held to a claim is not claimed twice"
        );
    }

    #[test]
    fn no_prefixes_seats_nobody_on_arrival() {
        let mut seating = arriving(vec![named("event9", "Sunshine X-Box Series pad")]);
        seating.open(4, None, Some(Vec::new()), None);
        assert!(seating.arrivals(&[]).is_empty());
        seating.open(4, None, None, None);
        assert!(
            seating.arrivals(&[]).is_empty(),
            "omitted keeps the empty list"
        );
    }

    #[test]
    fn an_arrival_turned_away_is_not_offered_a_seat_every_tick() {
        let mut seating = arriving(vec![named("event9", "Sunshine X-Box Series pad")]);
        seating.forget(std::path::Path::new("/dev/input/event9"));
        assert!(seating.arrivals(&[]).is_empty());
        seating.close();
        seating.pads = vec![named("event9", "Sunshine X-Box Series pad")];
        assert_eq!(
            seating.arrivals(&[]),
            vec![0],
            "closing forgets who was turned away"
        );
    }

    #[test]
    fn only_a_pad_made_in_software_arrives_by_its_name() {
        let seating = arriving(Vec::new());
        let bluetooth = Pad {
            syspath: PathBuf::from("/sys/devices/pci0000:00/0000:00:14.0/usb1/1-3/input/input12"),
            ..named("event4", "Sunshine Pro Controller")
        };
        assert!(
            !seating.arrives(&bluetooth),
            "a real pad named Sunshine took a seat unheld"
        );
        assert!(seating.arrives(&named("event9", "Sunshine X-Box Series pad")));
    }

    #[test]
    fn an_arrival_unseated_on_purpose_is_not_seated_again_next_tick() {
        let mut seating = arriving(vec![named("event9", "Sunshine X-Box Series pad")]);
        seating.turn_away(&named("event9", "Sunshine X-Box Series pad"));
        assert!(seating.arrivals(&[]).is_empty());
    }

    #[test]
    fn arrivals_end_with_the_client_that_asked_for_them() {
        let mut seating = arriving(vec![named("event9", "Sunshine X-Box Series pad")]);
        seating.client_gone(3);
        assert_eq!(
            seating.arrivals(&[]),
            vec![0],
            "another client leaving changes nothing"
        );
        seating.client_gone(7);
        assert!(
            seating.arrivals(&[]).is_empty(),
            "arrive outlived its session"
        );
    }

    #[test]
    fn a_seated_arrival_is_silent_until_it_presses_and_again_once_reseated() {
        let mut seating = arriving(Vec::new());
        let sunshine = named("event9", "Sunshine X-Box Series pad");
        assert!(seating.silent(&sunshine));
        seating.heard(&sunshine.path);
        assert!(!seating.silent(&sunshine));
        seating.seated(&sunshine.path);
        assert!(
            seating.silent(&sunshine),
            "a press from before its seat counted"
        );
        let real = named("event3", "Xbox Wireless Controller");
        assert!(
            !seating.silent(&real),
            "a held pad was offered as a phantom"
        );
    }

    #[test]
    fn a_summoned_pad_is_seated_and_only_a_watched_one_can_be() {
        let mut seating = arriving(vec![named("event5", "Xbox Wireless Controller")]);
        assert!(!seating.summon("event7"), "no pad at event7");
        assert!(seating.summon("event5"));
        assert_eq!(seating.tick(0.0).pads, vec![0]);
        assert!(
            seating.tick(0.1).pads.is_empty(),
            "seated once, not every tick"
        );
    }

    #[test]
    fn a_readmitted_arrival_is_seated_on_the_next_tick() {
        let mut seating = arriving(vec![named("event9", "Sunshine X-Box Series pad")]);
        seating.turn_away(&named("event9", "Sunshine X-Box Series pad"));
        seating.readmit(&named("event9", "Sunshine X-Box Series pad").path);
        assert_eq!(seating.arrivals(&[]), vec![0]);
    }

    #[test]
    fn arrivals_play_without_a_capture() {
        let seating = arriving(Vec::new());
        assert!(seating.arrives(&named("event9", "Sunshine X-Box Series pad")));
        assert!(!seating.arrives(&named("event3", "Xbox Wireless Controller")));
    }
}
