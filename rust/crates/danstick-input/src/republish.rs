//! Pump events between physical pads and their clones (presses forward, force feedback back).

use std::io::ErrorKind;
use std::time::Instant;

use danstick_core::rumble;
use danstick_core::tuning::{Debouncer, Tuning};
use evdev::{EventType, InputEvent};
use log::warn;

use crate::clone::{forwarded, Source, VirtualPad};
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
        let held = vpad.source.held_keys();
        let mut frame: Vec<InputEvent> = Vec::new();
        for code in held {
            frame.extend(vpad.outgoing(InputEvent::new(EventType::KEY.0, code, 0)));
        }
        for event in vpad.held_releases() {
            frame.extend(vpad.outgoing(event));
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
                if self.frame.is_empty() {
                    continue;
                }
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
            let Some(shaped) = vpad.shape(event, now_ms) else {
                continue;
            };
            vpad.tracker
                .apply(shaped.event_type().0, shaped.code(), shaped.value());
            self.frame.extend(vpad.outgoing(shaped));
        }
        debug_assert!(self.frame.is_empty());
        if emitted_any {
            vpad.note_forwarding();
        }
        if let Some(sample) = vpad.source.motion() {
            vpad.tracker.set_motion(sample);
        }
        out
    }

    /// Nothing is held back yet, so nothing is ever due (danstick#64).
    pub fn flush_positions(&mut self) -> Option<std::time::Duration> {
        None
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
        if let Some(sample) = vpad.sensor.as_ref().and_then(crate::motion::Sensor::motion) {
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

    /// Deliver every release the debouncers have finished holding.
    pub fn flush_debounce(&mut self) {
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
                frame.extend(vpad.outgoing(event));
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
        let events: Vec<InputEvent> = match vpad.clone.fetch_events() {
            Ok(events) => events.collect(),
            Err(_) => return,
        };
        let now_ms = self.started.elapsed().as_millis() as u64;
        for event in events {
            match event.destructure() {
                evdev::EventSummary::UInput(uinput, code, _) => match code {
                    evdev::UInputCode::UI_FF_UPLOAD => vpad.proxy_upload(uinput),
                    evdev::UInputCode::UI_FF_ERASE => vpad.proxy_erase(uinput),
                    _ => {}
                },
                evdev::EventSummary::ForceFeedback(_, code, value) => match code.0 {
                    rumble::FF_GAIN | rumble::FF_AUTOCENTER => vpad.set_ff(code.0, value),
                    id => vpad.play(id, value, now_ms),
                },
                _ => {}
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
