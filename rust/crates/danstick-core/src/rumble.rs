//! Force feedback: what a clone advertises, and rumble played for a pad danstick drives itself.

pub const FF_RUMBLE: u16 = 0x50;
pub const FF_GAIN: u16 = 0x60;
pub const FF_AUTOCENTER: u16 = 0x61;

/// ff-memless's `FF_MEMLESS_EFFECTS`, which xpad's 360 pad declares.
pub const MEMLESS_EFFECTS: u32 = 16;

/// A device's force feedback: the effect kinds it takes, and how many at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feedback {
    pub codes: Vec<u16>,
    pub max_effects: u32,
}

impl Feedback {
    /// What a source reports, or `None` when it cannot hold a single effect.
    pub fn of(codes: Vec<u16>, max_effects: u32) -> Option<Feedback> {
        (!codes.is_empty() && max_effects > 0).then_some(Feedback { codes, max_effects })
    }

    /// Rumble with ff-memless's room: a wired 360 pad's, as xpad declares it.
    pub fn memless() -> Feedback {
        Feedback {
            codes: vec![FF_RUMBLE],
            max_effects: MEMLESS_EFFECTS,
        }
    }

    pub fn rumbles(&self) -> bool {
        self.codes.contains(&FF_RUMBLE)
    }
}

/// The clone's force feedback for a source that has `source`: all of it when the
/// clone mirrors the source, only its rumble when the clone wears the 360 layout.
pub fn for_clone(source: Option<&Feedback>, xbox_layout: bool) -> Option<Feedback> {
    let source = source?;
    if !xbox_layout {
        return Some(source.clone());
    }
    source.rumbles().then(|| Feedback {
        codes: vec![FF_RUMBLE],
        max_effects: source.max_effects,
    })
}

/// A seat published before its pad is known is a 360 pad, rumble included.
pub fn for_reserved() -> Feedback {
    Feedback::memless()
}

/// One rumble effect as a game uploaded it: magnitudes, and its replay in ms (length 0 lasts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rumble {
    pub strong: u16,
    pub weak: u16,
    pub length_ms: u16,
    pub delay_ms: u16,
}

#[derive(Debug, Clone, Copy)]
struct Playing {
    since_ms: u64,
    count: u32,
}

/// Plays a pad's rumble as ff-memless would, resending it every `resend_ms` while it runs.
#[derive(Debug, Clone)]
pub struct Player {
    effects: std::collections::BTreeMap<i16, Rumble>,
    playing: std::collections::BTreeMap<i16, Playing>,
    resend_ms: u64,
    sent: Option<((u16, u16), u64)>,
}

impl Player {
    pub fn new(resend_ms: u64) -> Self {
        Player {
            effects: Default::default(),
            playing: Default::default(),
            resend_ms,
            sent: None,
        }
    }

    /// Take or update an effect; one already playing goes on with its new magnitudes.
    pub fn upload(&mut self, id: i16, rumble: Rumble) {
        self.effects.insert(id, rumble);
    }

    pub fn erase(&mut self, id: i16) {
        self.effects.remove(&id);
        self.playing.remove(&id);
    }

    /// Start an effect `count` times from `now_ms`, or stop it with 0.
    pub fn play(&mut self, id: i16, count: i32, now_ms: u64) {
        match u32::try_from(count) {
            Ok(count) if count > 0 && self.effects.contains_key(&id) => {
                self.playing.insert(
                    id,
                    Playing {
                        since_ms: now_ms,
                        count,
                    },
                );
            }
            _ => {
                self.playing.remove(&id);
            }
        }
    }

    /// Stop everything at once, keeping the effects for a later play.
    pub fn stop_all(&mut self) {
        self.playing.clear();
    }

    /// The motors' speeds at `now_ms`: low (strong) and high (weak) frequency.
    pub fn motors(&self, now_ms: u64) -> (u16, u16) {
        let mut motors = (0u16, 0u16);
        for (id, playing) in &self.playing {
            let Some(effect) = self.effects.get(id) else {
                continue;
            };
            if running(effect, playing, now_ms) {
                motors.0 = motors.0.saturating_add(effect.strong);
                motors.1 = motors.1.saturating_add(effect.weak);
            }
        }
        motors
    }

    /// The speeds to send the pad at `now_ms`, if they changed or are due again.
    pub fn due(&mut self, now_ms: u64) -> Option<(u16, u16)> {
        let effects = &self.effects;
        self.playing.retain(|id, playing| {
            effects
                .get(id)
                .is_some_and(|effect| !finished(effect, playing, now_ms))
        });
        let motors = self.motors(now_ms);
        let send = match self.sent {
            None => motors != (0, 0),
            Some((sent, at)) => {
                sent != motors || (motors != (0, 0) && now_ms.saturating_sub(at) >= self.resend_ms)
            }
        };
        if !send {
            return None;
        }
        self.sent = Some((motors, now_ms));
        Some(motors)
    }
}

fn period(effect: &Rumble) -> u64 {
    u64::from(effect.delay_ms) + u64::from(effect.length_ms)
}

fn running(effect: &Rumble, playing: &Playing, now_ms: u64) -> bool {
    let Some(elapsed) = now_ms.checked_sub(playing.since_ms) else {
        return false;
    };
    if effect.length_ms == 0 {
        return elapsed >= u64::from(effect.delay_ms);
    }
    let period = period(effect);
    elapsed / period < u64::from(playing.count) && elapsed % period >= u64::from(effect.delay_ms)
}

fn finished(effect: &Rumble, playing: &Playing, now_ms: u64) -> bool {
    effect.length_ms != 0
        && now_ms.saturating_sub(playing.since_ms) >= period(effect) * u64::from(playing.count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rumble(strong: u16, weak: u16, length_ms: u16, delay_ms: u16) -> Rumble {
        Rumble {
            strong,
            weak,
            length_ms,
            delay_ms,
        }
    }

    #[test]
    fn an_effect_runs_for_its_length_and_then_the_motors_stop() {
        let mut player = Player::new(40);
        player.upload(0, rumble(0xC000, 0x4000, 100, 0));
        player.play(0, 1, 1000);
        assert_eq!(player.due(1000), Some((0xC000, 0x4000)));
        assert_eq!(player.due(1020), None, "nothing changed and nothing is due");
        assert_eq!(player.due(1040), Some((0xC000, 0x4000)), "resent");
        assert_eq!(player.due(1100), Some((0, 0)), "its length is up");
        assert_eq!(player.due(1200), None, "a stopped pad is not told again");
    }

    #[test]
    fn a_delay_holds_an_effect_back_and_a_count_repeats_it() {
        let mut player = Player::new(2000);
        player.upload(3, rumble(100, 200, 50, 30));
        player.play(3, 2, 0);
        assert_eq!(player.motors(10), (0, 0), "still in its delay");
        assert_eq!(player.motors(30), (100, 200));
        assert_eq!(player.motors(85), (0, 0), "the second delay");
        assert_eq!(player.motors(110), (100, 200), "the second run");
        assert_eq!(player.motors(160), (0, 0), "both runs done");
    }

    #[test]
    fn a_lasting_effect_plays_until_stopped() {
        let mut player = Player::new(40);
        player.upload(1, rumble(0xFFFF, 0, 0, 0));
        player.play(1, 1, 0);
        assert_eq!(player.due(0), Some((0xFFFF, 0)));
        assert_eq!(player.due(60_000), Some((0xFFFF, 0)));
        player.play(1, 0, 60_010);
        assert_eq!(player.due(60_010), Some((0, 0)));
    }

    #[test]
    fn effects_add_up_and_saturate() {
        let mut player = Player::new(40);
        player.upload(0, rumble(0xC000, 0x1000, 0, 0));
        player.upload(1, rumble(0xC000, 0x1000, 0, 0));
        player.play(0, 1, 0);
        player.play(1, 1, 0);
        assert_eq!(player.motors(0), (0xFFFF, 0x2000));
    }

    #[test]
    fn an_update_changes_a_playing_effect_and_an_erase_stops_it() {
        let mut player = Player::new(40);
        player.upload(0, rumble(0x1000, 0x1000, 0, 0));
        player.play(0, 1, 0);
        assert_eq!(player.due(0), Some((0x1000, 0x1000)));
        player.upload(0, rumble(0x2000, 0, 0, 0));
        assert_eq!(player.due(5), Some((0x2000, 0)));
        player.erase(0);
        assert_eq!(player.due(10), Some((0, 0)));
        player.play(0, 1, 20);
        assert_eq!(player.due(20), None, "an erased effect cannot be played");
    }

    #[test]
    fn stopping_all_stills_the_pad_and_keeps_the_effects() {
        let mut player = Player::new(40);
        player.upload(0, rumble(0x8000, 0x8000, 0, 0));
        player.play(0, 1, 0);
        assert_eq!(player.due(0), Some((0x8000, 0x8000)));
        player.stop_all();
        assert_eq!(player.due(1), Some((0, 0)));
        player.play(0, 1, 2);
        assert_eq!(player.due(2), Some((0x8000, 0x8000)));
    }

    #[test]
    fn a_mirror_clone_takes_the_sources_feedback_whole() {
        let source = Feedback::of(vec![FF_RUMBLE, FF_GAIN], 4);
        assert_eq!(for_clone(source.as_ref(), false), source);
    }

    #[test]
    fn a_360_clone_takes_only_rumble_and_keeps_the_sources_count() {
        let source = Feedback::of(vec![FF_RUMBLE, FF_GAIN, 0x51], 2);
        assert_eq!(
            for_clone(source.as_ref(), true),
            Some(Feedback {
                codes: vec![FF_RUMBLE],
                max_effects: 2
            })
        );
    }

    #[test]
    fn a_source_with_no_feedback_gives_a_clone_none() {
        assert_eq!(for_clone(None, false), None);
        assert_eq!(for_clone(None, true), None);
        assert_eq!(Feedback::of(Vec::new(), 16), None, "no kinds");
        assert_eq!(
            Feedback::of(vec![FF_RUMBLE], 0),
            None,
            "no room for an effect"
        );
        let periodic = Feedback::of(vec![0x51], 4);
        assert_eq!(
            for_clone(periodic.as_ref(), true),
            None,
            "a 360 pad only rumbles"
        );
    }

    #[test]
    fn a_reserved_seat_rumbles_as_xpad_does() {
        assert_eq!(for_reserved().codes, vec![FF_RUMBLE]);
        assert_eq!(for_reserved().max_effects, 16);
    }
}
