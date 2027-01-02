//! Pump events between physical pads and their clones (presses forward, force feedback back).

use std::io::ErrorKind;
use std::time::{Duration, Instant};

use danstick_core::flood;
use danstick_core::rumble;
use danstick_core::tuning::{Debouncer, Tuning};
use evdev::{EventType, InputEvent};
use log::warn;

use crate::clone::{forwarded, Asked, Source, VirtualPad};
use crate::pad::Pad;

const FRAME_HINT: usize = 64;

fn is_press(event: &InputEvent) -> bool {
    danstick_core::assign::is_press(event.event_type().0, event.code(), event.value())
}

/// What a pump found.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pumped {
    pub frames: usize,
    pub events: usize,
    /// The source returned ENODEV: the pad is gone and this clone is finished.
    pub gone: bool,
    /// How long ago the source's first button went down, if one did.
    pub pressed: Option<f64>,
    /// A button went down on the clone.
    pub clone_pressed: bool,
}

/// Pumps events between physical and virtual pads until stopped.
#[derive(Debug)]
pub struct Republisher {
    pub pads: Vec<VirtualPad>,
    paused: bool,
    /// Per pad: its presses are being read by a modal flow, not forwarded.
    held_back: Vec<bool>,
    frame: Vec<InputEvent>,
    pending: Vec<InputEvent>,
    started: Instant,
    /// Whether every event read is kept aside for a watcher, as well as forwarded.
    tap: bool,
    tapped: Vec<InputEvent>,
    /// What a game asked of the clone being serviced, kept for its room.
    asked: Vec<crate::clone::Asked>,
    /// What one source event became for the clone, kept for its room.
    translated: Vec<InputEvent>,
}

impl Republisher {
    pub fn new(pads: Vec<VirtualPad>) -> Self {
        Republisher {
            held_back: vec![false; pads.len()],
            pads,
            paused: false,
            frame: Vec::with_capacity(FRAME_HINT),
            pending: Vec::with_capacity(FRAME_HINT),
            started: Instant::now(),
            tap: false,
            tapped: Vec::new(),
            asked: Vec::new(),
            translated: Vec::new(),
        }
    }

    /// Keep every event read aside for [`take_tapped`](Self::take_tapped), or stop.
    pub fn tap(&mut self, on: bool) {
        self.tap = on;
        if !on {
            self.tapped = Vec::new();
        }
    }

    /// What was read since the last take, when tapped; given back with [`Self::return_tapped`].
    pub fn take_tapped(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.tapped)
    }

    /// Hand a taken buffer back, so the next read does not allocate one.
    pub fn return_tapped(&mut self, mut buffer: Vec<InputEvent>) {
        buffer.clear();
        if self.tap && self.tapped.is_empty() {
            self.tapped = buffer;
        }
    }

    /// Take on one more pad, returning its index; earlier indices still mean the same pad.
    /// A gone pad's seat takes a new source; its clone stays where the game holds it.
    pub fn resume(&mut self, index: usize, pad: Pad, source: Source) {
        self.release_pad(index);
        let Some(vpad) = self.pads.get_mut(index) else {
            return;
        };
        vpad.pad = pad;
        vpad.source = source;
        vpad.forget_source_effects();
        vpad.gone = false;
    }

    /// Let one pad go, with nothing held on its clone; later indices move down by one.
    pub fn remove(&mut self, index: usize) -> Option<VirtualPad> {
        if index >= self.pads.len() {
            return None;
        }
        self.release_pad(index);
        self.held_back.remove(index);
        let mut vpad = self.pads.remove(index);
        vpad.release();
        Some(vpad)
    }

    pub fn add(&mut self, pad: VirtualPad) -> usize {
        self.pads.push(pad);
        self.held_back.push(false);
        self.pads.len() - 1
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Stop or resume forwarding presses.
    pub fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        if paused {
            self.release_all();
        }
    }

    pub fn held_back(&self, index: usize) -> bool {
        self.held_back.get(index).copied().unwrap_or(false)
    }

    /// Keep one pad's presses from its clone while a modal flow reads them; everyone else plays on.
    pub fn hold_back(&mut self, index: usize, held: bool) {
        let Some(slot) = self.held_back.get_mut(index) else {
            return;
        };
        if *slot == held {
            return;
        }
        *slot = held;
        if held {
            self.release_pad(index);
        }
    }

    /// Release all held keys to avoid stuck input when pause begins.
    fn release_all(&mut self) {
        for index in 0..self.pads.len() {
            self.release_pad(index);
        }
    }

    fn release_pad(&mut self, index: usize) {
        let Some(vpad) = self.pads.get_mut(index) else {
            return;
        };
        vpad.tracker.release_all();
        // Whatever the release writes to the clone's axes, the slots no longer know.
        vpad.positions.forget();
        let held = vpad.source.held_keys();
        let mut frame: Vec<InputEvent> = Vec::new();
        for code in held {
            vpad.outgoing(InputEvent::new(EventType::KEY.0, code, 0), &mut frame);
        }
        for event in vpad.held_releases() {
            vpad.outgoing(event, &mut frame);
        }
        frame.extend(vpad.outgoing_release_all());
        if frame.is_empty() {
            return;
        }
        frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
        if let Err(error) = vpad.clone.emit(&frame) {
            warn!(
                "player {}: could not release held keys: {error}",
                vpad.player
            );
        }
    }

    /// Service one pad reported readable, forwarding whole frames.
    pub fn forward(&mut self, index: usize) -> Pumped {
        let mut out = Pumped::default();
        let held_back = self.held_back(index);
        let Some(vpad) = self.pads.get_mut(index) else {
            return out;
        };
        if vpad.gone {
            return out;
        }

        let before = self.pending.len();
        match vpad.source.fetch_events(&mut self.pending) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => return out,
            Err(error) => {
                warn!(
                    "player {}: source disappeared ({error}), dropping the clone",
                    vpad.player
                );
                vpad.gone = true;
                out.gone = true;
                return out;
            }
        }
        out.events = self.pending.len() - before;
        if self.tap {
            self.tapped.extend_from_slice(&self.pending[before..]);
        }
        out.pressed = self.pending[before..]
            .iter()
            .find(|event| is_press(event))
            .map(crate::clone::event_age);

        if self.paused || held_back {
            self.pending.clear();
            return out;
        }

        self.frame.clear();
        let mut emitted_any = false;
        let now_ms = self.started.elapsed().as_millis() as u64;
        let complete = self
            .pending
            .iter()
            .rposition(|event| event.event_type() == EventType::SYNCHRONIZATION)
            .map(|at| at + 1)
            .unwrap_or(0);
        for event in self.pending.drain(..complete) {
            if !forwarded(event.event_type()) {
                continue;
            }
            if event.event_type() == EventType::SYNCHRONIZATION {
                // A frame of positions alone has nothing here: it waits in its slots.
                if self.frame.is_empty() {
                    continue;
                }
                // A press leaves at once, with where the sticks are as it goes.
                vpad.take_positions(now_ms, &mut self.frame);
                self.frame.push(event);
                match vpad.clone.emit(&self.frame) {
                    Ok(()) => {
                        out.frames += 1;
                        emitted_any = true;
                        out.clone_pressed |= self.frame.iter().any(is_press);
                    }
                    Err(error) => vpad.note_dropped(&error),
                }
                self.frame.clear();
                continue;
            }
            let stale = event.event_type() == EventType::ABSOLUTE
                && crate::clone::event_age(&event) * 1000.0 > flood::POSITION_STALE_MS as f64;
            let Some(shaped) = vpad.shape(event, now_ms) else {
                continue;
            };
            vpad.tracker
                .apply(shaped.event_type().0, shaped.code(), shaped.value());
            vpad.outgoing(shaped, &mut self.translated);
            for outgoing in self.translated.drain(..) {
                vpad.sort(outgoing, stale, &mut self.frame);
            }
        }
        debug_assert!(self.frame.is_empty());
        if vpad.positions.is_due(now_ms) && emit_positions(vpad, &mut self.frame, now_ms) {
            out.frames += 1;
            emitted_any = true;
        }
        if emitted_any {
            vpad.note_forwarding();
        }
        let VirtualPad {
            source, motion_sum, ..
        } = vpad;
        source.drain_motion(|sample| motion_sum.add(sample));
        if let Some(sample) = vpad.motion_sum.take_due() {
            vpad.tracker.set_motion(sample);
        }
        out
    }

    /// How long until one pad's waiting positions are due. The others' are the flush timer's.
    pub fn position_wait(&self, index: usize) -> Option<Duration> {
        let due = self
            .pads
            .get(index)
            .filter(|vpad| !vpad.gone)?
            .positions
            .due_ms()?;
        Some(Duration::from_millis(due.saturating_sub(self.now_ms())))
    }

    /// Send every pad's waiting positions that are due, and say how long until the next are.
    pub fn flush_positions(&mut self) -> Option<Duration> {
        let now_ms = self.now_ms();
        let mut next: Option<u64> = None;
        for (index, vpad) in self.pads.iter_mut().enumerate() {
            if vpad.gone {
                continue;
            }
            if self.paused || self.held_back.get(index).copied().unwrap_or(false) {
                vpad.positions.discard();
                continue;
            }
            if vpad.positions.is_due(now_ms) {
                emit_positions(vpad, &mut self.frame, now_ms);
            }
            if let Some(due) = vpad.positions.due_ms() {
                next = Some(next.map_or(due, |soonest| soonest.min(due)));
            }
        }
        next.map(|due| Duration::from_millis(due.saturating_sub(now_ms)))
    }

    /// Give each pad's DSU state the motion summed since the last sent, whatever the gap.
    pub fn flush_motion(&mut self) {
        for vpad in self.pads.iter_mut().filter(|vpad| !vpad.gone) {
            if let Some(sample) = vpad.motion_sum.take() {
                vpad.tracker.set_motion(sample);
            }
        }
    }

    /// What floods have cost each seat so far, by player.
    pub fn flood_counters(&self) -> Vec<(u32, flood::Counters)> {
        self.pads
            .iter()
            .map(|vpad| (vpad.player, vpad.flood_counters()))
            .collect()
    }

    /// Service a motion sensor (separate descriptor emitting at its own rate).
    pub fn read_motion(&mut self, index: usize) -> Pumped {
        let mut out = Pumped::default();
        let Some(vpad) = self.pads.get_mut(index) else {
            return out;
        };
        let Some(sensor) = vpad.sensor.as_mut() else {
            return out;
        };
        match sensor.read() {
            Ok(true) => {}
            Ok(false) => {
                out.gone = true;
                return out;
            }
            Err(error) => {
                warn!("player {}: motion sensor: {error}", vpad.player);
                return out;
            }
        }
        for sample in sensor.take_samples() {
            vpad.motion_sum.add(sample);
        }
        if let Some(sample) = vpad.motion_sum.take_due() {
            vpad.tracker.set_motion(sample);
            out.frames = 1;
        }
        out
    }

    /// Change one pad's tuning without rebuilding its clone (keeps uinput node intact).
    pub fn retune(&mut self, index: usize, tuning: Tuning) {
        let Some(vpad) = self.pads.get_mut(index) else {
            return;
        };
        let mut frame = vpad.held_releases();
        if !frame.is_empty() && !self.paused && !self.held_back.get(index).copied().unwrap_or(false)
        {
            for event in &frame {
                vpad.tracker.apply(event.event_type().0, event.code(), 0);
            }
            frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
            if let Err(error) = vpad.clone.emit(&frame) {
                vpad.note_dropped(&error);
            }
        }
        vpad.debouncer = Debouncer::new(tuning.debounce_ms);
        vpad.tuning = tuning;
    }

    /// Deliver every release the debouncers have finished holding, and (a loop
    /// with no flush timer still ends a flood within a tick) whatever else is waiting.
    pub fn flush_debounce(&mut self) {
        self.flush_positions();
        self.flush_motion();
        if self.paused {
            return;
        }
        let now_ms = self.now_ms();
        for (index, vpad) in self.pads.iter_mut().enumerate() {
            if vpad.gone || self.held_back.get(index).copied().unwrap_or(false) {
                continue;
            }
            let due = vpad.due_releases(now_ms);
            if due.is_empty() {
                continue;
            }
            let mut frame = Vec::with_capacity(due.len() + 1);
            for event in due {
                vpad.tracker.apply(event.event_type().0, event.code(), 0);
                vpad.outgoing(event, &mut frame);
            }
            if frame.is_empty() {
                continue;
            }
            frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
            if let Err(error) = vpad.clone.emit(&frame) {
                vpad.note_dropped(&error);
            }
        }
    }

    /// Let go of a sensor whose device has gone (buttons live on different node).
    pub fn drop_sensor(&mut self, index: usize) {
        if let Some(vpad) = self.pads.get_mut(index) {
            if vpad.sensor.take().is_some() {
                warn!(
                    "player {}: motion sensor disappeared, dropping it",
                    vpad.player
                );
            }
        }
    }

    /// Proxy rumble from a clone back to its physical pad.
    pub fn feedback(&mut self, index: usize) {
        let Some(vpad) = self.pads.get_mut(index) else {
            return;
        };
        self.asked.clear();
        if vpad.clone.take_asked(&mut self.asked).is_err() {
            return;
        }
        let now_ms = self.started.elapsed().as_millis() as u64;
        for asked in self.asked.drain(..) {
            match asked {
                Asked::Upload { id, data } => vpad.proxy_upload(id, data),
                Asked::Erase { id } => vpad.proxy_erase(id),
                Asked::Event(event) => {
                    if let evdev::EventSummary::ForceFeedback(_, code, value) = event.destructure()
                    {
                        match code.0 {
                            rumble::FF_GAIN | rumble::FF_AUTOCENTER => vpad.set_ff(code.0, value),
                            id => vpad.play(id, value, now_ms),
                        }
                    }
                }
            }
        }
    }

    /// Switch rumble off on the seats in `off` and on everywhere else.
    pub fn set_rumble_off(&mut self, off: &std::collections::BTreeSet<u32>) {
        for vpad in &mut self.pads {
            vpad.set_rumble(!off.contains(&vpad.player));
        }
    }

    /// Keep the motors of every pad danstick drives itself running, and stop them on time.
    pub fn tick_rumble(&mut self) {
        let now_ms = self.now_ms();
        for vpad in self.pads.iter_mut().filter(|vpad| !vpad.gone) {
            vpad.send_rumble(now_ms);
        }
    }

    /// Source descriptors whose pad has gone (for caller to unregister from epoll).
    pub fn dead(&self) -> Vec<usize> {
        self.pads
            .iter()
            .enumerate()
            .filter(|(_, vpad)| vpad.gone)
            .map(|(index, _)| index)
            .collect()
    }

    pub fn close(&mut self) {
        for vpad in &mut self.pads {
            vpad.release();
        }
    }

    /// Close, and hand back each player's clone with nothing held on it, so a
    /// slot can stay at its node and go quiet.
    pub fn into_clones(mut self) -> Vec<(u32, crate::clone::Reserved)> {
        self.release_all();
        self.close();
        self.pads
            .into_iter()
            .map(|vpad| (vpad.player, vpad.into_reserved()))
            .collect()
    }
}

/// Send `vpad`'s waiting positions as one frame; whether the clone took it.
fn emit_positions(vpad: &mut VirtualPad, frame: &mut Vec<InputEvent>, now_ms: u64) -> bool {
    frame.clear();
    if vpad.take_positions(now_ms, frame) == 0 {
        return false;
    }
    frame.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
    let sent = match vpad.clone.emit(frame) {
        Ok(()) => true,
        Err(error) => {
            vpad.note_dropped(&error);
            false
        }
    };
    frame.clear();
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tap_keeps_nothing_until_opened_and_forgets_all_when_closed() {
        let mut republisher = Republisher::new(Vec::new());
        assert!(!republisher.tap);
        republisher.tap(true);
        republisher
            .tapped
            .push(InputEvent::new(EventType::KEY.0, 0x130, 1));
        republisher.tap(true);
        assert_eq!(
            republisher.take_tapped().len(),
            1,
            "opening again lost what was kept"
        );
        assert!(republisher.take_tapped().is_empty(), "taken once is taken");
        republisher
            .tapped
            .push(InputEvent::new(EventType::KEY.0, 0x130, 0));
        republisher.tap(false);
        assert!(
            republisher.take_tapped().is_empty(),
            "closing kept something"
        );
    }

    #[test]
    fn a_buffer_handed_back_is_the_next_one_used_only_while_tapping() {
        let mut republisher = Republisher::new(Vec::new());
        republisher.tap(true);
        let mut taken = republisher.take_tapped();
        taken.push(InputEvent::new(EventType::KEY.0, 0x130, 1));
        republisher.return_tapped(taken);
        assert!(
            republisher.take_tapped().is_empty(),
            "a returned buffer came back full"
        );
        republisher.tap(false);
        republisher.return_tapped(Vec::with_capacity(8));
        assert_eq!(
            republisher.tapped.capacity(),
            0,
            "a closed tap took a buffer"
        );
    }

    #[test]
    fn a_frame_is_everything_up_to_and_including_its_terminator() {
        let frame = [
            InputEvent::new(EventType::ABSOLUTE.0, 0, 10),
            InputEvent::new(EventType::ABSOLUTE.0, 1, 20),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ];
        assert_eq!(
            frame.last().map(|e| e.event_type()),
            Some(EventType::SYNCHRONIZATION)
        );
        assert!(frame.iter().all(|event| forwarded(event.event_type())));
    }

    #[test]
    fn a_pumped_report_starts_empty() {
        let empty = Pumped::default();
        assert_eq!(empty.frames, 0);
        assert_eq!(empty.events, 0);
        assert!(!empty.gone);
        assert_eq!(empty.pressed, None);
        assert!(!empty.clone_pressed);
    }

    #[test]
    fn a_press_is_a_button_going_down_and_nothing_else() {
        let key = |code: u16, value: i32| InputEvent::new(EventType::KEY.0, code, value);
        assert!(is_press(&key(0x130, 1)));
        assert!(!is_press(&key(0x130, 0)), "a release");
        assert!(!is_press(&key(0x130, 2)), "a repeat");
        assert!(!is_press(&key(30, 1)), "a keyboard's key");
        assert!(!is_press(&InputEvent::new(EventType::ABSOLUTE.0, 0x130, 1)));
    }
}
