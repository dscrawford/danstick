//! What each stream does when it floods (danstick#64): see [`Class`].

use serde::{Deserialize, Serialize};

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const ABS_HAT_FIRST: u16 = 0x10;
const ABS_HAT_LAST: u16 = 0x17;

/// Least time between two position updates on a clone: a game stalled 200 ms
/// finds 20 frames, inside evdev's 128-event buffer, so no SYN_DROPPED costs a press.
pub const POSITION_GAP_MS: u64 = 10;
/// A replaced position older than this by its kernel stamp is counted stale.
pub const POSITION_STALE_MS: u64 = 40;
/// Least time between two motion samples to a DSU client; a 250 Hz sensor passes untouched.
pub const MOTION_GAP_US: u64 = 3_000;
/// The least time between two writes to one pad (#62; inside the Triton's 40 ms keep-alive).
pub const OUTPUT_GAP_MS: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Buttons, d-pad: never merged, never dropped, in order.
    Press,
    /// Sticks, triggers: one slot per control, the newest value wins.
    Position,
    /// Gyro, accelerometer: what is not sent is summed into what is.
    Motion,
    /// Rumble back to the pad: one slot per device on its own thread, the newest wins.
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// Every one is delivered, in order.
    Never,
    /// A newer value replaces one not yet sent.
    LatestWins,
    /// What was not sent is added into what is.
    Summed,
}

impl Class {
    pub fn overflow(self) -> Overflow {
        match self {
            Class::Press => Overflow::Never,
            Class::Position | Class::Output => Overflow::LatestWins,
            Class::Motion => Overflow::Summed,
        }
    }

    /// The class of a clone-bound event; a hat of `span` 2 is a d-pad, a wider one a trigger.
    pub fn of_clone_event(kind: u16, code: u16, span: Option<i64>) -> Class {
        if kind != EV_ABS {
            return Class::Press;
        }
        let hat = (ABS_HAT_FIRST..=ABS_HAT_LAST).contains(&code);
        if hat && span.is_none_or(|span| span <= 2) {
            return Class::Press;
        }
        Class::Position
    }

    pub fn is_key(kind: u16) -> bool {
        kind == EV_KEY
    }
}

/// What a flood cost one seat; all zero means nothing was ever replaced or summed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counters {
    /// Position values a newer one replaced before the clone was given them.
    pub positions_replaced: u64,
    /// Of those, the ones already older than [`POSITION_STALE_MS`] when read.
    pub positions_stale: u64,
    /// Motion samples summed into a later one instead of being sent themselves.
    pub motion_summed: u64,
    /// Rumble levels a newer one replaced before the pad was written.
    pub output_replaced: u64,
    /// Frames the clone refused (its reader is not draining).
    pub clone_dropped: u64,
}

#[derive(Debug, Clone, Copy)]
struct Waiting {
    value: i32,
    stale: bool,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    code: u16,
    sent: Option<i32>,
    waiting: Option<Waiting>,
}

/// One pad's positions on their way to its clone: a single slot per control.
#[derive(Debug, Clone, Default)]
pub struct Positions {
    slots: Vec<Slot>,
    flushed_ms: Option<u64>,
    replaced: u64,
    stale: u64,
}

impl Positions {
    /// The newest value of `code`, replacing one not yet sent. `stale` says its
    /// kernel stamp was already older than [`POSITION_STALE_MS`].
    pub fn offer(&mut self, code: u16, value: i32, stale: bool) {
        let at = match self.slots.iter().position(|slot| slot.code == code) {
            Some(at) => at,
            None => {
                self.slots.push(Slot {
                    code,
                    sent: None,
                    waiting: None,
                });
                self.slots.len() - 1
            }
        };
        let slot = &mut self.slots[at];
        if let Some(old) = slot.waiting {
            self.replaced += 1;
            self.stale += u64::from(old.stale);
        }
        slot.waiting = (slot.sent != Some(value)).then_some(Waiting { value, stale });
    }

    /// When what is waiting should go: at once after a quiet gap, else a gap after the last
    /// update. The kernel's fuzz is the only threshold: a second one would lag a slow stick.
    pub fn due_ms(&self) -> Option<u64> {
        self.slots
            .iter()
            .any(|slot| slot.waiting.is_some())
            .then(|| self.flushed_ms.map_or(0, |at| at + POSITION_GAP_MS))
    }

    pub fn is_due(&self, now_ms: u64) -> bool {
        self.due_ms().is_some_and(|due| due <= now_ms)
    }

    /// Everything waiting, as `(code, value)`, now on its way to the clone.
    pub fn take(&mut self, now_ms: u64, mut each: impl FnMut(u16, i32)) -> usize {
        let mut taken = 0;
        for slot in &mut self.slots {
            if let Some(waiting) = slot.waiting.take() {
                slot.sent = Some(waiting.value);
                each(slot.code, waiting.value);
                taken += 1;
            }
        }
        if taken > 0 {
            self.flushed_ms = Some(now_ms);
        }
        taken
    }

    /// Let go of what is waiting without sending it (a paused or held-back pad).
    pub fn discard(&mut self) {
        for slot in &mut self.slots {
            slot.waiting = None;
        }
    }

    /// As [`discard`](Self::discard), and what the clone holds is no longer known
    /// (something else wrote its axes), so the next value of each goes whatever it is.
    pub fn forget(&mut self) {
        for slot in &mut self.slots {
            slot.waiting = None;
            slot.sent = None;
        }
    }

    pub fn replaced(&self) -> u64 {
        self.replaced
    }

    pub fn stale(&self) -> u64 {
        self.stale
    }
}

use crate::motion::Motion;

/// Motion on its way to a DSU client, which multiplies rate by time: samples not
/// sent fold into one whose rate over its span turns the pad exactly as far.
#[derive(Debug, Clone, Default)]
pub struct MotionSum {
    /// Degrees turned since the sample last taken.
    turned: [f64; 3],
    latest: Option<Motion>,
    /// The stamp of the sample last taken: where the next one's span starts.
    taken_us: Option<u64>,
    waiting: u32,
    summed: u64,
}

impl MotionSum {
    pub fn add(&mut self, sample: Motion) {
        if let Some(previous) = self.latest {
            if sample.timestamp_us <= previous.timestamp_us {
                // A repeated or backward stamp turns the pad no further; its readings still count.
                self.latest = Some(Motion {
                    timestamp_us: previous.timestamp_us,
                    ..sample
                });
                return;
            }
            let seconds = (sample.timestamp_us - previous.timestamp_us) as f64 / 1e6;
            for (turned, rate) in self.turned.iter_mut().zip(sample.gyro) {
                *turned += f64::from(rate) * seconds;
            }
        }
        self.latest = Some(sample);
        self.waiting += 1;
    }

    /// Whether a sample is waiting and [`MOTION_GAP_US`] of the pad's own clock has passed.
    pub fn is_due(&self) -> bool {
        match (self.latest, self.taken_us) {
            (Some(latest), Some(taken)) => {
                self.waiting > 0 && latest.timestamp_us.saturating_sub(taken) >= MOTION_GAP_US
            }
            (Some(_), None) => self.waiting > 0,
            (None, _) => false,
        }
    }

    /// The sample to send: the newest readings, with the rate that covers everything since the last.
    pub fn take(&mut self) -> Option<Motion> {
        let latest = self.latest?;
        if self.waiting == 0 {
            return None;
        }
        let mut out = latest;
        if let Some(taken) = self.taken_us {
            let seconds = latest.timestamp_us.saturating_sub(taken) as f64 / 1e6;
            if self.waiting > 1 && seconds > 0.0 {
                for (rate, turned) in out.gyro.iter_mut().zip(self.turned) {
                    *rate = (turned / seconds) as f32;
                }
            }
        }
        self.summed += u64::from(self.waiting - 1);
        self.waiting = 0;
        self.turned = [0.0; 3];
        self.taken_us = Some(latest.timestamp_us);
        Some(out)
    }

    /// [`take`](Self::take), but only once the gap has passed.
    pub fn take_due(&mut self) -> Option<Motion> {
        if self.is_due() {
            self.take()
        } else {
            None
        }
    }

    pub fn summed(&self) -> u64 {
        self.summed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const X: u16 = 0x00;
    const Y: u16 = 0x01;

    fn taken(positions: &mut Positions, now_ms: u64) -> Vec<(u16, i32)> {
        let mut out = Vec::new();
        positions.take(now_ms, |code, value| out.push((code, value)));
        out
    }

    #[test]
    fn every_class_states_what_it_does_when_it_overflows() {
        assert_eq!(Class::Press.overflow(), Overflow::Never);
        assert_eq!(Class::Position.overflow(), Overflow::LatestWins);
        assert_eq!(Class::Motion.overflow(), Overflow::Summed);
        assert_eq!(Class::Output.overflow(), Overflow::LatestWins);
    }

    #[test]
    fn a_button_and_a_dpad_are_presses_and_a_stick_is_a_position() {
        assert_eq!(Class::of_clone_event(EV_KEY, 0x130, None), Class::Press);
        assert_eq!(Class::of_clone_event(EV_ABS, 0x10, Some(2)), Class::Press);
        assert_eq!(Class::of_clone_event(EV_ABS, 0x11, None), Class::Press);
        assert_eq!(
            Class::of_clone_event(EV_ABS, X, Some(65535)),
            Class::Position
        );
        // A Deck's triggers arrive on ABS_HAT2, as a whole axis.
        assert_eq!(
            Class::of_clone_event(EV_ABS, 0x14, Some(32767)),
            Class::Position
        );
        // Anything else (EV_REL, EV_MSC) is never merged: a relative delta dropped is distance lost.
        assert_eq!(Class::of_clone_event(0x02, 0, None), Class::Press);
    }

    #[test]
    fn a_change_after_a_quiet_gap_goes_at_once() {
        let mut positions = Positions::default();
        positions.offer(X, 5000, false);
        assert!(positions.is_due(100));
        assert_eq!(taken(&mut positions, 100), [(X, 5000)]);
        positions.offer(X, 9000, false);
        assert!(positions.is_due(100 + POSITION_GAP_MS));
    }

    #[test]
    fn a_flood_leaves_one_value_per_control_the_newest() {
        let mut positions = Positions::default();
        positions.offer(X, 1, false);
        taken(&mut positions, 0);
        for step in 1..=9 {
            positions.offer(X, step * 1000, false);
            positions.offer(Y, -step * 1000, false);
            assert!(!positions.is_due(step as u64), "inside the gap at {step}");
        }
        assert_eq!(positions.due_ms(), Some(POSITION_GAP_MS));
        assert_eq!(
            taken(&mut positions, POSITION_GAP_MS),
            [(X, 9000), (Y, -9000)]
        );
        assert_eq!(positions.replaced(), 16);
        assert_eq!(positions.due_ms(), None);
    }

    #[test]
    fn the_smallest_change_after_a_quiet_gap_goes_at_once() {
        let mut positions = Positions::default();
        positions.offer(X, 1000, false);
        taken(&mut positions, 0);
        positions.offer(X, 1001, false);
        assert!(
            positions.is_due(50),
            "a slow stick must not lag a gap behind"
        );
        assert_eq!(taken(&mut positions, 50), [(X, 1001)]);
    }

    #[test]
    fn a_value_back_where_the_clone_already_is_sends_nothing() {
        let mut positions = Positions::default();
        positions.offer(X, 0, false);
        taken(&mut positions, 0);
        positions.offer(X, 700, false);
        positions.offer(X, 0, false);
        assert_eq!(positions.due_ms(), None);
        assert_eq!(positions.replaced(), 1);
    }

    #[test]
    fn a_stale_value_is_counted_once_replaced_and_sent_if_it_is_still_the_newest() {
        let mut positions = Positions::default();
        positions.offer(X, 10, true);
        positions.offer(X, 20, true);
        assert_eq!(positions.stale(), 1);
        assert_eq!(taken(&mut positions, 0), [(X, 20)]);
        assert_eq!(positions.stale(), 1);
    }

    #[test]
    fn discarding_keeps_what_the_clone_holds() {
        let mut positions = Positions::default();
        positions.offer(X, 10, false);
        taken(&mut positions, 0);
        positions.offer(X, 99, false);
        positions.discard();
        assert_eq!(positions.due_ms(), None);
        positions.offer(X, 10, false);
        assert_eq!(positions.due_ms(), None, "the clone still reads 10");
    }

    fn turning(rate: f32, at_us: u64) -> Motion {
        Motion {
            accel: [0.0, -1.0, 0.0],
            gyro: [rate, -rate, 0.5 * rate],
            timestamp_us: at_us,
        }
    }

    /// What a DSU client makes of a stream: rate times the time since the last sample.
    fn integrate(samples: &[Motion]) -> [f64; 3] {
        let mut turned = [0.0; 3];
        for pair in samples.windows(2) {
            let seconds = (pair[1].timestamp_us - pair[0].timestamp_us) as f64 / 1e6;
            for (axis, rate) in turned.iter_mut().zip(pair[1].gyro) {
                *axis += f64::from(rate) * seconds;
            }
        }
        turned
    }

    #[test]
    fn one_sample_at_a_time_is_sent_as_it_came() {
        let mut sum = MotionSum::default();
        sum.add(turning(10.0, 1000));
        assert_eq!(sum.take(), Some(turning(10.0, 1000)));
        assert_eq!(sum.take(), None);
        sum.add(turning(20.0, 6000));
        assert_eq!(sum.take(), Some(turning(20.0, 6000)));
        assert_eq!(sum.summed(), 0);
    }

    #[test]
    fn a_thousand_samples_a_second_turn_the_client_exactly_as_far_at_a_third_the_rate() {
        let mut sum = MotionSum::default();
        let mut source = Vec::new();
        let mut sent = Vec::new();
        for step in 0..2000u64 {
            let rate = 90.0 * ((step as f32) / 37.0).sin() + 15.0;
            let sample = turning(rate, 1_000_000 + step * 1000);
            source.push(sample);
            sum.add(sample);
            sent.extend(sum.take_due());
        }
        sent.extend(sum.take());
        let (wanted, got) = (integrate(&source), integrate(&sent));
        for (wanted, got) in wanted.iter().zip(got) {
            assert!((wanted - got).abs() < 0.01, "{wanted} vs {got}");
        }
        assert!(sent.len() <= 2000 / 3 + 2, "{} samples sent", sent.len());
        assert!(sent
            .windows(2)
            .all(|pair| pair[0].timestamp_us < pair[1].timestamp_us));
        assert_eq!(sum.summed(), 2000 - sent.len() as u64);
        assert_eq!(sent.last().map(|s| s.accel), Some([0.0, -1.0, 0.0]));
    }

    #[test]
    fn a_repeated_stamp_turns_the_pad_no_further() {
        let mut sum = MotionSum::default();
        sum.add(turning(10.0, 1000));
        sum.take();
        sum.add(turning(50.0, 1000));
        assert_eq!(sum.take(), None, "Cemu discards a repeated stamp");
    }

    #[test]
    fn nothing_is_due_until_the_gap_has_passed_on_the_pads_clock() {
        let mut sum = MotionSum::default();
        sum.add(turning(1.0, 0));
        assert!(sum.is_due(), "the first sample goes at once");
        sum.take();
        sum.add(turning(1.0, MOTION_GAP_US - 1));
        assert!(!sum.is_due());
        sum.add(turning(1.0, MOTION_GAP_US));
        assert!(sum.is_due());
    }
}
